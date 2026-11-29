//! Groq `POST /audio/transcriptions` transport + local presence probe —
//! Python `whisper_http.py` and `polish_engine.require_ollama` parity (plan
//! rust-rewrite-phase13-chunked, step 13.3).
//!
//! WHY a second module: multipart/form-data is a different wire shape from
//! JSON chat completions, and `wl-http::lib.rs` already sits near the
//! 350-line gate. The PURE body comes from `wl_domain::wire
//! ::build_multipart_body`; this module owns only the boundary, the endpoint
//! rule, and the bounded send.
//!
//! Policy: H6 — BOTH POSTs here go through `call_billable_post` EXACTLY once
//! (`FnOnce`), so there is no auto-retry anywhere in this slice; the UI is the
//! retry control. D11 — log lines carry `safe_url_for_log` output and byte
//! COUNTS only: never a key, a body, an audio byte, or a transcript. H4/D9 —
//! the Groq endpoint is https-only (stricter than the chat route's
//! http-allowed rule), with no userinfo, query, or fragment.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use reqwest::blocking::Response;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use wl_app::ports::{PresenceError, ProviderGatewayPort};
use wl_domain::groq_wire::{
    GROQ_DEFAULT_BASE_URL, GROQ_MAX_RESPONSE_BYTES, GROQ_TRANSCRIPTION_SUFFIX,
};
use wl_domain::retry::{call_billable_post, AttemptFailure, ProviderReject};
use wl_domain::wire::{build_multipart_body, GENERATION_TIMEOUT};
use wl_domain::Value;

use crate::{HttpResult, ProviderError};

/// Process-wide boundary seed: each call mixes the wall clock, the process
/// id, and a monotonically increasing counter through xorshift32.
///
/// Returns `(state, counter)` — the caller MUST carry `counter` verbatim into
/// the hex output: the wall-clock/counter XOR mix can collide across two
/// calls, so uniqueness may never rest on the 32-bit mix alone.
fn next_boundary_state() -> (u32, u64) {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::from(elapsed.subsec_nanos()) ^ (elapsed.as_secs() << 20)
        });
    let seed = (nanos as u32) ^ std::process::id() ^ (counter as u32).rotate_left(11);
    // xorshift32's ONLY fixed point is 0 — forcing a bit keeps the state live.
    (seed | 1, counter)
}

/// 32 lowercase hex characters for one multipart boundary (Python
/// `uuid.uuid4().hex` wire parity). Not a secret: it must merely never occur
/// inside the body, and it must NEVER repeat inside this process — the first
/// 16 digits are the atomic counter verbatim (the uniqueness floor), the last
/// 16 are xorshift32 output over the wall clock and process id for
/// cross-process variety. No third-party crate is introduced for it (plan
/// binding).
pub fn multipart_boundary() -> String {
    let (mut state, counter) = next_boundary_state();
    let mut boundary = String::with_capacity(32);
    // 16 digits of the monotonic counter: two calls in one process can never
    // match, regardless of the clock or the mix below.
    boundary.push_str(&format!("{counter:016x}"));
    for _ in 0..2 {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        boundary.push_str(&format!("{state:08x}"));
    }
    boundary
}

/// Python `whisper_http._endpoint(base_url, "/audio/transcriptions")`:
/// empty → [`GROQ_DEFAULT_BASE_URL`]; https-ONLY, a non-empty host, and no
/// userinfo/query/fragment — Groq is a public cloud endpoint, never a
/// loopback proxy (stricter than `endpoint()`'s http-allowed rule). `None`
/// replaces Python's `LLMConfigError` and carries NO echoed text, so a
/// credential hidden in a typo'd base URL can never reach a message (HN-9).
pub fn groq_endpoint(base_url: &str) -> Option<String> {
    let trimmed = base_url.trim();
    let base = if trimmed.is_empty() {
        GROQ_DEFAULT_BASE_URL
    } else {
        trimmed
    };
    let (scheme, rest) = base.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") || rest.is_empty() {
        return None;
    }
    if crate::has_credentials_query_or_fragment(base) {
        return None;
    }
    let (authority, _) = crate::split_authority(rest);
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if host.is_empty() {
        return None;
    }
    Some(format!(
        "{}{GROQ_TRANSCRIPTION_SUFFIX}",
        base.trim_end_matches('/')
    ))
}

