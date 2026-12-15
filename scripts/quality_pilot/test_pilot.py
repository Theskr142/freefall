"""Exercise the pilot without accessing the desktop, network or Freefall services."""

from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import pilot


class ComparisonTests(unittest.TestCase):
    def test_same_count_can_hide_a_new_failure(self):
        report, failed = pilot.compare({"a": "failed", "b": "passed"}, {"a": "passed", "b": "failed"})
        self.assertTrue(failed)
        self.assertIn("New failures: 1", report)
        self.assertIn("1 now passing", report)
        self.assertIn("<pre>b</pre>", report)

    def test_baseline_failures_and_added_passes(self):
        report, failed = pilot.compare({"a": "failed"}, {"a": "failed", "b": "passed"})
        self.assertFalse(failed)
        self.assertIn("1 failing on both", report)
        self.assertIn("Added passes: 1", report)

    def test_removing_or_skipping_a_failure_is_not_a_fix(self):
        for candidate in ({"other": "passed"}, {"a": "skipped"}):
            report, failed = pilot.compare({"a": "failed"}, candidate)
            self.assertTrue(failed)
            self.assertIn("0 now passing", report)

    def test_compare_parameters_but_do_not_print_values(self):
        report, failed = pilot.compare({"case[a]": "failed"}, {"case[b]": "failed"})
        self.assertTrue(failed)
        self.assertNotIn("case[b]", report)

    def test_safety_requires_every_selected_case_to_pass(self):
        results = dict.fromkeys(pilot.SAFETY.values(), "passed")
        with patch.object(pilot, "tests", return_value=results):
            self.assertFalse(pilot.safety(None)[1])
            key = next(iter(results))
            results[key] = "skipped"
            self.assertTrue(pilot.safety(None)[1])
            del results[key]
            self.assertTrue(pilot.safety(None)[1])

    def test_mypy_preserves_duplicate_diagnostics_but_ignores_line_moves(self):
        row = '{"file":"x.py","line":1,"severity":"error","code":"assignment","message":"bad type"}\n'
        with patch.object(pilot, "run", side_effect=[
            subprocess.CompletedProcess([], 1, row),
            subprocess.CompletedProcess([], 1, row.replace(":1", ":2") + row),
        ]):
            before = pilot.findings(None, "types")
            after = pilot.findings(None, "types")
        self.assertEqual((after - before).total(), 1)

    def test_broken_tool_does_not_report_clean(self):
        with patch.object(pilot, "run", return_value=subprocess.CompletedProcess([], 1, "")):
            with self.assertRaises(RuntimeError):
                pilot.findings(None, "types")


class PytestIntegration(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.file = self.root / "test_sample.py"

    def test_reports_teardown_failure_and_skip(self):
        self.file.write_text(
            "import pytest\n"
            "@pytest.fixture\n"
            "def broken():\n    yield\n    assert False\n"
            "def test_setup(broken): pass\n"
            "def test_skip(): pytest.skip()\n"
            "def test_pass(): pass\n"
        )
        self.assertEqual(pilot.tests(self.root, [self.file.name]), {
            "test_sample.py::test_setup": "failed",
            "test_sample.py::test_skip": "skipped",
            "test_sample.py::test_pass": "passed",
        })

    def test_bad_collection_or_empty_suite_stops_comparison(self):
        for text in ("def invalid(", "# no cases"):
            self.file.write_text(text)
            with self.assertRaises(RuntimeError):
                pilot.tests(self.root, [self.file.name])
