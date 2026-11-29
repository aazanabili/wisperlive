//! A6 §8.1 (reconnect / resume / backoff) + §8.5 (U6 / M2 / D6) — the PURE
//! `CloudMachine` half of the Tier 3 live suite (proposal a6-live §8;
//! QA-owned).
//!
//! Headless by construction: `step(event, now, jitter)` takes the clock and
//! the RNG draw as ARGUMENTS, so this file spawns no thread, opens no
//! socket, and can never reach a live provider. Scope fence: behaviour
//! vectors ONLY — no parity row of `docs/parity/RUST_PARITY_CHECKLIST.md` is
//! opened or marked, and no production Rust file is edited.

use wl_domain::dictation::EmissionOut;
use wl_domain::live::{
    backoff_delay, CloudMachine, LiveCommand, LiveEffect, LiveEngineKind, LiveEvent,
    LiveServerEvent, NoticeKind, Phase, TransportFailure, BACKOFF_MAX_S, MAX_RECONNECTS,
};

/// Injected monotonic tick (ms) — the reducer reads it only through `step`.
const NOW: u64 = 1_000;
/// Injected jitter draw at its neutral point: the raw base delay survives
/// (attempt 1 = 500 ms, attempt 2 = 1000 ms, attempt 3 = 2000 ms).
const JITTER_NEUTRAL: f64 = 1.0;

// ------------------------------- helpers ---------------------------------

fn notice_count(effects: &[LiveEffect]) -> usize {
    effects
        .iter()
        .filter(|effect| matches!(effect, LiveEffect::EmitNotice(_)))
        .count()
}

fn confirmed(effects: &[LiveEffect]) -> Vec<EmissionOut> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            LiveEffect::EmitConfirmed(emission) => Some(emission.clone()),
            _ => None,
        })
        .collect()
}

fn setup_frames(effects: &[LiveEffect]) -> Vec<Option<String>> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            LiveEffect::Send(LiveCommand::Setup { resumption }) => Some(resumption.clone()),
            _ => None,
        })
        .collect()
}

fn open_setup() -> Vec<LiveEffect> {
    vec![
        LiveEffect::OpenConnection,
        LiveEffect::Send(LiveCommand::Setup { resumption: None }),
    ]
}

/// Arm a fresh machine (§3.1 row 1) and return it in `Connecting`.
fn armed_connecting(engine: LiveEngineKind) -> CloudMachine {
    let mut machine = CloudMachine::new(engine);
    assert_eq!(
        machine.step(LiveEvent::StartSucceeded, NOW, JITTER_NEUTRAL),
        open_setup(),
        "Armed → Connecting must open a socket and send the FIRST frame (R2)"
    );
    assert_eq!(machine.phase(), Phase::Connecting);
    machine
}

// --------------------- §8.1 reconnect / resume ---------------------------

#[test]
fn constants_pin_the_annex_budget_and_backoff_ceiling() {
    // The suite below derives every count from these two, so pin them first.
    assert_eq!(MAX_RECONNECTS, 3);
    assert_eq!(BACKOFF_MAX_S, 2.0);
}

