//! Outbound provider gateway — the ONE port every cloud provider exchange in
//! the application layer crosses (plan rust-rewrite-phase13-chunked, step
//! 13.2).
//!
//! WHY a port: `ChunkedEngine` orchestrates billable dispatch, consent gates,
//! and cleanup policy with ZERO sockets of its own, so the use case is
//! headlessly testable through a scripted fake and the hexagonal dependency
//! direction stays `wl-http → wl-app → wl-domain`. Only `wl-http::HttpGateway`
//! implements this trait in production; nothing in this crate can open a
//! connection (plan binding "no socket is opened by the use case").
//!
//! The result vocabulary is the SHARED domain taxonomy
//! ([`AttemptFailure<ProviderReject>`]), so the adapter's classification maps
//! through unchanged — no translation layer, no second error vocabulary.
//! Errors are string-free: no URL, key, prompt, or response body can travel
//! through this port (D11).

use std::fmt;
use std::time::Duration;

use wl_domain::retry::{AttemptFailure, ProviderReject};
use wl_domain::Value;

/// Presence probe verdict: `Err` means the endpoint did not answer at all
/// (connect/DNS/timeout failure). ANY HTTP answer — a `404` on the bare base
/// included — is `Ok`, proving a server is up (Python
/// `polish_engine.require_ollama`). Unit-shaped on purpose: a probe carries
/// no URL, no body, and no provider text (D11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PresenceError;

impl fmt::Display for PresenceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("the local endpoint did not answer")
    }
}

impl std::error::Error for PresenceError {}

/// The application's outbound provider surface (A6 §1.3).
///
/// Every method is a SINGLE dispatch: the billable `POST`s below are wired to
/// [`wl_domain::retry::call_billable_post`] inside the adapter, so this port
/// can never grow an automatic replay (H6 — the UI is the retry control).
pub trait ProviderGatewayPort {
    /// Billable `POST {base_url}/chat/completions` with a caller-built JSON
    /// payload → the decoded response body. `api_key` is `None` (or empty)
    /// for keyless local endpoints; the adapter omits the header entirely.
    fn chat_completion(
        &self,
        base_url: &str,
        api_key: Option<&str>,
        payload: &Value,
    ) -> Result<Value, AttemptFailure<ProviderReject>>;

    /// Billable `POST {base_url}/audio/transcriptions` multipart send:
    /// `fields` are the ordered text parts, `file_part` is
    /// `(field_name, filename, content_type, bytes)`.
    fn transcribe_multipart(
        &self,
        base_url: &str,
        api_key: Option<&str>,
        fields: &[(&str, &str)],
        file_part: (&str, &str, &str, &[u8]),
    ) -> Result<Value, AttemptFailure<ProviderReject>>;

    /// ONE bounded GET to the bare base: `Ok` on ANY HTTP answer, `Err` only
    /// when nothing answered within `timeout` (fail-closed — the caller must
    /// never fall back to a cloud route on `Err`).
    fn probe_presence(&self, base_url: &str, timeout: Duration) -> Result<(), PresenceError>;
}
