#!/usr/bin/env python3
"""Records binary sizes and timings in CI and compares them with scripts/perf-budget.json.

    python3 -I scripts/perf_report.py size    perf.jsonl <metric> <file>
    python3 -I scripts/perf_report.py time    perf.jsonl <metric> -- <command> [args...]
    python3 -I scripts/perf_report.py startup perf.jsonl <metric> [--runs N] -- <command> [args...]
    python3 -I scripts/perf_report.py check   perf.jsonl scripts/perf-budget.json [--title T] [--summary FILE]

`size`, `time` and `startup` append one JSON line {"metric", "value", "unit"} to the records
file. `time` runs the command once and exits with its exit code, so a failing test still fails
the step. `startup` runs it N times (default 7) and records the median wall time: the CLI's cold
start, from process creation to exit; a run that fails fails the step.

`check` prints a Markdown table of every record against its budget (and appends it, under the
title, to FILE: pass "$GITHUB_STEP_SUMMARY") and a GitHub annotation for each regression:

  * a metric more than `warn_pct` over its baseline gets a ::warning::
  * a metric more than `fail_pct` over its baseline gets an ::error:: and the exit code is 1.
    Timings have no `fail_pct` (shared runners are too noisy to gate on): they only warn.

A metric with no budget yet is listed as "new", so a new platform or binary reports before
anyone has to guess its baseline. Raise a baseline when a change makes a metric grow for good
(say why in the commit message); lower it when one shrinks, or the slack hides the next growth.
"""

from __future__ import annotations

import json
import os
import statistics
import subprocess
import sys
import time


def append(records: str, metric: str, value: float, unit: str) -> None:
    with open(records, "a", encoding="utf-8") as fh:
        fh.write(json.dumps({"metric": metric, "value": value, "unit": unit}) + "\n")


def load_records(path: str) -> dict[str, dict]:
    """The last record of each metric (a re-run step overwrites its earlier value)."""
    out: dict[str, dict] = {}
    if not os.path.exists(path):
        return out
    with open(path, encoding="utf-8") as fh:
        for line in fh:
            if line.strip():
                r = json.loads(line)
                out[r["metric"]] = r
    return out


def human(value: float, unit: str) -> str:
    if unit == "bytes":
        return f"{value / (1024 * 1024):.2f} MiB"
    return f"{value:.3f} s" if value < 10 else f"{value:.1f} s"


def check(records: dict[str, dict], budgets: dict[str, dict]) -> tuple[list[str], list[str], list[str]]:
    """Returns (Markdown table lines, warnings, errors)."""
    table = ["| metric | now | baseline | change | status |", "|---|---:|---:|---:|---|"]
    warnings, errors = [], []
    for metric in sorted(records):
        r = records[metric]
        value, unit = float(r["value"]), r["unit"]
        b = budgets.get(metric)
        if b is None:
            table.append(f"| `{metric}` | {human(value, unit)} | — | — | new: no budget yet |")
            continue
        if b.get("unit", unit) != unit:
            errors.append(f"{metric}: unit mismatch, recorded in {unit}, budgeted in {b['unit']}")
            table.append(f"| `{metric}` | {human(value, unit)} | ? | ? | unit mismatch |")
            continue
        base = float(b["baseline"])
        pct = 100.0 * (value - base) / base if base else 0.0
        fail, warn = b.get("fail_pct"), b.get("warn_pct")
        status = "ok"
        msg = f"{metric}: {human(value, unit)} is {pct:+.1f}% against the baseline {human(base, unit)}"
        if fail is not None and pct > fail:
            status = f"**over budget** (> +{fail:g}%)"
            errors.append(f"{msg} (fails above +{fail:g}%)")
        elif warn is not None and pct > warn:
            status = f"warning (> +{warn:g}%)"
            warnings.append(f"{msg} (warns above +{warn:g}%)")
        table.append(f"| `{metric}` | {human(value, unit)} | {human(base, unit)} | {pct:+.1f}% | {status} |")
    return table, warnings, errors


def split_command(args: list[str]) -> tuple[list[str], list[str]]:
    if "--" not in args:
        raise SystemExit("perf_report: put the command after --")
    i = args.index("--")
    if i + 1 == len(args):
        raise SystemExit("perf_report: no command after --")
    return args[:i], args[i + 1 :]


def main(argv: list[str]) -> int:
    if len(argv) < 4:
        print(__doc__, file=sys.stderr)
        return 2
    cmd, records, rest = argv[1], argv[2], argv[3:]

    if cmd == "size":
        if len(rest) != 2:
            print(__doc__, file=sys.stderr)
            return 2
        metric, path = rest
        append(records, metric, os.path.getsize(path), "bytes")
        print(f"{metric}: {human(os.path.getsize(path), 'bytes')} ({path})")
        return 0

    if cmd == "time":
        opts, command = split_command(rest)
        if len(opts) != 1:
            print(__doc__, file=sys.stderr)
            return 2
        start = time.perf_counter()
        code = subprocess.call(command)
        elapsed = time.perf_counter() - start
        # Recorded even when the command fails: the failure itself shows in the step.
        append(records, opts[0], round(elapsed, 3), "s")
        print(f"{opts[0]}: {human(elapsed, 's')} (exit {code})")
        return code

    if cmd == "startup":
        opts, command = split_command(rest)
        runs = 7
        if len(opts) == 3 and opts[1] == "--runs":
            runs = int(opts[2])
        elif len(opts) != 1:
            print(__doc__, file=sys.stderr)
            return 2
        if runs < 1:
            raise SystemExit("perf_report: --runs must be at least 1")
        times = []
        for _ in range(runs):
            start = time.perf_counter()
            done = subprocess.run(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            times.append(time.perf_counter() - start)
            if done.returncode != 0:
                print(f"{opts[0]}: {command} exited with {done.returncode}", file=sys.stderr)
                return done.returncode or 1
        median = statistics.median(times)
        append(records, opts[0], round(median, 4), "s")
        print(f"{opts[0]}: median {human(median, 's')} of {runs} runs (min {min(times):.4f} s, max {max(times):.4f} s)")
        return 0

    if cmd == "check":
        summary, title = None, "Size and speed"
        while len(rest) >= 3 and rest[-2] in ("--summary", "--title"):
            if rest[-2] == "--summary":
                summary = rest[-1]
            else:
                title = rest[-1]
            rest = rest[:-2]
        if len(rest) != 1:
            print(__doc__, file=sys.stderr)
            return 2
        with open(rest[0], encoding="utf-8") as fh:
            budgets = {k: v for k, v in json.load(fh).items() if not k.startswith("_")}
        recs = load_records(records)
        if not recs:
            print(f"::error::perf report: {records} has no records")
            return 1
        table, warnings, errors = check(recs, budgets)
        print("\n".join(table))
        if summary:
            with open(summary, "a", encoding="utf-8") as fh:
                fh.write(f"## {title}\n\n" + "\n".join(table) + "\n\n")
        for w in warnings:
            print(f"::warning::perf budget: {w}")
        for e in errors:
            print(f"::error::perf budget: {e}")
        return 1 if errors else 0

    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
