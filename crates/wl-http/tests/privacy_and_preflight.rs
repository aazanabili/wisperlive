//! Phase 9 — `wl-http` privacy & pre-flight rejection contract
//! (plan rust-rewrite-phase9-http; Tier 3 verification, `qa-test-assurance`).
//!
//! HARD BOUND: this suite opens NO socket and performs NO live network I/O.
//! Every assertion is decided BEFORE a `reqwest::Client` can exist: [`endpoint`]
//! refuses the URL first, so [`fetch_models`] / [`post_completion`] return
//! their already-classified verdict without touching DNS, connect, or TLS.
//! The watchdog proves the "no hang" half: a call that ever reached the
//! transport would be bounded by `MODELS_TIMEOUT` (15 s) / `GENERATION_TIMEOUT`
//! (120 s), so anything slower than [`WATCHDOG`] fails the suite instead of
//! hanging CI.

use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use serde_json::json;
use wl_http::{
    endpoint, fetch_models, post_completion, safe_url_for_log, AttemptFailure, ProviderError,
};

/// Wall-clock budget for one pre-flight rejection. Well under the transport's
/// own 15 s deadline, so a returned verdict inside this budget can only have
/// been produced with zero I/O.
const WATCHDOG: Duration = Duration::from_secs(5);

/// Credential-shaped substrings that ride in the sample base URLs and must
/// never survive into anything a caller can log.
const SECRETS: [&str; 6] = [
    "alice",
    "hunter2",
    "user",
    "passwd",
    "sk-live-secret",
    "top-secret",
];

/// The keyless provider contract (D2): an EMPTY key is legal input, so it must
/// behave exactly like an absent key everywhere — including `Debug`.
const EMPTY_KEY: &str = "";

/// A sentinel NON-empty key: proves no key material of ANY kind can enter a
/// `Debug` string, which an empty key alone cannot demonstrate (the empty
/// string is a substring of everything, so it cannot be searched for directly).
const SENTINEL_KEY: &str = "sk-qa-sentinel-key-9f3-do-not-log";

/// Base URLs [`endpoint`] must refuse — one reason per entry: empty, blank,
/// scheme-less, non-http(s) scheme, file/javascript scheme, userinfo, query,
/// fragment, and an authority-less `https://`.
const INVALID_BASES: [&str; 12] = [
    "",
    "   ",
    "not-a-url",
    "provider.example/v1",
    "ftp://provider.example/v1",
    "file:///etc/passwd",
    "javascript:alert(1)",
    "https://user:passwd@provider.example/v1",
    "https://provider.example/v1?api_key=sk-live-secret",
    "https://provider.example/v1#top-secret",
    "https://",
    "https://?api_key=sk-live-secret",
];

/// Run `call` on a worker thread and fail the test if it does not return
/// within [`WATCHDOG`]. A hung caller (a hidden DNS/connect attempt) is a
/// FAILED test, never a stuck CI job.
fn call_within<T, F>(label: &str, call: F) -> T
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let (sender, receiver) = mpsc::channel();
    let worker = thread::spawn(move || {
        let _ = sender.send(call());
    });
    let value = match receiver.recv_timeout(WATCHDOG) {
        Ok(value) => value,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            panic!("{label} did not return within {WATCHDOG:?} — it hung instead of failing fast")
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            panic!("{label} panicked on the worker thread instead of returning a verdict")
        }
    };
    let _ = worker.join();
    value
}

