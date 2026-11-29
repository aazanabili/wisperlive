//! Phase 5 provider-registry parity tests — rules M1–M12 against
//! `providers.py` (plan rust-rewrite-phase5).
//!
//! QA-owned, test-only: no production source is touched by this file. Every
//! expected value below exists VERBATIM in Python `providers.py` — either as a
//! registry row (`_PRESETS` / `_MIMO_VARIANTS`) or as one of the four
//! `normalize_config` branches (M4 custom, M7 registry-wins, M8/M9 split
//! defaults, M10/M11 single-model fail-closed).
//!
//! Covered:
//! * openai stored base URL → overwritten by the registry endpoint (M7)
//! * xiaomi-mimo empty stage models → curated split defaults (M8/M9) +
//!   variant → cluster URL resolution + idempotence
//! * custom URL/model preserved byte-identical, managed strays cleared (M4),
//!   unknown id → `custom` first (M1–M3), `api_key` never touched (M12)

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::json;
use wl_domain::config::managed::normalize_dictation_keys;
use wl_domain::providers::normalize_config;
use wl_domain::{Map, Value};

/// Build a typed view from key/value pairs.
fn build_view(entries: &[(&str, Value)]) -> Map<String, Value> {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect()
}

/// D-5 accessor: a view value read as a stripped `&str`, `None` when absent
/// or type-invalid.
fn text<'a>(view: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    view.get(key).and_then(Value::as_str)
}

// ---------------------------------------------------------------------------
// 1. openai — the registry endpoint OVERWRITES the stored URL (M7)
// ---------------------------------------------------------------------------

#[test]
fn openai_registry_url_overwrites_the_stored_base_url() {
    let mut view = build_view(&[
        ("provider", Value::String("openai".to_owned())),
        (
            "provider_base_url",
            Value::String("https://stale.invalid/wrong".to_owned()),
        ),
        // A variant id from another vendor's preset — openai has no variants.
        (
            "provider_variant",
            Value::String("token-plan-ams".to_owned()),
        ),
        ("model", Value::String("gpt-4o-mini".to_owned())),
        (
            "transcription_model",
            Value::String("whisper-1-stale".to_owned()),
        ),
        (
            "api_key",
            Value::String("sk-never-touched-by-m12".to_owned()),
        ),
    ]);

    normalize_config(&mut view);

    // M7 (providers.py `resolve_base_url`): the stored file value is
    // discarded; `_single("openai", "OpenAI", "https://api.openai.com/v1")`.
    assert_eq!(text(&view, "provider"), Some("openai"));
    assert_eq!(
        text(&view, "provider_base_url"),
        Some("https://api.openai.com/v1"),
        "providers.py pins the openai registry endpoint"
    );
    // M5/M6: a preset without variants resolves to "" (never a dangling id,
    // even when the stored value names another vendor's variant).
    assert_eq!(text(&view, "provider_variant"), Some(""));
    // M10 fail-closed "" never fires for a NON-empty stored model; M11 always
    // clears the stage-1 value so no split preset leaks across vendors.
    assert_eq!(text(&view, "model"), Some("gpt-4o-mini"));
    assert_eq!(text(&view, "transcription_model"), Some(""));
    // M12: api_key fields are never touched by normalization.
    assert_eq!(
        text(&view, "api_key"),
        Some("sk-never-touched-by-m12"),
        "M12: normalize_config must not touch api_key fields"
    );

    // Idempotence: a second pass is byte-for-byte stable.
    let mut second_pass = view.clone();
    normalize_config(&mut second_pass);
    assert_eq!(second_pass, view, "M1–M12 must be idempotent");
}

// ---------------------------------------------------------------------------
// 2. xiaomi-mimo — curated split defaults fill empty stage models (M8/M9)
// ---------------------------------------------------------------------------

