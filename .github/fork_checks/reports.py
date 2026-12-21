"""Refresh commit-specific PR panels in one fast-forward on the fork."""

import base64
import html
import json
import os
import re
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from functools import lru_cache
from hashlib import sha256
from typing import NamedTuple

from queue_prs import FORK, UPSTREAM, api, append, context, ours, pages, sha

REPO = f"repos/{FORK}"
WEB = f"https://github.com/{FORK}"
REPORT = "pr-results"
MESSAGE = "Refresh Freefall PR reports"
PLATFORMS = ("Windows", "Linux")
PENDING = "Awaiting checks"
REVIEW = "Review needed"
PASSED = "No new test failures"


def open_heads():
    return {
        int(pr["number"]): sha(pr["head"]["sha"])
        for pr in pages(f"repos/{UPSTREAM}/pulls?state=open&sort=created&direction=desc")
        if ours(pr)
    }


def previous_run(number, head):
    """Use only matching commit statuses from the fork's own Actions bot."""
    for item in pages(f"{REPO}/commits/{head}/statuses"):
        if (
            item["context"] != context(number)
            or item["state"] not in ("success", "failure")
            or (item.get("creator") or {}).get("login") != "github-actions[bot]"
        ):
            continue
        match = re.fullmatch(re.escape(WEB) + r"/actions/runs/([0-9]+)", item.get("target_url") or "")
        if match:
            return int(match[1])
    return None


def job_logs(job_id):
    # Parse only fixed identifiers and numeric fields. Never render raw job text.
    cmd = ["gh", "api", f"{REPO}/actions/jobs/{int(job_id)}/logs"]
    result = subprocess.run(cmd, capture_output=True, check=False)
    if result.returncode and b"--allow-escape-sequences" in result.stderr:
        result = subprocess.run([*cmd, "--allow-escape-sequences"], capture_output=True, check=False)
    result.check_returncode()
    return result.stdout.decode("utf-8", errors="replace")


def one(pattern, data):
    matches = re.findall(pattern, data)
    if len(matches) != 1:
        raise ValueError("Missing or ambiguous job evidence")
    return matches[0]


class Evidence(NamedTuple):
    passed: set[str]
    conditional: set[str]


def paired_evidence(data, platform, added, conditional):
    """Read only typed, counted hashes from the two jobs for this revision."""
    operating_system = one(r"## Tests on (\w+)", data)
    if operating_system != {"Windows": "win32", "Linux": "linux"}[platform]:
        raise ValueError("Unexpected runner platform")
    entries = re.findall(r"(?m)^(?:[0-9T:.\-]+Z )?FFPAIR1 (passed|conditional) ([0-9a-f]{64})\r?$", data)
    passed = {key for state, key in entries if state == "passed"}
    pending = {key for state, key in entries if state == "conditional"}
    if (
        len(entries) != data.count("FFPAIR1 ")
        or len(entries) != added + conditional
        or len(passed) != added
        or len(pending) != conditional
        or passed & pending
    ):
        raise ValueError("Incomplete or ambiguous test identities")
    return Evidence(passed, pending)


