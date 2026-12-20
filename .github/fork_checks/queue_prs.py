"""Discover our upstream PRs and publish results only on their fork commits."""

import base64
import json
import os
import re
import subprocess
import sys
from pathlib import Path

OWNER = "Theskr142"
FORK = f"{OWNER}/freefall"
UPSTREAM = "walidboulanouar/freefall"
PLATFORMS = ("Linux", "Windows")
BATCH = 80  # Two matrix jobs per head. Leave room under the 256-job matrix limit.


def api(path, body=None):
    args = ["gh", "api", path]
    if body is not None:
        args.extend(["--method", "POST", "--input", "-"])
    return json.loads(subprocess.check_output(args, input=json.dumps(body).encode() if body else None))


def pages(path, key=None):
    separator = "&" if "?" in path else "?"
    page = 1
    while True:
        data = api(f"{path}{separator}per_page=100&page={page}")
        items = data[key] if key else data
        yield from items
        if len(items) < 100:
            break
        page += 1


def ours(pr):
    return (
        pr["state"] == "open"
        and pr["user"]["login"].lower() == OWNER.lower()
        and (pr["head"]["repo"] or {}).get("full_name", "").lower() == FORK.lower()
        and pr["base"]["repo"]["full_name"].lower() == UPSTREAM.lower()
    )


def sha(value):
    if not re.fullmatch("[0-9a-f]{40}", value):
        raise ValueError("Expected a full Git commit ID")
    return value


def context(number):
    return f"Freefall fork / PR {number}"


def checked(number, head):
    statuses = pages(f"repos/{FORK}/commits/{head}/statuses")
    return any(item["context"] == context(number) and item["state"] in ("success", "failure") for item in statuses)


def needs_platform_recheck(number, head, saved):
    """Rerun legacy skip-only alerts once. Never reinterpret a prior job as passing."""
    if saved.get("head") != head or saved.get("verdict") != "Review needed" or not saved.get("run"):
        return False
    # Discovery already fetches all branches. New reports say "blocking skips"
    # or "unverified", so this can only select the old comparison format.
    report = subprocess.run(
        ["git", "show", f"refs/remotes/origin/pr-results:{number}/README.md"],
        capture_output=True,
        encoding="utf-8",
        check=False,
    )
    if report.returncode or f"/commit/{head})" not in report.stdout:
        return False
    return (
        "9 of 9 passed" in report.stdout
        and re.search(r"\| 0 new failures · 0 missing IDs · [1-9]\d* new skips \|", report.stdout) is not None
        and not re.search(r"\b[1-9]\d* (?:new failures|missing IDs)\b", report.stdout)
    )


def upstream_tip(branch):
    # A pull list can describe a target older than a main commit just merged
    # into the PR. Resolve the named upstream branch once per discovery.
    ref = "refs/heads/" + branch
    if subprocess.run(["git", "check-ref-format", ref], check=False).returncode:
        raise ValueError("Invalid target branch")
    subprocess.run(
        ["git", "fetch", "--no-tags", "--no-recurse-submodules", f"https://github.com/{UPSTREAM}.git", ref], check=True
    )
    return sha(subprocess.check_output(["git", "rev-parse", "--verify", "FETCH_HEAD^{commit}"], text=True).strip())


def merge_base(pr, targets):
    # Only run a head that is still the tip of the named branch on our fork.
    ref = "refs/remotes/origin/" + pr["head"]["ref"]
    head = sha(pr["head"]["sha"])
    if subprocess.run(["git", "check-ref-format", ref], check=False).returncode:
        raise ValueError("Invalid branch")
    current = subprocess.run(
        ["git", "rev-parse", "--verify", "--quiet", ref], capture_output=True, text=True, check=False
    )
    if current.returncode or current.stdout.strip() != head:
        return None  # Branch moved since checkout. Pick it up on the next scan.
    branch = pr["base"]["ref"]
    if branch not in targets:
        targets[branch] = upstream_tip(branch)
    return sha(subprocess.check_output(["git", "merge-base", targets[branch], head], text=True).strip())


def plan(pulls, requested=None, *, recover=None, reports=None):
    selected = []
    targets = {}
    seen = set()
    if isinstance(requested, int):
        requested = {requested}
    for pr in pulls:
        number = int(pr["number"])
        if not ours(pr) or number in seen or (requested is not None and number not in requested):
            continue
        seen.add(number)
        head = sha(pr["head"]["sha"])
        saved = (reports or {}).get(str(number), {})
        if not requested and checked(number, head) and not needs_platform_recheck(number, head, saved):
            # A previous comparison may have finished without a report, e.g.
            # during a rollout. Repair it from the existing jobs, without
            # spending two more runners or publishing a second commit status.
            if recover is not None and (saved.get("head") != head or not saved.get("run")):
                recover.append({"number": number, "head": head, "restore": True})
            continue
        base = merge_base(pr, targets)
        if base is None:
            print(f"PR {number} changed during discovery. Deferring.")
            continue
        selected.append({"number": number, "base": base, "head": head})
        if len(selected) == BATCH:
            break
    if requested is not None and len(selected) != len(requested):
        raise ValueError("Each requested PR must be open with a current fork branch")
    return selected, len(seen)


