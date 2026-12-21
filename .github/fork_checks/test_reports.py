"""Tests for displaying only revision-matched evidence from each PR's jobs."""

import json
import subprocess
from hashlib import sha256
from unittest import TestCase
from unittest.mock import patch
from xml.etree import ElementTree

import queue_prs as queue
import reports as report

HEAD = "a" * 40
BASE = "b" * 40
RUN = {
    "head_branch": "main",
    "head_repository": {"full_name": report.FORK},
    "workflow_id": 455408456,
    "event": "schedule",
}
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
    jobs = [
        {"name": "PR 350 / " + platform, "id": index, "status": "completed", "conclusion": conclusion}
        for index, platform in enumerate(report.PLATFORMS)
    ]
    jobs.append({"name": "PR 351 / Linux", "id": 3, "status": "completed", "conclusion": "failure"})
    with (
        patch.object(report, "api", return_value=run),
        patch.object(report, "pages", return_value=jobs),
        patch.object(report, "job_logs", return_value=log),
    ):
        return report.collect(350, 1, head)


def paired_log(os_name, passed=(), conditional=(), blocking=0):
    log = LOG.replace("Added passes: 2", f"Added passes: {len(passed)}").replace(
        "0 new skips", f"{blocking} blocking skips · {len(conditional)} conditional additions"
    )
    skipped = 1 + len(conditional) + blocking
    log = log.replace("| Candidate | 17 | 2 | 1 |", f"| Candidate | {15 + len(passed)} | 2 | {skipped} |")
    proof = [
        f"FFPAIR1 {kind} {value}" for kind, ids in (("passed", passed), ("conditional", conditional)) for value in ids
    ]
    return "\n".join([*proof, f"## Tests on {os_name}", log])


def pair(windows, linux, require_paired=True):
    jobs = [
        {"name": "PR 373 / " + platform, "id": i, "status": "completed", "conclusion": "success"}
        for i, platform in enumerate(report.PLATFORMS)
    ]
    with (
        patch.object(report, "jobs_for", return_value=jobs),
        patch.object(report, "job_logs", side_effect=[windows, linux]),
    ):
        return report.collect(373, 1, HEAD, BASE, require_paired=require_paired)


