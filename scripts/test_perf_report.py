"""Checks perf_report.py's budget arithmetic, its exit codes and that `time` keeps the command's exit code."""

import importlib.util
import json
import subprocess
import sys
import tempfile
from pathlib import Path

SCRIPT = Path(__file__).with_name("perf_report.py")
BUDGET = Path(__file__).with_name("perf-budget.json")
spec = importlib.util.spec_from_file_location("perf_report", SCRIPT)
assert spec is not None and spec.loader is not None
pr = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pr)

MiB = 1024 * 1024
BUDGETS = {
    "cli/linux": {"baseline": 10 * MiB, "unit": "bytes", "warn_pct": 5, "fail_pct": 15},
    "startup/linux": {"baseline": 0.010, "unit": "s", "warn_pct": 50},
}


def rec(metric: str, value: float, unit: str) -> dict:
    return {"metric": metric, "value": value, "unit": unit}


def run(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run([sys.executable, "-I", str(SCRIPT), *args], capture_output=True, text=True)


def test_within_budget_is_ok() -> None:
    table, warnings, errors = pr.check({"cli/linux": rec("cli/linux", 10.4 * MiB, "bytes")}, BUDGETS)
    assert warnings == [] and errors == [], (warnings, errors)
    assert "+4.0%" in table[2] and "| ok |" in table[2], table


def test_growth_past_warn_warns_and_past_fail_fails() -> None:
    _, warnings, errors = pr.check({"cli/linux": rec("cli/linux", 11 * MiB, "bytes")}, BUDGETS)
    assert len(warnings) == 1 and errors == [], (warnings, errors)
    _, warnings, errors = pr.check({"cli/linux": rec("cli/linux", 11.6 * MiB, "bytes")}, BUDGETS)
    assert warnings == [] and len(errors) == 1 and "+16.0%" in errors[0], (warnings, errors)


def test_timings_without_fail_pct_only_warn() -> None:
    _, warnings, errors = pr.check({"startup/linux": rec("startup/linux", 0.1, "s")}, BUDGETS)
    assert len(warnings) == 1 and errors == [], (warnings, errors)


def test_a_metric_without_budget_is_reported_as_new() -> None:
    table, warnings, errors = pr.check({"cli/plan9": rec("cli/plan9", 1, "bytes")}, BUDGETS)
    assert warnings == [] and errors == [] and "new: no budget yet" in table[2], table


def test_a_unit_mismatch_fails() -> None:
    _, _, errors = pr.check({"cli/linux": rec("cli/linux", 1.0, "s")}, BUDGETS)
    assert len(errors) == 1 and "unit" in errors[0], errors


def test_the_commands_end_to_end() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        records = Path(tmp) / "perf.jsonl"
        budget = Path(tmp) / "budget.json"
        summary = Path(tmp) / "summary.md"
        blob = Path(tmp) / "blob"
        blob.write_bytes(b"x" * 1000)
        budget.write_text(
            json.dumps(
                {
                    "_comment": "ignored",
                    "blob": {"baseline": 1000, "unit": "bytes", "warn_pct": 5, "fail_pct": 15},
                }
            )
        )
        assert run("size", str(records), "blob", str(blob)).returncode == 0
        # `time` hands back the command's exit code, and records the time anyway.
        r = run("time", str(records), "fails", "--", sys.executable, "-c", "import sys; sys.exit(3)")
        assert r.returncode == 3, r
        r = run("startup", str(records), "start", "--runs", "3", "--", sys.executable, "-c", "pass")
        assert r.returncode == 0, r
        # A failing program fails `startup` instead of recording a fast exit.
        r = run("startup", str(records), "broken", "--runs", "2", "--", sys.executable, "-c", "raise SystemExit(4)")
        assert r.returncode == 4, r
        metrics = [json.loads(line)["metric"] for line in records.read_text().splitlines()]
        assert metrics == ["blob", "fails", "start"], metrics

        r = run("check", str(records), str(budget), "--title", "T", "--summary", str(summary))
        assert r.returncode == 0, r
        assert "## T" in summary.read_text() and "`blob`" in summary.read_text()

        blob.write_bytes(b"x" * 1200)
        assert run("size", str(records), "blob", str(blob)).returncode == 0
        r = run("check", str(records), str(budget))
        assert r.returncode == 1 and "::error::perf budget: blob" in r.stdout, r


def test_an_empty_report_fails() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        r = run("check", str(Path(tmp) / "none.jsonl"), str(BUDGET))
    assert r.returncode == 1 and "has no records" in r.stdout, r


def test_the_budget_file_is_well_formed() -> None:
    budgets = json.loads(BUDGET.read_text())
    for metric, b in budgets.items():
        if metric.startswith("_"):
            continue
        assert b["unit"] in ("bytes", "s"), metric
        assert b["baseline"] > 0, metric
        assert b.get("warn_pct", 0) >= 0, metric
        # Shared runners are too noisy to fail a build on time; only sizes may gate.
        assert b["unit"] == "bytes" or "fail_pct" not in b, metric
        if "fail_pct" in b and "warn_pct" in b:
            assert b["fail_pct"] > b["warn_pct"], metric


if __name__ == "__main__":
    test_within_budget_is_ok()
    test_growth_past_warn_warns_and_past_fail_fails()
    test_timings_without_fail_pct_only_warn()
    test_a_metric_without_budget_is_reported_as_new()
    test_a_unit_mismatch_fails()
    test_the_commands_end_to_end()
    test_an_empty_report_fails()
    test_the_budget_file_is_well_formed()
    print("ok")