#[test]
fn budget_exhaustion_degrades_after_three_scheduled_reconnects_with_exactly_one_notice() {
    let mut machine = armed_connecting(LiveEngineKind::GeminiLive);
    let mut notices = 0_usize;

    // Three scheduled reconnects — the budget is consumed ONCE per attempt
    // and the delay is computed for that attempt (R1/R4).
    for attempt in 1..=MAX_RECONNECTS {
        let expected: u64 = [500, 1_000, 2_000][usize::from(attempt) - 1];
        let failure = machine.step(
            LiveEvent::OpenFailed(TransportFailure::Connect),
            NOW,
            JITTER_NEUTRAL,
        );
        assert_eq!(
            failure,
            vec![LiveEffect::ScheduleReconnect { delay_ms: expected }],
            "attempt {attempt} must schedule exactly one reconnect"
        );
        assert_eq!(machine.phase(), Phase::ReconnectWait);
        assert_eq!(machine.reconnect_delay(), Some(expected));
        assert!(expected <= (BACKOFF_MAX_S * 1_000.0) as u64);
        notices += notice_count(&failure);
        assert_eq!(notices, 0, "no notice may fire before the budget is spent");

        let retry = machine.step(LiveEvent::ReconnectElapsed, NOW, JITTER_NEUTRAL);
        assert_eq!(
            retry,
            open_setup(),
            "every attempt is a FRESH connect with a first frame (R2)"
        );
        assert_eq!(machine.phase(), Phase::Connecting);
    }

    // The 4th failure exhausts the budget → absorbing Degraded + ONE notice.
    let exhaust = machine.step(
        LiveEvent::OpenFailed(TransportFailure::Connect),
        NOW,
        JITTER_NEUTRAL,
    );
    notices += notice_count(&exhaust);
    assert_eq!(machine.phase(), Phase::Degraded);
    assert_eq!(
        notices, 1,
        "R5: exactly ONE unit_error notice (D6, never silent)"
    );
    assert!(matches!(
        exhaust.first(),
        Some(LiveEffect::EmitNotice(NoticeKind::UnitError))
    ));
    assert!(
        exhaust.contains(&LiveEffect::WakeFlush),
        "flush waiters must wake"
    );
    assert!(
        exhaust.contains(&LiveEffect::CloseConnection),
        "a failed open still cleans up while degrading"
    );
    assert_eq!(
        machine.reconnect_delay(),
        None,
        "no timer survives degradation"
    );

    // The Degraded phase SWALLOWS every later event — a second notice is
    // structurally unreachable (sink-twice guard).
    for late in [
        LiveEvent::RecvClosed,
        LiveEvent::SendFailed,
        LiveEvent::ReconnectElapsed,
        LiveEvent::OpenFailed(TransportFailure::Connect),
        LiveEvent::Server(LiveServerEvent::Interim),
        LiveEvent::Server(LiveServerEvent::Final {
            text: "late phrase".to_owned(),
            item_id: None,
        }),
        LiveEvent::Flush,
    ] {
        let effects = machine.step(late, NOW, JITTER_NEUTRAL);
        notices += notice_count(&effects);
        assert!(effects.is_empty(), "Degraded swallows traffic (R5)");
        assert_eq!(machine.phase(), Phase::Degraded);
    }
    assert_eq!(
        notices, 1,
        "the degraded sink may fire at most once per session"
    );

    // Close still works from Degraded and adds NO notice.
    assert_eq!(
        machine.step(LiveEvent::Close, NOW, JITTER_NEUTRAL),
        vec![LiveEffect::CloseConnection]
    );
    assert_eq!(machine.phase(), Phase::Closed);
    assert_eq!(notices, 1);
}

#[test]
fn backoff_policy_is_capped_for_every_attempt_and_jitter_edge_including_nan() {
    assert_eq!(
        backoff_delay(1, JITTER_NEUTRAL),
        500,
        "attempt 1 = 500 ms base"
    );
    assert_eq!(backoff_delay(1, 0.5), 250, "lower jitter edge");
    assert_eq!(backoff_delay(1, 1.5), 750, "upper jitter edge");
    assert_eq!(backoff_delay(2, JITTER_NEUTRAL), 1_000);
    assert_eq!(backoff_delay(3, JITTER_NEUTRAL), 2_000);
    assert_eq!(backoff_delay(3, 1.5), 2_000, "jitter is re-capped at 2.0 s");

    let ceiling = (BACKOFF_MAX_S * 1_000.0) as u64;
    for attempt in 0..=16_u8 {
        for jitter in [0.0_f64, 0.5, 1.0, 1.5, 10.0, -1.0, f64::NAN] {
            let delay = backoff_delay(attempt, jitter);
            assert!(
                delay <= ceiling,
                "attempt {attempt} jitter {jitter} produced {delay} ms > {ceiling} ms"
            );
        }
    }
}

#[test]
fn stale_events_in_reconnect_wait_neither_reschedule_nor_double_count() {
    let mut machine = armed_connecting(LiveEngineKind::GeminiLive);
    assert_eq!(
        machine.step(LiveEvent::RecvClosed, NOW, JITTER_NEUTRAL),
        vec![
            LiveEffect::CloseConnection,
            LiveEffect::ScheduleReconnect { delay_ms: 500 }
        ]
    );
    assert_eq!(machine.reconnect_delay(), Some(500));

    // A late RecvClosed from the dropped socket and a read timeout while
    // waiting are BOTH dropped (N1) — the budget must not double-count them.
    assert!(machine
        .step(LiveEvent::RecvClosed, NOW, JITTER_NEUTRAL)
        .is_empty());
    assert!(machine
        .step(LiveEvent::RecvIdle, NOW, JITTER_NEUTRAL)
        .is_empty());
    assert!(machine
        .step(
            LiveEvent::Server(LiveServerEvent::GoAway),
            NOW,
            JITTER_NEUTRAL
        )
        .is_empty());
    assert_eq!(
        machine.reconnect_delay(),
        Some(500),
        "still the SAME attempt"
    );

    // The timer fires the SAME attempt, and the NEXT failure is attempt 2 —
    // proving the counter advanced exactly once (R1: never resets, never
    // double-increments).
    assert_eq!(
        machine.step(LiveEvent::ReconnectElapsed, NOW, JITTER_NEUTRAL),
        open_setup()
    );
    assert_eq!(
        machine.step(
            LiveEvent::OpenFailed(TransportFailure::Connect),
            NOW,
            JITTER_NEUTRAL
        ),
        vec![LiveEffect::ScheduleReconnect { delay_ms: 1_000 }]
    );
}

