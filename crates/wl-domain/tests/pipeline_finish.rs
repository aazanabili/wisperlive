//! Phase 10 finish-policy tests — `pipeline::finish_transcript` against
//! Python `llm_api.process_audio` + `chunked_engine._cleanup` (plan
//! rust-rewrite-phase10-pipeline).
//!
//! QA-owned, test-only: no production source is touched by this file.
//!
//! Python bindings pinned here (verbatim from `chunked_engine.py`):
//! * `_cleanup` (lines 140–164) — `cleanup_mode == "off"` returns `raw`
//!   BEFORE any provider call (144–145); `local-ollama` (146–151) and
//!   `cloud` (157–164) delegate to `llm_api.post_process_text`; every
//!   other mode raises `EngineUnavailableError(engine_id="cleanup",
//!   reason=str(config.cleanup_mode))` (152–156) before any provider is
//!   touched.
//! * `_cleanup` docstring (line 143) — "A cleanup failure RAISES (never a
//!   silent raw fallback, A6 s3b)": a stage-2 failure must surface as an
//!   `Err`, NEVER as `Ok(raw)`.
//!
//! Every test BUDGETS the injected stage-2 closure's invocation count, so
//! "off/unknown never reach stage 2" and "exactly one billable stage-2
//! call" are hard call-count assertions rather than observed side effects.
//! The suite performs no I/O, no network, and no file access.

use std::cell::Cell;

use wl_domain::{finish_transcript, UnknownCleanupMode};

/// The stage-1 transcript — a distorted artifact that must never surface
/// as a successful finish when cleanup was requested and then failed.
const RAW: &str = "helo wrld — stage-1 raw MUST NOT surface as Ok";

/// The rejected config tag: must round-trip byte-exact into the
/// fail-closed error and never be replaced by a generic string.
const UNKNOWN_MODE: &str = "auto-translate";

/// The stage-2 failure payload: must travel verbatim, unwrapped and
/// unrelayed, from the closure to the caller.
const STAGE2_ERROR: &str = "cleanup HTTP 500 from stage 2";

/// The caller-side error type. Stage-2 failures and the fail-closed mode
/// gate both leave through one boundary at the Python call site, where
/// `EngineUnavailableError` and `LLMError` escape `chunked_engine` the
/// same way.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FinishError {
    UnknownMode(UnknownCleanupMode),
    Stage2(String),
}

impl From<UnknownCleanupMode> for FinishError {
    fn from(mode: UnknownCleanupMode) -> Self {
        Self::UnknownMode(mode)
    }
}

// ---------------------------------------------------------------------------
// 1. cleanup = "off" — the stage-1 text IS the product; stage 2 must not
//    run at all (Python `_cleanup` line 144–145 returns before any call).
// ---------------------------------------------------------------------------

#[test]
fn off_returns_raw_verbatim_and_never_invokes_stage2() {
    let calls = Cell::new(0usize);

    let result: Result<String, FinishError> = finish_transcript("off", RAW, |_| {
        calls.set(calls.get() + 1);
        // If this closure ever runs, the counter assertion below fails
        // AND the Err proves "off" was not a raw pass-through.
        Err(FinishError::Stage2(
            "stage 2 must not run when off".to_owned(),
        ))
    });

    assert_eq!(
        result,
        Ok(RAW.to_owned()),
        "\"off\" hands back stage-1 text verbatim"
    );
    assert_eq!(calls.get(), 0, "\"off\" must reach zero provider calls");
}

#[test]
fn off_accepts_an_empty_transcript_without_erroring() {
    let calls = Cell::new(0usize);

    let result: Result<String, FinishError> = finish_transcript("off", "", |_| {
        calls.set(calls.get() + 1);
        Err(FinishError::Stage2(
            "stage 2 must not run when off".to_owned(),
        ))
    });

    assert_eq!(result, Ok(String::new()));
    assert_eq!(calls.get(), 0);
}

// ---------------------------------------------------------------------------
// 2. cleanup = "cloud" / "local-ollama" — delegate the stage-1 text
//    byte-for-byte, EXACTLY once (one billable call, never a retry).
// ---------------------------------------------------------------------------

