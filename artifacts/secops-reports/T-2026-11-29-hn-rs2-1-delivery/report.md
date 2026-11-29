# SecOps Audit Report — T-2026-11-29-hn-rs2-1-delivery (Phase 3 gate)

- **Auditor:** `secops-auditor` (A8) | **Date:** 2026-11-29 | **Risk Tier:** Tier 3 | **Verdict:** **PASS** (0 confirmed findings)
- **Scope (diff-anchored):** `.orchestrator/state/last-diff.patch` = 2 files (1007 lines): `.github/scripts/check_release_guard.py` (new/untracked, 611 lines) and `.github/workflows/rust-phase1.yml` (new/untracked, 386 lines). Enforcement boundary audited: mutable-installer elimination + checksum fail-closed bootstrap in `rust-phase1.yml`, and R8/R8b guard rules in `check_release_guard.py` (`MUTABLE_INSTALLER_EXEMPT = ("release.yml",)`).
- **Skills applied:** `deep-security-hunting`, `clean-hexagonal-enforcer`, `02-cross-platform-security-policy.md` (§A2/A5/A9/I1/I2/I3), `01-clean-code-policy.md` (§5/§10/§12).

## 1. Verified controls (HN-RS2-1 fix — a10 §3/§4 acceptance contract)

| # | Contract | Evidence | Result |
|---|---|---|---|
| F1 | Checksum mismatch → abort, never scan unverified bytes | `rust-phase1.yml:318-347` retry loop: `sha256sum -c -` fail → `rm -f` → retry ×3 → `::error::TRIVY_PIN … aborting (fail closed)` `exit 1`; extraction only after `break` | PASS |
| F2 | Download failure → same abort path | `curl -fsSL --retry 5 --retry-delay 3 --retry-all-errors`; non-zero curl falls into the same 3-attempt abort | PASS |
| F3 | Unknown matrix OS → fail closed | `case` `*` branch: `TRIVY_PIN: no pinned asset/checksum for matrix OS … refusing to run the scanner unpinned` `exit 1` (`rust-phase1.yml:327-330`) | PASS |
| F4 | Missing/foreign archive contents → fail closed | `set -euo pipefail` (tar/`python -m zipfile` non-zero exits); unknown archive type `exit 1`; `command -v trivy` post-extract check `exit 1`; missing `rust-sbom.spdx` `exit 1` | PASS |
| F5 | Mutable-installer regression guard | `check_release_guard.py:292-309` `rule_r8` (3 patterns: fetch-piped-to-shell, `raw.githubusercontent.com` mutable-branch fetch, `iex`/`Invoke-Expression` remote eval) + `MUTABLE_INSTALLER_EXEMPT = ("release.yml",)` (`:93`, explicit named constant per a10 §6) | PASS |
| F6 | Pinned download without in-file pin | R8b `:96-97` `PINNED_DOWNLOAD_RE` + `SHA256_PIN_RE` file-level pairing | PASS (see HN-1 below) |