#[test]
fn resumption_handle_is_kept_only_when_resumable_and_nonempty_and_only_gemini_carries_it() {
    // Verified handle → carried into the NEXT Gemini setup frame (R3).
    let mut gemini = armed_connecting(LiveEngineKind::GeminiLive);
    assert!(gemini
        .step(
            LiveEvent::Server(LiveServerEvent::ResumptionUpdate {
                resumable: true,
                handle: "handle-verified".to_owned(),
            }),
            NOW,
            JITTER_NEUTRAL
        )
        .is_empty());
    assert_eq!(gemini.phase(), Phase::Streaming);
    gemini.step(LiveEvent::RecvClosed, NOW, JITTER_NEUTRAL);
    assert_eq!(
        setup_frames(&gemini.step(LiveEvent::ReconnectElapsed, NOW, JITTER_NEUTRAL)),
        vec![Some("handle-verified".to_owned())]
    );

    // `resumable: false` with a non-empty handle → dropped.
    let mut unresumable = armed_connecting(LiveEngineKind::GeminiLive);
    unresumable.step(
        LiveEvent::Server(LiveServerEvent::ResumptionUpdate {
            resumable: false,
            handle: "handle-dropped".to_owned(),
        }),
        NOW,
        JITTER_NEUTRAL,
    );
    unresumable.step(LiveEvent::RecvClosed, NOW, JITTER_NEUTRAL);
    assert_eq!(
        setup_frames(&unresumable.step(LiveEvent::ReconnectElapsed, NOW, JITTER_NEUTRAL)),
        vec![None]
    );

    // `resumable: true` with an EMPTY handle → dropped (guard needs both).
    let mut empty = armed_connecting(LiveEngineKind::GeminiLive);
    empty.step(
        LiveEvent::Server(LiveServerEvent::ResumptionUpdate {
            resumable: true,
            handle: String::new(),
        }),
        NOW,
        JITTER_NEUTRAL,
    );
    empty.step(LiveEvent::RecvClosed, NOW, JITTER_NEUTRAL);
    assert_eq!(
        setup_frames(&empty.step(LiveEvent::ReconnectElapsed, NOW, JITTER_NEUTRAL)),
        vec![None]
    );

    // OpenAI has no resume handle — the same server frame can never inject one.
    let mut openai = armed_connecting(LiveEngineKind::OpenAiRealtime);
    openai.step(
        LiveEvent::Server(LiveServerEvent::ResumptionUpdate {
            resumable: true,
            handle: "handle-openai".to_owned(),
        }),
        NOW,
        JITTER_NEUTRAL,
    );
    openai.step(LiveEvent::RecvClosed, NOW, JITTER_NEUTRAL);
    assert_eq!(
        setup_frames(&openai.step(LiveEvent::ReconnectElapsed, NOW, JITTER_NEUTRAL)),
        vec![None]
    );
}

