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
The [pilot](https://github.com/Theskr142/freefall/blob/c4ac05dbc229b39994d78ddf8fa806ef92e9ed10/docs/quality-pilot.md)
runs the Python regression comparison on both platforms. The Linux job also runs
the nine safety cases and advisory Ruff and mypy comparisons. A changed dependency
set stops the comparison. Desktop-specific exclusions, new skips and missing IDs
are shown in the job summaries. A green comparison can include failures shared
with the baseline. A red job can indicate a setup error. This does not exercise
Rust, Swift, macOS or physical hardware.

## Operating the queue

- Use **Run workflow** on the fork's main branch. Leave the field blank to
  check all outstanding revisions, or enter an open upstream PR number to force
  a fresh comparison after a failure or an update to the checks.
- Already tested heads, including failures, are skipped until the next push or
  an explicit recheck. Interrupted comparisons without a final status are
  eligible again. Up to 80 PRs are selected per scan with at most 10 simultaneous
  test jobs. One scan runs at a time.
- Only the final job can publish commit statuses, only in this fork. It reads
  GitHub job conclusions and never executes candidate code. Candidate jobs have
  read-only contents access and no saved checkout credentials. No comments,
  PR branch edits, labels or upstream settings changes are made.
- To pause or resume, disable or enable **My Freefall PR checks** in the
  fork's Actions menu. Keep the workflow and queue files on the fork's default
  branch when syncing. [GitHub may disable scheduled runs after prolonged
  inactivity](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/disable-and-enable-workflows).

## PR 350 description pilot

Only PR 350 embeds a [live report](https://github.com/Theskr142/freefall/tree/pr-350-results).
Its Markdown links to a small SVG and a text report stored together on a
dedicated branch in the fork. When the queue selects PR 350, a separate job
marks the result pending. Once the batch finishes, it checks both platform
jobs against the current branch tip and publishes the comparison. Cached
images can lag, so check the displayed commit before relying on a result.
The publisher only reads logs from the fork's trusted main-branch workflow.
It never executes PR code or edits PR descriptions. If the format of the
logs changes, a missing or ambiguous result requires review.

To refresh the panel from an existing run, use **PR 350 fork report** on
the fork's main branch and enter the run ID for a comparison of PR 350.
To remove the panel, delete the section between its two HTML markers in
the PR description. No other PR embeds the image automatically.
