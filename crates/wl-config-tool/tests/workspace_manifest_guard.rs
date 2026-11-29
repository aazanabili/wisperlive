//! Phase 3 — A6 deny-list / plan binding item 4 guard over every WORKSPACE
//! `Cargo.toml`: no GUI/network/runtime crate may ever enter the dependency
//! graph, no dependency outside the exact Phase 1 allowlist, and
//! `arbitrary_precision` stays out until the WRITE-PATH-ON-PROD gate.
//!
//! Phase 25 amendment (plan rust-rewrite-phase25): `arbitrary_precision` is
//! admitted as a label-scoped exception ONLY in the root `Cargo.toml` on the
//! exact `serde_json = { version = "=1.0.149", features = ["preserve_order", "arbitrary_precision"] }`
//! pin so raw JSON numeric literals round-trip byte-identically, while
//! every other workspace manifest must never mention `arbitrary_precision` and
//! `WRITE-PATH-ON-PROD` remains disabled.
//!
//! Phase 6 amendment (plan rust-rewrite-phase6-whisper): the ASR seam
//! `crates/wl-asr` is admitted as a SIXTH member and the exact pin
//! `whisper-rs = "=0.16.0"` is the single gated exception — allowed ONLY as an
//! `optional = true` dependency of `crates/wl-asr`, reachable ONLY through the
//! `whisper` feature, which must stay OFF by default (`default = []`).
//!
//! Phase 9 amendment (plan rust-rewrite-phase9-http): the HTTP seam
//! `crates/wl-http` is admitted as a SEVENTH member and `reqwest` (the only
//! crate allowed to open a provider socket) plus its `log` facade are the
//! single gated exception — allowed ONLY as the exact root pins
//! `reqwest = "=0.12.28"` with `default-features = false` and EXACTLY the
//! `blocking`, `json`, `native-tls` features, and `log = "=0.4.35"`,
//! consumable ONLY by `crates/wl-http` (`wl-config-tool` must not depend on
//! that crate, plan binding). `tokio`, `iced`, `enigo`, `windows*`, `ort`,
//! `tray-icon`, `x11rb` and every `whisper*` name stay forbidden everywhere.
//!
//! Phase 13 amendment (plan rust-rewrite-phase13-chunked, F-RS13-03): the
//! pure UTS46 host canonicalizer `idna` is the single gated exception —
//! allowed ONLY as the exact root pin `idna = "=1.1.0"` and consumable ONLY
//! by `crates/wl-domain` (`gemini_gate::canonical_host`, computation only,
//! no I/O). Every other manifest must declare neither the pin nor the name.
//!
//! Phase 13 amendment (plan rust-rewrite-phase13-chunked, F-RS13-04): the
//! WHATWG URL parser `url` is the second gated exception — allowed ONLY as
//! the exact root pin `url = "=2.5.8"` and consumable ONLY by
//! `crates/wl-domain` (`gemini_gate::host_of`, computation only, no I/O).
//! Every other manifest must declare neither the pin nor the name.
//!
//! ASSERT: no `iced` / `enigo` / `windows*` crate, no `whisper*` crate other
//! than the exact-pinned optional `whisper-rs`, and no REQUIRED (non-optional
//! dependency, `default` feature, or `required-features`) `whisper` anywhere.
//!
//! Phase 18 amendment (plan rust-rewrite-phase18-injection, a5 §2): the two
//! A5-reserved injection adapters `crates/adapter-inject-win32` and
//! `crates/adapter-inject-x11` are admitted as the EIGHTH and NINTH members.
//!
//! Phase 22 amendment (plan rust-rewrite-phase22-desktop): the two zero-crate
//! desktop lifecycle adapters `crates/adapter-desktop-win32` and
//! `crates/adapter-desktop-x11` are admitted as the TENTH and ELEVENTH members —
//! and membership stays EXACTLY those eleven. Every seam so far may only be
//! APPENDED to that list: a TWELFTH member (a scratch crate, a vendored tool, a
//! fork) is rejected by [`assert_exact_workspace_membership`] even when every
//! dependency it declares would satisfy [`ALLOWED`] / [`is_forbidden`], and a
//! REMOVED seam is rejected by the same gate. Both desktop adapters may declare
//! EXACTLY `wl-app` (adapter -> port impls, never the reverse, zero
//! third-party crates), and `wl-config-tool` must depend on neither adapter.
//!
//! Phase 23-Local amendment (plan rust-rewrite-phase23-local): `"ort"` stays in
//! [`FORBIDDEN_EXACT`] and is re-admitted ONLY after [`assert_ort_seam_is_gated`]
//! proves the exact root pin
//! `ort = { version = "=2.0.0-rc.12", default-features = false, features = ["load-dynamic", "std", "api-24"] }`
//! in `Cargo.toml`, consumed ONLY by `crates/wl-asr/Cargo.toml` as
//! `optional = true` behind `silero-vad = ["dep:ort"]`, with `silero-vad` OFF in
//! `default = []` across every manifest and `wl-config-tool` isolated from `wl-asr`.

use std::fs;
use std::path::PathBuf;

/// Exact Phase 1 direct-dependency allowlist (plan binding items 2–5).
const ALLOWED: [&str; 7] = [
    "serde_json",
    "zeroize",
    "thiserror",
    "wl-domain",
    "wl-app",
    "wl-infra-config",
    "wl-protector",
];

/// Plan "Phase 1 — forbidden" list (rust-rewrite-phase1 §2) plus every
/// name matching the ASSERT categories. `whisper-rs` stays listed here and is
/// re-admitted ONLY by [`assert_whisper_seam_is_gated`].
const FORBIDDEN_EXACT: [&str; 12] = [
    "iced",
    "whisper-rs",
    "ort",
    "reqwest",
    "tokio",
    "windows",
    "windows-sys",
    "winapi",
    "enigo",
    "tray-icon",
    "libloading",
    "x11rb",
];

/// Exact `=` release pin of the single allowed whisper dependency.
const WHISPER_RS_PIN: &str = "=0.16.0";
/// Root manifest: the only place the `whisper-rs` pin may be declared.
const ROOT_MANIFEST: &str = "Cargo.toml";
/// The only member allowed to consume the pin, and only as `optional = true`.
const ASR_SEAM_MANIFEST: &str = "crates/wl-asr/Cargo.toml";
/// The sixth workspace member introduced by the Phase 6 ASR seam.
const ASR_SEAM_MEMBER: &str = "crates/wl-asr";
/// The feature that must never be required, default-enabled, or pulled in
/// outside `crates/wl-asr`.
const WHISPER_FEATURE: &str = "whisper";
/// The only legal way for `wl-asr` to reach the pinned dependency.
const WHISPER_FEATURE_WIRING: &str = "whisper = [\"dep:whisper-rs\"]";

/// Phase 23-Local Silero-VAD ONNX seam: exact root `ort` pin (the ONLY
/// manifest allowed to declare it, with `default-features = false` and
/// `load-dynamic`), consumable ONLY by `crates/wl-asr/Cargo.toml` behind
/// optional `silero-vad = ["dep:ort"]`.
const ORT_NAME: &str = "ort";
const ORT_PIN: &str = "=2.0.0-rc.12";
const ORT_ROOT_DECL: &str = r#"ort = { version = "=2.0.0-rc.12", default-features = false, features = ["load-dynamic", "std", "api-24"] }"#;
const SILERO_VAD_FEATURE: &str = "silero-vad";
const SILERO_VAD_FEATURE_WIRING: &str = r#"silero-vad = ["dep:ort"]"#;
const CONFIG_TOOL_MANIFEST: &str = "crates/wl-config-tool/Cargo.toml";
const ORT_FORBIDDEN_FEATURES: [&str; 19] = [
    "download-binaries",
    "cuda",
    "tensorrt",
    "directml",
    "coreml",
    "rocm",
    "openvino",
    "webgpu",
    "acl",
    "armnn",
    "cann",
    "migx",
    "migraphx",
    "nnapi",
    "qnn",
    "rknpu",
    "tvm",
    "vitis",
    "ndarray",
];

/// The seventh workspace member introduced by the Phase 9 HTTP seam.
const HTTP_SEAM_MEMBER: &str = "crates/wl-http";
/// The only member allowed to declare an HTTP client, and the only consumer
/// of the two Phase 9 names.
const HTTP_SEAM_MANIFEST: &str = "crates/wl-http/Cargo.toml";
/// Exact `=` release pins of the two Phase 9 dependencies (root manifest).
const REQWEST_PIN: &str = "=0.12.28";
const LOG_PIN: &str = "=0.4.35";
/// The ONLY feature shape `reqwest` may be pinned with: default-features OFF
/// (no rustls / h2 / gzip churn) plus `blocking`, `json`, `native-tls`.
const REQWEST_FEATURES: &str = r#"features = ["blocking", "json", "native-tls"]"#;
/// Phase 9 names that stay out of the Phase 1 [`ALLOWED`] list and are
/// re-admitted ONLY by [`assert_http_adapter_is_gated`].
const PHASE9_HTTP_DEPS: [&str; 2] = ["reqwest", "log"];

