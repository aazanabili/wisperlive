#!/usr/bin/env python3
"""Gate C — 7-day crate cooldown over Cargo.lock (a10-rust-phase1.md section 7).

Authority is `Cargo.lock` (the complete, transitive, byte-exact resolve), never
`Cargo.toml`: a Cargo.toml-keyed check misses transitive crates = bypass.

Decision rules (fail-closed):
  source absent            -> SKIP (workspace/path member, counted in report)
  crates.io registry/sparse-> CHECK (age must be >= --cooldown-days)
  git+...                  -> FAIL (no publish date exists; banned in Phase 1)
  any other registry       -> FAIL (foreign/unverifiable source)
  network/404/missing ver. -> FAIL (mirrors release.yml's PyPI cooldown step)

Age semantics: `versions[].created_at` from GET /api/v1/crates/{name} is the
per-version publish timestamp (verified against the live crates.io API on
2026-11-18: serde_json 1.0.149 -> 2026-01-06, while the crate-level first
publish date is 2015). The report records which semantic was used.

Stdlib only: tomllib (Python 3.11+), urllib, json. `--self-test` is fully
offline (fixtures supply timestamps/`now`; the decision logic is under test).
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import tempfile
import time
import tomllib
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Callable, Dict, List, Optional, Sequence, Tuple

CRATES_IO_SOURCES = frozenset(
    {
        "registry+https://github.com/rust-lang/crates.io-index",
        "sparse+https://index.crates.io/",
    }
)
API_URL = "https://crates.io/api/v1/crates/{name}"
USER_AGENT = "wisperlive-crate-cooldown-gate/1.0"
REQUEST_TIMEOUT_S = 30
RETRY_DELAYS_S = (1, 2, 4)
DEFAULT_COOLDOWN_DAYS = 7
LOCK_NAME = "Cargo.lock"
MANIFEST_NAME = "Cargo.toml"
# Discovery denylist: build/env/agent directories are not workspace roots.
SKIP_DIRS = frozenset({"target", ".git", "node_modules", "venv", ".venv", ".worktrees", "__pycache__"})
AGE_SEMANTICS = (
    "versions[].created_at (per-version publish timestamp; "
    "verified against the live crates.io API on 2026-11-18)"
)

Finding = Dict[str, str]
Package = Dict[str, str]
Entry = Dict[str, object]
Fetcher = Callable[[str, str], Tuple[datetime, bool]]


class CooldownVerifyError(Exception):
    """Raised when a crate's publish age cannot be positively verified."""


def discover_locks(repo_root: Path) -> List[Path]:
    found: List[Path] = []
    for dirpath, dirnames, filenames in os.walk(repo_root):
        dirnames[:] = sorted(name for name in dirnames if name not in SKIP_DIRS)
        if LOCK_NAME in filenames:
            found.append(Path(dirpath) / LOCK_NAME)
    return sorted(found)


def layout_findings(locks: Sequence[Path]) -> List[Finding]:
    """Orphan lock (no sibling Cargo.toml) or >1 workspace root => escalate."""
    findings: List[Finding] = []
    roots = set()
    for lock in locks:
        if not (lock.parent / MANIFEST_NAME).is_file():
            findings.append(
                {
                    "code": "ORPHAN_LOCK",
                    "detail": f"{lock} has no sibling {MANIFEST_NAME} (layout escalation required)",
                }
            )
        roots.add(lock.parent)
    if len(roots) > 1:
        findings.append(
            {
                "code": "LAYOUT_AMBIGUOUS",
                "detail": f"{len(roots)} workspace roots found ({sorted(str(r) for r in roots)}); escalate",
            }
        )
    return findings


