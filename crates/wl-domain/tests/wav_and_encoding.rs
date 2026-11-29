//! A6 §6.2 — WAV container and base64 goldens (Tier 3, QA-owned).
//!
//! QA-owned test-only file: it edits no production source, no governance, no
//! dependency manifest, writes NO file, opens NO socket, and spawns ONLY the
//! repo's own `python -c` oracle (the same cross-language pattern as
//! `mimo_payload_parity.rs` / `stage2_prompt.rs`, run from the repo root).
//!
//! Oracles: Python's stdlib `wave` module (the shipping artifact
//! `pcm_stream.pcm16_to_wav_bytes` builds on it) and stdlib `base64
//! .b64encode`. Both are read-only comparisons — nothing on either side is
//! mutated.
//!
//! SCOPE HONESTY: parity is asserted for EMPTY and EVEN-length PCM only.
//! An odd-length buffer is NOT covered here (see the QA report): an isolated
//! probe showed Python `wave` pads the data chunk to 48 bytes while
//! `pcm16_to_wav_bytes` emits 47, and 16-bit PCM16 recorder output is always
//! even-length, so the odd case is unreachable through the recording seam.

use std::path::{Path, PathBuf};
use std::process::Command;

use wl_domain::encoding::base64_encode;
use wl_domain::pcm::{pcm16_to_wav_bytes, PCM_SAMPLE_RATE_HZ, WAV_HEADER_BYTES};

/// Repo root = `<root>/crates/wl-domain` → two levels up.
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crate must live under <root>/crates/<crate>")
        .to_path_buf()
}