/// Phase 13 exact `=` release pin of the UTS46 host canonicalizer (root
/// manifest — the ONLY place it may be declared).
const IDNA_PIN: &str = "=1.1.0";
/// The dependency name gated by [`assert_idna_is_gated`] — never in the
/// Phase 1 [`ALLOWED`] list, re-admitted ONLY after that label-scoped gate.
const IDNA_NAME: &str = "idna";
/// The only member allowed to consume the pin: the pure-domain Gemini gate.
const DOMAIN_SEAM_MANIFEST: &str = "crates/wl-domain/Cargo.toml";

/// Phase 13 exact `=` release pin of the WHATWG URL parser (root manifest —
/// the ONLY place it may be declared).
const URL_PIN: &str = "=2.5.8";
/// The dependency name gated by [`assert_url_is_gated`] — never in the
/// Phase 1 [`ALLOWED`] list, re-admitted ONLY after that label-scoped gate.
const URL_NAME: &str = "url";

/// Phase 25 exact root `serde_json` pin (the ONLY manifest allowed to enable
/// `arbitrary_precision`).
const SERDE_JSON_NAME: &str = "serde_json";
const ARBITRARY_PRECISION_FEATURE: &str = "arbitrary_precision";
const SERDE_JSON_ROOT_DECL: &str = r#"serde_json = { version = "=1.0.149", features = ["preserve_order", "arbitrary_precision"] }"#;

/// Phase 18 — the EIGHTH workspace member (the A5-reserved name, a5 §2/§6.1):
/// the Win32 injection adapter. Its FFI is `#[cfg(windows)]`-gated and it may
/// depend on EXACTLY `wl-app` (dependency direction: adapter -> port impls).
const INJECT_WIN32_MEMBER: &str = "crates/adapter-inject-win32";
/// Phase 18 — the NINTH workspace member (the A5-reserved name, a5 §2/§6.2):
/// the X11 injection adapter (runtime `dlopen`, no link-time libX11). Same
/// inward-only dependency rule as [`INJECT_WIN32_MEMBER`].
const INJECT_X11_MEMBER: &str = "crates/adapter-inject-x11";
/// The package names behind those two member paths — the dependency keys
/// `wl-config-tool` must never declare (plan binding: a config writer that
/// can reach the injection boundary would break the Phase 1 write-path gate).
const INJECT_ADAPTER_PACKAGES: [&str; 2] = ["adapter-inject-win32", "adapter-inject-x11"];

/// Phase 22 — the TENTH workspace member: the Win32 desktop lifecycle adapter
/// (hand-written FFI only, inward dependency on `wl-app` ONLY).
const DESKTOP_WIN32_MEMBER: &str = "crates/adapter-desktop-win32";
/// Phase 22 — the ELEVENTH workspace member: the Linux/X11 desktop lifecycle
/// adapter (runtime `dlopen` + POSIX/XDG stdlib only, inward `wl-app` ONLY).
const DESKTOP_X11_MEMBER: &str = "crates/adapter-desktop-x11";
/// The package names behind those two member paths — `wl-config-tool` must
/// depend on neither desktop adapter.
const DESKTOP_ADAPTER_PACKAGES: [&str; 2] = ["adapter-desktop-win32", "adapter-desktop-x11"];

/// Walk up from this package until the manifest declaring `[workspace]`.
fn workspace_root() -> PathBuf {
    let mut directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        let manifest = directory.join("Cargo.toml");
        if let Ok(text) = fs::read_to_string(&manifest) {
            if text.lines().any(|line| line.trim() == "[workspace]") {
                return directory;
            }
        }
        directory = directory
            .parent()
            .expect("the [workspace] manifest must sit above this package")
            .to_path_buf();
    }
}

/// `members = [ ... ]` paths from the root workspace manifest.
fn workspace_members(root: &std::path::Path) -> Vec<String> {
    let text = fs::read_to_string(root.join("Cargo.toml")).expect("root manifest readable");
    let mut members = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.starts_with("members") && line.contains('[') {
            inside = true;
            continue;
        }
        if inside {
            if line.starts_with(']') {
                break;
            }
            if let Some(start) = line.find('"') {
                if let Some(end) = line[start + 1..].find('"') {
                    members.push(line[start + 1..start + 1 + end].to_owned());
                }
            }
        }
    }
    assert!(!members.is_empty(), "workspace must declare members");
    members
}

/// Manifest source with `#` comments stripped — every gate below reads CODE,
/// never prose (a comment may describe a forbidden crate freely).
fn code_of(text: &str) -> String {
    text.lines()
        .map(|line| line.split('#').next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The `default = [ ... ]` list of a manifest's `[features]` section.
/// `None` when the manifest declares no default feature list.
fn default_feature_list(code: &str) -> Option<String> {
    let mut inside_features = false;
    for line in code.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            inside_features = line == "[features]";
            continue;
        }
        if !inside_features {
            continue;
        }
        let Some(rest) = line.strip_prefix("default") else {
            continue;
        };
        if let Some(value) = rest.trim_start().strip_prefix('=') {
            return Some(value.trim().to_owned());
        }
    }
    None
}

/// Dependency names declared in a manifest, including `package = "..."`
/// renames, with comments stripped.
fn dependency_names(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut in_dependencies = false;
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.starts_with('[') {
            in_dependencies = line.contains("dependencies");
            continue;
        }
        if !in_dependencies {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().trim_matches('"');
        if !key.is_empty() {
            names.push(key.to_owned());
        }
        if let Some(position) = value.find("package") {
            let rest = &value[position..];
            if let Some(open) = rest.find('"') {
                let after = &rest[open + 1..];
                if let Some(close) = after.find('"') {
                    names.push(after[..close].to_owned());
                }
            }
        }
    }
    names
}

fn is_forbidden(name: &str) -> bool {
    FORBIDDEN_EXACT.contains(&name)
        || name.contains("whisper")
        || name.starts_with("iced")
        || name.contains("windows")
}

/// Path of `manifest` relative to the workspace root, always `/`-separated so
/// labels compare identically on Windows and POSIX hosts.
fn label_of(manifest: &std::path::Path, root: &std::path::Path) -> String {
    manifest
        .strip_prefix(root)
        .unwrap_or(manifest)
        .display()
        .to_string()
        .replace('\\', "/")
}

/// Phase 6 gate over one comment-stripped manifest:
///
/// * any manifest except the root and `crates/wl-asr` must not mention
///   `whisper` at all (no `iced`/`enigo`-style leak through a new crate, no
///   `required-features = ["whisper"]`);
/// * the root manifest declares the pin EXACTLY once, as
///   `whisper-rs = "=0.16.0"`;
/// * `crates/wl-asr` consumes it only via `workspace = true, optional = true`
///   behind `whisper = ["dep:whisper-rs"]`;
/// * no manifest anywhere may put `whisper` in its `default` feature list.
fn assert_whisper_seam_is_gated(label: &str, code: &str) {
    if let Some(default) = default_feature_list(code) {
        assert!(
            !default.to_lowercase().contains(WHISPER_FEATURE),
            "FORBIDDEN required whisper feature: `default = {default}` enables `{WHISPER_FEATURE}` in workspace manifest {label}"
        );
    }

    let mentioning: Vec<&str> = code
        .lines()
        .filter(|line| line.to_lowercase().contains(WHISPER_FEATURE))
        .collect();

    if label != ROOT_MANIFEST && label != ASR_SEAM_MANIFEST {
        assert!(
            mentioning.is_empty(),
            "FORBIDDEN whisper crate or feature in workspace manifest {label}: {mentioning:?} \
             (only {ROOT_MANIFEST} may pin it and only {ASR_SEAM_MANIFEST} may consume it)"
        );
        return;
    }

    if label == ROOT_MANIFEST {
        assert_eq!(
            mentioning.len(),
            1,
            "the root manifest must mention whisper exactly once (the `{WHISPER_RS_PIN}` pin): {mentioning:?}"
        );
        let (key, value) = mentioning[0]
            .split_once('=')
            .expect("the whisper pin must be a `key = value` pair");
        assert_eq!(
            key.trim(),
            "whisper-rs",
            "the root whisper entry must pin `whisper-rs`, not another crate"
        );
        assert_eq!(
            value.trim().trim_matches('"'),
            WHISPER_RS_PIN,
            "`whisper-rs` must be pinned to exactly {WHISPER_RS_PIN} in {ROOT_MANIFEST}"
        );
        return;
    }

    // label == ASR_SEAM_MANIFEST
    let declaring: Vec<&str> = code
        .lines()
        .filter(|line| line.trim_start().starts_with("whisper-rs"))
        .collect();
    assert_eq!(
        declaring.len(),
        1,
        "`{ASR_SEAM_MANIFEST}` must declare `whisper-rs` exactly once: {declaring:?}"
    );
    let declaration = declaring[0];
    assert!(
        declaration.contains("optional = true"),
        "`whisper-rs` must be OPTIONAL (a required whisper dependency is forbidden) in \
         {ASR_SEAM_MANIFEST}: {declaration}"
    );
    assert!(
        declaration.contains("workspace = true"),
        "`whisper-rs` must inherit the root `{WHISPER_RS_PIN}` pin in {ASR_SEAM_MANIFEST}: \
         {declaration}"
    );
    assert!(
        code.contains(WHISPER_FEATURE_WIRING),
        "`{ASR_SEAM_MANIFEST}` must reach whisper-rs only through `{WHISPER_FEATURE_WIRING}`"
    );
    let default = default_feature_list(code).expect("`wl-asr` must declare a `default` list");
    assert!(
        !default.to_lowercase().contains(WHISPER_FEATURE),
        "`{WHISPER_FEATURE}` must stay OFF by default in {ASR_SEAM_MANIFEST}: default = {default}"
    );
}