class PublicationTests(TestCase):
    def setUp(self):
        self.files = {"README.md": "index", "reports.json": "{}", "373/checks.svg": "result"}
        self.previous, self.old_tree = "1" * 40, "2" * 40
        self.current, self.new_tree = "3" * 40, "4" * 40
        self.created = []
        self.entries = {
            self.old_tree: {"reports.json": HEAD, "README.md": BASE, "373": "5" * 40},
        }
        self.entries[self.new_tree] = dict(self.entries[self.old_tree], **{"449": "6" * 40})
        self.failed = subprocess.CalledProcessError(1, ["update-ref"])
        self.update = self.enterContext(patch.object(report.subprocess, "run", side_effect=[self.failed, None]))
        self.snapshot = self.enterContext(
            patch.object(report, "snapshot", return_value=(self.current, self.new_tree, {}))
        )
        self.enterContext(patch.object(report, "api", side_effect=self.api))

    def api(self, path, data=None):
        if data is not None:
            self.created.append((path, data))
            return {"sha": f"{100 + len(self.created):040x}"}
        entries = self.entries[path.rsplit("/", 1)[1]]
        return {
            "truncated": False,
            "tree": [
                {
                    "path": name,
                    "type": "tree" if name.isdecimal() else "blob",
                    "mode": "040000" if name.isdecimal() else "100644",
                    "sha": value,
                }
                for name, value in entries.items()
            ],
        }

    def test_race_with_an_unrelated_placeholder_reuses_latest_tree_and_parent(self):
        report.publish(self.files, self.previous, self.old_tree)
        self.assertEqual(self.update.call_count, 2)
        self.assertEqual([tree[1]["base_tree"] for tree in self.created[::2]], [self.old_tree, self.new_tree])
        self.assertEqual([commit[1]["parents"] for commit in self.created[1::2]], [[self.previous], [self.current]])
        self.assertEqual(self.created[0][1]["tree"], self.created[2][1]["tree"])
        for request in self.update.call_args_list:
            self.assertFalse(json.loads(request.kwargs["input"])["force"])

    def test_overlapping_folders_changed_index_or_removed_reports_stop_the_write(self):
        latest = self.entries[self.new_tree]
        for change in ("373", "reports.json", "README.md", "removed", "unrelated.txt", "same-folder"):
            self.entries[self.new_tree] = dict(latest)
            if change == "removed":
                del self.entries[self.new_tree]["373"]
            elif change == "same-folder":
                self.files["449/README.md"] = "new result"
            else:
                self.entries[self.new_tree][change] = "7" * 40
            self.update.reset_mock()
            self.update.side_effect = self.failed
            with self.subTest(change=change), self.assertRaises(subprocess.CalledProcessError):
                report.publish(self.files, self.previous, self.old_tree)
            self.assertEqual(self.update.call_count, 1)

    def test_no_retry_when_the_branch_has_not_moved_or_was_deleted(self):
        for snapshot in ((self.previous, self.old_tree, {}), (None, None, {})):
            self.snapshot.return_value = snapshot
            self.update.reset_mock()
            self.update.side_effect = self.failed
            with self.assertRaises(subprocess.CalledProcessError):
                report.publish(self.files, self.previous, self.old_tree)
            self.assertEqual(self.update.call_count, 1)

    def test_repeated_races_stop_after_two_retries(self):
        self.update.side_effect = self.failed
        self.snapshot.side_effect = [(self.current, self.new_tree, {}), ("7" * 40, "8" * 40, {})]
        self.entries["8" * 40] = dict(self.entries[self.new_tree], **{"450": "9" * 40})
        with self.assertRaises(subprocess.CalledProcessError):
            report.publish(self.files, self.previous, self.old_tree)
        self.assertEqual(self.update.call_count, 3)

    def test_lost_success_response_does_not_publish_twice(self):
        self.snapshot.return_value = (f"{102:040x}", "4" * 40, {})
        report.publish(self.files, self.previous, self.old_tree)
        self.update.assert_called_once()
        self.assertEqual(len(self.created), 2)

    def test_never_retry_with_a_truncated_tree(self):
        def incomplete(path, data=None):
            obj = self.api(path, data)
            if not data:
                obj["truncated"] = True
            return obj

        with (
            patch.object(report, "api", side_effect=incomplete),
            self.assertRaisesRegex(ValueError, "Incomplete report tree"),
        ):
            report.publish(self.files, self.previous, self.old_tree)
        self.update.assert_called_once()


