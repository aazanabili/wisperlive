//! Pure dictation types and the chunked-engine resolution leaf — Python
//! `dictation_types.py` + `vad_segmenter.trim_word_timings` parity (plan
//! rust-rewrite-phase13-chunked, step 13.1).
//!
//! WHY: every value that crosses an engine boundary is an immutable record
//! whose shape Python pins in `dictation_types` (`WordSpan`/`SegmentIn`/
//! `EmissionOut`), and the four resolution helpers (`resolve_chunked_engine`,
//! `min_segment_seconds`, `quota_engine_id`, `trim_word_timings`) are the
//! pure leaves the session and the segmenter feed from. This module performs
//! NO I/O, NO sockets, NO logging, and NO clock reads: every value arrives as
//! an argument (plan binding).
//!
//! D11 in the types themselves: the transcript text, the audio bytes, and the
//! word text all carry MANUAL [`fmt::Debug`] impls that print `<redacted>`,
//! so an accidental `{:?}` of any of these values can never reach a log,
//! a trace, or an error message with user speech attached.

use std::fmt;

use serde_json::{Map, Value};

use crate::config::managed::resolve_provider_id;
use crate::groq_wire::GROQ_ENGINE_ID;
use crate::providers::is_known_provider;

/// One word timing (A3 s2.3); offsets are milliseconds within the segment.
///
/// `text` is transcript-bearing (D11): it is redacted in every `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct WordSpan {
    pub start_ms: i64,
    pub end_ms: i64,
    /// Transcript-bearing word text — NEVER printed by `{:?}` (D11).
    pub text: String,
}

impl fmt::Debug for WordSpan {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WordSpan")
            .field("start_ms", &self.start_ms)
            .field("end_ms", &self.end_ms)
            .field("text", &REDACTED)
            .finish()
    }
}

/// D11 stand-in for any transcript-bearing field rendered through `Debug`.
const REDACTED: &str = "<redacted>";

/// ONE merged unit of speech going INTO an engine (A6 s1.2).
///
/// Audio lives IN MEMORY only (D10) — `pcm16` is redacted in `Debug` so raw
/// audio can never be echoed. `segment_seq` is monotonic and assigned by the
/// session, giving D5's ordered-emission guarantee its base.
#[derive(Clone, PartialEq)]
pub struct SegmentIn {
    /// Monotonic, assigned by the session (D5).
    pub segment_seq: i64,
    /// 16 kHz mono s16le — never echoed (D11).
    pub pcm16: Vec<u8>,
    /// VAD-trimmed speech span inside `pcm16`.
    pub speech_start_s: f64,
    pub speech_end_s: f64,
    /// Billing/quota input (the ledger applies the floors).
    pub audio_seconds: f64,
}

impl fmt::Debug for SegmentIn {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SegmentIn")
            .field("segment_seq", &self.segment_seq)
            .field("pcm16", &REDACTED)
            .field("speech_start_s", &self.speech_start_s)
            .field("speech_end_s", &self.speech_end_s)
            .field("audio_seconds", &self.audio_seconds)
            .finish()
    }
}

/// Python `EMISSION_KINDS = ("phrase", "polish_insert", "correction")`.
pub const EMISSION_KINDS: [&str; 3] = ["phrase", "polish_insert", "correction"];

/// The emission kind vocabulary (Python stores the bare string; Rust keeps a
/// closed enum so an unknown kind cannot be constructed by a caller).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EmissionKind {
    /// Confirmed literal phrase — the default and the only chunked output.
    #[default]
    Phrase,
    /// Span-registry polish insert (U3).
    PolishInsert,
    /// Replacement of an earlier emission (`replaces_seq` carries the target).
    Correction,
}

impl EmissionKind {
    /// The wire/loggable tag — exactly Python's `EMISSION_KINDS` member.
    pub fn as_str(self) -> &'static str {
        match self {
            EmissionKind::Phrase => EMISSION_KINDS[0],
            EmissionKind::PolishInsert => EMISSION_KINDS[1],
            EmissionKind::Correction => EMISSION_KINDS[2],
        }
    }
}

/// ONE output unit from ANY engine (A6 s1.2 port + A3 ordering extras).
///
/// Ordering contract: the session assigns `emission_seq` (monotonic via
/// `next_seq`); consumers apply strictly by it. `text` is D11-redacted in
/// every `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct EmissionOut {
    /// Transcript-bearing output text — NEVER printed by `{:?}` (D11).
    pub text: String,
    /// Ties back to the `SegmentIn`; `-1` = live.
    pub segment_seq: i64,
    /// Session-assigned ordering key (R-U1); `-1` until the session stamps it.
    pub emission_seq: i64,
    /// One of [`EMISSION_KINDS`].
    pub kind: EmissionKind,
    /// `"correction"` → the `emission_seq` this one replaces; else `-1`.
    pub replaces_seq: i64,
    /// Streaming confirmation = `False` (A6 name); batch engines emit `true`.
    pub is_final: bool,
    /// Optional word timings (trim + span math); empty for chat-path output.
    pub words: Vec<WordSpan>,
}

