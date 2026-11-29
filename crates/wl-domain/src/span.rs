//! Pure polish-span registry and emission-ordering helpers — Python
//! `dictation_types.py` L233–314 parity (plan `rust-rewrite-phase19-20`).
//!
//! WHY here: every span transition (`register_span`, `invalidate_spans`,
//! `latest_valid_span`, `next_seq`, `validate_emission`) is a pure, total
//! value transformation with zero I/O, zero clocks, and zero transcript text
//! (D11: `TypedSpan` deliberately carries no text field).

use crate::dictation::{EmissionKind, EmissionOut};

/// Maximum spans retained in the session registry (newest-first, drop-oldest).
pub const SPAN_REGISTRY_CAPACITY: usize = 4;

/// Default polish-span time-to-live in seconds (10 min): stale spans never
/// drive select-back replacement.
pub const SPAN_TTL_S: i64 = 600;

/// Registry record for ONE typed emission (Python `TypedSpan` / `PolishSpan`).
///
/// Deliberately carries NO text field (D11): polish operates on text passed
/// explicitly by the caller, and `created_at_epoch` is an injected timestamp
/// (this module never reads a clock).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedSpan {
    /// Unique identifier within the session registry.
    pub span_id: u64,
    /// `EmissionOut::emission_seq` covered by this span.
    pub emission_seq: i64,
    /// UTF-16 code units typed (Win32 `SendInput` accounting).
    pub char_count: usize,
    /// Whitespace-delimited word count (bounded select-back fallback).
    pub word_count: usize,
    /// Offset within the inserted run (`0` = caret insert of whole run).
    pub start: usize,
    /// Unicode scalar character count inserted (`SHIFT+VK_LEFT` × `length`).
    pub length: usize,
    /// `"insert"` or `"replace-experimental"` captured at typing time.
    pub insertion_mode: String,
    /// Epoch seconds supplied by caller's injected clock.
    pub created_at_epoch: i64,
    /// Cleared on newer emission, focus loss, or any real user keystroke.
    pub valid: bool,
}

/// Alias matching Python's `PolishSpan = TypedSpan` contract surface.
pub type PolishSpan = TypedSpan;

/// Add `span` as newest; drop-oldest beyond [`SPAN_REGISTRY_CAPACITY`].
///
/// Registering a newer emission invalidates every earlier span because the
/// caret moved when the new text was typed (never guess at shifted offsets).
pub fn register_span(registry: &[TypedSpan], span: TypedSpan) -> Vec<TypedSpan> {
    let keep = SPAN_REGISTRY_CAPACITY.saturating_sub(1);
    let mut updated = Vec::with_capacity(1 + registry.len().min(keep));
    updated.push(span);
    for prior in registry.iter().take(keep) {
        let mut invalidated = prior.clone();
        invalidated.valid = false;
        updated.push(invalidated);
    }
    updated
}

/// Pure invalidation: `all == true` clears every span; `Some(span_id)` clears
/// the matching span; otherwise returns an unchanged clone.
pub fn invalidate_spans(registry: &[TypedSpan], span_id: Option<u64>, all: bool) -> Vec<TypedSpan> {
    registry
        .iter()
        .map(|span| {
            let mut copy = span.clone();
            if all || span_id == Some(span.span_id) {
                copy.valid = false;
            }
            copy
        })
        .collect()
}

/// Newest span still `valid` AND within `ttl_s` (`None` forces safe-insert).
pub fn latest_valid_span(registry: &[TypedSpan], now_epoch: i64, ttl_s: i64) -> Option<&TypedSpan> {
    registry
        .iter()
        .find(|span| span.valid && now_epoch.saturating_sub(span.created_at_epoch) <= ttl_s)
}

/// Next strictly increasing `emission_seq` (0-based: `next_seq(-1) == 0`; any
/// negative index below `-1` resets safely to `0`).
pub fn next_seq(latest: i64) -> i64 {
    if latest < -1 {
        0
    } else {
        latest.saturating_add(1)
    }
}

/// Pure emission gate: `Phrase` / `PolishInsert` are always structurally valid;
/// a `Correction` may ONLY replace a currently valid span matching `replaces_seq`.
pub fn validate_emission(emission: &EmissionOut, registry: &[TypedSpan]) -> bool {
    match emission.kind {
        EmissionKind::Phrase | EmissionKind::PolishInsert => true,
        EmissionKind::Correction => registry
            .iter()
            .any(|span| span.valid && span.emission_seq == emission.replaces_seq),
    }
}