#[test]
fn idle_and_goaway_never_reconnect_while_send_and_recv_failures_do() {
    let mut machine = armed_connecting(LiveEngineKind::GeminiLive);
    // The first server frame (even `GoAway`) moves Connecting → Streaming.
    assert!(machine
        .step(
            LiveEvent::Server(LiveServerEvent::GoAway),
            NOW,
            JITTER_NEUTRAL
        )
        .is_empty());
    assert_eq!(machine.phase(), Phase::Streaming);

    // R6: idle ≠ disconnect; GoAway is informational; deltas/errors skipped.
    // (`Flush` leads: the machine is NOT in flight yet, so §3.2 no-ops.)
    for event in [
        LiveEvent::Flush, // not in flight → §3.2 no-op
        LiveEvent::RecvIdle,
        LiveEvent::Server(LiveServerEvent::GoAway),
        LiveEvent::Server(LiveServerEvent::Delta),
        LiveEvent::Server(LiveServerEvent::ErrorFrame { code: Some(429) }),
        LiveEvent::Server(LiveServerEvent::Interim),
        LiveEvent::OpenFailed(TransportFailure::Connect), // N1: impossible pair
    ] {
        let effects = machine.step(event, NOW, JITTER_NEUTRAL);
        assert!(
            effects.is_empty(),
            "this event must never schedule recovery"
        );
        assert_eq!(machine.phase(), Phase::Streaming, "connection stays alive");
    }

    // A send failure = half-dead socket → drop it and recover (R6).
    assert_eq!(
        machine.step(LiveEvent::SendFailed, NOW, JITTER_NEUTRAL),
        vec![
            LiveEffect::CloseConnection,
            LiveEffect::ScheduleReconnect { delay_ms: 500 }
        ]
    );
    assert_eq!(machine.phase(), Phase::ReconnectWait);
}

#[test]
fn close_during_reconnect_wait_cancels_the_timer_and_closed_is_absorbing() {
    let mut machine = armed_connecting(LiveEngineKind::GeminiLive);
    machine.step(LiveEvent::RecvClosed, NOW, JITTER_NEUTRAL);
    assert_eq!(machine.phase(), Phase::ReconnectWait);

    // M2/R7: Close cancels the pending timer.
    assert_eq!(
        machine.step(LiveEvent::Close, NOW, JITTER_NEUTRAL),
        vec![LiveEffect::CloseConnection]
    );
    assert_eq!(machine.phase(), Phase::Closed);
    assert_eq!(machine.reconnect_delay(), None, "no timer survives Close");

    // The sleep that already elapsed hits a Closed reducer → NO socket (M2).
    assert!(machine
        .step(LiveEvent::ReconnectElapsed, NOW, JITTER_NEUTRAL)
        .is_empty());
    assert!(machine
        .step(
            LiveEvent::Server(LiveServerEvent::Final {
                text: "late phrase".to_owned(),
                item_id: None,
            }),
            NOW,
            JITTER_NEUTRAL
        )
        .is_empty());
    assert_eq!(machine.phase(), Phase::Closed);

    // Idempotent teardown: a second Close is allowed and changes nothing.
    assert_eq!(
        machine.step(LiveEvent::Close, NOW, JITTER_NEUTRAL),
        vec![LiveEffect::CloseConnection]
    );
    assert_eq!(machine.phase(), Phase::Closed);
}

#[test]
fn step_is_total_for_impossible_phase_event_pairs() {
    let mut machine = CloudMachine::new(LiveEngineKind::GeminiLive);
    // Armed only moves on StartSucceeded (N1 — no crash, no transition).
    for event in [
        LiveEvent::RecvClosed,
        LiveEvent::SendFailed,
        LiveEvent::OpenFailed(TransportFailure::Connect),
        LiveEvent::ReconnectElapsed,
        LiveEvent::Flush,
        LiveEvent::Server(LiveServerEvent::Interim),
    ] {
        assert!(machine.step(event, NOW, JITTER_NEUTRAL).is_empty());
        assert_eq!(machine.phase(), Phase::Armed);
    }
    assert_eq!(
        machine.step(LiveEvent::Close, NOW, JITTER_NEUTRAL),
        vec![LiveEffect::CloseConnection]
    );
    assert_eq!(machine.phase(), Phase::Closed);
}

// --------------------- §8.5 U6 / M2 / D6 mapping -------------------------

