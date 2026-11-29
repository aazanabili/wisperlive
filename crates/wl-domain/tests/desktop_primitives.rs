//! Phase 22 — Pure desktop primitive parity suite (`wl-domain`, QA-owned).
//!
//! Covers shortcut parsing (Win32 + X11), `x11_grab_masks`, indicator geometry
//! & reduced-motion state, tray menu / hide-to-tray policy (R-U6), and startup
//! command/entry formatters. Zero OS calls, zero FFI, zero filesystem I/O.

use wl_domain::{
    build_tray_menu, compute_position, format_windows_run_command, format_xdg_desktop_entry,
    parse_win32_shortcut, parse_x11_shortcut, should_hide_to_tray, x11_grab_masks, IndicatorFrame,
    IndicatorPosition, IndicatorState, ShortcutParseError, StartupFormatError, TrayAction,
    TrayMenuItem, INDICATOR_ARC_EXTENT_DEG, INDICATOR_BOTTOM_OFFSET_PX, INDICATOR_CANVAS_PX,
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, STARTUP_APP_NAME, TRAY_DISPLAY_NAME,
    WINDOWS_RUN_SUBKEY, X11_ALT_MASK, X11_CONTROL_MASK, X11_LOCK_MASK, X11_NUMLOCK_MASK,
    X11_SHIFT_MASK, X11_SUPER_MASK, XDG_DESKTOP_FILENAME,
};

#[test]
fn shortcut_parses_standard_win32_and_x11_combinations() {
    let win_css = parse_win32_shortcut("Ctrl+Shift+Space").expect("Ctrl+Shift+Space win32");
    assert_eq!(win_css.modifiers, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT);
    assert_eq!(win_css.virtual_key, 0x20);
    assert_eq!(win_css.key_name, "space");

    let x11_css = parse_x11_shortcut("Ctrl+Shift+Space").expect("Ctrl+Shift+Space x11");
    assert_eq!(x11_css.modifiers, X11_CONTROL_MASK | X11_SHIFT_MASK);
    assert_eq!(x11_css.keysym, 0x0020);
    assert_eq!(x11_css.key_name, "space");

    let win_alt_f4 = parse_win32_shortcut("Alt+F4").expect("Alt+F4 win32");
    assert_eq!(win_alt_f4.modifiers, MOD_ALT | MOD_NOREPEAT);
    assert_eq!(win_alt_f4.virtual_key, 0x73);

    let x11_alt_f4 = parse_x11_shortcut("Alt+F4").expect("Alt+F4 x11");
    assert_eq!(x11_alt_f4.modifiers, X11_ALT_MASK);
    assert_eq!(x11_alt_f4.keysym, 0xFFC1);

    let win_a = parse_win32_shortcut("Win+A").expect("Win+A win32");
    assert_eq!(win_a.modifiers, MOD_WIN | MOD_NOREPEAT);
    assert_eq!(win_a.virtual_key, u32::from(b'A'));

    let x11_win_a = parse_x11_shortcut("Win+A").expect("Win+A x11");
    assert_eq!(x11_win_a.modifiers, X11_SUPER_MASK);
    assert_eq!(x11_win_a.keysym, u64::from(b'a'));

    let x11_super_a = parse_x11_shortcut("Super+A").expect("Super+A x11");
    assert_eq!(x11_super_a, x11_win_a);

    let win_bs = parse_win32_shortcut("Ctrl+Alt+Backspace").expect("Ctrl+Alt+Backspace win32");
    assert_eq!(win_bs.modifiers, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT);
    assert_eq!(win_bs.virtual_key, 0x08);

    let x11_bs = parse_x11_shortcut("Ctrl+Alt+Backspace").expect("Ctrl+Alt+Backspace x11");
    assert_eq!(x11_bs.modifiers, X11_CONTROL_MASK | X11_ALT_MASK);
    assert_eq!(x11_bs.keysym, 0xFF08);

    // Case and whitespace normalization around `+`.
    let spaced = parse_win32_shortcut("  Ctrl + Shift + F12  ").expect("spaced shortcut");
    assert_eq!(spaced.modifiers, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT);
    assert_eq!(spaced.virtual_key, 0x7B);
}

