# SecOps Report — T-2026-11-29-sec-rs2-02-sbom-release-attach

**Role:** `secops-auditor` (A8) | **Date:** 2026-11-29 | **Scope:** SEC-RS2-02 coverage-gap correction (append-only evidence) + fix verification (Tier 2 CI-gate delta)
**Delta audited:** working-tree diff of `.github/workflows/rust-phase1.yml` (fix by `worker-executor`, per devops proposal `a10-sbom-release-attach.md`)
**Verdict:** **PASS — 0 confirmed findings, 0 needs_validation, 2 hardening notes (non-blocking)**

---

## 1. Discovered Coverage Gap (R3 Static-Inventory Limitation, live-CI proven)

- **Original SEC-RS2-02 claim (preserved verbatim in the matrix):** full static action inventory of `rust-phase1.yml` showed "zero R3 signals" (`softprops/action-gh-release` / `ncipollo/release-action` / `actions/upload-release-asset` / `gh release upload`).
- **The blind spot:** `anchore/sbom-action@v0.24.3`'s input `upload-release-assets` **defaults to `true`**. On `v*` tag pushes the action therefore performs a GitHub **Releases-API attach** — a release-publishing *behavior* with **zero static R3 signal** (it is dynamic action-input default behavior, invisible to a grep inventory).
- **Log proof (parent-provided, 2026-11-29; auditor corroborated the run record):** CI run **46285707488** — auditor read-only `gh run view 46285707488 --repo aazanabili/wisperlive` confirms `event: push`, `headBranch: v2.5.8.1`, `conclusion: failure` — the SBOM step logged `Attaching SBOMs to release: 'v2.5.8.1'` and the gate went red on a healthy tag.
- **Classification:** this is precisely the **HN-RS2-2 "signal-list completeness"** class (predicted in the SEC-RS2-01 residual cell). Not a vulnerability by itself; a static-inventory coverage limitation with a latent dynamic release-attach capability.

## 2. Boundary Evidence — The Boundary HELD (no trust-boundary crossing)

- The attach attempt was **denied HTTP 403 "Resource not accessible by integration"** by the `permissions: contents: read` token (`rust-phase1.yml:18-19`, enforced by `check_release_guard.py` R4 — SEC-RS2-01).
- **No release asset was created or published.** The only realized impact was gate unavailability (red gate on healthy `v*` tags).
- Verdict taxonomy: the release-attach *attempt* is **`rejected`** as a vulnerability (disproved by the least-privilege token layer); the inventory blind spot is a **`hardening_note`**. Zero `confirmed` findings.

## 3. Fix Verification (working-tree diff, auditor-executed)

| Check | Command / evidence | Result |
|---|---|---|
| Single input + comment | `git diff HEAD -- .github/workflows/rust-phase1.yml` | Exactly one hunk `@@ -302,6 +302,12 @@`: 5-line provenance comment + `upload-release-assets: false` inside the `anchore/sbom-action@v0.24.3` step (`rust-phase1.yml:300-310`, new input at `:310`). `git diff --numstat` = **6 insertions / 0 deletions** (pure insertion). |
| Permissions block byte-identical | string-equality of the `permissions:\n  contents: read` block, `HEAD` vs worktree | **Equal** (and a 6/0 pure-insertion diff cannot alter any pre-existing byte). SEC-RS2-01 unchanged. |
| `release.yml` zero-delta (SEC-RS2-03 intact) | `git diff --exit-code HEAD -- .github/workflows/release.yml` + `git status --porcelain` | **Exit 0 / empty** — release channel byte-frozen. Release SBOM delivery remains exclusively in `release.yml`. |
| Guard R1–R8 self-test | `python .github/scripts/check_release_guard.py --self-test` | **SELF-TEST PASS (13/13 fail-closed fixtures)** — R1 parse-uncertain, R2 allowlist tamper, R3 publish signal, R4 `contents: write`, R5 glob add, R6 step delete, R8 installer/branch-fetch/remote-eval, R8b unpinned-vs-pinned all behave fail-closed. |
| Guard on real tree with fix | `python .github/scripts/check_release_guard.py --repo-root .` | **PASS (2 workflows, 0 findings)** — the new input + comment trip no rule. |
| Semantics | input-level closure | With `upload-release-assets: false` the action never attempts release publication at all — SEC-RS2-02's claim ("the `v*` tag trigger must be incapable of uploading release artifacts") is now **literally true at input level**, no longer relying solely on token denial (defense-in-depth: Layer A input-disable + Layer B `contents: read`). |

