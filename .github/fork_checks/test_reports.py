"""Tests for displaying only revision-matched evidence from each PR's jobs."""

import json
from unittest import TestCase
from unittest.mock import patch
from xml.etree import ElementTree

import reports as report

HEAD = "a" * 40
BASE = "b" * 40
RUN = {"head_branch": "main", "head_repository": {"full_name": report.FORK},
       "workflow_id": 455408456, "event": "schedule"}
LOG = f"""
  HEAD_SHA: {HEAD}
  BASE: {BASE}
| Base | 15 | 2 | 1 |
| Candidate | 17 | 2 | 1 |
**New failures: 0** · 2 failing on both · 0 now passing · Added passes: 2
0 missing IDs · 0 new skips · 4 desktop exclusions
## Lint on linux
Advisory only. **2 new findings**
## Types on linux
Advisory only. **0 new findings**
""" + ("| Test | passed |\n" * 9)


def collect(log=LOG, head=HEAD, conclusion="success", run=RUN):
    report.jobs_for.cache_clear()
    jobs = [{"name": "PR 350 / " + platform, "id": index, "status": "completed", "conclusion": conclusion}
            for index, platform in enumerate(report.PLATFORMS)]
    jobs.append({"name": "PR 351 / Linux", "id": 3, "status": "completed", "conclusion": "failure"})
    with (patch.object(report, "api", return_value=run),
          patch.object(report, "pages", return_value=jobs),
          patch.object(report, "job_logs", return_value=log)):
        return report.collect(350, 1, head)


class ReportTests(TestCase):
    def test_success_uses_correct_jobs_and_separates_advisories(self):
        verdict, base, rows = collect()
        self.assertEqual((verdict, base), (report.PASSED, BASE))
        self.assertEqual(len(rows), 5)
        self.assertIn("2 existing failures", rows[0][1])
        self.assertIn("2 new findings", rows[3][1])
        self.assertIn("0 new findings", rows[4][1])
        self.assertTrue(rows[1][3].endswith("/job/1"))

    def test_stale_sha_omits_old_results(self):
        result = collect(head="c" * 40)
        self.assertEqual(result, (report.PENDING, None, []))
        image = report.render(350, "c" * 40, *result)["checks.svg"]
        self.assertNotIn(HEAD[:8], image)
        self.assertNotIn(report.PASSED, image)

    def test_missing_evidence_is_never_clean(self):
        for field in ("| Base |", "## Lint", "## Types", "HEAD_SHA:", "| Test | passed |"):
            with self.subTest(field=field), self.assertRaises(ValueError):
                collect(LOG.replace(field, "", 1))

    def test_failure_skip_or_missing_test_is_flagged(self):
        self.assertEqual(collect(conclusion="failure")[0], report.REVIEW)
        self.assertEqual(collect(LOG.replace("0 new skips", "1 new skips"))[0], report.REVIEW)
        self.assertEqual(collect(LOG.replace("| passed |", "| skipped |", 1))[0], report.REVIEW)
        self.assertEqual(collect(LOG.replace("0 missing IDs", "1 missing IDs"))[0], report.REVIEW)

    def test_wrong_source_rejected(self):
        with self.assertRaises(ValueError):
            collect(run=dict(RUN, head_branch="some-other-branch"))

    def test_never_publish_raw_logs(self):
        files = report.render(350, HEAD, *collect(LOG + "<script>untrusted</script>"))
        ElementTree.fromstring(files["checks.svg"])
        self.assertEqual(set(files), {"README.md", "checks.svg"})
        for body in files.values():
            self.assertNotIn("untrusted", body)

    def test_identical_report_does_not_commit(self):
        with patch.object(report, "api", return_value={"sha": BASE}) as api:
            report.publish({"350/checks.svg": "<svg/>"}, HEAD, BASE)
            self.assertEqual(api.call_count, 1)
            self.assertEqual(api.call_args.args[1]["base_tree"], BASE)

    def test_status_matches_repository_bot_and_pr(self):
        status = {"context": report.context(27), "state": "failure", "creator": {"login": "github-actions[bot]"},
                  "target_url": f"{report.WEB}/actions/runs/41"}
        with patch.object(report, "pages", return_value=[status]):
            self.assertEqual(report.previous_run(27, HEAD), 41)
            self.assertIsNone(report.previous_run(28, HEAD))
            status["creator"]["login"] = "unrelated"
            self.assertIsNone(report.previous_run(27, HEAD))

    def test_different_baseline_is_rejected(self):
        jobs = [{"name": "PR 78 / Windows", "id": 1, "status": "completed", "conclusion": "success"}]
        with patch.object(report, "jobs_for", return_value=jobs), patch.object(report, "job_logs", return_value=LOG):
            with self.assertRaisesRegex(ValueError, "Mixed baselines"):
                report.collect(78, 1, HEAD, expected_base="d" * 40)


