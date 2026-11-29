#!/usr/bin/env python3
"""Gate R — release-channel freeze + existing-gate preservation guard.

Implements a10-rust-phase1.md section 5, rules R1-R8. Python stdlib only
(deliberately no PyYAML: a pip install inside a gate would itself need a
release-age check).

Fail-closed contract: every rule that cannot positively decide exits 1 with a
distinct code (`GUARD_PARSE_UNCERTAIN`, `ALLOWLIST_MISSING`, ...). "We couldn't
tell" = fail = a human reviews the guard. Structural drift in release.yml must
surface as a guard failure, never as a silent pass.

Self-test contract (a10 section 8): `--self-test` runs embedded offline
fixtures and proves each violation class makes the guard FAIL. A self-test
that passes while a violation fixture also passes is a broken gate.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
from pathlib import Path
from typing import Dict, List, Optional, Sequence, Tuple

WORKFLOWS_DIR = ".github/workflows"
DEFAULT_ALLOWLIST = ".github/scripts/release-channels.allow"
RELEASE_WORKFLOW = "release.yml"
RUST_WORKFLOW = "rust-phase1.yml"
PHASE1_ALLOWLIST = ["release.yml"]

# R3: a release-publishing signal outside the allowlist = a NEW release channel.
RELEASE_PUBLISH_SIGNALS: Tuple[str, ...] = (
    "softprops/action-gh-release",
    "ncipollo/release-action",
    "actions/upload-release-asset",
    "gh release upload",
)

# R3B (HN-RS2-7): anchore/sbom-action defaults `upload-release-assets` to true.
# Without the explicit `false` pin (8ccc3bd), a v* tag push re-attempts the
# dynamic Releases API attach and gate health regresses invisibly (fail-in-effect
# today at the 403 token boundary only). Prose/comments never satisfy the pin.
SBOM_ACTION_SIGNAL = "anchore/sbom-action"
SBOM_UPLOAD_PIN_RE = re.compile(r"^\s*upload-release-assets:\s*false\s*$")
STEP_START_RE = re.compile(r"^(\s*)-\s")
WITH_BLOCK_START_RE = re.compile(r"^(\s*)with:\s*$")

# R7: Rust outputs must not be wired into any workflow except rust-phase1.yml.
RUST_OUTPUT_SIGNALS: Tuple[str, ...] = (
    "cargo build",
    "cargo install",
    "cargo run",
    "target/release",
    "dist-rust",
)

# R5: exact `files:` glob set of release.yml (set equality — an added glob fails).
EXPECTED_RELEASE_GLOBS = frozenset(
    {
        "dist/WhisperLive.exe",
        "sbom.spdx",
        "dist-pkg/*.deb",
        "dist-pkg/*.rpm",
        "dist-pkg/*.pkg.tar.zst",
        "dist-pkg/*.AppImage",
    }
)

# R6: minimum exact `- name:` counts in release.yml. Deleting or renaming a
# step drops the count below the minimum => FAIL. Comments are stripped before
# matching, so a string mentioned only in a comment never satisfies a gate.
REQUIRED_STEP_PATTERNS: Tuple[Tuple[str, int, str], ...] = (
    (r"^\s*-\s+name:\s*Enforce 350MB artifact budget\s*$", 2, "350MB budget x2"),
    (r"^\s*-\s+name:\s*Dependency release-age cooldown \(7d\)\s*$", 1, "7d cooldown"),
    (r"^\s*-\s+name:\s*Secret scan \(Gitleaks\)\s*$", 1, "Gitleaks"),
    (r"^\s*-\s+name:\s*Fail on CRITICAL vulnerabilities\s*$", 1, "CRITICAL gate"),
    (r"^\s*-\s+name:\s*Scan SBOM \(Trivy", 1, "SBOM Trivy scan"),
    (r"^\s*-\s+name:\s*Verify release assets\s*$", 1, "release asset verify"),
)

Finding = Dict[str, str]

# R8 (HN-RS2-1): a mutable script fetched and piped to a shell inside CI.
MUTABLE_INSTALLER_PATTERNS: Tuple[Tuple[str, str, str], ...] = (
    # remote fetch piped directly to a shell (multi-line window, no crossing another pipe)
    (r"(?s)(?:curl|wget|irm|iwr|invoke-webrequest)\b[^|]{0,600}\|\s*(?:sudo\s+)?(?:ba|z)?sh\b",
     "MUTABLE_INSTALLER", "remote fetch piped directly to a shell"),
    # content pulled from a mutable branch (commit-SHA paths stay legal)
    (r"raw\.githubusercontent\.com/[^'\"\s]+/(?:main|master|HEAD)(?:[/?'\"\s]|$)",
     "MUTABLE_BRANCH_FETCH", "raw GitHub content fetched from a mutable branch"),
    # PowerShell remote-code evaluation
    (r"(?is)\b(?:iex|invoke-expression)\s*\(?\s*['\"]?https?://",
     "REMOTE_CODE_EVAL", "remote script evaluated via Invoke-Expression"),
)

# R8 exemption: release.yml is byte-frozen by SEC-RS2-03; its two grandfathered
# install.sh sites (release.yml:250 and :369) are recorded as residual risk in
# SECURITY_EVIDENCE_MATRIX SEC-RS2-08 and must be removed when the channel freeze lifts.
MUTABLE_INSTALLER_EXEMPT: Tuple[str, ...] = (RELEASE_WORKFLOW,)

# R8b: a pinned release download without an in-file SHA-256 pin is not pinned.
PINNED_DOWNLOAD_RE = re.compile(r"github\.com/[^'\"\s]+/releases/download/")
SHA256_PIN_RE = re.compile(r"\b[a-f0-9]{64}\b")


def strip_yaml_comment(line: str) -> str:
    """Drop a YAML `#` comment, ignoring `#` inside single/double quotes."""
    single = False
    double = False
    for index, char in enumerate(line):
        if char == "'" and not double:
            single = not single
        elif char == '"' and not single:
            double = not double
        elif char == "#" and not single and not double:
            if index == 0 or line[index - 1] in " \t":
                return line[:index]
    return line


def strip_comments(text: str) -> str:
    return "\n".join(strip_yaml_comment(line) for line in text.splitlines())


def tokenize_error(text: str) -> Optional[str]:
    """Minimal stdlib tokenization check. Returns an error code or None."""
    if not text.strip():
        return "GUARD_PARSE_UNCERTAIN (empty workflow file)"
    for line in text.splitlines():
        prefix = line[: len(line) - len(line.lstrip())]
        if "\t" in prefix:
            return f"GUARD_PARSE_UNCERTAIN (tab indentation in workflow): {line[:60]!r}"
    if not any(re.match(r"^jobs\s*:", line) for line in text.splitlines()):
        return "GUARD_PARSE_UNCERTAIN (no top-level `jobs:` key)"
    return None


def extract_files_blocks(text: str) -> List[List[str]]:
    """Extract every `files: |` block (line-based, indent-aware)."""
    blocks: List[List[str]] = []
    lines = text.splitlines()
    index = 0
    while index < len(lines):
        match = re.match(r"^(\s*)files:\s*\|\s*$", lines[index])
        if not match:
            index += 1
            continue
        indent = len(match.group(1))
        body: List[str] = []
        cursor = index + 1
        while cursor < len(lines):
            candidate = lines[cursor]
            if not candidate.strip():
                cursor += 1
                continue
            candidate_indent = len(candidate) - len(candidate.lstrip())
            if candidate_indent <= indent:
                break
            body.append(strip_yaml_comment(candidate).strip())
            cursor += 1
        blocks.append([entry for entry in body if entry])
        index = cursor
    return blocks


def parse_allowlist(allowlist_text: Optional[str]) -> Tuple[List[str], Optional[str], str]:
    """R2: Phase 1 allowlist content is fixed to exactly `release.yml`."""
    if allowlist_text is None:
        return [], "ALLOWLIST_MISSING", "release-channels.allow missing or unreadable"
    entries = [
        line.strip()
        for line in allowlist_text.splitlines()
        if line.strip() and not line.strip().startswith("#")
    ]
    if not entries:
        return [], "ALLOWLIST_MISSING", "release-channels.allow is empty"
    if entries != PHASE1_ALLOWLIST:
        return entries, "ALLOWLIST_MISMATCH", (
            f"Phase 1 allowlist must be exactly {PHASE1_ALLOWLIST}, got {entries}"
        )
    return entries, None, "allowlist ok"


def rule_r1(workflows: Dict[str, str]) -> List[Finding]:
    if not workflows:
        return [{"rule": "R1", "code": "GUARD_NO_WORKFLOWS", "detail": "no workflow files found"}]
    findings: List[Finding] = []
    for name, text in sorted(workflows.items()):
        error_code = tokenize_error(text)
        if error_code:
            findings.append(
                {"rule": "R1", "code": "GUARD_PARSE_UNCERTAIN", "detail": f"{name}: {error_code}"}
            )
    return findings


def rule_r2(allowlist_text: Optional[str]) -> Tuple[List[Finding], List[str]]:
    entries, code, detail = parse_allowlist(allowlist_text)
    if code:
        return [{"rule": "R2", "code": code, "detail": detail}], entries
    return [], entries


def rule_r3_r4(workflows: Dict[str, str], allowlisted: Sequence[str]) -> List[Finding]:
    findings: List[Finding] = []
    for name, text in sorted(workflows.items()):
        if name in allowlisted:
            continue
        stripped = strip_comments(text)
        for signal in RELEASE_PUBLISH_SIGNALS:
            if signal in stripped:
                findings.append(
                    {
                        "rule": "R3",
                        "code": "NEW_RELEASE_CHANNEL",
                        "detail": f"{name} references release-publishing signal {signal!r}",
                    }
                )
        if re.search(r"contents:\s*write\b", stripped) or re.search(r"\bwrite-all\b", stripped):
            findings.append(
                {
                    "rule": "R4",
                    "code": "PRIVILEGE_OUTSIDE_ALLOWLIST",
                    "detail": f"{name} declares elevated write permission outside the allowlist",
                }
            )
    return findings


def step_extent(lines: Sequence[str], anchor: int) -> Optional[Tuple[int, int]]:
    """Index range ``[start, end)`` of the ``- `` step entry owning ``lines[anchor]``.

    Returns None when no owning step start can be located; the caller then fails
    closed — an sbom-action reference we cannot scope is an sbom-action
    reference we cannot prove is pinned.
    """
    anchor_indent = len(lines[anchor]) - len(lines[anchor].lstrip())
    start = anchor
    while start >= 0:
        match = STEP_START_RE.match(lines[start])
        if match and (start == anchor or len(match.group(1)) < anchor_indent):
            step_indent = len(match.group(1))
            end = start + 1
            while end < len(lines):
                candidate = lines[end]
                if not candidate.strip():
                    end += 1
                    continue
                if len(candidate) - len(candidate.lstrip()) <= step_indent:
                    break
                end += 1
            return start, end
        start -= 1
    return None


def step_with_block(lines: Sequence[str], extent: Tuple[int, int]) -> Optional[List[str]]:
    """Body lines of the step's ``with:`` mapping, or None if there is no ``with:``."""
    start, end = extent
    for index in range(start, end):
        match = WITH_BLOCK_START_RE.match(lines[index])
        if not match:
            continue
        with_indent = len(match.group(1))
        body: List[str] = []
        cursor = index + 1
        while cursor < end:
            candidate = lines[cursor]
            if not candidate.strip():
                cursor += 1
                continue
            if len(candidate) - len(candidate.lstrip()) <= with_indent:
                break
            body.append(candidate)
            cursor += 1
        return body
    return None


