"""Maintain the image and linked text report embedded in Freefall PR 350 only."""

import html
import json
import os
import re
import subprocess
import sys

from queue_prs import FORK, api, pages, sha

REPO = f"repos/{FORK}"
WEB = f"https://github.com/{FORK}"
REPORT = "pr-350-results"
SOURCE = "fix/bench-capture-errors"
PLATFORMS = ("Windows", "Linux")
PENDING = "Awaiting checks"
REVIEW = "Review needed"
PASSED = "No new test failures"


def current_head():
    return sha(api(f"{REPO}/git/ref/heads/{SOURCE}")["object"]["sha"])


def job_logs(job_id):
    # Parse only fixed identifiers and numeric fields. Never render raw job text.
    cmd = ["gh", "api", f"{REPO}/actions/jobs/{int(job_id)}/logs"]
    result = subprocess.run(cmd, capture_output=True)
    if result.returncode and b"--allow-escape-sequences" in result.stderr:
        result = subprocess.run([*cmd, "--allow-escape-sequences"], capture_output=True)
    result.check_returncode()
    return result.stdout.decode("utf-8", errors="replace")


def one(pattern, data):
    matches = re.findall(pattern, data)
    if len(matches) != 1:
        raise ValueError("Missing or ambiguous job evidence")
    return matches[0]


def comparison(data):
    before = one(r"\| Base \| (\d+) \| (\d+) \| (\d+) \|", data)
    after = one(r"\| Candidate \| (\d+) \| (\d+) \| (\d+) \|", data)
    new, shared, fixed, added = one(
        r"New failures: (\d+)\*\* . (\d+) failing on both . (\d+) now passing . Added passes: (\d+)", data)
    missing, skips, excluded = one(r"(\d+) missing IDs . (\d+) new skips . (\d+) desktop exclusions", data)
    if int(after[1]) != int(new) + int(shared):
        raise ValueError("Inconsistent failure counts")
    delta = int(after[0]) - int(before[0])
    short = f"{after[0]} passed ({delta:+d}) · "
    short += f"{shared} existing failures" if int(shared) else "0 failed"
    if int(new):
        short = f"{after[0]} passed · {new} new failures · {shared} existing"
    details = (f"{before[0]} passed on the base. {added} new tests passed. "
               f"{after[2]} skipped or expected failures. {excluded} desktop checks excluded.")
    if int(fixed):
        details += f" {fixed} previously failing tests passed."
    if int(missing) or int(skips):
        short = f"{new} new failures, {missing} missing IDs, {skips} new skips"
    return short, details, any(map(int, (new, missing, skips)))


def collect(run_id, head):
    run = api(f"{REPO}/actions/runs/{run_id}")
    if (run["head_repository"]["full_name"] != FORK or run["head_branch"] != "main"
            or run["workflow_id"] != 455408456 or run["event"] not in ("schedule", "workflow_dispatch")):
        raise ValueError("Expected the fork's main-branch PR comparison workflow")
    jobs = list(pages(f"{REPO}/actions/runs/{run_id}/jobs?filter=latest", "jobs"))
    rows, base, verdict = [], None, PASSED
    for platform in PLATFORMS:
        selected = [j for j in jobs if j["name"] == f"PR 350 / {platform}"]
        if len(selected) != 1:
            raise ValueError("Expected one job per platform for PR 350")
        job = selected[0]
        if job["status"] != "completed":
            raise ValueError("Job not finished")
        link = f"{WEB}/actions/runs/{run_id}/job/{int(job['id'])}"
        if job["conclusion"] != "success":
            verdict = REVIEW
        data = job_logs(job["id"])
        if one(r"HEAD_SHA: ([0-9a-f]{40})", data) != head:
            return PENDING, None, []
        target = one(r"BASE: ([0-9a-f]{40})", data)
        if base and target != base:
            raise ValueError("Mixed baselines")
        base = target
        short, details, alert = comparison(data)
        if alert:
            verdict = REVIEW
        rows.append((platform, short, details, link))
    # Safety and both advisory steps run in the Linux job.
    safety = re.findall(r"\| [^|\r\n]+ \| (passed|failed|missing|skipped) \|", data)
    if len(safety) != 9:
        raise ValueError("Incomplete safety results")
    if safety.count("passed") != 9:
        verdict = REVIEW
    rows.append(("Safety and privacy", f"{safety.count('passed')} of 9 passed", "Linux, simulated inputs", link))
    for name, step in (("Ruff lint", "Lint"), ("mypy types", "Types")):
        # An absent step must never be mistaken for zero new findings.
        section = data.partition(f"## {step} on linux")[2].split("## ", 1)[0]
        count = one(r"Advisory only\. \*\*(\d+) new findings", section)
        rows.append((name, f"{count} new findings", "Advisory", link))
    return verdict, base, rows