def comparison(data, platform):
    before = one(r"\| Base \| (\d+) \| (\d+) \| (\d+) \|", data)
    after = one(r"\| Candidate \| (\d+) \| (\d+) \| (\d+) \|", data)
    # Pilots from ea9ef665 also count known flaky failures: shown, never counted as new.
    new, shared, fixed, added, flaky = one(
        r"New failures: (\d+)\*\* . (\d+) failing on both . (\d+) now passing . Added passes: (\d+)"
        r"(?: . (\d+) known flaky failures)?",
        data,
    )
    flaky = int(flaky or 0)
    missing, skips, conditional, excluded = one(
        r"(\d+) missing IDs . (\d+) (?:new skips|blocking skips . (\d+) conditional additions) . "
        r"(\d+) desktop exclusions",
        data,
    )
    evidence = None
    if conditional != "":
        if int(added) > int(after[0]) or int(skips) + int(conditional) > int(after[2]):
            raise ValueError("Inconsistent test counts")
        evidence = paired_evidence(data, platform, int(added), int(conditional))
    elif "FFPAIR1 " in data:
        raise ValueError("Unexpected pairing data in a legacy report")
    if int(after[1]) != int(new) + int(shared) + flaky:
        raise ValueError("Inconsistent failure counts")
    delta = int(after[0]) - int(before[0])
    short = f"{after[0]} passed" + (f" ({delta:+d})" if delta else "") + " · "
    short += f"{shared} existing failures" if int(shared) else ("" if flaky else "0 failed")
    if int(new):
        short = f"{after[0]} passed · {new} new failures · {shared} existing"
    added_label = "new test" if added == "1" else "new tests"
    details = (
        f"{before[0]} passed on the base. {added} {added_label} passed. "
        f"{after[2]} skipped or expected failures. {excluded} desktop checks excluded."
    )
    if int(fixed):
        details += f" {fixed} previously failing tests passed."
    if flaky:
        short += ("" if short.endswith(" · ") else " · ") + f"{flaky} known flaky"
        details += f" {flaky} new failures of known flaky tests, shown in the run summary and not counted."
    if int(missing) or int(skips):
        label = "blocking skips" if evidence is not None else "new skips"
        short = f"{new} new failures · {missing} missing IDs · {skips} {label}"
        details += (
            f" {after[0]} passed. {shared} failures were already present. Check for renamed or platform-specific tests."
        )
    return short, details, any(map(int, (new, missing, skips))), evidence


@lru_cache(maxsize=128)
def jobs_for(run_id):
    run = api(f"{REPO}/actions/runs/{run_id}")
    if (
        run["head_repository"]["full_name"] != FORK
        or run["head_branch"] != "main"
        or run["workflow_id"] != 455408456
        or run["event"] not in ("schedule", "workflow_dispatch")
    ):
        raise ValueError("Expected the fork's main-branch PR comparison workflow")
    return list(pages(f"{REPO}/actions/runs/{run_id}/jobs?filter=latest", "jobs"))


def collect(number, run_id, head, expected_base=None, *, require_paired=False):
    jobs = jobs_for(run_id)
    rows, base, verdict = [], None, PASSED
    proofs = {}
    for platform in PLATFORMS:
        selected = [j for j in jobs if j["name"] == f"PR {number} / {platform}"]
        if len(selected) != 1:
            raise ValueError("Expected one job per platform and PR")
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
        if (base and target != base) or (expected_base and target != expected_base):
            raise ValueError("Mixed baselines")
        base = target
        short, details, alert, proof = comparison(data, platform)
        if proof is not None:
            proofs[platform] = proof
            if proof.passed:
                # Verify the exact added cases against an offline run without
                # exposing test names, parameters or individual IDs in the panel.
                digest = sha256("\n".join(sorted(proof.passed)).encode("ascii")).hexdigest()
                details += f" <!-- added-passes-sha256 {digest} -->"
        if alert:
            verdict = REVIEW
        rows.append((platform, short, details, link))
    # Historical runs keep their original verdict. New runs must supply both
    # platforms, even when neither has a conditional addition.
    if require_paired or proofs:
        if set(proofs) != set(PLATFORMS):
            raise ValueError("Missing paired comparison")
        for i, (platform, short, details, url) in enumerate(rows):
            other = "Windows" if platform == "Linux" else "Linux"
            pending = proofs[platform].conditional
            if not pending:
                continue
            unverified = pending - proofs[other].passed
            if unverified:
                verdict = REVIEW
                label = f"{len(unverified)} unverified"
                missing = "conditional skip lacks" if len(unverified) == 1 else "conditional skips lack"
                details += f" {len(unverified)} {missing} a matching pass on {other}."
            else:
                label = f"{len(pending)} OS-specific"
                cases = "case" if len(pending) == 1 else "cases"
                details += f" {len(pending)} new {cases} skipped here and passed on {other}."
            if unverified:
                # A blocker always shows. The known flaky count gives way; the details keep it.
                short = re.sub(r"(?: · )?\d+ known flaky$", "", short) + f" · {label}"
            elif len(short) + len(label) <= 57:
                # Keep the fixed-width panel readable when a row already lists blockers.
                short += f" · {label}"
            rows[i] = (platform, short, details, url)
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