def rule_r3b(workflows: Dict[str, str], allowlisted: Sequence[str]) -> List[Finding]:
    """R3B: every ``anchore/sbom-action`` step must pin ``upload-release-assets: false``.

    Comments are stripped first, so the pin must be live YAML, never prose; a
    removed input and an input flipped to ``true`` both FAIL (HN-RS2-7
    revert-durability for the 8ccc3bd fix). An sbom-action reference whose owning
    step or ``with:`` block cannot be scoped is reported, not assumed pinned.
    """
    findings: List[Finding] = []
    for name, text in sorted(workflows.items()):
        if name in allowlisted:
            continue
        lines = strip_comments(text).splitlines()
        for index, line in enumerate(lines):
            if SBOM_ACTION_SIGNAL not in line:
                continue
            extent = step_extent(lines, index)
            if extent is None:
                findings.append(
                    {
                        "rule": "R3B",
                        "code": "SBOM_RELEASE_UPLOAD_UNPINNED",
                        "detail": (
                            f"{name}: cannot scope {SBOM_ACTION_SIGNAL!r} reference to a "
                            "step; upload pin unprovable"
                        ),
                    }
                )
                continue
            block = step_with_block(lines, extent)
            if block is None or not any(
                SBOM_UPLOAD_PIN_RE.match(entry) for entry in block
            ):
                findings.append(
                    {
                        "rule": "R3B",
                        "code": "SBOM_RELEASE_UPLOAD_UNPINNED",
                        "detail": (
                            f"{name}: {SBOM_ACTION_SIGNAL!r} step must keep "
                            "`upload-release-assets: false` in its `with:` block"
                        ),
                    }
                )
    return findings


