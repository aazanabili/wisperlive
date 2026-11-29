# SecOps Review — Non-Windows `decrypt_dpapi` Error Classification (`crates/wl-protector/src/lib.rs`)

- **Date:** 2026-11-29
- **Reviewer:** `secops-auditor` (A8)
- **Scope:** Elevated Tier 2 — secret-boundary error classification. Diff = the `#[cfg(not(windows))] decrypt_dpapi` fix (9 insertions, 1 deletion; Windows path and envelope handling untouched).
- **Verdict:** **PASS** (sound improvement; no finding)

## Diff Under Review

`crates/wl-protector/src/lib.rs:82-93` — the non-Windows `decrypt_dpapi` now:
1. resolves `envelope.payload()` (missing payload → `UnsupportedEnvelope`, unchanged),
2. runs `decode(payload)?` — propagating `InvalidEncoding` for malformed base64,
3. fail-closes with `Err(UnprotectError::DecryptFailed)` for well-formed blobs.

This implements the module's documented contract (lib.rs:10-12: "dpapi: payloads decode on any platform but only DECRYPT on Windows").

## Audit Findings

### (1) Fail-closed preserved — PASS (confirmed no downgrade)
- **Zero `Ok` path on non-Windows for `dpapi:`:** the function body constructs no `SecretString` and unconditionally ends in `Err(DecryptFailed)` after a successful decode. No plaintext, no base64 fallback, no re-encryption.
- **Envelope never mutated:** `decrypt_dpapi` takes `&SecretEnvelope` (immutable); `decode` reads `&str` only. Upstream byte-passthrough (K2/K3/K4 map helpers, `save_config.rs` write-back of `coerce_key_map(view)` + `legacy_raw.cloned()`) is unchanged by this diff and remains covered by SEC-RS1-04's QA suites.
- **Windows path untouched:** the diff modifies only the `#[cfg(not(windows))]` function; `#[cfg(windows)] decrypt_dpapi` (lib.rs:69-78) is byte-identical to the reviewed SEC-RS1-02/04 baseline.

### (2) Error-taxonomy leak check — PASS (no secret material can leak)
- `InvalidEncoding` is decided **purely by base64 content-shape** of the stored payload the caller already controls/possesses (non-alphabet byte via `sextet()` or a leftover 1-sextet group — `base64_obfuscation.rs:37,57`). No plaintext, DPAPI output, key material, or decrypted byte participates in the decision, so the `InvalidEncoding` vs `DecryptFailed` distinction is **not an oracle over any secret**.
- Even the typed distinction is collapsed before any user-visible surface: `load_config.rs:280-284` maps **both** `DecryptFailed` and `InvalidEncoding` to the single payload-free `SecretDecryptFailed { vendor }` event (vendor id only — never bytes). `UnprotectError` `Display`/`Debug` are redacted by construction (`wl-app/src/error.rs`).
- Full caller sweep (`.unprotect(` grep): production callers are only `load_config.rs:193` (legacy slot) and `:240` (K3 derive). No write/branch decision anywhere keys on `InvalidEncoding` vs `DecryptFailed`; no path drops, clobbers, or re-encodes the stored envelope on either error.

### (3) Python parity — PASS (exact ordering parity)
- Python `_unprotect_api_key` (config_manager.py:140-153): `base64.b64decode(value[6:], validate=True)` runs **before** `_windows_dpapi(False, …)`; malformed base64 raises `binascii.Error`/`ValueError` ("Unable to decode") prior to the decrypt attempt, and a well-formed blob on non-Windows fails at `_windows_dpapi` → `None` ("Unable to decrypt"). The Rust fix reproduces exactly this order and classification (`decode` then fail-close `DecryptFailed`), and both Python warnings and Rust notices are payload-free.
- Divergence is strangler-intentional and pre-existing (not introduced by this diff): Python returns silent `""`; Rust returns typed errors + redacted notices.

### Cross-platform determinism (improvement noted)
Previously a malformed `dpapi:` blob classified as `InvalidEncoding` on Windows (decode at lib.rs:74) but `DecryptFailed` on non-Windows — an observable platform inconsistency. The fix makes the classification identical on every OS and brings the non-Windows body in line with the documented contract and the cross-platform contract test `invalid_encodings_and_leftover_chars_are_typed_errors` (asserts `dpapi:***` → `InvalidEncoding`, not `cfg`-gated).

## Verification Evidence
- `cargo test -p wl-protector`: **7/7 PASS** (Windows host — live DPAPI round-trip legs included).
- `cargo check -p wl-protector --target x86_64-unknown-linux-gnu`: **clean** (the changed fn is `#[cfg(not(windows))]` and does not compile on the Windows host; the Linux-target check closes that gap).
- Matrix rows read and reconciled: SEC-RS1-02 (no-downgrade / protect path) — **unaffected, no annotation needed** (diff touches no `protect` code); SEC-RS1-04 (byte-identical envelope + payload-free failures) — **annotation appended** (see below).

## Evidence-Matrix Action (append-only)
`SECURITY_EVIDENCE_MATRIX.md` SEC-RS1-04 Residual Risk cell: `AUDIT-APPEND 2026-11-29` annotation appended; all historical cell text preserved verbatim.

## Residual / Limitations
- Non-Windows runtime behavior is compile-verified (`cargo check --target x86_64-unknown-linux-gnu`) and contract-tested via the non-`cfg`-gated test; live execution of the non-Windows leg awaits the Linux CI run (PLATFORM_REQUIRED for live non-Windows proof).
- No blocking finding. 0 `confirmed`, 0 `needs_validation`, 0 `hardening_note`.
