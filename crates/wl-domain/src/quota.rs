//! Pure per-engine quota accounting for D6 — NO silent vendor failover
//! (A3 R1 union), Python `quota_ledger.py` parity (plan
//! rust-rewrite-phase15-quota). The clock is ALWAYS injected (`now_epoch`):
//! nothing here reads `std::time`, so expiry is deterministic (purity
//! contract) and every function is total (N1). [`check_admission`] runs
//! BEFORE any bytes leave; a refusal carries the blocking window's raw
//! `reset_at` and this module exposes NO engine-substitution API (vendor
//! substitution is unrepresentable here). Pause is DERIVED from counters,
//! never persisted; every mutation returns a NEW [`QuotaLedger`].
//!
//! Window-kind: `minute`/`requests` windows count DISPATCHES (+1 per
//! charge/admission) while `day` windows count billed units — Gemini RPM
//! admission stays correct when a live caller reserves minutes of audio,
//! and Groq's audio window stays separate from its request-count window.

mod state;

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::groq_wire::GROQ_ENGINE_ID;

pub use state::{from_state, to_state};

/// `quota_state.json` layout version.
pub const SCHEMA_VERSION: i64 = 1;
/// D5/V1 verified minimum billed seconds (Groq's audio floor).
pub const GROQ_BILL_FLOOR_S: i64 = 10;
/// Rolling RPM window — counts DISPATCHES.
pub const WINDOW_MINUTE: &str = "minute";
/// Per-day budget in the engine's unit.
pub const WINDOW_DAY: &str = "day";
/// Daily request count — counts DISPATCHES.
pub const WINDOW_REQUESTS: &str = "requests";
/// Groq's window vocabulary — single source for its profile row.
const GROQ_WINDOWS: &[&str] = &[WINDOW_DAY, WINDOW_REQUESTS];

/// One counter window (A3 s2.5): `limit == -1` = unknown/unlimited (honest
/// until vendor headers teach us — V1b), `reset_at == 0` = unknown reset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaWindow {
    pub window_id: String,
    pub limit: i64,
    pub used: i64,
    pub reset_at: i64,
}

/// Quota profile for one `engine_id`: `unit` is the counting unit,
/// `bill_floor` the per-request minimum (Groq audio = 10 s).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineQuota {
    pub engine_id: String,
    pub unit: String,
    pub bill_floor: i64,
    pub windows: Vec<QuotaWindow>,
}

/// Immutable engine → quota map (A3 s2.5); mutations return NEW ledgers, so
/// UI reads are race-free against worker commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaLedger {
    pub version: i64,
    pub engines: BTreeMap<String, EngineQuota>,
}

/// Pre-dispatch verdict: `ok` + the first blocking window's raw `reset_at`
/// (`0` = unknown reset — an honest blank hint, never a fabricated time).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Admission {
    pub ok: bool,
    pub reset_at: i64,
}

impl Admission {
    /// Consumer-facing `"HH:MM"` hint with an INJECTED UTC offset (D3: never
    /// the OS timezone — Python used ambient host-local `datetime.fromtimestamp`).
    pub fn reset_hint(&self, utc_offset_secs: i32) -> String {
        hhmm_hint(self.reset_at, utc_offset_secs)
    }
}

impl Default for QuotaLedger {
    fn default() -> Self {
        Self {
            version: SCHEMA_VERSION,
            engines: BTreeMap::new(),
        }
    }
}

/// Fresh ledger at [`SCHEMA_VERSION`] with no engines — a function, never a global (no statics).
pub fn empty_ledger() -> QuotaLedger {
    QuotaLedger::default()
}

/// Groq's floor rule (V1, D5): `max(0, bill_floor, ceil(duration_s))` — 9.2 s
/// bills 10, 10.2 s bills 11, `(0.0, 0)` bills 0. Non-finite input bills 0
/// and nothing can raise (N1: negative billing would SHRINK counters).
pub fn billable_units(duration_s: f64, bill_floor: i64) -> i64 {
    if !duration_s.is_finite() {
        return 0;
    }
    let seconds = duration_s.ceil().max(0.0) as i64; // saturating cast
    seconds.max(bill_floor.max(0))
}

/// Minute/request windows count dispatches; day (and unknown) windows count
/// billed units — the seam keeping Groq's two windows independent.
fn is_dispatch_window(window_id: &str) -> bool {
    window_id == WINDOW_MINUTE || window_id == WINDOW_REQUESTS
}

/// Auto-reset a window whose KNOWN reset time has passed (A3 s2.5). The `>=`
/// boundary resets AT the reset second; `reset_at == 0` never expires.
fn expire_window(window: &QuotaWindow, now_epoch: i64) -> QuotaWindow {
    if window.reset_at == 0 || now_epoch < window.reset_at {
        return window.clone();
    }
    let mut expired = window.clone();
    expired.used = 0;
    expired.reset_at = 0;
    expired
}