def rule_r5(workflows: Dict[str, str]) -> List[Finding]:
    if RELEASE_WORKFLOW not in workflows:
        return [
            {
                "rule": "R5",
                "code": "RELEASE_WORKFLOW_MISSING",
                "detail": f"{RELEASE_WORKFLOW} not found among workflows",
            }
        ]
    blocks = extract_files_blocks(workflows[RELEASE_WORKFLOW])
    if len(blocks) != 2:
        return [
            {
                "rule": "R5",
                "code": "BLOCK_COUNT_MISMATCH",
                "detail": f"expected exactly 2 `files: |` blocks in release.yml, found {len(blocks)}",
            }
        ]
    union = frozenset(entry for block in blocks for entry in block)
    if union != EXPECTED_RELEASE_GLOBS:
        added = sorted(union - EXPECTED_RELEASE_GLOBS)
        missing = sorted(EXPECTED_RELEASE_GLOBS - union)
        return [
            {
                "rule": "R5",
                "code": "FILES_GLOB_SET_MISMATCH",
                "detail": f"release.yml files: set drifted; added={added} missing={missing}",
            }
        ]
    return []


def rule_r6(workflows: Dict[str, str]) -> List[Finding]:
    if RELEASE_WORKFLOW not in workflows:
        return []
    lines = [strip_yaml_comment(line) for line in workflows[RELEASE_WORKFLOW].splitlines()]
    findings: List[Finding] = []
    for pattern, minimum, label in REQUIRED_STEP_PATTERNS:
        hits = sum(1 for line in lines if re.match(pattern, line))
        if hits < minimum:
            findings.append(
                {
                    "rule": "R6",
                    "code": "GATE_STEP_MISSING",
                    "detail": f"release.yml must keep {minimum}x {label!r} step(s); found {hits}",
                }
            )
    return findings


