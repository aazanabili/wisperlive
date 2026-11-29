//! Live-session core — the pure cloud reducer, the LA-2 confirmation step,
//! and the live policy helpers (plan rust-rewrite-phase17-live, step 17.1;
//! proposal a6-live §3).
//!
//! Purity: nothing in `live::` reads a clock, performs I/O, or spawns — every
//! `now`/jitter/RTF value arrives as an argument (the `quota::now_epoch` seam
//! pattern), so the reducer is deterministic and headlessly testable. The
//! transport, decoder, and wire codecs sit behind `wl_app` ports; this module
//! speaks only the codec-agnostic [`LiveServerEvent`] / [`LiveCommand`] values
//! an adapter maps 1:1 to vendor frames (proposal a6-live §2).
//!
//! The vocabulary lives at the module root beside the §-referenced constants
//! (§7: "all §-referenced constants are named consts in `wl_domain::live::mod`")
//! so both this reducer and the `wl_app` transport port import ONE home.

mod la2;
mod machine;
mod policy;

pub use la2::La2State;
pub use machine::{CloudMachine, Phase};
pub use policy::{adaptive_interval, backoff_delay, live_model_id};

use crate::dictation::EmissionOut;

// ---------------- §-referenced constants (§7) ----------------

/// Annex: max reconnects per session (R1) — the counter never resets.
pub const MAX_RECONNECTS: u8 = 3;
/// Annex: exponential backoff base seconds (R4): `BASE * 2^(attempt-1)`.
pub const BACKOFF_BASE_S: f64 = 0.5;
/// Annex: backoff ceiling — EVERY sleep is `min(jittered, 2.0)` (R4).
pub const BACKOFF_MAX_S: f64 = 2.0;
/// §3.2: bounded cloud flush wait (s3c) — vendor finality is best-effort.
pub const FLUSH_WAIT_S: f64 = 1.5;
/// §3.2: bounded local LA-2 confirm-all wait (A6 s2.5, Python FLUSH_TIMEOUT_S).
pub const FLUSH_TIMEOUT_S: f64 = 30.0;
/// §6 C5: bounded connect (fail-closed pre-record).
pub const CONNECT_TIMEOUT_S: f64 = 8.0;
/// R7: bounded reader/decode-thread join on close (Python CLOSE_JOIN_S).
pub const CLOSE_JOIN_S: f64 = 5.0;
/// §3.3: LA-2 tail cap seconds — no confirmation at the cap forces confirm-all
/// (D5/D12: bounded memory, never invented text).
pub const MAX_TAIL_S: f64 = 30.0;
/// §3.3/D12: adaptive cadence floor / ceiling / first cadence (seconds).
pub const MIN_INTERVAL: f64 = 0.5;
pub const MAX_INTERVAL: f64 = 3.0;
pub const DEFAULT_INTERVAL: f64 = 1.0;
/// `pcm_stream` contract: 16 kHz mono s16le → bytes per second (LA-2 scroll).
pub const BYTES_PER_S: usize = crate::pcm::PCM_SAMPLE_RATE_HZ as usize * 2;

/// Which live engine a session mirrors — shared vocabulary (the reducer
/// branches on it; the preflight, error copy, and transport port read it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveEngineKind {
    GeminiLive,
    OpenAiRealtime,
}

impl LiveEngineKind {
    /// C1: resolve a config engine id, fail-closed — `None` becomes a typed
    /// `EngineUnavailable` (N1: unknown ids never coerce into a kind).
    pub fn from_id(engine_id: &str) -> Option<Self> {
        match engine_id {
            "gemini-live" => Some(LiveEngineKind::GeminiLive),
            "openai-realtime" => Some(LiveEngineKind::OpenAiRealtime),
            _ => None,
        }
    }

    /// The engine id for errors and the D6 notice payload.
    pub fn as_str(self) -> &'static str {
        match self {
            LiveEngineKind::GeminiLive => "gemini-live",
            LiveEngineKind::OpenAiRealtime => "openai-realtime",
        }
    }

    /// Least-privilege key slot (Python `VENDOR_OF`, live_cloud_engine L27):
    /// exactly ONE vendor key per session (A3 s2.2).
    pub fn key_slot(self) -> &'static str {
        match self {
            LiveEngineKind::GeminiLive => "google-gemini",
            LiveEngineKind::OpenAiRealtime => "openai",
        }
    }
}

// ---------------- codec-agnostic vocabulary (a6-live §2/§3) ----------------

/// Why a transport call failed — unit, string-free (D11: type-name tokens
/// only). Mirrors `wl_app::ports::AsrFailure`'s shape (no second vocabulary).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportFailure {
    /// No transport adapter exists in this build / probe failed (C4).
    Unavailable,
    /// Connect or setup frame failed (C5).
    Connect,
    /// Frame send failed — half-dead socket (§3.1 `SendFailed`).
    Send,
    /// Peer/adapter reported the connection closed.
    Closed,
    /// Read timeout — NOT a disconnect (R6: idle ≠ disconnect).
    Idle,
}

