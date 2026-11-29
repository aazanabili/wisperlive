//! Quota admission BEFORE dispatch — Python `dictation_session._process_one`
//! quota order mirrored at the application seam (plan
//! rust-rewrite-phase16-quota-wire, step 16.1).
//!
//! WHY a use case: [`wl_domain::quota`] stays pure (injected `now_epoch`, no
//! I/O); this module is the ONE wiring seam owning the units policy, the
//! conservative pre-dispatch reserve pair, and the session-scoped shared
//! gate (parity: `WORKER_COUNT["chunked"] == 2` shares ONE ledger under ONE
//! lock — N-W4). Order pins N-W2/N-W1: engines run their `NotStarted` guard
//! first, then [`reserve_shared`], then the consent gate, then dispatch — a
//! refusal returns BEFORE any gateway byte and BEFORE any ASR call, with no
//! refund and no other engine (A3 R1: failover is unrepresentable here).
//!
//! Purity: no `std::time`, no `fs`, no `net`, no async runtime — the clock
//! is injected ([`Clock`]), exactly like Python `clock=time.time`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use wl_domain::groq_wire::GROQ_ENGINE_ID;
use wl_domain::quota::{
    billable_units, charge, check_admission, default_engine_quota, hhmm_hint, record_vendor_usage,
    QuotaLedger, GROQ_BILL_FLOOR_S, SCHEMA_VERSION, WINDOW_DAY,
};
use wl_domain::{Map, Value};

use super::local_engine::ENGINE_ID as LOCAL_ENGINE_ID;

/// Injected session clock — epoch SECONDS (Python `clock=time.time` seam).
/// Never `std::time` inside the gate: tests inject a fake.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Session-scoped quota state: ONE per dictation session (Python
/// `self._ledger` + `self._engine_id` + `self._clock`), shared by ALL
/// session workers.
pub struct QuotaGate {
    ledger: QuotaLedger,
    /// Set ONCE at construction — `reserve` can never charge a foreign id.
    engine_id: String,
    clock: Clock,
    /// Q6: duration settle is ONCE per gate — finish AND abort may both reach
    /// the teardown path; the second call returns the ledger unchanged.
    settled: bool,
}

/// Cloneable handle for the session worker engines (Python `self._cond`).
pub type SharedQuotaGate = Arc<Mutex<QuotaGate>>;

/// Typed D6 refusal: the blocking window's raw `reset_at` (`0` = unknown
/// reset — an honest blank). NO alternative-engine field exists, so
/// failover is unrepresentable at this seam either (A3 R1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuotaRefusal {
    /// Raw counter timestamp of the blocking window (`0` = unknown reset).
    pub reset_at: i64,
}

/// The ONE copy of Python `_quota_units_for` (dictation_session.py 65-72):
/// `GROQ_ENGINE_ID` → `billable_units(audio_seconds, GROQ_BILL_FLOOR_S)`,
/// `local` → `billable_units(audio_seconds, 0)`, any other (chat) engine →
/// `1`.
pub fn quota_units_for(engine_id: &str, audio_seconds: f64) -> i64 {
    if engine_id == GROQ_ENGINE_ID {
        billable_units(audio_seconds, GROQ_BILL_FLOOR_S)
    } else if engine_id == LOCAL_ENGINE_ID {
        billable_units(audio_seconds, 0)
    } else {
        1
    }
}

impl QuotaGate {
    /// Python `_install` (438-458): ONE engine row built by
    /// `default_engine_quota` at `SCHEMA_VERSION` from the injected
    /// `limit_overrides` map (a non-map override is unrepresentable, D1;
    /// garbage values already degrade to `-1` inside the domain).
    pub fn for_session(
        engine_id: String,
        limit_overrides: &Map<String, Value>,
        clock: Clock,
    ) -> Self {
        let quota = default_engine_quota(&engine_id, limit_overrides);
        let mut engines = BTreeMap::new();
        engines.insert(engine_id.clone(), quota);
        Self {
            ledger: QuotaLedger {
                version: SCHEMA_VERSION,
                engines,
            },
            engine_id,
            clock,
            settled: false,
        }
    }

