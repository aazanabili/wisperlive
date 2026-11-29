//! Phase 3 — `wl-protector` envelope contract (A3 §7, A6 E1/E2/E5):
//!
//! * live Windows DPAPI protect → unprotect round-trip (this host IS Windows);
//! * `base64:` reads on every platform incl. Python's padding leniency;
//! * typed fail-closed errors for unknown prefixes, invalid encodings,
//!   non-UTF-8 payloads, and garbage DPAPI blobs — never a panic, never a
//!   silent `""`;
//! * redacted `Debug`/`Display` on real protected envelopes.

use wl_app::{SecretProtectorPort, UnprotectError};
#[cfg(windows)]
use wl_domain::SecretString;
use wl_domain::{EnvelopeKind, SecretEnvelope};
use wl_protector::PlatformProtector;

/// `base64("hello-world")` with standard padding and the unpadded variant
/// Python's `binascii` decoder accepts (A3 §7.1).
const HELLO_PADDED: &str = "base64:aGVsbG8td29ybGQ=";
const HELLO_UNPADDED: &str = "base64:aGVsbG8td29ybGQ";

#[test]
fn base64_envelope_reads_on_every_platform_with_python_padding_leniency() {
    let protector = PlatformProtector;
    for raw in [HELLO_PADDED, HELLO_UNPADDED] {
        let envelope = SecretEnvelope::new(raw.to_owned());
        let plaintext = protector
            .unprotect(&envelope)
            .unwrap_or_else(|error| panic!("{raw} must decrypt: {error}"));
        assert_eq!(
            plaintext.expose(),
            "hello-world",
            "round-trip mismatch for {raw}"
        );
    }
    // Byte-exact UTF-8 parity: Python decodes bytes as UTF-8 after b64decode.
    let unicode = SecretEnvelope::new(format!(
        "base64:{}",
        encode_base64("ключ-без-паддинга".as_bytes())
    ));
    assert_eq!(
        protector
            .unprotect(&unicode)
            .expect("utf-8 payload")
            .expose(),
        "ключ-без-паддинга"
    );
}

#[test]
fn invalid_encodings_and_leftover_chars_are_typed_errors() {
    let protector = PlatformProtector;
    // NOTE: `AB=C` is intentionally NOT here — Python's decoder treats a
    // trailing `=` as payload termination, so partial padding is accepted.
    for raw in [
        "base64:!!!not-base64!!!",
        "base64:Q",
        "dpapi:***",
        "base64:AB G",
    ] {
        let envelope = SecretEnvelope::new(raw.to_owned());
        let error = match protector.unprotect(&envelope) {
            Err(error) => error,
            Ok(_) => panic!("{raw} must be rejected"),
        };
        assert_eq!(
            error,
            UnprotectError::InvalidEncoding,
            "one leftover base64 char or a non-alphabet byte is an invalid encoding: {raw}"
        );
    }
}

#[test]
fn unknown_envelope_prefixes_are_unsupported_not_decrypted() {
    let protector = PlatformProtector;
    for raw in [
        "totally-unknown-format:abc",
        "plaintext-key",
        "",
        "DPAPI:uppercase-is-unknown",
    ] {
        let envelope = SecretEnvelope::new(raw.to_owned());
        let error = match protector.unprotect(&envelope) {
            Err(error) => error,
            Ok(_) => panic!("{raw:?} must be rejected"),
        };
        assert_eq!(error, UnprotectError::UnsupportedEnvelope, "for {raw:?}");
        assert_eq!(envelope.kind(), EnvelopeKind::Unknown, "for {raw:?}");
    }
}

#[test]
fn non_utf8_base64_payload_fails_closed_as_decrypt_failed() {
    // base64([0xff, 0xfe]) — valid encoding, invalid UTF-8 (Python parity:
    // `b64decode(validate=True)` succeeds, `.decode("utf-8")` raises).
    let envelope = SecretEnvelope::new("base64://8=".to_owned());
    let error = PlatformProtector
        .unprotect(&envelope)
        .expect_err("non-UTF-8 must never yield a plaintext");
    assert_eq!(error, UnprotectError::DecryptFailed);
}

