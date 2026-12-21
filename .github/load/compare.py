"""Run one test many times on several builds, idle and under load.

Idle runs have the whole machine. Under load, the test and the busy processes
share two CPUs below normal priority.

A clean result for the fix counts only when, on this runner and under load,
the control (a test known to fail there) and the base (the old behaviour) each
failed at least ENOUGH times. Exit codes: 0 the fix never failed and both did;
1 the fix failed; 2 this run proves nothing.

An outcome is "pass", "fail" (the test ran and failed), "slow" (over the time
limit) or "crash ..." (no test result). Only "fail" counts for the control and
the base. For the fix a crash is a failure too.

Everything comes from LOAD_* variables and is passed on as separate
arguments, never through a shell.
"""

import ctypes
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

RESULT = re.compile(r"^test result: \w+\. (\d+) passed; (\d+) failed;", re.MULTILINE)
BURN = "while True: pass"
# Of 20 busy runs. A bug seen once in 20 stays away from 20 more runs 36% of the
# time without any fix; seen three times, 4%.
ENOUGH = 3
CPUS = 0b11  # logical CPUs 0 and 1, for the test and the busy processes together
BELOW_NORMAL = 0x4000


class NoProof(Exception):
    """The run cannot say anything about the fix."""


def parse_build(text):
    name, sha, package, target, test = text.split("|")
    for value, shape in (
        (name, r"[a-z]+"),
        (sha, r"[0-9a-f]{40}"),
        (package, r"freefall-[a-z-]+"),
        (target, r"[a-z0-9_]+"),
        (test, r"[A-Za-z0-9_:]+"),
    ):
        if not re.fullmatch(shape, value):
            raise NoProof(f"not a usable value in {name!r}: {value!r}")
    return {"name": name, "sha": sha, "package": package, "target": target, "test": test}


def compile_test(build, work, toolchain):
    """The build's test program, from its own checkout and target folder."""
    tree = work / build["name"]
    subprocess.run(["git", "fetch", "--quiet", "--depth", "1", "origin", build["sha"]], check=True)
    subprocess.run(["git", "worktree", "add", "--quiet", "--detach", str(tree), build["sha"]], check=True)
    pick = ["--lib"] if build["target"] == "lib" else ["--test", build["target"]]
    cmd = ["rustup", "run", toolchain, "cargo", "test", "--locked", "--no-run", "--message-format", "json"]
    cmd += ["--manifest-path", str(tree / "clients" / "Cargo.toml"), "-p", build["package"], *pick]
    env = {**os.environ, "CARGO_TARGET_DIR": str(work / f"{build['name']}-target")}
    done = subprocess.run(cmd, env=env, stdout=subprocess.PIPE, text=True, encoding="utf-8", check=True)
    made = [json.loads(line) for line in done.stdout.splitlines() if line.startswith("{")]
    programs = [m["executable"] for m in made if m.get("profile", {}).get("test") and m.get("executable")]
    if len(programs) != 1:
        raise NoProof(f"{build['name']}: expected one test program, got {programs}")
    # Cargo starts tests in the package's folder.
    folder = next(m["manifest_path"] for m in made if m.get("executable") == programs[0])
    return [programs[0]], Path(folder).parent


def run_once(program, folder, test, seconds):
    """'pass', or how it failed, and the output. No test run is no result."""
    cmd = [*program, "--exact", test, "--test-threads=1"]
    try:
        done = subprocess.run(
            cmd,
            check=False,
            cwd=folder,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            timeout=seconds,
        )
    except subprocess.TimeoutExpired as e:
        return "slow", (e.stdout or b"").decode("utf-8", "replace")
    out = done.stdout.decode("utf-8", "replace")
    crash = f"crash {done.returncode & 0xFFFFFFFF:#x}"
    found = RESULT.search(out)
    if not found:
        return crash, out
    passed, failed = map(int, found.groups())
    if passed + failed != 1:
        raise NoProof(f"{passed + failed} tests ran for {test}, expected 1")
    if failed:
        return "fail", out
    return ("pass" if done.returncode == 0 else crash), out


class Limits(ctypes.Structure):
    """JOBOBJECT_BASIC_LIMIT_INFORMATION"""

    _fields_ = [
        ("process_time", ctypes.c_longlong),
        ("job_time", ctypes.c_longlong),
        ("flags", ctypes.c_uint32),
        ("min", ctypes.c_size_t),
        ("max", ctypes.c_size_t),
        ("active", ctypes.c_uint32),
        ("affinity", ctypes.c_size_t),
        ("priority", ctypes.c_uint32),
        ("scheduling", ctypes.c_uint32),
    ]


def windows():
    k = ctypes.WinDLL("kernel32", use_last_error=True)
    handle, dword = ctypes.c_void_p, ctypes.c_uint32
    size = ctypes.POINTER(ctypes.c_size_t)
    k.CreateJobObjectW.restype = k.GetCurrentProcess.restype = handle
    k.CreateJobObjectW.argtypes = [handle, ctypes.c_wchar_p]
    k.SetInformationJobObject.argtypes = [handle, ctypes.c_int, handle, dword]
    k.AssignProcessToJobObject.argtypes = [handle, handle]
    k.GetProcessAffinityMask.argtypes = [handle, size, size]
    k.GetPriorityClass.argtypes = [handle]
    return k


def share_two_cpus():
    """Keep this process, and all it starts from now on, on CPUS at low priority."""
    k = windows()
    limits = Limits(flags=0x10 | 0x20, affinity=CPUS, priority=BELOW_NORMAL)
    job = k.CreateJobObjectW(None, None)
    if not (
        job
        and k.SetInformationJobObject(job, 2, ctypes.byref(limits), ctypes.sizeof(limits))
        and k.AssignProcessToJobObject(job, k.GetCurrentProcess())
    ):
        raise NoProof(f"this runner does not allow two shared CPUs: {ctypes.WinError(ctypes.get_last_error())}")
    if not shares_two_cpus(k.GetCurrentProcess()):
        raise NoProof("this runner did not keep the runs on two CPUs at low priority")


