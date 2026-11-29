//! A6 §5 — `wl_domain::local_model` + `pcm16_to_samples` headless vectors
//! (Tier 3, QA-owned).
//!
//! QA-owned test-only file: it edits no production source, no governance, and
//! no dependency manifest, and it performs NO I/O — the store-path rules are
//! exercised through the INJECTED [`PlatformKind`] / [`StoreDirEnv`] values
//! (the Phase-1 `wl-domain` deny list: no `fs`, no `env`, no `net`), so every
//! branch is provable on ANY host including this Windows runner.
//!
//! Scope fence: these are behaviour vectors ONLY. No row of
//! `docs/parity/RUST_PARITY_CHECKLIST.md` is opened or marked here, and no
//! quality verdict is produced.

use std::path::{Path, PathBuf};

use wl_domain::local_model::{
    default_store_dir, order_version_dirs, resolve_model_id, resolve_spec, PlatformKind,
    StoreDirEnv,
};
use wl_domain::pcm::{pcm16_to_samples, PCM_SAMPLE_RATE_HZ};

// --- resolve_model_id / resolve_spec ---------------------------------------

/// `fast` and `standard` are TABLE LOOKUPS: they must never consult the
/// capability probe (proposal §2 — "fast/standard never touch `capable`").
#[test]
fn fast_and_standard_tiers_never_consult_the_capability_probe() {
    assert_eq!(resolve_model_id("fast", true), "whisper-base");
    assert_eq!(resolve_model_id("fast", false), "whisper-base");
    assert_eq!(resolve_model_id("standard", true), "whisper-small");
    assert_eq!(resolve_model_id("standard", false), "whisper-small");
}

/// The `auto` path upgrades to small ONLY when the probe says the machine
/// keeps up (D12: conservative base otherwise).
#[test]
fn auto_tier_upgrades_only_when_capable() {
    assert_eq!(resolve_model_id("auto", true), "whisper-small");
    assert_eq!(resolve_model_id("auto", false), "whisper-base");
}

/// EVERY value outside `{fast, standard}` — including empty, whitespace,
/// wrong case, and lookalike tags — takes the `auto` path (Python
/// `resolve_model_id` fall-through).
#[test]
fn any_other_model_size_falls_through_to_the_auto_path() {
    for garbage in [
        "",
        " ",
        "FAST",
        "Fast",
        "banana",
        "base",
        "whisper-base",
        "auto-large",
    ] {
        assert_eq!(
            resolve_model_id(garbage, true),
            "whisper-small",
            "capable auto path for {garbage:?}"
        );
        assert_eq!(
            resolve_model_id(garbage, false),
            "whisper-base",
            "conservative auto path for {garbage:?}"
        );
    }
}

/// Parity pin `MODEL_IDS["auto"] == MODEL_IDS["standard"]` — when the probe
/// IS capable the whole spec (id + artifact filename) is identical, so a
/// future real probe can only move between base and small, never to a third
/// artifact. When NOT capable `auto` conservatively falls back to the base
/// tier (documented divergence §6.3: the whisper.cpp build has no ctranslate2
/// `int8` counterpart, so today's default verdict is `false`).
#[test]
fn auto_spec_is_exactly_the_standard_spec_when_capable() {
    assert_eq!(resolve_spec("auto", true), resolve_spec("standard", true));
    assert_eq!(
        resolve_spec("auto", false),
        resolve_spec("fast", false),
        "conservative fallback: incapable auto resolves to the base tier (§6.3)"
    );
}

/// The artifact names are FAIL-CLOSED placeholders (doc comment): the base
/// tier must never point at a CT2 artifact name (`model.bin`), because a
/// faster-whisper download cannot load in whisper.cpp and must therefore
/// surface as `ModelNotDownloaded`, never as a half-working model.
#[test]
fn tier_specs_never_name_a_ctranslate2_artifact() {
    let base = resolve_spec("fast", false);
    let small = resolve_spec("standard", true);
    assert_eq!(
        (base.model_id, base.model_file),
        ("whisper-base", "ggml-base.bin")
    );
    assert_eq!(
        (small.model_id, small.model_file),
        ("whisper-small", "ggml-small.bin")
    );
    assert_ne!(base.model_file, "model.bin");
    assert_ne!(small.model_file, "model.bin");
}

// --- default_store_dir ------------------------------------------------------

