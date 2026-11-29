//! A6 §8.6 — LA-2 confirmation math, cadence policy, and model-tier
//! coercion (proposal a6-live §3.3/§8; Tier 3, QA-owned).
//!
//! Pure state: no clock, no decoder, no thread, no model file, and never a
//! download (D7) — `La2State::advance` takes the hypothesis, the confirm
//! flag, and the RTF reading as arguments. Scope fence: behaviour vectors
//! ONLY; no parity row is opened or marked.

use wl_domain::dictation::WordSpan;
use wl_domain::live::{
    adaptive_interval, live_model_id, La2State, BYTES_PER_S, DEFAULT_INTERVAL, MAX_INTERVAL,
    MAX_TAIL_S, MIN_INTERVAL,
};

const SECOND: usize = BYTES_PER_S;
/// `MAX_TAIL_S` of 16 kHz mono s16le = 960 000 bytes (the D5/D12 cap).
const CAP_BYTES: usize = (MAX_TAIL_S * SECOND as f64) as usize;

fn word(start_ms: i64, end_ms: i64, text: &str) -> WordSpan {
    WordSpan {
        start_ms,
        end_ms,
        text: text.to_owned(),
    }
}

// ------------------------------- LA-2 core -------------------------------

#[test]
fn a_flipping_tail_never_confirms_against_a_stale_hypothesis() {
    let mut state = La2State::new();
    state.push(&vec![0_u8; SECOND]);

    // First hypothesis: nothing to agree with yet → nothing typed, prev set.
    assert_eq!(state.advance(vec![word(0, 100, "one")], false, None), None);
    // The tail FLIPPED: no agreement → still nothing typed, and prev is
    // REPLACED (a non-confirming decode must not leave a stale neighbour).
    assert_eq!(state.advance(vec![word(0, 100, "two")], false, None), None);
    // The next decode agrees with the FLIPPED hypothesis only.
    let emission = state
        .advance(vec![word(0, 100, "two")], false, None)
        .expect("adjacent agreement must confirm");
    assert_eq!(emission.text, "two");
    assert!(!emission.is_final, "streaming confirmations are not final");
}

#[test]
fn scroll_drops_through_the_confirmed_end_ms_and_rebases_the_survivors() {
    let mut state = La2State::new();
    state.push(&vec![0_u8; SECOND]); // 32 000 bytes = 1.000 s

    assert_eq!(
        state.advance(vec![word(0, 200, "alpha")], false, None),
        None
    );
    let emission = state
        .advance(
            vec![word(0, 200, "alpha"), word(250, 400, "beta")],
            false,
            None,
        )
        .expect("the shared prefix must confirm");
    assert_eq!(emission.text, "alpha");
    assert_eq!(emission.words, vec![word(0, 200, "alpha")]);

    // Word-precise scroll: everything through end_ms=200 (6 400 bytes) is
    // dropped — the tail is 0.800 s and the survivor is rebased to it.
    assert_eq!(state.snapshot().len(), SECOND - 6_400);
    assert!((state.tail_seconds() - 0.8).abs() < 1e-9);
    let rebased = state
        .advance(vec![word(50, 200, "beta")], false, None)
        .expect("the rebased survivor (250-400 → 50-200) must confirm");
    assert_eq!(rebased.text, "beta");
}

#[test]
fn at_the_30s_cap_nothing_agrees_so_the_current_hypothesis_force_confirms() {
    let mut state = La2State::new();
    state.push(&vec![0_u8; SECOND]);
    assert_eq!(state.advance(vec![word(0, 50, "seed")], false, None), None);

    state.push(&vec![0_u8; CAP_BYTES - SECOND]);
    assert!(state.tail_seconds() >= MAX_TAIL_S, "cap must be reached");

    // D5/D12: at the cap the CURRENT hypothesis is confirmed instead of
    // growing the tail forever — engine output only, never invented text.
    let emission = state
        .advance(vec![word(0, 50, "forced")], false, None)
        .expect("cap must force-confirm the current hypothesis");
    assert_eq!(emission.text, "forced");
}

#[test]
fn at_the_cap_an_empty_hypothesis_trims_the_oldest_half_and_drops_the_stale_prev() {
    let mut state = La2State::new();
    state.push(&vec![0_u8; SECOND]);
    assert_eq!(state.advance(vec![word(0, 50, "seed")], false, None), None);
    state.push(&vec![0_u8; CAP_BYTES - SECOND]);
    let before = state.snapshot().len();

    // Cap + EMPTY hypothesis → trim exactly half (bounded memory) and type
    // NOTHING (an empty decode can never invent text).
    assert_eq!(state.advance(vec![], false, None), None);
    let after = state.snapshot().len();
    assert_eq!(after, before - before / 2, "oldest half is trimmed");

    // Because `prev` was replaced by the empty hypothesis, the STALE "seed"
    // can no longer confirm against itself (it is gone from the tail too).
    assert_eq!(state.advance(vec![word(0, 50, "seed")], false, None), None);
}

