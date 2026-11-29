//! Unicode injection event construction (plan rust-rewrite-phase18-injection,
//! a5 §4) — the pure half of `auto_typer.py` L217-275.
//!
//! WHY pure: `send_unicode_text` exists because scan codes CANNOT emit
//! Arabic — one key-down/up pair per UTF-16 code unit is the whole reason
//! the Win32 sink exists. Building those triples is data transformation, so
//! it lives here (zero FFI); only the final bounded submit crosses the
//! [`InjectorPort`] seam. Every function is a no-op on empty input: an empty
//! slice must leave the sink completely untouched (Python early-returns).

use crate::error::InjectionError;
use crate::ports::injection::{
    InjectorPort, InputEvent, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAX_INPUT_EVENTS, VK_CONTROL,
    VK_LEFT, VK_SHIFT, VK_V,
};

/// `text.encode("utf-16-le")` split into 16-bit code units — surrogate
/// pairs are TWO units, so an emoji U+1F600 yields 4 events downstream
/// (auto_typer L253-258).
pub fn utf16_units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

/// The `(wVk, wScan, dwFlags)` pairs `send_unicode_text` sends: for each
/// UTF-16 unit a key-DOWN `(0, unit, KEYEVENTF_UNICODE)` then a key-UP
/// `(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP)`. `wVk` is ALWAYS `0` —
/// no scan-code mapping (auto_typer L255-258); text never enters this type
/// beyond the codes themselves (no transcript can escape).
pub fn unicode_events(text: &str) -> Vec<InputEvent> {
    let mut events = Vec::new();
    for unit in utf16_units(text) {
        events.push(InputEvent {
            virtual_key: 0,
            scan: unit,
            flags: KEYEVENTF_UNICODE,
        });
        events.push(InputEvent {
            virtual_key: 0,
            scan: unit,
            flags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
        });
    }
    events
}

/// `_send_paste_keystroke`'s Windows dispatch payload: Ctrl down, `v`
/// down, `v` up, Ctrl up (auto_typer L36-46 — the `keyboard` package is
/// banned in Rust, so VK-based Ctrl+V goes through the same `SendInput`;
/// shortcut interception is layout-independent, flagged for SecOps review).
pub fn paste_key_events() -> [InputEvent; 4] {
    [
        InputEvent {
            virtual_key: VK_CONTROL,
            scan: 0,
            flags: 0,
        },
        InputEvent {
            virtual_key: VK_V,
            scan: 0,
            flags: 0,
        },
        InputEvent {
            virtual_key: VK_V,
            scan: 0,
            flags: KEYEVENTF_KEYUP,
        },
        InputEvent {
            virtual_key: VK_CONTROL,
            scan: 0,
            flags: KEYEVENTF_KEYUP,
        },
    ]
}

/// `tap_shift_left`'s event list (auto_typer L262-275): SHIFT held while
/// `count` × VK_LEFT taps run — char-precise select-back bounded by the
/// polish caller to one span. `count <= 0` builds NOTHING (a no-op the sink
/// never sees).
pub fn shift_left_events(count: i32) -> Vec<InputEvent> {
    if count <= 0 {
        return Vec::new();
    }
    let mut events = Vec::with_capacity(2 + 2 * count as usize);
    events.push(InputEvent {
        virtual_key: VK_SHIFT,
        scan: 0,
        flags: 0,
    });
    for _ in 0..count {
        events.push(InputEvent {
            virtual_key: VK_LEFT,
            scan: 0,
            flags: 0,
        });
        events.push(InputEvent {
            virtual_key: VK_LEFT,
            scan: 0,
            flags: KEYEVENTF_KEYUP,
        });
    }
    events.push(InputEvent {
        virtual_key: VK_SHIFT,
        scan: 0,
        flags: KEYEVENTF_KEYUP,
    });
    events
}

/// `_send_input_batch`'s policy half (auto_typer L217-244): split into
/// chunks of [`MAX_INPUT_EVENTS`] (300 events → sink calls `[256, 44]`),
/// submit each ONE chunk at a time, and stop at the FIRST `Err` — later
/// chunks are never attempted, so a half-sent injection can never be
/// followed by more input. Success returns only when EVERY chunk was
/// accepted; the adapter contract guarantees a short chunk surfaces as
/// [`InjectionError::PartialInject`] rather than a silent `Ok`.
pub fn submit_batches(
    sink: &dyn InjectorPort,
    events: &[InputEvent],
) -> Result<(), InjectionError> {
    for chunk in events.chunks(MAX_INPUT_EVENTS) {
        sink.send_input_chunk(chunk)?;
    }
    Ok(())
}

/// `send_unicode_text` (auto_typer L247-259): empty text → the sink is
/// untouched; otherwise build the Unicode pairs and submit them bounded.
/// The sink's `is_windows` gate is deliberately NOT consulted here — on the
/// Linux composition path the actor never dispatches the Unicode sender
/// (a5 §7 `default_sender` contract, pinned by its own parity test).
pub fn send_unicode_text(sink: &dyn InjectorPort, text: &str) -> Result<(), InjectionError> {
    if text.is_empty() {
        return Ok(());
    }
    submit_batches(sink, &unicode_events(text))
}

/// `tap_shift_left` (auto_typer L262-275): `count <= 0` → no-op with the
/// sink untouched; Windows → bounded SHIFT+LEFT select-back; any non-Windows
/// sink → [`InjectionError::SelectBackUnsupported`] with the verbatim
/// Python message so the polish caller falls back to insert (A6 s4.2 —
/// Linux stays insert-only). The platform check reads the INJECTED
/// `_IS_WINDOWS` seam; `wl-app` never probes the OS itself.
pub fn tap_shift_left(sink: &dyn InjectorPort, count: i32) -> Result<(), InjectionError> {
    if count <= 0 {
        return Ok(());
    }
    if !sink.is_windows() {
        return Err(InjectionError::SelectBackUnsupported);
    }
    submit_batches(sink, &shift_left_events(count))
}