def rule_r7(workflows: Dict[str, str]) -> List[Finding]:
    findings: List[Finding] = []
    for name, text in sorted(workflows.items()):
        if name == RUST_WORKFLOW:
            continue
        stripped = strip_comments(text)
        for signal in RUST_OUTPUT_SIGNALS:
            if signal in stripped:
                findings.append(
                    {
                        "rule": "R7",
                        "code": "RUST_OUTPUT_SIGNAL",
                        "detail": f"{name} contains Rust build/output literal {signal!r}",
                    }
                )
    return findings


def rule_r8(workflows: Dict[str, str]) -> List[Finding]:
    findings: List[Finding] = []
    for name, text in sorted(workflows.items()):
        if name in MUTABLE_INSTALLER_EXEMPT:
            continue
        stripped = strip_comments(text)  # comments never trip (and never satisfy) a rule
        for pattern, code, label in MUTABLE_INSTALLER_PATTERNS:
            if re.search(pattern, stripped):
                findings.append({"rule": "R8", "code": code,
                                 "detail": f"{name}: {label} ({pattern[:40]}...)"})
        if PINNED_DOWNLOAD_RE.search(stripped) and not SHA256_PIN_RE.search(stripped):
            findings.append({"rule": "R8", "code": "PINNED_DOWNLOAD_UNVERIFIED",
                             "detail": f"{name}: releases/download/ asset with no 64-hex SHA-256 pin in file"})
    return findings