def parse_packages_text(text: str) -> Tuple[List[Package], List[Finding]]:
    findings: List[Finding] = []
    try:
        document = tomllib.loads(text)
    except tomllib.TOMLDecodeError as error:
        return [], [{"code": "LOCK_PARSE_UNCERTAIN", "detail": f"Cargo.lock not parsable: {error}"}]
    raw_packages = document.get("package")
    if not isinstance(raw_packages, list):
        return [], [{"code": "LOCK_PARSE_UNCERTAIN", "detail": "Cargo.lock has no [[package]] table"}]
    packages: List[Package] = []
    for raw in raw_packages:
        if not isinstance(raw, dict):
            findings.append({"code": "LOCK_ENTRY_INVALID", "detail": f"non-table package entry: {raw!r}"})
            continue
        name = raw.get("name")
        version = raw.get("version")
        source = raw.get("source")
        if not isinstance(name, str) or not name or not isinstance(version, str) or not version:
            findings.append(
                {"code": "LOCK_ENTRY_INVALID", "detail": f"package entry missing name/version: {raw!r}"}
            )
            continue
        if source is not None and not isinstance(source, str):
            findings.append(
                {"code": "LOCK_ENTRY_INVALID", "detail": f"package {name} has non-string source"}
            )
            continue
        packages.append({"name": name, "version": version, "source": source or ""})
    return packages, findings


def classify(source: str) -> Tuple[str, str]:
    """Return (verdict, reason) for a lock entry source. CHECK/SKIP/FAIL."""
    if not source:
        return "SKIP", "workspace or path member (no published version to age-check)"
    if source in CRATES_IO_SOURCES:
        return "CHECK", ""
    if source.startswith("git+"):
        return "FAIL", "GIT_SOURCE (no publish date; git dependencies banned in Phase 1)"
    if source.startswith("registry+") or source.startswith("sparse+"):
        return "FAIL", "FOREIGN_REGISTRY (source cannot be age-verified)"
    return "FAIL", "UNVERIFIED_SOURCE (unrecognized source scheme)"


def fetch_version_created_at(name: str, version: str, opener: Callable = urllib.request.urlopen) -> Tuple[datetime, bool]:
    """GET /api/v1/crates/{name}, match the exact locked version.

    3 attempts with 1/2/4 s backoff. Retries reduce flakiness without
    weakening the gate: every attempt must verify.
    """
    url = API_URL.format(name=urllib.parse.quote(name))
    last_error: Optional[BaseException] = None
    for attempt, delay in enumerate(RETRY_DELAYS_S):
        try:
            request = urllib.request.Request(
                url, headers={"User-Agent": USER_AGENT, "Accept": "application/json"}
            )
            with opener(request, timeout=REQUEST_TIMEOUT_S) as response:
                payload = json.load(response)
            versions = payload.get("versions")
            if not isinstance(versions, list):
                raise CooldownVerifyError(f"{name}: response carries no versions[] array")
            match = next((item for item in versions if isinstance(item, dict) and item.get("num") == version), None)
            if match is None:
                raise CooldownVerifyError(f"{name} {version}: version absent from crates.io response")
            stamp = match.get("created_at")
            if not isinstance(stamp, str):
                raise CooldownVerifyError(f"{name} {version}: version object has no created_at")
            created = datetime.fromisoformat(stamp.replace("Z", "+00:00"))
            if created.tzinfo is None:
                created = created.replace(tzinfo=timezone.utc)
            return created, bool(match.get("yanked"))
        except (CooldownVerifyError, urllib.error.URLError, OSError, ValueError, json.JSONDecodeError) as error:
            last_error = error
            if attempt < len(RETRY_DELAYS_S) - 1:
                time.sleep(delay)
    raise CooldownVerifyError(f"{name} {version}: could not verify ({last_error})")


