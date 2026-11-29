//! Phase 23-Core — `VerifiedModelStore` integration contract suite
//! (Tier 4, QA-owned).
//!
//! Temp-dir tests ONLY: zero network calls, zero model downloads, zero mutations
//! to store files, timestamps, or directory entries, and zero production store access.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use wl_app::{order_version_dirs, ModelVerifyError, VerifiedModelStorePort};
use wl_domain::{
    digest_hex, ModelArtifact, ModelFile, ModelManifest, SILERO_VAD_FILE, SILERO_VAD_ID,
};
use wl_infra_config::VerifiedModelStore;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "wl-qa-model-store-{}-{label}-{nanos:x}-{counter:x}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("temp dir must be created");
        Self { path }
    }

    fn write_rel(&self, rel: &str, bytes: &[u8]) -> PathBuf {
        let target = self.path.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).expect("parent dir created");
        }
        fs::write(&target, bytes).expect("fixture written");
        target
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Debug, PartialEq, Eq)]
struct EntrySnapshot {
    rel_path: String,
    is_dir: bool,
    len: u64,
    modified: Option<SystemTime>,
    bytes: Vec<u8>,
}

fn snapshot_tree(root: &Path) -> Vec<EntrySnapshot> {
    let mut out = Vec::new();
    collect_snapshot(root, root, &mut out);
    out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    out
}

fn collect_snapshot(root: &Path, dir: &Path, out: &mut Vec<EntrySnapshot>) {
    if !dir.exists() {
        return;
    }
    for entry in fs::read_dir(dir).expect("read_dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        let meta = fs::metadata(&path).expect("metadata");
        let rel_path = path
            .strip_prefix(root)
            .expect("under root")
            .to_string_lossy()
            .replace('\\', "/");
        if meta.is_dir() {
            out.push(EntrySnapshot {
                rel_path,
                is_dir: true,
                len: 0,
                modified: None,
                bytes: Vec::new(),
            });
            collect_snapshot(root, &path, out);
        } else {
            out.push(EntrySnapshot {
                rel_path,
                is_dir: false,
                len: meta.len(),
                modified: meta.modified().ok(),
                bytes: fs::read(&path).expect("read file"),
            });
        }
    }
}

fn ggml_manifest(model_id: &str, version: u64, rel_path: &str, bytes: &[u8]) -> ModelManifest {
    ModelManifest {
        version: 1,
        artifacts: vec![ModelArtifact {
            model_id: model_id.to_owned(),
            version,
            files: vec![ModelFile {
                path: rel_path.to_owned(),
                urls: vec!["https://huggingface.co/example/ggml/resolve/main/ggml.bin".to_owned()],
                sha256: digest_hex(bytes),
                size: bytes.len() as u64,
            }],
            hf_repo_sha: "bfdc0193023f121ea5b3cc7b176dbed570a68a59".to_owned(),
            license: "MIT".to_owned(),
            kind: "whisper-ggml".to_owned(),
        }],
    }
}

fn silero_manifest(version: u64, bytes: &[u8]) -> ModelManifest {
    ModelManifest {
        version: 1,
        artifacts: vec![ModelArtifact {
            model_id: SILERO_VAD_ID.to_owned(),
            version,
            files: vec![ModelFile {
                path: SILERO_VAD_FILE.to_owned(),
                urls: vec![
                    "https://raw.githubusercontent.com/snakers4/silero-vad/main/silero_vad.onnx"
                        .to_owned(),
                ],
                sha256: digest_hex(bytes),
                size: bytes.len() as u64,
            }],
            hf_repo_sha: "bfdc0193023f121ea5b3cc7b176dbed570a68a59".to_owned(),
            license: "MIT".to_owned(),
            kind: "silero-vad".to_owned(),
        }],
    }
}

#[test]
fn verified_ggml_flat_lookup_passes_without_mutating_files_or_timestamps() {
    let dir = TempDir::new("ggml-flat");
    // >64 KiB payload exercises multi-chunk streaming SHA-256 in verify_file.
    let payload: Vec<u8> = (0..140_000_usize).map(|idx| (idx % 251) as u8).collect();
    let expected = dir.write_rel("whisper-base/ggml-base.bin", &payload);
    let manifest = ggml_manifest("whisper-base", 1, "ggml-base.bin", &payload);

    let before = snapshot_tree(&dir.path);
    let found = VerifiedModelStore
        .locate_verified_ggml(&dir.path, &manifest, "whisper-base")
        .expect("verified flat ggml model");
    let after = snapshot_tree(&dir.path);

    assert_eq!(found, expected);
    assert_eq!(
        before, after,
        "lookup must not create, delete, or touch timestamps"
    );
}

