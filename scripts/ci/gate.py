#!/usr/bin/env python3
"""Small checks of the CI gate (make ci) that no off-the-shelf tool does. Stdlib only.

    python3 scripts/ci/gate.py pins [--out FILE]   every Python dependency is pinned exactly;
                                                   writes them (markers dropped) for pip-audit
    python3 scripts/ci/gate.py leaks               no machine paths or personal emails in tracked text files
    python3 scripts/ci/gate.py conflicts           no merge conflict markers in any tracked text file
    python3 scripts/ci/gate.py workflows           workflow policy: no pull_request_target, actions
                                                   pinned by commit, read-only token by default,
                                                   a timeout on every job, no continue-on-error

Exit code 0 when the check passes, 1 with one line per problem otherwise.
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent


# ---------------------------------------------------------------- pins
PIN = re.compile(r"^([A-Za-z0-9][A-Za-z0-9._-]*)(\[[^\]]*\])?==([A-Za-z0-9.+!-]+)$")


def pins(out: Path | None) -> list[str]:
    """Every requirement in pyproject.toml (runtime, build and every extra) must be `name==version`."""
    data = tomllib.loads((ROOT / "pyproject.toml").read_text())
    reqs = list(data["project"].get("dependencies", []))
    for extra in data["project"].get("optional-dependencies", {}).values():
        reqs += extra
    reqs += data.get("build-system", {}).get("requires", [])
    problems, lines = [], []
    for req in reqs:
        spec = req.split(";", 1)[0].strip()
        m = PIN.match(spec.replace(" ", ""))
        if not m:
            problems.append(f"pyproject.toml: not pinned to an exact version: {req}")
            continue
        line = f"{m.group(1)}=={m.group(3)}"
        if line not in lines:
            lines.append(line)
    if out and not problems:
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text("".join(line + "\n" for line in sorted(lines, key=str.lower)))
    return problems


# ---------------------------------------------------------------- leaks
# A home folder of a real machine, and an email that is not a placeholder or
# a GitHub noreply address. The same rules the public tree is exported under.
MACHINE_PATH = re.compile(
    r"/Users/(?!Shared\b)[A-Za-z0-9._-]+|/home/[a-z][a-z0-9._-]+|[A-Z]:\\{1,2}Users\\{1,2}(?!runneradmin\b)\w+"
)
EMAIL = re.compile(r"[\w.+-]+@[\w-]+\.[A-Za-z][\w.-]*")
EMAIL_OK = re.compile(r"@(example\.(com|org|net)|users\.noreply\.github\.com)$")
SKIP_DIRS = ("docs/",)  # the website: generated from a template the export already scanned


def tracked_text_files(skip: tuple[str, ...] = SKIP_DIRS) -> list[Path]:
    res = subprocess.run(["git", "ls-files", "-z"], cwd=ROOT, check=True, capture_output=True)
    files = []
    for rel in res.stdout.decode().split("\0"):
        if not rel or (skip and rel.startswith(skip)):
            continue
        p = ROOT / rel
        if p.is_file() and not p.is_symlink():
            files.append(p)
    return files


def leaks() -> list[str]:
    problems = []
    for p in tracked_text_files():
        try:
            text = p.read_bytes().decode("utf-8")
        except UnicodeDecodeError:
            continue  # binary
        rel = p.relative_to(ROOT)
        for i, line in enumerate(text.splitlines(), start=1):
            if MACHINE_PATH.search(line):
                problems.append(f"{rel}:{i}: machine path: {line.strip()[:160]}")
            for m in EMAIL.finditer(line):
                if not EMAIL_OK.search(m.group(0)):
                    problems.append(f"{rel}:{i}: email: {line.strip()[:160]}")
    return problems


# ---------------------------------------------------------------- conflicts
# The lines git writes around a conflict: `<<<<<<< ours`, `||||||| base`
# (diff3) and `>>>>>>> theirs`, at the start of a line. A bare `=======` is
# not flagged on its own: Markdown and reStructuredText underline headings
# with it, and it never appears without the other two.
CONFLICT_MARKER = re.compile(r"^(<{7}|\|{7}|>{7})(?: |$)")


def conflict_problems(text: str, rel: str) -> list[str]:
    return [
        f"{rel}:{i}: merge conflict marker: {line.strip()[:80]}"
        for i, line in enumerate(text.splitlines(), start=1)
        if CONFLICT_MARKER.match(line)
    ]


def conflicts() -> list[str]:
    """Every tracked text file, the website under docs/ included."""
    problems = []
    for p in tracked_text_files(skip=()):
        try:
            text = p.read_bytes().decode("utf-8")
        except UnicodeDecodeError:
            continue  # binary
        problems += conflict_problems(text, str(p.relative_to(ROOT)))
    return problems


# ---------------------------------------------------------------- workflows
USES = re.compile(r"^\s*(?:-\s+)?uses:\s*['\"]?([^'\"\s#]+)")
PINNED = re.compile(r"^[\w.-]+/[\w./-]+@[0-9a-f]{40}$")
TOP_KEY = re.compile(r"^([A-Za-z_][\w-]*):")
JOB_KEY = re.compile(r"^  ([A-Za-z_][\w-]*)\s*:(?:\s*(?:#.*)?)$")
READ_ONLY = re.compile(r"^permissions:\s*(\{\s*\}|read-all)?\s*$")


# The fork's longest matrix leg takes 45 minutes. Only admit these two
# additional forms when their bounds are visible without evaluating YAML.
MAX_FORK_TIMEOUT = 45
MATRIX_TIMEOUT = re.compile(
    r"    timeout-minutes:\s*\$\{\{\s*matrix\.platform\s*==\s*'Windows'\s*&&\s*([1-9][0-9]?)\s*\|\|\s*([1-9][0-9]?)\s*\}\}\s*"
)
LOCAL_CALL = re.compile(r"    uses:\s*\./\.github/workflows/([A-Za-z0-9_-]+\.ya?ml)\s*")


def local_job_timeouts(path: Path) -> bool:
    """Only direct, local calls to jobs with explicit literal timeouts."""
    if path.is_symlink() or not path.is_file():
        return False
    lines = [s for s in path.read_text(encoding="utf-8").splitlines() if s.strip() and not s.lstrip().startswith("#")]
    if "  workflow_call:" not in lines or lines.count("jobs:") != 1:
        return False
    # Require the same plain job layout as the gate. Reject unfamiliar
    # headers instead of silently missing an unbounded second job.
    jobs: dict[str, list[str]] = {}
    job = ""
    for line in lines[lines.index("jobs:") + 1 :]:
        if TOP_KEY.match(line):
            break
        header = JOB_KEY.fullmatch(line)
        if header:
            job = header.group(1)
            if job in jobs:
                return False
            jobs[job] = []
        elif not job or not line.startswith("    ") or re.match(r"^    uses\s*:", line):
            return False
        elif line.startswith("    timeout-minutes:"):
            jobs[job].append(line)
    for timeouts in jobs.values():
        if len(timeouts) != 1:
            return False
        literal = re.fullmatch(r"    timeout-minutes:\s*([1-9][0-9]?)(?:\s+#.*)?\s*", timeouts[0])
        if not literal or int(literal[1]) > MAX_FORK_TIMEOUT:
            return False
    return bool(jobs)


def has_timeout(path: Path, body: list[str]) -> bool:
    calls = [line for line in body if re.match(r"^    uses\s*:", line)]
    timeouts = [line for line in body if line.startswith("    timeout-minutes:")]
    if calls:
        call = LOCAL_CALL.fullmatch(calls[0])
        return len(calls) == 1 and not timeouts and call is not None and local_job_timeouts(path.with_name(call[1]))
    if len(timeouts) != 1:
        return False
    if re.fullmatch(r"    timeout-minutes:\s*[0-9]+(?:\s+#.*)?\s*", timeouts[0]):
        return True
    choice = MATRIX_TIMEOUT.fullmatch(timeouts[0])
    return choice is not None and max(int(choice[1]), int(choice[2])) <= MAX_FORK_TIMEOUT


def workflow_problems(path: Path) -> list[str]:
    rel = path.relative_to(ROOT)
    lines = path.read_text().splitlines()
    problems = []
    top_perms: list[str] | None = None
    jobs: dict[str, list[str]] = {}
    section, job = None, None
    for i, line in enumerate(lines, start=1):
        if line.strip().startswith("#") or not line.strip():
            continue
        if "pull_request_target" in line:
            problems.append(f"{rel}:{i}: pull_request_target is not allowed")
        if re.match(r"^\s*continue-on-error:", line):
            problems.append(f"{rel}:{i}: continue-on-error is not allowed (skip the one test instead)")
        m = USES.match(line)
        if m and not m.group(1).startswith("./") and not PINNED.match(m.group(1)):
            problems.append(f"{rel}:{i}: action not pinned by full commit SHA: {m.group(1)}")
        top = TOP_KEY.match(line)
        if top:
            section, job = top.group(1), None
            if section == "permissions":
                top_perms = [line]
            continue
        if section == "permissions" and top_perms is not None:
            top_perms.append(line)
        if section == "jobs":
            jm = JOB_KEY.match(line)
            if jm:
                job = jm.group(1)
                jobs[job] = []
            elif job:
                jobs[job].append(line)
    if top_perms is None:
        problems.append(f"{rel}: no top-level permissions (want contents: read or {{}})")
    else:
        head = top_perms[0]
        body = [l.strip() for l in top_perms[1:]]
        if not (READ_ONLY.match(head) and (body == [] or all(re.fullmatch(r"[\w-]+:\s*(read|none)", b) for b in body))):
            problems.append(f"{rel}: top-level permissions must be read-only: {' '.join([head.strip(), *body])}")
    for name, body in jobs.items():
        if not has_timeout(path, body):
            problems.append(f"{rel}: job {name} has no timeout-minutes")
    return problems


def workflows() -> list[str]:
    files = sorted((ROOT / ".github" / "workflows").glob("*.y*ml"))
    if not files:
        return ["no workflows found in .github/workflows"]
    problems = []
    for f in files:
        problems += workflow_problems(f)
    return problems


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("pins")
    p.add_argument("--out", type=Path)
    sub.add_parser("leaks")
    sub.add_parser("conflicts")
    sub.add_parser("workflows")
    args = ap.parse_args(argv)
    if args.cmd == "pins":
        problems = pins(args.out)
    elif args.cmd == "leaks":
        problems = leaks()
    elif args.cmd == "conflicts":
        problems = conflicts()
    else:
        problems = workflows()
    for line in problems:
        print(line)
    print(f"{args.cmd}: " + ("ok" if not problems else f"{len(problems)} problem(s)"))
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
