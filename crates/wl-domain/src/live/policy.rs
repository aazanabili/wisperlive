//! Live policy helpers — Python `live_cloud_engine._reconnect` backoff,
//! `live_local_engine.live_model_id` D12 CPU cap, and
//! `live_local_engine.adaptive_interval` cadence (plan
//! rust-rewrite-phase17-live, step 17.1; proposal a6-live §4 R4 / §3.3).
//!
//! Pure: every input is an argument (no clock, no RNG source, no I/O) — the
//! caller injects the jitter draw and the capability-probe verdict, exactly
//! like `quota`'s `now_epoch` seam.

use crate::local_model::resolve_spec;

use super::{BACKOFF_BASE_S, BACKOFF_MAX_S, MAX_INTERVAL, MIN_INTERVAL};

/// D12 cadence budget: a decode may consume at most half of its own interval
/// (`cost / 0.5` in Python `adaptive_interval`).
const DECODE_BUDGET_SHARE: f64 = 0.5;

/// Annex backoff + jitter (R4): `min(BASE * 2^(attempt-1), MAX)` seconds,
/// scaled by the INJECTED jitter draw and re-capped so every sleep is
/// `<= BACKOFF_MAX_S` (2000 ms). Attempt 1 → 500 ms base (250–750 ms
/// jittered); tests feed the 0.5 / 1.5 edges.
///
/// Total (N1): a non-finite/negative draw still cannot exceed the cap
/// (`f64::min` ignores NaN, the cast saturates at 0) — no input panics.
pub fn backoff_delay(attempt: u8, jitter_u: f64) -> u64 {
    let base =
        (BACKOFF_BASE_S * 2_f64.powi(i32::from(attempt.saturating_sub(1)))).min(BACKOFF_MAX_S);
    let jittered = (base * jitter_u).min(BACKOFF_MAX_S);
    (jittered * 1000.0).round() as u64
}

/// D12 CPU cap (A6 s3c): live resolves ONLY `base`/`small`. `fast` returns
/// base unconditionally; `standard`/`auto` (and garbage, coerced to `auto`
/// per N1 — Python `_LIVE_SIZES`) return small ONLY when the INJECTED
/// capability verdict says the machine keeps up — a probe, never an ISA/AVX2
/// claim (§3.3), and never a download (D7).
///
/// Note the deliberate divergence from batch `resolve_spec`: Python's
/// `live_model_id` probes for every non-`fast` size, so `standard` maps to
/// the probe-gated `auto` tier here (live is the conservative path).
pub fn live_model_id(model_size: &str, capable: bool) -> &'static str {
    let size = if matches!(model_size, "fast" | "standard" | "auto") {
        model_size
    } else {
        "auto"
    };
    let tier = if size == "fast" { "fast" } else { "auto" };
    resolve_spec(tier, capable).model_id
}

/// D12 adaptive cadence (§3.3): `clamp(0.5, 3.0, (tail_s * rtf) / 0.5)` —
/// re-evaluated after EVERY decode. `None` while the RTF is unmeasured (or
/// non-positive / non-finite) or the tail is empty: the caller keeps its
/// current cadence (honest unknown — never a fabricated number).
pub fn adaptive_interval(tail_audio_s: f64, rtf: Option<f64>) -> Option<f64> {
    let rtf = rtf?;
    if !(rtf > 0.0 && tail_audio_s > 0.0) {
        return None;
    }
    Some((tail_audio_s * rtf / DECODE_BUDGET_SHARE).clamp(MIN_INTERVAL, MAX_INTERVAL))
}