/// Local `"HH:MM"` reset hint (D3: `utc_offset_secs` is INJECTED, like the
/// clock). `reset_at <= 0` → `""` — an honest blank, never a fabricated time.
pub fn hhmm_hint(reset_at: i64, utc_offset_secs: i32) -> String {
    if reset_at <= 0 {
        return String::new();
    }
    let shifted = reset_at.saturating_add(i64::from(utc_offset_secs));
    let local = shifted.rem_euclid(86_400);
    format!("{:02}:{:02}", local / 3_600, (local % 3_600) / 60)
}

/// Non-negative clamp: negative billing/usage never shrinks counters (N1).
fn units_clamped(value: i64) -> i64 {
    value.max(0)
}

/// D6 pre-flight gate (A3 s2.5), run BEFORE any bytes leave. Unknown engines
/// and `limit == -1` windows never block (the vendor still governs); the
/// FIRST blocking window's `reset_at` wins (stored order is semantic — Groq
/// checks `day` before `requests`). Never panics (N1).
pub fn check_admission(
    ledger: &QuotaLedger,
    engine_id: &str,
    requested_units: i64,
    now_epoch: i64,
) -> Admission {
    let Some(engine) = ledger.engines.get(engine_id) else {
        return Admission {
            ok: true,
            reset_at: 0,
        };
    };
    let requested = units_clamped(requested_units);
    for window in &engine.windows {
        let window = expire_window(window, now_epoch);
        if window.limit < 0 {
            continue; // unknown/unlimited: never blocks
        }
        let dispatch = is_dispatch_window(&window.window_id);
        let delta = if dispatch { 1 } else { requested };
        // `used >= limit` also blocks a `limit == 0` window even at `requested == 0`.
        if window.used >= window.limit || window.used.saturating_add(delta) > window.limit {
            return Admission {
                ok: false,
                reset_at: window.reset_at,
            };
        }
    }
    Admission {
        ok: true,
        reset_at: 0,
    }
}

/// Commit `units` (A6 s6.2): on success AND on an unknown post-send outcome —
/// billing reality is unknown, so it is conservatively counted as consumed,
/// never pretended free. An unknown engine leaves the ledger unchanged.
pub fn charge(ledger: &QuotaLedger, engine_id: &str, units: i64, now_epoch: i64) -> QuotaLedger {
    let Some(engine) = ledger.engines.get(engine_id) else {
        return ledger.clone();
    };
    let amount = units_clamped(units);
    let mut windows = engine.windows.clone();
    for w in &mut windows {
        *w = expire_window(w, now_epoch);
        let dispatch = is_dispatch_window(&w.window_id);
        w.used = w.used.saturating_add(if dispatch { 1 } else { amount });
    }
    let mut updated = engine.clone();
    updated.windows = windows;
    with_engine(ledger, engine_id, updated)
}

/// Vendor headers are AUTHORITATIVE but never LOWER than our local count
/// (`max(local, vendor)`, A3 s2.5); `reset_at <= 0` keeps the locally known
/// reset. Unknown engine/window → unchanged. Deliberately does NOT expire
/// first — it compares against the RAW local window (Python parity pin).
pub fn record_vendor_usage(
    ledger: &QuotaLedger,
    engine_id: &str,
    window_id: &str,
    used: i64,
    reset_at: i64,
) -> QuotaLedger {
    let Some(engine) = ledger.engines.get(engine_id) else {
        return ledger.clone();
    };
    let authoritative = units_clamped(used);
    let mut windows = engine.windows.clone();
    for w in &mut windows {
        if w.window_id == window_id {
            w.used = w.used.max(authoritative);
            w.reset_at = if reset_at > 0 { reset_at } else { w.reset_at };
        }
    }
    let mut updated = engine.clone();
    updated.windows = windows;
    with_engine(ledger, engine_id, updated)
}

/// A6 s6.2: on HTTP 429 / vendor limit every BUDGETED window saturates at its
/// limit until `until` (`until <= 0` keeps each known reset); unknown-limit
/// windows keep only their expiry — a 429 never invents a local budget, so an
/// engine with only unknown-limit windows stays unlimited.
pub fn mark_exhausted(
    ledger: &QuotaLedger,
    engine_id: &str,
    until: i64,
    now_epoch: i64,
) -> QuotaLedger {
    let Some(engine) = ledger.engines.get(engine_id) else {
        return ledger.clone();
    };
    let mut windows = engine.windows.clone();
    for w in &mut windows {
        *w = expire_window(w, now_epoch);
        if w.limit < 0 {
            continue; // unknown budget: never invent one locally
        }
        w.used = w.used.max(w.limit);
        w.reset_at = if until > 0 { until } else { w.reset_at };
    }
    let mut updated = engine.clone();
    updated.windows = windows;
    with_engine(ledger, engine_id, updated)
}

