//! HTTP transport adapter for the OpenAI-compatible provider surface —
//! plan rust-rewrite-phase9-http (step 9.1), Python `llm_api.py` parity.
//!
//! WHY this crate: `llm_api.py` owns transport (deadlines, retries, error
//! taxonomy) while pure wire shaping lives in `llm_payloads` (ruling R6); this
//! adapter is the Rust half of that split. Every exchange runs BEHIND the
//! domain's pure retry policy, so the attempt budget stays I/O-free and
//! headlessly testable while this crate only CLASSIFIES one attempt — the
//! seam `wl_domain::retry` documents:
//!
//! * [`AttemptFailure::Transport`] — timeout, DNS/connect/TLS, OS, and
//!   body-read failures: the provider never answered, so the idempotent
//!   `GET /models` may replay them exactly ONCE ([`call_idempotent_get`]).
//! * [`AttemptFailure::Definitive`] — EVERY HTTP status (401/403, 429, 5xx,
//!   any other non-2xx), a non-JSON body, an over-size body, or a malformed
//!   payload shape: a completed verdict that is never replayed. The billable
//!   `POST /chat/completions` goes through [`call_billable_post`] and runs
//!   EXACTLY once either way (H6).
//!
//! Privacy (H3/D2): the key rides in `Authorization: Bearer …` only when
//! non-blank after HN-RS9-02's trim and is NEVER logged; bodies, prompts,
//! and audio never reach a
//! sink; the single log line carries [`safe_url_for_log`] output (userinfo,
//! query, and fragment stripped). Failures carry NO provider-supplied text —
//! not even a URL — so no downstream message can echo a credential (Python
//! `_endpoint`'s `base_url!r` echo, HN-9, is closed here by construction).
//!
//! Bounds: [`MAX_RESPONSE_BYTES`] (16 MiB) caps every body and each attempt
//! runs under [`MODELS_TIMEOUT`] (15 s) / [`GENERATION_TIMEOUT`] (120 s).
//! reqwest's total timeout spans connect + response + body read — the
//! stricter equivalent of Python's H5 deadline, so `READ_CHUNK_BYTES`
//! chunking has no counterpart here. TLS verification stays at reqwest's
//! default; redirects are pinned by `redirect::policy` (HN-RS9-01:
//! same-origin as the ORIGINAL endpoint, ≤3 hops — Python's urllib follows
//! redirects too, but never cross-origin).

use std::collections::BTreeSet;
use std::io::Read;
use std::time::Duration;

use reqwest::blocking::{Client, Response};
use reqwest::header::{HeaderValue, ACCEPT, AUTHORIZATION};
use wl_domain::retry::{call_billable_post, call_idempotent_get};
use wl_domain::wire::{GENERATION_TIMEOUT, MAX_RESPONSE_BYTES, MODELS_TIMEOUT};
use wl_domain::Value;

mod redirect;
pub mod transcription;

pub use transcription::{
    groq_endpoint, multipart_boundary, post_transcription_multipart, probe_presence, HttpGateway,
};
pub use wl_domain::retry::AttemptFailure;

/// Mirrors Python `llm_api.USER_AGENT = f"WhisperLive/{APP_VERSION}"`. No
/// version module is readable from here (and the plan manifest allows no
/// build script), so the adapter reports its OWN crate version instead of
/// hardcoding `v1.1`, which would silently drift on the next app bump.
pub const USER_AGENT: &str = concat!("WhisperLive/", env!("CARGO_PKG_VERSION"));

/// Python `_safe_url_for_log`'s fail-closed answer for a URL we cannot
/// parse: show nothing rather than echo it back.
const REDACTED_URL: &str = "<redacted url>";

/// Endpoint suffixes — Python `_endpoint(...)` call sites in `llm_api.py`.
const MODELS_SUFFIX: &str = "/models";
const COMPLETIONS_SUFFIX: &str = "/chat/completions";

/// Outcome of one public exchange: the value, or the failure already
/// classified for [`wl_domain::retry`]'s policy.
pub type HttpResult<T> = Result<T, AttemptFailure<ProviderError>>;

/// Why ONE attempt failed, in [`AttemptFailure`]'s vocabulary — a PUBLIC ALIAS
/// of [`wl_domain::retry::ProviderReject`] (plan rust-rewrite-phase13-chunked
/// moved the vocabulary next to the policy that reads it; this name stays so
/// the adapter's existing public surface — including its tests — compiles
/// unchanged).
///
/// [`Self::Timeout`] and [`Self::Unreachable`] are transport failures (the
/// provider never answered); every other variant is a definitive verdict the
/// policy must never replay. Payloads are deliberately tiny and string-free:
/// no URL, no key, and no provider message can leak through an error value.
pub use wl_domain::retry::ProviderReject as ProviderError;

