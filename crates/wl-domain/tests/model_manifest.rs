//! Phase 23-Core — `wl_domain::sha256` & `wl_domain::model_manifest` contract suite
//! (Tier 4, QA-owned).
//!
//! Pure domain vectors: zero filesystem writes, zero network calls, zero model downloads.
//! Cross-checks `SILERO_VAD_SHA256` and `SILERO_VAD_SIZE` verbatim against
//! `assets/models_manifest.json` and proves fail-closed manifest & digest verification.

use serde_json::{json, Value};
use wl_domain::model_manifest::{
    find_artifact, is_safe_relative_path, is_valid_sha256_hex, parse_manifest, DigestVerifier,
    ManifestError, RUST_KNOWN_KINDS, SILERO_VAD_FILE, SILERO_VAD_ID, SILERO_VAD_SHA256,
    SILERO_VAD_SIZE,
};
use wl_domain::model_pins::{
    rust_default_manifest, SILERO_VAD_HF_REPO_SHA, WHISPER_BASE_FILE, WHISPER_BASE_ID,
    WHISPER_BASE_SHA256, WHISPER_BASE_SIZE, WHISPER_CPP_HF_REPO_SHA, WHISPER_SMALL_FILE,
    WHISPER_SMALL_ID, WHISPER_SMALL_SHA256, WHISPER_SMALL_SIZE,
};
use wl_domain::sha256::{ct_eq_bytes, digest_hex, Sha256};

const ASSETS_MANIFEST_JSON: &str = include_str!("../../../assets/models_manifest.json");
const VALID_DIGEST_A: &str = "1a153a22f4509e292a94e67d6f9b85e8deb25b4988682b7e174c65279d8788e3";
const VALID_DIGEST_B: &str = "2b264b330561af3a3b05f78e70ac96f9efc36c5a99793c8f285d7638ae9899f4";
const VALID_REPO_SHA: &str = "bfdc0193023f121ea5b3cc7b176dbed570a68a59";

fn sample_ggml_entry(model_id: &str) -> Value {
    json!({
        "model_id": model_id,
        "version": 1,
        "kind": "whisper-ggml",
        "license": "MIT",
        "hf_repo_sha": VALID_REPO_SHA,
        "files": [
            {
                "path": "ggml-base.bin",
                "url": ["https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.bin"],
                "sha256": VALID_DIGEST_A,
                "size": 147_951_465_u64
            }
        ]
    })
}

fn hex_to_bytes_32(hex: &str) -> [u8; 32] {
    assert_eq!(hex.len(), 64);
    let mut out = [0u8; 32];
    for (idx, chunk) in hex.as_bytes().chunks_exact(2).enumerate() {
        let pair = std::str::from_utf8(chunk).expect("ascii hex");
        out[idx] = u8::from_str_radix(pair, 16).expect("valid hex byte");
    }
    out
}

#[test]
fn sha256_matches_standard_vectors_one_shot_and_incremental() {
    let thousand_as = vec![b'a'; 1000];
    let vectors: [(&[u8], &str); 5] = [
        (
            b"",
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        ),
        (
            b"abc",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        ),
        (
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
        ),
        (
            b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu",
            "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1",
        ),
        (
            &thousand_as,
            "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3",
        ),
    ];

    for (input, expected_hex) in vectors {
        assert_eq!(digest_hex(input), expected_hex);
        let expected_bytes = hex_to_bytes_32(expected_hex);

        for chunk_size in [1_usize, 7, 55, 63, 64, 65, 129] {
            let mut hasher = Sha256::new();
            hasher.update(b"");
            for chunk in input.chunks(chunk_size) {
                hasher.update(chunk);
            }
            hasher.update(b"");
            assert_eq!(hasher.clone().finalize_hex(), expected_hex);
            assert_eq!(hasher.finalize(), expected_bytes);
        }
    }

    // Block-boundary sweep around 56/64 bytes: incremental equals one-shot.
    for len in [55_usize, 56, 57, 63, 64, 65, 127, 128, 129] {
        let payload: Vec<u8> = (0..len).map(|idx| (idx as u8).wrapping_mul(13)).collect();
        let mut hasher = Sha256::default();
        for chunk in payload.chunks(3) {
            hasher.update(chunk);
        }
        assert_eq!(hasher.finalize_hex(), digest_hex(&payload));
    }
}

