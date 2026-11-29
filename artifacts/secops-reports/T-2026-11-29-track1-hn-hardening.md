# SecOps Gate Report — Track 1 HN-Hardening Batch (Phase 5)

- **Task:** `T-2026-11-29-track1-hn-hardening` (plan `.orchestrator/plans/track1-hn-hardening.md` Phase 5; proposal `.orchestrator/proposals/a6-track1-hn-hardening.md`)
- **Auditor:** `secops-auditor` (A8) — Tier 3, diff-anchored (`git diff HEAD` regenerated to `.orchestrator/state/last-diff.patch`, 860 lines = 13 modified production files; 4 untracked new files read individually)
- **Date:** 2026-11-30
- **VERDICT: PASS — 0 confirmed findings, 0 needs_validation (new), 2 hardening notes (non-blocking)**

## Scope audited

13 modified production files (`check_release_guard.py`, `Cargo.lock`, `adapter-desktop-x11/{hotkey,loader}.rs`, `wl-app/Cargo.toml`, `wl-app/usecases/{quota_gate,session_error,session_factories,session_worker}.rs`, `wl-app/tests/dictation_session.rs`, `wl-http/lib.rs`, `wl-protector/{Cargo.toml,lib}.rs`) + 4 new files (`wl-http/src/redirect.rs` [prod], `wl-http/tests/redirect_and_key_trim.rs`, `wl-app/tests/quota_poison_observability.rs`, `adapter-desktop-x11/tests/x_error_trap_contract.rs`) + QA evidence `artifacts/qa-reports/T-2026-11-29-track1-hn-hardening/RUN-2026112923*` (7 runs).

## Per-item audit results

### 1. P1 — HN-RS22-01 Xlib trap (`hotkey.rs`, `loader.rs`) — CLOSED (implementation verified)

- `XErrorEventHead` `#[repr(C)]` field order matches the Xlib `XErrorEvent` C ABI (int type; Display*; XID; ulong serial; u8 error_code; u8 request_code; u8 minor_code); `XSetErrorHandlerFn` is ABI-exact nullable `Option<fn>` in AND out.
- `trap_x_error`: `extern "C"`, stores only to `AtomicU8` (first-error-wins), returns `0` — libX11's `exit(1)` default handler is unreachable. No `process::exit`/`abort` anywhere in the adapter (test-asserted).
- Trap windows serialized by `X_TRAP_LOCK` (process-global handler discipline); previous handler restored unconditionally after every window (`set_handler(previous)`).
- THREE trap windows present (grab+sync, error-path teardown, normal teardown) — test-asserted `>= 3` with mutation-proof count.
- Fail-closed symbol resolution: missing `XSetErrorHandler` poisons the tuple → `HotkeyError::Unavailable`; verdict mapping `X_BAD_ACCESS (10)` → `AlreadyRegistered`, else `RegistrationFailed`.
- SAFETY comments present at the trap fn covering process-global handler scope, unwind hygiene (SEC-RS22-02), and `XInitThreads`.
- Verification: `x_error_trap_contract.rs` structural contract + runtime fail-closed suite (green per QA). Live `BadAccess` behavior stays `NV-RS22-01` → Phase 28 (pre-agreed; Track 0 annotation (b) holds it open).

**HN-RS22-01: CLOSED.** Residual live-X behavior tracked under existing `NV-RS22-01` (not a new finding).

### 2. P2 — HN-RS9-01 redirect policy + HN-RS9-02 key trim (`wl-http`) — CLOSED

- `redirect.rs::policy()`: same-origin anchored at `previous()[0]` (the ORIGINAL endpoint — hop-by-hop drift cannot walk off-origin), `Url::origin()` normalization (:80/:443), cap `<= 3` hops via `previous().len()`, `stop()` (not `error()`) so refused redirects surface as terminal `Definitive(HttpStatus(3xx))` / `Definitive(InvalidRequest)` — never replayed (billable POST stays exactly-once).
- Wired once in `client()` (`lib.rs:215` `.redirect(crate::redirect::policy())`); `transcription.rs:151,171` reuse `crate::client()` — the entire Groq multipart + probe surface inherits the pin (single-source-of-truth confirmed by grep).
- `authorization()`: `api_key.map(str::trim).filter(|key| !key.is_empty())` — whitespace-only key contributes NOTHING to the wire (byte-identical to keyless, wire-level test-asserted incl. head-bytes equality); padded key sent exactly trimmed; `HeaderValue::from_str` still rejects CR/LF/CTL → header injection remains `Definitive(InvalidRequest)` BEFORE any socket write (test-asserted: `server.hits() == 0`).
- Wire-level evidence (`redirect_and_key_trim.rs`): same-origin 307 followed + body re-sent byte-for-byte + Authorization preserved; cross-origin 307 → ZERO requests on listener 2 + terminal, attempt count 1; 4-hop chain terminal after exactly 3 follows (never `/hop/4`, replay-safe depth pinning); D11: refused-verdict Debug is `Definitive(HttpStatus(307))` — payload/URL-free.

