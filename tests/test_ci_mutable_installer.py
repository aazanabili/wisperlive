"""Deterministic reproduction test for defect HN-RS2-1 / SEC-RS2-08.

Defect under test (`.github/workflows/rust-phase1.yml`, step `Scan Rust SBOM
(Trivy, fail on CRITICAL)`, currently line 311):

    curl -sSfL https://raw.githubusercontent.com/aquasecurity/trivy/main/contrib/install.sh | sh -s -- -b "$TRIVY_DIR" v0.76.2

The `v0.76.2` argument pins only the binary version; the *installer script* is
fetched live from the mutable `main` branch of `aquasecurity/trivy` and piped
into a shell on every CI run (supply-chain risk against the CRITICAL gate).

Mode C Stage 2 contract: this test MUST FAIL while the defect exists. A green
run invalidates the reproduction. It must PASS only after `worker-executor`
replaces the bootstrap with a checksum-pinned release download
(`.orchestrator/proposals/a10-trivy-pin.md` section 3.2).

Expected-behavior source (never production logic): a10-trivy-pin.md sections 1,
3.2 and 6 -- the same three R8 patterns (F5) and the R8b in-file SHA-256 pin
rule (F6). This test reads the workflow file as static text; it does not import
or mirror `check_release_guard.py` (that file gains R8 in a later phase).

QA allowlist scope: `tests/*` only. No production, config, or governance file
is read beyond the single CI workflow under test.
"""

from __future__ import annotations

import re
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
WORKFLOW_REL = ".github/workflows/rust-phase1.yml"
WORKFLOW = REPO_ROOT / WORKFLOW_REL

# a10-trivy-pin.md section 6, MUTABLE_INSTALLER_PATTERNS (F5) -- rule parity.
MUTABLE_INSTALLER_PATTERNS: tuple[tuple[str, str, str], ...] = (
    (
        "MUTABLE_INSTALLER",
        r"(?s)(?:curl|wget|irm|iwr|invoke-webrequest)\b[^|]{0,600}\|"
        r"\s*(?:sudo\s+)?(?:ba|z)?sh\b",
        "remote fetch piped directly to a shell",
    ),
    (
        "MUTABLE_BRANCH_FETCH",
        r"raw\.githubusercontent\.com/[^'\"\s]+/(?:main|master|HEAD)"
        r"(?:[/?'\"\s]|$)",
        "raw GitHub content fetched from a mutable branch",
    ),
    (
        "REMOTE_CODE_EVAL",
        r"(?is)\b(?:iex|invoke-expression)\s*\(?\s*['\"]?https?://",
        "remote script evaluated via Invoke-Expression",
    ),
)

# a10-trivy-pin.md section 6, R8b (F6).
PINNED_DOWNLOAD_RE = re.compile(r"github\.com/[^'\"\s]+/releases/download/")
SHA256_PIN_RE = re.compile(r"\b[a-f0-9]{64}\b")

# Anti-vacuity anchors: the workflow must still contain the gate this test
# protects, so an emptied/gutted file can never manufacture a PASS.
SBOM_STEP_NAME = "Scan Rust SBOM (Trivy, fail on CRITICAL)"
SBOM_SCAN_CMD = "trivy sbom"


def _strip_comments(text: str) -> str:
    """Blank out YAML comments (full-line and quote-aware inline).

    Mirrors the guard semantics: a commented-out `curl | sh` must neither trip
    the check nor satisfy the SHA-256 pin requirement.
    """
    out: list[str] = []
    for line in text.splitlines():
        stripped = line.lstrip()
        if not stripped or stripped.startswith("#"):
            out.append("")
            continue
        kept: list[str] = []
        in_single = in_double = False
        for index, char in enumerate(line):
            if char == "'" and not in_double:
                in_single = not in_single
            elif char == '"' and not in_single:
                in_double = not in_double
            elif (
                char == "#"
                and not in_single
                and not in_double
                and (index == 0 or line[index - 1] in " \t")
            ):
                break
            kept.append(char)
        out.append("".join(kept))
    return "\n".join(out)


def _first_match_line(pattern: str, text: str) -> tuple[int, str]:
    """Return (1-based line number, matched snippet) for the first match."""
    match = re.search(pattern, text)
    if match is None:
        return 0, ""
    line_no = text.count("\n", 0, match.start()) + 1
    snippet = match.group(0).replace("\n", "\\n")
    if len(snippet) > 160:
        snippet = snippet[:157] + "..."
    return line_no, snippet


class RustPhase1MutableInstallerTest(unittest.TestCase):
    """HN-RS2-1: mutable-branch installer piped to a shell in CI."""

    @classmethod
    def setUpClass(cls) -> None:
        if not WORKFLOW.is_file():
            raise AssertionError(
                f"{WORKFLOW_REL} is missing; the workflow under test must exist"
            )
        cls.raw_text = WORKFLOW.read_text(encoding="utf-8")
        cls.text = _strip_comments(cls.raw_text)

    def test_workflow_gate_step_still_present(self) -> None:
        """Anti-vacuity: the SBOM scan gate exists (deleting it cannot pass)."""
        self.assertIn(
            SBOM_STEP_NAME,
            self.text,
            f"{WORKFLOW_REL}: required SBOM scan step not found",
        )
        self.assertIn(
            SBOM_SCAN_CMD,
            self.text,
            f"{WORKFLOW_REL}: required `trivy sbom` invocation not found",
        )

    def test_bootstrap_installer_not_piped_to_shell(self) -> None:
        """(a1) curl/wget/irm/iwr fetch piped into sh/bash/zsh is forbidden."""
        code, pattern, label = MUTABLE_INSTALLER_PATTERNS[0]
        line_no, snippet = _first_match_line(pattern, self.text)
        self.assertEqual(
            0,
            line_no,
            f"{WORKFLOW_REL}:{line_no}: {code} - {label}: {snippet}",
        )

    def test_mutable_branch_raw_github_fetch_absent(self) -> None:
        """(a2) raw.githubusercontent.com pinned to main|master|HEAD is forbidden."""
        code, pattern, label = MUTABLE_INSTALLER_PATTERNS[1]
        line_no, snippet = _first_match_line(pattern, self.text)
        self.assertEqual(
            0,
            line_no,
            f"{WORKFLOW_REL}:{line_no}: {code} - {label}: {snippet}",
        )

    def test_no_remote_code_evaluation(self) -> None:
        """(a3) `iex https://...` / Invoke-Expression of a URL is forbidden."""
        code, pattern, label = MUTABLE_INSTALLER_PATTERNS[2]
        line_no, snippet = _first_match_line(pattern, self.text)
        self.assertEqual(
            0,
            line_no,
            f"{WORKFLOW_REL}:{line_no}: {code} - {label}: {snippet}",
        )

    def test_release_assets_have_in_file_sha256_pin(self) -> None:
        """(b) Each github releases/download/ asset needs a 64-hex pin in-file."""
        assets = PINNED_DOWNLOAD_RE.findall(self.text)
        pins = SHA256_PIN_RE.findall(self.text)
        for asset in assets:
            line_no = self.text.count("\n", 0, self.text.index(asset)) + 1
            self.assertTrue(
                pins,
                f"{WORKFLOW_REL}:{line_no}: PINNED_DOWNLOAD_UNVERIFIED - "
                f"{asset} has no 64-hex SHA-256 pin in file",
            )


if __name__ == "__main__":
    unittest.main(verbosity=2, failfast=True)
