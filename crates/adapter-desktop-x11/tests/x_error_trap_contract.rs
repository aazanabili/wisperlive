//! Track 1 HN-hardening Phase P1 (HN-RS22-01) — Xlib error-trap contract
//! (Tier 3 verification, `qa-test-assurance`).
//!
//! WHY this shape: the trap itself (`trap_x_error` / `with_x_error_trap`) is
//! `#[cfg(target_os = "linux")]` PRIVATE code inside `src/hotkey.rs`, so it
//! cannot be reached from an integration test on any host — and a REAL
//! `XGrabKey` → `BadAccess` round-trip needs a live X server
//! (**NV-RS22-01 → Phase 28 live-desktop validation**, pre-agreed). What IS
//! verifiable headlessly on THIS host, without touching production code:
//!
//! 1. **Structural contract** of the trap (the same source-contract pattern
//!    as `wl-app`'s `the_live_use_cases_never_reference_the_pre_dispatch_reserve_pair`):
//!    both X request windows (grab AND teardown) run inside `with_x_error_trap`,
//!    the previous handler is restored unconditionally, trap windows are
//!    serialized by `X_TRAP_LOCK`, the `XSetErrorHandler` primitive resolves
//!    fail-closed (`HotkeyError::Unavailable`), `BadAccess` maps to
//!    `AlreadyRegistered`, and no `std::process::exit`/`abort` can ever run.
//! 2. **Fail-closed runtime behavior** of the public port on hosts without the
//!    X11 stack (this Windows host): a valid parsed shortcut still returns
//!    `Unavailable`, repeatedly, with `unregister()` a safe no-op.
//!
//! The Linux-target compile of the cfg(linux) trap half is proven separately
//! by `cargo clippy --target x86_64-unknown-linux-gnu -p adapter-desktop-x11`.

use std::fs;
use std::path::PathBuf;

/// CI checkouts on Windows materialize CRLF (`git autocrlf`) while local
/// Linux/macOS checkouts stay LF (PR #19 / run 46325179403). Every source
/// scan in this file MUST be line-ending-agnostic, so all scanned text is
/// normalized to LF before matching. On LF input this is the identity —
/// assertion semantics are byte-for-byte unchanged.
fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n")
}

/// Raw on-disk bytes (LF *or* CRLF, exactly as checked out). Prefer
/// [`crate_src`]; raw is only for tests that exercise the normalizer itself.
fn crate_src_raw(file: &str) -> String {
    fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join(file),
    )
    .unwrap_or_else(|error| panic!("adapter-desktop-x11 src/{file} must be readable: {error}"))
}

/// Line-ending-normalized source text for scanning (see [`normalize_newlines`]).
fn crate_src(file: &str) -> String {
    normalize_newlines(&crate_src_raw(file))
}

// --- Structural contract: the trap wraps BOTH X windows and restores ---------

#[test]
fn x_error_trap_wraps_grab_and_teardown_windows_and_restores_the_previous_handler() {
    let hotkey = crate_src("hotkey.rs");

    // The FFI handler exists, swallows the code into an AtomicU8 and returns
    // 0 — libX11's default handler (print + exit(1)) must be unreachable.
    assert!(
        hotkey.contains("extern \"C\" fn trap_x_error"),
        "trap_x_error must stay an extern \"C\" handler (no unwind, no abort)"
    );
    assert!(
        hotkey.contains("X_ERROR_CODE.store"),
        "the trapped error code must be recorded for the verdict mapping"
    );
    assert!(
        !hotkey.contains("std::process::exit") && !hotkey.contains("std::process::abort"),
        "no path in the X11 adapter may terminate the process (HN-RS22-01)"
    );

    // THREE trap windows are required: grab+sync (async BadAccess surfaces in
    // XSync), the error-path teardown, and the normal teardown. A revert that
    // drops any window drops this count below 3.
    let windows = hotkey.matches("with_x_error_trap(set_err_handler").count();
    assert!(
        windows >= 3,
        "grab+sync and BOTH teardown paths must run inside a trap window, found {windows}"
    );

    // The previous Xlib handler is restored unconditionally after every window
    // (`let _ = unsafe { set_handler(previous) };`) — a swallowed restore would
    // leave trap_x_error installed process-wide.
    assert!(
        hotkey.contains("set_handler(previous)"),
        "the previous Xlib handler must be restored after every trap window"
    );

    // Trap windows are serialized: the handler is process-global, so a second
    // window must never race the first.
    assert!(
        hotkey.contains("lock(&X_TRAP_LOCK)"),
        "trap windows must be serialized by X_TRAP_LOCK (SEC-RS22-02)"
    );
}

