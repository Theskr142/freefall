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
    return any(item["context"] == context(number) and item["state"] in ("success", "failure")
               for item in statuses)


def merge_base(pr):
    # Only run a head that is still the tip of the named branch on our fork.
    ref = "refs/remotes/origin/" + pr["head"]["ref"]
    head = sha(pr["head"]["sha"])
    target = sha(pr["base"]["sha"])
    if subprocess.run(["git", "check-ref-format", ref]).returncode:
        raise ValueError("Invalid branch")
    current = subprocess.run(["git", "rev-parse", "--verify", "--quiet", ref], capture_output=True, text=True)
    if current.returncode or current.stdout.strip() != head:
        return None  # Branch moved since checkout. Pick it up on the next scan.
    if subprocess.run(["git", "cat-file", "-e", target]).returncode:
        subprocess.run(["git", "fetch", "--no-tags", f"https://github.com/{UPSTREAM}.git", target], check=True)
    return sha(subprocess.check_output(["git", "merge-base", target, head], text=True).strip())


def plan(pulls, requested=None, *, recover=None, reports=None):
    selected = []
    seen = set()
    for pr in pulls:
        number = int(pr["number"])
        if not ours(pr) or number in seen or (requested and number != requested):
            continue
        seen.add(number)
        head = sha(pr["head"]["sha"])
        if not requested and checked(number, head):
            # A previous comparison may have finished without a report, e.g.
            # during a rollout. Repair it from the existing jobs, without
            # spending two more runners or publishing a second commit status.
            saved = (reports or {}).get(str(number), {})
            if recover is not None and (saved.get("head") != head or not saved.get("run")):
                recover.append({"number": number, "head": head, "restore": True})
            continue
        base = merge_base(pr)
        if base is None:
            print(f"PR {number} changed during discovery. Deferring.")
            continue
        selected.append({"number": number, "base": base, "head": head})
        if len(selected) == BATCH:
            break
    if requested and not selected:
        raise ValueError("No matching open PR with a current fork branch")
    return selected, len(seen)


def link(row):
    return f"[#{row['number']}](https://github.com/{UPSTREAM}/pull/{row['number']})"


def append(name, text):
    with Path(os.environ[name]).open("a", encoding="utf-8") as stream:
        print(text, file=stream)


def discover():
    manual = os.getenv("PR_NUMBER", "").strip()
    if manual and not re.fullmatch("[1-9][0-9]*", manual):
        raise ValueError("Enter an open PR number or leave the field empty")
    pulls = pages(f"repos/{UPSTREAM}/pulls?state=open&sort=created&direction=desc")
    recover: list[dict] = []
    reports = {}
    if not manual:
        try:
            report_file = api(f"repos/{FORK}/contents/reports.json?ref=pr-results")
            reports = json.loads(base64.b64decode(report_file["content"]))
        except (subprocess.CalledProcessError, ValueError, KeyError):
            print("Report index unavailable. Check revisions as usual and rebuild missing panels.")
    rows, scanned = plan(pulls, int(manual) if manual else None, recover=recover, reports=reports)
    append("GITHUB_OUTPUT", "rows=" + json.dumps(rows, separators=(",", ":")))
    append("GITHUB_OUTPUT", "panels=" + json.dumps(rows + recover, separators=(",", ":")))
    append("GITHUB_STEP_SUMMARY", f"## Fork checks\n\nScanned {scanned} open PRs from {OWNER}. "
           f"Selected {len(rows)} revisions.\n\n" + " · ".join(map(link, rows)))
    print(f"Scanned {scanned} matching PRs. Selected {len(rows)}. Recovering {len(recover)} reports.")


def publish(rows, jobs, run):
    # Only this trusted job can write statuses. Read conclusions from Actions,
    # never from a file or job output supplied by the code under test.
    outcomes = {job["name"]: job["conclusion"] for job in jobs}
    lines = ["## PR results", "", "| PR | Base | Head | Linux | Windows |", "|---|---|---|---|---|"]
    incomplete = []
    for row in rows:
        number = int(row["number"])
        head, base = sha(row["head"]), sha(row["base"])
        results = [outcomes.get(f"PR {number} / {platform}") for platform in PLATFORMS]
        if not all(state in ("success", "failure") for state in results):
            incomplete.append(number)
            continue  # Don't mark unfinished work as checked.
        ok = all(state == "success" for state in results)
        api(f"repos/{FORK}/statuses/{head}", {
            "state": "success" if ok else "failure",
            "context": context(number),
            "description": "Regression and safety checks passed. Lint and types advisory." if ok
                           else "Review failed fork checks in the run summary.",
            "target_url": run,
        })
        lines.append(f"| {link(row)} | {base[:8]} | [{head[:8]}](https://github.com/{FORK}/commit/{head}) "
                     f"| {results[0]} | {results[1]} |")
    append("GITHUB_STEP_SUMMARY", "\n".join(lines))
    if incomplete:
        raise RuntimeError(f"Missing or interrupted jobs for PRs {incomplete}. The next scan will retry.")


def main():
    if os.environ["GITHUB_REPOSITORY"] != FORK or os.environ["GITHUB_REF"] != "refs/heads/main":
        raise SystemExit("Run only on the fork default branch")
    if sys.argv[1:] == ["discover"]:
        discover()
    elif sys.argv[1:] == ["publish"]:
        run_id = int(os.environ["GITHUB_RUN_ID"])
        jobs = pages(f"repos/{FORK}/actions/runs/{run_id}/jobs?filter=latest", "jobs")
        publish(json.loads(os.environ["ROWS"]), jobs, f"https://github.com/{FORK}/actions/runs/{run_id}")
    else:
        raise SystemExit("Expected discover or publish")


if __name__ == "__main__":
    main()