/// The configured root wins VERBATIM once trimmed non-empty (it already
/// names the FULL root — no `WhisperLive/models` suffix is appended).
#[test]
fn configured_store_dir_wins_verbatim_and_gets_no_suffix() {
    let env = StoreDirEnv::default();
    assert_eq!(
        default_store_dir("D:/models", PlatformKind::Windows, &env),
        PathBuf::from("D:/models")
    );
    assert_eq!(
        default_store_dir("  D:/models  ", PlatformKind::Windows, &env),
        PathBuf::from("D:/models")
    );
    assert_eq!(
        default_store_dir("\tD:/models\n", PlatformKind::Unix, &env),
        PathBuf::from("D:/models")
    );
}

/// Whitespace-ONLY configuration is blank (trimmed empty) and must fall back
/// to the platform default rather than produce a path of spaces.
#[test]
fn whitespace_only_configuration_falls_back_to_the_platform_default() {
    let env = StoreDirEnv {
        local_app_data: Some("C:/qa/AppData/Local".to_owned()),
        xdg_data_home: Some("C:/qa/.local/share".to_owned()),
        home: None,
    };
    assert_eq!(
        default_store_dir("   ", PlatformKind::Windows, &env),
        PathBuf::from("C:/qa/AppData/Local")
            .join("WhisperLive")
            .join("models")
    );
    assert_eq!(
        default_store_dir("\t \n", PlatformKind::Unix, &env),
        PathBuf::from("C:/qa/.local/share")
            .join("WhisperLive")
            .join("models")
    );
}

/// Windows branch: `%LOCALAPPDATA%` base, then `home\AppData\Local`, then
/// the literal `~` (Python `expanduser` returning the path unchanged) — all
/// asserted on this host by INJECTING the platform.
#[test]
fn windows_store_dir_branches_are_deterministic() {
    let with_lad = StoreDirEnv {
        local_app_data: Some("C:/qa/AppData/Local".to_owned()),
        xdg_data_home: Some("C:/qa/.local/share".to_owned()),
        home: Some("C:/qa".to_owned()),
    };
    assert_eq!(
        default_store_dir("", PlatformKind::Windows, &with_lad),
        PathBuf::from("C:/qa/AppData/Local")
            .join("WhisperLive")
            .join("models")
    );

    let home_only = StoreDirEnv {
        local_app_data: None,
        xdg_data_home: Some("C:/qa/.local/share".to_owned()),
        home: Some("C:/qa".to_owned()),
    };
    assert_eq!(
        default_store_dir("", PlatformKind::Windows, &home_only),
        PathBuf::from("C:/qa")
            .join("AppData")
            .join("Local")
            .join("WhisperLive")
            .join("models")
    );

    let empty = StoreDirEnv::default();
    assert_eq!(
        default_store_dir("", PlatformKind::Windows, &empty),
        PathBuf::from("~")
            .join("AppData")
            .join("Local")
            .join("WhisperLive")
            .join("models")
    );
}

/// Unix branch: `$XDG_DATA_HOME` base, then `home/.local/share`, then `~`.
#[test]
fn unix_store_dir_branches_are_deterministic() {
    let with_xdg = StoreDirEnv {
        local_app_data: Some("C:/qa/AppData/Local".to_owned()),
        xdg_data_home: Some("/home/qa/.local/share".to_owned()),
        home: Some("/home/qa".to_owned()),
    };
    assert_eq!(
        default_store_dir("", PlatformKind::Unix, &with_xdg),
        PathBuf::from("/home/qa/.local/share")
            .join("WhisperLive")
            .join("models")
    );

    let home_only = StoreDirEnv {
        local_app_data: None,
        xdg_data_home: None,
        home: Some("/home/qa".to_owned()),
    };
    assert_eq!(
        default_store_dir("", PlatformKind::Unix, &home_only),
        PathBuf::from("/home/qa")
            .join(".local")
            .join("share")
            .join("WhisperLive")
            .join("models")
    );

    let empty = StoreDirEnv::default();
    assert_eq!(
        default_store_dir("", PlatformKind::Unix, &empty),
        PathBuf::from("~")
            .join(".local")
            .join("share")
            .join("WhisperLive")
            .join("models")
    );
}