def shares_two_cpus(handle):
    k = windows()
    mine, machine = ctypes.c_size_t(), ctypes.c_size_t()
    seen = k.GetProcessAffinityMask(handle, ctypes.byref(mine), ctypes.byref(machine))
    return bool(seen) and mine.value == CPUS and k.GetPriorityClass(handle) == BELOW_NORMAL


class Burners:
    """Busy processes beside the test on two CPUs, all ended on the way out."""

    def __init__(self, count):
        self.count, self.running = count, []

    def __enter__(self):
        try:
            if self.count:
                share_two_cpus()
            for _ in range(self.count):
                self.running.append(subprocess.Popen([sys.executable, "-I", "-c", BURN]))
            # What Windows says, not what was asked for.
            if not all(shares_two_cpus(int(p._handle)) for p in self.running):
                raise NoProof("a busy process is not on the two shared CPUs at low priority")
            if self.count:
                print(f"under load: the test and {self.count} busy processes share CPUs 0 and 1, below normal priority")
        except BaseException:
            self.__exit__()
            raise
        return self

    def check(self):
        if any(p.poll() is not None for p in self.running):
            raise NoProof("a busy process ended early, so the load was not complete")

    def __exit__(self, *_):
        for p in self.running:
            p.kill()
        for p in self.running:
            p.wait(timeout=30)
        print(f"busy processes started {len(self.running)}, left {sum(p.poll() is None for p in self.running)}")


def measure(builds, runs, burners, seconds):
    """{(build, load): [outcome, ...]}, the builds taking turns."""
    seen = {}
    for load, count in (("idle", 0), ("busy", burners)):
        with Burners(count) as busy:
            time.sleep(2 if count else 0)
            for i in range(runs):
                # A different build goes first each time.
                for b in builds[i % len(builds) :] + builds[: i % len(builds)]:
                    start = time.monotonic()
                    outcome, out = run_once(b["program"], b["folder"], b["test"], seconds)
                    busy.check()
                    past = seen.setdefault((b["name"], load), [])
                    past.append(outcome)
                    print(f"{load} {i + 1:2} {b['name']}: {outcome} ({time.monotonic() - start:.1f} s)")
                    # Every failure of the fix and the control, and the first two of the base.
                    if outcome != "pass" and (b["name"] != "base" or sum(o != "pass" for o in past) <= 2):
                        print("\n".join("    " + line for line in out.splitlines()[-25:]))
    return seen


def verdict(seen):
    """(exit code, sentence)"""
    fix = seen["fix", "idle"] + seen["fix", "busy"]
    bad = sum(o not in ("pass", "slow") for o in fix)
    if bad:
        return 1, f"The fix failed {bad} times."
    if slow := fix.count("slow"):
        return 2, f"NO PROOF: {slow} runs of the fix were too slow to finish. None failed."
    for name in ("control", "base"):
        if crashed := sum(o.startswith("crash") for load in ("idle", "busy") for o in seen[name, load]):
            return 2, f"NO PROOF: the {name} gave no test result {crashed} times."
        failed = seen[name, "busy"].count("fail")
        if failed < ENOUGH:
            return 2, f"NO PROOF: the {name} failed {failed} times under load, at least {ENOUGH} are needed."
    return 0, "The fix never failed. The base and the control did, under load."


def table(seen):
    lines = ["| Build | Load | Passed | Failed | Slow | How |", "|---|---|---|---|---|---|"]
    for (name, load), past in sorted(seen.items()):
        how = ", ".join(f"{o} x{past.count(o)}" for o in sorted(set(past)) if o not in ("pass", "slow")) or "-"
        good, slow = past.count("pass"), past.count("slow")
        lines.append(f"| {name} | {load} | {good} | {len(past) - good - slow} | {slow} | {how} |")
    return "\n".join(lines)


def main():
    start = time.monotonic()
    try:
        builds = [parse_build(os.environ[f"LOAD_{name}"]) for name in ("CONTROL", "BASE", "FIX")]
        if [b["name"] for b in builds] != ["control", "base", "fix"]:
            raise NoProof("the builds are control, base and fix, in that order")
        runs, burners = int(os.environ["LOAD_RUNS"]), int(os.environ["LOAD_BURNERS"])
        if runs < 20 or not 1 <= burners <= 16:
            raise NoProof("at least 20 runs, and 1 to 16 busy processes")
        print(f"{os.cpu_count()} CPUs, {burners} busy processes, {runs} runs of each build idle and busy")
        work = Path(os.environ["RUNNER_TEMP"]) / "load"
        work.mkdir()
        for b in builds:
            print(f"building {b['name']} {b['sha']}")
            b["program"], b["folder"] = compile_test(b, work, os.environ["RUST_TOOLCHAIN"])
        seen = measure(builds, runs, burners, int(os.environ["LOAD_RUN_SECONDS"]))
        code, sentence = verdict(seen)
        text = f"{table(seen)}\n\n{sentence}"
    except NoProof as e:
        code, text = 2, f"NO PROOF: {e}"
    except (subprocess.SubprocessError, OSError) as e:
        code, text = 2, f"NO PROOF: a build or a run could not be done: {e}"
    text += f"\n\n{(time.monotonic() - start) / 60:.0f} minutes."
    print(text)
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary, "a", encoding="utf-8") as f:
            f.write(text + "\n")
    return code


if __name__ == "__main__":
    sys.exit(main())