#[test]
fn ct_eq_bytes_handles_matches_mismatches_and_length_differences() {
    assert!(ct_eq_bytes(b"", b""));
    assert!(ct_eq_bytes(
        VALID_DIGEST_A.as_bytes(),
        VALID_DIGEST_A.as_bytes()
    ));

    let raw_a = hex_to_bytes_32(VALID_DIGEST_A);
    let mut flipped_first = raw_a;
    flipped_first[0] ^= 0x01;
    let mut flipped_last = raw_a;
    flipped_last[31] ^= 0x80;

    assert!(ct_eq_bytes(&raw_a, &raw_a));
    assert!(!ct_eq_bytes(&raw_a, &flipped_first));
    assert!(!ct_eq_bytes(&raw_a, &flipped_last));
    assert!(!ct_eq_bytes(b"abc", b"abd"));
    assert!(!ct_eq_bytes(b"abc", b"abcd"));
    assert!(!ct_eq_bytes(b"abcd", b"abc"));
    assert!(!ct_eq_bytes(b"", b"a"));
    assert!(!ct_eq_bytes(b"a", b""));
}

#[test]
fn silero_vad_constants_match_assets_manifest_verbatim() {
    let manifest_val: Value =
        serde_json::from_str(ASSETS_MANIFEST_JSON).expect("assets/models_manifest.json is JSON");
    assert_eq!(
        parse_manifest(&manifest_val),
        Err(ManifestError::UnsupportedKind),
        "full assets manifest includes faster-whisper entries which must fail closed"
    );

    let models = manifest_val
        .get("models")
        .and_then(Value::as_array)
        .expect("models array");
    let silero = models
        .iter()
        .find(|entry| entry.get("model_id").and_then(Value::as_str) == Some(SILERO_VAD_ID))
        .expect("silero-vad entry exists in assets/models_manifest.json");
    let file = silero
        .get("files")
        .and_then(Value::as_array)
        .and_then(|files| files.first())
        .expect("silero-vad first file");

    assert_eq!(
        file.get("path").and_then(Value::as_str),
        Some(SILERO_VAD_FILE)
    );
    assert_eq!(
        file.get("sha256").and_then(Value::as_str),
        Some(SILERO_VAD_SHA256)
    );
    assert_eq!(
        file.get("size").and_then(Value::as_u64),
        Some(SILERO_VAD_SIZE)
    );

    let silero_only = json!({
        "version": manifest_val.get("version").cloned().unwrap_or_else(|| json!(1)),
        "models": [silero.clone()]
    });
    let parsed = parse_manifest(&silero_only).expect("silero-only slice parses");
    let artifact = find_artifact(&parsed, SILERO_VAD_ID).expect("silero-vad artifact");
    assert_eq!(artifact.kind, "silero-vad");
    assert_eq!(artifact.files.len(), 1);
    assert_eq!(artifact.files[0].path, SILERO_VAD_FILE);
    assert_eq!(artifact.files[0].sha256, SILERO_VAD_SHA256);
    assert_eq!(artifact.files[0].size, SILERO_VAD_SIZE);
}

#[test]
fn is_safe_relative_path_accepts_clean_relative_and_rejects_unsafe_paths() {
    for valid in [
        "ggml-base.bin",
        "sub/file.bin",
        "nested/deep/weights.onnx",
        "sub\\file.bin",
    ] {
        assert!(
            is_safe_relative_path(valid),
            "expected safe path: {valid:?}"
        );
    }

    for invalid in [
        "",
        "/abs",
        "\\abs",
        "C:foo",
        "C:\\foo",
        "D:/foo",
        "../escape",
        "a/../b",
        "a/./b",
        "./file.bin",
        ".",
        "..",
        "a//b",
        "dir/",
        "a/\0b",
        "\0",
    ] {
        assert!(
            !is_safe_relative_path(invalid),
            "expected unsafe path rejection: {invalid:?}"
        );
    }
}