/// Run a `python -c` script from the repo root and return trimmed stdout.
fn python_stdout(script: &str) -> String {
    let output = Command::new("python")
        .arg("-c")
        .arg(script)
        .current_dir(repo_root())
        .env("PYTHONIOENCODING", "utf-8")
        .output()
        .expect("python must be installed for the WAV/base64 oracle contract");
    assert!(
        output.status.success(),
        "python oracle failed (exit {:?})\n--- stderr ---\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("python stdout must be UTF-8")
        .trim()
        .to_owned()
}

/// Lowercase hex of a byte slice.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The EXACT bytes Python's `wave` writes for `pcm` at `sample_rate`
/// (mono, 16-bit) — computed by the shipping oracle at test time.
fn python_wave_hex(pcm: &[u8], sample_rate: u32) -> String {
    let script = format!(
        "import io, wave, binascii; \
         payload = binascii.unhexlify('{}'); \
         buffer = io.BytesIO(); \
         writer = wave.open(buffer, 'wb'); \
         writer.setnchannels(1); writer.setsampwidth(2); \
         writer.setframerate({sample_rate}); \
         writer.writeframes(payload); writer.close(); \
         print(binascii.hexlify(buffer.getvalue()).decode())",
        hex(pcm)
    );
    python_stdout(&script)
}

/// The EXACT base64 Python emits for `bytes` (stdlib, no line wrapping).
fn python_base64(bytes: &[u8]) -> String {
    let script = format!(
        "import base64; \
         print(base64.b64encode(bytes.fromhex('{}')).decode())",
        hex(bytes)
    );
    python_stdout(&script)
}

// --- WAV container -----------------------------------------------------------

/// The canonical 44-byte empty-PCM header, spelled out field by field so the
/// golden is readable instead of an opaque blob.
fn expected_empty_header() -> Vec<u8> {
    let mut header: Vec<u8> = Vec::new();
    header.extend_from_slice(b"RIFF");
    header.extend_from_slice(&36_u32.to_le_bytes()); // 36 + 0 data bytes
    header.extend_from_slice(b"WAVE");
    header.extend_from_slice(b"fmt ");
    header.extend_from_slice(&16_u32.to_le_bytes()); // fmt chunk size
    header.extend_from_slice(&1_u16.to_le_bytes()); // WAVE_FORMAT_PCM
    header.extend_from_slice(&1_u16.to_le_bytes()); // mono
    header.extend_from_slice(&PCM_SAMPLE_RATE_HZ.to_le_bytes());
    header.extend_from_slice(&32_000_u32.to_le_bytes()); // rate * 2
    header.extend_from_slice(&2_u16.to_le_bytes()); // block align
    header.extend_from_slice(&16_u16.to_le_bytes()); // bits per sample
    header.extend_from_slice(b"data");
    header.extend_from_slice(&0_u32.to_le_bytes()); // zero data bytes
    header
}

#[test]
fn empty_pcm_yields_the_exact_44_byte_canonical_header() {
    let wav = pcm16_to_wav_bytes(&[], PCM_SAMPLE_RATE_HZ);
    assert_eq!(wav.len(), WAV_HEADER_BYTES, "empty PCM is header-only");
    assert_eq!(
        wav,
        expected_empty_header(),
        "the empty-PCM golden must be byte-for-byte the canonical RIFF header"
    );
    // Cross-language: the shipping `wave` module emits the SAME 44 bytes.
    assert_eq!(
        hex(&wav),
        python_wave_hex(&[], PCM_SAMPLE_RATE_HZ),
        "empty PCM drifted from Python `wave`"
    );
}

#[test]
fn known_four_byte_pcm_matches_the_python_wave_fixture_byte_for_byte() {
    let pcm = [0x01_u8, 0x02, 0x03, 0x04];
    let wav = pcm16_to_wav_bytes(&pcm, PCM_SAMPLE_RATE_HZ);
    assert_eq!(wav.len(), WAV_HEADER_BYTES + pcm.len());
    // Literal golden (Python `wave`, 4 bytes): RIFF size 40, data size 4.
    assert_eq!(
        hex(&wav),
        "524946462800000057415645666d74201000000001000100803e0000007d00000200\
         1000646174610400000001020304"
    );
    assert_eq!(
        hex(&wav),
        python_wave_hex(&pcm, PCM_SAMPLE_RATE_HZ),
        "the 4-byte PCM fixture drifted from Python `wave`"
    );
    // The payload rides through untouched after the 44-byte header.
    assert_eq!(&wav[WAV_HEADER_BYTES..], &pcm);
}

#[test]
fn even_length_pcm_at_other_rates_matches_the_python_wave_fixture() {
    let cases: [(Vec<u8>, u32); 3] = [
        (vec![0_u8; 8], 16_000),
        (vec![0xFF, 0x7F, 0x00, 0x80, 0x12, 0x34, 0x56, 0x78], 8_000),
        (vec![9, 8, 7, 6, 5, 4, 3, 2, 1, 0, 1, 2], 44_100),
    ];
    for (pcm, rate) in cases {
        let wav = pcm16_to_wav_bytes(&pcm, rate);
        assert_eq!(wav.len(), WAV_HEADER_BYTES + pcm.len());
        assert_eq!(
            hex(&wav),
            python_wave_hex(&pcm, rate),
            "PCM len {} at {rate} Hz drifted from Python `wave`",
            pcm.len()
        );
        // Byte 24..28 is nSamplesPerSec, little-endian.
        assert_eq!(&wav[24..28], &rate.to_le_bytes(), "sample rate field");
        assert_eq!(
            &wav[WAV_HEADER_BYTES..],
            pcm.as_slice(),
            "payload must pass through"
        );
    }
}

// --- base64 ------------------------------------------------------------------

#[test]
fn base64_goldens_match_rfc4648_vectors() {
    assert_eq!(base64_encode(b""), "");
    assert_eq!(base64_encode(b"f"), "Zg==");
    assert_eq!(base64_encode(b"fo"), "Zm8=");
    assert_eq!(base64_encode(b"foo"), "Zm9v");
    assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
    assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
    assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
}

#[test]
fn base64_matches_python_beyond_the_57_byte_mark_without_any_line_break() {
    // 100 bytes = 34 output groups (136 chars): past the 76-character MIME
    // line length where a chunking encoder would split, and past 57 input
    // bytes (19 groups) where padding-sensitive encoders start to differ.
    let payload: Vec<u8> = (0u8..100).collect();
    assert_eq!(payload.len(), 100);
    let encoded = base64_encode(&payload);

    assert_eq!(
        encoded,
        python_base64(&payload),
        "base64_encode drifted from Python `base64.b64encode` for a 100-byte payload"
    );
    assert_eq!(
        encoded.len(),
        4 * payload.len().div_ceil(3),
        "the output length must be exactly 4 * ceil(n / 3)"
    );
    assert!(
        encoded.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || character == '+'
                || character == '/'
                || character == '='
        }),
        "the standard alphabet (with '=' padding) only — no whitespace, no wrapping: {encoded:?}"
    );
    assert!(
        !encoded.contains('\r') && !encoded.contains('\n'),
        "no line breaks ever"
    );
    assert!(
        encoded.ends_with('='),
        "a 100-byte payload has a partial tail group, so it must end in padding"
    );
}

#[test]
fn base64_of_the_generated_wav_is_python_byte_identical() {
    // Ties both oracles together: the chat path base64-encodes the very WAV
    // `wave` would have produced.
    let pcm: Vec<u8> = (0u8..64).collect();
    let wav = pcm16_to_wav_bytes(&pcm, PCM_SAMPLE_RATE_HZ);
    assert_eq!(
        base64_encode(&wav),
        python_base64(&wav),
        "WAV → base64 drifted from Python for a 108-byte container"
    );
}
