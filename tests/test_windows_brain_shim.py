"""bin\\freefall-brain.cmd, the PATH shim, called by name from another batch file.

The installer puts only bin\\ on PATH; the shim runs the brain launcher one
folder up. When a batch file calls it by its quoted name ("freefall-brain.cmd",
with or without call), cmd.exe gives the shim a %~dp0 in the caller's folder,
so the shim looked for ..\\freefall-brain.cmd there and exited 1. These run the
shim in cmd.exe from a temporary install tree with a stand-in launcher that
prints its arguments; nothing is installed and no brain starts.
"""

import os
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
SHIM = (ROOT / "clients/windows/packaging/bin/freefall-brain.cmd").read_text(encoding="utf-8")

# Prints each argument as cmd.exe passed it, one per line.
LAUNCHER = '@echo off\necho LAUNCHER\n:next\nif "%~1"=="" exit /b 0\necho ARG[%1]\nshift\ngoto next\n'
ARGS = '--port 8799 "a b & c"'
SEEN = ["LAUNCHER", "ARG[--port]", "ARG[8799]", 'ARG["a b & c"]']

windows_only = pytest.mark.skipif(sys.platform != "win32", reason="runs the shim in cmd.exe")


def test_the_shim_stays_ascii():
    assert SHIM.isascii()


@pytest.fixture
def install(tmp_path):
    bin_dir = tmp_path / "Program Files (x86)" / "Free fall & co" / "bin"
    bin_dir.mkdir(parents=True)
    (bin_dir / "freefall-brain.cmd").write_text(SHIM, encoding="ascii")
    (bin_dir.parent / "freefall-brain.cmd").write_text(LAUNCHER, encoding="ascii")
    env = {**os.environ, "PATH": f"{bin_dir};{os.environ['PATH']}"}
    return tmp_path, bin_dir, env


def from_batch(tmp_path, env, folder, line):
    """Run `line` from a batch file in an unrelated folder; return what it printed."""
    here = tmp_path / "callers" / folder
    here.mkdir(parents=True, exist_ok=True)
    (here / "parent.cmd").write_text(f"@echo off\n{line}\n", encoding="ascii")
    done = subprocess.run(
        ["cmd.exe", "/d", "/c", "call", str(here / "parent.cmd")],
        cwd=here,
        env=env,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=60,
    )
    return [ln.strip() for ln in done.stdout.splitlines() if ln.strip()], done.stderr


@windows_only
@pytest.mark.parametrize("folder", ["plain", "with space", "a & b", "paren (x)"])
@pytest.mark.parametrize(
    "line",
    [
        f'"freefall-brain.cmd" {ARGS}',
        f'call "freefall-brain.cmd" {ARGS}',
        f'"freefall-brain" {ARGS}',
        # These already worked and must keep working.
        f"freefall-brain.cmd {ARGS}",
        f"call freefall-brain.cmd {ARGS}",
        f"freefall-brain {ARGS}",
    ],
)
def test_a_batch_file_reaches_the_launcher_by_name_from_any_folder(install, folder, line):
    tmp_path, _, env = install
    seen, err = from_batch(tmp_path, env, folder, line)
    assert seen == SEEN, err


@windows_only
def test_quotes_inside_an_argument_go_through_as_typed(install):
    tmp_path, _, env = install
    seen, err = from_batch(tmp_path, env, "quoted", '"freefall-brain.cmd" --name "x""y" --flag')
    assert seen == ["LAUNCHER", "ARG[--name]", 'ARG["x""y"]', "ARG[--flag]"], err


@windows_only
def test_the_callers_own_variables_are_left_alone(install):
    tmp_path, _, env = install
    line = 'set "HERE=mine"\ncall "freefall-brain.cmd" --port 1\necho AFTER[%HERE%]'
    seen, err = from_batch(tmp_path, env, "vars", line)
    assert seen == ["LAUNCHER", "ARG[--port]", "ARG[1]", "AFTER[mine]"], err


@windows_only
def test_an_absolute_path_and_powershell_still_work(install):
    tmp_path, bin_dir, env = install
    seen, err = from_batch(tmp_path, env, "abs (x) & y", f'"{bin_dir / "freefall-brain.cmd"}" {ARGS}')
    assert seen == SEEN, err
    ps = subprocess.run(
        ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", "& 'freefall-brain.cmd' --port 8799 'a b & c'"],
        cwd=tmp_path,
        env=env,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=120,
    )
    assert [ln.strip() for ln in ps.stdout.splitlines() if ln.strip()] == SEEN, ps.stdout + ps.stderr