/// Phase 9 gate over one comment-stripped manifest (plan
/// rust-rewrite-phase9-http): `reqwest` — the ONLY crate permitted to open a
/// provider socket — and the `log` facade that carries its single sanitized
/// log line are exact-pinned in the root manifest with `default-features =
/// false` and EXACTLY `blocking`, `json`, `native-tls`, and are consumed ONLY
/// by `crates/wl-http`. Every other manifest must declare neither name.
///
/// `wl-config-tool` must not depend on the HTTP seam either (plan binding):
/// a config writer that can reach the network would break the Phase 1
/// write-path gate.
fn assert_http_adapter_is_gated(label: &str, code: &str) {
    let declaring_reqwest: Vec<&str> = code
        .lines()
        .filter(|line| line.trim_start().starts_with("reqwest"))
        .collect();
    let declaring_log: Vec<&str> = code
        .lines()
        .filter(|line| line.trim_start().starts_with("log"))
        .collect();

    if label == ROOT_MANIFEST {
        assert_eq!(
            declaring_reqwest.len(),
            1,
            "the root manifest must declare `reqwest` exactly once: {declaring_reqwest:?}"
        );
        let declaration = declaring_reqwest[0];
        assert!(
            declaration.contains(REQWEST_PIN),
            "`reqwest` must be pinned to exactly {REQWEST_PIN} in {ROOT_MANIFEST}: {declaration}"
        );
        assert!(
            declaration.contains("default-features = false"),
            "`reqwest` must keep default-features OFF in {ROOT_MANIFEST}: {declaration}"
        );
        assert!(
            declaration.contains(REQWEST_FEATURES),
            "`reqwest` must enable EXACTLY `blocking`, `json`, `native-tls` in {ROOT_MANIFEST}: {declaration}"
        );
        assert_eq!(
            declaring_log.len(),
            1,
            "the root manifest must declare `log` exactly once: {declaring_log:?}"
        );
        assert!(
            declaring_log[0].contains(LOG_PIN),
            "`log` must be pinned to exactly {LOG_PIN} in {ROOT_MANIFEST}: {}",
            declaring_log[0]
        );
        return;
    }

    if label == HTTP_SEAM_MANIFEST {
        assert_eq!(
            declaring_reqwest.len(),
            1,
            "`{HTTP_SEAM_MANIFEST}` must declare `reqwest` exactly once: {declaring_reqwest:?}"
        );
        assert!(
            declaring_reqwest[0].contains("workspace = true"),
            "`{HTTP_SEAM_MANIFEST}` must inherit the root {REQWEST_PIN} pin: {}",
            declaring_reqwest[0]
        );
        assert_eq!(
            declaring_log.len(),
            1,
            "`{HTTP_SEAM_MANIFEST}` must declare `log` exactly once: {declaring_log:?}"
        );
        assert!(
            declaring_log[0].contains("workspace = true"),
            "`{HTTP_SEAM_MANIFEST}` must inherit the root {LOG_PIN} pin: {}",
            declaring_log[0]
        );
        // Plan binding: `wl-config-tool` must NOT depend on this crate.
        let config_tool =
            fs::read_to_string(workspace_root().join("crates/wl-config-tool/Cargo.toml"))
                .expect("wl-config-tool manifest readable");
        assert!(
            !dependency_names(&config_tool)
                .iter()
                .any(|name| name == "wl-http"),
            "`wl-config-tool` must not depend on `wl-http` (plan rust-rewrite-phase9-http binding)"
        );
        return;
    }

    // Every other manifest: neither Phase 9 name may be declared at all.
    for name in dependency_names(code) {
        assert!(
            !PHASE9_HTTP_DEPS.contains(&name.as_str()),
            "FORBIDDEN phase-9 HTTP dependency `{name}` declared in workspace manifest {label}: \
             only {ROOT_MANIFEST} may pin it and only {HTTP_SEAM_MANIFEST} may consume it"
        );
    }
}

/// Phase 13 gate over one comment-stripped manifest (plan
/// rust-rewrite-phase13-chunked, F-RS13-03): the transport IDNA canonicalizer
/// is exact-pinned ONCE in the root manifest as `idna = "=1.1.0"` and is
/// consumed ONLY by `crates/wl-domain` (`gemini_gate::canonical_host` — pure
/// computation, no I/O). Every other manifest must declare neither the pin
/// nor the name, so no second direct consumer (and no version drift) can
/// ever enter the crate graph.
fn assert_idna_is_gated(label: &str, code: &str) {
    // Key-scoped match (`key = value`), never a bare prefix: a future
    // `idna_adapter = ...` declaration must not be counted as the pin.
    let declaring: Vec<&str> = code
        .lines()
        .filter(|line| {
            line.split_once('=')
                .map(|(key, _)| key.trim().trim_matches('"') == IDNA_NAME)
                .unwrap_or(false)
        })
        .collect();

    if label == ROOT_MANIFEST {
        assert_eq!(
            declaring.len(),
            1,
            "the root manifest must declare `{IDNA_NAME}` exactly once: {declaring:?}"
        );
        let (key, value) = declaring[0]
            .split_once('=')
            .expect("the idna pin must be a `key = value` pair");
        assert_eq!(
            key.trim().trim_matches('"'),
            IDNA_NAME,
            "the root idna entry must pin `{IDNA_NAME}`, not another crate"
        );
        assert_eq!(
            value.trim().trim_matches('"'),
            IDNA_PIN,
            "`{IDNA_NAME}` must be pinned to exactly {IDNA_PIN} in {ROOT_MANIFEST}"
        );
        return;
    }

    if label == DOMAIN_SEAM_MANIFEST {
        assert_eq!(
            declaring.len(),
            1,
            "`{DOMAIN_SEAM_MANIFEST}` must declare `{IDNA_NAME}` exactly once: {declaring:?}"
        );
        let (key, value) = declaring[0]
            .split_once('=')
            .expect("the idna dependency must be a `key = value` pair");
        assert_eq!(
            key.trim().trim_matches('"'),
            IDNA_NAME,
            "`{DOMAIN_SEAM_MANIFEST}` must declare `{IDNA_NAME}`, not another crate: {}",
            declaring[0]
        );
        assert!(
            value.contains("workspace = true"),
            "`{IDNA_NAME}` must inherit the root {IDNA_PIN} pin in {DOMAIN_SEAM_MANIFEST}: {}",
            declaring[0]
        );
        return;
    }

    assert!(
        declaring.is_empty(),
        "FORBIDDEN `{IDNA_NAME}` dependency declared in workspace manifest {label}: \
         {declaring:?} (only {ROOT_MANIFEST} may pin it and only {DOMAIN_SEAM_MANIFEST} \
         may consume it)"
    );
}