impl TransportFailure {
    /// D11 type-name token for user copy (`LiveStartError::Network` mirrors
    /// Python's `type(error).__name__` slot with a bare class token).
    pub fn as_str(self) -> &'static str {
        match self {
            TransportFailure::Unavailable => "unavailable",
            TransportFailure::Connect => "connect",
            TransportFailure::Send => "send",
            TransportFailure::Closed => "closed",
            TransportFailure::Idle => "idle",
        }
    }
}

/// Server → reducer events (§3.1 mapping). An adapter maps vendor JSON frames
/// 1:1 onto these; deltas and unknown frames are never surfaced as anything
/// except [`LiveServerEvent::Delta`] (U6: deltas revise earlier text, NEVER
/// typed — Python `_openai_event` falls through and ignores them).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveServerEvent {
    /// Finalized text (Gemini `inputTranscription` / OpenAI `.completed`);
    /// `item_id` carries the OpenAI terminal item (Python sets `final_item`).
    Final {
        text: String,
        item_id: Option<String>,
    },
    /// In-flight interim (Gemini) — timestamps only, never emitted (U6).
    Interim,
    /// OpenAI `input_audio_buffer.committed` — flush bookkeeping only.
    Committed { item_id: String },
    /// OpenAI `.failed` — the turn closes, NO transcript is emitted (D11).
    TranscriptionFailed { item_id: String },
    /// Gemini `sessionResumptionUpdate` — the handle is kept ONLY when
    /// `resumable && !handle.is_empty()` (R3).
    ResumptionUpdate { resumable: bool, handle: String },
    /// Server will disconnect soon — informational only; `RecvClosed` drives
    /// recovery (R6: `goAway` is not a disconnect by itself).
    GoAway,
    /// Vendor error frame — skipped by the reducer (D11: numeric code only,
    /// never rendered; Python logs the code, wl-app has no logger in Phase 1).
    ErrorFrame { code: Option<i64> },
    /// A streaming delta — U6: ignored by the reducer, never typed.
    Delta,
}

/// Reducer → adapter commands (§3 sketch). An adapter maps these 1:1 to
/// vendor frames — model ids, MIME types, and rate conversion (OpenAI 24 kHz)
/// are wire concerns behind that codec boundary (proposal a6-live §2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveCommand {
    /// Fresh setup frame, sent FIRST on every (re)connect (R2); carries the
    /// Gemini resumption handle only (R3).
    Setup { resumption: Option<String> },
    /// One capture block, capture rate verbatim (D10: bytes in memory only).
    AudioAppend { pcm16: Vec<u8> },
    /// OpenAI turn commit (§3.2).
    Commit,
    /// Gemini stream end (§3.2).
    AudioStreamEnd,
}

/// Driver → reducer events (§3 sketch + the table's "timer elapsed" row,
/// which the sketch elides). Every `step` is total: an impossible
/// (phase, event) pair returns `vec![]` (N1 — Python's tolerant guards).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveEvent {
    /// All C1–C4 gates passed (§4/§7) — `Armed → Connecting` + connect effects.
    StartSucceeded,
    /// A connect attempt failed (C5/reconnect path).
    OpenFailed(TransportFailure),
    /// One decoded server frame arrived.
    Server(LiveServerEvent),
    /// A frame send failed — half-dead socket (Python L129-132).
    SendFailed,
    /// Read timeout — the connection is still alive (R6).
    RecvIdle,
    /// The connection was lost (Python L246-252).
    RecvClosed,
    /// VAD-end / stop — force confirm-all (§3.2).
    Flush,
    /// Idempotent teardown (M2/R7).
    Close,
    /// The `ScheduleReconnect` sleep elapsed (§3.1 "timer elapsed" row).
    ReconnectElapsed,
}

/// Reducer → driver effects (§3 sketch). The driver executes these; the
/// reducer never touches a socket, a clock, or a callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveEffect {
    /// Fresh socket (the driver opens it; C5 maps the initial failure to
    /// `LiveStartError::Network`, the reconnect path feeds `OpenFailed`).
    OpenConnection,
    /// Send one frame (Setup | Commit | AudioStreamEnd — push/flush send
    /// their own commands inline, mirroring Python's direct `_send` sites).
    Send(LiveCommand),
    /// Backoff is due — `delay_ms` comes from `policy::backoff_delay` (R4);
    /// the driver thread owns the sleep.
    ScheduleReconnect { delay_ms: u64 },
    /// U6: finalized text only, `is_final=true`, empty text impossible.
    EmitConfirmed(EmissionOut),
    /// D6: degraded notice (the driver adds the message + engine id — the
    /// domain carries no user copy, D11).
    EmitNotice(NoticeKind),
    /// Take and close the current connection (idempotent).
    CloseConnection,
    /// Wake flush waiters (Python's `cond.notify_all` sites).
    WakeFlush,
}

/// D6 notice vocabulary the degraded sink renders (§3: kind + engine id only;
/// the message copy lives in `wl_app::usecases::live_error`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeKind {
    /// Reconnect budget exhausted — transcription stopped (R5).
    UnitError,
}

impl NoticeKind {
    /// The Python notice kind token (`_add_notice(kind, ...)`).
    pub fn as_str(self) -> &'static str {
        match self {
            NoticeKind::UnitError => "unit_error",
        }
    }
}
