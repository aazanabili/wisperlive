"""QA regression assertions for the a10 `upload-release-assets: false` fix.

Task: T-2026-11-29-track0-live-ci (Tier 2) — deterministic 403 of
`Generate SBOM (SPDX)` (run 46285707488) on v* tag pushes under
`permissions: contents: read`. Proposal: a10-sbom-release-attach.md §7.

Owner: qa-test-assurance (test allowlist `tests/*`). This file performs
READ-ONLY assertions against the working tree + git index; it never edits
production code, workflows, or governance files.

Run: `uv run --with pyyaml --with pytest pytest -p no:cacheprovider -v tests/test_qa_sbom_release_attach.py`
(PyYAML/pytest are not repo dependencies; they are resolved ephemerally by
`uv run`, and `no:cacheprovider` keeps the repo workspace fingerprint stable).
"""

from __future__ import annotations

import subprocess
from pathlib import Path

import yaml

REPO_ROOT = Path(__file__).resolve().parents[1]
RUST_WF_REL = ".github/workflows/rust-phase1.yml"
RELEASE_WF_REL = ".github/workflows/release.yml"
RUST_WF = REPO_ROOT / RUST_WF_REL
RELEASE_WF = REPO_ROOT / RELEASE_WF_REL


def _git(*args: str) -> str:
    """Run a read-only git command in the repo root; return stdout."""
    proc = subprocess.run(
        ["git", "-c", "core.quotepath=false", *args],
        cwd=REPO_ROOT,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    if proc.returncode != 0:
        raise AssertionError(f"git {' '.join(args)} failed: {proc.stderr.strip()}")
    return proc.stdout


def _rust_doc() -> dict:
    doc = yaml.safe_load(RUST_WF.read_text(encoding="utf-8"))
    assert isinstance(doc, dict), f"{RUST_WF_REL} did not parse to a YAML mapping"
    return doc


def _sbom_steps(doc: dict) -> list[dict]:
    steps = []
    for job in (doc.get("jobs") or {}).values():
        if not isinstance(job, dict):
            continue
        for step in job.get("steps") or []:
            if isinstance(step, dict) and str(step.get("uses", "")).startswith(
                "anchore/sbom-action"
            ):
                steps.append(step)
    return steps


def test_workflow_yaml_parses() -> None:
    """Both workflow files must parse as valid YAML mappings."""
    rust = yaml.safe_load(RUST_WF.read_text(encoding="utf-8"))
    release = yaml.safe_load(RELEASE_WF.read_text(encoding="utf-8"))
    assert isinstance(rust, dict), f"{RUST_WF_REL} did not parse to a YAML mapping"
    assert isinstance(release, dict), f"{RELEASE_WF_REL} did not parse to a YAML mapping"
    assert rust.get("jobs"), f"{RUST_WF_REL} parsed but has no jobs"


def test_sbom_step_disables_release_asset_upload() -> None:
    """The anchore/sbom-action step must pin `upload-release-assets: false`."""
    steps = _sbom_steps(_rust_doc())
    assert len(steps) == 1, f"expected exactly 1 anchore/sbom-action step, got {len(steps)}"
    value = (steps[0].get("with") or {}).get("upload-release-assets")
    assert value is False or (
        isinstance(value, str) and value.strip().lower() == "false"
    ), f"with.upload-release-assets = {value!r}; expected false (run 46285707488 fix)"


def test_permissions_contents_read_unchanged() -> None:
    """Top-level `permissions` must remain `contents: read` only (no elevation)."""
    perms = _rust_doc().get("permissions")
    assert perms == {"contents": "read"}, (
        f"top-level permissions = {perms!r}; expected {{'contents': 'read'}}"
    )


def test_release_yml_zero_delta() -> None:
    """release.yml (allowlisted release channel, byte-freeze) must be untouched."""
    status = _git("status", "--porcelain", "--", RELEASE_WF_REL)
    diff = _git("diff", "--name-only", "HEAD", "--", RELEASE_WF_REL)
    assert status.strip() == "", f"release.yml dirty in status: {status.strip()!r}"
    assert diff.strip() == "", f"release.yml has diff vs HEAD: {diff.strip()!r}"


def test_rust_phase1_delta_scope_minimal() -> None:
    """Delta vs HEAD = comment block + exactly the one input line; no deletions."""
    diff = _git("diff", "HEAD", "--", RUST_WF_REL)
    added = [
        line[1:]
        for line in diff.splitlines()
        if line.startswith("+") and not line.startswith("+++")
    ]
    deleted = [
        line[1:]
        for line in diff.splitlines()
        if line.startswith("-") and not line.startswith("---")
    ]
    assert not deleted, f"unexpected deletions in {RUST_WF_REL}: {deleted!r}"
    assert any(
        line.strip() == "upload-release-assets: false" for line in added
    ), f"input line not present in added lines: {added!r}"
    unexpected = [
        line
        for line in added
        if line.strip()
        and not line.strip().startswith("#")
        and line.strip() != "upload-release-assets: false"
    ]
    assert not unexpected, f"unexpected added lines outside the approved delta: {unexpected!r}"


if __name__ == "__main__":
    import sys

    failures = 0
    for fn in (
        test_workflow_yaml_parses,
        test_sbom_step_disables_release_asset_upload,
        test_permissions_contents_read_unchanged,
        test_release_yml_zero_delta,
        test_rust_phase1_delta_scope_minimal,
    ):
        try:
            fn()
            print(f"CHECK {fn.__name__}: PASS")
        except AssertionError as exc:
            failures += 1
            print(f"CHECK {fn.__name__}: FAIL - {exc}")
    sys.exit(1 if failures else 0)