#[test]
fn safe_url_for_log_strips_userinfo_query_and_fragment() {
    let cases: [(&str, &str); 7] = [
        (
            "https://alice:hunter2@api.openai.com/v1?api_key=sk-live-secret#top-secret",
            "https://api.openai.com/v1",
        ),
        (
            "http://user:passwd@localhost:8080/v1/models?token=sk-live-secret#top-secret",
            "http://localhost:8080/v1/models",
        ),
        (
            "https://provider.example/v1/chat/completions?api_key=sk-live-secret",
            "https://provider.example/v1/chat/completions",
        ),
        (
            "https://provider.example/v1/chat/completions#top-secret",
            "https://provider.example/v1/chat/completions",
        ),
        (
            "https://user:passwd@provider.example",
            "https://provider.example",
        ),
        (
            "http://user:passwd@provider.example:9443/v1?api_key=sk-live-secret#top-secret",
            "http://provider.example:9443/v1",
        ),
        (
            "https://provider.example/v1/models?api_key=sk-live-secret",
            "https://provider.example/v1/models",
        ),
    ];
    for (input, expected) in cases {
        let logged = safe_url_for_log(input);
        assert_eq!(
            logged.as_str(),
            expected,
            "safe_url_for_log({input:?}) produced {logged:?}"
        );
        // The three components H3 forbids in a log line.
        assert!(!logged.contains('@'), "userinfo survived: {logged}");
        assert!(!logged.contains('?'), "query survived: {logged}");
        assert!(!logged.contains('#'), "fragment survived: {logged}");
        for secret in SECRETS {
            assert!(
                !logged.contains(secret),
                "credential {secret:?} leaked into the log URL: {logged}"
            );
        }
    }
}

#[test]
fn safe_url_for_log_fails_closed_when_the_url_cannot_be_parsed() {
    for input in [
        "",
        "   ",
        "not-a-url",
        "provider.example/v1",
        "://provider.example/v1",
    ] {
        assert_eq!(
            safe_url_for_log(input),
            "<redacted url>",
            "unparseable input {input:?} must fail closed, never echo back"
        );
    }
}

#[test]
fn endpoint_refuses_every_invalid_base_url_and_accepts_a_valid_one() {
    for base in INVALID_BASES {
        assert!(
            endpoint(base, "/models").is_none(),
            "endpoint must refuse {base:?} before any client is built"
        );
        assert!(
            endpoint(base, "/chat/completions").is_none(),
            "endpoint must refuse {base:?} before any client is built"
        );
    }
    // Positive control: the refusals above are discriminating, not blanket.
    assert_eq!(
        endpoint("https://api.openai.com/v1", "/models").as_deref(),
        Some("https://api.openai.com/v1/models")
    );
    assert_eq!(
        endpoint("https://api.openai.com/v1/", "/chat/completions").as_deref(),
        Some("https://api.openai.com/v1/chat/completions")
    );
}

#[test]
fn fetch_models_returns_a_pre_flight_error_on_invalid_url_without_hanging() {
    for base in INVALID_BASES {
        let outcome = call_within("fetch_models", || fetch_models(base, Some(EMPTY_KEY)));
        assert!(
            matches!(
                outcome,
                Err(AttemptFailure::Definitive(ProviderError::InvalidBaseUrl))
            ),
            "fetch_models({base:?}) = {outcome:?}, expected a pre-flight InvalidBaseUrl verdict"
        );
    }
}

#[test]
fn post_completion_returns_a_pre_flight_error_on_invalid_url_without_hanging() {
    for base in INVALID_BASES {
        let outcome = call_within("post_completion", || {
            let payload = json!({"model": "wl-qa", "messages": []});
            post_completion(base, Some(EMPTY_KEY), &payload)
        });
        assert!(
            matches!(
                outcome,
                Err(AttemptFailure::Definitive(ProviderError::InvalidBaseUrl))
            ),
            "post_completion({base:?}) = {outcome:?}, expected a pre-flight InvalidBaseUrl verdict"
        );
    }
}