**HN-RS9-01, HN-RS9-02: CLOSED.**

### 3. P3 — HN-RS23-07 Design A fail-closed seam + HN-RS1-04 Zeroizing — CLOSED / CONTRACT PINNED

- `session_factories.rs`: `verified_store.as_ref().ok_or(SessionStartError::Preflight(VerifiedModelStoreRequired))?` runs BEFORE engine construction/capture arming (HN-RS23-04 ordering preserved); `LocalEngine::new` fallback DELETED.
- `session_worker.rs::WorkerRunner::Local.verified_store` is now non-optional `(Arc<dyn VerifiedModelStorePort>, ModelManifest)` — skipping verification cannot compile; `worker_loop` fallback deleted.
- `session_error.rs`: typed `SessionPreflightError::VerifiedModelStoreRequired` with D11-safe static copy.
- QA test `local_default_path_without_verified_store_fails_closed_before_capturing` proves: typed preflight verdict, `capture.start_calls() == 0`, `SessionState::Idle`, zero ASR calls, zero emissions, verdict reaches the UI status line.
- `wl-protector`: `secret_from_utf8` wraps the plaintext `Vec<u8>` in `Zeroizing` at function entry; BOTH decrypt paths (`decrypt_base64`, `decrypt_dpapi`) route through it; auditor sweep confirms zero plaintext `Vec<u8>` drop site outside `Zeroizing` (the non-Windows `decode` blob is ciphertext, unchanged and correct). `zeroize = "=1.8.2"` is an existing workspace pin (published 2025-09-29 — cooldown N/A, no new crate; `Cargo.lock` entry pre-existed). `protector_contract.rs` behavior contract untouched (error taxonomy unchanged).
- **Design B (Phase 29 root wiring) contract verified PINNED in proposal §4:** (1) `SessionFactories::with_verified_store(<RealStore>, <manifest>)`, never struct-literal `verified_store: None`; (2) `vad_scorer_factory = Some(…SileroVadScorer::from_verified_store…)` (HN-RS23-04 closed constructor); (3) `live_decoder = Some(…WhisperCppLiveDecoder::with_verified_store…)` (never `::new` in production); (4) test seams `segment_engine_factory`/`live_engine_factory` never set in a production build. Dependency direction (`wl-asr → wl-app → wl-domain`) makes this structurally a root-level item.

**HN-RS23-07: Design A seam CLOSED; Design B contract Pinned (Phase 29 SecOps check). HN-RS1-04: CLOSED.** Accepted residuals (documented in proposal §4/§11): `SilentFallbackScorer` (fail-inoperative — no model bytes load) and `LiveLocalEngine` Option decoder (already fail-closed at `start()`) remain DEFERRED and non-blocking.

### 4. P4 — HN-RS16-01 poison observability, manager REV 2026-11-30 Option B — CLOSED

- `lock_gate` absorbs `Mutex` poison via `poisoned.into_inner()` with `POISON_ABSORPTIONS.fetch_add(1, Relaxed)` + `pub fn poison_absorptions()` getter. Absorption stays total (reserve/settle are pure — ledger valid) and is NEVER silent.
- **Option B (`log` edge dropped) confirmed SECURITY-POSITIVE:** (a) the Phase-9 `workspace_manifest_guard` structural no-logging control ("only `wl-http` may consume `log`") is preserved — no logger sink can be added to the application layer, eliminating an entire class of future secret/PII log-leak surface in `wl-app` (D2/A11 direction); (b) the guard gate is restored — `no_forbidden_crate_enters_any_workspace_manifest` was FAILING in QA runs RUN-20261129230323/230755/231059/231857 on the `log` edge and is green after Option B (auditor re-ran `cargo test -p wl-config-tool --locked`: **54/54 PASS**); (c) the observability essence (non-silent absorption, assertable telemetry) is fully preserved by counter+getter — verified by `quota_poison_observability.rs` (deliberate `catch_unwind` poison → exactly +1 per absorbed acquire across reserve-admit/refuse/settle; green 3/3 in QA).
- `wl-app/Cargo.toml` documents the deliberate absence of the `log` edge with the plan REV rationale (no dead config).

