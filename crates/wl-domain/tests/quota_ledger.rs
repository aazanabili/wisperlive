//! A6 §8 test-vector matrix for `wl_domain::quota` — Tier 3, QA-owned,
//! mirroring `test_quota_ledger.py` class-for-class (plan
//! rust-rewrite-phase15-quota).
//!
//! Three claims this file exists to prove:
//!
//! 1. **The module NEVER reads a clock.** A static token gate runs over the
//!    COMMENT-STRIPPED `src/quota.rs` + `src/quota/state.rs` (the Rust analog
//!    of the Python AST purity test), self-validated so a broken stripper
//!    cannot make the gate pass vacuously — plus live vectors where an
//!    ambient wall-clock read would flip the verdict.
//! 2. **A refusal NEVER names another engine.** `Admission` is exhaustively
//!    destructured (a third field would fail to compile), the refusal carries
//!    only the BLOCKING window's own `reset_at`, and the public API surface is
//!    pinned to the documented ledger set with no substitution entry point.
//! 3. **`from_state` NEVER panics on garbage.** The corrupt-state matrix
//!    degrades exactly per proposal §6.2: drop the bad row, never the ledger.
//!
//! Test-only file: no production Rust edit, no manifest edit, no network, no
//! `--features whisper`. The only I/O in this file is reading the two unit
//! sources (and the crate manifest) for the static gates — the module under
//! test itself stays pure.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{json, Map, Value};
use wl_domain::groq_wire::GROQ_ENGINE_ID;
use wl_domain::quota::{
    billable_units, charge, check_admission, default_engine_quota, empty_ledger, engine_paused,
    from_state, hhmm_hint, mark_exhausted, record_vendor_usage, remaining, to_state, Admission,
    EngineQuota, QuotaLedger, QuotaWindow, GROQ_BILL_FLOOR_S, SCHEMA_VERSION, WINDOW_DAY,
    WINDOW_MINUTE, WINDOW_REQUESTS,
};

// ---------------------------------------------------------------- helpers --

/// `test_quota_ledger.py::_ledger`: one engine, limits via `"<id>.<window>"`.
fn ledger_for(engine_id: &str, overrides: &[(&str, i64)]) -> QuotaLedger {
    QuotaLedger {
        version: SCHEMA_VERSION,
        engines: BTreeMap::from([(
            engine_id.to_owned(),
            default_engine_quota(engine_id, &overrides_map(engine_id, overrides)),
        )]),
    }
}

fn overrides_map(engine_id: &str, overrides: &[(&str, i64)]) -> Map<String, Value> {
    let mut map = Map::new();
    for (window_id, limit) in overrides {
        map.insert(format!("{engine_id}.{window_id}"), json!(*limit));
    }
    map
}

/// Directly-built engine row for vectors Python constructs with dataclasses.
fn ledger_with_windows(
    engine_id: &str,
    unit: &str,
    bill_floor: i64,
    windows: &[QuotaWindow],
) -> QuotaLedger {
    QuotaLedger {
        version: SCHEMA_VERSION,
        engines: BTreeMap::from([(
            engine_id.to_owned(),
            EngineQuota {
                engine_id: engine_id.to_owned(),
                unit: unit.to_owned(),
                bill_floor,
                windows: windows.to_vec(),
            },
        )]),
    }
}

fn window_ids(quota: &EngineQuota) -> Vec<&str> {
    quota
        .windows
        .iter()
        .map(|window| window.window_id.as_str())
        .collect()
}

fn named_set(items: &[&str]) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    for item in items {
        set.insert((*item).to_owned());
    }
    set
}

fn load_raw(relative: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("QA gate cannot read {relative}: {error}; path={path:?}"))
}

/// Strip `//`-line, `///`/`//!`-doc and `/* */`-block comments while keeping
/// string literals intact, so the purity gate only ever scans executable code
/// (the Python gate walks AST nodes, skipping docstrings the same way).
fn strip_comments(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    let mut in_string: Option<char> = None;
    let mut block_depth: usize = 0;
    while let Some(current) = chars.next() {
        if block_depth > 0 {
            if current == '/' && chars.peek() == Some(&'/') {
                chars.next();
                block_depth += 1;
            } else if current == '*' && chars.peek() == Some(&'/') {
                chars.next();
                block_depth -= 1;
            }
            continue;
        }
        if let Some(quote) = in_string {
            out.push(current);
            if current == '\\' {
                if let Some(escaped) = chars.next() {
                    out.push(escaped);
                }
            } else if current == quote {
                in_string = None;
            }
            continue;
        }
        if current == '"' || current == '\'' {
            in_string = Some(current);
            out.push(current);
            continue;
        }
        if current == '/' {
            if chars.peek() == Some(&'/') {
                for rest in chars.by_ref() {
                    if rest == '\n' {
                        out.push('\n');
                        break;
                    }
                }
                continue;
            }
            if chars.peek() == Some(&'*') {
                chars.next();
                block_depth = 1;
                continue;
            }
        }
        out.push(current);
    }
    out
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Whole-token search (`"time"` must not match inside `timeout`).
fn find_token(source: &str, token: &str) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut from = 0;
    while from <= source.len() {
        let offset = source.get(from..)?.find(token)?;
        let start = from + offset;
        let end = start + token.len();
        let before_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
        let after_ok = end >= bytes.len() || !is_ident_byte(bytes[end]);
        if before_ok && after_ok {
            return Some(start);
        }
        from = end.max(start + 1);
    }
    None
}

fn count_occurrences(source: &str, needle: &str) -> usize {
    let mut count = 0;
    let mut from = 0;
    while let Some(offset) = source.get(from..).and_then(|tail| tail.find(needle)) {
        count += 1;
        from += offset + needle.len();
    }
    count
}

/// Every identifier declared right after `keyword` (e.g. `"pub fn "`).
fn identifiers_after(source: &str, keyword: &str) -> BTreeSet<String> {
    let bytes = source.as_bytes();
    let mut found = BTreeSet::new();
    let mut from = 0;
    while let Some(offset) = source.get(from..).and_then(|tail| tail.find(keyword)) {
        let start = from + offset + keyword.len();
        let mut end = start;
        while end < bytes.len() && is_ident_byte(bytes[end]) {
            end += 1;
        }
        if end > start {
            found.insert(source[start..end].to_owned());
        }
        from = start; // resume right after the keyword
    }
    found
}

fn collect_keys(value: &Value, keys: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            for (key, nested) in map {
                keys.insert(key.clone());
                // The `engines` map is keyed by ENGINE ID — data, not a field
                // name — so those keys are skipped while their contents are
                // still swept for forbidden field names.
                if key.as_str() == "engines" {
                    if let Value::Object(engine_rows) = nested {
                        for row in engine_rows.values() {
                            collect_keys(row, keys);
                        }
                        continue;
                    }
                }
                collect_keys(nested, keys);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_keys(item, keys);
            }
        }
        _ => {}
    }
}

