"""A status probe that runs past its deadline is stopped, also where os.killpg does not exist (Windows)."""

from __future__ import annotations

import os
import subprocess
import sys
import time

import pytest

from freefall import accounts


def _sleeper(tmp_path, timeout=0.1):
    start = time.monotonic()
    result = accounts.run_status(
        [sys.executable, "-c", "import time; time.sleep(10)"], dict(os.environ), str(tmp_path), timeout=timeout
    )
    return result, time.monotonic() - start


def test_run_status_stops_a_timed_out_child(tmp_path):
    result, elapsed = _sleeper(tmp_path)
    assert result is None
    assert elapsed < 5.0


def test_run_status_falls_back_to_kill_without_killpg(tmp_path, monkeypatch):
    monkeypatch.delattr(os, "killpg", raising=False)
    result, elapsed = _sleeper(tmp_path)
    assert result is None
    assert elapsed < 5.0


@pytest.mark.parametrize("group", ["missing", "works", "fails"])
def test_run_status_stops_the_group_or_falls_back_to_kill(monkeypatch, group):
    killed = []
    probes = []
    popen = subprocess.Popen
    kill = popen.kill

    def launch(*args, **kwargs):
        proc = popen(*args, **kwargs)
        probes.append(proc)
        return proc

    def kill_process(proc):
        killed.append("process")
        kill(proc)

    def kill_group(pid, sig):
        assert pid == probes[0].pid and sig == 9
        if group == "fails":
            raise OSError
        killed.append("group")
        kill(probes[0])
        if os.name == "nt":
            # TerminateProcess reports 1. Model POSIX wait status for this simulated killpg.
            probes[0].wait(timeout=1)
            probes[0].returncode = -sig

    monkeypatch.setattr(subprocess, "Popen", launch)
    monkeypatch.setattr(popen, "kill", kill_process)
    if group == "missing":
        monkeypatch.delattr(accounts.os, "killpg", raising=False)
    else:
        monkeypatch.setattr(accounts.os, "killpg", kill_group, raising=False)
        monkeypatch.setattr(accounts.signal, "SIGKILL", 9, raising=False)
    assert accounts.run_status([sys.executable, "-I", "-S", "-c", "import time; time.sleep(10)"], {}, ".", 0.1) is None
    assert probes[0].poll() is not None
    assert killed == (["group"] if group == "works" else ["process"])


@pytest.mark.parametrize("exit_code", [0, 7, -9])
def test_inherited_pipe_cleanup_precedes_reaping_the_group_leader(monkeypatch, exit_code):
    # A helper outside the group can keep the pipe open. Reaping the
    # original leader first could free the group number for someone else.
    events = []
    read_fd, write_fd = os.pipe()

    class Probe:
        pid = 12345

        def communicate(self, timeout=None):
            if not events:
                raise subprocess.TimeoutExpired("fixture", timeout, output=b"answer")
            self.wait(timeout)
            return b"answer", None

        def poll(self):
            events.append("poll")
            return exit_code

        def wait(self, timeout=None):
            events.append("wait")
            return exit_code

    def signal_group(pid, sig):
        assert (pid, sig) == (Probe.pid, 9)
        events.append("group")

    monkeypatch.setattr(os, "killpg", signal_group, raising=False)
    monkeypatch.setattr(accounts.signal, "SIGKILL", 9, raising=False)
    with os.fdopen(read_fd, "rb") as reader, os.fdopen(write_fd, "wb") as writer:
        probe = Probe()
        probe.stdout = reader
        monkeypatch.setattr(subprocess, "Popen", lambda *a, **kw: probe)
        writer.write(b"answer")
        writer.flush()
        result = accounts.run_status(["fixture"], {}, ".", timeout=0.05)
    assert events == ["group", "wait"]
    assert result == (None if exit_code == -9 else (exit_code, ""))


