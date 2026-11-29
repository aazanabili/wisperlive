//! A6 §6.4 — response-shape parsing, the stage-2 payload, and the F-2 Gemini
//! consent gate (Tier 3, QA-owned).
//!
//! QA-owned test-only file: no production edit, no governance edit, no
//! dependency manifest edit, NO socket, NO process spawn, and no `.env*`
//! read. Every subject is a pure domain function: `completion_text`,
//! `post_process_payload`, `routes_to_gemini`, `require_gemini_route`.
//!
//! Why Tier 3: `require_gemini_route` is the fail-closed consent boundary
//! that must run BEFORE any Gemini-bound request (SecOps F-2), and
//! `completion_text` is the untrusted-body decoder that must never stringify
//! a provider payload back into a transcript.

use serde_json::json;
use wl_domain::gemini_gate::{
    require_gemini_route, routes_to_gemini, ConsentRequired, CONSENT_MESSAGE, GEMINI_HOSTS,
    GEMINI_PROVIDER_ID,
};
use wl_domain::response::{completion_text, ResponseShapeError};
use wl_domain::wire::{post_process_payload, post_process_prompt};

// --- completion_text ---------------------------------------------------------

#[test]
fn completion_text_trims_a_plain_string_content() {
    assert_eq!(
        completion_text(&json!({"choices": [{"message": {"content": "  hello \n"}}]})),
        Ok("hello".to_owned())
    );
    // A `None`-like absence of target language is irrelevant here: the body
    // alone decides the outcome.
    assert_eq!(
        completion_text(&json!({"choices": [{"message": {"content": "line one"}}]})),
        Ok("line one".to_owned())
    );
}

#[test]
fn completion_text_joins_array_parts_and_skips_foreign_entries() {
    let payload = json!({
        "choices": [{"message": {"content": [
            {"type": "text", "text": "alpha "},
            {"type": "text", "text": " beta"},
            {"text": "gamma"},
            {"type": "refusal", "refusal": "nope"},   // no `text` key
            {"text": 42},                              // non-string text
            "a bare string part",                      // not an object
            7,                                         // not an object
            {"type": "text", "text": "delta"},
        ]}}]
    });
    assert_eq!(
        completion_text(&payload),
        Ok("alpha  betagammadelta".to_owned()),
        "only the string `text` parts join, in order, then the join is trimmed"
    );
}

#[test]
fn completion_text_reports_empty_for_blank_content() {
    for payload in [
        json!({"choices": [{"message": {"content": ""}}]}),
        json!({"choices": [{"message": {"content": "   \n\t  "}}]}),
        json!({"choices": [{"message": {"content": []}}]}),
        json!({"choices": [{"message": {"content": [{"type": "refusal"}]}}]}),
        json!({"choices": [{"message": {"content": [{"text": "  "} ]}}]}),
    ] {
        assert_eq!(
            completion_text(&payload),
            Err(ResponseShapeError::Empty),
            "blank usable-shape content is Empty, not Unexpected: {payload}"
        );
    }
}

#[test]
fn completion_text_fails_closed_on_any_foreign_shape() {
    for payload in [
        json!({}),                                            // no choices
        json!({"choices": []}),                               // empty array
        json!({"choices": ["not an object"]}),                // non-object choice
        json!({"choices": [{"message": "not an object"}]}),   // non-object message
        json!({"choices": [{"message": {}}]}),                // no content
        json!({"choices": [{"other": 1}]}),                   // no message
        json!({"choices": [{"message": {"content": 42}}]}),   // scalar content
        json!({"choices": [{"message": {"content": null}}]}), // null content
        json!("a bare string"),                               // not an object
    ] {
        assert_eq!(
            completion_text(&payload),
            Err(ResponseShapeError::Unexpected),
            "a foreign body must be Unexpected — never stringified: {payload}"
        );
    }
}

// --- post_process_payload ----------------------------------------------------

#[test]
fn post_process_payload_shape_and_prompt_are_verbatim() {
    let raw = "قال المتحدث: {raw_text} 4.5%";
    let payload = post_process_payload("cleanup-model", raw, Some("Arabic"));

    let object = payload
        .as_object()
        .expect("stage-2 payload must be an object");
    assert_eq!(
        object.keys().map(String::as_str).collect::<Vec<&str>>(),
        ["model", "messages"],
        "top-level key order must match Python's inline dict exactly"
    );
    assert_eq!(payload["model"], "cleanup-model");

    let messages = payload["messages"]
        .as_array()
        .expect("messages must be an array");
    assert_eq!(messages.len(), 1, "exactly ONE user message");
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(
        messages[0]["content"],
        json!(post_process_prompt(raw, Some("Arabic"))),
        "the content must be `post_process_prompt` VERBATIM — no reformatting, \
         no placeholder re-scan of the substituted raw text"
    );
    // The raw transcript is substituted, so it IS present in the prompt — the
    // payload must never leak it anywhere OTHER than the message content.
    assert_eq!(
        payload["model"].as_str(),
        Some("cleanup-model"),
        "the model never carries prompt text"
    );
}

#[test]
fn post_process_payload_without_a_target_language_keeps_the_original_language() {
    let payload = post_process_payload("m", "raw text", None);
    assert_eq!(
        payload["messages"][0]["content"],
        json!(post_process_prompt("raw text", None)),
        "the None target resolves through `translation_instruction` on both sides"
    );
}

// --- routes_to_gemini (F-2 host matrix) --------------------------------------