// --- Structural contract: fail-closed symbol resolution + verdict mapping ----

#[test]
fn x_error_trap_primitives_resolve_fail_closed_and_map_bad_access_typed() {
    let hotkey = crate_src("hotkey.rs");

    // HN-RS22-01's fail-closed half: `XSetErrorHandler` is resolved like every
    // other primitive, and a missing symbol poisons the WHOLE tuple →
    // `HotkeyError::Unavailable` (consistent with the other primitives).
    assert!(
        hotkey.contains("\"XSetErrorHandler\""),
        "XSetErrorHandler must be resolved from libX11 alongside the other primitives"
    );
    assert!(
        hotkey.contains("HotkeyError::Unavailable"),
        "a missing trap primitive must fail closed as Unavailable, never panic/continue"
    );

    // Verdict mapping: async BadAccess (X.h value 10) → AlreadyRegistered,
    // every other trapped code → RegistrationFailed (proposal §1 design).
    assert!(
        hotkey.contains("X_BAD_ACCESS"),
        "BadAccess must stay a named constant (proposal: const X_BAD_ACCESS: u8 = 10)"
    );
    assert!(
        hotkey.contains("code == X_BAD_ACCESS"),
        "the trapped code must be mapped to the typed verdict"
    );
    assert!(
        hotkey.contains("HotkeyError::AlreadyRegistered"),
        "BadAccess (combo held by another client) must map to AlreadyRegistered"
    );
    assert!(
        hotkey.contains("HotkeyError::RegistrationFailed"),
        "any other trapped error code must map to RegistrationFailed"
    );
}

// --- Structural contract: XErrorEventHead ABI layout -------------------------

/// The ABI-layout contract itself, run against a (possibly CRLF) raw loader
/// source. Normalizes line endings FIRST — CI's Windows checkout produced
/// `#[repr(C)]\r\npub(crate)` where the matcher expected `\n` — then applies
/// the exact pre-fix checks: unchanged, still exactly as strict.
fn assert_x_error_event_head_abi(raw_loader: &str) {
    let loader = normalize_newlines(raw_loader);

    // `#[repr(C)]` must directly precede the struct (no Rust layout surprises).
    let start = loader
        .find("struct XErrorEventHead")
        .expect("XErrorEventHead must exist in loader.rs");
    let repr = loader[..start]
        .rfind("#[repr(C)]")
        .map(|position| (position, start))
        .expect("XErrorEventHead must be #[repr(C)] for the Xlib XErrorEvent ABI");
    let between = loader[repr.0..repr.1].trim();
    assert!(
        between == "#[repr(C)]\npub(crate)" || between == "#[repr(C)] pub(crate)",
        "nothing but visibility may sit between #[repr(C)] and XErrorEventHead, got {between:?}"
    );

    // Field order must match XErrorEvent: int type; Display*; XID resourceid;
    // unsigned long serial; u8 error_code; u8 request_code; u8 minor_code.
    let end = loader[start..]
        .find('}')
        .map(|offset| start + offset)
        .expect("XErrorEventHead must have a closing brace");
    let body = &loader[start..end];
    let fields = [
        "error_type: c_int",
        "display: *mut c_void",
        "resource_id: c_ulong",
        "serial: c_ulong",
        "error_code: u8",
        "request_code: u8",
        "minor_code: u8",
    ];
    let mut previous = 0;
    for field in fields {
        let at = body[previous..].find(field).unwrap_or_else(|| {
            panic!("field `{field}` must appear in XErrorEventHead in Xlib ABI order")
        }) + previous;
        previous = at + field.len();
    }

    // The handler fn-ptr is nullable both ways (XSetErrorHandler returns the
    // previous handler and accepts NULL) — ABI-exact `Option<…>` in/out.
    assert!(
        loader
            .contains("unsafe extern \"C\" fn(Option<XErrorHandlerFn>) -> Option<XErrorHandlerFn>"),
        "XSetErrorHandlerFn must be ABI-exact nullable Option<fn> in AND out"
    );
}