#[test]
fn verified_ggml_version_ordering_matches_order_version_dirs_without_mutation() {
    let dir = TempDir::new("ggml-versions");
    let payload = b"synthetic-ggml-base-payload-for-version-order";
    let p1 = dir.write_rel("whisper-base/1/ggml-base.bin", payload);
    let p2 = dir.write_rel("whisper-base/2/ggml-base.bin", payload);
    let _p10 = dir.write_rel("whisper-base/10/ggml-base.bin", payload);

    let model_root = dir.path.join("whisper-base");
    let expected_order = order_version_dirs(
        &model_root,
        vec!["1".to_owned(), "10".to_owned(), "2".to_owned()],
    );
    assert_eq!(
        expected_order,
        vec![
            model_root.join("2"),
            model_root.join("10"),
            model_root.join("1")
        ]
    );

    // When pinned version `99` is absent, fallback visits `order_version_dirs` order -> `2` first.
    let manifest_unpinned = ggml_manifest("whisper-base", 99, "ggml-base.bin", payload);
    let before = snapshot_tree(&dir.path);
    let chosen_order = VerifiedModelStore
        .locate_verified_ggml(&dir.path, &manifest_unpinned, "whisper-base")
        .expect("versioned ggml lookup");
    assert_eq!(chosen_order, p2);
    assert_eq!(before, snapshot_tree(&dir.path));

    // When pinned version `1` exists, pinned version wins first.
    let manifest_pinned = ggml_manifest("whisper-base", 1, "ggml-base.bin", payload);
    let chosen_pinned = VerifiedModelStore
        .locate_verified_ggml(&dir.path, &manifest_pinned, "whisper-base")
        .expect("pinned versioned ggml lookup");
    assert_eq!(chosen_pinned, p1);
    assert_eq!(before, snapshot_tree(&dir.path));
}

#[test]
fn verified_silero_lookup_passes_for_flat_and_versioned_layouts_without_mutation() {
    let payload = b"synthetic-silero-vad-onnx-bytes";
    let manifest = silero_manifest(1, payload);

    // Flat store-root alias `silero_vad.onnx`.
    let flat_dir = TempDir::new("silero-flat");
    let flat_expected = flat_dir.write_rel(SILERO_VAD_FILE, payload);
    let flat_before = snapshot_tree(&flat_dir.path);
    let flat_found = VerifiedModelStore
        .locate_verified_silero(&flat_dir.path, &manifest)
        .expect("flat silero lookup");
    assert_eq!(flat_found, flat_expected);
    assert_eq!(flat_before, snapshot_tree(&flat_dir.path));

    // Versioned `silero-vad/<version>/silero_vad.onnx`.
    let ver_dir = TempDir::new("silero-versioned");
    let ver_expected = ver_dir.write_rel("silero-vad/1/silero_vad.onnx", payload);
    let ver_before = snapshot_tree(&ver_dir.path);
    let ver_found = VerifiedModelStore
        .locate_verified_silero(&ver_dir.path, &manifest)
        .expect("versioned silero lookup");
    assert_eq!(ver_found, ver_expected);
    assert_eq!(ver_before, snapshot_tree(&ver_dir.path));

    // Version ordering fallback for silero when pinned `99` is absent (`2` beats `10`).
    let order_dir = TempDir::new("silero-order");
    let order_expected = order_dir.write_rel("silero-vad/2/silero_vad.onnx", payload);
    let _older = order_dir.write_rel("silero-vad/10/silero_vad.onnx", payload);
    let order_manifest = silero_manifest(99, payload);
    let order_before = snapshot_tree(&order_dir.path);
    let order_found = VerifiedModelStore
        .locate_verified_silero(&order_dir.path, &order_manifest)
        .expect("ordered silero lookup");
    assert_eq!(order_found, order_expected);
    assert_eq!(order_before, snapshot_tree(&order_dir.path));
}