#[test]
fn parse_manifest_accepts_valid_ggml_and_silero_object_and_array_forms() {
    let silero_entry = json!({
        "model_id": SILERO_VAD_ID,
        "kind": "silero-vad",
        "files": [
            {
                "path": SILERO_VAD_FILE,
                "urls": [
                    "https://raw.githubusercontent.com/snakers4/silero-vad/bfdc0193023f121ea5b3cc7b176dbed570a68a59/src/silero_vad/data/silero_vad.onnx"
                ],
                "sha256": SILERO_VAD_SHA256,
                "size": SILERO_VAD_SIZE
            }
        ]
    });

    let object_manifest = json!({
        "version": 2,
        "models": [sample_ggml_entry("whisper-base"), silero_entry.clone()]
    });
    let parsed_obj = parse_manifest(&object_manifest).expect("valid object manifest");
    assert_eq!(parsed_obj.version, 2);
    assert_eq!(parsed_obj.artifacts.len(), 2);

    let base = find_artifact(&parsed_obj, "whisper-base").expect("whisper-base");
    assert_eq!(base.kind, "whisper-ggml");
    assert_eq!(base.version, 1);
    assert_eq!(base.hf_repo_sha, VALID_REPO_SHA);
    assert_eq!(base.license, "MIT");
    assert_eq!(base.files[0].path, "ggml-base.bin");

    let silero = find_artifact(&parsed_obj, SILERO_VAD_ID).expect("silero-vad");
    assert_eq!(silero.kind, "silero-vad");
    assert_eq!(silero.version, 1);
    assert_eq!(silero.hf_repo_sha, "");
    assert_eq!(silero.license, "");
    assert!(find_artifact(&parsed_obj, "nonexistent").is_none());

    let array_manifest = json!([sample_ggml_entry("whisper-small"), silero_entry]);
    let parsed_arr = parse_manifest(&array_manifest).expect("valid array manifest");
    assert_eq!(parsed_arr.version, 1);
    assert_eq!(parsed_arr.artifacts.len(), 2);
}

#[test]
fn parse_manifest_fails_closed_on_faster_whisper_missing_kind_and_ct2_filenames() {
    let mut faster = sample_ggml_entry("faster-whisper-base");
    faster["kind"] = json!("faster-whisper");
    assert_eq!(
        parse_manifest(&json!([faster])),
        Err(ManifestError::UnsupportedKind)
    );

    let mut missing_kind = sample_ggml_entry("whisper-base");
    missing_kind.as_object_mut().expect("object").remove("kind");
    assert_eq!(
        parse_manifest(&json!([missing_kind])),
        Err(ManifestError::UnsupportedKind)
    );

    let mut unknown_kind = sample_ggml_entry("whisper-base");
    unknown_kind["kind"] = json!("onnx-unknown");
    assert_eq!(
        parse_manifest(&json!([unknown_kind])),
        Err(ManifestError::UnsupportedKind)
    );

    for ct2_path in [
        "model.bin",
        "nested/model.bin",
        "nested\\model.bin",
        "nested/MODEL.BIN",
    ] {
        let mut entry = sample_ggml_entry("whisper-base");
        entry["files"][0]["path"] = json!(ct2_path);
        assert_eq!(
            parse_manifest(&json!([entry])),
            Err(ManifestError::UnsupportedKind),
            "CT2 weight filename {ct2_path:?} must fail closed"
        );
    }

    let mut secondary_ct2 = sample_ggml_entry("whisper-base");
    secondary_ct2["files"] = json!([
        {
            "path": "ggml-base.bin",
            "url": ["https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.bin"],
            "sha256": VALID_DIGEST_A,
            "size": 1024
        },
        {
            "path": "nested/model.bin",
            "url": ["https://huggingface.co/ggerganov/whisper.cpp/resolve/main/model.bin"],
            "sha256": VALID_DIGEST_B,
            "size": 1024
        }
    ]);
    assert_eq!(
        parse_manifest(&json!([secondary_ct2])),
        Err(ManifestError::UnsupportedKind)
    );
}