#[test]
fn x_error_event_head_matches_the_xlib_error_event_abi() {
    assert_x_error_event_head_abi(&crate_src_raw("loader.rs"));
}

/// CRLF-proof regression (CI failure: `nothing but visibility may sit between
/// #[repr(C)] and XErrorEventHead, got "#[repr(C)]\r\npub(crate)"`). Proves
/// the SAME contract function holds on an in-memory CRLF copy of the real
/// source: (a) the fixture genuinely is CRLF *and* reproduces the exact
/// failing shape the old line-ending-sensitive matcher produced, and (b) the
/// normalized contract still passes — no loosened assertion.
#[test]
fn x_error_event_head_abi_scan_is_line_ending_agnostic_under_crlf() {
    let lf = normalize_newlines(&crate_src_raw("loader.rs"));
    let crlf = lf.replace('\n', "\r\n");

    // Fixture fidelity: the ABI region must really be CRLF here, in the exact
    // shape that broke the matcher on windows-latest — otherwise this proof
    // would silently re-run on plain LF and prove nothing.
    let start = crlf
        .find("struct XErrorEventHead")
        .expect("XErrorEventHead must exist in loader.rs");
    let repr = crlf[..start]
        .rfind("#[repr(C)]")
        .expect("XErrorEventHead must be #[repr(C)] for the Xlib XErrorEvent ABI");
    let raw_between = crlf[repr..start].trim();
    assert!(
        raw_between.contains("\r\n"),
        "CRLF fixture must contain \\r\\n between #[repr(C)] and the struct, got {raw_between:?}"
    );
    assert_ne!(
        raw_between, "#[repr(C)]\npub(crate)",
        "fixture must reproduce the pre-fix CI failure shape, got {raw_between:?}"
    );

    // The production contract must hold on that same CRLF copy.
    assert_x_error_event_head_abi(&crlf);
}

// --- Runtime fail-closed behavior of the public port (this host) -------------

/// On hosts without the X11 stack a fully PARSED shortcut must still fail
/// closed as `Unavailable` — repeatedly, with `unregister()` a safe no-op —
/// so a trap-less build can never half-register or leak a live handle.
/// (Live `BadAccess` → `AlreadyRegistered` needs a real X server: NV-RS22-01.)
#[cfg(not(target_os = "linux"))]
#[test]
fn valid_shortcut_fails_closed_repeatedly_when_the_x11_stack_is_absent() {
    use adapter_desktop_x11::X11GlobalHotkey;
    use wl_app::{GlobalHotkeyPort, HotkeyCallback, HotkeyError};

    let hotkey = X11GlobalHotkey::new();
    let noop: HotkeyCallback = std::sync::Arc::new(|| {});

    // Parses fine (InvalidShortcut would mean we never reached the X11 seam)
    // but the platform has no X11 trap stack → Unavailable, never a panic.
    for attempt in 0..3 {
        let result = hotkey.register("Ctrl+Alt+Space", std::sync::Arc::clone(&noop));
        assert_eq!(
            result,
            Err(HotkeyError::Unavailable),
            "attempt {attempt}: a parsed shortcut must fail closed as Unavailable"
        );
    }

    // unregister() after failed registrations is a safe, idempotent no-op.
    hotkey.unregister();
    hotkey.unregister();
    let after = hotkey
        .register("Ctrl+Alt+Space", noop)
        .expect_err("fail-closed must hold across an unregister cycle");
    assert_eq!(after, HotkeyError::Unavailable);
}
