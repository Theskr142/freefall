"""Exercise the pilot without accessing the desktop, network or Freefall services."""

import json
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

    def test_known_flaky_failure_is_reported_but_not_counted(self):
        flaky = pilot.KNOWN_FLAKY[0]
        report, failed = pilot.compare({f"{flaky}[x]": "passed"}, {f"{flaky}[x]": "failed"})
        self.assertFalse(failed)
        self.assertIn("New failures: 0", report)
        self.assertIn("1 known flaky failures", report)
        self.assertIn("Known flaky, not counted", report)
        self.assertIn(f"<pre>{flaky}</pre>", report)

    def test_known_flaky_does_not_hide_another_new_failure(self):
        flaky = pilot.KNOWN_FLAKY[0]
        base = {flaky: "passed", f"{flaky}_other": "passed"}
        report, failed = pilot.compare(base, {flaky: "failed", f"{flaky}_other": "failed"})
        self.assertTrue(failed)
        self.assertIn("New failures: 1", report)
        self.assertIn("1 known flaky failures", report)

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


class ComparisonBudget(unittest.TestCase):
    def test_safety_runs_the_real_selection_on_both_platforms(self):
        def collect(command, *, timeout, **kwargs):
            self.assertEqual(timeout, 600)
            self.assertEqual(command[3:], list(pilot.SAFETY.values()))
            Path(command[2]).write_text(json.dumps(dict.fromkeys(command[3:], "passed")))
            return subprocess.CompletedProcess(command, 0)

        for platform in ("linux", "win32"):
            with patch.object(sys, "platform", platform), patch.object(subprocess, "run", side_effect=collect) as run:
                self.assertFalse(pilot.safety(Path("candidate"))[1])
                run.assert_called_once()

    def test_full_runs_get_the_same_bounded_budget_on_every_platform(self):
        def slow_suite(command, *, timeout, **kwargs):
            if timeout < 601:
                raise subprocess.TimeoutExpired(command, timeout)
            Path(command[2]).write_text('{"test_ok": "passed"}')
            return subprocess.CompletedProcess(command, 0)

        for platform in ("linux", "win32"):
            with patch.object(sys, "platform", platform), patch.object(subprocess, "run", side_effect=slow_suite) as run:
                for side in ("base", "candidate"):
                    self.assertEqual(pilot.tests(Path(side), ["tests", "--deselect=abc"]), {"test_ok": "passed"})
                self.assertEqual([c.kwargs["timeout"] for c in run.call_args_list], [1200, 1200])

    def test_timeout_blocks_comparison_without_disclosing_output(self):
        for platform, selection, seconds in (("linux", ["tests"], 1200), ("linux", ["test.py::test_one"], 600),
                                             ("win32", ["test.py::test_one"], 600), ("win32", ["tests"], 1200)):
            for side in ("base", "candidate"):
                failure = subprocess.TimeoutExpired("hidden command", seconds, output="hidden text")
                with patch.object(sys, "platform", platform), patch.object(subprocess, "run", side_effect=failure) as run:
                    with self.assertRaisesRegex(RuntimeError, f"^{side} pytest exceeded {seconds}s") as error:
                        pilot.tests(Path(side), selection)
                    self.assertNotIn("hidden", str(error.exception))
                    self.assertEqual(run.call_count, 1)
                    self.assertEqual(run.call_args.kwargs["timeout"], seconds)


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
