"""Make the synthetic measurements visible in this fork's public run summary."""
import os
import re
import sys
from pathlib import Path

log = Path(sys.argv[1])
lines = log.read_text(errors="replace").splitlines() if log.is_file() else []
times = [s.removeprefix("MAC_UI ") for s in lines if s.startswith("MAC_UI ")]
tests = [s for s in lines if "Test run with" in s or "Test run failed" in s]
markers = [": error:", "recorded an issue", "fatal error:", "Target device architecture is nil",
           "Assertion failed", "failed with", "signal code", "swift-runtime: failed"]
errors = [s[:340] for s in lines if any(m in s for m in markers)]
if not errors and not tests:
    errors = [s[:280] for s in lines if s.startswith(("error:", "make:", "make[", "Swift/", "libc++abi:"))]
    if not errors:
        errors = ["No test summary. See " + log.stem + " build log."]
if not times and not tests:
    print("::notice::" + log.stem + " " + str(sum(" passed after " in s for s in lines if "Test " in s)) + " test pass lines.")
for i in range(0, len(times), 5):
    print("::notice::" + " | ".join(times[i : i + 5]))
for result in tests[-1:]:
    print("::notice::" + log.stem + " " + result)
for line in list(dict.fromkeys(errors))[:3]:
    print("::error::" + log.stem + " " + line.replace("%", "%25"))
with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as summary:
    if times:
        print("### Optimized Swift measurements\n", file=summary)
        print("Median microseconds. Both sides use the same synthetic input. Handoff measures time on the caller. Flush includes the final atomic write.\n", file=summary)
        print("| Operation | Upstream | Candidate | Ratio | Notes |\n|---|---:|---:|---:|---|", file=summary)
        for line in times:
            m = re.fullmatch(r"(.+) ([0-9.]+) -> ([0-9.]+) us \(([0-9.]+x)\)(.*)", line)
            if m:
                print("| " + " | ".join(m.groups()) + " |", file=summary)
    print("\n### " + log.stem + " test results\n", file=summary)
    for line in (tests + list(dict.fromkeys(errors))[:6]):
        print("- " + line.replace(chr(96), "'"), file=summary)