#[test]
fn rejects_size_mismatch_digest_mismatch_and_not_found() {
    let dir = TempDir::new("mismatch-and-missing");
    let valid_bytes = b"ggml-expected-content";
    let manifest = ggml_manifest("whisper-base", 1, "ggml-base.bin", valid_bytes);

    // Absent store file -> NotFound (store stays untouched).
    let empty_before = snapshot_tree(&dir.path);
    assert_eq!(
        VerifiedModelStore.locate_verified_ggml(&dir.path, &manifest, "whisper-base"),
        Err(ModelVerifyError::NotFound)
    );
    assert_eq!(
        VerifiedModelStore.locate_verified_silero(&dir.path, &silero_manifest(1, valid_bytes)),
        Err(ModelVerifyError::NotFound)
    );
    assert_eq!(empty_before, snapshot_tree(&dir.path));

    // Directory at file path -> NotFound.
    fs::create_dir_all(dir.path.join("whisper-base/ggml-base.bin")).expect("dir created");
    assert_eq!(
        VerifiedModelStore.verify_file(
            &dir.path.join("whisper-base/ggml-base.bin"),
            &digest_hex(valid_bytes),
            valid_bytes.len() as u64,
        ),
        Err(ModelVerifyError::NotFound)
    );
    fs::remove_dir_all(dir.path.join("whisper-base/ggml-base.bin")).expect("dir removed");

    // SizeMismatch.
    let short_path = dir.write_rel("whisper-base/ggml-base.bin", b"short");
    assert_eq!(
        VerifiedModelStore.locate_verified_ggml(&dir.path, &manifest, "whisper-base"),
        Err(ModelVerifyError::SizeMismatch)
    );
    assert_eq!(
        VerifiedModelStore.verify_file(
            &short_path,
            &digest_hex(valid_bytes),
            valid_bytes.len() as u64,
        ),
        Err(ModelVerifyError::SizeMismatch)
    );

    // DigestMismatch (identical length, 1-byte difference).
    let mut tampered = valid_bytes.to_vec();
    tampered[0] ^= 0x01;
    let tampered_path = dir.write_rel("whisper-base/ggml-base.bin", &tampered);
    assert_eq!(
        VerifiedModelStore.locate_verified_ggml(&dir.path, &manifest, "whisper-base"),
        Err(ModelVerifyError::DigestMismatch)
    );
    assert_eq!(
        VerifiedModelStore.verify_file(&tampered_path, &"0".repeat(64), tampered.len() as u64),
        Err(ModelVerifyError::DigestMismatch)
    );

    // Silero flat size & digest mismatch.
    dir.write_rel(SILERO_VAD_FILE, b"wrong-size");
    assert_eq!(
        VerifiedModelStore.locate_verified_silero(&dir.path, &silero_manifest(1, valid_bytes)),
        Err(ModelVerifyError::SizeMismatch)
    );
    dir.write_rel(SILERO_VAD_FILE, &tampered);
    assert_eq!(
        VerifiedModelStore.locate_verified_silero(&dir.path, &silero_manifest(1, valid_bytes)),
        Err(ModelVerifyError::DigestMismatch)
    );
}

#[test]
fn rejects_not_in_manifest_and_unsafe_model_id_traversal() {
    let dir = TempDir::new("not-in-manifest");
    let payload = b"valid-bytes";
    dir.write_rel("whisper-base/ggml-base.bin", payload);
    let manifest = ggml_manifest("whisper-base", 1, "ggml-base.bin", payload);

    assert_eq!(
        VerifiedModelStore.locate_verified_ggml(&dir.path, &manifest, "whisper-small"),
        Err(ModelVerifyError::NotInManifest)
    );
    assert_eq!(
        VerifiedModelStore.locate_verified_silero(&dir.path, &manifest),
        Err(ModelVerifyError::NotInManifest)
    );

    // Even if a matching file would exist via traversal, unsafe IDs fail closed.
    dir.write_rel("escape/ggml-base.bin", payload);
    for unsafe_id in [
        "",
        " whisper-base ",
        "../whisper-base",
        "..\\whisper-base",
        "../escape",
        ".",
        "..",
        "sub/whisper-base",
        "sub\\whisper-base",
        "C:whisper-base",
        "bad\0id",
    ] {
        assert_eq!(
            VerifiedModelStore.locate_verified_ggml(&dir.path, &manifest, unsafe_id),
            Err(ModelVerifyError::NotInManifest),
            "unsafe model_id {unsafe_id:?} must fail closed"
        );
    }
}

