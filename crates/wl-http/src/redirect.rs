//! HN-RS9-01: redirect pin — same-origin as the ORIGINAL endpoint, capped.
//!
//! WHY: reqwest's default policy (10 hops, cross-host) would let a hostile
//! or compromised provider 307/308-redirect the billable POST body
//! (transcript payload) cross-host, or chain hops for internal probing.
//! `classify_send` already maps `is_redirect()` → `Definitive(
//! InvalidRequest)` (never replayed) — this module supplies the missing
//! policy; that classification seam stays byte-identical.

use reqwest::redirect::{Attempt, Policy};

/// Maximum redirects followed; the 4th attempt is refused.
const REDIRECT_SAME_ORIGIN_LIMIT: usize = 3;

/// Same-origin = identical URL origin (scheme + effective host + effective
/// port — `Url::origin()` normalizes :80/:443). Anchored at the ORIGINAL
/// request URL (`previous()[0]`), not the chain neighbor: hop-by-hop drift
/// cannot walk the request off-origin one hop at a time.
pub(crate) fn policy() -> Policy {
    Policy::custom(|attempt: Attempt<'_>| {
        let first = &attempt.previous()[0]; // non-empty by construction
        let same_origin = attempt.url().origin() == first.origin();
        if same_origin && attempt.previous().len() <= REDIRECT_SAME_ORIGIN_LIMIT {
            attempt.follow()
        } else {
            // Refused redirects surface as a 3xx response →
            // Definitive(HttpStatus(3xx)) in `read_json`, or as a
            // redirect error → Definitive(InvalidRequest) in `classify_send`;
            // both are terminal and never replayed.
            attempt.stop()
        }
    })
}
