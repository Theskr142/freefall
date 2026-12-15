"""Tests for displaying only revision-matched evidence from the PR 350 jobs."""

from unittest import TestCase
from unittest.mock import patch
from xml.etree import ElementTree

import report_350 as report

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
    jobs = [{"name": "PR 350 / " + platform, "id": index, "status": "completed", "conclusion": conclusion}
            for index, platform in enumerate(report.PLATFORMS)]
    jobs.append({"name": "PR 351 / Linux", "id": 3, "status": "completed", "conclusion": "failure"})
    with (patch.object(report, "api", return_value=run),
          patch.object(report, "pages", return_value=jobs),
          patch.object(report, "job_logs", return_value=log)):
        return report.collect(1, head)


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
        image = report.render("c" * 40, *result)["checks.svg"]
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
        files = report.render(HEAD, *collect(LOG + "<script>untrusted</script>"))
        ElementTree.fromstring(files["checks.svg"])
        self.assertEqual(set(files), {"README.md", "checks.svg"})
        for body in files.values():
            self.assertNotIn("untrusted", body)

    def test_identical_report_does_not_commit(self):
        refs = [{"ref": "refs/heads/pr-350-results", "object": {"sha": HEAD}}]
        with patch.object(report, "api", side_effect=[refs, {"sha": BASE}, {"tree": {"sha": BASE}}]) as api:
            report.publish({"checks.svg": "<svg/>", "README.md": "report"})
            self.assertEqual(api.call_count, 3)
