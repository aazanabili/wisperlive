//! Unified Gemini consent gate — the ONE U2/F-2 rule for Gemini-bound
//! traffic (Python `gemini_gate.py` parity; plan rust-rewrite-phase13-chunked,
//! step 13.1).
//!
//! WHY: the consent toggle (or its paid-key attestation) must gate EVERY
//! request whose DESTINATION is a Google Gemini endpoint — the chunked
//! `google-gemini` preset AND a hand-edited Custom URL on the Gemini host
//! (SecOps F-2 / HN-DICT-04). Fail-closed (default OFF) and coercion-proof.
//!
//! Pure policy leaf: no I/O, no transport, and no URL or key material in the
//! error (D11) — [`ConsentRequired`] carries NOTHING but its unit identity.

use crate::config::managed::CUSTOM_PROVIDER_ID;
use crate::providers::{is_known_provider, provider_id_from_display};

/// The registry preset id whose traffic is Gemini-bound (F-2).
pub const GEMINI_PROVIDER_ID: &str = "google-gemini";

/// Endpoint rule (F-2): the registry endpoint host and its subdomains — a
/// Custom base URL on the same host is Gemini-bound traffic too.
pub const GEMINI_HOSTS: [&str; 1] = ["generativelanguage.googleapis.com"];

/// Python `_CONSENT_MESSAGE` — the ONLY copy this gate ever renders; no URL,
/// no key, no transcript (D11).
pub const CONSENT_MESSAGE: &str = "Google Gemini stays disabled until you accept the data notice in Settings (or confirm a paid key).";

/// Fail-closed verdict of [`require_gemini_route`] — a unit error carrying no
/// URL, host, or key material (D11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ConsentRequired;

impl std::fmt::Display for ConsentRequired {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(CONSENT_MESSAGE)
    }
}

impl std::error::Error for ConsentRequired {}

/// Registry id for a preset id OR its display label; `custom` when neither
/// matches — Python `_provider_id` = `provider_id_from_display(...) or
/// resolve_provider_id(...)`, so an unknown string NEVER resolves to a preset.
fn resolved_provider_id(candidate: &str) -> &str {
    if let Some(id) = provider_id_from_display(candidate) {
        return id;
    }
    let trimmed = candidate.trim();
    if is_known_provider(trimmed) {
        return trimmed;
    }
    CUSTOM_PROVIDER_ID
}

/// Canonicalize the EXTRACTED host before the F-2 match — strip ONE trailing
/// `.` (DNS ignores a single root-label dot), then run the TRANSPORT idna —
/// `idna::domain_to_ascii_cow(.., AsciiDenyList::URL)`, the exact UTS46
/// domain-to-ASCII conversion `url` performs on the host it dials, so every
/// UTS46 letter mapping (`ſ`, fullwidth, math alphanumerics, case folding)
/// canonicalizes identically here and on the wire. The extraction itself
/// ([`host_of`]) went through the SAME `url` parser the transport dials with,
/// so percent-decode, `\`-as-`/`, and tab/LF/CR preprocessing are the
/// transport's OWN — never a second hand-rolled map (SecOps F-RS13-04).
/// WHY: `url` percent-decodes and IDNA-maps the host it actually dials, so
/// `generativelanguage%2Egoogleapis%2Ecom` reaches the REAL Gemini host — the
/// gate must see that same canonical host or the route escapes consent.
/// On conversion error the transport refuses the SAME input, so the host
/// matches NOTHING (fail-closed — never a partial or fallback match).
fn canonical_host(extracted: &str) -> String {
    let trimmed = extracted.strip_suffix('.').unwrap_or(extracted);
    let ascii = match idna::domain_to_ascii_cow(trimmed.as_bytes(), idna::AsciiDenyList::URL) {
        Ok(host) => host,
        Err(_) => return String::new(),
    };
    // Belt-and-braces: UTS46 already case-folds, but the F-2 match compares
    // against lowercase constants — never let case decide the verdict.
    ascii.to_ascii_lowercase()
}

/// Lowercase, CANONICALIZED hostname of a base URL (`""` for a blank value) —
/// extracted with the TRANSPORT's own parser, `url::Url::parse` (the same
/// WHATWG implementation `reqwest` dials with): scheme, port, userinfo, path,
/// query, and fragment are stripped by the parser, `\` acts as `/` (an
/// authority terminator for special schemes), and U+0009/U+000A/U+000D are
/// removed from the whole input — exactly the preprocessing the wire applies
/// (SecOps F-RS13-04), so the gate can never see a different host than the
/// one dialed. On parse error the transport refuses the SAME input: the host
/// matches NOTHING (fail-closed).
fn host_of(base_url: &str) -> String {
    let parsed = match url::Url::parse(base_url) {
        Ok(parsed) => parsed,
        Err(_) => return String::new(),
    };
    let Some(host) = parsed.host_str() else {
        return String::new();
    };
    canonical_host(host)
}

/// F-2 ENDPOINT rule: `true` when traffic is destined for a Gemini endpoint —
/// the preset id, its display label, or a base URL on a Gemini host
/// (subdomains included).
pub fn routes_to_gemini(provider_id: &str, base_url: &str) -> bool {
    if resolved_provider_id(provider_id) == GEMINI_PROVIDER_ID {
        return true;
    }
    let host = host_of(base_url);
    if host.is_empty() {
        return false;
    }
    GEMINI_HOSTS
        .iter()
        .any(|bare| host == *bare || host.ends_with(&format!(".{bare}")))
}

/// F-2 fail-closed BEFORE any request whose destination is a Gemini route:
/// the caller passes the ALREADY-resolved snapshot flag (`gemini_enabled` is
/// the M20 literal-`true` OR of consent and paid-key attestation), so this
/// function performs no lookup and cannot be coerced. A Gemini route with the
/// flag OFF is [`ConsentRequired`]; every other route passes untouched.
pub fn require_gemini_route(
    provider_id: &str,
    base_url: &str,
    gemini_enabled: bool,
) -> Result<(), ConsentRequired> {
    if routes_to_gemini(provider_id, base_url) && !gemini_enabled {
        return Err(ConsentRequired);
    }
    Ok(())
}