    /// The mirrored reserve pair (Python 681-688 + 724-729): admission and
    /// charge run as ONE critical section under the caller's lock and
    /// COMPLETE before any dispatch. A refusal returns `Err` — no dispatch,
    /// no fallback, no refund (the reservation is conservative; a later
    /// consent refusal KEEPS it, N-W1). Local and `units <= 0` never accrue
    /// `used` (N-W3 — a positive `local.day` override still admits by
    /// `used`, exactly like Python). Total by construction: no panic path.
    pub fn reserve(&mut self, audio_seconds: f64) -> Result<(), QuotaRefusal> {
        let units = quota_units_for(&self.engine_id, audio_seconds);
        let now = (self.clock)();
        let verdict = check_admission(&self.ledger, &self.engine_id, units, now);
        if !verdict.ok {
            return Err(QuotaRefusal {
                reset_at: verdict.reset_at,
            });
        }
        if units > 0 && self.engine_id != LOCAL_ENGINE_ID {
            // Conservative PRE-dispatch reservation — never refunded.
            self.ledger = charge(&self.ledger, &self.engine_id, units, now);
        }
        Ok(())
    }

    /// Q3/Q4 — session-duration settle (Python `_settle_live_quota`,
    /// L414-424): `charge(.., 0, ..)` records the ONE session dispatch
    /// (minute/requests +1, day +0 — reconnects add nothing, Q5) and then
    /// `record_vendor_usage(.., WINDOW_DAY, elapsed, 0)` records the
    /// consumed seconds (`max(local, vendor)`) — both under this gate's ONE
    /// lock. NO-OP for `local` live (Q7 — Python L419 guard) and idempotent
    /// (Q6: finish + teardown may both call it).
    ///
    /// Q2 divergence guard: live sessions NEVER call [`reserve_shared`] —
    /// there is NO pre-dispatch reserve for live (Python `_live_feed_loop`
    /// never reserves); THIS settle is the only live quota mutation.
    pub fn settle_cloud_live(&mut self, elapsed_secs: i64) {
        if self.engine_id == LOCAL_ENGINE_ID || self.settled {
            return;
        }
        self.settled = true;
        let now = (self.clock)();
        // Order pinned by Q3: dispatch marker first, then duration usage.
        self.ledger = charge(&self.ledger, &self.engine_id, 0, now);
        self.ledger =
            record_vendor_usage(&self.ledger, &self.engine_id, WINDOW_DAY, elapsed_secs, 0);
    }

    /// Read-only view for the future `quota_snapshot` countdown (values
    /// only; the ledger stays session-internal — no mutation escapes).
    pub fn snapshot(&self) -> &QuotaLedger {
        &self.ledger
    }
}

/// HN-RS16-01: a poisoned gate means some thread panicked while the quota
/// lock was held. Absorption stays total (ledger state is valid — reserve
/// and settle are pure), but it is NEVER silent.
static POISON_ABSORPTIONS: AtomicUsize = AtomicUsize::new(0);

fn lock_gate(gate: &SharedQuotaGate) -> MutexGuard<'_, QuotaGate> {
    gate.lock().unwrap_or_else(|poisoned| {
        // Telemetry is the counter bump + [`poison_absorptions`] getter ONLY
        // (plan REV 2026-11-30 Option B): no logger edge may enter wl-app.
        POISON_ABSORPTIONS.fetch_add(1, Ordering::Relaxed);
        poisoned.into_inner()
    })
}

/// Observability getter: QA asserts deltas; the Phase 28/29 diagnostics
/// surface may poll it. Zeroed-lookup, no lock.
pub fn poison_absorptions() -> usize {
    POISON_ABSORPTIONS.load(Ordering::Relaxed)
}

/// Lock the session gate exactly ONCE for the whole reserve pair and
/// release BEFORE dispatch: the quota lock is NEVER held across a
/// gateway/ASR call. Lock poisoning is TOTAL (no `unwrap`) — `reserve` is
/// pure, so a poisoned guard still holds a valid ledger state.
pub fn reserve_shared(gate: &SharedQuotaGate, audio_seconds: f64) -> Result<(), QuotaRefusal> {
    let mut guard = lock_gate(gate);
    guard.reserve(audio_seconds)
}

/// Session-wide duration settle (Q3/Q4): lock the gate EXACTLY once for the
/// `charge` + `record_vendor_usage` pair (one critical section, Python
/// L422-424 holds `self._cond`). Poisoning handled `into_inner`-style —
/// [`QuotaGate::settle_cloud_live`] is pure ledger math, so a poisoned guard
/// still holds a valid ledger (no `unwrap`).
pub fn settle_cloud_live_shared(gate: &SharedQuotaGate, elapsed_secs: i64) {
    let mut guard = lock_gate(gate);
    guard.settle_cloud_live(elapsed_secs);
}

impl QuotaRefusal {
    /// `"HH:MM"` reset hint with an INJECTED UTC offset (D3: the engine
    /// never reads the OS timezone; `reset_at == 0` renders an honest `""`).
    pub fn reset_hint(&self, utc_offset_secs: i32) -> String {
        hhmm_hint(self.reset_at, utc_offset_secs)
    }
}
