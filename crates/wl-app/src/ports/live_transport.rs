//! Outbound live transport port — the "websocket-client" slot (proposal
//! a6-live §7; plan rust-rewrite-phase17-live, step 17.2).
//!
//! WHY: an adapter (ABSENT in Phase 1 — every `probe`/`open` here fails
//! closed until one exists) maps the codec-agnostic [`LiveCommand`]s to
//! vendor frames and vendor frames back to [`LiveServerEvent`]s. The drivers
//! never see JSON, model ids, or a key in a URL (D9: auth travels ONLY in
//! [`AuthHeader`]; Python `ws_url_for_log` parity in [`LiveEndpoint`]'s
//! `Debug`). Wire codecs themselves stay future work (§2 scope fence).
//!
//! Signature note (§7 sketch refinement): `send`/`recv`/`close` take `&self`
//! instead of `&mut self` because ONE connection is used CONCURRENTLY —
//! caller threads send (`push_audio`/`flush`), the reader thread recvs, and
//! `close()` must unblock a pending `recv()` from another thread (R7's
//! bounded join depends on it). A `&mut self` handle behind a mutex would
//! hold that lock across a blocking read and stall the capture feeder. This
//! mirrors Python exactly: `_send` runs under `self._lock` on the caller
//! thread (L219-226) while the reader recvs outside it (L241-244) on the
//! same socket — the adapter owns the interior synchronization.

use std::fmt;

use wl_domain::live::{LiveCommand, LiveEngineKind, LiveServerEvent, TransportFailure};

/// §7 name for the transport verdict vocabulary — one type, domain-owned
/// because `LiveEvent::OpenFailed` carries it (usecases → domain only).
pub type LiveTransportFailure = TransportFailure;

/// Python `GEMINI_LIVE_URL` (L28) — the Gemini Live WebSocket endpoint. The
/// consent gate (C2) and the driver open ONE constant; no credential ever
/// enters it (D9 — keys travel only in [`AuthHeader`]).
pub const GEMINI_LIVE_URL: &str =
    "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";

/// Python `OPENAI_LIVE_URL` (L29).
pub const OPENAI_LIVE_URL: &str = "wss://api.openai.com/v1/realtime?intent=transcription";

/// One endpoint an adapter dials. `Debug` strips query/fragment before any
/// render (D9 — `ws_url_for_log` parity); the fixed consts above carry no
/// userinfo by construction, and auth never rides here.
#[derive(Clone, PartialEq, Eq)]
pub struct LiveEndpoint(String);

impl LiveEndpoint {
    pub fn new(url: &str) -> Self {
        Self(url.to_owned())
    }

    /// The engine's endpoint (Python L188 selects by engine kind).
    pub fn for_engine(kind: LiveEngineKind) -> Self {
        match kind {
            LiveEngineKind::GeminiLive => Self::new(GEMINI_LIVE_URL),
            LiveEngineKind::OpenAiRealtime => Self::new(OPENAI_LIVE_URL),
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for LiveEndpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cut = self.0.find(['?', '#']).unwrap_or(self.0.len());
        write!(formatter, "{}", &self.0[..cut])
    }
}

/// Redacting auth material (§6 D9/D11): the complete `Name: value` line an
/// adapter sends (Python passes `[auth]`, L190) — `Debug` prints only
/// `<redacted>`, so a key can never reach a log, an error, or a trace.
#[derive(Clone, PartialEq, Eq)]
pub struct AuthHeader(String);

impl AuthHeader {
    pub fn new(name: &str, value: &str) -> Self {
        Self(format!("{name}: {value}"))
    }

    /// Python L189: Gemini authenticates with `x-goog-api-key`, OpenAI with
    /// `Authorization: Bearer` — chosen from the engine kind, key inline.
    pub fn for_engine(kind: LiveEngineKind, key: &str) -> Self {
        match kind {
            LiveEngineKind::GeminiLive => Self::new("x-goog-api-key", key),
            LiveEngineKind::OpenAiRealtime => Self::new("Authorization", &format!("Bearer {key}")),
        }
    }

    /// The full header line (adapter-only access; never rendered).
    pub fn line(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for AuthHeader {
    fn fmt(&self, _formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        _formatter.write_str("<redacted>")
    }
}

/// The outbound seam = the lazy transport slot (§6 C4): `probe` runs BEFORE
/// any connection (an absent adapter fails closed with nothing opened), and
/// `open` is the ONE bounded dial (C5: `timeout_ms` = `CONNECT_TIMEOUT_S`).
pub trait LiveTransportPort: Send + Sync {
    /// Capability probe (C4): `Err` before ANY connection is attempted.
    fn probe(&self) -> Result<(), LiveTransportFailure>;

    /// Bounded connect — the caller sends the first frame itself (R2).
    fn open(
        &self,
        endpoint: LiveEndpoint,
        auth: AuthHeader,
        timeout_ms: u64,
    ) -> Result<Box<dyn LiveConnection>, LiveTransportFailure>;
}

/// One live connection shared across threads (see the module note).
///
/// Contracts an adapter MUST honor:
/// - `recv` blocks until an event, an error, or `close()`; a READ TIMEOUT
///   returns `Err(TransportFailure::Idle)` — idle is NOT a disconnect (R6,
///   Python `WebSocketTimeoutException` L246-247).
/// - `close` is idempotent, never raises, and MUST unblock a concurrent
///   `recv` (Python socket close does; R7's bounded join depends on it).
pub trait LiveConnection: Send + Sync {
    fn send(&self, command: LiveCommand) -> Result<(), LiveTransportFailure>;
    fn recv(&self) -> Result<LiveServerEvent, LiveTransportFailure>;
    fn close(&self);
}
