"""Offline tests for the fork's Actions queue."""

import json
import os
import subprocess
import unittest
from typing import ClassVar
from unittest.mock import call, patch

import queue_prs as queue


def pull(number=17, owner=queue.OWNER, source=queue.FORK, head="a" * 40):
    return {
        "number": number,
        "state": "open",
        "user": {"login": owner},
        "head": {"sha": head, "repo": {"full_name": source}, "ref": "fix/one"},
        "base": {"ref": "main", "sha": "b" * 40, "repo": {"full_name": queue.UPSTREAM}},
    }


class Selection(unittest.TestCase):
    def test_only_open_own_prs_from_this_fork(self):
        closed = dict(pull(), state="closed")
        deleted = pull()
        deleted["head"]["repo"] = None
        other_target = pull()
        other_target["base"]["repo"]["full_name"] = queue.FORK
        for item in (closed, deleted, other_target, pull(owner="another"), pull(source="another/freefall")):
            self.assertFalse(queue.ours(item))
        self.assertTrue(queue.ours(dict(pull(), draft=True)))

    @patch.object(queue, "merge_base", return_value="b" * 40)
    @patch.object(queue, "checked", side_effect=[True, False])
    def test_new_commit_runs_once(self, checked, merge_base):
        self.assertEqual(queue.plan([pull()])[0], [])
        update = pull(head="d" * 40)
        rows, count = queue.plan([update, update])
        self.assertEqual((count, len(rows)), (1, 1))
        self.assertEqual(checked.call_args_list, [call(17, "a" * 40), call(17, "d" * 40)])
        self.assertEqual(rows[0]["head"], "d" * 40)
        merge_base.assert_called_once_with(update, {})

    @patch.object(queue, "merge_base", return_value=None)
    def test_moving_branch_waits(self, _):
        with patch.object(queue, "checked", return_value=False):
            self.assertEqual(queue.plan([pull()])[0], [])

    @patch.object(queue, "merge_base", return_value="b" * 40)
    def test_explicit_recheck_still_enforces_ownership(self, _):
        with self.assertRaises(ValueError):
            queue.plan([pull(12), pull(17, owner="another")], requested=17)
        self.assertEqual(queue.plan([pull(12), pull(17)], requested=17)[0][0]["number"], 17)

    @patch.object(queue, "checked", return_value=False)
    @patch.object(queue, "upstream_tip", side_effect=["c" * 40, "d" * 40, "e" * 40])
    def test_pin_the_live_tip_per_target_per_scan(self, tip, _):
        # Old list SHA b predates the upstream commit merged into each PR.
        current = subprocess.CompletedProcess([], 0, "a" * 40)
        other = pull(19)
        other["base"]["ref"] = "release/1"
        with (
            patch.object(queue.subprocess, "run", return_value=current),
            patch.object(queue.subprocess, "check_output", return_value="f" * 40) as git,
        ):
            rows, _ = queue.plan([pull(), pull(18), other])
            queue.plan([pull()])
        self.assertEqual(tip.call_args_list, [call("main"), call("release/1"), call("main")])
        self.assertEqual(
            git.call_args_list, [call(["git", "merge-base", target * 40, "a" * 40], text=True) for target in "ccde"]
        )
        self.assertEqual([row["base"] for row in rows], ["f" * 40] * 3)

    @patch.object(queue, "upstream_tip")
    def test_no_target_fetch_for_checked_or_moved_heads(self, tip):
        with patch.object(queue, "checked", return_value=True):
            self.assertEqual(queue.plan([pull()])[0], [])
        with (
            patch.object(queue, "checked", return_value=False),
            patch.object(queue.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "d" * 40)),
        ):
            self.assertEqual(queue.plan([pull()])[0], [])
        tip.assert_not_called()

    def test_bad_target_or_fetch_failure_never_uses_old_sha(self):
        with self.assertRaisesRegex(ValueError, "Invalid target"):
            queue.upstream_tip("../invalid")
        ok = subprocess.CompletedProcess([], 0)
        with (
            patch.object(queue.subprocess, "run", side_effect=[ok, subprocess.CalledProcessError(1, "git")]),
            patch.object(queue.subprocess, "check_output") as resolve,
        ):
            with self.assertRaises(subprocess.CalledProcessError):
                queue.upstream_tip("main")
            resolve.assert_not_called()

    @patch.object(queue, "append")
    @patch.object(queue, "pages", return_value=[pull(17), pull(18), pull(19)])
    @patch.object(queue, "merge_base", return_value="d" * 40)
    def test_one_manual_batch_only_checks_the_requested_heads(self, merge, _, append):
        with patch.dict(os.environ, PR_NUMBER="17,19,17"):
            queue.discover()
        rows = json.loads(append.call_args_list[0].args[1].removeprefix("rows="))
        self.assertEqual([r["number"] for r in rows], [17, 19])
        self.assertEqual(merge.call_count, 2)
        with self.assertRaises(ValueError):
            queue.plan([pull(17), pull(19, owner="another")], requested={17, 19})

    def test_invalid_manual_list_fails_before_discovery(self):
        for value in ("17,", "17,0", ",17", "17,*", "17..19", "17, 19", ",".join(map(str, range(1, queue.BATCH + 2)))):
            with patch.dict(os.environ, PR_NUMBER=value), patch.object(queue, "pages") as pages:
                with self.assertRaises(ValueError):
                    queue.discover()
                pages.assert_not_called()

    def test_full_sha_required(self):
        for value in ("abc", "a" * 40 + "x", "../branch", "f" * 39 + "\n"):
            with self.assertRaises(ValueError):
                queue.sha(value)

    def test_pagination(self):
        with patch.object(queue, "api", side_effect=[list(range(100)), [100]]) as api:
            self.assertEqual(list(queue.pages("repo/pulls?state=open")), list(range(101)))
            api.assert_called_with("repo/pulls?state=open&per_page=100&page=2")

    def test_status_only_counts_for_this_pr(self):
        statuses = [{"context": queue.context(17), "state": "failure"}]
        with patch.object(queue, "api", return_value=statuses):
            self.assertTrue(queue.checked(17, "a" * 40))
            self.assertFalse(queue.checked(18, "a" * 40))

    @patch.object(queue, "checked", return_value=True)
    @patch.object(queue, "merge_base", return_value="b" * 40)
    @patch.object(queue.subprocess, "run")
    def test_only_prior_skip_only_reports_are_rechecked(self, run, merge_base, checked):
        head = "a" * 40
        old = f"/commit/{head})\n| 0 new failures · 0 missing IDs · 2 new skips |\n| 9 of 9 passed |"
        saved = {"17": {"head": head, "verdict": "Review needed", "run": 123}}
        for body, expected in [
            (old, 1),
            (old.replace("new skips", "blocking skips"), 0),
            (old.replace("new skips", "unverified"), 0),
            (old.replace("9 of 9", "8 of 9"), 0),
            (old.replace(head, "b" * 40), 0),
            (old + "\n| 1 missing IDs |", 0),
            (old + "\n| 18 new failures |", 0),
        ]:
            run.return_value = subprocess.CompletedProcess([], 0, body)
            self.assertEqual(len(queue.plan([pull()], reports=saved)[0]), expected)
        merge_base.assert_called_once()
        run.return_value = subprocess.CompletedProcess([], 1, "")
        self.assertEqual(queue.plan([pull()], reports=saved)[0], [])

    @patch.object(queue, "checked", return_value=True)
    @patch.object(queue, "merge_base")
    def test_existing_checks_recover_pending_missing_or_stale_panels_only(self, merge_base, _):
        recover: list[dict] = []
        manifest = {
            "17": {"head": "a" * 40, "run": 42},
            "18": {"head": "b" * 40, "run": 42},
            "19": {"head": "a" * 40, "run": None},
        }
        rows, count = queue.plan([pull(n) for n in (17, 18, 19, 20)], recover=recover, reports=manifest)
        self.assertEqual((rows, count), ([], 4))
        self.assertEqual([item["number"] for item in recover], [18, 19, 20])
        self.assertTrue(all(item["restore"] for item in recover))
        merge_base.assert_not_called()