def render(head, verdict, base, rows):
    subtitle = f"Commit {head[:8]}" + (f"   /   Base {base[:8]}" if base else "")
    markdown = [f"# PR 350 · {verdict}", "", f"Tested revision [{head[:8]}]({WEB}/commit/{head})."]
    if base:
        markdown += [f"Baseline [{base[:8]}]({WEB}/commit/{base}).", ""]
    if not rows:
        markdown = [f"# PR 350 · {verdict}", "", f"Revision [{head[:8]}]({WEB}/commit/{head}).",
                    "", f"[Open the fork checks]({WEB}/actions/workflows/fork-pr-checks.yml)"]
    if rows:
        markdown += ["| Job log | Result | Details |", "| --- | --- | --- |"]
    for name, result, details, link in rows:
        markdown.append(f"| [{name}]({link}) | {result} | {details} |")
    markdown += ["", "These Python checks run on the contributor fork and cover only the revision shown.",
                 "Existing failures have the same test IDs on both revisions."]
    height = 76 + 34 * len(rows)
    accent = {PASSED: "#146c48", REVIEW: "#a63726", PENDING: "#835604"}[verdict]
    svg = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="680" height="{height}" viewBox="0 0 680 {height}" role="img">',
        f'<title>PR 350 · {subtitle} · {verdict}</title>',
        f'<rect width="680" height="{height}" rx="10" fill="#f3f6f9"/>',
        '<g font-family="Arial, Helvetica, sans-serif" font-size="15" fill="#1f3145">',
        f'<circle cx="21" cy="24" r="5" fill="{accent}"/>',
        f'<text x="36" y="30" font-size="18" font-weight="bold" fill="{accent}">{verdict}</text>',
        f'<text x="18" y="55" fill="#46596e" font-size="14">{subtitle}</text>',
    ]
    for i, (name, result, _, _) in enumerate(rows):
        y = 68 + i * 34
        svg += [
            f'<path d="M18 {y}h644" stroke="#d4dde7"/>',
            f'<text x="18" y="{y+23}" font-weight="bold">{html.escape(name)}</text>',
            f'<text x="218" y="{y+23}">{html.escape(result)}</text>',
        ]
    return {"README.md": "\n".join(markdown) + "\n", "checks.svg": "\n".join(svg + ["</g></svg>"]) + "\n"}


def publish(files):
    # One atomic fast-forward on a dedicated report branch. No PR write access.
    ref = f"heads/{REPORT}"
    refs = api(f"{REPO}/git/matching-refs/{ref}")
    previous = next((r["object"]["sha"] for r in refs if r["ref"] == "refs/" + ref), None)
    tree = api(f"{REPO}/git/trees", {"tree": [
        {"path": name, "mode": "100644", "type": "blob", "content": content}
        for name, content in files.items()
    ]})["sha"]
    if previous:
        old = api(f"{REPO}/git/commits/{previous}")
        if old["tree"]["sha"] == tree:
            print("PR 350 report already up to date")
            return
        if old["message"] != "Refresh PR 350 fork results":
            raise ValueError("Unexpected commit on the report branch")
    commit = api(f"{REPO}/git/commits", {
        "message": "Refresh PR 350 fork results", "tree": tree, "parents": [previous] if previous else [],
    })["sha"]
    if previous:
        subprocess.run(["gh", "api", "--method", "PATCH", f"{REPO}/git/refs/{ref}", "--input", "-"],
                       input=json.dumps({"sha": commit, "force": False}).encode(), check=True)
    else:
        api(f"{REPO}/git/refs", {"ref": f"refs/{ref}", "sha": commit})
    print(f"PR 350 report published at {commit}")


if __name__ == "__main__":
    if os.environ["GITHUB_REPOSITORY"] != FORK or os.environ["GITHUB_REF"] != "refs/heads/main":
        raise SystemExit("Fork main only")
    revision = current_head()
    try:
        evidence = (PENDING, None, []) if sys.argv[1] == "pending" else collect(int(sys.argv[1]), revision)
    except (ValueError, subprocess.CalledProcessError, KeyError, IndexError):
        publish(render(revision, REVIEW, None, []))
        raise
    latest = current_head()
    if latest != revision:
        evidence = PENDING, None, []
    publish(render(latest, *evidence))