/// Idempotent `GET {base}/models` → sorted, de-duplicated model ids
/// (Python `fetch_models`, llm_api.py:193–219).
///
/// Exactly ONE extra attempt is allowed, and only for a transport failure —
/// [`call_idempotent_get`] owns that rule, this function only classifies.
pub fn fetch_models(base_url: &str, api_key: Option<&str>) -> HttpResult<Vec<String>> {
    let url = endpoint(base_url, MODELS_SUFFIX)
        .ok_or(AttemptFailure::Definitive(ProviderError::InvalidBaseUrl))?;
    let payload = call_idempotent_get(|| {
        request_json(
            &url,
            api_key,
            None,
            Duration::from_secs(MODELS_TIMEOUT),
            "model list",
        )
    })?;
    // Python checks the shape OUTSIDE its retry block, so this verdict can
    // never be replayed; it is classified `Definitive` for uniform callers.
    model_ids(&payload).map_err(AttemptFailure::Definitive)
}

/// Billable `POST {base}/chat/completions` with a caller-built payload →
/// the decoded JSON response body (Python `_request_json` for the
/// transcription / post-processing stages).
///
/// EXACTLY one attempt: [`call_billable_post`] takes an `FnOnce`, so a
/// transport failure is surfaced, never replayed into a double bill (H6).
pub fn post_completion(
    base_url: &str,
    api_key: Option<&str>,
    payload: &Value,
) -> HttpResult<Value> {
    let url = endpoint(base_url, COMPLETIONS_SUFFIX)
        .ok_or(AttemptFailure::Definitive(ProviderError::InvalidBaseUrl))?;
    call_billable_post(|| {
        request_json(
            &url,
            api_key,
            Some(payload),
            Duration::from_secs(GENERATION_TIMEOUT),
            "chat completion",
        )
    })
}

/// Python `_endpoint` (llm_api.py:96–112): `base_url.rstrip('/') + suffix`
/// after refusing a non-http(s) scheme and any base URL that carries
/// userinfo, a query, or a fragment (H4 — both a secret-leak vector and a
/// string-join bug). `None` replaces Python's `LLMConfigError`, and unlike
/// Python's `base_url!r` echo (HN-9) the caller receives NO echoed text, so
/// credentials in a typo'd base URL can never reach a message or a log.
pub fn endpoint(base_url: &str, suffix: &str) -> Option<String> {
    let base = base_url.trim();
    let (scheme, rest) = base.split_once("://")?;
    let is_http = scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https");
    if !is_http || rest.trim().is_empty() || has_credentials_query_or_fragment(base) {
        return None;
    }
    Some(format!("{}{suffix}", base.trim_end_matches('/')))
}

/// Python `_safe_url_for_log` (llm_api.py:80–93): keep `scheme://host[:port]
/// /path` ONLY — userinfo, query, and fragment are dropped, and anything we
/// cannot parse fails closed to `<redacted url>` instead of being echoed
/// back (H3: custom providers accept `?key=…` URLs).
pub fn safe_url_for_log(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return REDACTED_URL.to_owned();
    };
    if scheme.is_empty() {
        return REDACTED_URL.to_owned();
    }
    let (authority, tail) = split_authority(rest);
    let host = match authority.rsplit_once('@') {
        Some((_, host)) => host,
        None => authority,
    };
    let path = match tail.find(['?', '#']) {
        Some(index) => &tail[..index],
        None => tail,
    };
    format!("{scheme}://{host}{path}")
}

/// Python `fetch_models` lines 205–213: read `data`, keep non-blank string
/// ids (an object's `id` or a bare string item), trim, dedupe, and sort.
/// Total on purpose: a malformed shape is `UnexpectedShape`, never a panic.
/// UTF-8 byte order equals Unicode code-point order, so the sort matches
/// Python's `sorted()` exactly.
pub fn model_ids(payload: &Value) -> Result<Vec<String>, ProviderError> {
    let data = payload
        .get("data")
        .and_then(Value::as_array)
        .ok_or(ProviderError::UnexpectedShape)?;
    let mut ids = BTreeSet::new();
    for item in data {
        let candidate = match item {
            Value::Object(fields) => fields.get("id").and_then(Value::as_str),
            Value::String(raw) => Some(raw.as_str()),
            _ => None,
        };
        if let Some(raw) = candidate {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                ids.insert(trimmed.to_owned());
            }
        }
    }
    Ok(ids.into_iter().collect())
}

/// One bounded attempt: log the sanitized URL, send, then decode.
fn request_json(
    url: &str,
    api_key: Option<&str>,
    payload: Option<&Value>,
    timeout: Duration,
    description: &str,
) -> HttpResult<Value> {
    log::info!("Requesting {description} from {}", safe_url_for_log(url));
    read_json(send(url, api_key, payload, timeout)?)
}

/// Build a per-attempt client (Python also opens a fresh connection per
/// call) with the adapter's User-Agent and a TOTAL deadline spanning connect
/// + response + body read.
fn client(timeout: Duration) -> HttpResult<Client> {
    // A client that cannot even be constructed is an OS/TLS-side failure
    // (Python: OSError → LLMNetworkError), NOT a permanent rejection.
    Client::builder()
        .user_agent(USER_AGENT)
        .timeout(timeout)
        .redirect(crate::redirect::policy())
        .build()
        .map_err(|_| AttemptFailure::Transport(ProviderError::Unreachable))
}