#[test]
fn empty_key_never_appears_in_any_reachable_debug_string() {
    // (a) An EMPTY key contributes NOTHING: every reachable Debug string is
    // byte-identical to the same call made with NO key at all (D2 keyless
    // providers are legal, so the key must be absent from the value entirely).
    for base in INVALID_BASES {
        assert_eq!(
            format!("{:?}", fetch_models(base, Some(EMPTY_KEY)).unwrap_err()),
            format!("{:?}", fetch_models(base, None).unwrap_err()),
            "fetch_models Debug changed when an EMPTY key was supplied ({base:?})"
        );
        assert_eq!(
            format!(
                "{:?}",
                post_completion(base, Some(EMPTY_KEY), &test_payload()).unwrap_err()
            ),
            format!(
                "{:?}",
                post_completion(base, None, &test_payload()).unwrap_err()
            ),
            "post_completion Debug changed when an EMPTY key was supplied ({base:?})"
        );
        assert_eq!(
            format!("{:?}", fetch_models(base, Some(SENTINEL_KEY)).unwrap_err()),
            format!("{:?}", fetch_models(base, None).unwrap_err()),
            "key material leaked into fetch_models Debug ({base:?})"
        );
        assert_eq!(
            format!(
                "{:?}",
                post_completion(base, Some(SENTINEL_KEY), &test_payload()).unwrap_err()
            ),
            format!(
                "{:?}",
                post_completion(base, None, &test_payload()).unwrap_err()
            ),
            "key material leaked into post_completion Debug ({base:?})"
        );
    }

    // (b) Sweep EVERY Debug string this crate lets a caller reach: both entry
    // points, the URL validator, and every AttemptFailure/ProviderError pair.
    let mut reachable: Vec<String> = Vec::new();
    for base in INVALID_BASES {
        reachable.push(format!(
            "{:?}",
            fetch_models(base, Some(EMPTY_KEY)).unwrap_err()
        ));
        reachable.push(format!(
            "{:?}",
            post_completion(base, Some(EMPTY_KEY), &test_payload()).unwrap_err()
        ));
        reachable.push(format!("{:?}", fetch_models(base, Some(SENTINEL_KEY))));
        reachable.push(format!("{:?}", endpoint(base, "/models")));
    }
    let verdicts = [
        ProviderError::InvalidBaseUrl,
        ProviderError::InvalidRequest,
        ProviderError::Timeout,
        ProviderError::Unreachable,
        ProviderError::HttpStatus(401),
        ProviderError::HttpStatus(429),
        ProviderError::HttpStatus(503),
        ProviderError::NonJsonBody,
        ProviderError::ResponseTooLarge,
        ProviderError::UnexpectedShape,
    ];
    for verdict in verdicts {
        reachable.push(format!("{:?}", AttemptFailure::Transport(verdict)));
        reachable.push(format!("{:?}", AttemptFailure::Definitive(verdict)));
    }
    // The sweep must really sweep: 12 bases x 4 + 10 verdicts x 2.
    assert_eq!(
        reachable.len(),
        4 * INVALID_BASES.len() + 2 * verdicts.len()
    );

    for debugged in &reachable {
        assert!(
            !debugged.contains("Bearer"),
            "the Authorization header rendered into a Debug string: {debugged}"
        );
        assert!(
            !debugged.contains("Authorization"),
            "an Authorization header name rendered into a Debug string: {debugged}"
        );
        // The empty key as Rust would render it (`""` or `Some("")`).
        assert!(
            !debugged.contains("\"\""),
            "the empty credential literal leaked into a Debug string: {debugged}"
        );
        // The sentinel proves NO key material — of any length — can appear.
        assert!(
            !debugged.contains(SENTINEL_KEY),
            "sentinel key material leaked into a Debug string: {debugged}"
        );
        for secret in SECRETS {
            assert!(
                !debugged.contains(secret),
                "credential {secret:?} leaked into a Debug string: {debugged}"
            );
        }
    }
}

/// A minimal billable payload; every `post_completion` call in this suite
/// fails BEFORE the payload is serialized, so no body can leave the process.
fn test_payload() -> serde_json::Value {
    json!({"model": "wl-qa", "messages": []})
}