/// Every ledger `from_state` hands back must be well-formed (§6.2 clamps).
fn assert_well_formed(ledger: &QuotaLedger, label: &str) {
    let version = ledger.version;
    assert!(
        version >= 1,
        "{label}: schema version must be >= 1, got {version}"
    );
    for (engine_id, engine) in &ledger.engines {
        let floor = engine.bill_floor;
        assert!(
            floor >= 0,
            "{label} / {engine_id}: negative bill_floor {floor}"
        );
        for window in &engine.windows {
            let used = window.used;
            let reset_at = window.reset_at;
            assert!(used >= 0, "{label} / {engine_id}: negative used {used}");
            assert!(
                reset_at >= 0,
                "{label} / {engine_id}: negative reset_at {reset_at}"
            );
        }
    }
}

// ------------------------------------------------- 1. floor math (V1 / D5) --

#[test]
fn test_ten_second_floor_math() {
    // (duration, floor, expected) — Groq bills max(10 s, ceil(duration)).
    let cases: [(f64, i64, i64); 9] = [
        (0.0, 10, 10), // floor applies even at zero duration
        (0.1, 10, 10), // any positive tail hits the floor
        (9.2, 10, 10),
        (9.999, 10, 10),
        (10.0, 10, 10),
        (10.2, 10, 11), // ceil above the floor
        (11.0, 10, 11),
        (59.5, 10, 60),
        (0.0, 0, 0), // documented (0, 0) case bills nothing
    ];
    for (duration, floor, expected) in cases {
        assert_eq!(
            billable_units(duration, floor),
            expected,
            "duration={duration}"
        );
    }
    assert_eq!(GROQ_BILL_FLOOR_S, 10);
}

#[test]
fn test_garbage_never_bills_negative_or_panics() {
    // Python's None / "x" / object() inputs are unrepresentable (D1); the
    // representable garbage vectors are all total and non-negative (N1).
    for duration in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(billable_units(duration, 10), 0, "non-finite must bill 0");
    }
    assert_eq!(billable_units(-3.0, 0), 0); // negative billing never shrinks
    assert_eq!(billable_units(-3.0, 5), 5); // floor still enforced
    assert_eq!(billable_units(0.0, -7), 0); // a negative floor never lowers 0
                                            // D4 divergence: `f64 as i64` saturates where Python keeps unbounded ints.
    assert_eq!(billable_units(1e300, 10), i64::MAX);
}

#[test]
fn test_groq_profile_pins_the_floor() {
    let quota = default_engine_quota(GROQ_ENGINE_ID, &Map::new());
    assert_eq!(quota.unit, "audio_seconds");
    assert_eq!(quota.bill_floor, GROQ_BILL_FLOOR_S);
    // the id rule lives in `groq_wire`, never re-typed here
    assert_eq!(GROQ_ENGINE_ID, "groq-whisper");
    assert_eq!(quota, default_engine_quota("groq-whisper", &Map::new()));
}

// ------------------------------------------- 2. window kind + A3 profiles --

#[test]
fn test_engine_profiles_match_the_a3_vocabulary() {
    let groq = default_engine_quota(GROQ_ENGINE_ID, &Map::new());
    assert_eq!(window_ids(&groq), [WINDOW_DAY, WINDOW_REQUESTS]);
    for engine in ["gemini-live", "openai-realtime"] {
        let quota = default_engine_quota(engine, &Map::new());
        assert_eq!(quota.unit, "audio_seconds");
        assert_eq!(quota.bill_floor, 0);
        assert_eq!(window_ids(&quota), [WINDOW_MINUTE, WINDOW_DAY]);
    }
    for engine in ["chat:openai", "cleanup:groq"] {
        let quota = default_engine_quota(engine, &Map::new());
        assert_eq!(quota.unit, "requests");
        assert_eq!(window_ids(&quota), [WINDOW_MINUTE, WINDOW_DAY]);
    }
    for engine in ["local", "preset:x", "totally-unknown"] {
        let quota = default_engine_quota(engine, &Map::new());
        assert_eq!(quota.unit, "requests");
        assert_eq!(window_ids(&quota), [WINDOW_DAY]);
    }
}

#[test]
fn test_unknown_limits_are_honest_minus_one() {
    for engine in [GROQ_ENGINE_ID, "gemini-live", "chat:openai", "local"] {
        let quota = default_engine_quota(engine, &Map::new());
        assert!(
            quota.windows.iter().all(|window| window.limit == -1),
            "{engine}: unknown limits must be -1 until vendor headers teach us"
        );
        assert!(quota
            .windows
            .iter()
            .all(|window| window.used == 0 && window.reset_at == 0));
    }
}

#[test]
fn test_quota_limits_overrides_apply_only_to_valid_positive_ints() {
    let mut map = Map::new();
    map.insert("groq-whisper.day".to_owned(), json!(100));
    map.insert("groq-whisper.requests".to_owned(), json!(true)); // bool is not a limit (M23)
    map.insert("groq-whisper.minute".to_owned(), json!(100.0)); // float repr rejected (M23)
    map.insert("groq-whisper.other".to_owned(), json!(-5)); // wrong window id
    map.insert("other.day".to_owned(), json!(7)); // other engine untouched
    let quota = default_engine_quota(GROQ_ENGINE_ID, &map);
    let mut by_id: BTreeMap<&str, i64> = BTreeMap::new();
    for window in &quota.windows {
        by_id.insert(window.window_id.as_str(), window.limit);
    }
    assert_eq!(
        by_id,
        BTreeMap::from([(WINDOW_DAY, 100), (WINDOW_REQUESTS, -1)])
    );
    // zero / negative overrides degrade to unknown (V1b)
    let mut degenerate = Map::new();
    degenerate.insert("chat:openai.minute".to_owned(), json!(0));
    degenerate.insert("chat:openai.day".to_owned(), json!(-9));
    let quota = default_engine_quota("chat:openai", &degenerate);
    assert!(quota.windows.iter().all(|window| window.limit == -1));
    // a non-map override payload is unrepresentable here (D1) — the empty map
    // is the same degrade-to-unknown path Python takes for `"junk"`.
    assert!(default_engine_quota(GROQ_ENGINE_ID, &Map::new())
        .windows
        .iter()
        .all(|window| window.limit == -1));
}

// ------------------------------------------------------- 3. admission gate --

