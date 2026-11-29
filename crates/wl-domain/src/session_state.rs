//! Pure session state machine and segment record transitions (`session_state.py`
//! + `dictation_types.Segment` parity, A6 s2.1 / D10 / D11).
//!
//! Pure data + deterministic transition tables: zero clocks, zero threads, zero I/O.

/// Five session states (A6 s2.1). `Idle` -> recording -> draining -> typing -> `Idle`,
/// with `Aborting` reachable from EVERY state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SessionState {
    #[default]
    Idle,
    Recording,
    Draining,
    Typing,
    Aborting,
}

impl SessionState {
    /// Canonical lowercase value matching Python `SessionState.value`.
    pub const fn as_str(self) -> &'static str {
        match self {
            SessionState::Idle => "idle",
            SessionState::Recording => "recording",
            SessionState::Draining => "draining",
            SessionState::Typing => "typing",
            SessionState::Aborting => "aborting",
        }
    }

    /// Total parser from lowercase canonical string; unknown -> `None`.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "idle" => Some(SessionState::Idle),
            "recording" => Some(SessionState::Recording),
            "draining" => Some(SessionState::Draining),
            "typing" => Some(SessionState::Typing),
            "aborting" => Some(SessionState::Aborting),
            _ => None,
        }
    }
}

/// Exact trigger vocabulary from Python `session_state.TRIGGERS`.
pub const TRIGGERS: [&str; 6] = [
    "start",
    "stop_requested",
    "all_finals_emitted",
    "done",
    "abort",
    "abort_done",
];

/// Abort cause tokens (A6 s2.1; D11-safe).
pub const ABORT_REASONS: [&str; 4] = ["user_cancel", "quit", "fatal_error", "backlog_overflow"];

/// Degraded notice kinds (A6 s2.3; never silent, never failover).
pub const DEGRADED_KINDS: [&str; 5] = [
    "quota_exhausted",
    "unit_error",
    "focus_changed",
    "queue_overflow",
    "extras_missing",
];

/// Offering choices surfaced on `quota_exhausted` (D6 — user chooses, never auto-switched).
pub const QUOTA_OFFERING_OPTIONS: [&str; 3] = ["local", "finish_at_stop", "abort_with_clipboard"];

/// Non-fatal status notice carried by the session (D6/D10/D11 — zero transcript).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DegradedNotice {
    pub kind: String,
    pub engine_id: String,
    pub reset_hint: String,
    pub detail: String,
    pub options: Vec<&'static str>,
}

/// Pure transition table lookup (`next_state` in `session_state.py`).
/// `"abort"` is legal from EVERY state -> `Aborting`.
pub fn next_state(state: SessionState, trigger: &str) -> Option<SessionState> {
    if trigger == "abort" {
        return Some(SessionState::Aborting);
    }
    match (state, trigger) {
        (SessionState::Idle, "start") => Some(SessionState::Recording),
        (SessionState::Recording, "stop_requested") => Some(SessionState::Draining),
        (SessionState::Draining, "all_finals_emitted") => Some(SessionState::Typing),
        (SessionState::Typing, "done") => Some(SessionState::Idle),
        (SessionState::Aborting, "abort_done") => Some(SessionState::Idle),
        _ => None,
    }
}

/// Predicate twin of [`next_state`].
pub fn can_transition(state: SessionState, trigger: &str) -> bool {
    next_state(state, trigger).is_some()
}

/// UI guard semantics: any active state (`state != Idle`) is processing.
pub fn is_processing(state: SessionState) -> bool {
    state != SessionState::Idle
}

/// Legal triggers from `state` in deterministic `TRIGGERS` order.
pub fn legal_triggers(state: SessionState) -> Vec<&'static str> {
    TRIGGERS
        .iter()
        .copied()
        .filter(|trigger| can_transition(state, trigger))
        .collect()
}

/// Lifecycle state of one segment inside a session (`dictation_types.SEGMENT_STATUS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SegmentStatus {
    #[default]
    Queued,
    Transcribing,
    Confirmed,
    Failed,
    Dropped,
}

impl SegmentStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            SegmentStatus::Queued => "queued",
            SegmentStatus::Transcribing => "transcribing",
            SegmentStatus::Confirmed => "confirmed",
            SegmentStatus::Failed => "failed",
            SegmentStatus::Dropped => "dropped",
        }
    }
}

/// Diagnostic tracking metadata for one queued/processed audio segment (no audio/transcript bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentRecord {
    pub session_id: String,
    pub seq: i64,
    pub audio_ref: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub status: SegmentStatus,
    pub error_kind: String,
}

impl SegmentRecord {
    /// Create a newly queued segment metadata entry (D11-safe).
    pub fn queued(
        session_id: impl Into<String>,
        seq: i64,
        start_byte: usize,
        end_byte: usize,
        bytes_per_second: usize,
    ) -> Self {
        let bps = bytes_per_second.max(1);
        let start_ms = ((start_byte as f64 / bps as f64) * 1000.0) as i64;
        let end_ms = ((end_byte as f64 / bps as f64) * 1000.0) as i64;
        Self {
            session_id: session_id.into(),
            seq,
            audio_ref: format!("ring:{start_byte}:{end_byte}"),
            start_ms,
            end_ms,
            status: SegmentStatus::Queued,
            error_kind: String::new(),
        }
    }
}

/// Validate a segment transition (`dictation_types.set_status` parity).
/// Rejects illegal state jumps or non-token `error_kind` strings to keep D11 clean.
pub fn set_segment_status(
    record: &SegmentRecord,
    status: SegmentStatus,
    error_kind: Option<&str>,
) -> Option<SegmentRecord> {
    let legal = matches!(
        (record.status, status),
        (
            SegmentStatus::Queued,
            SegmentStatus::Transcribing | SegmentStatus::Dropped | SegmentStatus::Failed
        ) | (
            SegmentStatus::Transcribing,
            SegmentStatus::Confirmed | SegmentStatus::Failed
        )
    );
    if !legal {
        return None;
    }
    let sanitized_kind = match error_kind {
        Some(raw) if !raw.is_empty() => {
            if !raw
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            {
                return None;
            }
            raw
        }
        _ => "",
    };
    let mut updated = record.clone();
    updated.status = status;
    updated.error_kind = if status == SegmentStatus::Failed {
        sanitized_kind.to_owned()
    } else {
        String::new()
    };
    Some(updated)
}