/// Phase 13 gate over one comment-stripped manifest (plan
/// rust-rewrite-phase13-chunked, F-RS13-04): the WHATWG URL parser is
/// exact-pinned ONCE in the root manifest as `url = "=2.5.8"` and is consumed
/// ONLY by `crates/wl-domain` (`gemini_gate::host_of` — pure computation, no
/// I/O). Every other manifest must declare neither the pin nor the name, so no
/// second direct parser consumer (and no version drift from what the transport
/// dials with) can ever enter the crate graph.
fn assert_url_is_gated(label: &str, code: &str) {
    // Key-scoped match (`key = value`), never a bare prefix: a future
    // `urlencoding = ...` / `url_serde = ...` declaration must not be counted
    // as the pin.
    let declaring: Vec<&str> = code
        .lines()
        .filter(|line| {
            line.split_once('=')
                .map(|(key, _)| key.trim().trim_matches('"') == URL_NAME)
                .unwrap_or(false)
        })
        .collect();

    if label == ROOT_MANIFEST {
        assert_eq!(
            declaring.len(),
            1,
            "the root manifest must declare `{URL_NAME}` exactly once: {declaring:?}"
        );
        let (key, value) = declaring[0]
            .split_once('=')
            .expect("the url pin must be a `key = value` pair");
        assert_eq!(
            key.trim().trim_matches('"'),
            URL_NAME,
            "the root url entry must pin `{URL_NAME}`, not another crate"
        );
        assert_eq!(
            value.trim().trim_matches('"'),
            URL_PIN,
            "`{URL_NAME}` must be pinned to exactly {URL_PIN} in {ROOT_MANIFEST}"
        );
        return;
    }

    if label == DOMAIN_SEAM_MANIFEST {
        assert_eq!(
            declaring.len(),
            1,
            "`{DOMAIN_SEAM_MANIFEST}` must declare `{URL_NAME}` exactly once: {declaring:?}"
        );
        let (key, value) = declaring[0]
            .split_once('=')
            .expect("the url dependency must be a `key = value` pair");
        assert_eq!(
            key.trim().trim_matches('"'),
            URL_NAME,
            "`{DOMAIN_SEAM_MANIFEST}` must declare `{URL_NAME}`, not another crate: {}",
            declaring[0]
        );
        assert!(
            value.contains("workspace = true"),
            "`{URL_NAME}` must inherit the root {URL_PIN} pin in {DOMAIN_SEAM_MANIFEST}: {}",
            declaring[0]
        );
        return;
    }

    assert!(
        declaring.is_empty(),
        "FORBIDDEN `{URL_NAME}` dependency declared in workspace manifest {label}: \
         {declaring:?} (only {ROOT_MANIFEST} may pin it and only {DOMAIN_SEAM_MANIFEST} \
         may consume it)"
    );
}

/// Phase 25 gate over one comment-stripped manifest (plan rust-rewrite-phase25):
/// `arbitrary_precision` is allowed ONLY in the root `Cargo.toml` on the exact
/// `serde_json = { version = "=1.0.149", features = ["preserve_order", "arbitrary_precision"] }`
/// pin, and is rejected in every other workspace manifest (and any non-root
/// `serde_json` dependency must inherit `workspace = true`).
fn assert_arbitrary_precision_is_gated(label: &str, code: &str) {
    let serde_json_lines: Vec<&str> = code
        .lines()
        .map(str::trim)
        .filter(|line| {
            line.split_once('=')
                .map(|(key, _)| key.trim().trim_matches('"') == SERDE_JSON_NAME)
                .unwrap_or(false)
        })
        .collect();

    if label != ROOT_MANIFEST {
        assert!(
            !code.contains(ARBITRARY_PRECISION_FEATURE),
            "FORBIDDEN `{ARBITRARY_PRECISION_FEATURE}` outside {ROOT_MANIFEST}: {label}"
        );
        for declaration in serde_json_lines {
            assert!(
                declaration.contains("workspace = true"),
                "`{SERDE_JSON_NAME}` in {label} must inherit the root {SERDE_JSON_NAME} pin via `workspace = true`: {declaration}"
            );
        }
        return;
    }

    assert_eq!(
        serde_json_lines.len(),
        1,
        "the root manifest must declare `{SERDE_JSON_NAME}` exactly once: {serde_json_lines:?}"
    );
    let declaration = serde_json_lines[0];
    assert_eq!(
        declaration, SERDE_JSON_ROOT_DECL,
        "`{SERDE_JSON_NAME}` in {ROOT_MANIFEST} must match the exact pin `{SERDE_JSON_ROOT_DECL}`: {declaration}"
    );

    let ap_lines: Vec<&str> = code
        .lines()
        .map(str::trim)
        .filter(|line| line.contains(ARBITRARY_PRECISION_FEATURE))
        .collect();
    assert_eq!(
        ap_lines.len(),
        1,
        "the root manifest must mention `{ARBITRARY_PRECISION_FEATURE}` exactly once (on `{SERDE_JSON_NAME}`): {ap_lines:?}"
    );
    assert_eq!(
        ap_lines[0], declaration,
        "`{ARBITRARY_PRECISION_FEATURE}` in {ROOT_MANIFEST} may appear ONLY on the pinned `{SERDE_JSON_NAME}` line: {}",
        ap_lines[0]
    );
}

/// Phase 23-Local gate over one comment-stripped manifest:
///
/// * `silero-vad` must stay OFF in `default = []` across every manifest, and
///   no manifest outside `crates/wl-asr/Cargo.toml` may reference `silero-vad`.
/// * `Cargo.toml` declares `ort` ONCE matching the exact `=2.0.0-rc.12`
///   `default-features = false`, `load-dynamic` pin (no `download-binaries` or
///   GPU/execution-provider features).
/// * ONLY `crates/wl-asr/Cargo.toml` may consume `ort`, and only via
///   `workspace = true, optional = true` behind `silero-vad = ["dep:ort"]`.
/// * `wl-config-tool` must remain isolated from `wl-asr`.
fn assert_ort_seam_is_gated(label: &str, code: &str) {
    if let Some(default) = default_feature_list(code) {
        let lower = default.to_lowercase();
        assert!(
            !lower.contains(SILERO_VAD_FEATURE) && !lower.contains("silero_vad"),
            "FORBIDDEN required silero-vad feature: `default = {default}` enables `{SILERO_VAD_FEATURE}` in workspace manifest {label}"
        );
    }

    if label != ASR_SEAM_MANIFEST {
        let lower_code = code.to_lowercase();
        assert!(
            !lower_code.contains(SILERO_VAD_FEATURE) && !lower_code.contains("silero_vad"),
            "FORBIDDEN `{SILERO_VAD_FEATURE}` feature or reference outside {ASR_SEAM_MANIFEST} in workspace manifest {label}"
        );
    }

    let ort_lines: Vec<&str> = code
        .lines()
        .map(str::trim)
        .filter(|line| {
            line.split_once('=')
                .map(|(key, _)| key.trim().trim_matches('"') == ORT_NAME)
                .unwrap_or(false)
        })
        .collect();
    let ort_dep_count = dependency_names(code)
        .into_iter()
        .filter(|name| name == ORT_NAME)
        .count();

    if label == ROOT_MANIFEST {
        assert_eq!(
            ort_lines.len(),
            1,
            "the root manifest must declare `{ORT_NAME}` exactly once: {ort_lines:?}"
        );
        assert!(
            ort_dep_count <= 1,
            "the root manifest must not alias extra `{ORT_NAME}` dependencies: count={ort_dep_count}"
        );
        let declaration = ort_lines[0];
        let lower_decl = declaration.to_lowercase();
        for forbidden_feature in ORT_FORBIDDEN_FEATURES {
            assert!(
                !lower_decl.contains(forbidden_feature)
                    && !code.to_lowercase().contains(forbidden_feature),
                "FORBIDDEN `{forbidden_feature}` feature on `{ORT_NAME}` in {ROOT_MANIFEST}: {declaration}"
            );
        }
        assert!(
            declaration.contains(ORT_PIN),
            "`{ORT_NAME}` must be pinned to exactly {ORT_PIN} in {ROOT_MANIFEST}: {declaration}"
        );
        assert!(
            declaration.contains("default-features = false"),
            "`{ORT_NAME}` must keep `default-features = false` in {ROOT_MANIFEST}: {declaration}"
        );
        assert!(
            declaration.contains("load-dynamic"),
            "`{ORT_NAME}` must enable `load-dynamic` in {ROOT_MANIFEST}: {declaration}"
        );
        assert_eq!(
            declaration, ORT_ROOT_DECL,
            "`{ORT_NAME}` in {ROOT_MANIFEST} must match the exact pin `{ORT_ROOT_DECL}`: {declaration}"
        );
        return;
    }

    if label == ASR_SEAM_MANIFEST {
        assert_eq!(
            ort_lines.len(),
            1,
            "`{ASR_SEAM_MANIFEST}` must declare `{ORT_NAME}` exactly once: {ort_lines:?}"
        );
        assert!(
            ort_dep_count <= 1,
            "`{ASR_SEAM_MANIFEST}` must not alias extra `{ORT_NAME}` dependencies: count={ort_dep_count}"
        );
        let declaration = ort_lines[0];
        assert!(
            declaration.contains("optional = true"),
            "`{ORT_NAME}` must be OPTIONAL (a required ort dependency is forbidden) in {ASR_SEAM_MANIFEST}: {declaration}"
        );
        assert!(
            declaration.contains("workspace = true"),
            "`{ORT_NAME}` must inherit the root `{ORT_PIN}` pin via `workspace = true` in {ASR_SEAM_MANIFEST}: {declaration}"
        );
        assert!(
            !declaration.contains("features") && !declaration.contains("download-binaries"),
            "`{ORT_NAME}` in {ASR_SEAM_MANIFEST} must not override features: {declaration}"
        );
        assert!(
            code.contains(SILERO_VAD_FEATURE_WIRING),
            "`{ASR_SEAM_MANIFEST}` must reach `{ORT_NAME}` only through `{SILERO_VAD_FEATURE_WIRING}`"
        );
        let default = default_feature_list(code).expect("`wl-asr` must declare a `default` list");
        let lower_default = default.to_lowercase();
        assert!(
            !lower_default.contains(SILERO_VAD_FEATURE) && !lower_default.contains("silero_vad"),
            "`{SILERO_VAD_FEATURE}` must stay OFF by default in {ASR_SEAM_MANIFEST}: default = {default}"
        );
        let config_tool = fs::read_to_string(workspace_root().join(CONFIG_TOOL_MANIFEST))
            .expect("wl-config-tool manifest readable");
        assert!(
            !dependency_names(&config_tool)
                .iter()
                .any(|name| name == "wl-asr"),
            "`wl-config-tool` must stay isolated from `wl-asr`"
        );
        return;
    }

    assert!(
        ort_lines.is_empty() && ort_dep_count == 0,
        "FORBIDDEN `{ORT_NAME}` dependency declared in workspace manifest {label}: {ort_lines:?} \
         (only {ROOT_MANIFEST} may pin it and only {ASR_SEAM_MANIFEST} may consume it)"
    );
    if label == CONFIG_TOOL_MANIFEST {
        assert!(
            !dependency_names(code).iter().any(|name| name == "wl-asr"),
            "`wl-config-tool` must stay isolated from `wl-asr`"
        );
    }
}