def link(row):
    return f"[#{row['number']}](https://github.com/{UPSTREAM}/pull/{row['number']})"


def append(name, text):
    with Path(os.environ[name]).open("a", encoding="utf-8") as stream:
        print(text, file=stream)


def discover():
    manual = os.getenv("PR_NUMBER", "").strip()
    # Combine explicit rechecks in a single run of the shared queue. Never
    # expand a bad list to an unrestricted scan or silently run a subset.
    if manual and not re.fullmatch(r"[1-9][0-9]*(?:,[1-9][0-9]*)*", manual):
        raise ValueError("Enter comma-separated PR numbers or leave the field empty")
    requested = {int(n) for n in manual.split(",")} if manual else None
    if requested and len(requested) > BATCH:
        raise ValueError(f"Request at most {BATCH} different PRs")
    pulls = pages(f"repos/{UPSTREAM}/pulls?state=open&sort=created&direction=desc")
    recover: list[dict] = []
    reports = {}
    if not manual:
        try:
            report_file = api(f"repos/{FORK}/contents/reports.json?ref=pr-results")
            reports = json.loads(base64.b64decode(report_file["content"]))
        except (subprocess.CalledProcessError, ValueError, KeyError):
            print("Report index unavailable. Check revisions as usual and rebuild missing panels.")
    rows, scanned = plan(pulls, requested, recover=recover, reports=reports)
    append("GITHUB_OUTPUT", "rows=" + json.dumps(rows, separators=(",", ":")))
    append("GITHUB_OUTPUT", "panels=" + json.dumps(rows + recover, separators=(",", ":")))
    append(
        "GITHUB_STEP_SUMMARY",
        f"## Fork checks\n\nScanned {scanned} open PRs from {OWNER}. "
        f"Selected {len(rows)} revisions.\n\n" + " · ".join(map(link, rows)),
    )
    print(f"Scanned {scanned} matching PRs. Selected {len(rows)}. Recovering {len(recover)} reports.")


def publish(rows, jobs, run, decisions):
    # A trusted comparison can veto success. It cannot override a failed job.
    outcomes = {}
    for job in jobs:
        name = job["name"]
        outcomes[name] = job["conclusion"] if name not in outcomes else None
    lines = ["## PR results", "", "| PR | Base | Head | Linux | Windows | Comparison |", "|---|---|---|---|---|---|"]
    incomplete = []
    review = []
    for row in rows:
        number = int(row["number"])
        head, base = sha(row["head"]), sha(row["base"])
        decision = decisions.get(str(number))
        if decision == "superseded":
            lines.append(f"| {link(row)} | {base[:8]} | {head[:8]} | — | — | Superseded |")
            continue
        results = [outcomes.get(f"PR {number} / {platform}") for platform in PLATFORMS]
        if decision not in ("passed", "review") or not all(state in ("success", "failure") for state in results):
            incomplete.append(number)
            continue  # Don't mark unfinished work as checked.
        jobs_passed = all(state == "success" for state in results)
        ok = jobs_passed and decision == "passed"
        if jobs_passed and not ok:
            review.append(number)
        api(
            f"repos/{FORK}/statuses/{head}",
            {
                "state": "success" if ok else "failure",
                "context": context(number),
                "description": "Regression, platform and safety checks passed. Lint and types advisory."
                if ok
                else "Review the fork's test and platform comparisons in the run summary.",
                "target_url": run,
            },
        )
        lines.append(
            f"| {link(row)} | {base[:8]} | [{head[:8]}](https://github.com/{FORK}/commit/{head}) "
            f"| {results[0]} | {results[1]} | {'Passed' if ok else 'Review needed'} |"
        )
    append("GITHUB_STEP_SUMMARY", "\n".join(lines))
    if incomplete:
        raise RuntimeError(f"Missing jobs or comparison evidence for PRs {incomplete}. The next scan will retry.")
    if review:
        raise RuntimeError(f"Cross-platform comparison requires review for PRs {review}.")


def main():
    if os.environ["GITHUB_REPOSITORY"] != FORK or os.environ["GITHUB_REF"] != "refs/heads/main":
        raise SystemExit("Run only on the fork default branch")
    if sys.argv[1:] == ["discover"]:
        discover()
    elif sys.argv[1:] == ["publish"]:
        run_id = int(os.environ["GITHUB_RUN_ID"])
        jobs = pages(f"repos/{FORK}/actions/runs/{run_id}/jobs?filter=latest", "jobs")
        decisions = json.loads(os.environ.get("DECISIONS") or "{}")
        publish(json.loads(os.environ["ROWS"]), jobs, f"https://github.com/{FORK}/actions/runs/{run_id}", decisions)
    else:
        raise SystemExit("Expected discover or publish")


if __name__ == "__main__":
    main()
