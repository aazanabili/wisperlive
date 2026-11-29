//! Application persistence use cases for `quota_state.json` (Phase 25, D6/N1).
//!
//! Pure over [`QuotaStorePort`]: missing, unreadable, invalid UTF-8, or corrupt
//! JSON degrades cleanly to an empty ledger (`empty_ledger()`), never crashing
//! and never fabricating headroom.

use wl_domain::config::ordering::serialize_json;
use wl_domain::quota::{from_state, to_state};
use wl_domain::{ConfigDocument, ParsedConfig, QuotaLedger, Value};

use crate::error::SaveError;
use crate::ports::QuotaStorePort;

/// Load `quota_state.json` through `store`; ANY read/parse error returns `empty_ledger`.
pub fn load_quota_ledger<S: QuotaStorePort + ?Sized>(store: &S) -> QuotaLedger {
    let Ok(Some(bytes)) = store.read_bytes() else {
        return QuotaLedger::default();
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return QuotaLedger::default();
    };
    let Ok(ParsedConfig::Object(doc)) = ConfigDocument::parse_json(text) else {
        return QuotaLedger::default();
    };
    from_state(&Value::Object(doc.raw().clone()))
}

/// Atomically persist `ledger` (`quota_state.json` layout v1, trailing newline).
pub fn save_quota_ledger<S: QuotaStorePort + ?Sized>(
    store: &S,
    ledger: &QuotaLedger,
) -> Result<(), SaveError> {
    let state = Value::Object(to_state(ledger));
    let mut rendered =
        serialize_json(&state).map_err(|err| SaveError::Serialize(err.to_string()))?;
    rendered.push('\n');
    store
        .write_atomic(rendered.as_bytes())
        .map_err(SaveError::from)
}