#[test]
fn parse_manifest_rejects_malformed_ids_duplicates_paths_urls_digests_sizes_and_repo_shas() {
    assert_eq!(
        parse_manifest(&json!("bad")),
        Err(ManifestError::InvalidFormat)
    );
    assert_eq!(
        parse_manifest(&json!({})),
        Err(ManifestError::MissingModels)
    );
    assert_eq!(
        parse_manifest(&json!({"version": 0, "models": []})),
        Err(ManifestError::InvalidVersion)
    );

    assert_eq!(
        parse_manifest(&json!([
            sample_ggml_entry("whisper-base"),
            sample_ggml_entry("whisper-base")
        ])),
        Err(ManifestError::DuplicateModelId)
    );

    for bad_id in [
        "../bad", " spaced ", "", "a/b", "a\\b", "C:id", ".", "..", "id\0null",
    ] {
        assert_eq!(
            parse_manifest(&json!([sample_ggml_entry(bad_id)])),
            Err(ManifestError::InvalidModelId),
            "unsafe model_id {bad_id:?} must be rejected"
        );
    }

    let mut empty_files = sample_ggml_entry("whisper-base");
    empty_files["files"] = json!([]);
    assert_eq!(
        parse_manifest(&json!([empty_files])),
        Err(ManifestError::EmptyFiles)
    );

    let zero_digest = "0".repeat(64);
    let upper_digest = VALID_DIGEST_A.to_ascii_uppercase();
    let short_digest = "a".repeat(63);
    let long_digest = "a".repeat(65);
    let non_hex_digest = format!("{}g", "a".repeat(63));
    for bad_digest in [
        zero_digest.as_str(),
        upper_digest.as_str(),
        short_digest.as_str(),
        long_digest.as_str(),
        non_hex_digest.as_str(),
    ] {
        assert!(!is_valid_sha256_hex(bad_digest));
        let mut entry = sample_ggml_entry("whisper-base");
        entry["files"][0]["sha256"] = json!(bad_digest);
        assert_eq!(
            parse_manifest(&json!([entry])),
            Err(ManifestError::InvalidDigest),
            "digest {bad_digest:?} must fail closed"
        );
    }

    for bad_url in [
        "http://huggingface.co/model.bin",
        "ftp://huggingface.co/model.bin",
        "file:///tmp/model.bin",
        "mailto:model@example.com",
        "https://",
        "https:///",
        "https://:443/model.bin",
        "/relative/path/model.bin",
        "https://user@huggingface.co/model.bin",
        "https://user:pass@huggingface.co/model.bin",
        "https://huggingface.co/model.bin?download=1",
        "https://huggingface.co/model.bin#frag",
        "",
        "not-a-url",
    ] {
        let mut entry = sample_ggml_entry("whisper-base");
        entry["files"][0]["url"] = json!([bad_url]);
        assert_eq!(
            parse_manifest(&json!([entry])),
            Err(ManifestError::InvalidUrl),
            "URL {bad_url:?} must fail closed"
        );
    }

    let mut empty_urls = sample_ggml_entry("whisper-base");
    empty_urls["files"][0]["url"] = json!([]);
    assert_eq!(
        parse_manifest(&json!([empty_urls])),
        Err(ManifestError::InvalidUrl)
    );

    for bad_path in [
        "../escape.bin",
        "/abs.bin",
        "\\abs.bin",
        "C:foo.bin",
        "a/./b.bin",
        "a/\0b.bin",
    ] {
        let mut entry = sample_ggml_entry("whisper-base");
        entry["files"][0]["path"] = json!(bad_path);
        assert_eq!(
            parse_manifest(&json!([entry])),
            Err(ManifestError::InvalidPath),
            "path {bad_path:?} must fail closed"
        );
    }

    for bad_size in [json!(0), json!(-1), json!(1.5), json!("100"), json!(true)] {
        let mut entry = sample_ggml_entry("whisper-base");
        entry["files"][0]["size"] = bad_size.clone();
        assert_eq!(
            parse_manifest(&json!([entry])),
            Err(ManifestError::InvalidSize),
            "size {bad_size:?} must fail closed"
        );
    }

    for bad_repo_sha in [
        json!("a".repeat(39)),
        json!("a".repeat(41)),
        json!(VALID_REPO_SHA.to_ascii_uppercase()),
        json!(format!("{}z", "a".repeat(39))),
        json!(12345),
    ] {
        let mut entry = sample_ggml_entry("whisper-base");
        entry["hf_repo_sha"] = bad_repo_sha.clone();
        assert_eq!(
            parse_manifest(&json!([entry])),
            Err(ManifestError::InvalidRepoSha),
            "hf_repo_sha {bad_repo_sha:?} must fail closed"
        );
    }

    let mut bad_license = sample_ggml_entry("whisper-base");
    bad_license["license"] = json!(123);
    assert_eq!(
        parse_manifest(&json!([bad_license])),
        Err(ManifestError::InvalidLicense)
    );
}