## 4. Hardening Notes (non-blocking)

- **HN-RS2-7 (new):** `check_release_guard.py` R3 asserts only the 4 static publish signals and does **not** pin `upload-release-assets: false` on `anchore/sbom-action` — a one-line revert would reintroduce the dynamic release-attach attempt. Fail-in-effect (the run goes red at 403 and the token boundary still denies publication), but the gate-health regression returns silently. Durable closure: extend R3 (or add a fixture) to assert the SBOM-action input pin, mirroring R8b's pin-durability pattern.
- **HN-RS2-2 (class limitation, now demonstrated):** static signal inventories cannot see dynamic action-input default behaviors; future action additions must be audited for default-on network/side-effect inputs, not just their `uses:` ref (tag-pin class HN-DICT-09 is orthogonal).

## 5. Evidence Matrix Update

`SECURITY_EVIDENCE_MATRIX.md` appended (append-only, historical cells verbatim): a dated SEC-RS2-02 coverage-gap annotation recording the R3 static-inventory limitation (run 46285707488 log evidence), the 403 token-denial (boundary held), the input-level closure with fix-verification results, and HN-RS2-7.

---

## Mandatory 5-Bullet Final Report

- **Changes:** REVIEWED the working-tree fix for SEC-RS2-02 (single `upload-release-assets: false` input + provenance comment in the `anchore/sbom-action` step of `rust-phase1.yml`) and APPENDED (append-only) the coverage-gap annotation to `SECURITY_EVIDENCE_MATRIX.md` + this report in `artifacts/secops-reports/`. Completion state: `REVIEWED` + evidence `IMPLEMENTED` (both writes done).
- **Decisions:** Annotation kept strictly append-only (new dated section referencing SEC-RS2-02 by ID) per the file's Track 0 precedent; the "zero R3 signals" historical claim preserved verbatim and annotated as a static-inventory blind spot rather than rewritten; new guard-durability gap registered as HN-RS2-7 (next free RS2 ID) instead of a blocking finding (Layer B token boundary already denies any attach).
- **Verification:** `git diff HEAD` (6/0 pure insertion, single input + comment) **PASS**; permissions block string-equal to HEAD **PASS**; `release.yml` zero-delta `git diff --exit-code` **PASS**; guard `--self-test` 13/13 fail-closed **PASS**; guard `--repo-root .` (2 workflows, 0 findings) **PASS**; live run record 46285707488 (`push`/`v2.5.8.1`/`failure`) corroborated via read-only `gh run view` **PASS**. Verdict **PASS — 0 confirmed, 0 needs_validation, 2 hardening notes**.
- **Limitations / Next steps:** HN-RS2-7 open (R3 does not pin the SBOM-action input; recommend a guard fixture to make the closure revert-durable). Log quote "Attaching SBOMs to release: 'v2.5.8.1'" and the 403 text are parent-provided log facts (run record independently corroborated; full job logs not re-downloaded). Gate-health regression for tag pushes is expected to be gone at the next `v*` push (runtime confirmation pending the next tag).
- **Runtime / Workspace:** No services/processes/ports. Files written (owned paths only): `SECURITY_EVIDENCE_MATRIX.md`, `artifacts/secops-reports/T-2026-11-29-sec-rs2-02-sbom-release-attach.md`. Read-only `git`/`gh`/`python` guard invocations only; no staging/commits (orchestrator retains commit ownership).
