# My Freefall PR checks

[Open the fork's Actions runs](https://github.com/Theskr142/freefall/actions/workflows/fork-pr-checks.yml).
Select a run with work to see the PR table, then open the Linux or Windows job
for a specific PR. Each tested head also has a commit status on this fork
linking to its run. The upstream repository controls its own required checks.

[GitHub sends PR events to the receiving repository](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#pull_request).
The fork therefore checks for new revisions at minutes 07, 22, 37 and 52 of
each UTC hour. GitHub may delay or drop scheduled runs. The next scan picks up
outstanding work. This covers open PRs, including drafts, by Theskr142 from
Theskr142/freefall into walidboulanouar/freefall. It checks the latest visible
commit, so intermediate pushes and PRs closed between scans may be missed.

## How to read a result

Each run pins the candidate SHA and its merge base with the PR target. This
compares the branch's changes in isolation, not the hypothetical merge result.
The [pilot](https://github.com/Theskr142/freefall/blob/769d6e465aedad513c8a24744db791a9dfc621ec/docs/quality-pilot.md)
runs the Python regression comparison on both platforms. The Linux job also runs
the nine safety cases and advisory Ruff and mypy comparisons. A changed dependency
set stops the comparison. Desktop-specific exclusions, new skips and missing IDs
are shown in the job summaries. A green comparison can include failures shared
with the baseline. A red job can indicate a setup error. This does not exercise
Rust, Swift, macOS or physical hardware.

If either revision has `tests/test_local_speech_wave.py`, both use the
`local-stt` NumPy pin (2.5.5) for the Windows and Linux regression tests.
The runner installs only the binary wheel after the advisory comparisons
because the NumPy stubs use newer syntax than the project's Python 3.11
type-checking target. The recognizer stays mocked and no models are downloaded.

For a newly added test that skips during setup under an active boolean
`pytest.mark.skipif`, the fork checks whether the same new case passed on the
other OS. It matches the full pytest ID, including parameters, using SHA-256
digests from both jobs for the same PR, base and head. A Windows-only test
that passes on Windows can therefore skip on Linux. Open the report to see
which platform verified the case.

To check exactly which new cases passed, compare the `added-passes-sha256`
comment in each platform's raw README row with the SHA-256 of its sorted
`FFPAIR1 passed` hashes, one hash per line, joined with LF and no final LF.
Rows without added passes omit it. This does not change the verdict.

Two successful jobs still need a verified comparison. An unmatched conditional
skip, a test skipped on both platforms, an unconditional new skip, a new
expected failure or a previously running test that starts skipping requires
review. New failures, missing test IDs and the nine safety checks keep their
existing rules. Standalone pilot runs keep treating all new skips as failures.

## Operating the queue

- Use **Run workflow** on the fork's main branch. Leave the field blank to
  check all outstanding revisions, or enter an open upstream PR number to force
  a fresh comparison after a failure or an update to the checks.
- Already tested heads, including failures, are skipped until the next push or
  an explicit recheck. The first scan after the paired comparison upgrade
  rechecks older skip-only alerts once using fresh jobs. It leaves the
  original runs intact. Interrupted comparisons without a final status are
  eligible again. Up to 80 PRs are selected per scan with at most 10 simultaneous
  test jobs. One scan runs at a time.
- Only the final job can publish commit statuses, only in this fork. It requires
  both GitHub job conclusions and the verified report for each PR. It never
  executes candidate code. Candidate jobs have
  read-only contents access and no saved checkout credentials. No comments,
  PR branch edits, labels or upstream settings changes are made.
- To pause or resume, disable or enable **My Freefall PR checks** in the
  fork's Actions menu. Keep the workflow and queue files on the fork's default
  branch when syncing. [GitHub may disable scheduled runs after prolonged
  inactivity](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/disable-and-enable-workflows).

## Reports in pull request descriptions

The [report index](https://github.com/Theskr142/freefall/tree/pr-results)
links each PR to its own image, text summary and job logs. When the queue
selects a revision, the panel shows that checks are pending. Once the batch
finishes, each report uses only its own platform jobs and tested commit.
Check the displayed revision because cached images can lag. The publisher
does not run candidate code or edit PRs. Its only writes are to the fork's
dedicated report branch.

To rebuild the reports from existing fork statuses without rerunning the
tests, use **Freefall PR reports** on the fork's main branch. A missing result
can mean the PR is new or the branch has changed. Ambiguous job evidence is
flagged for review. A failure in a different PR does not affect this PR's result.
Normal scans also restore a missing, pending or outdated panel when a completed
comparison is already recorded for that commit.

If another PR receives its first panel during publication, the publisher
checks that every existing folder and index is unchanged. It can retry up
to twice on top of unrelated new folders. It stops on overlapping updates
and never force-pushes the report branch.

After opening a PR, the author can append the following section once, replacing
every NUMBER with the upstream PR number. Preserve the section during later
description edits. Report updates do not require another edit. To remove it,
delete the section and its markers.

```markdown
<!-- freefall-fork-results:NUMBER:start -->
## Automated Python checks

[![Windows, Linux, safety, lint and type checks for PR NUMBER. Open the report for the tested commit and job logs.](https://raw.githubusercontent.com/Theskr142/freefall/pr-results/NUMBER/checks.svg)](https://github.com/Theskr142/freefall/tree/pr-results/NUMBER)

[Full results and job logs](https://github.com/Theskr142/freefall/tree/pr-results/NUMBER) · [PR commits](https://github.com/walidboulanouar/freefall/pull/NUMBER/commits)

These checks run on my fork and apply only to the commit shown. They exclude four desktop-specific tests.
<!-- freefall-fork-results:NUMBER:end -->
```
