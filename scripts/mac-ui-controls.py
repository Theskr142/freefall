"""Fork comparison on one machine. Never change the source or relax assertions."""
import os
from pathlib import Path
import subprocess
import sys

runner = Path(os.environ["RUNNER_TEMP"])
roots = {"upstream": runner / "upstream", "combined": Path.cwd()}
normal = ["make", "ci-swift"]
serial = ["app/scripts/test.sh", "--no-parallel"]
controls = ["app/scripts/test.sh", "--filter", "clickRunsWhileTheCompanionIsStillFlying|installReportsProgressAndHandsBackTheReadyModel"]
focus = controls[:-1] + [controls[-1] + "|HistoryGroupingTests|HistoryWriterTests|PopoverTasksTests|VoiceRateEditTests|SystemSpeechRateTests"]
failures = []
rows = []

def trial(name, label, command, count):
    log = runner / f"{name}-{label}.log"
    print("::group::" + name + " " + label, flush=True)
    with log.open("w") as f:
        status = subprocess.call(command, cwd=roots[name], stdout=f, stderr=subprocess.STDOUT)
    lines = log.read_text(errors="replace").splitlines()
    summaries = [s for s in lines if "Test run with" in s]
    summary = summaries[-1] if summaries else f"no test count, exit {status}"
    passed = status == 0 and f"Test run with {count} tests" in summary and "passed" in summary
    timings = [s[s.index("flight dispatch:"):][:100] for s in lines if "flight dispatch:" in s]
    print("\n".join(lines[-20:]))
    print("::endgroup::")
    print("::notice::" + name + " " + label + " " + summary + " " + " ".join(timings[:1]), flush=True)
    issues = list(dict.fromkeys(s[:350] for s in lines if "recorded an issue" in s or "Target device architecture is nil" in s or ": error:" in s or s.startswith("error:")))
    if not passed:
        failures.append((name,label))
        for line in issues[:4]:
            print("::error::" + name + " " + label + " " + line.replace("%", "%25"), flush=True)
    rows.append((name, label, summary, timings[:1], issues[:6]))

def full(name,label,cmd=normal):
    trial(name, label, cmd, 417 if name=="upstream" else 431)

for i in range(3):
    order = ("upstream","combined") if i%2 == 0 else ("combined","upstream")
    for name in order:
        full(name, "gate-" + str(i+1))
for name in ("combined","upstream"):
    full(name, "serial", serial)
    trial(name, "two-controls", controls, 2)
trial("combined","new-tests-plus-controls",focus,16)
with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf8") as out:
    print("### Same machine, unmodified tests and normal timeouts\n", file=out)
    for name, label, summary, timings, issues in rows:
        print("- **" + name + " " + label + "** " + summary, file=out)
        for s in timings + issues:
            print("  - " + s, file=out)
print("::notice::" + str(len(rows)) + " comparisons, " + str(len(failures)) + " failing runs " + str(failures))
sys.exit(bool(failures))