#[test]
fn digest_verifier_streams_and_rejects_mismatch_and_zero_placeholder() {
    let payload = b"whisperlive-ggml-payload-chunked-stream";
    let expected = digest_hex(payload);

    let mut verifier = DigestVerifier::new(expected.clone());
    assert_eq!(verifier.byte_count(), 0);
    for chunk in payload.chunks(5) {
        verifier.update(chunk);
    }
    verifier.update(b"");
    assert_eq!(verifier.byte_count(), payload.len() as u64);
    assert!(verifier.matches(None));
    assert!(verifier.matches(Some(&expected)));

    let all_zero = "0".repeat(64);
    assert!(!verifier.matches(Some(&all_zero)));
    assert!(!verifier.matches(Some(VALID_DIGEST_B)));
    assert!(!verifier.matches(Some(&expected.to_ascii_uppercase())));

    let mut tampered = DigestVerifier::new(expected);
    tampered.update(b"whisperlive-ggml-payload-chunked-streaM");
    assert!(!tampered.matches(None));

    let mut zero_expected = DigestVerifier::new(all_zero);
    zero_expected.update(payload);
    assert!(!zero_expected.matches(None));
}

#[test]
fn manifest_error_display_is_non_empty_and_clean() {
    let variants = [
        ManifestError::InvalidFormat,
        ManifestError::InvalidVersion,
        ManifestError::MissingModels,
        ManifestError::InvalidModelId,
        ManifestError::DuplicateModelId,
        ManifestError::EmptyFiles,
        ManifestError::InvalidPath,
        ManifestError::InvalidUrl,
        ManifestError::InvalidDigest,
        ManifestError::InvalidSize,
        ManifestError::InvalidRepoSha,
        ManifestError::InvalidLicense,
        ManifestError::UnsupportedKind,
    ];
    for err in variants {
        let text = err.to_string();
        assert!(!text.is_empty());
        assert!(!text.contains('\\'));
        assert!(!text.contains(VALID_DIGEST_A));
    }
}

fn is_lower_hex_40(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        && !value.bytes().all(|byte| byte == b'0')
}