/// Dispatch GET (no body) or POST (`payload` as JSON).
fn send(
    url: &str,
    api_key: Option<&str>,
    payload: Option<&Value>,
    timeout: Duration,
) -> HttpResult<Response> {
    let client = client(timeout)?;
    let mut builder = match payload {
        Some(body) => client.post(url).json(body),
        None => client.get(url),
    }
    .header(ACCEPT, "application/json");
    if let Some(value) = authorization(api_key)? {
        builder = builder.header(AUTHORIZATION, value);
    }
    builder.send().map_err(classify_send)
}

/// D2: a keyless local provider (Ollama, llama.cpp, vLLM) is legal — an
/// absent or empty key simply omits the header. The value is validated HERE
/// so a malformed key is a permanent `Definitive` rejection instead of
/// something the idempotent GET would pointlessly replay.
///
/// HN-RS9-02: trim BEFORE the emptiness check — a whitespace-only key must
/// contribute NOTHING to the wire (byte-identical to keyless) and a padded
/// key is sent trimmed. `HeaderValue::from_str` below still rejects
/// CR/LF/CTL, so header injection remains impossible.
fn authorization(api_key: Option<&str>) -> HttpResult<Option<HeaderValue>> {
    let Some(key) = api_key.map(str::trim).filter(|key| !key.is_empty()) else {
        return Ok(None);
    };
    let value = HeaderValue::from_str(&format!("Bearer {key}"))
        .map_err(|_| AttemptFailure::Definitive(ProviderError::InvalidRequest))?;
    Ok(Some(value))
}

/// Status verdict FIRST (Python's `HTTPError` fires before any body read),
/// then the route's bounded body, then the JSON decode.
fn read_json(response: Response) -> HttpResult<Value> {
    read_json_limited(response, MAX_RESPONSE_BYTES)
}

/// [`read_json`] with an explicit per-route response cap: Groq transcription
/// reads at 4 MiB, the chat route at [`MAX_RESPONSE_BYTES`] (16 MiB). The
/// verdict order is identical on both routes — status, then bounded body,
/// then decode — so a non-2xx never buffers a body at all.
pub(crate) fn read_json_limited(response: Response, max_bytes: usize) -> HttpResult<Value> {
    let status = response.status();
    if !status.is_success() {
        return Err(AttemptFailure::Definitive(ProviderError::HttpStatus(
            status.as_u16(),
        )));
    }
    let body = read_bounded(response, max_bytes)?;
    serde_json::from_slice(&body)
        .map_err(|_| AttemptFailure::Definitive(ProviderError::NonJsonBody))
}

/// Read at most `max_bytes + 1` bytes: a runaway endpoint can never buffer
/// unbounded (Python `_read_body`'s over-size verdict), and the client-level
/// timeout bounds the whole read (Python's H5 deadline).
fn read_bounded(response: Response, max_bytes: usize) -> HttpResult<Vec<u8>> {
    let mut body = Vec::new();
    response
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut body)
        .map_err(read_failure)?;
    if body.len() > max_bytes {
        return Err(AttemptFailure::Definitive(ProviderError::ResponseTooLarge));
    }
    Ok(body)
}

/// Python maps body-read `OSError`/`TimeoutError` to `LLMNetworkError`, so
/// both readings are transport failures — only the caller-facing variant
/// differs, never the replay decision.
fn read_failure(error: std::io::Error) -> AttemptFailure<ProviderError> {
    if error.kind() == std::io::ErrorKind::TimedOut {
        AttemptFailure::Transport(ProviderError::Timeout)
    } else {
        AttemptFailure::Transport(ProviderError::Unreachable)
    }
}

/// Classify one `send()` failure: timeout → transport; a request the
/// transport itself rejects (bad header, redirect cap) → permanent and never
/// replayed; everything else (DNS/connect/TLS/OS) → transport, mirroring
/// `llm_api.py:177–185`.
fn classify_send(error: reqwest::Error) -> AttemptFailure<ProviderError> {
    if error.is_timeout() {
        AttemptFailure::Transport(ProviderError::Timeout)
    } else if error.is_builder() || error.is_redirect() {
        AttemptFailure::Definitive(ProviderError::InvalidRequest)
    } else {
        AttemptFailure::Transport(ProviderError::Unreachable)
    }
}

/// H4: userinfo (`user:pass@host`), query (`?key=…`), and fragment (`#…`)
/// are all refused BEFORE a request exists — a secret in the base URL is
/// both a leak vector and a string-join bug. `pub(crate)` so the Groq
/// transcription endpoint validator reuses the SAME refusal rule.
pub(crate) fn has_credentials_query_or_fragment(base: &str) -> bool {
    if base.contains('?') || base.contains('#') {
        return true;
    }
    match base.split_once("://") {
        Some((_, rest)) => {
            let (authority, _) = split_authority(rest);
            authority.contains('@')
        }
        // Fail closed: without a scheme the split above could not happen.
        None => true,
    }
}

/// Split everything after `://` at the first character that ends a URL
/// authority (`/`, `?`, or `#`) → (`host[:port]` incl. any userinfo, rest).
pub(crate) fn split_authority(rest: &str) -> (&str, &str) {
    match rest.find(['/', '?', '#']) {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    }
}
