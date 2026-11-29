//! Track 1 HN-hardening Phase P4 (HN-RS16-01) — quota-gate poison-absorption
//! observability (Tier 3 verification, `qa-test-assurance`).
//!
//! WHY: `lock_gate` absorbs `Mutex` poison TOTALLY (`poisoned.into_inner()` —
//! the ledger stays valid because `reserve`/`settle` are pure) but it must
//! never do so SILENTLY: every absorption bumps the `POISON_ABSORPTIONS`
//! counter, surfaced exclusively through the `poison_absorptions()` getter
//! (plan REV 2026-11-30 Option B — no logger/`warn!` edge enters `wl-app`).
//! This test poisons the real gate lock from a panicked thread (the exact
//! failure mode the hook exists for), then proves both halves: the counter
//! advances EXACTLY per absorbed lock, and every post-poison verdict still
//! matches the healthy-gate expectation (admit within budget, refuse past
//! it).
//!
//! The counter is process-global; this file is one integration-test binary,
//! so a single test body keeps the deltas deterministic (no cross-test races).

use std::sync::{Arc, Mutex};
use std::thread;

use wl_app::usecases::quota_gate::{
    poison_absorptions, reserve_shared, settle_cloud_live_shared, QuotaGate, SharedQuotaGate,
};
use wl_domain::{Map, Value};

/// One `"<engine>.<window>"` budget override: `session.day = 1` gives the
/// unknown `session` engine exactly ONE request-unit per day window, so the
/// admit/refuse verdicts below are deterministic.
fn tight_gate() -> SharedQuotaGate {
    let mut overrides = Map::new();
    overrides.insert("session.day".to_owned(), Value::from(1));
    Arc::new(Mutex::new(QuotaGate::for_session(
        "session".to_owned(),
        &overrides,
        Arc::new(|| 0_i64),
    )))
}

/// Poison the gate the way the HN describes: a thread panics WHILE HOLDING
/// the lock. The `JoinHandle` surfaces `Err` (thread panicked) — which is
/// exactly the signal we want, so it is asserted rather than swallowed.
fn poison_gate(gate: &SharedQuotaGate) {
    let target = Arc::clone(gate);
    let joined = thread::spawn(move || {
        let _guard = target.lock().expect("fresh gate locks cleanly");
        panic!("HN-RS16-01 deliberate poison fixture");
    })
    .join();
    assert!(
        joined.is_err(),
        "the fixture thread must actually panic to poison the mutex"
    );
    // Prove the poison bit is set: a plain lock now returns Err(PoisonError).
    assert!(
        gate.lock().is_err(),
        "the gate mutex must be poisoned after the fixture panic"
    );
}

#[test]
fn poisoned_gate_lock_is_absorbed_observably_and_verdicts_stay_correct() {
    let gate = tight_gate();
    poison_gate(&gate);

    // (1) Absorption is OBSERVABLE: the first poisoned acquire (reserve)
    // bumps the counter by exactly 1 …
    let before_reserve = poison_absorptions();
    let first = reserve_shared(&gate, 1.0);
    assert_eq!(
        poison_absorptions(),
        before_reserve + 1,
        "every absorbed poison must be counted, never silent"
    );
    // … and the ledger is still VALID: one unit fits the `session.day = 1`
    // budget, so the verdict is the healthy-gate admission.
    assert_eq!(
        first,
        Ok(()),
        "reserve must admit within budget through a poisoned lock"
    );

    // (2) The refusal path through the SAME poisoned lock is also correct:
    // the unit is now spent (`used = 1 >= limit = 1`), so this must refuse
    // with the deterministic reset-at of an untouched window (`0` = unknown).
    let before_refusal = poison_absorptions();
    let second = reserve_shared(&gate, 1.0);
    assert_eq!(
        poison_absorptions(),
        before_refusal + 1,
        "the refusal acquire must be absorbed observably as well"
    );
    assert_eq!(
        second,
        Err(wl_app::usecases::quota_gate::QuotaRefusal { reset_at: 0 }),
        "reserve past the budget must refuse with the correct verdict through a poisoned lock"
    );

    // (3) The settle path uses the SAME `lock_gate`: its absorption counts too,
    // and the pure settle math runs unharmed on the poisoned guard.
    let before_settle = poison_absorptions();
    settle_cloud_live_shared(&gate, 60);
    assert_eq!(
        poison_absorptions(),
        before_settle + 1,
        "settle_cloud_live_shared must absorb observably as well"
    );

    // Net effect of the test: three poisoned acquires → three absorptions.
    assert_eq!(
        poison_absorptions(),
        before_reserve + 3,
        "exactly one absorption per poisoned lock acquire"
    );
}
