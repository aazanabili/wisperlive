//! Phase 8 H6 retry-policy tests — attempt budgets of `retry.rs` against
//! Python `llm_api.py` (plan rust-rewrite-phase8-retry, step 8.1).
//!
//! QA-owned, test-only: no production source is touched by this file.
//!
//! Python bindings pinned here (verbatim from `llm_api.py`):
//! * `fetch_models` (lines 193–219) — idempotent `GET /models` re-enters
//!   `_request_json` EXACTLY once, and only from `LLMNetworkError`
//!   (line 202). `LLMError` (any 4xx/5xx, non-JSON, odd shape) falls
//!   straight through `except LLMError: raise` (line 214) — never retried.
//! * `transcribe_audio` / `post_process_text` — non-idempotent
//!   `POST /chat/completions` calls `_request_json` once (lines 282, 311);
//!   the module docstring "No auto-retry on completions (H6)" makes the
//!   single call unconditional: a billable replay may double-charge.
//!
//! Classification parity: `URLError`/`TimeoutError`/`OSError` →
//! `LLMNetworkError` → [`AttemptFailure::Transport`]; `HTTPError`,
//! over-size and non-JSON bodies → `LLMError` → [`AttemptFailure::Definitive`].
//!
//! Every test counts invocations of the injected call, so "may run twice
//! only on Transport" and "exactly once" are asserted as hard budgets, not
//! as observed side effects.

use std::cell::Cell;

use wl_domain::retry::{call_billable_post, call_idempotent_get, AttemptFailure};

/// A payload that must survive verbatim: the module forbids logging,
/// formatting, or redacting error payloads — the caller owns the sink.
const RAW_PAYLOAD: &str =
    "Could not reach the provider: https://api.example/v1/models?key=sk-live-DO-NOT-REDACT";

// ---------------------------------------------------------------------------
// 1. GET — success path: exactly ONE attempt (parity: first `_request_json`
//    returning normally ends `fetch_models`).
// ---------------------------------------------------------------------------

#[test]
fn get_success_runs_the_call_exactly_once() {
    let calls = Cell::new(0usize);

    let result = call_idempotent_get(|| {
        calls.set(calls.get() + 1);
        Ok::<_, AttemptFailure<&'static str>>("model-list")
    });

    assert_eq!(result, Ok("model-list"));
    assert_eq!(calls.get(), 1, "a successful first attempt is never re-run");
}

// ---------------------------------------------------------------------------
// 2. GET — Transport failure is the ONLY state allowed a second run.
// ---------------------------------------------------------------------------

#[test]
fn get_transport_failure_is_retried_exactly_once_then_succeeds() {
    let calls = Cell::new(0usize);

    let result = call_idempotent_get(|| {
        let nth = calls.get();
        calls.set(nth + 1);
        if nth == 0 {
            Err(AttemptFailure::Transport("connect timed out"))
        } else {
            Ok("model-list")
        }
    });

    assert_eq!(result, Ok("model-list"));
    assert_eq!(
        calls.get(),
        2,
        "H6: idempotent GET gets exactly ONE extra attempt on Transport"
    );
}

#[test]
fn get_second_transport_failure_is_capped_at_two_attempts_total() {
    let calls = Cell::new(0usize);

    let result = call_idempotent_get(|| {
        calls.set(calls.get() + 1);
        Err::<&'static str, _>(AttemptFailure::Transport("dns resolution failed"))
    });

    assert_eq!(
        result,
        Err(AttemptFailure::Transport("dns resolution failed"))
    );
    assert_eq!(
        calls.get(),
        2,
        "H6: exactly ONE extra attempt — a third invocation must never happen"
    );
}