#[test]
fn u6_emits_only_finalized_nonempty_text_and_interim_deltas_never_emit() {
    let mut machine = armed_connecting(LiveEngineKind::GeminiLive);
    // Interim: timestamps only, NEVER emitted (U6).
    assert!(machine
        .step(
            LiveEvent::Server(LiveServerEvent::Interim),
            10,
            JITTER_NEUTRAL
        )
        .is_empty());
    assert_eq!(machine.phase(), Phase::Streaming);

    // A finalized phrase emits once, trimmed, is_final, then wakes flush.
    let effects = machine.step(
        LiveEvent::Server(LiveServerEvent::Final {
            text: "  hello world  ".to_owned(),
            item_id: None,
        }),
        20,
        JITTER_NEUTRAL,
    );
    let emissions = confirmed(&effects);
    assert_eq!(emissions.len(), 1);
    assert_eq!(emissions[0].text, "hello world");
    assert!(emissions[0].is_final, "U6: confirmed-only, is_final=true");
    assert_eq!(
        emissions[0].segment_seq, -1,
        "live emissions carry segment_seq -1"
    );
    assert_eq!(
        effects.last(),
        Some(&LiveEffect::WakeFlush),
        "the phrase is delivered BEFORE flush waiters are woken (§3.2 order)"
    );

    // Whitespace/empty text is turn bookkeeping only — never an emission.
    let empty_final = machine.step(
        LiveEvent::Server(LiveServerEvent::Final {
            text: "   ".to_owned(),
            item_id: None,
        }),
        30,
        JITTER_NEUTRAL,
    );
    assert!(
        confirmed(&empty_final).is_empty(),
        "empty text must never emit"
    );
    assert_eq!(empty_final, vec![LiveEffect::WakeFlush]);

    // Deltas and error frames are skipped entirely (D11/U6).
    assert!(machine
        .step(
            LiveEvent::Server(LiveServerEvent::Delta),
            40,
            JITTER_NEUTRAL
        )
        .is_empty());
    assert!(machine
        .step(
            LiveEvent::Server(LiveServerEvent::ErrorFrame { code: Some(500) }),
            40,
            JITTER_NEUTRAL
        )
        .is_empty());

    // A failed transcription closes the turn with NO transcript (D11).
    let failed = machine.step(
        LiveEvent::Server(LiveServerEvent::TranscriptionFailed {
            item_id: "item-9".to_owned(),
        }),
        50,
        JITTER_NEUTRAL,
    );
    assert!(confirmed(&failed).is_empty());
    assert_eq!(failed, vec![LiveEffect::WakeFlush]);
}

#[test]
fn flush_is_emitted_only_while_in_flight_and_completes_on_the_matching_turn() {
    // Gemini: no in-flight signal → flush_target None, Flush is a no-op.
    let mut gemini = armed_connecting(LiveEngineKind::GeminiLive);
    gemini.step(
        LiveEvent::Server(LiveServerEvent::Interim),
        10,
        JITTER_NEUTRAL,
    );
    assert_eq!(
        gemini.flush_target(),
        Some((1, 0)),
        "interim > final = in flight"
    );
    assert_eq!(
        gemini.step(LiveEvent::Flush, 20, JITTER_NEUTRAL),
        vec![LiveEffect::Send(LiveCommand::AudioStreamEnd)]
    );
    // The final closes the awaited turn → the waiter can return.
    gemini.step(
        LiveEvent::Server(LiveServerEvent::Final {
            text: "done".to_owned(),
            item_id: None,
        }),
        30,
        JITTER_NEUTRAL,
    );
    assert!(gemini.flush_done(1, 0));
    assert_eq!(gemini.flush_target(), None, "not in flight any more");

    // OpenAI: bytes since the last commit are the in-flight signal, the
    // commit resets them, and completion matches OUR item id (§3.2).
    let mut openai = armed_connecting(LiveEngineKind::OpenAiRealtime);
    assert_eq!(
        openai.flush_target(),
        None,
        "no pushed bytes → not in flight"
    );
    openai.note_audio_appended(3_200);
    assert_eq!(openai.flush_target(), Some((1, 0)));
    assert_eq!(
        openai.step(LiveEvent::Flush, 10, JITTER_NEUTRAL),
        vec![LiveEffect::Send(LiveCommand::Commit)]
    );
    assert_eq!(
        openai.flush_target(),
        None,
        "the OpenAI commit resets audio_since_commit"
    );
    // A DIFFERENT item completing must NOT satisfy our flush (cross-turn
    // completion order is not guaranteed).
    openai.step(
        LiveEvent::Server(LiveServerEvent::Committed {
            item_id: "ours".to_owned(),
        }),
        20,
        JITTER_NEUTRAL,
    );
    openai.step(
        LiveEvent::Server(LiveServerEvent::Final {
            text: "theirs".to_owned(),
            item_id: Some("other".to_owned()),
        }),
        30,
        JITTER_NEUTRAL,
    );
    assert!(
        !openai.flush_done(1, 0),
        "mismatched item id must not complete"
    );
    openai.step(
        LiveEvent::Server(LiveServerEvent::Final {
            text: "ours".to_owned(),
            item_id: Some("ours".to_owned()),
        }),
        40,
        JITTER_NEUTRAL,
    );
    assert!(
        openai.flush_done(1, 0),
        "OUR terminal item completes the flush"
    );
}
