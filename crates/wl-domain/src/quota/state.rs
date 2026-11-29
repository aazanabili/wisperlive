//! Persistence seam for the quota ledger (plan §6): SERIALIZATION ONLY — no
//! I/O, no filesystem, no Redis, no live calls. The `quota_store` adapter (a
//! LATER I/O phase) persists this exact `SCHEMA_VERSION = 1` layout to
//! `<config dir>/quota_state.json`. Both fns are re-exported through `super`
//! so `wl_domain::quota` keeps the single export surface (§5).

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use super::{
    empty_ledger, json_i64, units_clamped, EngineQuota, QuotaLedger, QuotaWindow, SCHEMA_VERSION,
};

/// Counters + timestamps ONLY — no transcript, no key material (D11-clean).
pub fn to_state(ledger: &QuotaLedger) -> Map<String, Value> {
    let mut engines = Map::new();
    for (engine_id, engine) in &ledger.engines {
        let mut window_rows = Vec::new();
        for window in &engine.windows {
            let mut row = Map::new();
            row.insert("window_id".into(), Value::String(window.window_id.clone()));
            row.insert("limit".into(), Value::from(window.limit));
            row.insert("used".into(), Value::from(window.used));
            row.insert("reset_at".into(), Value::from(window.reset_at));
            window_rows.push(Value::Object(row));
        }
        let mut row = Map::new();
        row.insert("engine_id".into(), Value::String(engine.engine_id.clone()));
        row.insert("unit".into(), Value::String(engine.unit.clone()));
        row.insert("bill_floor".into(), Value::from(engine.bill_floor));
        row.insert("windows".into(), Value::Array(window_rows));
        engines.insert(engine_id.clone(), Value::Object(row));
    }
    let mut state = Map::new();
    state.insert("version".into(), Value::from(ledger.version));
    state.insert("engines".into(), Value::Object(engines));
    state
}

/// NEVER panics (N1): non-object root → [`empty_ledger`]; a bad `version` →
/// [`SCHEMA_VERSION`]; a bad ENGINE row is dropped, and one bad WINDOW inside
/// it drops that whole row (the load-bearing asymmetry). `used`/`reset_at`/
/// `bill_floor` clamp to ≥ 0; `limit` is kept verbatim (`-1` is meaningful).
pub fn from_state(value: &Value) -> QuotaLedger {
    let Some(root) = value.as_object() else {
        return empty_ledger();
    };
    let version = match root.get("version").and_then(json_i64) {
        Some(found) if found >= 1 => found,
        _ => SCHEMA_VERSION,
    };
    let mut engines = BTreeMap::new();
    if let Some(Value::Object(rows)) = root.get("engines") {
        for (engine_id, row) in rows {
            if let Some(engine) = engine_from_state(engine_id, row) {
                engines.insert(engine_id.clone(), engine);
            }
        }
    }
    QuotaLedger { version, engines }
}

/// One persisted row → `EngineQuota`; ANY malformed row (or malformed window
/// inside it) is dropped instead of sinking the ledger (N1/D5 via `json_i64`).
fn engine_from_state(engine_id: &str, value: &Value) -> Option<EngineQuota> {
    let row = value.as_object()?;
    let unit = row.get("unit")?.as_str()?;
    let bill_floor = json_i64(row.get("bill_floor")?)?;
    let mut windows = Vec::new();
    for window_value in row.get("windows")?.as_array()? {
        let window_row = window_value.as_object()?;
        windows.push(QuotaWindow {
            window_id: window_row.get("window_id")?.as_str()?.to_owned(),
            limit: json_i64(window_row.get("limit")?)?,
            used: units_clamped(json_i64(window_row.get("used")?)?),
            reset_at: units_clamped(json_i64(window_row.get("reset_at")?)?),
        });
    }
    Some(EngineQuota {
        engine_id: engine_id.to_owned(),
        unit: unit.to_owned(),
        bill_floor: units_clamped(bill_floor),
        windows,
    })
}