impl Default for EmissionOut {
    fn default() -> Self {
        Self {
            text: String::new(),
            segment_seq: -1,
            emission_seq: -1,
            kind: EmissionKind::default(),
            replaces_seq: -1,
            is_final: true,
            words: Vec::new(),
        }
    }
}

impl fmt::Debug for EmissionOut {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EmissionOut")
            .field("text", &REDACTED)
            .field("segment_seq", &self.segment_seq)
            .field("emission_seq", &self.emission_seq)
            .field("kind", &self.kind)
            .field("replaces_seq", &self.replaces_seq)
            .field("is_final", &self.is_final)
            .field("words", &self.words)
            .finish()
    }
}

/// D5 per-engine minimums (war-room: Groq bills a 10 s floor, Gemini chunked
/// 20 s, MiMo 5 s), keyed by the RESOLVED chunked engine id.
const MIN_SEGMENT_SECONDS: [(&str, f64); 3] = [
    ("groq-whisper", 10.0),
    ("google-gemini", 20.0),
    ("xiaomi-mimo", 5.0),
];

/// Minimum merged-unit length for this engine (`0.0` = VAD boundaries only).
///
/// Total: an unknown/absent id (`None`) is `0.0`, never a panic — Python
/// `min_segment_seconds` reads the table with a `.get(..., 0.0)` and never
/// raises (N1).
pub fn min_segment_seconds(chunked_engine_id: Option<&str>) -> f64 {
    match chunked_engine_id {
        Some(wanted) => MIN_SEGMENT_SECONDS
            .iter()
            .find(|(id, _)| *id == wanted)
            .map_or(0.0, |(_, seconds)| *seconds),
        None => 0.0,
    }
}

/// D6 engine vocabulary (A3 R1): `"groq-whisper"` verbatim, else
/// `"chat:<chunked_engine or provider_id>"` — the quota ledger's id space.
///
/// Mirrors Python's `or` truthiness exactly: an EMPTY `chunked_engine` falls
/// back to `provider_id`, a whitespace-only value does not (Python treats it
/// as truthy too).
pub fn quota_engine_id(chunked_engine: &str, provider_id: &str) -> String {
    if chunked_engine == GROQ_ENGINE_ID {
        return GROQ_ENGINE_ID.to_owned();
    }
    let fallback = if chunked_engine.is_empty() {
        provider_id
    } else {
        chunked_engine
    };
    format!("chat:{fallback}")
}

/// A3 s1.2 pure resolution at snapshot time: `""` (or garbage) inherits
/// `provider` (incl. `custom`) — never rewritten to a preset id, so the
/// stored value cannot drift; a stored registry preset id (trimmed) or
/// `"groq-whisper"` passes through. Never raises (N1).
pub fn resolve_chunked_engine(config: &Map<String, Value>) -> String {
    if let Some(Value::String(stored)) = config.get("chunked_engine") {
        let text = stored.trim();
        if text == GROQ_ENGINE_ID || is_known_provider(text) {
            return text.to_owned();
        }
    }
    resolve_provider_id(config.get("provider"))
}

/// D5/A6 s3a midpoint trim: keep a word iff its MIDPOINT shifted by the
/// unit's session offset falls INSIDE the unit's own speech span — seams emit
/// each word exactly once across units (NO blind overlap, never fabricated).
///
/// Float operations follow Python's `extract=lambda w: (w.start_ms/1000.0,
/// w.end_ms/1000.0)` path exactly: seconds first, then the midpoint, then
/// the offset add. Both bounds are INCLUSIVE and order is preserved.
pub fn trim_word_timings(
    words: &[WordSpan],
    unit_offset_s: f64,
    speech_start_s: f64,
    speech_end_s: f64,
) -> Vec<WordSpan> {
    words
        .iter()
        .filter(|word| {
            let start = word.start_ms as f64 / 1000.0;
            let end = word.end_ms as f64 / 1000.0;
            let midpoint = (start + end) / 2.0 + unit_offset_s;
            speech_start_s <= midpoint && midpoint <= speech_end_s
        })
        .cloned()
        .collect()
}
