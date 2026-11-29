//! Thread-safe polish span registry (`polish_engine.py::SpanRegistry` mirror).
//!
//! Spans are recorded ONLY after a successful injection (`TyperActor` enforces
//! that order). Any real user keystroke (`FocusGuard` hook callback) or focus
//! change invalidates every active span so `replace-experimental` polish never
//! guesses at shifted caret offsets (D3).

use std::fmt;
use std::sync::{Mutex, MutexGuard};

use wl_domain::{invalidate_spans, latest_valid_span, register_span, TypedSpan, SPAN_TTL_S};

use super::unicode::utf16_units;

#[derive(Debug)]
struct RegistryState {
    spans: Vec<TypedSpan>,
    next_id: u64,
}

impl Default for RegistryState {
    fn default() -> Self {
        Self {
            spans: Vec::new(),
            next_id: 1,
        }
    }
}

/// Session-scoped polish-span registry shared between [`crate::TyperActor`]
/// and [`crate::FocusGuard`].
///
/// D11-clean: `TypedSpan` holds counts/epochs only — zero transcript text is
/// stored or rendered in `Debug`.
#[derive(Default)]
pub struct SpanRegistry {
    state: Mutex<RegistryState>,
}

impl SpanRegistry {
    /// Create an empty registry with 1-based span ids.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record ONE successfully injected emission (post-injection only).
    ///
    /// Computes UTF-16 code units (`char_count` for `SendInput`), Unicode
    /// scalar characters (`length` for `SHIFT+VK_LEFT`), and whitespace word
    /// count; invalidates all prior spans and keeps newest [`wl_domain::SPAN_REGISTRY_CAPACITY`].
    pub fn record_typed(
        &self,
        emission_seq: i64,
        text: &str,
        insertion_mode: &str,
        now_epoch: i64,
    ) -> TypedSpan {
        let mode = if insertion_mode.trim().is_empty() {
            "insert".to_owned()
        } else {
            insertion_mode.to_owned()
        };
        let mut guard = self.lock();
        let span = TypedSpan {
            span_id: guard.next_id,
            emission_seq,
            char_count: utf16_units(text).len(),
            word_count: text.split_whitespace().count(),
            start: 0,
            length: text.chars().count(),
            insertion_mode: mode,
            created_at_epoch: now_epoch,
            valid: true,
        };
        guard.next_id = guard.next_id.saturating_add(1);
        guard.spans = register_span(&guard.spans, span.clone());
        span
    }

    /// Invalidate every stored span (real user keystroke, focus change, restart).
    pub fn invalidate_all(&self) {
        let mut guard = self.lock();
        guard.spans = invalidate_spans(&guard.spans, None, true);
    }

    /// Invalidate one span by `span_id`.
    pub fn invalidate(&self, span_id: u64) {
        let mut guard = self.lock();
        guard.spans = invalidate_spans(&guard.spans, Some(span_id), false);
    }

    /// Newest span still valid and within `ttl_s` (use [`SPAN_TTL_S`] for default).
    pub fn latest_valid(&self, now_epoch: i64, ttl_s: i64) -> Option<TypedSpan> {
        let guard = self.lock();
        latest_valid_span(&guard.spans, now_epoch, ttl_s).cloned()
    }

    /// Convenience lookup using [`SPAN_TTL_S`].
    pub fn latest_valid_default(&self, now_epoch: i64) -> Option<TypedSpan> {
        self.latest_valid(now_epoch, SPAN_TTL_S)
    }

    /// Snapshot of all retained spans (newest first).
    pub fn spans(&self) -> Vec<TypedSpan> {
        self.lock().spans.clone()
    }

    fn lock(&self) -> MutexGuard<'_, RegistryState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl fmt::Debug for SpanRegistry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = self.lock();
        formatter
            .debug_struct("SpanRegistry")
            .field("span_count", &guard.spans.len())
            .field("next_id", &guard.next_id)
            .finish()
    }
}
