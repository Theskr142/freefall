"""Compare two trusted Freefall source snapshots without modifying their tests."""

import argparse
import html
import json
import os
import subprocess
import sys
import tempfile
import time
import tomllib
from collections import Counter
from hashlib import sha256
from pathlib import Path

# Explicit IDs make a deleted or skipped safeguard visible.
SAFETY = {
    "Dry-run executor": "tests/test_act.py::test_executor_dry_run_records_and_honours_killswitch",
    "Double Esc": "tests/test_act.py::test_input_monitor_logic",
    "Cancel held input": "tests/test_brain.py::test_cancelled_run_releases_held_input",
    "Stop the planner": "tests/test_brain.py::test_kill_switch_stops_run",
    "Deny without confirmation": "tests/test_brain.py::test_live_mode_denies_unconfirmed_risky_action",
    "Drive consent": "tests/test_server.py::test_consent_confirmation_and_revocation",
    "Redact sensitive data": "tests/test_redact.py::test_redact_shapes_and_custom_key_env",
    "Capture exclusions": "tests/test_windows_policy.py::test_windows_capture_never_silently_ignores_exclusions",
    "Windows live hooks required": "tests/test_windows_policy.py::test_windows_cannot_disable_live_hooks",
}

# Avoid desktop-dependent checks. The simulated input tests still run.
EXCLUDE = [
    "tests/test_windows_hook.py::test_hooks_install_and_stop_cleanly",
    "tests/test_windows_display.py::test_windows_displays_and_cursor_are_physical_pixels",
    "tests/test_windows_display.py::test_windows_capture_backend_selection",
    "tests/test_windows_display.py::test_windows_doctor_permission_rows_need_no_macos_fixes",
]

# Known flaky: these still run and are still shown, but a new failure here does not fail the job.
# Every parameter of a listed test counts. Remove an entry once the case is steady.
KNOWN_FLAKY = [
    # Fake-model bench case, flagged as a new failure on unrelated PRs (Rust-only #2621 among them, Dec 20).
    "tests/bench/everyday_requests/test_everyday_requests.py::test_everyday_request_first_try",
    # Its aggregate: it only totals the cases above, so it adds no signal of its own while they are listed.
    "tests/bench/everyday_requests/test_everyday_requests.py::test_first_try_score",
]


def dependencies(root):
    project = tomllib.loads((root / "pyproject.toml").read_text(encoding="utf-8"))["project"]
    return project["dependencies"] + project["optional-dependencies"]["dev"]


def run(root, *args, allowed=(0,), timeout=600):
    with tempfile.TemporaryDirectory() as home:
        env = dict(os.environ, HOME=home, USERPROFILE=home, PYTHONPATH=str(root / "src"),
                   PYTHONNOUSERSITE="1", PYTHONDONTWRITEBYTECODE="1", PYTHONUTF8="1",
                   PYTEST_DISABLE_PLUGIN_AUTOLOAD="1", PYTEST_ADDOPTS="")
        # This override takes precedence over the temporary home and the test's own config.
        env.pop("FREEFALL_DATA_DIR", None)
        result = subprocess.run([sys.executable, *args], env=env, cwd=root, capture_output=True, check=False,
                                encoding="utf-8", errors="replace", timeout=timeout)
    if result.returncode not in allowed:
        # Avoid publishing raw test output or environment data in a public workflow.
        stage = args[1] if args[0] == "-m" else "pytest collection or execution"
        raise RuntimeError(f"{root.name}: {stage} exited {result.returncode}. "
                           "Reproduce locally to inspect tool or collection errors.")
    return result


def tests(root, selection, *, conditional=False):
    with tempfile.TemporaryDirectory() as temp:
        output = Path(temp) / "outcomes.json"
        # Collection and execution share one process. A full tree can take over ten minutes on any hosted runner.
        selection = list(selection)
        full = selection[:1] == ["tests"]
        budget = 1200 if full else 600
        side = root.name if root.name in {"base", "candidate"} else "snapshot"
        start = time.monotonic()
        try:
            run(root, str(Path(__file__).resolve().with_name("collect_tests.py")), str(output), *selection,
                timeout=budget)
        except subprocess.TimeoutExpired:
            # No partial comparison. Keep child output, paths and test parameters out of public logs.
            raise RuntimeError(f"{side} pytest exceeded {budget}s. Comparison incomplete.") from None
        if full:
            print(f"{side} pytest finished in {time.monotonic() - start:.1f}s", flush=True)
        results = json.loads(output.read_text(encoding="utf-8"))
        return results if conditional else normalize_skips(results)


def normalize_skips(results):
    return {node: "skipped" if outcome == "conditional" else outcome for node, outcome in results.items()}


def additions(base, head, outcome):
    return {node for node in head.keys() - base.keys() if head[node] == outcome}


def platform_evidence(base, head):
    """Match parameterized tests exactly without logging parameter values."""
    for state in ("conditional", "passed"):
        for node in sorted(additions(base, head, state)):
            yield f"FFPAIR1 {state} {sha256(node.encode('utf-8')).hexdigest()}"


def details(label, items):
    if not items:
        return ""
    rows = [html.escape(item[:400]) for item in sorted(items)[:20]]
    if len(items) > 20:
        rows.append(f"... and {len(items) - 20} more")
    return f"\n<details><summary>{label} ({len(items)})</summary>\n\n<pre>" + "\n".join(rows) + "</pre>\n\n</details>\n"