#[test]
fn test_unknown_engine_or_unlimited_never_blocks_locally() {
    assert!(check_admission(&empty_ledger(), "anything", 10, 0).ok);
    assert!(check_admission(&ledger_for(GROQ_ENGINE_ID, &[]), "local", 999, 0).ok);
    // all windows unknown-limit: the vendor still governs, we never block
    assert!(check_admission(&ledger_for(GROQ_ENGINE_ID, &[]), GROQ_ENGINE_ID, 999_999, 0).ok);
    // negative requested units clamp to 0 (N1) and can never force a refusal
    assert!(
        check_admission(
            &ledger_for("chat:openai", &[("day", 5)]),
            "chat:openai",
            -100,
            0
        )
        .ok
    );
}

#[test]
fn test_dispatch_windows_count_one_per_request_not_units() {
    let mut ledger = ledger_for("chat:openai", &[("minute", 2)]);
    assert!(check_admission(&ledger, "chat:openai", 999, 1_000).ok);
    ledger = charge(&ledger, "chat:openai", 999, 1_000);
    let quota = ledger.engines.get("chat:openai").expect("row exists");
    let minute = quota
        .windows
        .iter()
        .find(|window| window.window_id == WINDOW_MINUTE)
        .expect("minute window");
    let day = quota
        .windows
        .iter()
        .find(|window| window.window_id == WINDOW_DAY)
        .expect("day window");
    assert_eq!(minute.used, 1); // dispatch counted once…
    assert_eq!(day.used, 999); // …day window counted the units
    assert!(check_admission(&ledger, "chat:openai", 999, 1_000).ok); // 1 + 1 <= 2
    let ledger = charge(&ledger, "chat:openai", 999, 1_000);
    assert!(!check_admission(&ledger, "chat:openai", 1, 1_000).ok); // minute full
}

#[test]
fn test_budgeted_window_blocks_at_and_over_limit() {
    let now = 5_000;
    // dispatch window: blocks AT the limit once charged
    let mut ledger = ledger_for("chat:openai", &[("minute", 1)]);
    assert!(check_admission(&ledger, "chat:openai", 1, now).ok);
    ledger = charge(&ledger, "chat:openai", 1, now);
    assert!(!check_admission(&ledger, "chat:openai", 1, now).ok);
    // day window: blocks when the request WOULD exceed, then at used >= limit
    let ledger = ledger_for("chat:openai", &[("day", 10)]);
    assert!(check_admission(&ledger, "chat:openai", 10, now).ok);
    assert!(!check_admission(&ledger, "chat:openai", 11, now).ok);
    let ledger = charge(&ledger, "chat:openai", 10, now);
    assert!(!check_admission(&ledger, "chat:openai", 1, now).ok);
}

#[test]
fn test_zero_limit_window_blocks_unconditionally() {
    // `used >= limit` arm: a budget of 0 blocks even an empty request.
    let ledger = ledger_with_windows(
        "chat:openai",
        "requests",
        0,
        &[QuotaWindow {
            window_id: WINDOW_MINUTE.to_owned(),
            limit: 0,
            used: 0,
            reset_at: 0,
        }],
    );
    assert!(!check_admission(&ledger, "chat:openai", 0, 0).ok);
    assert!(!check_admission(&ledger, "chat:openai", 1, 0).ok);
    assert!(engine_paused(&ledger, "chat:openai", 0));
}

#[test]
fn test_reserve_is_atomic_against_racing_admissions() {
    // A6 s6.2: two sequential check→charge pairs under budget-of-one must NOT
    // both pass — the second admission sees the first one's charge.
    let mut ledger = ledger_for(GROQ_ENGINE_ID, &[("requests", 1)]);
    let first = check_admission(&ledger, GROQ_ENGINE_ID, 10, 1_000);
    assert!(first.ok);
    ledger = charge(&ledger, GROQ_ENGINE_ID, 10, 1_000); // reserve
    let second = check_admission(&ledger, GROQ_ENGINE_ID, 10, 1_000);
    assert!(!second.ok);
}

#[test]
fn test_reserve_pair_under_one_mutex_has_exactly_one_winner() {
    // Binding integration rule (§4.4): when shared across threads the ledger
    // sits behind ONE Mutex held across check_admission + charge.
    use std::sync::{Arc, Mutex};

    let ledger = Arc::new(Mutex::new(ledger_for(GROQ_ENGINE_ID, &[("requests", 1)])));
    let mut handles = Vec::new();
    for _ in 0..8 {
        let ledger = Arc::clone(&ledger);
        handles.push(std::thread::spawn(move || {
            let mut guard = ledger.lock().expect("ledger lock poisoned");
            let admission = check_admission(&guard, GROQ_ENGINE_ID, 10, 1_000);
            if !admission.ok {
                return 0;
            }
            let updated = charge(&guard, GROQ_ENGINE_ID, 10, 1_000);
            *guard = updated;
            1
        }));
    }
    let winners: usize = handles
        .into_iter()
        .map(|handle| handle.join().expect("reserve thread panicked"))
        .sum();
    assert_eq!(winners, 1, "budget-of-one admits exactly one reserver");
    let final_ledger = ledger.lock().expect("ledger lock poisoned");
    assert!(!check_admission(&final_ledger, GROQ_ENGINE_ID, 1, 1_000).ok);
}

#[test]
fn test_expired_window_resets_from_the_injected_clock() {
    let mut ledger = ledger_for("chat:openai", &[("minute", 1)]);
    ledger = charge(&ledger, "chat:openai", 1, 1_000);
    assert!(!check_admission(&ledger, "chat:openai", 1, 1_500).ok);
    // reset_at unknown (0): stays blocked forever — honest, vendor must teach us
    assert!(!check_admission(&ledger, "chat:openai", 1, 9_999_999).ok);
    assert!(engine_paused(&ledger, "chat:openai", 9_999_999));
}

#[test]
fn test_known_reset_time_expires_the_window() {
    let ledger = ledger_with_windows(
        "chat:openai",
        "requests",
        0,
        &[QuotaWindow {
            window_id: WINDOW_MINUTE.to_owned(),
            limit: 1,
            used: 1,
            reset_at: 2_000,
        }],
    );
    assert!(!check_admission(&ledger, "chat:openai", 1, 1_999).ok);
    // exhausted with a KNOWN future reset => paused (Python `engine_paused`)
    assert!(engine_paused(&ledger, "chat:openai", 1_999));
    assert!(check_admission(&ledger, "chat:openai", 1, 2_000).ok); // >= boundary: resets AT 2000
    assert!(check_admission(&ledger, "chat:openai", 1, 2_001).ok);
    assert!(!engine_paused(&ledger, "chat:openai", 2_000)); // expired => unpaused
}

