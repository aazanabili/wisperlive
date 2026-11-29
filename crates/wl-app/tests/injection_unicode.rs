//! Phase 18 — fake-only Unicode-injection tests (plan
//! rust-rewrite-phase18-injection, a5 §9 "Pure event building"), the 1:1
//! mirror of `test_typer_actor::UnicodeInjectionTests`.
//!
//! OS-DISCIPLINE GUARANTEE: the only sink in this file is [`RecordingSink`],
//! an in-process fake. Nothing here calls `SendInput`, `OpenClipboard`,
//! `XOpenDisplay`, or shells out to `xclip`/`xsel` — this binary cannot type
//! into (or read from) the real desktop even by accident (a5 §9 mechanism:
//! the FFI entry points are private to their adapter crates, so an
//! integration test can only reach policy through the injected ports).

use std::cell::{Cell, RefCell};

use wl_app::error::InjectionError;
use wl_app::injection::unicode::{
    paste_key_events, send_unicode_text, shift_left_events, submit_batches, tap_shift_left,
    unicode_events, utf16_units,
};
use wl_app::ports::injection::{
    InjectorPort, InputEvent, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAX_INPUT_EVENTS, VK_CONTROL,
    VK_LEFT, VK_SHIFT, VK_V,
};

/// A pure recording fake: captures every chunk the policy submits, counts
/// paste-keystroke calls, and never touches an OS API. `fail_after` makes the
/// Nth chunk fail with [`InjectionError::PartialInject`] — the exact verdict a
/// real adapter MUST surface when the OS accepts fewer events than sent
/// (UIPI honesty, a5 §8.5).
struct RecordingSink {
    windows: bool,
    fail_after: Option<usize>,
    chunks: RefCell<Vec<Vec<InputEvent>>>,
    paste_keys: Cell<usize>,
}

impl RecordingSink {
    /// A Windows-shaped sink (`is_windows == true`) that accepts everything.
    fn windows_sink() -> Self {
        Self {
            windows: true,
            fail_after: None,
            chunks: RefCell::new(Vec::new()),
            paste_keys: Cell::new(0),
        }
    }

    /// A Windows-shaped sink whose `limit`-th submitted chunk is reported as a
    /// half-sent injection.
    fn short_count_after(limit: usize) -> Self {
        Self {
            windows: true,
            fail_after: Some(limit),
            chunks: RefCell::new(Vec::new()),
            paste_keys: Cell::new(0),
        }
    }

    /// A non-Windows (`X11`-shaped) sink: select-back must refuse on it.
    fn x11_sink() -> Self {
        Self {
            windows: false,
            fail_after: None,
            chunks: RefCell::new(Vec::new()),
            paste_keys: Cell::new(0),
        }
    }

    fn chunk_sizes(&self) -> Vec<usize> {
        self.chunks.borrow().iter().map(Vec::len).collect()
    }

    fn events(&self) -> Vec<InputEvent> {
        self.chunks.borrow().iter().flatten().cloned().collect()
    }

    fn paste_key_calls(&self) -> usize {
        self.paste_keys.get()
    }
}

impl InjectorPort for RecordingSink {
    fn send_input_chunk(&self, events: &[InputEvent]) -> Result<(), InjectionError> {
        let mut chunks = self.chunks.borrow_mut();
        if let Some(limit) = self.fail_after {
            if chunks.len() >= limit {
                return Err(InjectionError::PartialInject);
            }
        }
        chunks.push(events.to_vec());
        Ok(())
    }

    fn send_paste_key(&self) -> Result<(), InjectionError> {
        self.paste_keys.set(self.paste_keys.get() + 1);
        Ok(())
    }

    fn is_windows(&self) -> bool {
        self.windows
    }
}

// ---------------------------------------------------------------------------
// UnicodeInjectionTests — scan codes cannot emit Arabic; one key-down/up pair
// per UTF-16 code unit is the whole reason this slice exists (a5 §4).
// ---------------------------------------------------------------------------