#[test]
fn xiaomi_mimo_split_defaults_fill_empty_stage_models() {
    let mut view = build_view(&[
        ("provider", Value::String("xiaomi-mimo".to_owned())),
        ("provider_base_url", Value::String(String::new())),
        ("provider_variant", Value::String(String::new())),
        ("model", Value::String(String::new())),
        ("transcription_model", Value::String(String::new())),
    ]);

    normalize_config(&mut view);

    // providers.py `_PRESETS` xiaomi-mimo row: default_variant_id "api",
    // default_model "mimo-v2.6-flash", default_transcription_model
    // "mimo-v2.5-asr"; the "api" variant URL is
    // "https://api.xiaomimimo.com/v1".
    assert_eq!(text(&view, "provider"), Some("xiaomi-mimo"));
    assert_eq!(text(&view, "provider_variant"), Some("api"));
    assert_eq!(
        text(&view, "provider_base_url"),
        Some("https://api.xiaomimimo.com/v1"),
        "providers.py `_MIMO_VARIANTS` api endpoint"
    );
    assert_eq!(
        text(&view, "model"),
        Some("mimo-v2.6-flash"),
        "M8: split preset stores its curated stage-2/single default"
    );
    assert_eq!(
        text(&view, "transcription_model"),
        Some("mimo-v2.5-asr"),
        "M9: split preset stores its curated stage-1 default"
    );

    // Idempotence: a second pass is byte-for-byte stable.
    let mut second_pass = view.clone();
    normalize_config(&mut second_pass);
    assert_eq!(second_pass, view, "M1–M12 must be idempotent");
}

#[test]
fn xiaomi_mimo_stored_cluster_variant_resolves_to_its_own_endpoint() {
    let mut view = build_view(&[
        ("provider", Value::String("xiaomi-mimo".to_owned())),
        (
            "provider_variant",
            Value::String("token-plan-ams".to_owned()),
        ),
        (
            "provider_base_url",
            // A wrong stored URL — the registry wins (M7).
            Value::String("https://api.xiaomimimo.com/v1".to_owned()),
        ),
        ("model", Value::String("mimo-v2.6-pro".to_owned())),
        (
            "transcription_model",
            Value::String("mimo-v2.5-asr".to_owned()),
        ),
    ]);

    normalize_config(&mut view);

    // M5 (valid id passes as itself) + M7 (its variant's URL wins):
    // `_MIMO_VARIANTS` token-plan-ams row.
    assert_eq!(text(&view, "provider_variant"), Some("token-plan-ams"));
    assert_eq!(
        text(&view, "provider_base_url"),
        Some("https://token-plan-ams.xiaomimimo.com/v1")
    );
    // Non-empty stored values survive (M8/M9 only fill blanks).
    assert_eq!(text(&view, "model"), Some("mimo-v2.6-pro"));
    assert_eq!(text(&view, "transcription_model"), Some("mimo-v2.5-asr"));
}

// ---------------------------------------------------------------------------
// 3. custom — user-owned URL/model preserved, managed strays cleared (M4)
// ---------------------------------------------------------------------------

#[test]
fn custom_preserves_url_and_model_but_clears_the_managed_strays() {
    let mut view = build_view(&[
        ("provider", Value::String("custom".to_owned())),
        ("provider_variant", Value::String("keep-me-not".to_owned())),
        (
            "provider_base_url",
            Value::String("http://192.168.1.50:8000/v1".to_owned()),
        ),
        ("model", Value::String("my-local-model".to_owned())),
        (
            "transcription_model",
            Value::String("whisper-stale-variant".to_owned()),
        ),
        (
            "api_key",
            Value::String("sk-never-touched-by-m12".to_owned()),
        ),
    ]);

    normalize_config(&mut view);

    // M4 (providers.py: only variant + transcription_model are written):
    // URL and model stay byte-identical, the two managed strays clear.
    assert_eq!(text(&view, "provider"), Some("custom"));
    assert_eq!(
        text(&view, "provider_base_url"),
        Some("http://192.168.1.50:8000/v1"),
        "M4: Custom keeps its user-owned URL verbatim"
    );
    assert_eq!(
        text(&view, "model"),
        Some("my-local-model"),
        "M4: Custom keeps its user-owned model verbatim"
    );
    assert_eq!(text(&view, "provider_variant"), Some(""));
    assert_eq!(text(&view, "transcription_model"), Some(""));
    // M12.
    assert_eq!(text(&view, "api_key"), Some("sk-never-touched-by-m12"));

    // M1/M2/M3: an unknown id normalizes to the SAME custom branch first,
    // with the identical M4 outcome.
    let mut unknown = build_view(&[
        (
            "provider",
            Value::String("totally-unknown-provider-xyz".to_owned()),
        ),
        ("provider_variant", Value::String("keep-me-not".to_owned())),
        (
            "provider_base_url",
            Value::String("http://192.168.1.50:8000/v1".to_owned()),
        ),
        ("model", Value::String("my-local-model".to_owned())),
        (
            "transcription_model",
            Value::String("whisper-stale-variant".to_owned()),
        ),
    ]);

    normalize_config(&mut unknown);

    assert_eq!(text(&unknown, "provider"), Some("custom"));
    assert_eq!(
        text(&unknown, "provider_base_url"),
        Some("http://192.168.1.50:8000/v1")
    );
    assert_eq!(text(&unknown, "model"), Some("my-local-model"));
    assert_eq!(text(&unknown, "provider_variant"), Some(""));
    assert_eq!(text(&unknown, "transcription_model"), Some(""));
}