#[test]
fn model_pins_constants_match_commit_pinned_values_and_assets_manifest() {
    assert_eq!(
        WHISPER_CPP_HF_REPO_SHA,
        "5359861c739e955e79d9a303bcbc70fb988958b1"
    );
    assert!(is_lower_hex_40(WHISPER_CPP_HF_REPO_SHA));
    assert!(is_lower_hex_40(SILERO_VAD_HF_REPO_SHA));

    // Re-export parity through crate root.
    assert_eq!(wl_domain::WHISPER_CPP_HF_REPO_SHA, WHISPER_CPP_HF_REPO_SHA);
    assert_eq!(wl_domain::SILERO_VAD_HF_REPO_SHA, SILERO_VAD_HF_REPO_SHA);
    assert_eq!(wl_domain::WHISPER_BASE_ID, WHISPER_BASE_ID);
    assert_eq!(wl_domain::WHISPER_BASE_FILE, WHISPER_BASE_FILE);
    assert_eq!(wl_domain::WHISPER_BASE_SHA256, WHISPER_BASE_SHA256);
    assert_eq!(wl_domain::WHISPER_BASE_SIZE, WHISPER_BASE_SIZE);
    assert_eq!(wl_domain::WHISPER_SMALL_ID, WHISPER_SMALL_ID);
    assert_eq!(wl_domain::WHISPER_SMALL_FILE, WHISPER_SMALL_FILE);
    assert_eq!(wl_domain::WHISPER_SMALL_SHA256, WHISPER_SMALL_SHA256);
    assert_eq!(wl_domain::WHISPER_SMALL_SIZE, WHISPER_SMALL_SIZE);
    assert_eq!(wl_domain::rust_default_manifest(), rust_default_manifest());

    assert_eq!(WHISPER_BASE_ID, "whisper-base");
    assert_eq!(WHISPER_BASE_FILE, "ggml-base.bin");
    assert_eq!(
        WHISPER_BASE_SHA256,
        "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe"
    );
    assert_eq!(WHISPER_BASE_SIZE, 147_951_465);

    assert_eq!(WHISPER_SMALL_ID, "whisper-small");
    assert_eq!(WHISPER_SMALL_FILE, "ggml-small.bin");
    assert_eq!(
        WHISPER_SMALL_SHA256,
        "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b"
    );
    assert_eq!(WHISPER_SMALL_SIZE, 487_601_967);

    for (path, digest, size) in [
        (WHISPER_BASE_FILE, WHISPER_BASE_SHA256, WHISPER_BASE_SIZE),
        (WHISPER_SMALL_FILE, WHISPER_SMALL_SHA256, WHISPER_SMALL_SIZE),
        (SILERO_VAD_FILE, SILERO_VAD_SHA256, SILERO_VAD_SIZE),
    ] {
        assert!(is_safe_relative_path(path), "unsafe path pin: {path:?}");
        assert!(
            is_valid_sha256_hex(digest),
            "invalid sha256 pin: {digest:?}"
        );
        assert!(size > 0, "size pin must be positive for {path}");
    }

    let manifest_val: Value =
        serde_json::from_str(ASSETS_MANIFEST_JSON).expect("assets/models_manifest.json is JSON");
    let silero = manifest_val
        .get("models")
        .and_then(Value::as_array)
        .and_then(|models| {
            models
                .iter()
                .find(|entry| entry.get("model_id").and_then(Value::as_str) == Some(SILERO_VAD_ID))
        })
        .expect("silero-vad entry exists in assets/models_manifest.json");
    assert_eq!(
        silero.get("hf_repo_sha").and_then(Value::as_str),
        Some(SILERO_VAD_HF_REPO_SHA),
        "SILERO_VAD_HF_REPO_SHA must match assets/models_manifest.json verbatim"
    );
}