#[test]
fn shortcut_parses_required_punctuation_keys_on_win32_and_x11() {
    let cases = [
        ("Ctrl+semicolon", "Ctrl+;", 0xBA_u32, 0x003B_u64),
        ("Ctrl+=", "Ctrl+equal", 0xBB_u32, 0x003D_u64),
        ("Ctrl+,", "Ctrl+comma", 0xBC_u32, 0x002C_u64),
        ("Ctrl+/", "Ctrl+slash", 0xBF_u32, 0x002F_u64),
        ("Ctrl+`", "Ctrl+grave", 0xC0_u32, 0x0060_u64),
        ("Ctrl+'", "Ctrl+apostrophe", 0xDE_u32, 0x0027_u64),
    ];

    for (sym, alias, expected_vk, expected_keysym) in cases {
        let win_a = parse_win32_shortcut(sym).expect("punctuation win32");
        let win_b = parse_win32_shortcut(alias).expect("punctuation alias win32");
        assert_eq!(win_a.virtual_key, expected_vk, "win32 mismatch for {sym}");
        assert_eq!(win_b.virtual_key, expected_vk, "win32 mismatch for {alias}");

        let x11_a = parse_x11_shortcut(sym).expect("punctuation x11");
        let x11_b = parse_x11_shortcut(alias).expect("punctuation alias x11");
        assert_eq!(x11_a.keysym, expected_keysym, "x11 mismatch for {sym}");
        assert_eq!(x11_b.keysym, expected_keysym, "x11 mismatch for {alias}");
    }
}

#[test]
fn shortcut_function_key_bounds_win32_f1_to_f24_and_x11_f1_to_f35() {
    for n in 1..=24_u32 {
        let combo = format!("Ctrl+F{n}");
        let parsed = parse_win32_shortcut(&combo).expect("valid win32 function key");
        assert_eq!(parsed.virtual_key, 0x70 + n - 1);
    }
    assert!(matches!(
        parse_win32_shortcut("Ctrl+F0"),
        Err(ShortcutParseError::UnsupportedKey(_))
    ));
    assert!(matches!(
        parse_win32_shortcut("Ctrl+F25"),
        Err(ShortcutParseError::UnsupportedKey(_))
    ));

    for n in 1..=35_u64 {
        let combo = format!("Ctrl+F{n}");
        let parsed = parse_x11_shortcut(&combo).expect("valid x11 function key");
        assert_eq!(parsed.keysym, 0xFFBE + n - 1);
    }
    assert!(matches!(
        parse_x11_shortcut("Ctrl+F0"),
        Err(ShortcutParseError::UnsupportedKey(_))
    ));
    assert!(matches!(
        parse_x11_shortcut("Ctrl+F36"),
        Err(ShortcutParseError::UnsupportedKey(_))
    ));
}

#[test]
fn shortcut_error_messages_match_python_parity() {
    for empty in ["", "   ", "+++", " + + "] {
        let err_w = parse_win32_shortcut(empty).expect_err("empty must fail win32");
        let err_x = parse_x11_shortcut(empty).expect_err("empty must fail x11");
        assert_eq!(err_w, ShortcutParseError::Empty);
        assert_eq!(err_x, ShortcutParseError::Empty);
        assert_eq!(err_w.to_string(), "Enter a shortcut");
        assert_eq!(err_x.to_string(), "Enter a shortcut");
    }

    let multi_w = parse_win32_shortcut("Ctrl+K+M").expect_err("multiple non-modifiers win32");
    let multi_x = parse_x11_shortcut("Ctrl+K+M").expect_err("multiple non-modifiers x11");
    assert_eq!(multi_w, ShortcutParseError::MultipleNonModifiers);
    assert_eq!(multi_x, ShortcutParseError::MultipleNonModifiers);
    assert_eq!(
        multi_w.to_string(),
        "A shortcut can contain only one non-modifier key"
    );
    assert_eq!(
        multi_x.to_string(),
        "A shortcut can contain only one non-modifier key"
    );

    let mod_only_w = parse_win32_shortcut("Ctrl+Shift").expect_err("modifier-only win32");
    let mod_only_x = parse_x11_shortcut("Ctrl+Shift").expect_err("modifier-only x11");
    assert_eq!(mod_only_w, ShortcutParseError::MissingNonModifier);
    assert_eq!(mod_only_x, ShortcutParseError::MissingNonModifier);
    assert_eq!(
        mod_only_w.to_string(),
        "Add a non-modifier key to the shortcut"
    );
    assert_eq!(
        mod_only_x.to_string(),
        "Add a non-modifier key to the shortcut"
    );

    let bad_w = parse_win32_shortcut("Ctrl+not-a-key").expect_err("unknown win32 key");
    let bad_x = parse_x11_shortcut("Ctrl+not-a-key").expect_err("unknown x11 key");
    assert_eq!(
        bad_w,
        ShortcutParseError::UnsupportedKey("not-a-key".to_owned())
    );
    assert_eq!(
        bad_x,
        ShortcutParseError::UnsupportedKey("not-a-key".to_owned())
    );
    assert_eq!(bad_w.to_string(), "Unsupported shortcut key: not-a-key");
    assert_eq!(bad_x.to_string(), "Unsupported shortcut key: not-a-key");

    // Control characters and oversized unknown key names are bounded/sanitized.
    let overlong = format!("Ctrl+{}\r\n{}", "x".repeat(40), "y".repeat(10));
    let sanitized = parse_win32_shortcut(&overlong).expect_err("overlong key rejected");
    let msg = sanitized.to_string();
    assert!(msg.starts_with("Unsupported shortcut key: "));
    assert!(!msg.contains('\r') && !msg.contains('\n'));
    assert_eq!(
        msg.trim_start_matches("Unsupported shortcut key: ").len(),
        24
    );
}