def evaluate(
    packages: Sequence[Package],
    now: datetime,
    cooldown_days: int,
    fetcher: Fetcher,
) -> Tuple[List[Entry], int]:
    """Age every lock entry. Returns (sorted report entries, failure count)."""
    cooldown = timedelta(days=cooldown_days)
    entries: List[Entry] = []
    failures = 0
    for package in sorted(packages, key=lambda item: (item["name"], item["version"])):
        verdict, reason = classify(package["source"])
        entry: Entry = {
            "crate": package["name"],
            "version": package["version"],
            "source": package["source"] or "<none>",
            "age_days": None,
            "verdict": verdict,
            "reason": reason,
            "yanked": False,
        }
        if verdict == "CHECK":
            try:
                created, yanked = fetcher(package["name"], package["version"])
                age = now - created
                age_days = round(age.total_seconds() / 86400.0, 3)
                entry["age_days"] = age_days
                if age < cooldown:
                    verdict = "FAIL"
                    reason = f"AGE_BELOW_COOLDOWN ({age_days}d < {cooldown_days}d cooldown)"
                else:
                    verdict = "PASS"
                    reason = ""
                entry["yanked"] = yanked
            except CooldownVerifyError as error:
                verdict = "FAIL"
                reason = f"UNVERIFIED ({error})"
            entry["verdict"] = verdict
            entry["reason"] = reason
        if verdict == "FAIL":
            failures += 1
        entries.append(entry)
    return entries, failures