#[test]
fn a_whitespace_only_confirmation_never_emits_and_leaves_the_state_untouched() {
    let mut state = La2State::new();
    state.push(&vec![0_u8; SECOND]);
    assert_eq!(state.advance(vec![word(0, 100, "   ")], false, None), None);

    let tail_before = state.snapshot().len();
    let interval_before = state.interval();
    // Two whitespace-only hypotheses AGREE — but a blank line is never typed
    // and never scrolled (Python L264-265).
    assert_eq!(state.advance(vec![word(0, 100, "  ")], false, None), None);
    assert_eq!(state.snapshot().len(), tail_before, "no scroll on a blank");
    assert_eq!(state.interval(), interval_before, "cadence untouched");
}

#[test]
fn confirm_all_prefers_the_current_hypothesis_and_falls_back_to_the_last_agreed_tail() {
    // Prefer the current hypothesis and mark it final (§3.3 flush).
    let mut state = La2State::new();
    state.push(&vec![0_u8; SECOND]);
    assert_eq!(
        state.advance(vec![word(0, 100, "agreed")], false, None),
        None
    );
    let emission = state
        .advance(
            vec![word(0, 100, "agreed"), word(150, 300, "tail")],
            true,
            None,
        )
        .expect("confirm-all must deliver the current hypothesis");
    assert_eq!(emission.text, "agreed tail");
    assert!(emission.is_final, "confirm-all IS the final emission");

    // Fall back to the last agreed remainder when the current decode is empty.
    let mut fallback = La2State::new();
    fallback.push(&vec![0_u8; SECOND]);
    assert_eq!(
        fallback.advance(vec![word(0, 100, "leftover")], false, None),
        None
    );
    let emission = fallback
        .advance(vec![], true, None)
        .expect("confirm-all falls back to the last agreed remainder");
    assert_eq!(emission.text, "leftover");
    assert!(emission.is_final);
}

// ------------------------------ cadence (D12) ----------------------------

#[test]
fn adaptive_interval_clamps_to_the_0_5_to_3_0_band() {
    assert_eq!(
        adaptive_interval(0.1, Some(1.0)),
        Some(MIN_INTERVAL),
        "floor"
    );
    assert_eq!(
        adaptive_interval(1.0, Some(1.0)),
        Some(2.0),
        "budget share 0.5"
    );
    assert_eq!(
        adaptive_interval(100.0, Some(1.0)),
        Some(MAX_INTERVAL),
        "ceiling"
    );
    assert_eq!(MIN_INTERVAL, 0.5);
    assert_eq!(MAX_INTERVAL, 3.0);
}

#[test]
fn an_unmeasured_or_nonpositive_rtf_keeps_the_current_cadence() {
    for rtf in [None, Some(0.0), Some(-1.0), Some(f64::NAN)] {
        assert_eq!(
            adaptive_interval(1.0, rtf),
            None,
            "honest unknown, no number"
        );
    }
    // An absurd but positive RTF still lands inside the band (never unbounded).
    assert_eq!(
        adaptive_interval(1.0, Some(f64::INFINITY)),
        Some(MAX_INTERVAL)
    );
    assert_eq!(adaptive_interval(0.0, Some(1.0)), None, "empty tail");

    let mut state = La2State::new();
    assert_eq!(state.interval(), DEFAULT_INTERVAL);
    state.push(&vec![0_u8; SECOND]);
    state.advance(vec![word(0, 50, "alpha")], false, None);
    assert_eq!(
        state.interval(),
        DEFAULT_INTERVAL,
        "rtf=None must keep the current cadence"
    );
    // A measured RTF re-evaluates after EVERY decode (still clamped).
    state.advance(vec![word(0, 50, "alpha")], false, Some(1_000.0));
    assert_eq!(state.interval(), MAX_INTERVAL);
}

// --------------------------- model tier (D12/D7) -------------------------

#[test]
fn live_model_id_coerces_every_unknown_size_to_the_auto_tier() {
    // `fast` is unconditional base; it never consults the probe.
    assert_eq!(live_model_id("fast", true), "whisper-base");
    assert_eq!(live_model_id("fast", false), "whisper-base");
    // `standard`/`auto` resolve small ONLY when the injected probe says so.
    assert_eq!(live_model_id("standard", true), "whisper-small");
    assert_eq!(live_model_id("standard", false), "whisper-base");
    assert_eq!(live_model_id("auto", true), "whisper-small");
    assert_eq!(live_model_id("auto", false), "whisper-base");
    // Garbage/unknown sizes coerce to `auto` — never a panic, never a claim.
    for garbage in ["large", "medium", "", "Turbo", "xxl-quantized"] {
        assert_eq!(
            live_model_id(garbage, true),
            live_model_id("auto", true),
            "{garbage} must coerce to auto"
        );
        assert_eq!(
            live_model_id(garbage, false),
            live_model_id("auto", false),
            "{garbage} must coerce to auto"
        );
    }
    // Only the two live tiers exist (base/small) — no invented model id.
    for size in ["fast", "standard", "auto", "large", ""] {
        for capable in [true, false] {
            assert!(
                matches!(
                    live_model_id(size, capable),
                    "whisper-base" | "whisper-small"
                ),
                "{size}/{capable} resolved outside the live tier table"
            );
        }
    }
}