#[test]
fn get_second_attempt_outcome_is_returned_verbatim_including_definitive() {
    let calls = Cell::new(0usize);

    // First attempt: transport. Second: the provider answers 429 — Python's
    // bare re-raise surfaces that verdict, it is not converted or retried.
    let result = call_idempotent_get(|| {
        let nth = calls.get();
        calls.set(nth + 1);
        if nth == 0 {
            Err(AttemptFailure::Transport("read reset"))
        } else {
            Err::<&'static str, _>(AttemptFailure::Definitive("HTTP 429"))
        }
    });

    assert_eq!(result, Err(AttemptFailure::Definitive("HTTP 429")));
    assert_eq!(calls.get(), 2, "the retry budget is consumed, not extended");
}

// ---------------------------------------------------------------------------
// 3. GET — a Definitive failure (4xx/5xx, non-JSON, over-size) is NOT
//    retried: the exchange already completed at the provider (H6).
// ---------------------------------------------------------------------------

#[test]
fn get_definitive_failure_is_never_retried() {
    let calls = Cell::new(0usize);

    let result = call_idempotent_get(|| {
        calls.set(calls.get() + 1);
        Err::<&'static str, _>(AttemptFailure::Definitive("HTTP 500"))
    });

    assert_eq!(result, Err(AttemptFailure::Definitive("HTTP 500")));
    assert_eq!(
        calls.get(),
        1,
        "a Definitive failure must be surfaced after ONE attempt — never replayed"
    );
}

#[test]
fn get_definitive_failure_payload_is_returned_untouched() {
    // No logging / formatting / redaction inside the policy: the exact
    // bytes handed in come back out, credentials included.
    let result = call_idempotent_get(|| -> Result<&'static str, AttemptFailure<String>> {
        Err(AttemptFailure::Definitive(RAW_PAYLOAD.to_owned()))
    });

    assert_eq!(
        result,
        Err(AttemptFailure::Definitive(RAW_PAYLOAD.to_owned())),
        "error payloads flow through verbatim (retry.rs plan binding)"
    );
}

// ---------------------------------------------------------------------------
// 4. POST — EXACTLY one attempt, success or failure (H6: a replay may bill
//    the same work twice, so even a Transport failure is never retried).
// ---------------------------------------------------------------------------

#[test]
fn post_success_runs_the_call_exactly_once() {
    let calls = Cell::new(0usize);

    let result = call_billable_post(|| {
        calls.set(calls.get() + 1);
        Ok::<_, AttemptFailure<&'static str>>("completion")
    });

    assert_eq!(result, Ok("completion"));
    assert_eq!(calls.get(), 1, "POST runs exactly once, success path");
}

#[test]
fn post_transport_failure_runs_exactly_once_and_is_never_retried() {
    let calls = Cell::new(0usize);

    // The SAME failure class that earns GET a second run must NOT earn POST
    // one: `llm_api.py` calls `_request_json` a single time (H6).
    let result = call_billable_post(|| {
        calls.set(calls.get() + 1);
        Err::<&'static str, _>(AttemptFailure::Transport("connection reset by peer"))
    });

    assert_eq!(
        result,
        Err(AttemptFailure::Transport("connection reset by peer"))
    );
    assert_eq!(
        calls.get(),
        1,
        "billable POST: Transport failure is surfaced, never replayed"
    );
}

#[test]
fn post_definitive_failure_runs_exactly_once() {
    let calls = Cell::new(0usize);

    let result = call_billable_post(|| {
        calls.set(calls.get() + 1);
        Err::<&'static str, _>(AttemptFailure::Definitive("HTTP 401"))
    });

    assert_eq!(result, Err(AttemptFailure::Definitive("HTTP 401")));
    assert_eq!(calls.get(), 1, "billable POST: Definitive failure, one run");
}

#[test]
fn post_failure_payload_is_returned_untouched() {
    let result = call_billable_post(|| -> Result<&'static str, AttemptFailure<String>> {
        Err(AttemptFailure::Transport(RAW_PAYLOAD.to_owned()))
    });

    assert_eq!(
        result,
        Err(AttemptFailure::Transport(RAW_PAYLOAD.to_owned())),
        "error payloads flow through verbatim (retry.rs plan binding)"
    );
}