def render(number, head, verdict, base, rows, run_id=None):
    subtitle = f"PR {number}   /   Commit {head[:8]}" + (f"   /   Base {base[:8]}" if base else "")
    title = f"[PR {number}](https://github.com/{UPSTREAM}/pull/{number})"
    markdown = [f"# {title} · {verdict}", "", f"Revision [{head[:8]}]({WEB}/commit/{head})."]
    if base:
        markdown += [f"Baseline [{base[:8]}]({WEB}/commit/{base}).", ""]
    if not rows:
        url = f"{WEB}/actions/runs/{run_id}" if run_id else f"{WEB}/actions/workflows/fork-pr-checks.yml"
        markdown += ["", f"[Open the fork checks]({url})"]
    if rows:
        markdown += ["| Job log | Result | Details |", "| --- | --- | --- |"]
    for name, result, details, link in rows:
        markdown.append(f"| [{name}]({link}) | {result} | {details} |")
    markdown += [
        "",
        "These Python checks run on the contributor fork and cover only the revision shown.",
        "Existing failures have the same test IDs on both revisions.",
    ]
    height = 76 + 34 * len(rows)
    accent = {PASSED: "#146c48", REVIEW: "#a63726", PENDING: "#835604"}[verdict]
    svg = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="680" height="{height}" viewBox="0 0 680 {height}" role="img">',
        f"<title>{subtitle} · {verdict}</title>",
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
            f'<text x="18" y="{y + 23}" font-weight="bold">{html.escape(name)}</text>',
            f'<text x="218" y="{y + 23}">{html.escape(result)}</text>',
        ]
    return {"README.md": "\n".join(markdown) + "\n", "checks.svg": "\n".join(svg + ["</g></svg>"]) + "\n"}


def snapshot():
    ref = f"refs/heads/{REPORT}"
    refs = api(f"{REPO}/git/matching-refs/heads/{REPORT}")
    previous = next((sha(r["object"]["sha"]) for r in refs if r["ref"] == ref), None)
    if not previous:
        return None, None, {}
    old = api(f"{REPO}/git/commits/{previous}")
    if old["message"] != MESSAGE:
        raise ValueError("Unexpected commit on the report branch")
    content = api(f"{REPO}/contents/reports.json?ref={previous}")
    return previous, sha(old["tree"]["sha"]), json.loads(base64.b64decode(content["content"]))


def only_new_panels(previous_tree, current_tree, files):
    """A PR can gain a placeholder while the Actions job is collecting results."""

    def roots(tree):
        listing = api(f"{REPO}/git/trees/{sha(tree)}")
        if listing["truncated"]:
            raise ValueError("Incomplete report tree")
        return {item["path"]: (item["type"], item["mode"], sha(item["sha"])) for item in listing["tree"]}

    before, after = roots(previous_tree), roots(current_tree)
    added = after.keys() - before.keys()
    return (
        bool(added)
        and before.items() <= after.items()
        and added.isdisjoint(path.split("/", 1)[0] for path in files)
        and all(re.fullmatch(r"[1-9][0-9]*", name) and after[name][0] == "tree" for name in added)
    )


def publish(files, previous, base_tree, *, retries=2):
    # Preserve every unmodified report, including historical links from closed PRs.
    payload = {
        "tree": [
            {"path": name, "mode": "100644", "type": "blob", "content": content}
            for name, content in sorted(files.items())
        ]
    }
    if base_tree:
        payload["base_tree"] = base_tree
    tree = sha(api(f"{REPO}/git/trees", payload)["sha"])
    if tree == base_tree:
        print("Reports already up to date")
        return
    commit = sha(
        api(
            f"{REPO}/git/commits",
            {
                "message": MESSAGE,
                "tree": tree,
                "parents": [previous] if previous else [],
            },
        )["sha"]
    )
    if previous:
        try:
            subprocess.run(
                ["gh", "api", "--method", "PATCH", f"{REPO}/git/refs/heads/{REPORT}", "--input", "-"],
                input=json.dumps({"sha": commit, "force": False}).encode(),
                check=True,
            )
        except subprocess.CalledProcessError:
            if not retries:
                raise
            latest, tree, _ = snapshot()
            if latest == commit:
                print(f"Confirmed reports published at {commit}")
                return
            if not latest or latest == previous or not only_new_panels(base_tree, tree, files):
                raise
            # Rebuild on the new parent so the unrelated folders survive. Never force the ref.
            print("Retrying publication after another PR received its first panel")
            return publish(files, latest, tree, retries=retries - 1)
    else:
        api(f"{REPO}/git/refs", {"ref": f"refs/heads/{REPORT}", "sha": commit})
    print(f"Reports published at {commit}")