class PairedTests(TestCase):
    a, b = "1" * 64, "2" * 64

    def test_verify_the_set_of_added_passes_per_platform_without_listing_ids(self):
        verdict, base, rows = pair(paired_log("win32", [self.b, self.a]), paired_log("linux", [self.a]))
        rendered = report.render(704, HEAD, verdict, base, rows)
        for platform, ids in (("Windows", [self.a, self.b]), ("Linux", [self.a])):
            digest = sha256("\n".join(ids).encode("ascii")).hexdigest()
            row = next(line for line in rendered["README.md"].splitlines() if f"[{platform}]" in line)
            self.assertIn(f"<!-- added-passes-sha256 {digest} -->", row)
            self.assertNotIn(digest, rendered["checks.svg"])
            self.assertNotIn(self.a, row)

    def test_linux_skip_needs_the_exact_added_windows_pass_and_vice_versa(self):
        win = paired_log("win32", [self.a], [self.b])
        linux = paired_log("linux", [self.b], [self.a])
        verdict, base, rows = pair(win, linux)
        self.assertEqual((verdict, base), (report.PASSED, BASE))
        self.assertIn("passed on Linux", rows[0][2])
        self.assertIn("passed on Windows", rows[1][2])
        self.assertNotIn(self.a, str(rows))
        self.assertNotIn(self.b, str(report.render(373, HEAD, verdict, base, rows)))

    def test_job_log_timestamps_and_parameterized_cases(self):
        prefix = "2026-12-15T17:59:20.9859937Z "
        win = paired_log("win32", [self.a, self.b])
        linux = paired_log("linux", conditional=[self.b, self.a])

        def hosted(data):
            return "\r\n".join(prefix + line for line in data.splitlines())

        result = pair(hosted(win), hosted(linux))
        self.assertEqual(result[0], report.PASSED)
        self.assertIn("2", result[2][1][2])

    def test_review_if_missing_on_peer_skipped_on_both_or_wrong_parameter(self):
        linux = paired_log("linux", conditional=[self.a])
        for win in (
            paired_log("win32"),
            paired_log("win32", conditional=[self.a]),
            paired_log("win32", passed=[self.b]),
        ):
            verdict, _, rows = pair(win, linux)
            self.assertEqual(verdict, report.REVIEW)
            self.assertIn("unverified", rows[1][1])

    def test_unverified_label_wins_the_row_over_known_flaky(self):
        def flaky(log):
            return log.replace("Added passes: 0", "Added passes: 0 · 2 known flaky failures").replace(
                "| Candidate | 15 | 2 |", "| Candidate | 15 | 4 |"
            )

        verdict, _, rows = pair(flaky(paired_log("win32", conditional=[self.a])), paired_log("linux"))
        self.assertEqual(verdict, report.REVIEW)
        self.assertEqual(rows[0][1], "15 passed · 2 existing failures · 1 unverified")
        self.assertIn("2 new failures of known flaky tests", rows[0][2])
        verdict, _, rows = pair(flaky(paired_log("win32", conditional=[self.a])), paired_log("linux", [self.a]))
        self.assertEqual(verdict, report.PASSED)
        self.assertIn("known flaky", rows[0][1])

    def test_blocking_skip_stays_red_even_with_matching_case(self):
        win = paired_log("win32", [self.a])
        linux = paired_log("linux", conditional=[self.a], blocking=1)
        self.assertEqual(pair(win, linux)[0], report.REVIEW)

    def test_never_accept_ambiguous_missing_or_duplicate_proof(self):
        win = paired_log("win32", [self.a])
        linux = paired_log("linux", conditional=[self.a])
        for broken in (
            win.replace(self.a, ""),
            win.replace(self.a, "x" * 64),
            win + f"\nFFPAIR1 passed {self.a}",
            paired_log("win32", [self.a, self.a]),
            paired_log("win32", [self.a], [self.a]),
            win.replace("on win32", "on linux"),
            win.replace("Added passes: 1", "Added passes: 0"),
            win.replace("0 blocking skips", "1 new skips"),
            LOG,
        ):
            with self.subTest(case=broken[:80]), self.assertRaises(ValueError):
                pair(broken, linux)

    def test_old_results_are_readable_but_cannot_substitute_for_paired_checks(self):
        self.assertEqual(pair(LOG, LOG, require_paired=False)[0], report.PASSED)
        with self.assertRaises(ValueError):
            pair(LOG, LOG)
        with self.assertRaises(ValueError):
            pair(LOG, paired_log("linux"), require_paired=False)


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

    def test_known_flaky_failures_are_shown_but_do_not_flag_the_revision(self):
        log = LOG.replace("| Candidate | 17 | 2 | 1 |", "| Candidate | 17 | 4 | 1 |").replace(
            "Added passes: 2", "Added passes: 2 · 2 known flaky failures"
        )
        verdict, _, rows = collect(log)
        self.assertEqual(verdict, report.PASSED)
        self.assertIn("2 existing failures · 2 known flaky", rows[0][1])
        self.assertIn("2 new failures of known flaky tests", rows[0][2])
        none_shared = log.replace("2 failing on both", "0 failing on both").replace(
            "| Candidate | 17 | 4 | 1 |", "| Candidate | 17 | 2 | 1 |"
        )
        verdict, _, rows = collect(none_shared)
        self.assertEqual(verdict, report.PASSED)
        self.assertTrue(rows[0][1].endswith("passed (+2) · 2 known flaky"))
        # The older line without the count still reads as zero known flaky failures.
        self.assertNotIn("known flaky", collect()[2][0][1])

    def test_known_flaky_count_must_add_up_and_cannot_hide_a_new_failure(self):
        flaky = LOG.replace("Added passes: 2", "Added passes: 2 · 2 known flaky failures")
        with self.assertRaises(ValueError):
            collect(flaky)  # The candidate still reports only the 2 shared failures.
        new = flaky.replace("New failures: 0", "New failures: 1").replace(
            "| Candidate | 17 | 2 | 1 |", "| Candidate | 17 | 5 | 1 |"
        )
        self.assertEqual(collect(new)[0], report.REVIEW)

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
        status = {
            "context": report.context(27),
            "state": "failure",
            "creator": {"login": "github-actions[bot]"},
            "target_url": f"{report.WEB}/actions/runs/41",
        }
        with patch.object(report, "pages", return_value=[status]):
            self.assertEqual(report.previous_run(27, HEAD), 41)
            self.assertIsNone(report.previous_run(28, HEAD))
            status["creator"]["login"] = "unrelated"
            self.assertIsNone(report.previous_run(27, HEAD))

    def test_different_baseline_is_rejected(self):
        jobs = [{"name": "PR 78 / Windows", "id": 1, "status": "completed", "conclusion": "success"}]
        with (
            patch.object(report, "jobs_for", return_value=jobs),
            patch.object(report, "job_logs", return_value=LOG),
            self.assertRaisesRegex(ValueError, "Mixed baselines"),
        ):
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
        with patch.object(report, "collect", return_value=collect()) as get:
            decisions = report.refresh("42", self.selection)
        self.assertEqual(decisions, {"17": "superseded", "18": "superseded", "19": "passed"})
        get.assert_any_call(19, 42, HEAD, BASE, require_paired=True)
        files = self.publish.call_args.args[0]
        self.assertIn(report.PENDING, files["17/checks.svg"])
        self.assertIn("dddddddd", files["17/checks.svg"])
        self.assertNotIn("18/checks.svg", files)
        self.assertIn(report.PASSED, files["19/checks.svg"])

    def test_bad_evidence_cannot_pass_or_discard_a_different_pr(self):
        good = collect()

        def evidence(number, *args, **kwargs):
            if number == 17:
                raise ValueError("bad evidence")
            if number == 18:
                return report.PENDING, None, []
            return good

        with patch.object(report, "collect", side_effect=evidence):
            decisions = report.refresh("42", self.selection)
        self.assertEqual(decisions, {"17": "review", "19": "passed"})
        files = self.publish.call_args.args[0]
        self.assertIn(report.REVIEW, files["17/checks.svg"])
        self.assertIn(report.PENDING, files["18/checks.svg"])
        self.assertIn(report.PASSED, files["19/checks.svg"])
        self.assertNotIn("PR 350", files["19/checks.svg"])

    def test_two_successful_jobs_still_need_matching_evidence_within_each_pr(self):
        # Two PRs even share the same head. A pass in one cannot satisfy a skip in the other.
        rows = [self.selection[0], self.selection[2]]
        logs = {
            1: paired_log("win32", passed=["1" * 64]),
            2: paired_log("linux", conditional=["1" * 64]),
            3: paired_log("win32", passed=["2" * 64]),
            4: paired_log("linux", conditional=["1" * 64]),
        }
        jobs = [
            {
                "name": f"PR {row['number']} / {platform}",
                "status": "completed",
                "conclusion": "success",
                "id": 2 * i + j,
            }
            for i, row in enumerate(rows)
            for j, platform in enumerate(report.PLATFORMS, 1)
        ]
        with (
            patch.object(report, "jobs_for", return_value=jobs),
            patch.object(report, "job_logs", side_effect=logs.__getitem__),
        ):
            decisions = report.refresh("42", rows)
        files = self.publish.call_args.args[0]
        self.assertIn("passed on Windows", files["17/README.md"])
        self.assertIn("unverified", files["19/checks.svg"])
        with (
            patch.object(queue, "api") as post,
            patch.object(queue, "append"),
            self.assertRaisesRegex(RuntimeError, r"review for PRs \[19\]"),
        ):
            queue.publish(rows, jobs, "run", json.loads(json.dumps(decisions)))
        self.assertEqual(
            [(c.args[1]["context"], c.args[1]["state"]) for c in post.call_args_list],
            [(queue.context(17), "success"), (queue.context(19), "failure")],
        )

    def test_repair_uses_saved_jobs_without_marking_new_work_green(self):
        self.selection[0]["restore"] = True
        self.selection[2]["restore"] = True
        self.before[19] = self.after[19] = "d" * 40
        with (
            patch.object(report, "collect", return_value=collect()) as get,
            patch.object(report, "previous_run", return_value=57) as status,
        ):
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

        with (
            patch.object(report, "collect", side_effect=evidence),
            patch.object(report, "previous_run", side_effect=lambda n, h: n if n != 17 else None),
            self.assertRaisesRegex(RuntimeError, "18"),
        ):
            report.refresh("sync", [])
        files = self.publish.call_args.args[0]
        self.assertIn(report.PENDING, files["17/checks.svg"])
        self.assertIn(report.REVIEW, files["18/checks.svg"])
        self.assertIn(report.PASSED, files["19/checks.svg"])