#[test]
fn garbage_dpapi_payload_is_decrypt_failed_and_never_panics() {
    // Valid base64, meaningless DPAPI blob: CryptUnprotectData must fail
    // closed with a typed error on Windows (and on non-Windows builds the
    // `dpapi:` path returns the same typed failure — A3 §7.1).
    let envelope = SecretEnvelope::new("dpapi:AAAA".to_owned());
    let error = PlatformProtector
        .unprotect(&envelope)
        .expect_err("garbage DPAPI blob must fail closed");
    assert_eq!(error, UnprotectError::DecryptFailed);
}

#[cfg(windows)]
#[test]
fn live_dpapi_protect_unprotect_round_trip_and_redacted_display() {
    let protector = PlatformProtector;
    const PLAINTEXT: &str = "live-secret-round-trip-42";

    let envelope = protector
        .protect(&SecretString::new(PLAINTEXT))
        .expect("DPAPI protect must succeed on an interactive Windows session");

    // A6 E5: on Windows the ONLY success shape is a `dpapi:` envelope —
    // there is no base64/plaintext downgrade path.
    assert_eq!(
        envelope.kind(),
        EnvelopeKind::Dpapi,
        "Windows protect must never downgrade"
    );
    assert!(
        envelope.raw().starts_with("dpapi:"),
        "raw must be a dpapi: envelope"
    );
    let payload = envelope.payload().expect("classified");
    assert!(!payload.is_empty(), "the DPAPI blob must not be empty");
    assert!(
        payload
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'='),
        "the blob must be base64"
    );

    // Redaction of the REAL envelope: kind + length only.
    let displayed = format!("{envelope}");
    let debugged = format!("{envelope:?}");
    assert_eq!(displayed, format!("dpapi:[REDACTED len={}]", payload.len()));
    assert_eq!(debugged, displayed);
    assert!(!displayed.contains(PLAINTEXT) && !debugged.contains(PLAINTEXT));
    assert!(
        !debugged.contains(payload),
        "Debug leaked the DPAPI payload"
    );

    // The actual round-trip (user-scope DPAPI, flags 0, null entropy).
    let decrypted = protector
        .unprotect(&envelope)
        .expect("live DPAPI unprotect must succeed for the same user");
    assert_eq!(decrypted.expose(), PLAINTEXT);
    let displayed_secret = format!("{decrypted:?}");
    assert_eq!(
        displayed_secret, "<redacted>",
        "plaintext Debug must stay redacted"
    );
}

#[cfg(windows)]
#[test]
fn live_dpapi_binds_context_failures_typed_for_foreign_blobs() {
    // A fresh protect → immediate unprotect must succeed; a blob that is NOT
    // DPAPI output (random bytes, base64-encoded) must fail typed, proving
    // the FFI layer never treats arbitrary input as plaintext.
    let protector = PlatformProtector;
    let foreign = SecretEnvelope::new(format!("dpapi:{}", encode_base64(&[7u8; 32])));
    assert!(matches!(
        protector.unprotect(&foreign),
        Err(UnprotectError::DecryptFailed)
    ));

    let envelope = protector
        .protect(&SecretString::new("second-secret"))
        .expect("protect");
    let again = protector.unprotect(&envelope).expect("unprotect");
    assert_eq!(again.expose(), "second-secret");
}

/// Minimal standard base64 (test-side helper only; production has its own
/// private implementation behind the same contract).
fn encode_base64(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let first = u32::from(chunk[0]);
        let second = chunk.get(1).map_or(0, |byte| u32::from(*byte));
        let third = chunk.get(2).map_or(0, |byte| u32::from(*byte));
        let group = (first << 16) | (second << 8) | third;
        output.push(char::from(ALPHABET[((group >> 18) as usize) & 0x3F]));
        output.push(char::from(ALPHABET[((group >> 12) as usize) & 0x3F]));
        output.push(if chunk.len() > 1 {
            char::from(ALPHABET[((group >> 6) as usize) & 0x3F])
        } else {
            '='
        });
        output.push(if chunk.len() > 2 {
            char::from(ALPHABET[(group as usize) & 0x3F])
        } else {
            '='
        });
    }
    output
}