def _status_with_helper(tmp_path, monkeypatch, code, prefix, helper, timeout=2):
    popen = subprocess.Popen
    script = """
import subprocess, sys
sys.stderr.write(sys.argv[2])
sys.stderr.flush()
subprocess.Popen([sys.executable, "-I", "-S", "-c", sys.argv[3]], stdout=sys.stdout, stderr=sys.stderr)
sys.exit(int(sys.argv[1]))
"""

    def launch(argv, **kwargs):
        assert argv == ["fixture", "login", "status"]
        return popen([sys.executable, "-I", "-S", "-c", script, str(code), prefix, helper], **kwargs)

    monkeypatch.setattr(subprocess, "Popen", launch)
    return accounts.run_status(["fixture", "login", "status"], {}, str(tmp_path), timeout=timeout)


@pytest.mark.parametrize("code, expected", [(0, accounts.SIGNED_IN), (7, accounts.SIGNED_OUT)])
def test_an_inherited_pipe_keeps_only_the_exit_status(tmp_path, monkeypatch, code, expected):
    # The command finished, but we can't tell whether its helper will write more.
    start = time.monotonic()
    result = _status_with_helper(tmp_path, monkeypatch, code, '{"loggedIn": true}', "import time; time.sleep(6)")
    assert result == (code, "")
    assert accounts._classify_exit(*result) == expected
    assert accounts._classify_claude(*result) == (accounts.UNKNOWN if code == 0 else accounts.SIGNED_OUT)
    # Allow the two-second output deadline plus scheduling and process startup,
    # but never wait for the helper's six-second lifetime.
    assert time.monotonic() - start < 3


@pytest.mark.parametrize("timeout, expected", [(1, accounts.UNKNOWN), (5, accounts.SIGNED_OUT)])
def test_a_status_prefix_is_not_a_complete_answer_at_the_deadline(tmp_path, monkeypatch, timeout, expected):
    prefix = "Logged in using ChatGPT"
    helper = "import sys, time; time.sleep(2); sys.stdout.write(' previously, now not logged in')"
    result = _status_with_helper(tmp_path, monkeypatch, 0, prefix, helper, timeout)
    assert result is not None
    assert accounts._classify_codex(*result) == expected


@pytest.mark.parametrize("prefix", ["", "Logged in using "])
def test_helper_can_finish_the_status_after_parent_exit(tmp_path, monkeypatch, prefix):
    message = "Logged in using ChatGPT"
    helper = f"import sys, time; time.sleep(0.75); sys.stdout.write({message[len(prefix) :]!r})"
    assert _status_with_helper(tmp_path, monkeypatch, 0, prefix, helper) == (0, message)


@pytest.mark.parametrize(
    "prefix, suffix",
    [("Checking ChatGPT login", ": not logged in"), ("Logged in using ChatGPT", " previously, now not logged in")],
)
def test_status_prefix_cannot_hide_a_later_signed_out_result(tmp_path, monkeypatch, prefix, suffix):
    # Even a prefix that looks exactly like a status can be part of a longer message.
    helper = f"import sys, time; time.sleep(0.75); sys.stdout.write({suffix!r})"
    result = _status_with_helper(tmp_path, monkeypatch, 0, prefix, helper)
    assert result == (0, prefix + suffix)
    assert accounts._classify_codex(*result) == accounts.SIGNED_OUT


def test_status_with_closed_pipe_returns_promptly(tmp_path):
    script = "import sys; sys.stderr.write('Logged in using ChatGPT')"
    start = time.monotonic()
    result = accounts.run_status([sys.executable, "-I", "-S", "-c", script], {}, str(tmp_path))
    assert result == (0, "Logged in using ChatGPT")
    assert time.monotonic() - start < 2


def test_status_output_before_exit_is_not_completion(tmp_path):
    script = "import time; print('Logged in using ChatGPT', flush=True); time.sleep(10)"
    assert accounts.run_status([sys.executable, "-I", "-S", "-c", script], {}, str(tmp_path), timeout=0.5) is None


def test_completed_status_drains_more_than_a_pipe(tmp_path):
    script = f"import sys; sys.stdout.buffer.write(b'x' * {accounts.LIMIT * 4}); sys.exit(3)"
    assert accounts.run_status([sys.executable, "-I", "-S", "-c", script], {}, str(tmp_path)) == (
        3,
        "x" * accounts.LIMIT,
    )
