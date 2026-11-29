//! Pure retry policy for provider calls — Python `llm_api.py` H6 parity
//! (plan rust-rewrite-phase8-retry, step 8.1).
//!
//! WHY: both entry points take an INJECTED call, so "how many attempts are
//! allowed" is a total, headlessly testable function and this crate keeps its
//! no-I/O binding (no HTTP crate, no sockets, no new dependencies). The
//! caller — the future transport adapter — owns classifying one attempt into
//! [`AttemptFailure`]; this module only owns the attempt budget.
//!
//! Bindings mirrored from `llm_api.py`:
//!
//! * [`call_billable_post`] — `POST /chat/completions` is non-idempotent: an
//!   automatic retry may bill the same work twice, so it runs EXACTLY once.
//!   The UI "try again" is the control.
//! * [`call_idempotent_get`] — `GET /models` is idempotent and never billed:
//!   at most ONE extra attempt, and only after a transport failure. A
//!   completed exchange (any 4xx/5xx status, non-JSON or over-size body) is
//!   NOT a transport failure and is never retried.
//!
//! This module performs NO I/O, NO sockets, NO logging, and NO formatting:
//! error payloads (URLs, keys, prompts, audio) flow through untouched and are
//! never written to any sink (plan binding).

/// Why ONE attempt failed, classified by the injected call before the policy
/// decides whether a replay is even permitted.
///
/// Classification is the transport adapter's job: the domain never inspects
/// status codes or URLs, it only reads this verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttemptFailure<E> {
    /// The exchange failed below a usable response (connect/DNS/TLS/timeout/
    /// read). The provider never answered, so replaying an IDEMPOTENT request
    /// cannot duplicate work. Parity: Python maps `URLError`/`TimeoutError`/
    /// `OSError` to `LLMNetworkError`.
    Transport(E),
    /// The exchange completed with a verdict: any 4xx/5xx status, a non-JSON
    /// body, or an over-size body — Python raises plain `LLMError` for these
    /// and `fetch_models` never retries them. A billable POST must not be
    /// replayed from this state either.
    Definitive(E),
}

/// Why ONE attempt failed, in [`AttemptFailure`]'s vocabulary — the shared
/// verdict vocabulary for EVERY provider exchange (chat completion,
/// transcription multipart, model list), now living beside the policy that
/// reads it (plan rust-rewrite-phase13-chunked).
///
/// [`Self::Timeout`] and [`Self::Unreachable`] are transport failures (the
/// provider never answered); every other variant is a definitive verdict the
/// policy must never replay. Payloads are deliberately tiny and string-free:
/// no URL, no key, and no provider message can leak through an error value.
/// `wl_http::ProviderError` is a public alias of this type so the adapter's
/// existing surface stays source-compatible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderReject {
    /// Pre-flight config rejection (Python `LLMConfigError`): the base URL is
    /// missing, not http(s), or carries userinfo/query/fragment. Surfaced as
    /// `Definitive` because replaying a URL that can never work is pointless.
    InvalidBaseUrl,
    /// The request can never succeed as constructed (an Authorization header
    /// value the transport rejects, an exhausted redirect chain). Python
    /// surfaces both as a plain, never-retried `LLMError`.
    InvalidRequest,
    /// Deadline elapsed during connect, request, or body read (Python
    /// `LLMNetworkError` timeout branch).
    Timeout,
    /// DNS/connect/TLS/OS failure below a usable response, including a body
    /// read aborted mid-stream (Python `LLMNetworkError` unreachable branch).
    Unreachable,
    /// The exchange COMPLETED with a status — 401/403 auth, 429 rate limit,
    /// 5xx provider trouble, or any other non-2xx. Always `Definitive`.
    HttpStatus(u16),
    /// Completed body was not decodable JSON (Python non-JSON `LLMError`).
    NonJsonBody,
    /// Completed body exceeded the route's response cap (Python over-size
    /// `LLMError`): 16 MiB for chat, 4 MiB for Groq transcription.
    ResponseTooLarge,
    /// Decoded JSON did not match the expected shape (Python `LLMError`).
    UnexpectedShape,
}

/// Idempotent `GET` (model list): exactly ONE extra attempt, and only after a
/// [`AttemptFailure::Transport`] failure (H6).
///
/// A [`AttemptFailure::Definitive`] failure returns immediately — a 4xx/5xx
/// already reached the provider, so replaying would only hammer it. On a
/// transport failure the second attempt's outcome (success OR failure) is
/// returned verbatim, matching Python's bare re-raise in `fetch_models`.
///
/// At most two invocations of `attempt` ever happen; there is no backoff loop
/// and no hidden scheduling.
pub fn call_idempotent_get<T, E, F>(mut attempt: F) -> Result<T, AttemptFailure<E>>
where
    F: FnMut() -> Result<T, AttemptFailure<E>>,
{
    match attempt() {
        Ok(value) => Ok(value),
        Err(failure @ AttemptFailure::Definitive(_)) => Err(failure),
        Err(AttemptFailure::Transport(_)) => attempt(),
    }
}

/// Billable `POST` (chat completions): EXACTLY one attempt, zero automatic
/// retries (H6).
///
/// `FnOnce` makes "at most one invocation" a compile-time fact, and the body
/// invokes it exactly once — a transport failure is surfaced to the caller
/// instead of being replayed, because a replay may bill the same work twice.
pub fn call_billable_post<T, E, F>(attempt: F) -> Result<T, AttemptFailure<E>>
where
    F: FnOnce() -> Result<T, AttemptFailure<E>>,
{
    attempt()
}
