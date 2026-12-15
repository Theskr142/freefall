"""Offline tests for the fork's Actions queue."""

import unittest
from unittest.mock import call, patch

import queue_prs as queue


def pull(number=17, owner=queue.OWNER, source=queue.FORK, head="a" * 40):
    return {
        "number": number,
        "state": "open",
        "user": {"login": owner},
        "head": {"sha": head, "repo": {"full_name": source}, "ref": "fix/one"},
        "base": {"sha": "b" * 40, "repo": {"full_name": queue.UPSTREAM}},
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
        merge_base.assert_called_once_with(update)

    @patch.object(queue, "merge_base", return_value=None)
    def test_moving_branch_waits(self, _):
        with patch.object(queue, "checked", return_value=False):
            self.assertEqual(queue.plan([pull()])[0], [])

    @patch.object(queue, "merge_base", return_value="b" * 40)
    def test_explicit_recheck_still_enforces_ownership(self, _):
        with self.assertRaises(ValueError):
            queue.plan([pull(12), pull(17, owner="another")], requested=17)
        self.assertEqual(queue.plan([pull(12), pull(17)], requested=17)[0][0]["number"], 17)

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
    @patch.object(queue, "merge_base")
    def test_existing_checks_recover_pending_missing_or_stale_panels_only(self, merge_base, _):
        recover: list[dict] = []
        manifest = {"17": {"head": "a" * 40, "run": 42}, "18": {"head": "b" * 40, "run": 42},
                    "19": {"head": "a" * 40, "run": None}}
        rows, count = queue.plan([pull(n) for n in (17, 18, 19, 20)], recover=recover, reports=manifest)
        self.assertEqual((rows, count), ([], 4))
        self.assertEqual([item["number"] for item in recover], [18, 19, 20])
        self.assertTrue(all(item["restore"] for item in recover))
        merge_base.assert_not_called()


class Publishing(unittest.TestCase):
    row = {"number": 17, "head": "a" * 40, "base": "b" * 40}

    @patch.object(queue, "append")
    @patch.object(queue, "api")
    def test_status_stays_on_the_fork(self, api, _):
        for result in ("success", "failure"):
            jobs = [{"name": "PR 17 / Linux", "conclusion": "success"},
                    {"name": "PR 17 / Windows", "conclusion": result}]
            queue.publish([self.row], jobs, "run")
            path, body = api.call_args.args
            self.assertEqual(path, f"repos/{queue.FORK}/statuses/{self.row['head']}")
            self.assertEqual(body["state"], result)

    @patch.object(queue, "append")
    @patch.object(queue, "api")
    def test_interrupted_run_never_marked_complete(self, api, _):
        with self.assertRaises(RuntimeError):
            queue.publish([self.row], [{"name": "PR 17 / Linux", "conclusion": "success"}], "run")
        api.assert_not_called()