#[test]
fn test_first_blocking_window_wins_the_reset_hint() {
    // Stored order is semantic: groq checks `day` BEFORE `requests`.
    let mut ledger = ledger_for(GROQ_ENGINE_ID, &[("day", 10), ("requests", 1)]);
    ledger = charge(&ledger, GROQ_ENGINE_ID, 10, 1_000); // day 10/10, requests 1/1
    ledger = record_vendor_usage(&ledger, GROQ_ENGINE_ID, WINDOW_DAY, 10, 5_000);
    ledger = record_vendor_usage(&ledger, GROQ_ENGINE_ID, WINDOW_REQUESTS, 1, 9_000);
    let refusal = check_admission(&ledger, GROQ_ENGINE_ID, 1, 1_000);
    assert!(!refusal.ok);
    assert_eq!(refusal.reset_at, 5_000); // the FIRST blocking window's reset
}

// ------------------------------------------- 4. exhaustion, hints, vendors --

#[test]
fn test_mark_exhausted_zeroes_remaining_until_the_reset() {
    let mut ledger = ledger_for(GROQ_ENGINE_ID, &[("day", 30)]);
    ledger = mark_exhausted(&ledger, GROQ_ENGINE_ID, 7_000, 1_000);
    assert_eq!(remaining(&ledger, GROQ_ENGINE_ID, 1_000), 0);
    assert!(engine_paused(&ledger, GROQ_ENGINE_ID, 1_000));
    let refusal = check_admission(&ledger, GROQ_ENGINE_ID, 1, 1_000);
    assert!(!refusal.ok);
    assert_eq!(refusal.reset_at, 7_000);
    // D3: the hint is built from an INJECTED UTC offset (never the OS tz).
    assert_eq!(refusal.reset_hint(0), "01:56");
    assert_eq!(hhmm_hint(7_000, 0), "01:56");
    // after the KNOWN reset the window auto-expires (injected clock only)
    assert!(!engine_paused(&ledger, GROQ_ENGINE_ID, 7_000));
    assert!(check_admission(&ledger, GROQ_ENGINE_ID, 1, 7_000).ok);
    assert_eq!(remaining(&ledger, GROQ_ENGINE_ID, 7_000), 30);
}

#[test]
fn test_unknown_reset_hint_is_honest_blank() {
    let mut ledger = ledger_for(GROQ_ENGINE_ID, &[("day", 10)]);
    ledger = mark_exhausted(&ledger, GROQ_ENGINE_ID, 0, 1_000);
    let refusal = check_admission(&ledger, GROQ_ENGINE_ID, 1, 1_000);
    assert!(!refusal.ok);
    assert_eq!(refusal.reset_at, 0);
    assert_eq!(refusal.reset_hint(0), ""); // never a fabricated time
    assert_eq!(hhmm_hint(0, 0), "");
    assert_eq!(hhmm_hint(-5, 3_600), "");
    // an engine with ONLY unknown-limit windows stays unlimited after a 429:
    // vendor truth is unknown, so we never invent a local budget.
    let base = ledger_for("local", &[]);
    let unknown_only = mark_exhausted(&base, "local", 999, 1);
    assert_eq!(unknown_only, base); // untouched: no budget was invented
    assert!(check_admission(&unknown_only, "local", 1, 1).ok);
}

#[test]
fn test_remaining_and_paused_for_unknown_engine() {
    assert_eq!(remaining(&empty_ledger(), "nope", 0), -1);
    assert!(!engine_paused(&empty_ledger(), "nope", 0));
    // an unknown budget renders -1 (UI shows an honest blank, never a percent)
    assert_eq!(remaining(&ledger_for("local", &[]), "local", 0), -1);
    assert!(!engine_paused(&ledger_for("local", &[]), "local", 0));
}

#[test]
fn test_record_vendor_usage_never_lowers_local_counts() {
    let mut ledger = ledger_for(GROQ_ENGINE_ID, &[("day", 100)]);
    ledger = charge(&ledger, GROQ_ENGINE_ID, 40, 1_000);
    // a LOWER vendor number must not shrink our local count
    let lower = record_vendor_usage(&ledger, GROQ_ENGINE_ID, WINDOW_DAY, 5, 0);
    let day = lower
        .engines
        .get(GROQ_ENGINE_ID)
        .expect("row exists")
        .windows
        .iter()
        .find(|window| window.window_id == WINDOW_DAY)
        .expect("day window");
    assert_eq!(day.used, 40);
    assert_eq!(day.reset_at, 0); // reset_at <= 0 keeps the locally known reset
                                 // a HIGHER vendor number wins, with its authoritative reset
    let higher = record_vendor_usage(&ledger, GROQ_ENGINE_ID, WINDOW_DAY, 80, 6_000);
    let day = higher
        .engines
        .get(GROQ_ENGINE_ID)
        .expect("row exists")
        .windows
        .iter()
        .find(|window| window.window_id == WINDOW_DAY)
        .expect("day window");
    assert_eq!(day.used, 80);
    assert_eq!(day.reset_at, 6_000);
    // reset <= 0 keeps the previously taught reset; negative used clamps to 0
    let keep = record_vendor_usage(&higher, GROQ_ENGINE_ID, WINDOW_DAY, -50, 0);
    let day = keep
        .engines
        .get(GROQ_ENGINE_ID)
        .expect("row exists")
        .windows
        .iter()
        .find(|window| window.window_id == WINDOW_DAY)
        .expect("day window");
    assert_eq!(day.used, 80);
    assert_eq!(day.reset_at, 6_000);
    // unknown engine / unknown window id => unchanged (N1)
    assert_eq!(
        record_vendor_usage(&ledger, "nope", WINDOW_DAY, 1, 1),
        ledger
    );
    assert_eq!(
        record_vendor_usage(&ledger, GROQ_ENGINE_ID, "hour", 1, 1),
        ledger
    );
}

