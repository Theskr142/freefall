"""Compare the timing control with and without synthesizer setup on the UI actor."""
import os
from pathlib import Path
import re
import subprocess
import sys

runner = Path(os.environ["RUNNER_TEMP"])
file = "app/Tests/FreefallClientTests/SystemSpeechRateTests.swift"
original = "d6b9a6e3fafffccd91b4d35e3fd21d89f7386f24"
tester = ["app/scripts/test.sh"]
test = "clickRunsWhileTheCompanionIsStillFlying"
voices = test + "|SystemSpeechRateTests"
all_new = voices + "|HistoryGroupingTests|HistoryWriterTests|PopoverTasksTests|VoiceRateEditTests"
count = 0
failures = []

def run(cmd):
    global count
    count += 1
    log = runner / f"replay-{count}.log"
    with log.open("w") as out:
        status = subprocess.call(cmd, stdout=out, stderr=subprocess.STDOUT)
    lines = log.read_text(errors="replace").splitlines()
    match = re.search(r"flight dispatch: ready 0 ms, done (\d+) ms, lands (\d+) ms", "\n".join(lines))
    summary = next((s for s in reversed(lines) if "Test run with " in s), None)
    if summary is None:
        print("\n".join(lines[-20:]))
        for line in [s for s in lines if "error:" in s or "failed assertion" in s][:3]:
            print("::error::"+line[:360].replace("%","%25"))
        sys.exit(1)
    errors = list(dict.fromkeys(s[:330] for s in lines if "recorded an issue" in s))
    print(count, summary, match.groups() if match else None, errors[:3], flush=True)
    return status, summary, match, errors

def group(phase, name, repetitions, expected, cmd):
    times, kinds = [], []
    passed = 0
    for _ in range(repetitions):
        status, summary, match, errors = run(cmd)
        if match:
            times.append(int(match.group(1)))
        if status == 0 and re.search(rf"with {expected} tests?\b",summary) and "passed" in summary:
            passed += 1
        else:
            kinds += [s.split(" recorded an issue")[0] for s in errors[:2]] or [summary]
            failures.append((phase, name))
    line = f"{phase} {name} ({expected} tests) {passed}/{repetitions} passed, dry-run callback ms {times}"
    if kinds:
        line += " | " + ", ".join(dict.fromkeys(kinds))[:370]
    print("::notice::"+line,flush=True)
    with open(os.environ["GITHUB_STEP_SUMMARY"],"a") as report:
        print("- "+line,file=report)

def switch(rev):
    subprocess.run(["git", "restore", "--worktree", "--staged", "--source="+rev, "--", file],check=True)
    subprocess.run(["git", "diff", "--exit-code",rev,"--","app"],check=True)
    print("Testing",rev,flush=True)

switch(original)
group("original","full",1,431,["make","ci-swift"])
group("original","timing-only",4,1,tester+["--skip-build","--filter",test])
group("original","timing-plus-rate-tests",6,3,tester+["--skip-build","--filter",voices])
group("original","timing-plus-all-new",5,15,tester+["--skip-build","--filter",all_new])
switch("HEAD")
group("off-main","full",3,431,["make","ci-swift"])
group("off-main","timing-plus-rate-tests",6,3,tester+["--skip-build","--filter",voices])
group("off-main","timing-plus-all-new",5,15,tester+["--skip-build","--filter",all_new])
group("off-main","no-parallel",1,431,tester+["--skip-build","--no-parallel"])
print("Failures",failures,flush=True)
sys.exit(any(phase=="off-main" for phase,_ in failures))