#[test]
fn rejects_ct2_model_bin_faster_whisper_and_manifest_sub_model_bin() {
    let payload = b"ct2-or-ggml-bytes";

    // faster-whisper-* model IDs fail closed with UnsupportedFormat.
    let empty_manifest = ModelManifest {
        version: 1,
        artifacts: Vec::new(),
    };
    let dir = TempDir::new("ct2-reject");
    assert_eq!(
        VerifiedModelStore.locate_verified_ggml(&dir.path, &empty_manifest, "faster-whisper-base"),
        Err(ModelVerifyError::UnsupportedFormat)
    );

    let custom_ct2_manifest = ModelManifest {
        version: 1,
        artifacts: vec![ModelArtifact {
            model_id: "custom-ct2".to_owned(),
            version: 1,
            files: vec![ModelFile {
                path: "weights.bin".to_owned(),
                urls: vec![
                    "https://huggingface.co/example/ct2/resolve/main/weights.bin".to_owned(),
                ],
                sha256: digest_hex(payload),
                size: payload.len() as u64,
            }],
            hf_repo_sha: String::new(),
            license: "MIT".to_owned(),
            kind: "faster-whisper".to_owned(),
        }],
    };
    assert_eq!(
        VerifiedModelStore.locate_verified_ggml(&dir.path, &custom_ct2_manifest, "custom-ct2"),
        Err(ModelVerifyError::UnsupportedFormat)
    );

    // Flat model.bin alongside valid ggml-base.bin -> UnsupportedFormat.
    let flat_ct2_dir = TempDir::new("flat-ct2");
    flat_ct2_dir.write_rel("whisper-base/ggml-base.bin", payload);
    flat_ct2_dir.write_rel("whisper-base/model.bin", b"ct2-weights");
    let ggml_m = ggml_manifest("whisper-base", 1, "ggml-base.bin", payload);
    assert_eq!(
        VerifiedModelStore.locate_verified_ggml(&flat_ct2_dir.path, &ggml_m, "whisper-base"),
        Err(ModelVerifyError::UnsupportedFormat)
    );

    // Versioned model.bin alongside valid ggml-base.bin -> UnsupportedFormat.
    let ver_ct2_dir = TempDir::new("ver-ct2");
    ver_ct2_dir.write_rel("whisper-base/1/ggml-base.bin", payload);
    ver_ct2_dir.write_rel("whisper-base/1/model.bin", b"ct2-weights");
    assert_eq!(
        VerifiedModelStore.locate_verified_ggml(&ver_ct2_dir.path, &ggml_m, "whisper-base"),
        Err(ModelVerifyError::UnsupportedFormat)
    );

    // Manifest entry pointing directly at sub/model.bin -> UnsupportedFormat.
    let sub_ct2_dir = TempDir::new("sub-model-bin");
    sub_ct2_dir.write_rel("whisper-base/sub/model.bin", payload);
    let sub_manifest = ggml_manifest("whisper-base", 1, "sub/model.bin", payload);
    assert_eq!(
        VerifiedModelStore.locate_verified_ggml(&sub_ct2_dir.path, &sub_manifest, "whisper-base"),
        Err(ModelVerifyError::UnsupportedFormat)
    );

    // Secondary manifest file sub/model.bin inside multi-file GGML artifact -> UnsupportedFormat.
    let multi_ct2_dir = TempDir::new("multi-sub-model-bin");
    multi_ct2_dir.write_rel("whisper-base/1/ggml-base.bin", payload);
    let multi_manifest = ModelManifest {
        version: 1,
        artifacts: vec![ModelArtifact {
            model_id: "whisper-base".to_owned(),
            version: 1,
            files: vec![
                ModelFile {
                    path: "ggml-base.bin".to_owned(),
                    urls: vec![
                        "https://huggingface.co/example/ggml/resolve/main/ggml-base.bin".to_owned(),
                    ],
                    sha256: digest_hex(payload),
                    size: payload.len() as u64,
                },
                ModelFile {
                    path: "sub/model.bin".to_owned(),
                    urls: vec![
                        "https://huggingface.co/example/ggml/resolve/main/model.bin".to_owned()
                    ],
                    sha256: digest_hex(payload),
                    size: payload.len() as u64,
                },
            ],
            hf_repo_sha: String::new(),
            license: "MIT".to_owned(),
            kind: "whisper-ggml".to_owned(),
        }],
    };
    assert_eq!(
        VerifiedModelStore.locate_verified_ggml(
            &multi_ct2_dir.path,
            &multi_manifest,
            "whisper-base"
        ),
        Err(ModelVerifyError::UnsupportedFormat)
    );

    // Kind mismatches in either direction -> UnsupportedFormat.
    assert_eq!(
        VerifiedModelStore.locate_verified_ggml(
            &dir.path,
            &silero_manifest(1, payload),
            SILERO_VAD_ID
        ),
        Err(ModelVerifyError::UnsupportedFormat)
    );
    assert_eq!(
        VerifiedModelStore.locate_verified_silero(
            &dir.path,
            &ggml_manifest(SILERO_VAD_ID, 1, SILERO_VAD_FILE, payload)
        ),
        Err(ModelVerifyError::UnsupportedFormat)
    );
}