def evaluate(workflows: Dict[str, str], allowlist_text: Optional[str]) -> List[Finding]:
    """Pure rule engine over in-memory workflow text (R1-R8, all fail-closed)."""
    findings = rule_r1(workflows)
    if findings:
        return findings
    allow_findings, allowlisted = rule_r2(allowlist_text)
    findings.extend(allow_findings)
    findings.extend(rule_r3_r4(workflows, allowlisted))
    findings.extend(rule_r3b(workflows, allowlisted))
    findings.extend(rule_r5(workflows))
    findings.extend(rule_r6(workflows))
    findings.extend(rule_r7(workflows))
    findings.extend(rule_r8(workflows))
    return findings


def load_workflows(repo_root: Path) -> Tuple[Dict[str, str], List[Finding]]:
    wf_dir = repo_root / WORKFLOWS_DIR
    workflows: Dict[str, str] = {}
    findings: List[Finding] = []
    if not wf_dir.is_dir():
        return workflows, [
            {"rule": "R1", "code": "GUARD_NO_WORKFLOWS", "detail": f"{wf_dir} does not exist"}
        ]
    paths = sorted(set(wf_dir.glob("*.yml")) | set(wf_dir.glob("*.yaml")))
    if not paths:
        return workflows, [
            {"rule": "R1", "code": "GUARD_NO_WORKFLOWS", "detail": f"{wf_dir} contains no workflows"}
        ]
    for path in paths:
        try:
            text = path.read_text(encoding="utf-8")
        except (OSError, UnicodeDecodeError) as error:
            findings.append(
                {
                    "rule": "R1",
                    "code": "GUARD_PARSE_UNCERTAIN",
                    "detail": f"{path.name} unreadable: {error}",
                }
            )
            continue
        # Tokenization (R1) is re-run fail-closed inside evaluate(); here we
        # only handle I/O/decoding, which yields no usable text at all.
        workflows[path.name] = text
    return workflows, findings


# --- Self-test fixtures (offline; the decision logic is what is under test) ---

BASELINE_RELEASE = """\
name: Build and Release EXE
on:
  push:
    tags:
      - 'v*' # Push events to matching v*
permissions:
  contents: write
jobs:
  security-scan:
    runs-on: ubuntu-latest
    steps:
    - name: Checkout repository
      uses: actions/checkout@v7
    - name: Secret scan (Gitleaks)
      uses: gitleaks/gitleaks-action@v3.0.0
    - name: Fail on CRITICAL vulnerabilities
      uses: aquasecurity/trivy-action@v0.36.0
    - name: Dependency release-age cooldown (7d)
      run: python3 check_pins.py
  build-windows:
    runs-on: windows-latest
    steps:
    - name: Enforce 350MB artifact budget
      run: echo budget
    - name: Scan SBOM (Trivy, fail on CRITICAL)
      run: trivy sbom sbom.spdx
    - name: Create Release and Upload Asset
      uses: softprops/action-gh-release@v2
      with:
        files: |
          dist/WhisperLive.exe
          sbom.spdx
        generate_release_notes: true
  build-linux:
    runs-on: ubuntu-latest
    steps:
    - name: Enforce 350MB artifact budget
      run: echo budget
    - name: Scan SBOM (Trivy, fail on CRITICAL)
      run: trivy sbom sbom.spdx
    - name: Verify release assets
      run: echo verify
    - name: Create Release and Upload Asset
      uses: softprops/action-gh-release@v2
      with:
        files: |
          dist-pkg/*.deb
          dist-pkg/*.rpm
          dist-pkg/*.pkg.tar.zst
          dist-pkg/*.AppImage
          sbom.spdx
        generate_release_notes: true
"""

BASELINE_RUST = """\
name: Rust Phase 1 Gates
on:
  pull_request:
permissions:
  contents: read
jobs:
  release-guard:
    runs-on: ubuntu-latest
    steps:
    - name: Checkout repository
      uses: actions/checkout@v7
"""

THIRD_WORKFLOW = """\
name: Sneaky Release
on:
  push:
    tags: ['v*']
permissions:
  contents: write
jobs:
  ship:
    runs-on: ubuntu-latest
    steps:
    - name: Checkout repository
      uses: actions/checkout@v7
    - name: Release
      uses: softprops/action-gh-release@v2
"""


def _rules(findings: Sequence[Finding]) -> set:
    return {finding["rule"] for finding in findings}