#[test]
fn test_expiry_ordering_parity_pins() {
    // One over-consumed window whose reset time is in the PAST: each op's
    // `_expire`-first vs raw comparison is observable in the result.
    let base = ledger_with_windows(
        GROQ_ENGINE_ID,
        "audio_seconds",
        GROQ_BILL_FLOOR_S,
        &[QuotaWindow {
            window_id: WINDOW_DAY.to_owned(),
            limit: 30,
            used: 40,
            reset_at: 1,
        }],
    );
    // remaining expires FIRST: 30 - 0 = 30 (a raw compare would report 0)
    assert_eq!(remaining(&base, GROQ_ENGINE_ID, 1_000), 30);
    // charge expires FIRST: 0 + 10 = 10 (a raw compare would report 50)
    let charged = charge(&base, GROQ_ENGINE_ID, 10, 1_000);
    let charged_day = charged
        .engines
        .get(GROQ_ENGINE_ID)
        .expect("row exists")
        .windows
        .first()
        .expect("window");
    assert_eq!(charged_day.used, 10);
    // mark_exhausted expires FIRST, then saturates to the limit: max(0, 30)
    // (a raw compare would report max(40, 30) = 40)
    let exhausted = mark_exhausted(&base, GROQ_ENGINE_ID, 0, 1_000);
    let exhausted_day = exhausted
        .engines
        .get(GROQ_ENGINE_ID)
        .expect("row exists")
        .windows
        .first()
        .expect("window");
    assert_eq!(exhausted_day.used, 30);
    assert_eq!(exhausted_day.reset_at, 0);
    // record_vendor_usage deliberately does NOT expire first (Python line 188
    // compares against the RAW window): max(40, 10) = 40, not 10.
    let vendored = record_vendor_usage(&base, GROQ_ENGINE_ID, WINDOW_DAY, 10, 0);
    let vendored_day = vendored
        .engines
        .get(GROQ_ENGINE_ID)
        .expect("row exists")
        .windows
        .first()
        .expect("window");
    assert_eq!(vendored_day.used, 40);
    assert_eq!(vendored_day.reset_at, 1); // vendor reset <= 0 keeps the local one
                                          // the receiver of every op stays byte-identical
    assert_eq!(
        base.engines
            .get(GROQ_ENGINE_ID)
            .expect("row exists")
            .windows[0],
        QuotaWindow {
            window_id: WINDOW_DAY.to_owned(),
            limit: 30,
            used: 40,
            reset_at: 1,
        }
    );
}

// ------------------------------------------------------- 5. state round-trip --

#[test]
fn test_round_trip_preserves_counters_and_pins_schema() {
    let mut ledger = ledger_for(GROQ_ENGINE_ID, &[("day", 500)]);
    ledger = charge(&ledger, GROQ_ENGINE_ID, 120, 1_000);
    let state = to_state(&ledger);
    assert_eq!(state.get("version"), Some(&Value::from(SCHEMA_VERSION)));
    let restored = from_state(&Value::Object(state));
    assert_eq!(restored, ledger);
    assert_well_formed(&restored, "round trip");
    // D2: ANY persisted window id survives verbatim (not just the vocabulary)
    let custom = ledger_with_windows(
        "weird:engine",
        "requests",
        0,
        &[QuotaWindow {
            window_id: "custom-window".to_owned(),
            limit: 3,
            used: 2,
            reset_at: 9,
        }],
    );
    let restored = from_state(&Value::Object(to_state(&custom)));
    assert_eq!(restored, custom);
    let quota = restored.engines.get("weird:engine").expect("row survives");
    assert_eq!(window_ids(quota), ["custom-window"]);
}

#[test]
fn test_serialization_carries_counters_only_d11_clean() {
    let mut ledger = ledger_for(GROQ_ENGINE_ID, &[("day", 500)]);
    ledger = charge(&ledger, GROQ_ENGINE_ID, 120, 1_000);
    ledger = record_vendor_usage(&ledger, GROQ_ENGINE_ID, WINDOW_DAY, 120, 6_000);
    let state = Value::Object(to_state(&ledger));
    let mut keys = BTreeSet::new();
    collect_keys(&state, &mut keys);
    assert_eq!(
        keys,
        named_set(&[
            "version",
            "engines",
            "engine_id",
            "unit",
            "bill_floor",
            "windows",
            "window_id",
            "limit",
            "used",
            "reset_at",
        ]),
        "the quota state may carry counters + timestamps only"
    );
    let rendered = state.to_string();
    for forbidden in [
        "transcript",
        "\"text\"",
        "api_key",
        "secret",
        "password",
        "sk-",
    ] {
        assert!(
            !rendered.contains(forbidden),
            "D11 leak: {forbidden} in {rendered}"
        );
    }
}

#[test]
fn test_corrupt_or_garbage_state_degrades_without_panicking() {
    // Every value below is a §6.2 vector; a panic anywhere fails the run, and
    // every result must satisfy the well-formed invariants.
    let garbage = [
        json!(null),
        json!("junk"),
        json!(42),
        json!(42.5),
        json!(true),
        json!(false),
        json!([]),
        json!([1, 2, 3]),
        json!({}),
        json!({"version": "x"}),
        json!({"version": 1.5}),
        json!({"version": true}),
        json!({"version": 0}),
        json!({"version": -3}),
        json!({"version": 9_223_372_036_854_775_808_u64}), // D5: > i64::MAX
        json!({"version": 1, "engines": "nope"}),
        json!({"version": 1, "engines": []}),
        json!({"version": 1, "engines": 7}),
        json!({"version": 1, "engines": null}),
        json!({"version": 1, "engines": {"e": null}}),
        json!({"version": 1, "engines": {"e": 5}}),
        json!({"version": 1, "engines": {"e": ["windows"]}}),
        json!({"version": 1, "engines": {"e": {"windows": "bad"}}}),
        json!({"version": 1, "engines": {"e": {"unit": "requests"}}}),
        json!({"version": 1, "engines": {"e": {"unit": 7, "bill_floor": 1, "windows": []}}}),
        json!({"version": 1, "engines": {"e": {"unit": "requests", "bill_floor": 1.5, "windows": []}}}),
        json!({"version": 1, "engines": {"e": {"unit": "requests", "bill_floor": true, "windows": []}}}),
        json!({"version": 1, "engines": {"e": {"unit": "requests", "bill_floor": 1, "windows": "bad"}}}),
        json!({"version": 1, "engines": {"e": {"unit": "requests", "bill_floor": 1, "windows": {}}}}),
        json!({"version": 1, "engines": {"e": {"unit": "requests", "bill_floor": 1, "windows": [null]}}}),
        json!({"version": 1, "engines": {"e": {"unit": "requests", "bill_floor": 1, "windows": ["junk"]}}}),
        json!({"version": 1, "engines": {"e": {"unit": "requests", "bill_floor": 1, "windows": [{"window_id": "day"}]}}}),
        json!({"version": 1, "engines": {"e": {"unit": "requests", "bill_floor": 1, "windows": [{"window_id": 5, "limit": 1, "used": 1, "reset_at": 1}]}}}),
        json!({"version": 1, "engines": {"e": {"unit": "requests", "bill_floor": 1, "windows": [{"window_id": "day", "limit": "1", "used": 1, "reset_at": 1}]}}}),
        json!({"version": 1, "engines": {"e": {"unit": "requests", "bill_floor": 1, "windows": [{"window_id": "day", "limit": true, "used": 1, "reset_at": 1}]}}}),
        json!({"version": 1, "engines": {"e": {"unit": "requests", "bill_floor": 1, "windows": [{"window_id": "day", "limit": 1.0, "used": 1, "reset_at": 1}]}}}),
        json!({"version": 1, "engines": {"e": {"unit": "requests", "bill_floor": 1, "windows": [{"window_id": "day", "limit": 1, "used": false, "reset_at": 1}]}}}),
        json!({"version": 1, "engines": {"e": {"unit": "requests", "bill_floor": 1, "windows": [{"window_id": "day", "limit": 1, "used": 1, "reset_at": "x"}]}}}),
        json!({"version": 1, "engines": {"e": {"unit": "requests", "bill_floor": 1, "windows": [{"window_id": "day", "limit": 1, "used": 9_223_372_036_854_775_808_u64, "reset_at": 1}]}}}),
    ];
    for value in &garbage {
        let restored = from_state(value);
        assert_well_formed(&restored, &format!("from_state({value})"));
    }
    // exact degrade pins (§6.2)
    assert_eq!(from_state(&json!({})), empty_ledger());
    for non_object in [
        json!(null),
        json!("junk"),
        json!(42),
        json!(true),
        json!([]),
    ] {
        assert_eq!(from_state(&non_object), empty_ledger());
    }
    for bad_version in [
        json!({"version": "x"}),
        json!({"version": 1.5}),
        json!({"version": true}),
        json!({"version": 0}),
        json!({"version": -3}),
        json!({"version": 9_223_372_036_854_775_808_u64}),
    ] {
        assert_eq!(from_state(&bad_version).version, SCHEMA_VERSION);
    }
    let engines = from_state(&json!({"version": 1, "engines": "nope"}));
    assert!(engines.engines.is_empty());
    let engines = from_state(&json!({"version": 1, "engines": {"e": {"windows": "bad"}}}));
    assert!(engines.engines.is_empty());
    // a truncated window row drops the engine row, not the ledger
    let engines = from_state(
        &json!({"version": 1, "engines": {"e": {"unit": "requests", "bill_floor": 1, "windows": [{"window_id": "day"}]}}}),
    );
    assert!(engines.engines.is_empty());
    // a legitimate future version number is preserved verbatim
    assert_eq!(from_state(&json!({"version": 7})).version, 7);
}