class BatchTests(TestCase):
    def setUp(self):
        self.before = {17: HEAD, 18: BASE, 19: HEAD}
        self.after = dict(self.before)
        self.selection = [{"number": n, "head": h, "base": BASE} for n, h in self.before.items()]
        self.enterContext(patch.object(report, "open_heads", side_effect=[self.before, self.after]))
        self.enterContext(patch.object(report, "snapshot", return_value=(HEAD, BASE, {"1": {"head": BASE}})))
        self.publish = self.enterContext(patch.object(report, "publish"))

    def test_pending_only_updates_selected_open_reports(self):
        del self.before[18]
        report.refresh("pending", self.selection[:2])
        files, commit, tree = self.publish.call_args.args
        self.assertEqual((commit, tree), (HEAD, BASE))
        self.assertEqual(set(files), {"17/README.md", "17/checks.svg", "reports.json", "README.md"})
        self.assertIn("PR 17", files["17/checks.svg"])
        self.assertIn(report.PENDING, files["17/checks.svg"])
        self.assertIn("1", json.loads(files["reports.json"]))

    def test_newer_heads_and_closed_prs(self):
        self.after[17] = "d" * 40
        del self.after[18]
        with patch.object(report, "collect", return_value=collect()):
            report.refresh("42", self.selection)
        files = self.publish.call_args.args[0]
        self.assertIn(report.PENDING, files["17/checks.svg"])
        self.assertIn("dddddddd", files["17/checks.svg"])
        self.assertNotIn("18/checks.svg", files)
        self.assertIn(report.PASSED, files["19/checks.svg"])
        self.assertNotIn("PR 350", files["19/checks.svg"])

    def test_repair_uses_saved_jobs_without_marking_new_work_green(self):
        self.selection[0]["restore"] = True
        self.selection[2]["restore"] = True
        self.before[19] = self.after[19] = "d" * 40
        with (patch.object(report, "collect", return_value=collect()) as get,
              patch.object(report, "previous_run", return_value=57) as status):
            report.refresh("pending", self.selection)
        status.assert_called_once_with(17, HEAD)
        get.assert_called_once_with(17, 57, HEAD, None)
        files = self.publish.call_args.args[0]
        self.assertIn(report.PASSED, files["17/checks.svg"])
        self.assertIn(report.PENDING, files["18/checks.svg"])
        self.assertIn(report.PENDING, files["19/checks.svg"])

    def test_sync_uses_own_status_and_keeps_good_results_on_partial_failure(self):
        good = collect()

        def evidence(number, *args):
            if number == 18:
                raise ValueError("Incomplete")
            return good

        with (patch.object(report, "collect", side_effect=evidence),
              patch.object(report, "previous_run", side_effect=lambda n, h: n if n != 17 else None)):
            with self.assertRaisesRegex(RuntimeError, "18"):
                report.refresh("sync", [])
        files = self.publish.call_args.args[0]
        self.assertIn(report.PENDING, files["17/checks.svg"])
        self.assertIn(report.REVIEW, files["18/checks.svg"])
        self.assertIn(report.PASSED, files["19/checks.svg"])