// ---------------------------------------------------------------------------
// 4. Python <-> Rust differential parity (providers.py normalize_config,
//    >= 20 vectors across M1-M23)
// ---------------------------------------------------------------------------

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crate must live under <root>/crates/<crate>")
        .to_path_buf()
}

fn run_python_normalize_batch(vectors: &[Value]) -> Vec<Value> {
    let payload = serde_json::to_string(vectors).expect("vectors serialize to JSON");
    let script = r#"
import json, os, sys
sys.path.insert(0, os.getcwd())
import providers
items = json.loads(sys.stdin.read())
out = [providers.normalize_config(dict(item)) for item in items]
print(json.dumps(out, ensure_ascii=False))
"#;
    let repo = repo_root();
    let mut spawn_errors = Vec::new();
    for interpreter in ["python", "python3"] {
        let mut child = match Command::new(interpreter)
            .arg("-c")
            .arg(script)
            .current_dir(&repo)
            .env("PYTHONIOENCODING", "utf-8")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(error) => {
                spawn_errors.push(format!("{interpreter}: {error}"));
                continue;
            }
        };
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(payload.as_bytes())
                .expect("python stdin writable");
        }
        let output = child.wait_with_output().expect("python child wait");
        if interpreter == "python" && output.status.code() == Some(9009) {
            spawn_errors.push(format!(
                "{interpreter}: exited with Windows Store stub 9009"
            ));
            continue;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{interpreter} differential helper failed (exit {:?})\n--- stdout ---\n{stdout}\n--- stderr ---\n{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
        return serde_json::from_str(stdout.trim())
            .expect("python output must be valid JSON array");
    }
    panic!(
        "python or python3 must be installed for differential parity ({})",
        spawn_errors.join("; ")
    );
}

fn rust_normalize_full(input: &Value) -> Value {
    let mut map: Map<String, Value> = input
        .as_object()
        .expect("differential vector must be a JSON object")
        .clone();
    normalize_config(&mut map);
    normalize_dictation_keys(&mut map);
    Value::Object(map)
}