#[test]
fn gemini_host_constants_are_the_registry_values() {
    assert_eq!(GEMINI_PROVIDER_ID, "google-gemini");
    assert_eq!(GEMINI_HOSTS, ["generativelanguage.googleapis.com"]);
}

#[test]
fn routes_to_gemini_matches_the_preset_id_and_its_display_label() {
    assert!(routes_to_gemini("google-gemini", "https://example.invalid"));
    assert!(
        routes_to_gemini("Google Gemini", "https://example.invalid"),
        "the registry DISPLAY LABEL resolves to the same preset id"
    );
    assert!(
        routes_to_gemini("  google-gemini  ", ""),
        "ids are trimmed before the comparison"
    );
    assert!(
        !routes_to_gemini("google-gemini-offline", "https://example.invalid"),
        "an unknown string must NEVER resolve to a preset (Python `or` semantics)"
    );
}

#[test]
fn routes_to_gemini_matches_the_host_with_everything_else_stripped() {
    for base_url in [
        "https://generativelanguage.googleapis.com",
        "https://generativelanguage.googleapis.com/",
        "https://generativelanguage.googleapis.com/v1beta/openai",
        "https://sub.generativelanguage.googleapis.com/v1",
        "https://a.b.generativelanguage.googleapis.com/v1",
        "HTTPS://Generativelanguage.GoogleAPIs.com/v1",
        "https://generativelanguage.googleapis.com:443/v1",
        "https://user:pass@generativelanguage.googleapis.com/v1",
        "https://generativelanguage.googleapis.com/v1?key=secret-value#frag",
        "  https://generativelanguage.googleapis.com/v1  ",
    ] {
        assert!(
            routes_to_gemini("custom", base_url),
            "a Gemini host must be detected for {base_url:?} (scheme, port, \
             userinfo, path, query, and fragment are all stripped)"
        );
    }
}

#[test]
fn routes_to_gemini_rejects_every_non_gemini_destination() {
    for base_url in [
        "https://api.openai.com/v1",
        "https://notgenerativelanguage.googleapis.com/v1",
        "https://evil.com/generativelanguage.googleapis.com",
        "https://evil.com/?x=generativelanguage.googleapis.com",
        "https://generativelanguage.googleapis.com.evil.com/v1",
        // No scheme at all: the transport's WHATWG parser REFUSES a
        // scheme-less URL (`RelativeUrlWithoutBase`), so `host_of` yields ""
        // and this spelling must NEVER be treated as Gemini-bound traffic —
        // the gate sees exactly what the transport would dial (nothing).
        "generativelanguage.googleapis.com",
        "",
        "   ",
    ] {
        assert!(
            !routes_to_gemini("custom", base_url),
            "host {base_url:?} must NOT be treated as Gemini-bound traffic"
        );
    }
    assert!(
        !routes_to_gemini("", ""),
        "empty inputs fail open-safe to false"
    );
    assert!(
        !routes_to_gemini("openai", "https://api.openai.com/v1"),
        "a non-Gemini preset on its own host passes"
    );
}

// --- require_gemini_route (fail-closed) --------------------------------------

#[test]
fn require_gemini_route_fails_closed_without_consent() {
    for (provider_id, base_url) in [
        (
            "google-gemini",
            "https://generativelanguage.googleapis.com/v1beta/openai",
        ),
        ("Google Gemini", "https://anywhere.example"),
        ("custom", "https://generativelanguage.googleapis.com/v1"),
        ("custom", "https://eu.generativelanguage.googleapis.com/v1"),
    ] {
        assert_eq!(
            require_gemini_route(provider_id, base_url, false),
            Err(ConsentRequired),
            "a Gemini-bound route with consent OFF must fail closed before \
             any request: ({provider_id}, {base_url})"
        );
    }
}

#[test]
fn require_gemini_route_lets_non_gemini_traffic_and_consented_traffic_through() {
    // Consent ON (the M20 literal-true OR) → the route is legal.
    assert!(require_gemini_route(
        "google-gemini",
        "https://generativelanguage.googleapis.com/v1",
        true
    )
    .is_ok());
    // Consent OFF but the destination is NOT Gemini → untouched (the gate
    // must not block OpenAI, Groq, Ollama, or a hand-edited Custom URL).
    for (provider_id, base_url) in [
        ("openai", "https://api.openai.com/v1"),
        ("groq", "https://api.groq.com/openai/v1"),
        ("ollama-local", "http://localhost:11434/v1"),
        ("custom", "https://my-own-proxy.example/v1"),
    ] {
        assert!(
            require_gemini_route(provider_id, base_url, false).is_ok(),
            "a non-Gemini route must pass with consent OFF: {provider_id} {base_url}"
        );
    }
}

#[test]
fn consent_required_carries_no_url_host_or_key_material() {
    let error = require_gemini_route(
        "custom",
        "https://user:super-secret@generativelanguage.googleapis.com/v1?key=sk-live-123",
        false,
    )
    .expect_err("must fail closed");
    let rendered = format!("{error:?} {error} {CONSENT_MESSAGE}");
    for forbidden in [
        "generativelanguage",
        "super-secret",
        "sk-live-123",
        "https://",
        "googleapis",
    ] {
        assert!(
            !rendered.contains(forbidden),
            "D11: the consent error must carry no URL/key/host material, \
             found {forbidden:?} in {rendered:?}"
        );
    }
    assert_eq!(
        error.to_string(),
        CONSENT_MESSAGE,
        "the copy is the ONE constant the gate owns"
    );
}