def index(heads, manifest):
    lines = [
        "# Freefall fork checks",
        "",
        "Each report covers the commit shown and links to its job logs.",
        "",
        "| Pull request | Commit | Python comparison |",
        "|---|---|---|",
    ]
    for number in sorted(heads, reverse=True):
        row = manifest.get(str(number))
        if row and row["head"] == heads[number]:
            lines.append(
                f"| [#{number}](https://github.com/{UPSTREAM}/pull/{number}) "
                f"| {row['head'][:8]} | [{row['verdict']}](./{number}/README.md) |"
            )
    return "\n".join(lines) + "\n"


def refresh(source, selected):
    """Use current open heads, even if a candidate moved while its jobs were running."""
    heads = open_heads()
    batch = {int(row["number"]): row for row in selected}
    final = source.isdecimal()
    targets = sorted(heads if source == "sync" else heads.keys() & batch.keys())

    def result(number):
        head = heads[number]
        run = None
        expected_base = None
        if source == "sync" or (
            source == "pending" and batch[number].get("restore") and sha(batch[number]["head"]) == head
        ):
            run = previous_run(number, head)
        elif source != "pending" and sha(batch[number]["head"]) == head:
            run = int(source)
            expected_base = sha(batch[number]["base"])
        if not run:
            return number, None, (PENDING, None, []), False
        try:
            if final:
                evidence = collect(number, run, head, expected_base, require_paired=True)
            else:
                evidence = collect(number, run, head, expected_base)
            return number, run, evidence, False
        except (ValueError, subprocess.CalledProcessError, KeyError, IndexError, TypeError):
            # An incomplete job is never green. Don't discard other PRs' valid results.
            print(f"Could not verify PR {number} in run {run}")
            return number, run, (REVIEW, None, []), True

    files = {}
    errors = []
    decisions = {}
    with ThreadPoolExecutor(max_workers=3) as pool:
        results = list(pool.map(result, targets))
    # Log collection can take minutes. Read the branch just before rendering.
    previous, tree, manifest = snapshot()
    latest = open_heads()
    if final:
        # Closed PRs and moved heads must never inherit another revision's result.
        decisions = {str(n): "superseded" for n in batch if latest.get(n) != batch[n]["head"]}
    for number, run, evidence, error in results:
        if number not in latest:
            continue
        head = latest[number]
        if head != heads[number]:
            evidence, run, error = (PENDING, None, []), None, False
        if error:
            errors.append(number)
        verdict, base, rows = evidence
        if final and head == batch[number]["head"]:
            if verdict == PASSED and base == batch[number]["base"] and run == int(source):
                decisions[str(number)] = "passed"
            elif verdict == REVIEW:
                decisions[str(number)] = "review"
        manifest[str(number)] = {"head": head, "base": base, "verdict": verdict, "run": run}
        for filename, body in render(number, head, verdict, base, rows, run).items():
            files[f"{number}/{filename}"] = body
    if files:
        files["reports.json"] = json.dumps(manifest, indent=2, sort_keys=True) + "\n"
        files["README.md"] = index(latest, manifest)
        publish(files, previous, tree)
    print(f"Refreshed {len(results)} fork reports")
    if errors and not final:
        raise RuntimeError(f"Review missing evidence on PRs {errors}")
    return decisions


if __name__ == "__main__":
    if os.environ["GITHUB_REPOSITORY"] != FORK or os.environ["GITHUB_REF"] != "refs/heads/main":
        raise SystemExit("Fork main only")
    verified = refresh(sys.argv[1], json.loads(os.environ.get("ROWS") or "[]"))
    if sys.argv[1].isdecimal():
        # The status job receives only fixed decisions keyed by numeric PR IDs.
        append("GITHUB_OUTPUT", "decisions=" + json.dumps(verified, separators=(",", ":")))