class Publishing(unittest.TestCase):
    row: ClassVar[dict] = {"number": 17, "head": "a" * 40, "base": "b" * 40}

    @patch.object(queue, "append")
    @patch.object(queue, "api")
    def test_status_stays_on_the_fork(self, api, _):
        for result in ("success", "failure"):
            jobs = [
                {"name": "PR 17 / Linux", "conclusion": "success"},
                {"name": "PR 17 / Windows", "conclusion": result},
            ]
            queue.publish([self.row], jobs, "run", {"17": "passed"})
            path, body = api.call_args.args
            self.assertEqual(path, f"repos/{queue.FORK}/statuses/{self.row['head']}")
            self.assertEqual(body["state"], result)

    @patch.object(queue, "append")
    @patch.object(queue, "api")
    def test_interrupted_run_never_marked_complete(self, api, _):
        with self.assertRaises(RuntimeError):
            queue.publish([self.row], [{"name": "PR 17 / Linux", "conclusion": "success"}], "run", {"17": "passed"})
        api.assert_not_called()

    @patch.object(queue, "append")
    @patch.object(queue, "api")
    def test_missing_duplicate_or_superseded_results_never_publish_success(self, api, _):
        jobs = [{"name": "PR 17 / " + platform, "conclusion": "success"} for platform in queue.PLATFORMS]
        for decisions in ({}, {"17": "unknown"}, {"18": "passed"}):
            with self.assertRaisesRegex(RuntimeError, "17"):
                queue.publish([self.row], jobs, "run", decisions)
        with self.assertRaisesRegex(RuntimeError, "17"):
            queue.publish([self.row], jobs + jobs[:1], "run", {"17": "passed"})
        queue.publish([self.row], jobs, "run", {"17": "superseded"})
        api.assert_not_called()

    @patch.object(queue, "append")
    @patch.object(queue, "api")
    def test_unverified_skips_fail_the_run_without_affecting_other_prs(self, api, summary):
        rows = [self.row, dict(self.row, number=18, head="c" * 40)]
        jobs = [
            {"name": f"PR {n} / {platform}", "conclusion": "success"} for n in (17, 18) for platform in queue.PLATFORMS
        ]
        with self.assertRaisesRegex(RuntimeError, r"review for PRs \[17\]"):
            queue.publish(rows, jobs, "run", {"17": "review", "18": "passed"})
        self.assertEqual([item.args[1]["state"] for item in api.call_args_list], ["failure", "success"])
        self.assertIn("Review needed", summary.call_args.args[1])
