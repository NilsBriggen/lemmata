#!/usr/bin/env python3
"""Fails when line coverage of a critical module drops below its floor.

    cargo llvm-cov --locked -p lemmata-tex -p lemmata-git -p lemmata-env -p lemmata-relay \\
        --json --summary-only --output-path coverage.json
    python3 -I scripts/coverage_floor.py coverage.json

Reads cargo-llvm-cov's JSON export and sums the line counts of every source file under each
module's folder (a path ending in `/`), or of the one file a path names; test files
(`tests.rs`, anything in a `tests` folder) don't count, so tests can't cover themselves. A
module that matches no file fails too: a move or rename must not switch its floor off without
anyone noticing.

The floors sit about three points under what ci.yml's `coverage` job measured when they were set
(Linux, no TeX: tests that need TeX skip there): 88.5% build logic, 91.7% git, 95.3% env. The
relay and platform.rs floors were added from a local Linux run (96.9% relay, 87.3% platform.rs;
neither has tests that need TeX, so CI's number should match). platform.rs is inside env's
folder too, but it is small next to the process and file-safety code, so it gets a floor of its
own that the rest cannot hide. Its Windows and macOS branches are `cfg`-gated and not compiled on
Linux: the floor measures the Linux side and the per-OS answers its tests check for every OS.
Raise a floor when coverage rises for good; lower one only with a reason in the commit message.
"""

from __future__ import annotations

import json
import os
import sys
from pathlib import PurePosixPath

# (name, folder ending in "/" or one file, relative to the repository root, minimum line coverage in percent)
FLOORS: list[tuple[str, str, float]] = [
    ("lemmata-tex build logic", "crates/lemmata-tex/src/build/", 85.0),
    ("lemmata-git", "crates/lemmata-git/src/", 88.0),
    ("lemmata-env process/sandbox", "crates/lemmata-env/src/", 92.0),
    ("lemmata-env platform", "crates/lemmata-env/src/platform.rs", 84.0),
    ("lemmata-relay", "crates/lemmata-relay/src/", 94.0),
]


def in_module(path: str, module: str) -> bool:
    """A folder (ending in "/") holds everything under it; any other path names one file."""
    return path.startswith(module) if module.endswith("/") else path == module


def is_test_file(path: str) -> bool:
    p = PurePosixPath(path)
    return p.name == "tests.rs" or "tests" in p.parts[:-1]


def relative(filename: str, root: str) -> str:
    """`filename` relative to `root`, with forward slashes (llvm-cov writes absolute paths)."""
    f = filename.replace("\\", "/")
    r = root.replace("\\", "/").rstrip("/") + "/"
    return f[len(r) :] if f.startswith(r) else f


def check(export: dict, root: str, floors=FLOORS) -> tuple[list[str], list[str]]:
    """Returns (report lines, failures)."""
    files = []
    for data in export.get("data", []):
        for f in data.get("files", []):
            lines = f["summary"]["lines"]
            files.append((relative(f["filename"], root), lines["covered"], lines["count"]))

    report, failures = [], []
    for name, folder, floor in floors:
        matched = [(c, n) for path, c, n in files if in_module(path, folder) and not is_test_file(path)]
        covered = sum(c for c, _ in matched)
        count = sum(n for _, n in matched)
        if not matched or count == 0:
            failures.append(f"{name}: no source file under {folder} in the report")
            report.append(f"  {'—':>6}  (floor {floor:.0f}%)  {name}  [{folder}: no files]")
            continue
        pct = 100.0 * covered / count
        ok = pct >= floor
        report.append(
            f"{'ok' if ok else 'LOW':>4} {pct:5.1f}%  (floor {floor:.0f}%)  {name}  "
            f"[{covered}/{count} lines in {len(matched)} files]"
        )
        if not ok:
            failures.append(f"{name}: {pct:.1f}% of lines covered, the floor is {floor:.0f}%")
    return report, failures


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    with open(argv[1], encoding="utf-8") as fh:
        export = json.load(fh)
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    report, failures = check(export, root)
    print("Line coverage of the critical modules:")
    print("\n".join(report))
    for f in failures:
        print(f"::error::coverage floor: {f}")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
