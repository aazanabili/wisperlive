#!/usr/bin/env python3
"""Gate B — 350 MB artifact budget for Rust build outputs (a10 section 6.1).

Byte-identical budget to release.yml: 350 * 1024 * 1024 = 367001600. The
workflow passes `--budget-bytes ${{ env.BUDGET_BYTES }}`; `--self-test` asserts
the script default and the workflow env are equal so the two constants cannot
drift apart silently.

Payload set (per OS): every top-level build output matching
`target/release/*.exe|*.dll|*.so|*.dylib` (excludes deps/, build/ - not
shippable), plus the whole of `crates/dist-rust/` when it exists, plus every
`--require-glob` match (a required binary is always measured). Limits: each
file <= budget AND payload sum <= budget. `--require-match` fails when a
required glob matches nothing or the payload measures 0 bytes - a budget check
that silently measured nothing is a bypass, not a gate.

Stdlib only. `--self-test` is offline and proves the checker FAILs at 351 MB.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import sys
import tempfile
from pathlib import Path
from typing import Dict, List, Optional, Sequence, Tuple

DEFAULT_BUDGET_BYTES = 367001600  # 350 * 1024 * 1024
PAYLOAD_GLOBS: Tuple[str, ...] = (
    "target/release/*.exe",
    "target/release/*.dll",
    "target/release/*.so",
    "target/release/*.dylib",
)
DIST_RUST_DIR = "crates/dist-rust"
WORKFLOW_RELATIVE = Path("..") / "workflows" / "rust-phase1.yml"

PayloadFile = Tuple[str, int]


def collect_payload(root: Path, require_globs: Sequence[str]) -> Tuple[List[PayloadFile], Dict[str, int]]:
    """Return (sorted payload files with sizes, required-glob match counts)."""
    collected: Dict[str, int] = {}

    def add(path: Path) -> None:
        if not path.is_file():
            return
        try:
            relative = path.relative_to(root).as_posix()
            size = path.stat().st_size
        except (OSError, ValueError):
            return
        collected[relative] = size

    for pattern in PAYLOAD_GLOBS:
        for match in sorted(root.glob(pattern)):
            add(match)
    staged = root / DIST_RUST_DIR
    if staged.is_dir():
        for match in sorted(staged.rglob("*")):
            add(match)
    required_counts: Dict[str, int] = {}
    for pattern in require_globs:
        matches = [match for match in root.glob(pattern) if match.is_file()]
        required_counts[pattern] = len(matches)
        for match in matches:
            add(match)
    files = sorted(collected.items(), key=lambda item: item[0])
    return files, required_counts


def evaluate(
    files: Sequence[PayloadFile],
    budget_bytes: int,
    require_match: bool,
    required_counts: Dict[str, int],
) -> List[str]:
    """Return budget violations (empty list = within budget)."""
    findings: List[str] = []
    if require_match:
        if required_counts:
            for pattern, count in sorted(required_counts.items()):
                if count == 0:
                    findings.append(f"REQUIRED_GLOB_UNMATCHED: {pattern} matched no build output")
        elif not files:
            findings.append("PAYLOAD_EMPTY: --require-match measured zero bytes (bypass, not a gate)")
    total = 0
    for relative, size in files:
        total += size
        if size > budget_bytes:
            findings.append(
                f"FILE_OVER_BUDGET: {relative} is {size} bytes > {budget_bytes} byte budget"
            )
    if total > budget_bytes:
        findings.append(f"PAYLOAD_SUM_OVER_BUDGET: payload {total} bytes > {budget_bytes} byte budget")
    if files:
        print(
            f"measured {len(files)} file(s), {total} bytes "
            f"({budget_bytes - total} bytes headroom of {budget_bytes})"
        )
    return findings


def build_report(
    files: Sequence[PayloadFile],
    budget_bytes: int,
    require_match: bool,
    required_counts: Dict[str, int],
    findings: Sequence[str],
) -> dict:
    total = sum(size for _, size in files)
    return {
        "status": "PASS" if not findings else "FAIL",
        "budget_bytes": budget_bytes,
        "payload_sum_bytes": total,
        "headroom_bytes": budget_bytes - total,
        "file_count": len(files),
        "files": [{"path": relative, "bytes": size} for relative, size in files],
        "require_match": require_match,
        "required_globs": dict(sorted(required_counts.items())),
        "findings": list(findings),
    }


def write_report(path: Path, payload: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def append_summary(payload: dict) -> None:
    summary_path = os.environ.get("GITHUB_STEP_SUMMARY")
    if not summary_path:
        return
    lines = [
        "",
        "### Enforce 350MB artifact budget (Rust)",
        "",
        "| metric | value |",
        "| --- | --- |",
        f"| status | **{payload['status']}** |",
        f"| budget (bytes) | {payload['budget_bytes']} |",
        f"| payload (bytes) | {payload['payload_sum_bytes']} |",
        f"| headroom (bytes) | {payload['headroom_bytes']} |",
        f"| files measured | {payload['file_count']} |",
    ]
    for finding in payload["findings"]:
        lines.append(f"| FAIL | {finding} |")
    with open(summary_path, "a", encoding="utf-8") as handle:
        handle.write("\n".join(lines) + "\n")


def _write_fixture_file(path: Path, size: int) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "wb") as handle:
        handle.seek(size - 1)
        handle.write(b"\0")


def self_test() -> int:
    failures: List[str] = []

    def expect(condition: bool, label: str) -> None:
        mark = "PASS" if condition else "FAIL"
        print(f"  [{mark}] {label}")
        if not condition:
            failures.append(label)

    expect(DEFAULT_BUDGET_BYTES == 350 * 1024 * 1024, "default budget == 350 * 1024 * 1024")

    workflow_path = (Path(__file__).resolve().parent / WORKFLOW_RELATIVE).resolve()
    if not workflow_path.is_file():
        expect(False, f"workflow {workflow_path} exists (constant cross-check)")
    else:
        workflow_text = workflow_path.read_text(encoding="utf-8")
        match = re.search(r"BUDGET_BYTES:\s*(\d+)", workflow_text)
        expect(
            match is not None and int(match.group(1)) == DEFAULT_BUDGET_BYTES,
            "workflow env BUDGET_BYTES == script default (constants cannot drift)",
        )
        expect(
            "--budget-bytes" in workflow_text and "--require-match" in workflow_text,
            "workflow invokes the budget script with --budget-bytes and --require-match",
        )

    scratch = Path(tempfile.mkdtemp(prefix="wl-budget-selftest-"))
    try:
        inside = scratch / "target" / "release" / "wl-config-tool.exe"
        _write_fixture_file(inside, 349 * 1024 * 1024)
        files, counts = collect_payload(scratch, [])
        findings = evaluate(files, DEFAULT_BUDGET_BYTES, False, counts)
        expect(
            not findings and files and files[0][1] == 349 * 1024 * 1024,
            f"349 MB fixture => PASS (got {findings})",
        )

        _write_fixture_file(inside, 351 * 1024 * 1024)
        files, counts = collect_payload(scratch, [])
        findings = evaluate(files, DEFAULT_BUDGET_BYTES, False, counts)
        expect(
            any(finding.startswith("FILE_OVER_BUDGET") for finding in findings),
            "351 MB fixture => FAIL via FILE_OVER_BUDGET",
        )

        empty = scratch / "empty"
        empty.mkdir(exist_ok=True)
        files, counts = collect_payload(empty, ["target/release/renamed-binary*"])
        findings = evaluate(files, DEFAULT_BUDGET_BYTES, True, counts)
        expect(
            any(finding.startswith("REQUIRED_GLOB_UNMATCHED") for finding in findings),
            "--require-match with zero matches => FAIL",
        )

        files, counts = collect_payload(empty, [])
        findings = evaluate(files, DEFAULT_BUDGET_BYTES, True, counts)
        expect(
            any(finding.startswith("PAYLOAD_EMPTY") for finding in findings),
            "--require-match with empty payload => FAIL (0 bytes is a bypass)",
        )

        over_sum = [
            ("a.bin", 200 * 1024 * 1024),
            ("b.bin", 180 * 1024 * 1024),
        ]
        findings = evaluate(over_sum, DEFAULT_BUDGET_BYTES, False, {})
        expect(
            any(finding.startswith("PAYLOAD_SUM_OVER_BUDGET") for finding in findings)
            and not any(finding.startswith("FILE_OVER_BUDGET") for finding in findings),
            "two in-limit files summing over budget => FAIL via PAYLOAD_SUM_OVER_BUDGET",
        )
    finally:
        shutil.rmtree(scratch, ignore_errors=True)

    if failures:
        print(f"SELF-TEST FAIL: {len(failures)} fixture(s) violated expectations")
        return 1
    print("SELF-TEST PASS: all artifact-budget fixtures behaved fail-closed")
    return 0


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="Gate B: 350 MB artifact budget (Rust outputs)")
    parser.add_argument("--self-test", action="store_true", help="run embedded offline fixtures")
    parser.add_argument("--root", "--repo-root", dest="root", default=".", help="build root (default: .)")
    parser.add_argument("--budget-bytes", type=int, default=DEFAULT_BUDGET_BYTES)
    parser.add_argument("--require-match", action="store_true", help="fail when a required glob matches nothing")
    parser.add_argument(
        "--require-glob",
        action="append",
        default=[],
        dest="require_globs",
        help="glob that must match a build output (repeatable); matched files are always measured",
    )
    parser.add_argument("--report", default=None, help="write a JSON report to this path")
    args = parser.parse_args(argv)

    if args.self_test:
        return self_test()
    if args.budget_bytes <= 0:
        print("FAIL INVALID_BUDGET: --budget-bytes must be positive", file=sys.stderr)
        return 1

    root = Path(args.root)
    files, required_counts = collect_payload(root, args.require_globs)
    findings = evaluate(files, args.budget_bytes, args.require_match, required_counts)
    payload = build_report(files, args.budget_bytes, args.require_match, required_counts, findings)
    print(f"artifact budget: {payload['status']}")
    for finding in findings:
        print(f"FAIL {finding}")
    if args.report:
        write_report(Path(args.report), payload)
    append_summary(payload)
    return 0 if not findings else 1


if __name__ == "__main__":
    sys.exit(main())