#[test]
fn x11_grab_masks_produces_all_four_lock_combinations() {
    let base = X11_CONTROL_MASK | X11_ALT_MASK;
    let masks = x11_grab_masks(base);
    assert_eq!(
        masks,
        [
            base,
            base | X11_LOCK_MASK,
            base | X11_NUMLOCK_MASK,
            base | X11_LOCK_MASK | X11_NUMLOCK_MASK,
        ]
    );
    // Distinct across all 4 entries.
    for i in 0..4 {
        for j in (i + 1)..4 {
            assert_ne!(masks[i], masks[j]);
        }
    }
}

#[test]
fn indicator_compute_position_1080p_and_small_negative_clamp() {
    assert_eq!(INDICATOR_CANVAS_PX, 46);
    assert_eq!(INDICATOR_BOTTOM_OFFSET_PX, 112);

    let hd = compute_position(1920, 1080);
    assert_eq!(
        hd,
        IndicatorPosition {
            x: 937,
            y: 968,
            width: 46,
            height: 46,
        }
    );

    let tiny = compute_position(20, 50);
    assert!(tiny.x >= 0 && tiny.y >= 0);
    assert_eq!(
        tiny,
        IndicatorPosition {
            x: 0,
            y: 0,
            width: 46,
            height: 46,
        }
    );

    let negative = compute_position(-400, -120);
    assert_eq!(
        negative,
        IndicatorPosition {
            x: 0,
            y: 0,
            width: 46,
            height: 46,
        }
    );

    let min_i32 = compute_position(i32::MIN, i32::MIN);
    assert!(min_i32.x >= 0 && min_i32.y >= 0);
}

#[test]
fn indicator_state_static_under_reduced_motion_and_advances_when_enabled() {
    let mut state = IndicatorState::new();

    let static_a = state.step(false);
    let static_b = state.step(false);
    assert_eq!(
        static_a,
        IndicatorFrame {
            outer_radius: 18,
            core_radius: 8,
            arc_start_deg: 0,
            arc_extent_deg: INDICATOR_ARC_EXTENT_DEG,
            animated: false,
        }
    );
    assert_eq!(static_a, static_b);

    let f1 = state.step(true);
    let f2 = state.step(true);
    let f3 = state.step(true);
    assert!(f1.animated && f2.animated && f3.animated);
    assert_eq!(f1.arc_extent_deg, 120);
    assert!(f2.arc_start_deg > f1.arc_start_deg);
    assert!(f3.arc_start_deg > f2.arc_start_deg);

    // Wrap-around across many ticks keeps arc_start_deg within [0, 360).
    for _ in 0..200 {
        let frame = state.step(true);
        assert!(frame.animated);
        assert!((0..360).contains(&frame.arc_start_deg));
    }

    // Disabling animations resets phase cleanly back to static frame.
    let back_to_static = state.step(false);
    assert_eq!(back_to_static, static_a);
    assert_eq!(state.step(true), f1);

    state.reset();
    assert_eq!(state.step(true), f1);
}