#[test]
fn cloud_delegates_the_raw_text_byte_for_byte_exactly_once() {
    let calls = Cell::new(0usize);

    let result = finish_transcript("cloud", RAW, |text| {
        calls.set(calls.get() + 1);
        assert_eq!(text, RAW, "stage 2 must receive the stage-1 text unchanged");
        Ok::<_, FinishError>(format!("cleaned:{text}"))
    });

    assert_eq!(result, Ok(format!("cleaned:{RAW}")));
    assert_eq!(calls.get(), 1, "one billable stage-2 call — never a retry");
}

#[test]
fn local_ollama_delegates_the_raw_text_byte_for_byte_exactly_once() {
    let calls = Cell::new(0usize);

    let result = finish_transcript("local-ollama", RAW, |text| {
        calls.set(calls.get() + 1);
        assert_eq!(text, RAW, "stage 2 must receive the stage-1 text unchanged");
        Ok::<_, FinishError>(format!("cleaned:{text}"))
    });

    assert_eq!(result, Ok(format!("cleaned:{RAW}")));
    assert_eq!(calls.get(), 1, "one billable stage-2 call — never a retry");
}

#[test]
fn stage2_ok_text_is_returned_verbatim_without_trimming_or_rewriting() {
    let result = finish_transcript("cloud", RAW, |_| {
        Ok::<_, FinishError>("  padded stage-2 output  ".to_owned())
    });

    // `_cleanup` hands `post_process_text`'s return back untouched; the
    // caller (`chunked_engine.process` line 91–93) owns any trimming.
    assert_eq!(result, Ok("  padded stage-2 output  ".to_owned()));
}

#[test]
fn empty_raw_is_delegated_verbatim_when_cleanup_is_on() {
    let calls = Cell::new(0usize);

    let result = finish_transcript("cloud", "", |text| {
        calls.set(calls.get() + 1);
        assert_eq!(
            text, "",
            "an empty stage-1 transcript is passed through unchanged"
        );
        Ok::<_, FinishError>(String::new())
    });

    assert_eq!(result, Ok(String::new()));
    assert_eq!(calls.get(), 1);
}

// ---------------------------------------------------------------------------
// 3. THE PLAN BINDING: a stage-2 Err must NOT become Ok(raw) — for either
//    provider mode, and the error payload travels verbatim (no wrapping,
//    no retry, no substitution of the raw transcript).
// ---------------------------------------------------------------------------

#[test]
fn cloud_stage2_err_is_never_promoted_to_ok_raw() {
    let calls = Cell::new(0usize);

    let result = finish_transcript("cloud", RAW, |text| {
        calls.set(calls.get() + 1);
        assert_eq!(text, RAW);
        Err(FinishError::Stage2(STAGE2_ERROR.to_owned()))
    });

    assert_ne!(
        result,
        Ok(RAW.to_owned()),
        "A6 s3b: a cleanup failure must never surface as the raw transcript"
    );
    match result {
        Err(FinishError::Stage2(payload)) => {
            assert_eq!(
                payload, STAGE2_ERROR,
                "the stage-2 error is propagated verbatim"
            )
        }
        other => panic!("stage-2 Err must propagate unchanged, got {other:?}"),
    }
    assert_eq!(calls.get(), 1, "no retry is injected around stage 2");
}

#[test]
fn local_ollama_stage2_err_is_never_promoted_to_ok_raw() {
    let calls = Cell::new(0usize);

    let result = finish_transcript("local-ollama", RAW, |_| {
        calls.set(calls.get() + 1);
        Err(FinishError::Stage2(STAGE2_ERROR.to_owned()))
    });

    assert_ne!(
        result,
        Ok(RAW.to_owned()),
        "A6 s3b: a cleanup failure must never surface as the raw transcript"
    );
    match result {
        Err(FinishError::Stage2(payload)) => assert_eq!(payload, STAGE2_ERROR),
        other => panic!("stage-2 Err must propagate unchanged, got {other:?}"),
    }
    assert_eq!(calls.get(), 1, "no silent cloud fallback, no retry");
}

// ---------------------------------------------------------------------------
// 4. Unknown mode — fail closed with UnknownCleanupMode BEFORE stage 2
//    (Python raises EngineUnavailableError at line 152–156; D6: never raw
//    text and never a silent cloud/ollama fallback). The tag match is
//    byte-exact and case-sensitive, like Python's string comparison.
// ---------------------------------------------------------------------------

