//! Phase 3 — secret hygiene contract (A3 §3/§9, A6 E7): `Debug` and `Display`
//! of every secret-bearing type is redacted by construction, and parse errors
//! never echo document content.

use wl_domain::{ConfigDocument, ParsedConfig, SecretEnvelope, SecretString, StoredEnvelope};

const PLAINTEXT: &str = "hunter2-plaintext-key-material";
const DPAPI_RAW: &str = "dpapi:QUJDREVGR0hJSktMTU5PUA==";
const BASE64_RAW: &str = "base64:c2VjcmV0LXBheWxvYWQtdmFsdWU=";
const UNKNOWN_RAW: &str = "totally-unknown-envelope-format";

#[test]
fn secret_string_debug_and_display_are_redacted() {
    let secret = SecretString::new(PLAINTEXT);
    let debugged = format!("{secret:?}");
    let displayed = format!("{secret}");
    assert_eq!(debugged, "<redacted>");
    assert_eq!(displayed, "<redacted>");
    assert!(!debugged.contains(PLAINTEXT) && !displayed.contains(PLAINTEXT));
    // The plaintext is readable only through the explicit trust boundary.
    assert_eq!(secret.expose(), PLAINTEXT);
    assert_eq!(secret.len(), PLAINTEXT.len());
}

#[test]
fn secret_envelope_debug_and_display_are_redacted_for_every_kind() {
    for raw in [DPAPI_RAW, BASE64_RAW, UNKNOWN_RAW] {
        let envelope = SecretEnvelope::new(raw.to_owned());
        let displayed = format!("{envelope}");
        let debugged = format!("{envelope:?}");
        assert_eq!(displayed, debugged, "Debug must render the same as Display");
        // Only kind + length — never the stored payload bytes.
        assert!(
            displayed.contains(":[REDACTED len="),
            "unexpected rendering: {displayed}"
        );
        assert!(!displayed.contains(raw), "raw envelope leaked: {displayed}");
        if let Some(payload) = raw.split_once(':').map(|(_, rest)| rest) {
            if !payload.is_empty() {
                assert!(!displayed.contains(payload), "payload leaked: {displayed}");
                assert!(!debugged.contains(payload), "payload leaked: {debugged}");
            }
        }
    }
    // Length reporting contract: payload length for classified envelopes,
    // whole length for unknown formats — never the payload itself.
    let dpapi = SecretEnvelope::new(DPAPI_RAW.to_owned());
    let payload_len = dpapi.payload().expect("classified").len();
    assert_eq!(
        format!("{dpapi}"),
        format!("dpapi:[REDACTED len={payload_len}]")
    );
    assert_eq!(dpapi.kind().as_str(), "dpapi");
    let unknown = SecretEnvelope::new(UNKNOWN_RAW.to_owned());
    assert_eq!(
        format!("{unknown}"),
        format!("unknown:[REDACTED len={}]", UNKNOWN_RAW.len())
    );
}

#[test]
fn stored_envelope_debug_is_redacted() {
    let present = StoredEnvelope::Present(SecretEnvelope::new(DPAPI_RAW.to_owned()));
    let rendered = format!("{present:?}");
    assert!(rendered.starts_with("Present("));
    assert!(rendered.ends_with(')'));
    assert!(
        !rendered.contains(DPAPI_RAW),
        "StoredEnvelope Debug leaked: {rendered}"
    );
    assert!(
        !rendered.contains("QUJDREVGR0"),
        "payload leaked: {rendered}"
    );

    assert_eq!(format!("{:?}", StoredEnvelope::Absent), "Absent");
    assert_eq!(format!("{:?}", StoredEnvelope::InvalidType), "InvalidType");
}

#[test]
fn config_document_debug_prints_keys_only() {
    let input = format!(
        "{{\"api_key\": \"{PLAINTEXT}\", \"api_keys_protected\": {{\"custom\": \"{DPAPI_RAW}\"}}, \
         \"unknown_secret_holder\": \"{BASE64_RAW}\", \"provider\": \"custom\"}}"
    );
    let document = match ConfigDocument::parse_json(&input).expect("parses") {
        ParsedConfig::Object(document) => document,
        ParsedConfig::NonObject => panic!("expected object"),
    };
    let rendered = format!("{document:?}");
    assert!(
        rendered.contains("keys"),
        "Debug must be a keys-only struct: {rendered}"
    );
    assert!(
        rendered.contains("provider"),
        "key names are safe to print: {rendered}"
    );
    for secret_fragment in [PLAINTEXT, "QUJDREVGR0", "c2VjcmV0LXBheWxvYWQ"] {
        assert!(
            !rendered.contains(secret_fragment),
            "ConfigDocument Debug leaked `{secret_fragment}`: {rendered}"
        );
    }
}

#[test]
fn redacted_json_never_emits_payloads_and_stays_parseable() {
    // The unknown-key case matters: an envelope-prefixed value under an
    // arbitrary key must be redacted too (dump is payload-free everywhere).
    let input = format!(
        "{{\"api_key\": \"{PLAINTEXT}\", \"api_keys_protected\": {{\"custom\": \"{DPAPI_RAW}\"}}, \
         \"api_key_protected\": \"{BASE64_RAW}\", \
         \"unknown_secret_holder\": \"base64:cGF5bG9hZC1ieXRlcw==\", \
         \"plain_note\": \"normal value\"}}"
    );
    let document = match ConfigDocument::parse_json(&input).expect("parses") {
        ParsedConfig::Object(document) => document,
        ParsedConfig::NonObject => panic!("expected object"),
    };
    let dumped = document
        .redacted_json()
        .expect("serialization must succeed");

    for secret_fragment in [
        PLAINTEXT,
        "QUJDREVGR0hJSktMTU5PUA",
        "c2VjcmV0LXBheWxvYWQtdmFsdWU",
        "cGF5bG9hZC1ieXRlcw",
    ] {
        assert!(
            !dumped.contains(secret_fragment),
            "redacted dump leaked `{secret_fragment}`"
        );
    }
    assert!(
        dumped.contains("[REDACTED"),
        "redaction markers must be present: {dumped}"
    );
    assert!(
        dumped.contains("normal value"),
        "non-secret values must pass through"
    );

    // The dump must itself be a parseable document (CLI `dump` contract).
    match ConfigDocument::parse_json(&dumped).expect("redacted dump must parse") {
        ParsedConfig::Object(redacted) => {
            assert_eq!(redacted.get("plain_note"), document.get("plain_note"));
        }
        ParsedConfig::NonObject => panic!("redacted dump must stay an object"),
    }
}

#[test]
fn parse_errors_do_not_echo_document_content() {
    let input = format!("{{\"api_key\": \"{PLAINTEXT}\" broken");
    let error = match ConfigDocument::parse_json(&input) {
        Err(error) => error,
        Ok(_) => panic!("malformed input must fail"),
    };
    let rendered = format!("{error} {}", error.message());
    assert!(
        !rendered.contains(PLAINTEXT),
        "parse error echoed document content: {rendered}"
    );
}