#[test]
fn no_forbidden_crate_enters_any_workspace_manifest() {
    let root = workspace_root();
    let members = workspace_members(&root);

    let mut manifests: Vec<PathBuf> = vec![root.join("Cargo.toml")];
    for member in &members {
        let manifest = root.join(member).join("Cargo.toml");
        assert!(
            manifest.is_file(),
            "workspace member `{member}` must have a Cargo.toml"
        );
        manifests.push(manifest);
    }

    let mut checked = 0usize;
    for manifest in &manifests {
        let text = fs::read_to_string(manifest).expect("manifest readable");
        let label = label_of(manifest, &root);

        // Comment-stripped scan: the gates read code, never prose.
        let code = code_of(&text);
        // Phase 25 seam: exact `serde_json` pin with `arbitrary_precision`
        // allowed ONLY in `Cargo.toml`; forbidden in every other manifest.
        assert_arbitrary_precision_is_gated(&label, &code);

        // Phase 6 seam: exact pin + optional + OFF-by-default, or no whisper.
        assert_whisper_seam_is_gated(&label, &code);
        // Phase 23-Local seam: exact `ort` load-dynamic pin in root + optional
        // `silero-vad` OFF by default in `crates/wl-asr` + `wl-config-tool`
        // isolated from `wl-asr`.
        assert_ort_seam_is_gated(&label, &code);
        // Phase 9 seam: exact reqwest/log pins, default-features OFF, EXACTLY
        // blocking/json/native-tls, consumed ONLY by `crates/wl-http`.
        assert_http_adapter_is_gated(&label, &code);
        // Phase 13 seam: exact `idna = "=1.1.0"` pin in the root, consumed
        // ONLY by `crates/wl-domain` (pure UTS46 host canonicalizer).
        assert_idna_is_gated(&label, &code);
        // Phase 13 seam: exact `url = "=2.5.8"` pin in the root, consumed
        // ONLY by `crates/wl-domain` (the WHATWG parser `host_of` runs).
        assert_url_is_gated(&label, &code);

        for name in dependency_names(&text) {
            checked += 1;
            if name == "whisper-rs" {
                // Re-admitted only here, and only after the label-scoped gate
                // above proved it is the exact-pinned, optional seam.
                continue;
            }
            if name == ORT_NAME {
                // Re-admitted only here, and only after the label-scoped gate
                // above proved the exact `=2.0.0-rc.12` load-dynamic pin in
                // `Cargo.toml` and optional `silero-vad` seam in `crates/wl-asr`.
                continue;
            }
            if name == IDNA_NAME {
                // Re-admitted only after the label-scoped gate above proved
                // the EXACT `=1.1.0` root pin and the single `wl-domain`
                // consumer (F-RS13-03).
                continue;
            }
            if name == URL_NAME {
                // Re-admitted only after the label-scoped gate above proved
                // the EXACT `=2.5.8` root pin and the single `wl-domain`
                // consumer (F-RS13-04).
                continue;
            }
            if PHASE9_HTTP_DEPS.contains(&name.as_str()) {
                // Re-admitted only after the label-scoped gate above proved the
                // exact pins and the default-features=false +
                // blocking/json/native-tls shape for the TWO legal manifests.
                continue;
            }
            assert!(
                !is_forbidden(&name),
                "FORBIDDEN dependency `{name}` declared in workspace manifest {label}"
            );
            assert!(
                ALLOWED.contains(&name.as_str()),
                "dependency `{name}` in {label} is outside the Phase 1 allowlist {ALLOWED:?} \
                 (plan binding item 2)"
            );
        }
    }

    assert!(
        checked >= manifests.len() * 3,
        "the scan must actually see the declared dependencies (saw {checked} in {} manifests)",
        manifests.len()
    );
}

/// The workspace's EXACT membership: the five Phase 1 crates, the Phase 6 ASR
/// seam, the Phase 9 HTTP seam, the two Phase 18 injection adapters, and the
/// two Phase 22 desktop lifecycle adapters — eleven members total, NOTHING else.
///
/// The member list is APPEND-ONLY and closed: a twelfth member is rejected even
/// when every dependency it declares would pass [`ALLOWED`] / [`is_forbidden`]
/// (that gate reads manifests, this one reads membership), and a REMOVED seam
/// is rejected too. Injected as a helper so the adversarial tests below can
/// prove the gate is not vacuous.
fn assert_exact_workspace_membership(members: &[String]) {
    let mut normalized: Vec<String> = members.to_vec();
    normalized.sort();
    assert_eq!(
        normalized,
        vec![
            DESKTOP_WIN32_MEMBER.to_owned(),
            DESKTOP_X11_MEMBER.to_owned(),
            INJECT_WIN32_MEMBER.to_owned(),
            INJECT_X11_MEMBER.to_owned(),
            "crates/wl-app".to_owned(),
            ASR_SEAM_MEMBER.to_owned(),
            "crates/wl-config-tool".to_owned(),
            "crates/wl-domain".to_owned(),
            HTTP_SEAM_MEMBER.to_owned(),
            "crates/wl-infra-config".to_owned(),
            "crates/wl-protector".to_owned(),
        ],
        "the workspace membership is EXACTLY the five Phase 1 crates, the Phase 6 \
         `{ASR_SEAM_MEMBER}` ASR seam, the Phase 9 `{HTTP_SEAM_MEMBER}` HTTP seam, the two \
         Phase 18 injection adapters `{INJECT_WIN32_MEMBER}` / `{INJECT_X11_MEMBER}`, and the two \
         Phase 22 desktop adapters `{DESKTOP_WIN32_MEMBER}` / `{DESKTOP_X11_MEMBER}` — eleven \
         members total; no extra member and no missing member"
    );
}

#[test]
fn workspace_declares_exactly_the_eleven_expected_members() {
    let root = workspace_root();
    let members = workspace_members(&root);
    assert_exact_workspace_membership(&members);

    // No directory segment may be named `*secret*` (Phase 1 dispatch rename
    // constraint) and the protector package must be `wl-protector`.
    for member in &members {
        assert!(
            !member.contains("secret"),
            "workspace member path `{member}` violates the directory-name constraint"
        );
    }
    let protector_manifest =
        fs::read_to_string(root.join("crates/wl-protector/Cargo.toml")).expect("readable");
    assert!(
        protector_manifest.contains("name = \"wl-protector\""),
        "protector package must be named wl-protector"
    );
}