- **Pins verified:** `TRIVY_VERSION: "v0.76.2"` (`rust-phase1.yml:29`, gate parity comment with `release.yml:250/:369`); per-OS SHA-256 literals at `:322` (`bc0fc726e017b8927a62b2d3531d7a84ee01769daf5c99ed866dced54089fdbf`) and `:326` (`691f737a7e5566a673c3a74dab9160552ec32101e953b659e5c77443d16dddb6`) — byte-match a10 §2 (two upstream sources + local re-hash, performed by `devops-k8s-cloudflare-sre` 2026-11-29); `trivy-action` `version: v0.76.2` (`:372`) closes the v0.70.0/v0.76.2 skew (user decision #3). SHA-256 verification runs BEFORE extraction; archive deleted after extraction; `--skip-version-check` retained on the scan.
- **No fallback-to-unverified path exists**: every failure route ends in `exit 1`; the only success route requires a hash match on hard-coded literals (never derived from downloaded content or URL).
- **Injection/secret hygiene:** workflow interpolations are constants only (`env.*`, fixed `matrix.os`, numeric `github.run_id`); zero secret references; `permissions: contents: read`; `raw.githubusercontent.com`/`install.sh` strings survive only in `#` comments (strip_comments-neutral, fixture-proven).

## 2. Guard mutation evidence re-run (SEC-RS2-02/03 anchors — guard file changed, evidence re-anchored)

Executed 2026-11-29 on the LIVE tree (in-memory mutations of live workflow texts fed to `evaluate()`; zero repo edits):

| Mutation | Expected | Observed |
|---|---|---|
| baseline (live release.yml + rust-phase1.yml) | `[]` | `[]` (0 findings) |
| `curl … install.sh \| sh` appended to rust-phase1.yml | R8 FAIL | `R8/MUTABLE_INSTALLER` |
| same mutation in release.yml | exempt (SEC-RS2-03 freeze) | `[]` |
| `raw.githubusercontent.com/…/main/…` fetch | R8 FAIL | `R8/MUTABLE_BRANCH_FETCH` |
| `iex https://…` | R8 FAIL | `R8/REMOTE_CODE_EVAL` |
| `releases/download/` with no 64-hex pin (clean fixture) | R8b FAIL | `PINNED_DOWNLOAD_UNVERIFIED` (self-test fixture 4) |
| release.yml 350MB step deleted | R6 FAIL | `R6/GATE_STEP_MISSING` |
| third workflow with `softprops/action-gh-release` + `contents: write` | R3/R4 FAIL | `R3`, `R4` |
| allowlist tamper (`release.yml\nextra.yml`) | R2 FAIL | `R2` |

- `python .github/scripts/check_release_guard.py --self-test` → **SELF-TEST PASS** (13/13 fixtures fail-closed, incl. 4 R8 fixtures: ban fires / release.yml exemption / comment neutrality / R8b unpinned-vs-pinned).
- `python .github/scripts/check_release_guard.py --repo-root .` → **PASS (2 workflows, 0 findings)**, exit 0.
- `git diff --exit-code -- .github/workflows/release.yml` → **EMPTY**; `git status --porcelain` on release.yml empty → **SEC-RS2-03 byte-freeze intact (zero delta)**.
- `release-channels.allow` content = exactly `release.yml` (R2).
- QA Phase-3 run `RUN-20261129123246` **PASS** (652 executed, 643 passed, 9 skipped, 0 failed) incl. `tests/test_ci_mutable_installer.py` (Phase-1 reproduction now green) and `CHECK4_RELEASE_YML_DIFF_EMPTY`.

## 3. Findings

- **Confirmed: 0** (no release-blocking finding).
- **needs_validation: 0 new** (carried: `NV-RS2-01` branch-protection ruleset, `HN-DICT-09` tag-pinned `uses:` refs — unchanged by this delta).
- **Hardening notes (non-blocking):**
  - **HN-1 (R8b granularity):** R8b is file-level per a10 §4 F6 as specified — a workflow file that already contains ANY 64-hex literal (e.g. rust-phase1.yml's Trivy pins) masks a later unpinned `releases/download/` addition. Probe-verified. Spec-conformant; consider per-URL pairing on future guard touch.
  - **HN-2 (file length):** `check_release_guard.py` 611 lines > 350 clean-code signal — cohesive justification: stdlib-only fail-closed gate with embedded offline fixtures (self-test contract a10 §8); same waiver class as `HN-RS2-5` (gate scripts). Split fixtures from rules on next touch.
  - **HN-3 (grand-fathered residual):** `release.yml:250/:369` mutable `install.sh` installers remain under the R8 exemption; MUST be removed when the SEC-RS2-03 channel freeze lifts (re-recorded in SEC-RS2-08 per a10 §5.7).
- **Rejected (adversarial self-disproval):** "unscoped R8 ban would be stronger" — rejected per a10 §6 (self-inflicted red required check against a byte-frozen channel); "commented `curl\|sh` should trip R8" — disproved by design (comments neither trip nor satisfy; fixture 3); `| sha256sum` false-positive on R8's `\|\s*sh\b` — disproved (word boundary; baseline with `echo … \| sha256sum -c -` stays quiet).

## 4. Matrix updates applied (append-only; zero Evidence/Result rewrites)

1. `SEC-RS2-08` → **Verified** (new control evidence appended; historical text preserved); **HN-RS2-1 CLOSED**; `release.yml:250/:369` grand-fathered residual + R8 fixture note re-recorded.
2. `SEC-RS6-05` — a6 §3.1 supersession tag (Claim) + SUPERSEDED note appended.
3. `SEC-RS6-01` — a6 §3.2 REMEDIATED tag (Result) + ANNOTATED note appended (`cc 1.11.1` re-verified in `Cargo.lock` 2026-11-29).
4. `SEC-RS14-03` — a6 §3.3 `HN-RS14-02 **CLOSED**` line appended after the HN-RS14-02 note.

## 5. Mandatory 5-bullet report

- **Changes:** Phase-3 SecOps gate for the HN-RS2-1 fix executed; diff-anchored audit of `rust-phase1.yml` (mutable-installer elimination, checksum fail-closed F1–F4) and `check_release_guard.py` (R8/R8b + `MUTABLE_INSTALLER_EXEMPT`); guard mutation evidence re-run for SEC-RS2-02/03 anchors; `SECURITY_EVIDENCE_MATRIX.md` updated (SEC-RS2-08 → Verified + 3 a6 §3 annotations); this report written. Completion state: `REVIEWED` (evidence-recorded).
- **Decisions:** R8 exemption kept scoped to `release.yml` by explicit constant (a10 §6); R8b file-level granularity accepted as specified (HN-1); historical matrix cells preserved verbatim with tags/append-only notes (a6 §2 law).
- **Verification:** `--self-test` PASS 13/13; `--repo-root .` PASS (2 workflows, 0 findings); 9 live-text mutations all fail-closed as expected; `git diff --exit-code -- .github/workflows/release.yml` EMPTY; QA `RUN-20261129123246` PASS 652/0-failed; `cc 1.11.1` / `whisper-rs = "=0.16.0"` / toolchain `1.88.0` ground truth re-verified. **PASS**.
- **Limitations / Next steps:** CI-only behavior (actual Trivy download/hash-verify on GitHub runners) is `PLATFORM_REQUIRED` for the next CI run (`sha256sum: … OK`, `trivy version` → 0.76.2 expected); carried `NV-RS2-01`, `HN-DICT-09`; grand-fathered `release.yml:250/:369` removal when the channel freeze lifts; HN-1/HN-2 on future guard touch.
- **Runtime / Workspace:** read-only audit + in-memory mutation probes (zero repo edits outside owned files); no services/ports/processes started; no Git actions performed.