#[test]
fn rust_default_manifest_is_commit_pinned_faster_whisper_free_and_roundtrips() {
    let manifest = rust_default_manifest();
    assert_eq!(manifest.version, 1);
    assert_eq!(manifest.artifacts.len(), 3);

    assert!(find_artifact(&manifest, "faster-whisper-base").is_none());
    assert!(find_artifact(&manifest, "faster-whisper-small").is_none());

    for artifact in &manifest.artifacts {
        assert!(
            !artifact.model_id.contains("faster-whisper")
                && !artifact.kind.contains("faster-whisper"),
            "faster-whisper entry forbidden: {:?}",
            artifact.model_id
        );
        assert!(
            RUST_KNOWN_KINDS.contains(&artifact.kind.as_str()),
            "unsupported kind: {:?}",
            artifact.kind
        );
        assert_eq!(artifact.version, 1);
        assert!(
            is_lower_hex_40(&artifact.hf_repo_sha),
            "hf_repo_sha must be 40 lowercase hex chars: {:?}",
            artifact.hf_repo_sha
        );
        match artifact.kind.as_str() {
            "whisper-ggml" => assert_eq!(
                artifact.hf_repo_sha,
                "5359861c739e955e79d9a303bcbc70fb988958b1"
            ),
            "silero-vad" => assert_eq!(artifact.hf_repo_sha, SILERO_VAD_HF_REPO_SHA),
            other => panic!("unexpected artifact kind: {other}"),
        }
        assert!(!artifact.files.is_empty());

        for file in &artifact.files {
            assert!(is_safe_relative_path(&file.path));
            assert!(
                !file.path.eq_ignore_ascii_case("model.bin"),
                "CT2 model.bin forbidden in rust_default_manifest"
            );
            assert!(is_valid_sha256_hex(&file.sha256));
            assert!(file.size > 0);
            assert!(!file.urls.is_empty());

            for raw_url in &file.urls {
                let parsed = url::Url::parse(raw_url)
                    .unwrap_or_else(|err| panic!("invalid URL {raw_url:?}: {err}"));
                assert_eq!(parsed.scheme(), "https", "non-HTTPS URL: {raw_url:?}");
                assert!(
                    parsed.host_str().is_some(),
                    "missing host in URL: {raw_url:?}"
                );
                assert!(
                    parsed.username().is_empty(),
                    "URL must have zero credentials: {raw_url:?}"
                );
                assert!(
                    parsed.password().is_none(),
                    "URL must have zero password: {raw_url:?}"
                );
                assert!(
                    parsed.query().is_none(),
                    "URL must have zero query: {raw_url:?}"
                );
                assert!(
                    parsed.fragment().is_none(),
                    "URL must have zero fragment: {raw_url:?}"
                );
                assert!(
                    raw_url.contains(&artifact.hf_repo_sha),
                    "URL must be commit-pinned to {}: {raw_url:?}",
                    artifact.hf_repo_sha
                );
            }
        }
    }

    let base = find_artifact(&manifest, WHISPER_BASE_ID).expect("whisper-base");
    assert_eq!(base.files.len(), 1);
    assert_eq!(base.files[0].path, WHISPER_BASE_FILE);
    assert_eq!(base.files[0].sha256, WHISPER_BASE_SHA256);
    assert_eq!(base.files[0].size, WHISPER_BASE_SIZE);

    let small = find_artifact(&manifest, WHISPER_SMALL_ID).expect("whisper-small");
    assert_eq!(small.files.len(), 1);
    assert_eq!(small.files[0].path, WHISPER_SMALL_FILE);
    assert_eq!(small.files[0].sha256, WHISPER_SMALL_SHA256);
    assert_eq!(small.files[0].size, WHISPER_SMALL_SIZE);

    let silero = find_artifact(&manifest, SILERO_VAD_ID).expect("silero-vad");
    assert_eq!(silero.files.len(), 1);
    assert_eq!(silero.files[0].path, SILERO_VAD_FILE);
    assert_eq!(silero.files[0].sha256, SILERO_VAD_SHA256);
    assert_eq!(silero.files[0].size, SILERO_VAD_SIZE);

    let models_json: Vec<Value> = manifest
        .artifacts
        .iter()
        .map(|artifact| {
            let files: Vec<Value> = artifact
                .files
                .iter()
                .map(|file| {
                    json!({
                        "path": file.path,
                        "url": file.urls,
                        "sha256": file.sha256,
                        "size": file.size,
                    })
                })
                .collect();
            json!({
                "model_id": artifact.model_id,
                "version": artifact.version,
                "kind": artifact.kind,
                "license": artifact.license,
                "hf_repo_sha": artifact.hf_repo_sha,
                "files": files,
            })
        })
        .collect();
    let serialized = json!({
        "version": manifest.version,
        "models": models_json,
    });
    let round_tripped =
        parse_manifest(&serialized).expect("rust_default_manifest must round-trip parse_manifest");
    assert_eq!(round_tripped, manifest);
}