/// Phase 18 dependency direction (a5 §2): each injection adapter declares
/// EXACTLY `wl-app` — adapter -> port impls, never the reverse — with ZERO
/// third-party crates (a5 §8.7: no new supply-chain surface) and zero sibling
/// crates, so neither adapter can reach the other, the ASR/HTTP seams, or the
/// config writer.
#[test]
fn injection_adapter_manifests_depend_inward_on_wl_app_only() {
    let root = workspace_root();
    for member in [INJECT_WIN32_MEMBER, INJECT_X11_MEMBER] {
        let manifest = root.join(member).join("Cargo.toml");
        assert!(
            manifest.is_file(),
            "workspace member `{member}` must have a Cargo.toml"
        );
        let text = fs::read_to_string(&manifest).expect("adapter manifest readable");
        assert_eq!(
            dependency_names(&text),
            vec!["wl-app".to_owned()],
            "`{member}` may declare EXACTLY the single dependency `wl-app` (adapter -> port \
             impls, never the reverse) — no third-party crate and no sibling crate may ever \
             enter an injection adapter"
        );
    }
}

/// Phase 22 dependency direction: each desktop lifecycle adapter declares
/// EXACTLY `wl-app` — adapter -> port impls, never the reverse — with ZERO
/// third-party crates (`windows`, `winapi`, `tray-icon`, `enigo`, `libloading`,
/// `x11rb` all forbidden).
#[test]
fn desktop_adapter_manifests_depend_inward_on_wl_app_only() {
    let root = workspace_root();
    for member in [DESKTOP_WIN32_MEMBER, DESKTOP_X11_MEMBER] {
        let manifest = root.join(member).join("Cargo.toml");
        assert!(
            manifest.is_file(),
            "workspace member `{member}` must have a Cargo.toml"
        );
        let text = fs::read_to_string(&manifest).expect("desktop adapter manifest readable");
        assert_eq!(
            dependency_names(&text),
            vec!["wl-app".to_owned()],
            "`{member}` may declare EXACTLY the single dependency `wl-app` (adapter -> port \
             impls, never the reverse) — zero third-party or sibling crates allowed"
        );
    }
}

/// Plan binding (a5 §2/§6): `wl-config-tool` must reach neither injection adapter —
/// the Phase 1 write-path tool stays free of the injection boundary entirely.
#[test]
fn wl_config_tool_must_not_depend_on_either_injection_adapter() {
    let root = workspace_root();
    let config_tool =
        fs::read_to_string(root.join("crates/wl-config-tool/Cargo.toml")).expect("readable");
    let names = dependency_names(&config_tool);
    for package in INJECT_ADAPTER_PACKAGES {
        assert!(
            !names.iter().any(|name| name == package),
            "`wl-config-tool` must not depend on the injection adapter `{package}` (plan \
             rust-rewrite-phase18-injection binding)"
        );
    }
}

/// Phase 22 binding: `wl-config-tool` must reach neither desktop lifecycle adapter.
#[test]
fn wl_config_tool_must_not_depend_on_either_desktop_adapter() {
    let root = workspace_root();
    let config_tool =
        fs::read_to_string(root.join("crates/wl-config-tool/Cargo.toml")).expect("readable");
    let names = dependency_names(&config_tool);
    for package in DESKTOP_ADAPTER_PACKAGES {
        assert!(
            !names.iter().any(|name| name == package),
            "`wl-config-tool` must not depend on the desktop adapter `{package}` (Phase 22 \
             inward-isolation binding)"
        );
    }
}

// ---------------------------------------------------------------------------
// Adversarial (synthetic member sets): prove the membership gate is not
// vacuous — each helper below must REJECT a set that adds or drops one.
// ---------------------------------------------------------------------------

#[test]
#[should_panic(expected = "no extra member and no missing member")]
fn membership_gate_rejects_any_unlisted_twelfth_member() {
    let mut members = workspace_members(&workspace_root());
    members.push("crates/scratch-gateway".to_owned());
    assert_exact_workspace_membership(&members);
}

#[test]
#[should_panic(expected = "no extra member and no missing member")]
fn membership_gate_rejects_dropping_an_existing_seam_member() {
    let mut members = workspace_members(&workspace_root());
    members.retain(|member| member != HTTP_SEAM_MEMBER);
    assert_exact_workspace_membership(&members);
}

#[test]
fn wl_asr_whisper_seam_is_optional_and_off_by_default() {
    let root = workspace_root();

    let root_manifest = fs::read_to_string(root.join(ROOT_MANIFEST)).expect("root readable");
    let root_code = code_of(&root_manifest);
    assert_whisper_seam_is_gated(ROOT_MANIFEST, &root_code);

    let asr_manifest = fs::read_to_string(root.join(ASR_SEAM_MANIFEST)).expect("wl-asr readable");
    let asr_code = code_of(&asr_manifest);
    assert_whisper_seam_is_gated(ASR_SEAM_MANIFEST, &asr_code);

    // The feature exists, is wired to the optional dependency, and is OFF:
    // `cargo test --workspace` (no `--features whisper`) must build with no
    // cmake, no whisper.cpp and no model file.
    assert!(
        asr_code.contains(WHISPER_FEATURE_WIRING),
        "`whisper` must be wired as `{WHISPER_FEATURE_WIRING}` in {ASR_SEAM_MANIFEST}"
    );
    let default = default_feature_list(&asr_code).expect("`wl-asr` must declare `default`");
    assert!(
        !default.to_lowercase().contains(WHISPER_FEATURE),
        "`whisper` must be OFF by default: default = {default}"
    );
}

// ---------------------------------------------------------------------------
// Adversarial (synthetic manifests): prove the Phase 6 gate is not vacuous —
// each helper below must REJECT a manifest that violates one binding.
// ---------------------------------------------------------------------------

#[test]
#[should_panic(expected = "enables `whisper`")]
fn gate_rejects_a_default_enabled_whisper_feature() {
    assert_whisper_seam_is_gated(
        "crates/wl-config-tool/Cargo.toml",
        "[features]\ndefault = [\"whisper\"]\nwhisper = []\n",
    );
}

#[test]
#[should_panic(expected = "must be OPTIONAL")]
fn gate_rejects_a_required_whisper_rs_dependency() {
    assert_whisper_seam_is_gated(
        ASR_SEAM_MANIFEST,
        "[features]\ndefault = []\nwhisper = [\"dep:whisper-rs\"]\n\n\
         [dependencies]\nthiserror = { workspace = true }\n\
         whisper-rs = { workspace = true }\n",
    );
}

#[test]
#[should_panic(expected = "FORBIDDEN whisper crate or feature")]
fn gate_rejects_whisper_outside_the_asr_seam() {
    assert_whisper_seam_is_gated(
        "crates/wl-config-tool/Cargo.toml",
        "[dependencies]\nwhisper-rs = \"=0.16.0\"\n",
    );
}

#[test]
#[should_panic(expected = "pinned to exactly =0.16.0")]
fn gate_rejects_a_drifted_whisper_rs_pin() {
    assert_whisper_seam_is_gated(
        ROOT_MANIFEST,
        "[workspace.dependencies]\nwhisper-rs = \"=0.15.1\"\n",
    );
}

// ---------------------------------------------------------------------------
// Adversarial (synthetic manifests): prove the Phase 9 HTTP gate is not
// vacuous — each helper below must REJECT one manifest that violates a binding.
// ---------------------------------------------------------------------------

#[test]
#[should_panic(expected = "FORBIDDEN phase-9 HTTP dependency")]
fn gate_rejects_reqwest_outside_the_http_adapter() {
    assert_http_adapter_is_gated(
        "crates/wl-config-tool/Cargo.toml",
        "[dependencies]\nreqwest = { workspace = true }\n",
    );
}

#[test]
#[should_panic(expected = "FORBIDDEN phase-9 HTTP dependency")]
fn gate_rejects_the_log_facade_outside_root_and_http_seam() {
    assert_http_adapter_is_gated(
        "crates/wl-domain/Cargo.toml",
        "[dependencies]\nlog = { workspace = true }\n",
    );
}

#[test]
#[should_panic(expected = "must be pinned to exactly =0.12.28")]
fn gate_rejects_a_drifted_reqwest_pin() {
    assert_http_adapter_is_gated(
        ROOT_MANIFEST,
        "[workspace.dependencies]\nreqwest = { version = \"=0.13.0\", default-features = false, \
         features = [\"blocking\", \"json\", \"native-tls\"] }\nlog = \"=0.4.35\"\n",
    );
}

#[test]
#[should_panic(expected = "must keep default-features OFF")]
fn gate_rejects_default_features_enabled_reqwest() {
    assert_http_adapter_is_gated(
        ROOT_MANIFEST,
        "[workspace.dependencies]\nreqwest = { version = \"=0.12.28\", default-features = true, \
         features = [\"blocking\", \"json\", \"native-tls\"] }\nlog = \"=0.4.35\"\n",
    );
}

#[test]
#[should_panic(expected = "must enable EXACTLY")]
fn gate_rejects_extra_reqwest_features() {
    assert_http_adapter_is_gated(
        ROOT_MANIFEST,
        "[workspace.dependencies]\nreqwest = { version = \"=0.12.28\", default-features = false, \
         features = [\"blocking\", \"json\", \"native-tls\", \"rustls\"] }\nlog = \"=0.4.35\"\n",
    );
}