#[test]
fn arabic_text_emits_one_down_up_pair_per_utf16_unit_with_zero_virtual_key() {
    let text = "مرحبا بالعالم"; // Arabic + space, all BMP
    let sink = RecordingSink::windows_sink();
    send_unicode_text(&sink, text).expect("the bounded Unicode submit succeeds");

    let units = utf16_units(text);
    assert_eq!(
        units.len(),
        text.chars().count(),
        "BMP chars encode to one unit"
    );
    assert_eq!(units.len(), 13, "the proposal's Arabic vector has 13 chars");

    let events = sink.events();
    assert_eq!(events.len(), 2 * units.len(), "down + up per UTF-16 unit");
    assert_eq!(
        events.len(),
        2 * text.chars().count(),
        "2 x len(text) parity"
    );

    for (pair, unit) in events.chunks(2).zip(&units) {
        assert_eq!(pair.len(), 2, "exactly one down/up pair per unit");
        assert_eq!(
            pair[0],
            InputEvent {
                virtual_key: 0,
                scan: *unit,
                flags: KEYEVENTF_UNICODE,
            },
            "key-down carries the UTF-16 unit in wScan and wVk == 0"
        );
        assert_eq!(
            pair[1],
            InputEvent {
                virtual_key: 0,
                scan: *unit,
                flags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
            },
            "key-up is the same unit with KEYEVENTF_KEYUP set"
        );
    }
    assert_eq!(
        sink.paste_key_calls(),
        0,
        "the Unicode path never issues the X11 paste keystroke"
    );
}

#[test]
fn emoji_surrogate_pair_yields_two_units_and_four_events() {
    let text = "\u{1F600}"; // astral plane -> UTF-16 surrogate pair
    let units = utf16_units(text);
    assert_eq!(units.len(), 2, "U+1F600 is TWO UTF-16 code units");
    assert_eq!(units[0], 0xD83D, "high surrogate");
    assert_eq!(units[1], 0xDE00, "low surrogate");
    assert_eq!(unicode_events(text).len(), 4, "2 units x (down + up)");

    let sink = RecordingSink::windows_sink();
    send_unicode_text(&sink, text).expect("the bounded Unicode submit succeeds");
    assert_eq!(
        sink.chunk_sizes(),
        vec![4],
        "one 4-event chunk reaches the OS"
    );
    assert_eq!(
        sink.events()[0],
        InputEvent {
            virtual_key: 0,
            scan: 0xD83D,
            flags: KEYEVENTF_UNICODE,
        },
        "the first event carries the high surrogate"
    );
}

#[test]
fn empty_text_leaves_the_sink_completely_untouched() {
    let sink = RecordingSink::windows_sink();
    send_unicode_text(&sink, "").expect("empty text is an early-return Ok");
    submit_batches(&sink, &[]).expect("an empty event slice is an early-return Ok");
    assert!(unicode_events("").is_empty(), "no events are even built");
    assert!(
        shift_left_events(0).is_empty(),
        "a zero count builds nothing"
    );
    assert!(
        sink.chunk_sizes().is_empty() && sink.paste_key_calls() == 0,
        "the OS-facing sink must never be called for empty input"
    );
}

// ---------------------------------------------------------------------------
// Batching (a5 §8.4): bounded at MAX_INPUT_EVENTS, and a half-sent injection
// never pretends success — later chunks are never attempted after a failure.
// ---------------------------------------------------------------------------

#[test]
fn three_hundred_events_submit_as_two_bounded_chunks_of_256_then_44() {
    let text = "م".repeat(150); // 150 BMP chars -> 300 events
    let events = unicode_events(&text);
    assert_eq!(
        events.len(),
        300,
        "the proposal's chunking vector is 300 events"
    );
    assert!(events.len() > MAX_INPUT_EVENTS);

    let sink = RecordingSink::windows_sink();
    submit_batches(&sink, &events).expect("every chunk is accepted");

    let sizes = sink.chunk_sizes();
    assert_eq!(
        sizes,
        vec![MAX_INPUT_EVENTS, 300 - MAX_INPUT_EVENTS],
        "300 events split into exactly [256, 44]"
    );
    assert!(
        sizes.iter().all(|size| *size <= MAX_INPUT_EVENTS),
        "every batch stays bounded at MAX_INPUT_EVENTS"
    );
}