#[test]
fn test_negative_values_clamp_but_limit_stays_verbatim() {
    let restored = from_state(&json!({
        "version": 1,
        "engines": {
            "e": {
                "unit": "requests",
                "bill_floor": -4,
                "windows": [{"window_id": "day", "limit": -1, "used": -9, "reset_at": -7}]
            }
        }
    }));
    let engine = restored.engines.get("e").expect("valid row survives");
    assert_eq!(engine.bill_floor, 0); // clamped
    let window = engine.windows.first().expect("window survives");
    assert_eq!(window.limit, -1); // kept verbatim: -1 is meaningful
    assert_eq!(window.used, 0);
    assert_eq!(window.reset_at, 0);
}

#[test]
fn test_one_malformed_engine_row_is_dropped_not_fatal() {
    let good = to_state(&ledger_for("chat:openai", &[("minute", 2)]));
    let good_row = good
        .get("engines")
        .expect("engines object")
        .get("chat:openai")
        .expect("chat row");
    let mut engines = Map::new();
    engines.insert("chat:openai".to_owned(), good_row.clone());
    engines.insert("broken".to_owned(), json!(5)); // truncated file
    engines.insert("worse".to_owned(), json!({"unit": "requests"}));
    let restored = from_state(&json!({"version": 1, "engines": engines}));
    assert!(restored.engines.contains_key("chat:openai"));
    assert!(!restored.engines.contains_key("broken"));
    assert!(!restored.engines.contains_key("worse"));
    assert_eq!(restored.version, 1);
}

#[test]
fn test_one_bad_window_drops_only_that_engine_row() {
    // Load-bearing asymmetry (§6.2): ONE bad window drops the WHOLE engine
    // row — and only that row.
    let good = to_state(&ledger_for("chat:openai", &[("minute", 2)]));
    let good_row = good
        .get("engines")
        .expect("engines object")
        .get("chat:openai")
        .expect("chat row");
    let half = json!({
        "unit": "requests",
        "bill_floor": 0,
        "windows": [
            {"window_id": "day", "limit": 5, "used": 1, "reset_at": 0},
            {"window_id": "day", "limit": "bad", "used": 1, "reset_at": 0}
        ]
    });
    let mut engines = Map::new();
    engines.insert("chat:openai".to_owned(), good_row.clone());
    engines.insert("half".to_owned(), half);
    let restored = from_state(&json!({"version": 1, "engines": engines}));
    assert!(restored.engines.contains_key("chat:openai"));
    assert!(
        !restored.engines.contains_key("half"),
        "a bad window must drop the whole row, not keep a partial one"
    );
}

// ---------------------------------------------------- 6. immutability ------

#[test]
fn test_every_mutation_returns_a_new_ledger_and_leaves_the_receiver_identical() {
    let ledger = ledger_for(GROQ_ENGINE_ID, &[("day", 500)]);
    let snapshot = ledger.clone();
    let charged = charge(&ledger, GROQ_ENGINE_ID, 120, 1_000);
    assert_eq!(ledger, snapshot); // receiver byte-identical
    assert_ne!(charged, snapshot); // a NEW ledger was produced
    assert_eq!(charged.version, snapshot.version);
    let exhausted = mark_exhausted(&ledger, GROQ_ENGINE_ID, 7_000, 1_000);
    assert_eq!(ledger, snapshot);
    assert_ne!(exhausted, snapshot);
    let vendored = record_vendor_usage(&ledger, GROQ_ENGINE_ID, WINDOW_DAY, 80, 6_000);
    assert_eq!(ledger, snapshot);
    assert_ne!(vendored, snapshot);
    // unknown engine: an equal value, never an in-place edit
    assert_eq!(charge(&ledger, "nope", 1, 1_000), snapshot);
    assert_eq!(mark_exhausted(&ledger, "nope", 7_000, 1_000), snapshot);
    assert_eq!(
        record_vendor_usage(&ledger, "nope", WINDOW_DAY, 1, 1),
        snapshot
    );
}

#[test]
fn test_empty_ledger_is_a_fresh_value_not_a_shared_global() {
    let first = empty_ledger();
    assert_eq!(first.version, SCHEMA_VERSION);
    assert!(first.engines.is_empty());
    let mut mutated = first.clone();
    mutated
        .engines
        .insert("x".to_owned(), default_engine_quota("x", &Map::new()));
    assert!(
        first.engines.is_empty(),
        "a caller's mutation must not leak back"
    );
    assert!(empty_ledger().engines.is_empty());
    assert_eq!(
        empty_ledger(),
        QuotaLedger {
            version: SCHEMA_VERSION,
            engines: BTreeMap::new()
        }
    );
    assert_eq!(empty_ledger(), QuotaLedger::default());
}