/// Billable `POST {base}/audio/transcriptions` (multipart, V1) → decoded
/// `verbose_json`.
///
/// EXACTLY one attempt: the whole send runs inside [`call_billable_post`]'s
/// `FnOnce` (H6). The read is capped at [`GROQ_MAX_RESPONSE_BYTES`] (4 MiB,
/// DISTINCT from the chat route's 16 MiB) under the 120 s total generation
/// deadline, and the status verdict always precedes the body read.
pub fn post_transcription_multipart(
    base_url: &str,
    api_key: Option<&str>,
    fields: &[(&str, &str)],
    file_part: (&str, &str, &str, &[u8]),
) -> HttpResult<Value> {
    let url =
        groq_endpoint(base_url).ok_or(AttemptFailure::Definitive(ProviderError::InvalidBaseUrl))?;
    let boundary = multipart_boundary();
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let body = build_multipart_body(&boundary, fields, file_part);
    call_billable_post(|| {
        log::info!(
            "Requesting transcription ({} bytes) from {}",
            body.len(),
            crate::safe_url_for_log(&url)
        );
        let response = send_multipart(
            &url,
            api_key,
            body,
            content_type,
            Duration::from_secs(GENERATION_TIMEOUT),
        )?;
        crate::read_json_limited(response, GROQ_MAX_RESPONSE_BYTES)
    })
}

/// ONE multipart attempt: same client, authorization, and classification
/// helpers as the JSON route — only the body encoding differs.
fn send_multipart(
    url: &str,
    api_key: Option<&str>,
    body: Vec<u8>,
    content_type: String,
    timeout: Duration,
) -> HttpResult<Response> {
    let client = crate::client(timeout)?;
    let mut builder = client
        .post(url)
        .header(ACCEPT, "application/json")
        .header(CONTENT_TYPE, content_type)
        .body(body);
    if let Some(value) = crate::authorization(api_key)? {
        builder = builder.header(AUTHORIZATION, value);
    }
    builder.send().map_err(crate::classify_send)
}

/// Python `polish_engine.require_ollama`: ONE bounded GET to the bare base —
/// ANY HTTP answer (a 404 included) proves the server is present, and only a
/// connect/DNS/timeout failure is `Err`. The caller must treat `Err` as typed
/// and actionable (D6: never a silent fallback to a cloud route).
///
/// D11: the log line carries the failure TYPE only — never the URL body, the
/// response, or anything provider-supplied.
pub fn probe_presence(base_url: &str, timeout: Duration) -> Result<(), PresenceError> {
    let client = crate::client(timeout).map_err(|_| {
        log::info!("presence check failed (client-unavailable)");
        PresenceError
    })?;
    match client
        .get(base_url)
        .header(ACCEPT, "application/json")
        .send()
    {
        // reqwest surfaces every completed status — 2xx AND 404 — as Ok.
        Ok(_answered) => Ok(()),
        Err(error) => {
            log::info!("presence check failed ({})", presence_failure_kind(&error));
            Err(PresenceError)
        }
    }
}

/// Failure TYPE name for the probe log — a fixed vocabulary, so no URL,
/// message body, or provider text can be echoed (D11).
fn presence_failure_kind(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "timeout"
    } else if error.is_builder() {
        "invalid-url"
    } else {
        "connect"
    }
}

/// The production [`ProviderGatewayPort`] adapter: each method delegates to
/// the matching transport function, and because the taxonomy is now the
/// SHARED domain vocabulary the mapping is the identity — no translation, no
/// second error type, no retry layer added at the boundary (H6).
pub struct HttpGateway;

impl ProviderGatewayPort for HttpGateway {
    fn chat_completion(
        &self,
        base_url: &str,
        api_key: Option<&str>,
        payload: &Value,
    ) -> Result<Value, AttemptFailure<ProviderReject>> {
        crate::post_completion(base_url, api_key, payload)
    }

    fn transcribe_multipart(
        &self,
        base_url: &str,
        api_key: Option<&str>,
        fields: &[(&str, &str)],
        file_part: (&str, &str, &str, &[u8]),
    ) -> Result<Value, AttemptFailure<ProviderReject>> {
        post_transcription_multipart(base_url, api_key, fields, file_part)
    }

    fn probe_presence(&self, base_url: &str, timeout: Duration) -> Result<(), PresenceError> {
        probe_presence(base_url, timeout)
    }
}