#[test]
#[should_panic(expected = "must be pinned to exactly =0.4.35")]
fn gate_rejects_a_drifted_log_pin() {
    assert_http_adapter_is_gated(
        ROOT_MANIFEST,
        "[workspace.dependencies]\nreqwest = { version = \"=0.12.28\", default-features = false, \
         features = [\"blocking\", \"json\", \"native-tls\"] }\nlog = \"=0.5.0\"\n",
    );
}

#[test]
#[should_panic(expected = "must inherit the root =0.12.28 pin")]
fn gate_rejects_a_unpinned_reqwest_in_the_http_seam() {
    assert_http_adapter_is_gated(
        HTTP_SEAM_MANIFEST,
        "[dependencies]\nreqwest = \"0.12.28\"\n",
    );
}

// ---------------------------------------------------------------------------
// Adversarial (synthetic manifests): prove the Phase 13 IDNA gate is not
// vacuous — each helper below must REJECT one manifest that violates a binding.
// ---------------------------------------------------------------------------

#[test]
#[should_panic(expected = "FORBIDDEN `idna` dependency")]
fn idna_gate_rejects_idna_outside_root_and_wl_domain() {
    assert_idna_is_gated(
        "crates/wl-app/Cargo.toml",
        "[dependencies]\nidna = { workspace = true }\n",
    );
}

#[test]
#[should_panic(expected = "must be pinned to exactly =1.1.0")]
fn idna_gate_rejects_a_drifted_idna_pin() {
    assert_idna_is_gated(
        ROOT_MANIFEST,
        "[workspace.dependencies]\nidna = \"=1.0.0\"\n",
    );
}

#[test]
#[should_panic(expected = "must declare `idna` exactly once")]
fn idna_gate_rejects_a_missing_idna_pin_in_the_root() {
    assert_idna_is_gated(
        ROOT_MANIFEST,
        "[workspace.dependencies]\nserde_json = \"=1.0.149\"\n",
    );
}

#[test]
#[should_panic(expected = "must inherit the root =1.1.0 pin")]
fn idna_gate_rejects_an_unpinned_idna_in_wl_domain() {
    assert_idna_is_gated(DOMAIN_SEAM_MANIFEST, "[dependencies]\nidna = \"1.1.0\"\n");
}

#[test]
fn idna_gate_ignores_lookalike_keys_and_admits_only_the_two_legal_manifests() {
    // A key that merely STARTS with `idna` (or an unrelated dependency) must
    // never count as the pin — and the two real manifests must pass.
    assert_idna_is_gated(
        "crates/wl-app/Cargo.toml",
        "[dependencies]\nidna_adapter = \"=1.1.0\"\nserde_json = { workspace = true }\n",
    );
    assert_idna_is_gated(
        ROOT_MANIFEST,
        "[workspace.dependencies]\nidna = \"=1.1.0\"\n",
    );
    assert_idna_is_gated(
        DOMAIN_SEAM_MANIFEST,
        "[dependencies]\nidna = { workspace = true }\n",
    );
}

// ---------------------------------------------------------------------------
// Adversarial (synthetic manifests): prove the Phase 13 WHATWG URL gate is not
// vacuous — each helper below must REJECT one manifest that violates a binding.
// ---------------------------------------------------------------------------

#[test]
#[should_panic(expected = "FORBIDDEN `url` dependency")]
fn url_gate_rejects_url_outside_root_and_wl_domain() {
    assert_url_is_gated(
        "crates/wl-app/Cargo.toml",
        "[dependencies]\nurl = { workspace = true }\n",
    );
}

#[test]
#[should_panic(expected = "must be pinned to exactly =2.5.8")]
fn url_gate_rejects_a_drifted_url_pin() {
    assert_url_is_gated(
        ROOT_MANIFEST,
        "[workspace.dependencies]\nurl = \"=2.5.7\"\n",
    );
}

#[test]
#[should_panic(expected = "must declare `url` exactly once")]
fn url_gate_rejects_a_missing_url_pin_in_the_root() {
    assert_url_is_gated(
        ROOT_MANIFEST,
        "[workspace.dependencies]\nidna = \"=1.1.0\"\n",
    );
}

#[test]
#[should_panic(expected = "must inherit the root =2.5.8 pin")]
fn url_gate_rejects_an_unpinned_url_in_wl_domain() {
    assert_url_is_gated(DOMAIN_SEAM_MANIFEST, "[dependencies]\nurl = \"2.5.8\"\n");
}

#[test]
fn url_gate_ignores_lookalike_keys_and_admits_only_the_two_legal_manifests() {
    // A key that merely STARTS with `url` (or an unrelated dependency) must
    // never count as the pin — and the two real manifests must pass.
    assert_url_is_gated(
        "crates/wl-app/Cargo.toml",
        "[dependencies]\nurlencoding = \"=2.5.8\"\nserde_json = { workspace = true }\n",
    );
    assert_url_is_gated(
        ROOT_MANIFEST,
        "[workspace.dependencies]\nurl = \"=2.5.8\"\n",
    );
    assert_url_is_gated(
        DOMAIN_SEAM_MANIFEST,
        "[dependencies]\nurl = { workspace = true }\n",
    );
}

#[test]
fn phase1_deny_list_keeps_every_entry_including_reqwest() {
    // The Phase 9 exception is a LABEL-SCOPED admission, never a deny-list
    // deletion: `is_forbidden` still refuses `reqwest`, and
    // `assert_http_adapter_is_gated` refuses it (and `log`) in every manifest
    // except the root pin and the `crates/wl-http` seam.
    for name in [
        "iced",
        "whisper-rs",
        "ort",
        "reqwest",
        "tokio",
        "windows",
        "windows-sys",
        "winapi",
        "enigo",
        "tray-icon",
        "libloading",
        "x11rb",
    ] {
        assert!(is_forbidden(name), "the deny-list must keep `{name}`");
    }
}

// ---------------------------------------------------------------------------
// Adversarial (synthetic manifests): prove the Phase 25 `arbitrary_precision`
// gate is not vacuous — allowed ONLY in `Cargo.toml` on the exact pin.
// ---------------------------------------------------------------------------

#[test]
fn arbitrary_precision_gate_admits_only_pinned_root_and_workspace_inheritors() {
    assert_arbitrary_precision_is_gated(
        ROOT_MANIFEST,
        &format!("[workspace.dependencies]\n{SERDE_JSON_ROOT_DECL}\nzeroize = \"=1.8.2\"\n"),
    );
    assert_arbitrary_precision_is_gated(
        DOMAIN_SEAM_MANIFEST,
        "[dependencies]\nserde_json = { workspace = true }\n",
    );
    assert_arbitrary_precision_is_gated(
        HTTP_SEAM_MANIFEST,
        "[dependencies]\nserde_json = { workspace = true }\n",
    );
    assert_arbitrary_precision_is_gated(
        "crates/wl-app/Cargo.toml",
        "[dependencies]\nserde_json_lookalike = \"=1.0.149\"\nwl-domain = { workspace = true }\n",
    );
}

#[test]
#[should_panic(expected = "FORBIDDEN `arbitrary_precision` outside Cargo.toml")]
fn arbitrary_precision_gate_rejects_arbitrary_precision_in_wl_domain() {
    assert_arbitrary_precision_is_gated(
        DOMAIN_SEAM_MANIFEST,
        "[dependencies]\nserde_json = { workspace = true, features = [\"arbitrary_precision\"] }\n",
    );
}

#[test]
#[should_panic(expected = "FORBIDDEN `arbitrary_precision` outside Cargo.toml")]
fn arbitrary_precision_gate_rejects_feature_forwarding_outside_root() {
    assert_arbitrary_precision_is_gated(
        "crates/wl-config-tool/Cargo.toml",
        "[features]\nleak = [\"serde_json/arbitrary_precision\"]\n",
    );
}

#[test]
#[should_panic(expected = "must inherit the root serde_json pin")]
fn arbitrary_precision_gate_rejects_uninherited_serde_json_in_member_manifest() {
    assert_arbitrary_precision_is_gated(
        DOMAIN_SEAM_MANIFEST,
        "[dependencies]\nserde_json = \"=1.0.149\"\n",
    );
}

#[test]
#[should_panic(expected = "must declare `serde_json` exactly once")]
fn arbitrary_precision_gate_rejects_missing_serde_json_in_root() {
    assert_arbitrary_precision_is_gated(
        ROOT_MANIFEST,
        "[workspace.dependencies]\nzeroize = \"=1.8.2\"\n",
    );
}

