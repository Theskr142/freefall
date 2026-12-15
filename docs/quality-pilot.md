# Freefall quality pilot

This branch demonstrates five checks on a **fixed pair of reviewed commits**. It
runs only on pushes to `research/pr-quality-standards` in `Theskr142/freefall`.
There is no PR trigger, comment bot, write permission or change to the default
branch. The existing CI and Matrix workflows are untouched.

The example compares `98e1c32` with `272668f`, a planner fix that stops later
keystrokes after a failed or declined action. The two SHAs are pinned in
[the workflow](../.github/workflows/quality-pilot.yml). In GitHub Actions, open
**Freefall quality pilot** and select a run to see the summary for each job.

## Reading the results

| Job | What changes the result |
| --- | --- |
| Windows and Linux regression comparisons | Each runs the Python suite on both snapshots. A new failing test ID, missing ID or new skip makes the comparison red. Shared failures remain visible. |
| Safety and privacy | Nine named cases must pass on the Linux candidate, including simulated double Esc, dry-run, consent, cancellation, redaction and Windows policy. Missing and skipped cases fail the job. This job also tests the comparison code. |
| Ruff | Advisory default lint checks on Python source and tests. |
| mypy | Advisory checks on Python source including untyped function bodies, ignoring missing imports. |

Green comparisons mean **no new failing IDs or lost coverage detected** in the
selected tests. They do not certify every test passed. Renames, intentional
removals, flaky tests and new platform skips need human review. A failure
changing cause under the same test ID can escape detection. Parameters are
compared but omitted in summaries. Expand a category to see up to 20 examples.

Lint and type counts match diagnostics by file, rule and message, including
multiplicity. Moving lines alone does not create a finding. This can mask a
resolved and newly introduced identical warning in the same file. New findings
are advisory. Tool errors, incomplete test collection and dependency mismatches
stop the check.

The comparison omits four Windows desktop checks for hook installation,
physical displays, backend selection and permission diagnostics. See
[`EXCLUDE` and `SAFETY`](../scripts/quality_pilot/pilot.py) for the exact list.
This pilot does not check Swift, Rust, hardware, macOS, dependency changes or
whether two PRs overlap. It does not replace the project's other checks.

## Shared comparison runner

The [fork queue](https://github.com/Theskr142/freefall/blob/main/docs/fork-pr-checks.md)
pins a version of this runner and uses `tests --paired` for Windows and Linux.
The pilot above and the local commands below keep the strict single-platform
behavior. Paired mode defers only a new test skipped during setup by an active
boolean `skipif` marker. The fork requires a passing result for that exact new
test on the other OS before publishing success. It compares SHA-256 digests of
full pytest IDs so different parameters cannot satisfy each other. Existing
skips, lost cases, unconditional skips and expected failures keep their usual
treatment. Safety checks always require every selected case to pass.

## Trying another change

Only use trusted, reviewed snapshots. Running tests executes their code. For a
new example, update both full commit IDs in the workflow on the pilot branch,
using the candidate's intended baseline. Push that branch only. Re-running a
job repeats the pinned pair. To stop the experiment, stop pushing to the branch.

For local use, prepare two clean source directories and a fresh Python 3.12
virtual environment. From this branch with that environment active, substitute
the two directory paths for `base` and `candidate` below.

```sh
python scripts/quality_pilot/pilot.py install base candidate
python -m pip install ruff==0.14.10 mypy==1.19.1 mypy-extensions==1.2.0 pathspec==1.1.1 librt==0.17.0
python -m unittest discover -s scripts/quality_pilot -v
python scripts/quality_pilot/pilot.py safety base candidate
python scripts/quality_pilot/pilot.py tests base candidate
python scripts/quality_pilot/pilot.py lint base candidate
python scripts/quality_pilot/pilot.py types base candidate
```

The install step installs the shared project and development dependencies,
without installing either source tree. Each test run uses its own source path,
temporary home and interpreter process. The runner clears an inherited
`FREEFALL_DATA_DIR` for each subprocess so one revision cannot populate the
other's model cache through that setting. The runner provides no sandbox.
To inspect an individual failure locally, run pytest in the affected
tree with `PYTHONPATH` set to its `src` directory. The pilot keeps raw test
output out of public summaries.