#[test]
fn every_unknown_mode_fails_closed_and_never_invokes_stage2() {
    for mode in ["nope", "", "auto", "Cloud", "OFF", " off", "off ", "cloud "] {
        let calls = Cell::new(0usize);

        let result: Result<String, FinishError> = finish_transcript(mode, RAW, |_| {
            calls.set(calls.get() + 1);
            // A fallback would hand the RAW transcript back as success.
            Ok(RAW.to_owned())
        });

        match result {
            Err(FinishError::UnknownMode(err)) => {
                assert_eq!(err.mode(), mode, "the rejected tag round-trips byte-exact")
            }
            other => panic!("cleanup mode {mode:?} must fail closed, got {other:?}"),
        }
        assert_eq!(
            calls.get(),
            0,
            "an unknown mode must be rejected before any provider call"
        );
    }
}

#[test]
fn unknown_mode_error_carries_the_tag_and_never_the_transcript() {
    let calls = Cell::new(0usize);

    let result: Result<String, FinishError> = finish_transcript(UNKNOWN_MODE, RAW, |_| {
        calls.set(calls.get() + 1);
        Ok(RAW.to_owned())
    });

    let err = match result {
        Err(FinishError::UnknownMode(err)) => err,
        other => panic!("unknown mode must be Err, got {other:?}"),
    };
    assert_eq!(err.mode(), UNKNOWN_MODE);

    // Error hygiene: diagnostics stay leak-free — the mode tag only.
    let rendered = err.to_string();
    assert!(
        rendered.contains(UNKNOWN_MODE),
        "the diagnostic names the rejected tag: {rendered}"
    );
    assert!(
        !rendered.contains(RAW),
        "the transcript must never leak into a diagnostic: {rendered}"
    );
    assert!(
        !format!("{err:?}").contains(RAW),
        "the transcript must never leak into Debug either"
    );
    assert_eq!(
        calls.get(),
        0,
        "the mode gate fires before any provider is touched"
    );
}

#[test]
fn unknown_mode_converts_into_the_plain_domain_error_without_a_wrapper() {
    let calls = Cell::new(0usize);

    let result: Result<String, UnknownCleanupMode> = finish_transcript("nope", RAW, |_| {
        calls.set(calls.get() + 1);
        Ok(RAW.to_owned())
    });

    assert_eq!(
        result,
        Err(UnknownCleanupMode::new("nope")),
        "the blanket From<UnknownCleanupMode> path needs no newtype at the call site"
    );
    assert_eq!(calls.get(), 0);
}

// ---------------------------------------------------------------------------
// 4b. Display hardening — a hostile config tag carrying a raw newline must
//     NOT be echoed into a user-visible diagnostic (newline/terminal log
//     injection; the tag is config-supplied, not transcript text). `mode()`
//     may still return the raw tag byte-exact for programmatic handling.
// ---------------------------------------------------------------------------

#[test]
fn display_never_emits_a_raw_newline_or_the_raw_tag() {
    /// A hostile/odd config tag: raw newline + a decoy-looking suffix.
    const HOSTILE_MODE: &str = "off\nsecret";

    let err = UnknownCleanupMode::new(HOSTILE_MODE);

    // The accessor keeps the byte-exact tag — Display hardening must not
    // rewrite what `mode()` returns.
    assert_eq!(
        err.mode(),
        HOSTILE_MODE,
        "mode() still round-trips the raw tag byte-exact"
    );

    let rendered = err.to_string();
    assert!(
        !rendered.contains('\n'),
        "Display must not emit a raw newline (log injection): {rendered:?}"
    );
    assert!(
        !rendered.contains('\r'),
        "Display must not emit a raw carriage return: {rendered:?}"
    );
    assert!(
        !rendered.contains(HOSTILE_MODE),
        "Display must not echo the raw tag: {rendered:?}"
    );
    assert!(
        rendered.contains("cleanup mode is not available yet"),
        "the diagnostic still explains the failure: {rendered:?}"
    );
}

// ---------------------------------------------------------------------------
// 5. The fail-closed error is a plain, thread-safe standard error.
// ---------------------------------------------------------------------------

fn assert_std_error_bounds<T: std::error::Error + Clone + PartialEq + Send + Sync + 'static>() {}

#[test]
fn unknown_cleanup_mode_meets_the_std_error_bounds() {
    assert_std_error_bounds::<UnknownCleanupMode>();
}