def write_report(path: Path, payload: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def append_summary(payload: dict) -> None:
    summary_path = os.environ.get("GITHUB_STEP_SUMMARY")
    if not summary_path:
        return
    counts = payload["counts"]
    lines = [
        "",
        "### crate-cooldown",
        "",
        "| metric | value |",
        "| --- | --- |",
        f"| status | **{payload['status']}** |",
        f"| cooldown days | {payload['cooldown_days']} |",
        f"| checked (crates.io) | {counts['PASS'] + counts['FAIL']} |",
        f"| pass | {counts['PASS']} |",
        f"| skip (workspace/path) | {counts['SKIP']} |",
        f"| fail | {counts['FAIL']} |",
        f"| yanked warnings | {counts['yanked']} |",
        f"| age semantics | {payload['age_semantics']} |",
    ]
    for entry in payload["entries"]:
        if entry["verdict"] == "FAIL":
            lines.append(f"| FAIL {entry['crate']} {entry['version']} | {entry['reason']} |")
    with open(summary_path, "a", encoding="utf-8") as handle:
        handle.write("\n".join(lines) + "\n")


# --- Self-test fixtures (offline: the fixture supplies timestamps/`now`) ---

FIXTURE_NOW = datetime(2026, 11, 18, tzinfo=timezone.utc)


def _lock_text(entries: Sequence[str]) -> str:
    return "version = 3\n" + "".join(entries)


def _registry_entry(
    name: str,
    version: str,
    source: str = "registry+https://github.com/rust-lang/crates.io-index",
) -> str:
    return (
        "[[package]]\n"
        f'name = "{name}"\n'
        f'version = "{version}"\n'
        f'source = "{source}"\n\n'
    )


def self_test() -> int:
    failures: List[str] = []

    def expect(condition: bool, label: str) -> None:
        mark = "PASS" if condition else "FAIL"
        print(f"  [{mark}] {label}")
        if not condition:
            failures.append(label)

    # The synthetic lock: 8-day-old registry crate (must PASS) beside a
    # 6-day-old one (must FAIL), plus git/foreign sources (must FAIL) and a
    # member with no source (must SKIP and be counted).
    lock_text = _lock_text(
        [
            _registry_entry("old-crate", "1.0.0"),
            _registry_entry("young-crate", "2.0.0"),
            _registry_entry("git-crate", "3.0.0", "git+https://github.com/example/git-crate?tag=v1#abc"),
            _registry_entry("foreign-crate", "4.0.0", "registry+https://not-crates.example.invalid/index"),
            '[[package]]\nname = "member-crate"\nversion = "0.1.0"\n\n',
        ]
    )
    packages, parse_findings = parse_packages_text(lock_text)
    expect(not parse_findings, f"synthetic lock parses cleanly (got {parse_findings})")

    created_map = {
        ("old-crate", "1.0.0"): FIXTURE_NOW - timedelta(days=8),
        ("young-crate", "2.0.0"): FIXTURE_NOW - timedelta(days=6),
    }

    def fake_fetch(name: str, version: str) -> Tuple[datetime, bool]:
        key = (name, version)
        if key not in created_map:
            raise CooldownVerifyError(f"{name} {version}: fixture has no timestamp (must not be fetched)")
        return created_map[key], False

    entries, failed = evaluate(packages, FIXTURE_NOW, 7, fake_fetch)
    by_name = {entry["crate"]: entry for entry in entries}
    expect(by_name["old-crate"]["verdict"] == "PASS", "8-day-old registry crate => PASS")
    expect(by_name["young-crate"]["verdict"] == "FAIL", "6-day-old registry crate => FAIL (cooldown)")
    expect(by_name["git-crate"]["verdict"] == "FAIL", "git+ source => FAIL (cooldown-unverifiable)")
    expect(by_name["foreign-crate"]["verdict"] == "FAIL", "foreign registry => FAIL (unverifiable source)")
    skipped = [entry for entry in entries if entry["verdict"] == "SKIP"]
    expect(
        len(skipped) == 1 and skipped[0]["crate"] == "member-crate",
        "member entry without source => SKIP counted",
    )
    expect(failed == 3, f"exactly the 3 violating entries fail (got {failed})")
    expect(len(entries) == 5, f"all 5 entries reported (got {len(entries)})")

    # Unverifiable transport (network error) must fail, never wave through.
    def broken_fetch(name: str, version: str) -> Tuple[datetime, bool]:
        raise CooldownVerifyError(f"{name} {version}: simulated outage")

    packages_ok, _ = parse_packages_text(_lock_text([_registry_entry("old-crate", "1.0.0")]))
    _, failed = evaluate(packages_ok, FIXTURE_NOW, 7, broken_fetch)
    expect(failed == 1, "fetch failure => FAIL (fail-closed, no wave-through)")

    # Malformed lock entry (orphan entry missing version) => parse finding.
    _, parse_findings = parse_packages_text(_lock_text(['[[package]]\nname = "no-version"\n']))
    expect(
        any(finding["code"] == "LOCK_ENTRY_INVALID" for finding in parse_findings),
        "package entry without version => FAIL (LOCK_ENTRY_INVALID)",
    )

    # Layout fixtures: orphan lock (no Cargo.toml) and two workspace roots.
    with tempfile.TemporaryDirectory() as scratch:
        scratch_path = Path(scratch)
        orphan_dir = scratch_path / "orphan"
        orphan_dir.mkdir()
        (orphan_dir / LOCK_NAME).write_text(lock_text, encoding="utf-8")
        expect(
            any(f["code"] == "ORPHAN_LOCK" for f in layout_findings([orphan_dir / LOCK_NAME])),
            "orphan Cargo.lock without Cargo.toml => FAIL",
        )
        root_a, root_b = scratch_path / "a", scratch_path / "b"
        for root in (root_a, root_b):
            root.mkdir()
            (root / LOCK_NAME).write_text(lock_text, encoding="utf-8")
            (root / MANIFEST_NAME).write_text("[package]\nname = 'x'\nversion = '0.1.0'\n", encoding="utf-8")
        findings = layout_findings([root_a / LOCK_NAME, root_b / LOCK_NAME])
        expect(
            any(f["code"] == "LAYOUT_AMBIGUOUS" for f in findings),
            "two workspace roots => FAIL (layout ambiguity)",
        )

    if failures:
        print(f"SELF-TEST FAIL: {len(failures)} fixture(s) violated expectations")
        return 1
    print("SELF-TEST PASS: all crate-cooldown fixtures behaved fail-closed")
    return 0


def run_live(args: argparse.Namespace) -> int:
    repo_root = Path(args.repo_root)
    locks = discover_locks(repo_root)
    now = datetime.now(timezone.utc)
    if not locks:
        payload = {
            "status": "AWAITING_WORKSPACE",
            "now": now.isoformat(),
            "cooldown_days": args.cooldown_days,
            "age_semantics": AGE_SEMANTICS,
            "counts": {"PASS": 0, "FAIL": 0, "SKIP": 0, "yanked": 0},
            "entries": [],
            "detail": "no Cargo.lock found; cooldown gate is AWAITING_WORKSPACE (0 Rust files)",
        }
        print(payload["detail"])
        if args.report:
            write_report(Path(args.report), payload)
        append_summary(payload)
        return 0

    findings = layout_findings(locks)
    if findings:
        for finding in findings:
            print(f"FAIL {finding['code']}: {finding['detail']}")
        payload = {
            "status": "FAIL",
            "now": now.isoformat(),
            "cooldown_days": args.cooldown_days,
            "age_semantics": AGE_SEMANTICS,
            "counts": {"PASS": 0, "FAIL": len(findings), "SKIP": 0, "yanked": 0},
            "entries": [],
            "layout_findings": findings,
        }
        if args.report:
            write_report(Path(args.report), payload)
        append_summary(payload)
        return 1

    packages: List[Package] = []
    parse_findings: List[Finding] = []
    for lock in locks:
        try:
            text = lock.read_text(encoding="utf-8")
        except (OSError, UnicodeDecodeError) as error:
            parse_findings.append({"code": "LOCK_PARSE_UNCERTAIN", "detail": f"{lock}: {error}"})
            continue
        found_packages, found_parse_findings = parse_packages_text(text)
        packages.extend(found_packages)
        parse_findings.extend(found_parse_findings)

    entries, failures = evaluate(packages, now, args.cooldown_days, fetch_version_created_at)
    counts = {
        "PASS": sum(1 for entry in entries if entry["verdict"] == "PASS"),
        "FAIL": sum(1 for entry in entries if entry["verdict"] == "FAIL") + len(parse_findings),
        "SKIP": sum(1 for entry in entries if entry["verdict"] == "SKIP"),
        "yanked": sum(1 for entry in entries if entry.get("yanked")),
    }
    status = "FAIL" if (failures or parse_findings) else "PASS"
    payload = {
        "status": status,
        "now": now.isoformat(),
        "cooldown_days": args.cooldown_days,
        "age_semantics": AGE_SEMANTICS,
        "counts": counts,
        "entries": entries,
        "parse_findings": parse_findings,
        "locks": [str(lock.relative_to(repo_root)) for lock in locks],
    }
    print(
        f"crate cooldown: {status} — {len(entries)} lock entries "
        f"({counts['PASS']} pass, {counts['SKIP']} skipped, {counts['FAIL']} failed, "
        f"{counts['yanked']} yanked warning(s))"
    )
    for finding in parse_findings:
        print(f"FAIL {finding['code']}: {finding['detail']}")
    for entry in entries:
        if entry["verdict"] == "FAIL":
            print(f"FAIL {entry['crate']} {entry['version']}: {entry['reason']}")
    if args.report:
        write_report(Path(args.report), payload)
    append_summary(payload)
    return 1 if status == "FAIL" else 0


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="Gate C: 7-day crate cooldown over Cargo.lock")
    parser.add_argument("--self-test", action="store_true", help="run embedded offline fixtures")
    parser.add_argument("--repo-root", default=".", help="repository root (default: .)")
    parser.add_argument("--cooldown-days", type=int, default=DEFAULT_COOLDOWN_DAYS)
    parser.add_argument("--report", default=None, help="write a JSON report to this path")
    args = parser.parse_args(argv)

    if args.self_test:
        return self_test()
    if args.cooldown_days < 1:
        print("FAIL INVALID_COOLDOWN: --cooldown-days must be >= 1", file=sys.stderr)
        return 1
    return run_live(args)


if __name__ == "__main__":
    sys.exit(main())