#[test]
fn python_and_rust_normalize_config_match_across_differential_corpus() {
    let vectors: Vec<(&str, Value)> = vec![
        (
            "01_mimo_api_empty_models_fill_curated_defaults",
            json!({
                "provider": "xiaomi-mimo",
                "provider_variant": "api",
                "provider_base_url": "https://stale.invalid/v1",
                "model": "",
                "transcription_model": "",
                "api_keys_protected": {}
            }),
        ),
        (
            "02_mimo_token_plan_ams_preserves_custom_models",
            json!({
                "provider": "xiaomi-mimo",
                "provider_variant": "token-plan-ams",
                "provider_base_url": "https://wrong.invalid/v1",
                "model": "mimo-v2.6-pro",
                "transcription_model": "custom-asr",
                "api_keys_protected": {}
            }),
        ),
        (
            "03_mimo_token_plan_sgp_whitespace_variant_and_blank_models",
            json!({
                "provider": "xiaomi-mimo",
                "provider_variant": "  token-plan-sgp  ",
                "model": "   ",
                "transcription_model": "   ",
                "api_keys_protected": {}
            }),
        ),
        (
            "04_mimo_token_plan_cn_non_string_models",
            json!({
                "provider": "xiaomi-mimo",
                "provider_variant": "token-plan-cn",
                "model": 42,
                "transcription_model": null,
                "api_keys_protected": {}
            }),
        ),
        (
            "05_mimo_display_label_variant_resolves_to_id",
            json!({
                "provider": "xiaomi-mimo",
                "provider_variant": "Token Plan \u{2014} Europe (AMS)",
                "provider_base_url": "",
                "model": "mimo-v2.6-flash",
                "transcription_model": "mimo-v2.5-asr",
                "api_keys_protected": {}
            }),
        ),
        (
            "06_mimo_invalid_variant_falls_back_to_api",
            json!({
                "provider": "xiaomi-mimo",
                "provider_variant": "unknown-cluster",
                "provider_base_url": "https://stale.invalid/v1",
                "api_keys_protected": {}
            }),
        ),
        (
            "07_mimo_non_string_variant_falls_back_to_api",
            json!({
                "provider": "xiaomi-mimo",
                "provider_variant": 123,
                "api_keys_protected": {}
            }),
        ),
        (
            "08_openai_overwrites_url_clears_variant_and_stage1_preserves_key",
            json!({
                "provider": "openai",
                "provider_variant": "api",
                "provider_base_url": "https://stale.invalid/v1",
                "model": "gpt-4o-mini",
                "transcription_model": "mimo-v2.5-asr",
                "api_key": "sk-openai-m12",
                "api_keys_protected": {}
            }),
        ),
        (
            "09_google_gemini_blank_model_fails_closed_and_clears_stage1",
            json!({
                "provider": "google-gemini",
                "provider_base_url": "https://stale.invalid/v1",
                "model": "   ",
                "transcription_model": "whisper-1",
                "api_keys_protected": {}
            }),
        ),
        (
            "10_deepseek_r2_canonical_root_url_and_null_model",
            json!({
                "provider": "deepseek",
                "provider_base_url": "https://api.deepseek.com/v1",
                "model": null,
                "transcription_model": "mimo-v2.5-asr",
                "api_keys_protected": {}
            }),
        ),
        (
            "11_groq_single_mode_clears_stage1_and_keeps_model",
            json!({
                "provider": "groq",
                "provider_base_url": "https://wrong.invalid",
                "model": "llama-3.3-70b-versatile",
                "transcription_model": "mimo-v2.5-asr",
                "api_keys_protected": {}
            }),
        ),
        (
            "12_mistral_trimmed_provider_and_empty_model",
            json!({
                "provider": "  mistral  ",
                "provider_base_url": "https://wrong.invalid",
                "model": "",
                "transcription_model": "stray",
                "api_keys_protected": {}
            }),
        ),
        (
            "13_openrouter_registry_url_wins",
            json!({
                "provider": "openrouter",
                "provider_variant": "token-plan-cn",
                "provider_base_url": "https://wrong.invalid",
                "model": "openai/gpt-4o",
                "transcription_model": "stray",
                "api_keys_protected": {}
            }),
        ),
        (
            "14_ollama_local_url_and_empty_key",
            json!({
                "provider": "ollama-local",
                "provider_base_url": "https://wrong.invalid",
                "model": "qwen2.5:7b",
                "transcription_model": "stray",
                "api_key": "",
                "api_keys_protected": {}
            }),
        ),
        (
            "15_custom_preserves_url_model_key_and_unknown_clears_strays",
            json!({
                "provider": "custom",
                "provider_variant": "token-plan-ams",
                "provider_base_url": "http://127.0.0.1:8080/v1",
                "model": "local-vllm-model",
                "transcription_model": "mimo-v2.5-asr",
                "api_key": "sk-custom-m12",
                "api_key_protected": "dpapi:legacy-opaque",
                "future_extension": {"nested": [1, true, "ok"]},
                "api_keys_protected": {}
            }),
        ),
        (
            "16_absent_provider_defaults_to_custom_and_preserves_legacy",
            json!({
                "provider_base_url": "https://legacy.example/v1",
                "model": "legacy-model",
                "api_key": "sk-legacy",
                "api_keys_protected": {}
            }),
        ),
        (
            "17_blank_provider_becomes_custom",
            json!({
                "provider": "   ",
                "provider_base_url": "https://legacy.example/v1",
                "model": "keep-model",
                "api_keys_protected": {}
            }),
        ),
        (
            "18_non_string_int_provider_becomes_custom",
            json!({
                "provider": 42,
                "provider_base_url": "https://legacy.example/v1",
                "model": "keep-model",
                "api_keys_protected": {}
            }),
        ),
        (
            "19_non_string_null_provider_becomes_custom",
            json!({
                "provider": null,
                "provider_base_url": "https://legacy.example/v1",
                "model": "keep-model",
                "api_keys_protected": {}
            }),
        ),
        (
            "20_unknown_provider_becomes_custom_and_keeps_url_model",
            json!({
                "provider": "future-vendor-99",
                "provider_variant": "v1",
                "provider_base_url": "https://stored.example/v1",
                "model": "stored-model",
                "transcription_model": "stray",
                "api_keys_protected": {}
            }),
        ),
        (
            "21_m13_to_m22_valid_and_trimmed_dictation_keys",
            json!({
                "provider": "openai",
                "model": "gpt-4o",
                "dictation_mode": " chunked ",
                "cleanup_mode": " local-ollama ",
                "model_size": " standard ",
                "live_engine": " openai-realtime ",
                "chunked_engine": "  groq-whisper  ",
                "chunked_asr_model": "whisper-large-v3",
                "cleanup_model": "llama3",
                "model_store_dir": "C:/models",
                "polish_mode": "replace-experimental",
                "gemini_consent": true,
                "gemini_paid_key_confirmed": true,
                "first_run_guidance_seen": true,
                "api_keys_protected": {}
            }),
        ),
        (
            "22_m13_to_m22_invalid_and_non_literal_dictation_keys_fail_closed",
            json!({
                "provider": "groq",
                "model": "mixtral",
                "dictation_mode": "LIVE",
                "cleanup_mode": 99,
                "model_size": "FAST",
                "live_engine": "gpt-4o",
                "chunked_engine": "unknown-engine",
                "chunked_asr_model": 123,
                "cleanup_model": false,
                "model_store_dir": null,
                "polish_mode": " insert ",
                "gemini_consent": "yes",
                "gemini_paid_key_confirmed": 1,
                "first_run_guidance_seen": "true",
                "api_keys_protected": {}
            }),
        ),
        (
            "23_m16_preset_passthrough_and_m17_unstripped_strings",
            json!({
                "provider": "custom",
                "dictation_mode": "live",
                "cleanup_mode": "off",
                "model_size": "fast",
                "live_engine": "gemini-live",
                "chunked_engine": "  xiaomi-mimo  ",
                "chunked_asr_model": "  keep-surrounding-spaces  ",
                "cleanup_model": "  cleanup-spaces  ",
                "model_store_dir": " /var/tmp/wl ",
                "polish_mode": "off",
                "api_keys_protected": {}
            }),
        ),
        (
            "24_m21_m23_containers_and_m12_key_map_preservation",
            json!({
                "provider": "openai",
                "model": "gpt-4o",
                "api_key": "sk-m12-untouched",
                "api_keys_protected": {"openai": "dpapi:opaque-slot"},
                "local_models": {
                    "faster-whisper-base": "ready",
                    "faster-whisper-small": "stale",
                    "absent-one": "absent",
                    "crash-residue": "downloading",
                    "bad-null": null,
                    "bad-int": 42
                },
                "quota_limits": {
                    "groq-whisper.day": 500,
                    "chat:openai.minute": 1,
                    "bool_true": true,
                    "zero": 0,
                    "negative": -5,
                    "float_val": 1.5,
                    "str_val": "100"
                },
                "unknown_key": {"keep": [1, 2, 3]}
            }),
        ),
    ];

    assert!(vectors.len() >= 20, "corpus must cover at least 20 vectors");

    let inputs: Vec<Value> = vectors.iter().map(|(_, v)| v.clone()).collect();
    let py_outputs = run_python_normalize_batch(&inputs);
    assert_eq!(py_outputs.len(), vectors.len());

    for ((name, input), py_out) in vectors.iter().zip(py_outputs.iter()) {
        let rs_out = rust_normalize_full(input);
        assert_eq!(
            &rs_out, py_out,
            "Rust vs Python normalization mismatch on vector `{name}`"
        );

        // Idempotence check on Rust output.
        let rs_second = rust_normalize_full(&rs_out);
        assert_eq!(
            rs_second, rs_out,
            "Rust normalization must be idempotent on `{name}`"
        );
    }
}

#[test]
fn empty_object_parity_pins_k1_insertion_boundary_between_python_and_rust() {
    let py_outputs = run_python_normalize_batch(&[json!({})]);
    let py_obj = py_outputs[0].as_object().expect("python returns object");

    let mut rs_map = Map::new();
    normalize_config(&mut rs_map);
    normalize_dictation_keys(&mut rs_map);

    // Rust `normalize_dictation_keys` intentionally performs K1 alongside M13-M23.
    let k1_inserted = rs_map.remove("api_keys_protected");
    assert_eq!(k1_inserted, Some(Value::Object(Map::new())));
    assert_eq!(
        &rs_map, py_obj,
        "all M1-M23 keys on empty input must match Python providers.normalize_config identically"
    );
}