// ---------------------------------------------- 7. purity: never a clock ----

const QUOTA_SOURCES: [&str; 2] = ["src/quota.rs", "src/quota/state.rs"];

const CLOCK_TOKENS: &[&str] = &[
    "SystemTime",
    "Instant",
    "Duration",
    "std::time",
    "chrono",
    "Local",
    "std::fs",
    "fs::",
    "std::net",
    "net::",
    "socket",
    "sleep",
];

const PANIC_TOKENS: &[&str] = &[
    "unwrap",
    "expect",
    "panic",
    "todo",
    "unimplemented",
    "unsafe",
    "static",
    "LazyLock",
    "OnceLock",
];

#[test]
fn test_quota_sources_never_read_a_clock() {
    // Self-validating strip: the module DOC explicitly says "nothing here
    // reads `std::time`" — if comment-stripping ever broke, that mention would
    // survive and the gate would fail loudly instead of passing vacuously.
    let raw_quota = load_raw("src/quota.rs");
    assert!(
        raw_quota.contains("std::time"),
        "expected the doc mention of std::time so the strip can be validated"
    );
    for relative in QUOTA_SOURCES {
        let code = strip_comments(&load_raw(relative));
        assert!(
            code.contains("pub fn"),
            "{relative}: stripper removed executable code"
        );
        for token in CLOCK_TOKENS {
            assert!(
                find_token(&code, token).is_none(),
                "{relative} must never read a clock: forbidden token `{token}` in code"
            );
        }
    }
    let stripped_quota = strip_comments(&raw_quota);
    assert!(
        find_token(&stripped_quota, "std::time").is_none(),
        "comment stripping failed: the doc mention survived into 'code'"
    );
}

#[test]
fn test_quota_sources_have_no_panic_paths_unsafe_or_globals() {
    for relative in QUOTA_SOURCES {
        let code = strip_comments(&load_raw(relative));
        for token in PANIC_TOKENS {
            assert!(
                find_token(&code, token).is_none(),
                "{relative}: forbidden `{token}` — every fn must be total (N1)"
            );
        }
    }
}

#[test]
fn test_domain_manifest_declares_no_clock_io_network_or_async_dependency() {
    let raw = load_raw("Cargo.toml");
    let mut code = String::new();
    for line in raw.lines() {
        let executable = match line.split_once('#') {
            Some((before_comment, _)) => before_comment,
            None => line,
        };
        code.push_str(executable);
        code.push('\n');
    }
    for token in [
        "chrono", "tokio", "time", "reqwest", "ureq", "hyper", "redis", "socket", "fs",
    ] {
        assert!(
            find_token(&code, token).is_none(),
            "wl-domain must stay a pure computation crate: dependency token `{token}`"
        );
    }
}

#[test]
fn test_expiry_is_a_function_of_the_injected_now_never_of_the_wall_clock() {
    // A window whose KNOWN reset is ancient (epoch 1): with injected now = 0
    // it is NOT expired, so the verdict must stay REFUSED. An implementation
    // that sneaked in SystemTime::now() (~1.7e9 today) would expire it and
    // ADMIT — flipping both vectors below.
    let ancient = ledger_with_windows(
        "chat:openai",
        "requests",
        0,
        &[QuotaWindow {
            window_id: WINDOW_MINUTE.to_owned(),
            limit: 1,
            used: 1,
            reset_at: 1,
        }],
    );
    assert!(!check_admission(&ancient, "chat:openai", 1, 0).ok);
    assert!(engine_paused(&ancient, "chat:openai", 0));
    assert_eq!(remaining(&ancient, "chat:openai", 0), 0);
    // Mirror vector: a far-future reset (u32::MAX ≈ year 2106) that the
    // INJECTED now (4.3e9) has already passed must ADMIT — the ambient 2026
    // wall clock has not reached it, so a wall-clock read would still block.
    let future = ledger_with_windows(
        "chat:openai",
        "requests",
        0,
        &[QuotaWindow {
            window_id: WINDOW_MINUTE.to_owned(),
            limit: 1,
            used: 1,
            reset_at: i64::from(u32::MAX),
        }],
    );
    assert!(check_admission(&future, "chat:openai", 1, 4_300_000_000).ok);
    assert!(!engine_paused(&future, "chat:openai", 4_300_000_000));
    assert_eq!(remaining(&future, "chat:openai", 4_300_000_000), 1);
}

#[test]
fn test_admission_is_deterministic_across_repeated_calls() {
    // reset_at == 0 never expires, so every verdict must be bit-identical no
    // matter how much real time passes between calls.
    let ledger = ledger_for(GROQ_ENGINE_ID, &[("day", 5), ("requests", 2)]);
    let baseline = check_admission(&ledger, GROQ_ENGINE_ID, 3, 42_424);
    for _ in 0..1_000 {
        assert_eq!(
            check_admission(&ledger, GROQ_ENGINE_ID, 3, 42_424),
            baseline
        );
    }
    assert!(baseline.ok); // 3 <= 5 day units, 1 <= 2 requests
}

#[test]
fn test_hhmm_hint_is_pure_in_reset_and_injected_offset() {
    assert_eq!(hhmm_hint(7_000, 0), "01:56");
    assert_eq!(hhmm_hint(7_000, 3_600), "02:56");
    assert_eq!(hhmm_hint(7_000, -7_200), "23:56"); // rem_euclid, never negative
    assert_eq!(hhmm_hint(86_460, 0), "00:01");
    assert_eq!(hhmm_hint(0, 0), "");
    assert_eq!(hhmm_hint(-1, 0), "");
    // totality: a near-max epoch still renders a well-formed "HH:MM"
    let extreme = hhmm_hint(i64::MAX, i32::MAX);
    assert_eq!(extreme.len(), 5);
    assert_eq!(&extreme[2..3], ":");
}

// ------------------------------------ 8. D6: no silent vendor failover ------