#[test]
#[should_panic(expected = "must match the exact pin")]
fn arbitrary_precision_gate_rejects_drifted_serde_json_version_in_root() {
    assert_arbitrary_precision_is_gated(
        ROOT_MANIFEST,
        "[workspace.dependencies]\nserde_json = { version = \"=1.0.148\", features = [\"preserve_order\", \"arbitrary_precision\"] }\n",
    );
}

#[test]
#[should_panic(expected = "must match the exact pin")]
fn arbitrary_precision_gate_rejects_unpinned_serde_json_version_in_root() {
    assert_arbitrary_precision_is_gated(
        ROOT_MANIFEST,
        "[workspace.dependencies]\nserde_json = { version = \"1.0.149\", features = [\"preserve_order\", \"arbitrary_precision\"] }\n",
    );
}

#[test]
#[should_panic(expected = "must match the exact pin")]
fn arbitrary_precision_gate_rejects_missing_preserve_order_in_root() {
    assert_arbitrary_precision_is_gated(
        ROOT_MANIFEST,
        "[workspace.dependencies]\nserde_json = { version = \"=1.0.149\", features = [\"arbitrary_precision\"] }\n",
    );
}

#[test]
#[should_panic(expected = "must match the exact pin")]
fn arbitrary_precision_gate_rejects_extra_serde_json_features_in_root() {
    assert_arbitrary_precision_is_gated(
        ROOT_MANIFEST,
        "[workspace.dependencies]\nserde_json = { version = \"=1.0.149\", features = [\"preserve_order\", \"arbitrary_precision\", \"float_roundtrip\"] }\n",
    );
}

#[test]
#[should_panic(expected = "must mention `arbitrary_precision` exactly once")]
fn arbitrary_precision_gate_rejects_duplicate_arbitrary_precision_in_root() {
    assert_arbitrary_precision_is_gated(
        ROOT_MANIFEST,
        &format!(
            "[workspace.dependencies]\n{SERDE_JSON_ROOT_DECL}\n[workspace.metadata]\nnote = \"arbitrary_precision\"\n"
        ),
    );
}

// ---------------------------------------------------------------------------
// Positive + Adversarial (synthetic manifests): prove the Phase 23-Local `ort`
// / `silero-vad` gate is not vacuous — allowed ONLY in `Cargo.toml` on the
// exact `load-dynamic` pin and optionally in `crates/wl-asr/Cargo.toml`.
// ---------------------------------------------------------------------------

#[test]
fn ort_gate_admits_only_pinned_root_optional_wl_asr_and_isolated_manifests() {
    let root = workspace_root();
    let root_manifest = fs::read_to_string(root.join(ROOT_MANIFEST)).expect("root readable");
    assert_ort_seam_is_gated(ROOT_MANIFEST, &code_of(&root_manifest));

    let asr_manifest = fs::read_to_string(root.join(ASR_SEAM_MANIFEST)).expect("wl-asr readable");
    let asr_code = code_of(&asr_manifest);
    assert_ort_seam_is_gated(ASR_SEAM_MANIFEST, &asr_code);
    assert!(asr_code.contains(SILERO_VAD_FEATURE_WIRING));

    let config_tool_manifest =
        fs::read_to_string(root.join(CONFIG_TOOL_MANIFEST)).expect("wl-config-tool readable");
    assert_ort_seam_is_gated(CONFIG_TOOL_MANIFEST, &code_of(&config_tool_manifest));

    // Synthetic positive manifests including a lookalike key (`ort_lookalike`).
    assert_ort_seam_is_gated(
        ROOT_MANIFEST,
        &format!("[workspace.dependencies]\n{ORT_ROOT_DECL}\nthiserror = \"=2.0.18\"\n"),
    );
    assert_ort_seam_is_gated(
        ASR_SEAM_MANIFEST,
        "[features]\ndefault = []\nsilero-vad = [\"dep:ort\"]\n\n\
         [dependencies]\nort = { workspace = true, optional = true }\nwl-app = { workspace = true }\n",
    );
    assert_ort_seam_is_gated(
        "crates/wl-app/Cargo.toml",
        "[dependencies]\nort_lookalike = \"=1.0.0\"\nwl-domain = { workspace = true }\n",
    );
}

#[test]
#[should_panic(expected = "must be pinned to exactly =2.0.0-rc.12")]
fn ort_gate_rejects_wrong_ort_pin_in_root() {
    assert_ort_seam_is_gated(
        ROOT_MANIFEST,
        "[workspace.dependencies]\nort = { version = \"=2.0.0-rc.11\", default-features = false, features = [\"load-dynamic\", \"std\", \"api-24\"] }\n",
    );
}

#[test]
#[should_panic(expected = "must keep `default-features = false`")]
fn ort_gate_rejects_missing_default_features_false_in_root() {
    assert_ort_seam_is_gated(
        ROOT_MANIFEST,
        "[workspace.dependencies]\nort = { version = \"=2.0.0-rc.12\", features = [\"load-dynamic\", \"std\", \"api-24\"] }\n",
    );
}

#[test]
#[should_panic(expected = "must enable `load-dynamic`")]
fn ort_gate_rejects_missing_load_dynamic_in_root() {
    assert_ort_seam_is_gated(
        ROOT_MANIFEST,
        "[workspace.dependencies]\nort = { version = \"=2.0.0-rc.12\", default-features = false, features = [\"std\", \"api-24\"] }\n",
    );
}

#[test]
#[should_panic(expected = "FORBIDDEN `download-binaries` feature")]
fn ort_gate_rejects_download_binaries_in_root() {
    assert_ort_seam_is_gated(
        ROOT_MANIFEST,
        "[workspace.dependencies]\nort = { version = \"=2.0.0-rc.12\", default-features = false, features = [\"load-dynamic\", \"download-binaries\", \"std\", \"api-24\"] }\n",
    );
}

#[test]
#[should_panic(expected = "FORBIDDEN `cuda` feature")]
fn ort_gate_rejects_gpu_feature_in_root() {
    assert_ort_seam_is_gated(
        ROOT_MANIFEST,
        "[workspace.dependencies]\nort = { version = \"=2.0.0-rc.12\", default-features = false, features = [\"load-dynamic\", \"cuda\", \"std\", \"api-24\"] }\n",
    );
}

#[test]
#[should_panic(expected = "enables `silero-vad`")]
fn ort_gate_rejects_silero_vad_in_default_features() {
    assert_ort_seam_is_gated(
        ASR_SEAM_MANIFEST,
        "[features]\ndefault = [\"silero-vad\"]\nsilero-vad = [\"dep:ort\"]\n\n\
         [dependencies]\nort = { workspace = true, optional = true }\n",
    );
}

#[test]
#[should_panic(expected = "must be OPTIONAL")]
fn ort_gate_rejects_required_non_optional_ort_in_wl_asr() {
    assert_ort_seam_is_gated(
        ASR_SEAM_MANIFEST,
        "[features]\ndefault = []\nsilero-vad = [\"dep:ort\"]\n\n\
         [dependencies]\nort = { workspace = true }\n",
    );
}

#[test]
#[should_panic(expected = "must reach `ort` only through")]
fn ort_gate_rejects_missing_silero_vad_wiring_in_wl_asr() {
    assert_ort_seam_is_gated(
        ASR_SEAM_MANIFEST,
        "[features]\ndefault = []\n\n[dependencies]\nort = { workspace = true, optional = true }\n",
    );
}

#[test]
#[should_panic(expected = "FORBIDDEN `ort` dependency")]
fn ort_gate_rejects_ort_declared_in_wl_app() {
    assert_ort_seam_is_gated(
        "crates/wl-app/Cargo.toml",
        "[dependencies]\nort = { workspace = true }\n",
    );
}

#[test]
#[should_panic(expected = "FORBIDDEN `ort` dependency")]
fn ort_gate_rejects_ort_declared_in_wl_config_tool() {
    assert_ort_seam_is_gated(
        CONFIG_TOOL_MANIFEST,
        "[dependencies]\nort = { workspace = true }\n",
    );
}

#[test]
#[should_panic(expected = "FORBIDDEN `silero-vad` feature or reference")]
fn ort_gate_rejects_silero_vad_feature_forwarding_outside_wl_asr() {
    assert_ort_seam_is_gated(
        "crates/wl-app/Cargo.toml",
        "[dependencies]\nwl-asr = { path = \"../wl-asr\", features = [\"silero-vad\"] }\n",
    );
}

#[test]
#[should_panic(expected = "`wl-config-tool` must stay isolated from `wl-asr`")]
fn ort_gate_rejects_wl_config_tool_depending_on_wl_asr() {
    assert_ort_seam_is_gated(
        CONFIG_TOOL_MANIFEST,
        "[dependencies]\nwl-asr = { path = \"../wl-asr\" }\n",
    );
}