def self_test() -> int:
    failures: List[str] = []

    def expect(condition: bool, label: str) -> None:
        mark = "PASS" if condition else "FAIL"
        print(f"  [{mark}] {label}")
        if not condition:
            failures.append(label)

    base = {"release.yml": BASELINE_RELEASE, RUST_WORKFLOW: BASELINE_RUST}
    allowlist = "release.yml\n"

    findings = evaluate(dict(base), allowlist)
    expect(findings == [], f"baseline release.yml + rust-phase1.yml passes (got {findings})")

    mutated = dict(base)
    mutated["release.yml"] = BASELINE_RELEASE.replace(
        "- name: Enforce 350MB artifact budget\n", "", 1
    )
    findings = evaluate(mutated, allowlist)
    expect("R6" in _rules(findings), "one budget step removed => FAIL via R6")

    mutated = dict(base)
    mutated["release.yml"] = BASELINE_RELEASE.replace(
        "          dist/WhisperLive.exe\n",
        "          dist/WhisperLive.exe\n          target/release/*\n",
        1,
    )
    findings = evaluate(mutated, allowlist)
    expect("R5" in _rules(findings), "added target/release/* glob => FAIL via R5")

    mutated = dict(base)
    mutated["sneaky.yml"] = THIRD_WORKFLOW
    findings = evaluate(mutated, allowlist)
    expect("R3" in _rules(findings), "third workflow with softprops/action-gh-release => FAIL via R3")

    mutated = dict(base)
    mutated["elevated.yml"] = THIRD_WORKFLOW.replace(
        "uses: softprops/action-gh-release@v2\n", "run: echo hi\n"
    )
    findings = evaluate(mutated, allowlist)
    expect(
        "R4" in _rules(findings) and "R3" not in _rules(findings),
        "contents: write outside allowlist => FAIL via R4",
    )

    findings = evaluate(dict(base), "release.yml\nextra.yml\n")
    expect("R2" in _rules(findings), "tampered allowlist => FAIL via R2")

    mutated = {"release.yml": "name: broken\nno jobs here\n"}
    findings = evaluate(mutated, allowlist)
    expect("R1" in _rules(findings), "workflow without jobs: => FAIL via R1 (parse-uncertain)")

    # R8 fixture 1: mutable installer piped to a shell in a non-frozen workflow.
    findings = evaluate(dict(base), allowlist)
    expect(findings == [], "baseline still passes with R8 active (over-broad regex guard)")
    mutated = dict(base)
    mutated[RUST_WORKFLOW] = BASELINE_RUST + (
        "- name: bootstrap\n  run: curl -fsSL https://example.com/install.sh | sh\n"
    )
    findings = evaluate(mutated, allowlist)
    expect("R8" in _rules(findings), "curl|sh installer in rust-phase1 => FAIL via R8")

    # R8 fixture 2: release.yml is exempt (SEC-RS2-03 byte-freeze); all rules stay quiet.
    mutated = dict(base)
    mutated["release.yml"] = BASELINE_RELEASE.replace(
        "    - name: Checkout repository\n",
        "    - name: Checkout repository\n      run: curl -fsSL https://example.com/install.sh | sh\n",
        1,
    )
    findings = evaluate(mutated, allowlist)
    expect(findings == [], f"release.yml install.sh exempt from R8 (got {findings})")

    # R8 fixture 3: a commented-out curl|sh neither trips nor satisfies the rule.
    mutated = dict(base)
    mutated[RUST_WORKFLOW] = BASELINE_RUST + "# curl -fsSL https://example.com/install.sh | sh\n"
    findings = evaluate(mutated, allowlist)
    expect(findings == [], f"commented curl|sh is neutral (got {findings})")

    # R8 fixture 4: releases/download without (and with) an in-file 64-hex SHA-256 pin.
    mutated = dict(base)
    mutated[RUST_WORKFLOW] = BASELINE_RUST + (
        "  run: curl -o t https://github.com/x/y/releases/download/1/t.tgz\n"
    )
    findings = evaluate(mutated, allowlist)
    expect(
        any(f.get("code") == "PINNED_DOWNLOAD_UNVERIFIED" for f in findings),
        "releases/download with no SHA-256 pin => FAIL via R8b",
    )
    mutated[RUST_WORKFLOW] = BASELINE_RUST + (
        "  run: curl -o t https://github.com/x/y/releases/download/1/t.tgz\n"
        '  TRIVY_SHA256="aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899"\n'
    )
    findings = evaluate(mutated, allowlist)
    expect(findings == [], f"releases/download with 64-hex SHA-256 pin passes (got {findings})")

    # R3B fixtures 1+2 (HN-RS2-7): the 8ccc3bd pin must be revert-durable —
    # deleting the input or flipping it to `true` both FAIL; the exact
    # `upload-release-assets: false` pin keeps the gate green.
    sbom_step_pinned = (
        "    - name: Generate SBOM\n"
        "      uses: anchore/sbom-action@v0.24.3\n"
        "      with:\n"
        "        path: .\n"
        "        format: spdx\n"
        "        upload-release-assets: false\n"
    )
    mutated = dict(base)
    mutated[RUST_WORKFLOW] = BASELINE_RUST + sbom_step_pinned.replace(
        "        upload-release-assets: false\n", "", 1
    )
    findings_removed = evaluate(mutated, allowlist)
    mutated[RUST_WORKFLOW] = BASELINE_RUST + sbom_step_pinned.replace(
        "upload-release-assets: false", "upload-release-assets: true", 1
    )
    findings_true = evaluate(mutated, allowlist)
    expect(
        any(f.get("rule") == "R3B" for f in findings_removed)
        and any(f.get("rule") == "R3B" for f in findings_true),
        "sbom-action pin removed or flipped to true => FAIL via R3B",
    )

    mutated = dict(base)
    mutated[RUST_WORKFLOW] = BASELINE_RUST + sbom_step_pinned
    findings = evaluate(mutated, allowlist)
    expect(
        findings == [],
        f"sbom-action pinned to upload-release-assets: false passes (got {findings})",
    )

    if failures:
        print(f"SELF-TEST FAIL: {len(failures)} fixture(s) violated expectations")
        return 1
    print("SELF-TEST PASS: all release-guard fixtures behaved fail-closed")
    return 0


