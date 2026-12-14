"""Checks coverage_floor.py's sums, its test-file exclusion and its guard against a moved module."""

import importlib.util
import json
import subprocess
import sys
import tempfile
from pathlib import Path

SCRIPT = Path(__file__).with_name("coverage_floor.py")
spec = importlib.util.spec_from_file_location("coverage_floor", SCRIPT)
assert spec is not None and spec.loader is not None
cf = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cf)

ROOT = "/repo"
FLOORS = [("build", "crates/x/src/build/", 80.0), ("git", "crates/git/src/", 50.0)]


def export(files: dict[str, tuple[int, int]]) -> dict:
    return {
        "data": [
            {
                "files": [
                    {"filename": f"{ROOT}/{path}", "summary": {"lines": {"covered": c, "count": n}}}
                    for path, (c, n) in files.items()
                ]
            }
        ]
    }


def test_files_of_a_module_are_summed_and_tests_do_not_count() -> None:
    report, failures = cf.check(
        export(
            {
                "crates/x/src/build/a.rs": (70, 100),
                "crates/x/src/build/b.rs": (100, 100),  # 170/200 = 85%
                "crates/x/src/build/tests.rs": (0, 1000),  # would drag it to 14%
                "crates/x/src/build/tests/more.rs": (0, 1000),
                "crates/x/src/other.rs": (0, 1000),  # outside the folder
                "crates/git/src/lib.rs": (60, 100),
            }
        ),
        ROOT,
        FLOORS,
    )
    assert failures == [], failures
    assert "85.0%" in report[0] and "170/200" in report[0], report


def test_a_module_under_its_floor_fails() -> None:
    _, failures = cf.check(
        export({"crates/x/src/build/a.rs": (79, 100), "crates/git/src/lib.rs": (60, 100)}), ROOT, FLOORS
    )
    assert len(failures) == 1 and failures[0].startswith("build: 79.0%"), failures


def test_a_module_with_no_files_fails() -> None:
    _, failures = cf.check(export({"crates/git/src/lib.rs": (60, 100)}), ROOT, FLOORS)
    assert len(failures) == 1 and "no source file" in failures[0], failures


def test_windows_paths_are_matched() -> None:
    e = {
        "data": [
            {
                "files": [
                    {
                        "filename": r"C:\repo\crates\x\src\build\a.rs",
                        "summary": {"lines": {"covered": 90, "count": 100}},
                    },
                    {
                        "filename": r"C:\repo\crates\git\src\lib.rs",
                        "summary": {"lines": {"covered": 90, "count": 100}},
                    },
                ]
            }
        ]
    }
    _, failures = cf.check(e, "C:\\repo", FLOORS)
    assert failures == [], failures


def test_a_single_file_module_matches_that_file_only() -> None:
    floors = [("one", "crates/x/src/one.rs", 80.0)]
    report, failures = cf.check(
        export(
            {
                "crates/x/src/one.rs": (90, 100),
                "crates/x/src/one.rs.orig": (0, 1000),  # same prefix, another file
                "crates/x/src/one/deeper.rs": (0, 1000),
            }
        ),
        ROOT,
        floors,
    )
    assert failures == [], failures
    assert "90/100 lines in 1 files" in report[0], report
    _, failures = cf.check(export({"crates/x/src/other.rs": (90, 100)}), ROOT, floors)
    assert len(failures) == 1 and "no source file" in failures[0], failures


def test_the_command_exits_nonzero_below_a_floor() -> None:
    # The real floors, against a report where every critical module is empty.
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "coverage.json"
        path.write_text(json.dumps({"data": [{"files": []}]}))
        r = subprocess.run([sys.executable, "-I", str(SCRIPT), str(path)], capture_output=True, text=True)
    assert r.returncode == 1, r
    assert r.stdout.count("::error::coverage floor:") == len(cf.FLOORS), r.stdout


if __name__ == "__main__":
    test_files_of_a_module_are_summed_and_tests_do_not_count()
    test_a_module_under_its_floor_fails()
    test_a_module_with_no_files_fails()
    test_windows_paths_are_matched()
    test_a_single_file_module_matches_that_file_only()
    test_the_command_exits_nonzero_below_a_floor()
    print("ok")
