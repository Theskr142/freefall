"""Exercise the pilot without accessing the desktop, network or Freefall services."""

import os
import subprocess
import sys
import tempfile
import unittest
from hashlib import sha256
from pathlib import Path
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

    def test_new_conditional_skip_needs_a_peer_result_only_in_paired_mode(self):
        base = {"unchanged": "passed"}
        head = {**base, "windows[param]": "conditional", "other": "passed"}
        self.assertTrue(pilot.compare(base, head)[1])
        report, failed = pilot.compare(base, head, paired=True)
        self.assertFalse(failed)
        self.assertIn("| Candidate | 2 | 0 | 1 |", report)
        self.assertIn("0 blocking skips", report)
        self.assertIn("1 conditional additions", report)
        self.assertNotIn("[param]", report)
        proof = list(pilot.platform_evidence(base, head))
        self.assertCountEqual(
            proof,
            [
                "FFPAIR1 conditional " + sha256(b"windows[param]").hexdigest(),
                "FFPAIR1 passed " + sha256(b"other").hexdigest(),
            ],
        )
        self.assertNotIn("param", str(proof))

    def test_pairing_keeps_local_regressions_blocking(self):
        for base, head in [
            ({"a": "passed"}, {"a": "conditional"}),
            ({"a": "failed"}, {"a": "conditional"}),
            ({"a": "passed"}, {"a": "skipped"}),
            ({}, {"a": "skipped"}),
            ({"a": "passed"}, {}),
            ({}, {"a": "failed"}),
        ]:
            with self.subTest(base=base, head=head):
                report, failed = pilot.compare(base, head, paired=True)
                self.assertTrue(failed)
                self.assertIn("0 conditional additions", report)
                self.assertEqual(list(pilot.platform_evidence(base, head)), [])
        self.assertFalse(pilot.compare({"a": "skipped"}, {"a": "conditional"}, paired=True)[1])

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
        with (
            patch.object(pilot, "run", return_value=subprocess.CompletedProcess([], 1, "")),
            self.assertRaises(RuntimeError),
        ):
            pilot.findings(None, "types")


class PytestIntegration(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.file = self.root / "test_sample.py"

    def test_snapshots_never_share_an_inherited_model_cache(self):
        shared = self.root / "shared"
        shared.mkdir()
        self.file.write_text(
            "import os\n"
            "from pathlib import Path\n"
            "def test_model_cache():\n"
            "    cache = Path(os.environ.get('FREEFALL_DATA_DIR', Path.home())) / 'catalog.json'\n"
            "    assert not cache.exists()\n"
            "    cache.write_text('sample')\n"
        )
        with patch.dict(os.environ, {"FREEFALL_DATA_DIR": str(shared)}):
            for _ in range(2):
                outcomes = pilot.tests(self.root, [self.file.name])
                self.assertEqual(outcomes, {"test_sample.py::test_model_cache": "passed"})
        self.assertEqual(list(shared.iterdir()), [])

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

    def test_only_active_conditional_setup_skips_are_candidates(self):
        self.file.write_text(
            "import pytest\n"
            "@pytest.mark.skipif(True, reason='wrong platform')\n"
            "def test_os(): pass\n"
            "@pytest.mark.skipif(False, reason='inactive')\n"
            "def test_runtime(): pytest.skip()\n"
            "@pytest.mark.skip(reason='always')\n"
            "def test_skip(): pass\n"
            "@pytest.mark.xfail(reason='known failure')\n"
            "def test_expected(): assert False\n"
            "@pytest.mark.xfail(reason='unexpected success')\n"
            "def test_unexpected(): pass\n"
            "def test_pass(): pass\n"
        )
        standard = pilot.tests(self.root, [self.file.name])
        self.assertEqual(list(standard.values()).count("skipped"), 5)
        paired = pilot.tests(self.root, [self.file.name], conditional=True)
        self.assertEqual(paired, {**standard, "test_sample.py::test_os": "conditional"})

    def test_module_skipif_preserves_parameter_identity(self):
        self.file.write_text(
            "import pytest\n"
            "pytestmark = pytest.mark.skipif(True, reason='Windows-only')\n"
            "@pytest.mark.parametrize('n', [1, 2])\n"
            "def test_case(n): pass\n"
        )
        outcomes = pilot.tests(self.root, [self.file.name], conditional=True)
        self.assertEqual(outcomes, {f"test_sample.py::test_case[{i}]": "conditional" for i in (1, 2)})

    def test_pairing_is_opt_in_and_has_no_effect_on_safety_or_existing_cases(self):
        base = self.root / "base"
        head = self.root / "candidate"
        for tree in [base, head]:
            (tree / "src/freefall").mkdir(parents=True)
            (tree / "tests").mkdir()
            (tree / "pyproject.toml").write_text(
                "[project]\ndependencies=[]\n[project.optional-dependencies]\ndev=[]\n"
            )
            (tree / "tests/test_common.py").write_text("def test_ok(): pass\n")
        (head / "tests/test_new.py").write_text(
            "import pytest\n"
            "@pytest.mark.skipif(True, reason='other platform')\n"
            "def test_other(): pass\n"
            "def test_here(): pass\n"
        )
        cmd = [sys.executable, str(Path(pilot.__file__).resolve()), "tests", str(base), str(head)]

        def run(*args):
            return subprocess.run(
                [*cmd, *args],
                capture_output=True,
                check=False,
                timeout=30,
                env={**os.environ, "GITHUB_STEP_SUMMARY": "", "PYTHONUTF8": "1"},
            )

        self.assertEqual(run().returncode, 1)
        result = run("--paired")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(b"FFPAIR1 passed ", result.stdout)
        self.assertIn(b"FFPAIR1 conditional ", result.stdout)
        (head / "tests/test_common.py").write_text(
            "import pytest\n@pytest.mark.skipif(True, reason='lost')\ndef test_ok(): pass\n"
        )
        self.assertEqual(run("--paired").returncode, 1)
