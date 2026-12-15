"""Run one trusted snapshot in its own interpreter. Keep only test IDs and outcomes."""

import json
import sys
from pathlib import Path

import pytest


class Outcomes:
    def __init__(self):
        self.selected = []
        self.results = {}
        self.conditional = set()

    def pytest_collection_finish(self, session):
        self.selected = [item.nodeid for item in session.items]
        # Only explicit, active skipif markers are eligible for a peer check.
        # Never evaluate strings or infer a platform from a name or skip reason.
        for item in session.items:
            if item.get_closest_marker("skip") is not None or item.get_closest_marker("xfail") is not None:
                continue
            for marker in item.iter_markers("skipif"):
                conditions = marker.args or (marker.kwargs.get("condition"),)
                if any(condition is True for condition in conditions):
                    self.conditional.add(item.nodeid)
                    break

    def pytest_runtest_logreport(self, report):
        # A setup or teardown failure outweighs a passing test body.
        if report.failed:
            self.results[report.nodeid] = "failed"
        elif self.results.get(report.nodeid) != "failed":
            if (
                report.skipped
                and report.when == "setup"
                and report.nodeid in self.conditional
                and not hasattr(report, "wasxfail")
            ):
                self.results[report.nodeid] = "conditional"
            elif report.skipped or hasattr(report, "wasxfail"):
                self.results[report.nodeid] = "skipped"
            elif report.when == "call":
                self.results[report.nodeid] = "passed"


if __name__ == "__main__":
    outcomes = Outcomes()
    code = pytest.main(
        ["--rootdir=.", "-p", "no:cacheprovider", "--tb=no", "--disable-warnings", *sys.argv[2:]],
        plugins=[outcomes],
    )
    if code not in (pytest.ExitCode.OK, pytest.ExitCode.TESTS_FAILED):
        raise SystemExit(code)
    if (
        not outcomes.selected
        or len(outcomes.selected) != len(outcomes.results)
        or set(outcomes.selected) != outcomes.results.keys()
        or bool(code) != ("failed" in outcomes.results.values())
    ):
        raise SystemExit("Incomplete or inconsistent pytest results")
    Path(sys.argv[1]).write_text(json.dumps(outcomes.results), encoding="utf-8")