**HN-RS16-01: CLOSED (Option B).**

### 5. P4b — HN-RS2-7 guard fixture R3B (`check_release_guard.py`) — CLOSED

- `rule_r3b` pins `upload-release-assets: false` on every `anchore/sbom-action` step: comments stripped first (the pin must be live YAML, never prose); a REMOVED input and an input flipped to `true` both FAIL; an sbom-action reference whose owning step/`with:` block cannot be scoped FAILS (fail-closed on unprovable scope).
- Mutation-proof self-test fixtures verified live by auditor: `python .github/scripts/check_release_guard.py --self-test` → **15/15 PASS fail-closed** (incl. "sbom-action pin removed or flipped to true => FAIL via R3B" and "exact pin passes"); `--repo-root . --allowlist …` → **PASS (2 workflows, 0 findings)** — the `rust-phase1.yml:310` pin is in tree and enforced.

**HN-RS2-7: CLOSED.**

### 6. HN-RS10-01 — CLOSED (already covered; no code change)

Evidence chain re-verified: `safe_mode_tag` (`wl-domain/src/pipeline.rs:44-55`) is fn-private with a single caller (`UnknownCleanupMode`'s `Display`); fail-closed ASCII allowlist (`[A-Za-z0-9_-]`, ≤32 bytes verbatim) — control bytes, HTML metacharacters, RTL overrides, and oversized tags all degrade to `<N bytes>` (digits-only, injection-free). Hostile-tag tests (`pipeline_finish.rs` `display_never_emits_a_raw_newline_or_the_raw_tag`, `chunked_engine.rs:821-846`) hold. The rendered sink receives only `[A-Za-z0-9_-]{1,32}` or `<digits> bytes>` — the control-char concern is satisfied by construction, stronger than escaping. Reopen condition: any future `Display`/log site rendering a mode tag outside `safe_mode_tag`.

## Hardening notes (non-blocking)

1. **HN (new) — SAFETY-comment inaccuracy in `hotkey.rs` trap:** the comment claims "`adapter-inject-x11` issue zero libX11 calls"; in fact `adapter-inject-x11` has its own runtime loader issuing `XTestFakeKeyEvent`/`XFlush`/`XInternAtom`/`XGetWindowProperty` (`paste.rs`, `foreground.rs`). Consequence is bounded and fail-closed: a foreign X error delivered during the sub-ms trap window could be swallowed/misattributed → at worst a spurious typed `AlreadyRegistered`/`RegistrationFailed` verdict or a silently dropped injection (the alternative is `exit(1)` — the trap is strictly availability-positive). Auditor confirmed zero memory-safety impact: `foreground_impl` guards the property read with zero-initialized out-locals + `status != 0 || prop.is_null() || nitems == 0` before dereference. Action: correct the comment and eventually route `adapter-inject-x11` X requests through a trap window too (it retains the pre-existing default-handler `exit(1)` hazard — outside this diff).
2. **`wl-http` loopback RST flake** — see the named follow-up entry in the matrix (pre-existing, A/B-exonerated; QA FLAKY evidence 3 identical runs / varying failing sets / cross-run green).

## Clean-code gate (Gate 1)

All touched prod files ≤350 lines (max `hotkey.rs` 309, `wl-http/lib.rs` 322, `session_factories.rs` 287); new `unsafe` confined to the justified + SAFETY-commented X trap FFI; zero `unwrap`/`expect`/`panic!` in touched prod code (test-only panics acceptable); named constants (`X_BAD_ACCESS`, `REDIRECT_SAME_ORIGIN_LIMIT`); no swallowed errors (`?`/typed errors); no new third-party crates (dependency-edge additions only: `zeroize` workspace pin into `wl-protector`; `log` deliberately NOT added to `wl-app` per Option B); no globals carrying user/tenant/request state (the two new statics are a trap mailbox and a monotonic counter — bounded, non-sensitive).

## Verification performed by auditor (this turn)

- `git diff HEAD` full read (860 lines) + 4 new untracked files full read.
- Enforcement-boundary greps: `transcription.rs` reuses `crate::client()` (pin inherited); `safe_mode_tag` single-caller funnel; wl-protector plaintext-`Vec` sweep; `loader::x11()` consumer scope.
- `python .github/scripts/check_release_guard.py --self-test` → 15/15 PASS; `--repo-root .` → PASS (0 findings).
- `cargo test -p wl-config-tool --locked` → 54/54 PASS (Phase-9 no-logging guard restored under Option B).
- Line counts + `zeroize 1.8.2` lock/pin check (cooldown N/A — pre-existing pin, published 2025-09-29).