def write_report(path: Path, payload: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def append_summary(payload: dict) -> None:
    summary_path = os.environ.get("GITHUB_STEP_SUMMARY")
    if not summary_path:
        return
    lines = ["", "### release-guard", "", "| check | value |", "| --- | --- |"]
    lines.append(f"| status | **{payload['status']}** |")
    lines.append(f"| workflows scanned | {len(payload['workflows'])} |")
    lines.append(f"| findings | {len(payload['findings'])} |")
    for finding in payload["findings"]:
        lines.append(f"| {finding['rule']} {finding['code']} | {finding['detail']} |")
    with open(summary_path, "a", encoding="utf-8") as handle:
        handle.write("\n".join(lines) + "\n")


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="Gate R: release-channel freeze (fail-closed)")
    parser.add_argument("--self-test", action="store_true", help="run embedded offline fixtures")
    parser.add_argument("--repo-root", default=".", help="repository root (default: .)")
    parser.add_argument(
        "--allowlist",
        default=None,
        help="allowlist path (default: $RELEASE_ALLOWLIST or .github/scripts/release-channels.allow)",
    )
    parser.add_argument("--report", default=None, help="write a JSON report to this path")
    args = parser.parse_args(argv)

    if args.self_test:
        return self_test()

    root = Path(args.repo_root)
    allowlist_rel = args.allowlist or os.environ.get("RELEASE_ALLOWLIST") or DEFAULT_ALLOWLIST
    allowlist_path = root / allowlist_rel
    try:
        allowlist_text = allowlist_path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError):
        allowlist_text = None

    workflows, findings = load_workflows(root)
    findings = findings + evaluate(workflows, allowlist_text)
    payload = {
        "status": "PASS" if not findings else "FAIL",
        "allowlist": allowlist_rel,
        "workflows": sorted(workflows),
        "findings": findings,
    }
    print(f"release guard: {payload['status']} ({len(workflows)} workflow(s), {len(findings)} finding(s))")
    for finding in findings:
        print(f"FAIL {finding['rule']} {finding['code']}: {finding['detail']}")
    if args.report:
        write_report(Path(args.report), payload)
    append_summary(payload)
    return 0 if not findings else 1


if __name__ == "__main__":
    sys.exit(main())