#[test]
fn test_admission_verdict_is_structurally_engine_name_free() {
    let mut ledger = ledger_for("chat:openai", &[("minute", 1)]);
    ledger = charge(&ledger, "chat:openai", 1, 1_000);
    ledger = record_vendor_usage(&ledger, "chat:openai", WINDOW_MINUTE, 1, 7_777);
    let refusal = check_admission(&ledger, "chat:openai", 1, 1_000);
    assert!(!refusal.ok);
    // EXHAUSTIVE destructuring: `Admission` is exactly `{ ok, reset_at }`.
    // If anyone ever added a third field — an engine id, a fallback name, a
    // candidate list — this line stops COMPILING. A refusal cannot name any
    // engine, let alone another one.
    let Admission { ok, reset_at } = refusal;
    assert!(!ok);
    assert_eq!(reset_at, 7_777);
    // the rendered verdict carries counters only, no engine vocabulary
    let rendered = format!("{refusal:?}");
    assert!(!rendered.contains(GROQ_ENGINE_ID));
    assert!(!rendered.contains("chat:openai"));
    assert!(!rendered.contains("gemini"));
    assert!(!rendered.contains("openai"));
    assert!(
        rendered.contains("7777"),
        "the raw reset epoch must surface"
    );
}

#[test]
fn test_refusal_carries_only_the_blocking_windows_own_reset() {
    // Two exhausted engines with DIFFERENT reset times in one ledger: each
    // refusal may only surface the reset of the engine that was asked about.
    let mut ledger = ledger_for("chat:openai", &[("minute", 1)]);
    ledger = charge(&ledger, "chat:openai", 1, 1_000);
    ledger = record_vendor_usage(&ledger, "chat:openai", WINDOW_MINUTE, 1, 7_777);
    let groq = default_engine_quota(
        GROQ_ENGINE_ID,
        &overrides_map(GROQ_ENGINE_ID, &[("day", 1)]),
    );
    ledger.engines.insert(GROQ_ENGINE_ID.to_owned(), groq);
    ledger = charge(&ledger, GROQ_ENGINE_ID, 1, 1_000);
    ledger = record_vendor_usage(&ledger, GROQ_ENGINE_ID, WINDOW_DAY, 1, 4_242);

    let chat_refusal = check_admission(&ledger, "chat:openai", 1, 1_000);
    assert!(!chat_refusal.ok);
    assert_eq!(chat_refusal.reset_at, 7_777, "chat's own window reset");
    let chat_rendered = format!("{chat_refusal:?}");
    assert!(
        !chat_rendered.contains("4242"),
        "groq's reset leaked into chat's refusal"
    );
    assert!(
        !chat_rendered.contains("groq"),
        "another engine named in the refusal"
    );

    let groq_refusal = check_admission(&ledger, GROQ_ENGINE_ID, 1, 1_000);
    assert!(!groq_refusal.ok);
    assert_eq!(groq_refusal.reset_at, 4_242, "groq's own window reset");
    let groq_rendered = format!("{groq_refusal:?}");
    assert!(
        !groq_rendered.contains("7777"),
        "chat's reset leaked into groq's refusal"
    );

    // The gate is a pure borrow: a refusal performs no dispatch, no charge and
    // no mutation of ANY engine row (the caller must not fall over to the
    // other vendor either — zero side effects to compensate with).
    let before = ledger.clone();
    let _refusal = check_admission(&ledger, "chat:openai", 1, 1_000);
    assert_eq!(ledger, before, "a refusal may not touch the ledger");
}

const EXPECTED_PUBLIC_FNS: &[&str] = &[
    "billable_units",
    "charge",
    "check_admission",
    "default_engine_quota",
    "empty_ledger",
    "engine_paused",
    "from_state",
    "hhmm_hint",
    "mark_exhausted",
    "record_vendor_usage",
    "remaining",
    "reset_hint",
    "to_state",
];

const EXPECTED_STRUCTS: &[&str] = &["Admission", "EngineQuota", "QuotaLedger", "QuotaWindow"];

const EXPECTED_CONSTS: &[&str] = &[
    "GROQ_BILL_FLOOR_S",
    "SCHEMA_VERSION",
    "WINDOW_DAY",
    "WINDOW_MINUTE",
    "WINDOW_REQUESTS",
];

#[test]
fn test_public_api_surface_is_exactly_the_documented_ledger_set() {
    // Proposal §5: exports are exactly the 4 types, the constants and the 13
    // accounting fns — nothing that could name, pick or swap an engine.
    let quota = strip_comments(&load_raw("src/quota.rs"));
    let state = strip_comments(&load_raw("src/quota/state.rs"));
    let mut fns = identifiers_after(&quota, "pub fn ");
    fns.extend(identifiers_after(&state, "pub fn "));
    assert_eq!(fns, named_set(EXPECTED_PUBLIC_FNS));
    let mut structs = identifiers_after(&quota, "pub struct ");
    structs.extend(identifiers_after(&state, "pub struct "));
    assert_eq!(structs, named_set(EXPECTED_STRUCTS));
    let consts = identifiers_after(&quota, "pub const ");
    assert_eq!(consts, named_set(EXPECTED_CONSTS));
    // no enum/type/module leakage, no crate-internal escape hatches
    assert!(identifiers_after(&quota, "pub enum ").is_empty());
    assert!(identifiers_after(&state, "pub enum ").is_empty());
    assert!(identifiers_after(&quota, "pub type ").is_empty());
    assert!(identifiers_after(&quota, "pub mod ").is_empty());
    assert_eq!(count_occurrences(&quota, "pub(crate)"), 0);
    // the only re-export is the serialization seam
    assert_eq!(count_occurrences(&quota, "pub use "), 1);
    assert_eq!(count_occurrences(&state, "pub use "), 0);
    assert!(quota.contains("pub use state::{from_state, to_state};"));
}

#[test]
fn test_no_engine_substitution_entry_point_exists() {
    // D6 Layer-A evidence: no substitution/failover vocabulary exists in the
    // executable code, and no exported name could produce an alternative
    // engine. A refusal therefore cannot redirect anywhere.
    const SUBSTITUTION_TOKENS: &[&str] = &[
        "failover",
        "fallback",
        "substitute",
        "substitution",
        "alternate_engine",
        "alternative_engine",
        "candidate_engine",
        "backup_engine",
        "other_engine",
        "next_engine",
        "swap_engine",
        "try_next",
        "dispatch_to",
        "route_to",
        "round_robin",
        "rotation",
    ];
    let quota = strip_comments(&load_raw("src/quota.rs"));
    let state = strip_comments(&load_raw("src/quota/state.rs"));
    for token in SUBSTITUTION_TOKENS {
        assert!(
            find_token(&quota, token).is_none(),
            "quota.rs leaked `{token}`"
        );
        assert!(
            find_token(&state, token).is_none(),
            "quota/state.rs leaked `{token}`"
        );
    }
    // and every exported fn belongs to the documented accounting set
    let mut exported = identifiers_after(&quota, "pub fn ");
    exported.extend(identifiers_after(&state, "pub fn "));
    assert_eq!(exported, named_set(EXPECTED_PUBLIC_FNS));
}
