"""QA-only regression runner for the Tier 3 Phase-3 gate (HN-RS2-1).

Executes the mandated full-Python-regression command

    python -m unittest discover -p "test_*.py"

as a child process (same interpreter, same argv, same working directory),
forwards its stdout/stderr verbatim, and appends one machine-readable summary
line derived from unittest's OWN summary lines (`Ran N tests`,
`OK (skipped=N)`, `FAILED (failures=N, errors=N, skipped=N)`).

Why the extra line exists: `factory-gate.mjs qa-run` derives test counts from
runner output via a generic `N passed` pattern; a plain unittest summary
(`Ran 652 tests ... OK (skipped=9)`) contains no such phrase, so an all-green
unittest run would otherwise be misreported as `PARTIAL / 0 tests executed`.
Every number printed here is parsed from unittest's real output - nothing is
hard-coded or assumed. If no count can be parsed the runner fails closed with
a non-zero exit (exit code 0 with 0 tests executed is never a PASS).

Ownership: QA test allowlist (`tests/*`). No production file is read or
written beyond executing standard-library test discovery itself.
"""

from __future__ import annotations

import re
import subprocess
import sys

DISCOVER_ARGV = ("-m", "unittest", "discover", "-p", "test_*.py")


def parse_counts(stderr_text: str) -> tuple[int, int, int, int]:
    """Return (ran, failures, errors, skipped) from unittest's own summary."""
    ran = re.search(r"Ran\s+(\d+)\s+tests?", stderr_text)
    failures = re.search(r"failures=(\d+)", stderr_text)
    errors = re.search(r"errors=(\d+)", stderr_text)
    skipped = re.search(r"skipped=(\d+)", stderr_text)
    return (
        int(ran.group(1)) if ran else 0,
        int(failures.group(1)) if failures else 0,
        int(errors.group(1)) if errors else 0,
        int(skipped.group(1)) if skipped else 0,
    )


def format_summary(ran: int, failures: int, errors: int, skipped: int) -> str:
    passed = max(0, ran - failures - errors - skipped)
    return (
        f"REGRESSION SUMMARY: {passed} passed, {skipped} skipped, "
        f"{failures} failed, {errors} errors (ran {ran})"
    )


def main() -> int:
    command = [sys.executable, *DISCOVER_ARGV]
    print(f'EXEC: -m unittest discover -p "test_*.py"', flush=True)
    proc = subprocess.run(
        command, capture_output=True, text=True, encoding="utf-8", errors="replace"
    )
    if proc.stdout:
        sys.stdout.write(proc.stdout)
    if proc.stderr:
        sys.stderr.write(proc.stderr)

    ran, failures, errors, skipped = parse_counts(proc.stderr or "")
    if ran == 0:
        print(
            "REGRESSION SUMMARY: 0 tests parsed from unittest output - failing closed",
            flush=True,
        )
        return 1
    print(format_summary(ran, failures, errors, skipped), flush=True)
    return proc.returncode if proc.returncode is not None else 1


if __name__ == "__main__":
    sys.exit(main())