/// Visible remaining budget (D6 countdown): minimum of `limit - used` across
/// budgeted windows AFTER the expiry reset; `-1` = unknown/unlimited (the UI
/// renders an honest blank, never a fabricated percentage).
pub fn remaining(ledger: &QuotaLedger, engine_id: &str, now_epoch: i64) -> i64 {
    let Some(engine) = ledger.engines.get(engine_id) else {
        return -1;
    };
    let mut lowest: Option<i64> = None;
    for window in &engine.windows {
        let window = expire_window(window, now_epoch);
        if window.limit < 0 {
            continue;
        }
        let left = window.limit.saturating_sub(window.used);
        lowest = Some(lowest.map_or(left, |current| current.min(left)));
    }
    lowest.map_or(-1, |budget| budget.max(0))
}

/// DERIVED pause state — never persisted (A3 s2.5): a budgeted window sits at
/// or over its limit and its reset is unknown (`0`) or still in the future.
/// Unknown engine → `false` (the vendor still governs).
pub fn engine_paused(ledger: &QuotaLedger, engine_id: &str, now_epoch: i64) -> bool {
    let Some(engine) = ledger.engines.get(engine_id) else {
        return false;
    };
    engine.windows.iter().any(|window| {
        let window = expire_window(window, now_epoch);
        window.limit >= 0
            && window.used >= window.limit
            && (window.reset_at == 0 || window.reset_at > now_epoch)
    })
}

/// Construction point for dispatch wiring (engine vocabulary per A3 R1):
/// `groq-whisper` → audio_seconds + the verified 10 s floor + `day`/`requests`;
/// `gemini-live`/`openai-realtime` → audio `minute`/`day`; `chat:*`/`cleanup:*`
/// → request `minute`/`day`; anything else (local, `preset:*`, unknown) → one
/// `day` window. Limits are `-1` (unknown until a vendor 429 teaches us — V1b)
/// unless `limit_overrides` carries a positive integer under
/// `"<engine_id>.<window_id>"` (M23: bool/float/≤0 rejected — N1).
pub fn default_engine_quota(engine_id: &str, limit_overrides: &Map<String, Value>) -> EngineQuota {
    let (unit, bill_floor, window_ids): (&str, i64, &[&str]) = if engine_id == GROQ_ENGINE_ID {
        ("audio_seconds", GROQ_BILL_FLOOR_S, GROQ_WINDOWS)
    } else if engine_id == "gemini-live" || engine_id == "openai-realtime" {
        ("audio_seconds", 0, &[WINDOW_MINUTE, WINDOW_DAY])
    } else if engine_id.starts_with("chat:") || engine_id.starts_with("cleanup:") {
        ("requests", 0, &[WINDOW_MINUTE, WINDOW_DAY])
    } else {
        ("requests", 0, &[WINDOW_DAY])
    };
    let windows = window_ids
        .iter()
        .map(|window_id| QuotaWindow {
            window_id: (*window_id).to_owned(),
            limit: limit_override(limit_overrides, engine_id, window_id),
            used: 0,
            reset_at: 0,
        })
        .collect();
    EngineQuota {
        engine_id: engine_id.to_owned(),
        unit: unit.to_owned(),
        bill_floor,
        windows,
    }
}

/// One `"<engine_id>.<window_id>"` override: a positive JSON integer only —
/// `bool` and float representations are rejected (M23, N1); anything else is
/// `-1` (unknown until vendor headers say otherwise — V1b).
fn limit_override(overrides: &Map<String, Value>, engine_id: &str, window_id: &str) -> i64 {
    let key = format!("{engine_id}.{window_id}");
    match overrides.get(&key).and_then(json_i64) {
        Some(limit) if limit > 0 => limit,
        _ => -1,
    }
}

/// Rebuild the ledger with ONE engine row replaced (keyed by the LOOKUP id,
/// exactly like Python's `engines[engine_id] = ...`), preserving `version`.
fn with_engine(ledger: &QuotaLedger, engine_id: &str, engine: EngineQuota) -> QuotaLedger {
    let mut updated = ledger.clone();
    updated.engines.insert(engine_id.to_owned(), engine);
    updated
}

/// Integer-acceptance pin (N1): Python `isinstance(x, int)` — serde_json
/// float representations and `Value::Bool` are rejected the same way; a
/// `u64` above `i64::MAX` yields `None` from `as_i64` (D5).
fn json_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) if number.is_i64() || number.is_u64() => number.as_i64(),
        _ => None,
    }
}
