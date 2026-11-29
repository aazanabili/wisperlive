//! Notice port: how user-visible failures surface (A6 E3 — a real notice,
//! not a silent log line; Phase 1 sinks are stderr/discard, UI comes later).

use crate::events::DomainEvent;

pub trait NoticePort {
    fn notify(&self, event: &DomainEvent);
}

/// Sink for callers that intentionally drop notices (library embedders).
pub struct DiscardNotices;

impl NoticePort for DiscardNotices {
    fn notify(&self, _event: &DomainEvent) {}
}