def compare(base, head, *, paired=False):
    pending = additions(base, head, "conditional") if paired else set()
    base, head = normalize_skips(base), normalize_skips(head)
    old = {name for name, state in base.items() if state == "failed"}
    failures = {name for name, state in head.items() if state == "failed"}
    added = failures - old
    flaky = {name for name in added if name.split("[", 1)[0] in KNOWN_FLAKY}
    added -= flaky
    lost = base.keys() - head.keys()
    skipped = {name for name, state in head.items() if state == "skipped" and base.get(name) != "skipped"}
    skipped -= pending
    fixed = {name for name in old if head.get(name) == "passed"}
    new_passes = additions(base, head, "passed")
    report = ["| Revision | Passed | Failed | Skipped or xfail |", "|---|---:|---:|---:|"]
    for label, outcomes in (("Base", base), ("Candidate", head)):
        counts = Counter(outcomes.values())
        report.append(f"| {label} | {counts['passed']} | {counts['failed']} | {counts['skipped']} |")
    skip_counts = f"{len(skipped)} new skips"
    if paired:
        skip_counts = f"{len(skipped)} blocking skips · {len(pending)} conditional additions"
    report += [
        "",
        (
            f"**New failures: {len(added)}** · {len(old & failures)} failing on both · "
            f"{len(fixed)} now passing · Added passes: {len(new_passes)} · "
            f"{len(flaky)} known flaky failures"
        ),
        f"{len(lost)} missing IDs · {skip_counts} · {len(EXCLUDE)} desktop exclusions",
    ]
    for label, items in (
        ("New failures", added),
        ("Known flaky, not counted", flaky),
        ("Missing or renamed", lost),
        ("New skips", skipped),
        ("Conditional additions awaiting the other OS", pending),
        ("New passing tests", new_passes),
        ("Now passing", fixed),
        ("Failing on both", old & failures),
    ):
        if items:
            report.append(details(label, [node.split("[", 1)[0] for node in items]))
    return "\n".join(report), bool(added or lost or skipped)


def safety(head):
    outcomes = tests(head, SAFETY.values())
    report = ["| Safeguard | Candidate |", "|---|---|"]
    for title, node in SAFETY.items():
        report.append(f"| {title} | {outcomes.get(node, 'missing')} |")
    return "\n".join(report), any(outcomes.get(node) != "passed" for node in SAFETY.values())


def findings(root, tool):
    # Ignore line shifts but count repeated findings, including identical messages.
    results: Counter[str] = Counter()
    if tool == "lint":
        raw = run(root, "-m", "ruff", "check", "--isolated", "--no-cache", "--target-version", "py311",
                  "--output-format=json", "src", "tests", allowed=(0, 1))
        for row in json.loads(raw.stdout):
            path = Path(row["filename"]).relative_to(root).as_posix()
            results[f"{path} [{row['code']}] {row['message']}"] += 1
    else:
        raw = run(root, "-m", "mypy", "--output=json", "--ignore-missing-imports", "--check-untyped-defs",
                  "--no-incremental", "--cache-dir", os.devnull, "src", allowed=(0, 1))
        for line in raw.stdout.splitlines():
            row = json.loads(line)
            if row["severity"] == "error":
                results[f"{Path(row['file']).as_posix()} [{row['code']}] {row['message']}"] += 1
    if bool(raw.returncode) != bool(results):
        raise RuntimeError(f"{tool} returned inconsistent diagnostics")
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("check", choices=["install", "safety", "tests", "lint", "types"])
    parser.add_argument("base", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument(
        "--paired",
        action="store_true",
        help="Defer new conditional skips to the fork's two-platform comparison",
    )
    args = parser.parse_args()
    if args.paired and args.check != "tests":
        parser.error("--paired is only for the regression comparison")
    base, head = args.base.resolve(), args.candidate.resolve()
    if base == head or not all((path / "src/freefall").is_dir() for path in (base, head)):
        parser.error("Provide two distinct Freefall source trees")
    if dependencies(base) != dependencies(head):
        parser.error("Dependency changes require separate environments outside this pilot")
    if args.check == "install":
        # Install shared dependencies only. Never install one tree into the other.
        subprocess.run([sys.executable, "-m", "pip", "install", "--disable-pip-version-check",
                        *dependencies(base)], check=True)
        return 0
    if args.check == "tests":
        selection = ["tests", *("--deselect=" + node for node in EXCLUDE)]
        before = tests(base, selection)
        after = tests(head, selection, conditional=args.paired)
        report, failed = compare(before, after, paired=args.paired)
        if args.paired:
            for line in platform_evidence(before, after):
                print(line)
    elif args.check == "safety":
        report, failed = safety(head)
    else:
        old, new = findings(base, args.check), findings(head, args.check)
        delta = new - old
        report = (
            f"Advisory only. **{delta.total()} new findings** · {old.total()} on base · "
            f"{new.total()} on candidate · {(old - new).total()} removed\n"
            + details("New findings", list(delta.elements()))
        )
        failed = False
    markdown = f"## {args.check.title()} on {sys.platform}\n\n{report}\n"
    print(markdown)
    if summary := os.getenv("GITHUB_STEP_SUMMARY"):
        with open(summary, "a", encoding="utf-8") as out:
            out.write(markdown)
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