#[test]
fn error_display_and_debug_leak_zero_paths_or_filenames() {
    let dir = TempDir::new("redaction");
    let sentinel_dir = "sentinel_secret_dir_xyz";
    let sentinel_file = "sentinel_weights_abc.bin";
    let sentinel_id = "sentinel_model_secret";

    let bad_path = dir.write_rel(&format!("{sentinel_dir}/{sentinel_file}"), b"tampered");
    let digest_err = VerifiedModelStore
        .verify_file(&bad_path, &"a".repeat(64), 8)
        .expect_err("digest mismatch");
    let size_err = VerifiedModelStore
        .verify_file(&bad_path, &"a".repeat(64), 999)
        .expect_err("size mismatch");
    let missing_err = VerifiedModelStore
        .verify_file(
            &dir.path.join(sentinel_dir).join("missing_secret.bin"),
            &"a".repeat(64),
            8,
        )
        .expect_err("not found");
    let manifest = ggml_manifest("whisper-base", 1, "ggml-base.bin", b"valid");
    let id_err = VerifiedModelStore
        .locate_verified_ggml(&dir.path, &manifest, sentinel_id)
        .expect_err("not in manifest");
    let format_err = VerifiedModelStore
        .locate_verified_ggml(&dir.path, &manifest, "faster-whisper-sentinel")
        .expect_err("unsupported format");

    let all_errors = [
        ModelVerifyError::NotFound,
        ModelVerifyError::NotInManifest,
        ModelVerifyError::UnsupportedFormat,
        ModelVerifyError::SizeMismatch,
        ModelVerifyError::DigestMismatch,
        ModelVerifyError::Io,
        digest_err,
        size_err,
        missing_err,
        id_err,
        format_err,
    ];

    let temp_root = dir.path.to_string_lossy();
    for err in all_errors {
        let display = format!("{err}");
        let debug = format!("{err:?}");
        for rendered in [display, debug] {
            assert!(!rendered.is_empty());
            let without_known_slashes = rendered
                .replace("faster-whisper/CT2", "")
                .replace("i/o", "");
            assert!(
                !without_known_slashes.contains('/'),
                "path separator leaked: {rendered:?}"
            );
            assert!(
                !rendered.contains('\\'),
                "path separator leaked: {rendered:?}"
            );
            assert!(!rendered.contains(':'), "drive/colon leaked: {rendered:?}");
            assert!(!rendered.contains(sentinel_dir));
            assert!(!rendered.contains(sentinel_file));
            assert!(!rendered.contains(sentinel_id));
            assert!(!rendered.contains("ggml-base.bin"));
            assert!(!rendered.contains("silero_vad.onnx"));
            assert!(!rendered.contains("model.bin"));
            assert!(!rendered.contains("wl-qa-model-store"));
            assert!(!rendered.contains(temp_root.as_ref()));
        }
    }
}