#[test]
fn tray_menu_and_hide_policy_match_ru6_and_reachability() {
    assert_eq!(TRAY_DISPLAY_NAME, "WhisperLive");

    let without_polish = build_tray_menu(false);
    assert_eq!(
        without_polish,
        vec![
            TrayMenuItem {
                action: TrayAction::ShowWindow,
                label: "Show WhisperLive",
                default: true,
            },
            TrayMenuItem {
                action: TrayAction::Quit,
                label: "Quit",
                default: false,
            },
        ]
    );
    assert!(!without_polish
        .iter()
        .any(|item| item.label == "Polish last dictation"
            || item.action == TrayAction::PolishLastDictation));

    let with_polish = build_tray_menu(true);
    assert_eq!(
        with_polish,
        vec![
            TrayMenuItem {
                action: TrayAction::ShowWindow,
                label: "Show WhisperLive",
                default: true,
            },
            TrayMenuItem {
                action: TrayAction::PolishLastDictation,
                label: "Polish last dictation",
                default: false,
            },
            TrayMenuItem {
                action: TrayAction::Quit,
                label: "Quit",
                default: false,
            },
        ]
    );

    assert!(!should_hide_to_tray(false, true));
    assert!(!should_hide_to_tray(false, false));
    assert!(!should_hide_to_tray(true, false));
    assert!(should_hide_to_tray(true, true));
}

#[test]
fn startup_formatters_quote_escape_and_reject_unsafe_inputs() {
    assert_eq!(STARTUP_APP_NAME, "WhisperLive");
    assert_eq!(
        WINDOWS_RUN_SUBKEY,
        "Software\\Microsoft\\Windows\\CurrentVersion\\Run"
    );
    assert_eq!(XDG_DESKTOP_FILENAME, "WhisperLive.desktop");

    let simple_win =
        format_windows_run_command(r"C:\Program Files\WhisperLive\whisperlive.exe", &[])
            .expect("valid win32 path");
    assert_eq!(
        simple_win,
        r#""C:\Program Files\WhisperLive\whisperlive.exe""#
    );

    let quoted_win =
        format_windows_run_command(r#"C:\App"Dir\wl.exe"#, &[r#"--cfg="x""#, "--tray"])
            .expect("embedded quotes escaped");
    assert_eq!(quoted_win, r#""C:\App\"Dir\wl.exe" "--cfg=\"x\"" "--tray""#);

    let simple_xdg = format_xdg_desktop_entry("/usr/bin/whisperlive", &["--tray"])
        .expect("simple xdg desktop entry");
    assert_eq!(
        simple_xdg,
        "[Desktop Entry]\nType=Application\nName=WhisperLive\nExec=/usr/bin/whisperlive --tray\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
    );

    let escaped_xdg =
        format_xdg_desktop_entry("/opt/Whisper Live/whisperlive", &["--tray", r#"a$b`c"\"#])
            .expect("escaped xdg desktop entry");
    assert!(escaped_xdg.contains("Name=WhisperLive\n"));
    assert!(escaped_xdg.contains("Terminal=false\n"));
    assert!(escaped_xdg
        .contains("Exec=\"/opt/Whisper Live/whisperlive\" --tray \"a\\$b\\`c\\\"\\\\\"\n"));

    for empty in ["", "   "] {
        assert_eq!(
            format_windows_run_command(empty, &[]),
            Err(StartupFormatError::EmptyExecutable)
        );
        assert_eq!(
            format_xdg_desktop_entry(empty, &[]),
            Err(StartupFormatError::EmptyExecutable)
        );
    }

    for bad in ["app\0.exe", "app\r.exe", "app\n.exe", "app\x1b.exe"] {
        assert_eq!(
            format_windows_run_command(bad, &[]),
            Err(StartupFormatError::UnsafeCharacters)
        );
        assert_eq!(
            format_xdg_desktop_entry(bad, &[]),
            Err(StartupFormatError::UnsafeCharacters)
        );
        assert_eq!(
            format_windows_run_command("app.exe", &[bad]),
            Err(StartupFormatError::UnsafeCharacters)
        );
        assert_eq!(
            format_xdg_desktop_entry("/usr/bin/app", &[bad]),
            Err(StartupFormatError::UnsafeCharacters)
        );
    }
}