#[test]
fn a_short_chunk_surfaces_as_partial_inject_and_later_chunks_are_never_sent() {
    let text = "م".repeat(300); // 600 events -> three chunks [256, 256, 88]
    let events = unicode_events(&text);
    assert_eq!(events.len(), 600);

    // The fake accepts the FIRST chunk and then reports a short count, the
    // way `SendInput` does when UIPI rejects input to a higher-integrity
    // target (a5 §8.5).
    let sink = RecordingSink::short_count_after(1);
    let outcome = submit_batches(&sink, &events);

    assert_eq!(
        outcome,
        Err(InjectionError::PartialInject),
        "a half-sent injection must surface, never be reported as success"
    );
    assert_eq!(
        sink.chunk_sizes(),
        vec![MAX_INPUT_EVENTS],
        "chunks after the failure are never attempted"
    );
    assert_eq!(
        outcome
            .expect_err("partial injection is an error")
            .to_string(),
        "Could not inject keystrokes into the active window.",
        "the user-safe Display string is verbatim Python `PasteError` (auto_typer L243)"
    );
}

// ---------------------------------------------------------------------------
// tap_shift_left (auto_typer L262-275) — Windows-only select-back.
// ---------------------------------------------------------------------------

#[test]
fn tap_shift_left_holds_shift_while_count_left_taps_run() {
    let sink = RecordingSink::windows_sink();
    tap_shift_left(&sink, 3).expect("a Windows sink supports select-back");

    let events = sink.events();
    assert_eq!(
        events.len(),
        2 + 2 * 3,
        "SHIFT down + count x (LEFT down/up) + SHIFT up"
    );
    assert_eq!(
        events[0],
        InputEvent {
            virtual_key: VK_SHIFT,
            scan: 0,
            flags: 0,
        },
        "SHIFT is pressed first and held for the whole span"
    );
    for tap in events[1..7].chunks(2) {
        assert_eq!(
            tap[0],
            InputEvent {
                virtual_key: VK_LEFT,
                scan: 0,
                flags: 0,
            }
        );
        assert_eq!(
            tap[1],
            InputEvent {
                virtual_key: VK_LEFT,
                scan: 0,
                flags: KEYEVENTF_KEYUP,
            }
        );
    }
    assert_eq!(
        events[7],
        InputEvent {
            virtual_key: VK_SHIFT,
            scan: 0,
            flags: KEYEVENTF_KEYUP,
        },
        "SHIFT is released last"
    );
    assert_eq!(
        shift_left_events(3),
        events,
        "the pure builder and the submitted sequence agree"
    );
}

#[test]
fn non_positive_select_back_counts_are_no_ops() {
    let sink = RecordingSink::windows_sink();
    tap_shift_left(&sink, 0).expect("count <= 0 is a no-op");
    tap_shift_left(&sink, -5).expect("a negative count is a no-op as well");
    assert!(
        sink.chunk_sizes().is_empty() && sink.paste_key_calls() == 0,
        "a no-op count must leave the sink completely untouched"
    );
}

#[test]
fn select_back_on_a_non_windows_sink_is_refused_with_the_verbatim_fallback_message() {
    let sink = RecordingSink::x11_sink();
    let outcome = tap_shift_left(&sink, 3);
    assert_eq!(
        outcome,
        Err(InjectionError::SelectBackUnsupported),
        "Linux polish stays insert-only (A6 s4.2)"
    );
    assert_eq!(
        outcome
            .expect_err("select-back is refused on a non-Windows sink")
            .to_string(),
        "Select-back replace is available on Windows only; using insert instead.",
        "the user-safe Display string is verbatim Python `PasteError` (auto_typer L269)"
    );
    assert!(
        sink.chunk_sizes().is_empty(),
        "no keystroke is built when select-back is unsupported"
    );
}

// ---------------------------------------------------------------------------
// `_send_paste_keystroke` dispatch payload (auto_typer L36-46).
// ---------------------------------------------------------------------------

#[test]
fn paste_key_events_are_ctrl_down_then_v_down_then_v_up_then_ctrl_up() {
    let events = paste_key_events();
    assert_eq!(events.len(), 4, "exactly one Ctrl+V keystroke");
    assert_eq!(
        events[0],
        InputEvent {
            virtual_key: VK_CONTROL,
            scan: 0,
            flags: 0,
        }
    );
    assert_eq!(
        events[1],
        InputEvent {
            virtual_key: VK_V,
            scan: 0,
            flags: 0,
        }
    );
    assert_eq!(
        events[2],
        InputEvent {
            virtual_key: VK_V,
            scan: 0,
            flags: KEYEVENTF_KEYUP,
        }
    );
    assert_eq!(
        events[3],
        InputEvent {
            virtual_key: VK_CONTROL,
            scan: 0,
            flags: KEYEVENTF_KEYUP,
        }
    );
}