/// Python `os.environ.get(name) or fallback` truthiness: an EMPTY env value
/// is ABSENT (falls through), while a whitespace-only value is truthy in
/// Python and must therefore survive VERBATIM.
#[test]
fn empty_env_value_is_absent_but_whitespace_env_value_is_kept() {
    let empty_lad = StoreDirEnv {
        local_app_data: Some(String::new()),
        xdg_data_home: Some(String::new()),
        home: Some("C:/qa".to_owned()),
    };
    assert_eq!(
        default_store_dir("", PlatformKind::Windows, &empty_lad),
        PathBuf::from("C:/qa")
            .join("AppData")
            .join("Local")
            .join("WhisperLive")
            .join("models")
    );
    assert_eq!(
        default_store_dir("", PlatformKind::Unix, &empty_lad),
        PathBuf::from("C:/qa")
            .join(".local")
            .join("share")
            .join("WhisperLive")
            .join("models")
    );

    let blank_lad = StoreDirEnv {
        local_app_data: Some("  ".to_owned()),
        xdg_data_home: None,
        home: Some("C:/qa".to_owned()),
    };
    assert_eq!(
        default_store_dir("", PlatformKind::Windows, &blank_lad),
        PathBuf::from("  ").join("WhisperLive").join("models")
    );
}

// --- order_version_dirs -----------------------------------------------------

/// Lexicographic, NOT numeric, then REVERSED — the pinned Python
/// `find_model_dir` order: `["1","10","2"]` → `2,10,1`.
#[test]
fn version_dirs_are_sorted_lexicographically_then_reversed() {
    let parent = Path::new("ROOT");
    let ordered = order_version_dirs(
        parent,
        vec!["1".to_owned(), "10".to_owned(), "2".to_owned()],
    );
    assert_eq!(
        ordered,
        vec![parent.join("2"), parent.join("10"), parent.join("1")]
    );
}

/// Input order must not matter (a `read_dir` listing is arbitrary): the
/// result is a pure function of the NAME SET.
#[test]
fn version_dir_ordering_ignores_input_order() {
    let parent = Path::new("ROOT");
    let a = order_version_dirs(
        parent,
        vec!["1".to_owned(), "2".to_owned(), "10".to_owned()],
    );
    let b = order_version_dirs(
        parent,
        vec!["10".to_owned(), "1".to_owned(), "2".to_owned()],
    );
    assert_eq!(a, b);
    assert_eq!(
        a,
        vec![parent.join("2"), parent.join("10"), parent.join("1")]
    );
}

/// No subdirs → no candidates (never synthesises a path).
#[test]
fn version_dir_ordering_of_nothing_is_nothing() {
    assert!(order_version_dirs(Path::new("ROOT"), Vec::new()).is_empty());
}

// --- pcm16_to_samples -------------------------------------------------------

/// Little-endian pair decoding, pinned against literal byte patterns.
#[test]
fn pcm16_to_samples_decodes_signed_little_endian_pairs() {
    assert_eq!(pcm16_to_samples(&[0x01, 0x02]), vec![0x0201_i16]);
    assert_eq!(pcm16_to_samples(&[0xFF, 0x7F]), vec![32_767_i16]);
    assert_eq!(pcm16_to_samples(&[0x00, 0x80]), vec![i16::MIN]);
    assert_eq!(pcm16_to_samples(&[0x00, 0x00]), vec![0_i16]);
    assert_eq!(
        pcm16_to_samples(&[0x01, 0x02, 0x03, 0x04, 0xFF, 0xFF]),
        vec![0x0201_i16, 0x0403, -1]
    );
}

/// Empty in → empty out (no fabricated sample, no panic).
#[test]
fn pcm16_to_samples_of_empty_input_is_empty() {
    assert!(pcm16_to_samples(&[]).is_empty());
}

/// A trailing ODD byte is DROPPED (`chunks_exact(2)`) — documented §2
/// behaviour, unreachable through the even-length recorder seam.
#[test]
fn pcm16_to_samples_drops_an_odd_trailing_byte() {
    assert_eq!(pcm16_to_samples(&[0x01, 0x02, 0x03]), vec![0x0201_i16]);
    assert_eq!(pcm16_to_samples(&[0x03]), Vec::<i16>::new());
}

// --- rate constant ----------------------------------------------------------

/// The capture contract on the DOMAIN side. The companion assertion
/// `wl_asr::SAMPLE_RATE_HZ == 16_000` lives in
/// `crates/wl-asr/tests/port_adapter.rs` (wl-asr cannot name wl-domain in an
/// integration test without a manifest edit, which is outside QA's write
/// scope); both sides equal this literal, so the cross-crate equality
/// `wl_asr::SAMPLE_RATE_HZ == wl_domain::pcm::PCM_SAMPLE_RATE_HZ` is pinned
/// transitively.
#[test]
fn domain_capture_rate_is_the_whisper_contract() {
    assert_eq!(PCM_SAMPLE_RATE_HZ, 16_000);
}
