"""Agent CLIs signed in on this computer ("Signed in on this Mac").

Runs each CLI's own status command, all at once, each with its own
deadline: `codex login status`, `claude auth status`, `agy login --status`.
Same boundary as the ChatGPT plan provider (providers/chatgpt.py):

- The CLI is found in the usual install folders, then absolute PATH folders
  (never empty, relative or current-folder entries), and run only if
  `trusted_executable` passes, with a trimmed environment (no API keys) and the
  home folder as working folder.
- Freefall never reads, copies or opens another tool's credential files or
  tokens; the CLI keeps its own state. The output is reduced to a category and
  dropped (it can hold an email address or a masked key).

Only a ChatGPT sign-in can be used as a model today (`chatgpt:`). Anthropic's
terms do not let other apps route requests through a Claude Free, Pro, Max or
Ultra plan, so a signed-in Claude Code leads to an Anthropic API key instead.
There is no Antigravity route yet. Kept in step with
app/Sources/FreefallCore/AgentAccounts.swift.
"""

from __future__ import annotations

import json
import os
import signal
import subprocess
import threading
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Callable

from .providers import chatgpt

TIMEOUT = 5.0  # seconds per status command
LIMIT = 64 * 1024  # bytes of output read, at most

SIGNED_IN, API_KEY_ONLY, SIGNED_OUT, UNKNOWN, TIMED_OUT, MISSING = (
    "signed-in",
    "api-key-only",
    "signed-out",
    "unknown",
    "timed-out",
    "missing",
)


def _classify_codex(code: int, text: str) -> str:
    t = text.lower()
    if code != 0 or "not logged in" in t:
        return SIGNED_OUT
    if "chatgpt" in t:
        return SIGNED_IN
    if "api key" in t:
        return API_KEY_ONLY
    return UNKNOWN


def _classify_claude(code: int, text: str) -> str:
    if code != 0:
        return SIGNED_OUT
    start, end = text.find("{"), text.rfind("}")
    try:
        data = json.loads(text[start : end + 1]) if start >= 0 < end else None
    except ValueError:
        return UNKNOWN
    logged_in = data.get("loggedIn") if isinstance(data, dict) else None
    if not isinstance(logged_in, bool):
        return UNKNOWN
    return SIGNED_IN if logged_in else SIGNED_OUT


def _classify_exit(code: int, text: str) -> str:
    return SIGNED_IN if code == 0 else SIGNED_OUT


@dataclass(frozen=True)
class AgentCLI:
    id: str
    binary: str
    args: tuple[str, ...]
    account: str  # what the account is called
    route: str  # what using it means in Freefall
    classify: Callable[[int, str], str]


CLIS = (
    AgentCLI("codex", "codex", ("login", "status"), "ChatGPT", "provider chatgpt: (no API key)", _classify_codex),
    AgentCLI(
        "claude",
        "claude",
        ("auth", "status"),
        "Claude",
        "an Anthropic API key (other apps may not use a Claude plan)",
        _classify_claude,
    ),
    AgentCLI(
        "antigravity",
        "agy",
        ("login", "--status"),
        "Antigravity",
        "a Gemini API key (no Antigravity route yet)",
        _classify_exit,
    ),
)

_CONFIG_VARS = ("CLAUDE_CONFIG_DIR",)  # where a CLI keeps its own settings; never a key


def find(cli: AgentCLI, env: dict[str, str] | None = None, home: Path | None = None) -> str | None:
    """Absolute path to a trusted `cli.binary`, or None. Looks only; never installs."""
    if chatgpt.ownership_issue():
        return None
    env = os.environ if env is None else env
    if cli.id == "codex":
        return chatgpt.find_codex(None, env=env, home=home)
    seen: set[str] = set()
    for folder in [*chatgpt._candidate_dirs(home or Path.home()), *chatgpt._path_dirs(env)]:
        if folder in seen or not chatgpt._safe_owner(Path(folder)):
            continue
        seen.add(folder)
        found = chatgpt.trusted_executable(os.path.join(folder, cli.binary))
        if found:
            return found
    return None


def run_status(argv: list[str], env: dict[str, str], cwd: str, timeout: float = TIMEOUT) -> tuple[int, str] | None:
    """(exit code, output) or None when it could not start or ran past `timeout`.
    If the command exits but a helper keeps the pipe open past the deadline,
    return the exit code with empty text. The output may be incomplete."""
    try:
        p = subprocess.Popen(
            argv,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            env=env,
            cwd=cwd,
            start_new_session=True,
        )
    except OSError:
        return None

    def stop_probe() -> int | None:
        # Don't poll before killpg: reaping an exited leader can free its
        # group number while a helper in another group still holds the pipe.
        if hasattr(os, "killpg") and hasattr(signal, "SIGKILL"):
            try:
                os.killpg(p.pid, signal.SIGKILL)
            except OSError:
                pass
            else:
                # A normal exit code survives group cleanup. A command we
                # stopped with SIGKILL has no status to report.
                code = p.wait(timeout=1)
                return code if code >= 0 else None
        code = p.poll()
        if code is None:
            p.kill()
            p.wait(timeout=1)
        return code

    def read_ready(fd: int) -> bytes | None:
        """None means no data yet, b'' means EOF."""
        try:
            if os.name == "nt":
                # Python 3.11 has no os.set_blocking for Windows pipes.
                import _winapi
                import msvcrt

                if not _winapi.PeekNamedPipe(msvcrt.get_osfhandle(fd), 0)[0]:
                    return None
            return os.read(fd, 8192)
        except BlockingIOError:
            return None
        except BrokenPipeError:
            return b""

    # A launcher may exit before its helper finishes the answer.
    assert p.stdout is not None
    out = bytearray()
    deadline = time.monotonic() + timeout
    with p.stdout:
        try:
            fd = p.stdout.fileno()
            if os.name != "nt":
                os.set_blocking(fd, False)

            while True:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise subprocess.TimeoutExpired(argv, timeout)
                chunk = read_ready(fd)
                if chunk == b"":
                    code = p.wait(timeout=remaining)
                    break
                if chunk:
                    out.extend(chunk[: LIMIT - len(out)])
                else:
                    time.sleep(min(0.01, remaining))
        except (OSError, subprocess.TimeoutExpired) as exc:
            try:
                code = stop_probe()
            except subprocess.TimeoutExpired:
                return None
            if code is None or isinstance(exc, OSError):
                return None
            # A prefix can look like a complete sign-in message. Only the
            # exit code is final, so text-dependent checks get no answer.
            return code, ""
    return code, out.decode("utf-8", "replace")


def check(cli: AgentCLI, env: dict[str, str] | None = None, home: Path | None = None, timeout: float = TIMEOUT) -> str:
    """One CLI's category: signed-in, api-key-only, signed-out, unknown, timed-out or missing."""
    env = dict(os.environ if env is None else env)
    home = home or Path.home()
    exe = find(cli, env, home)
    if not exe:
        return MISSING
    child = chatgpt.child_env(exe, env, home)
    child.update({k: env[k] for k in _CONFIG_VARS if k in env})
    r = run_status([exe, *cli.args], child, str(home), timeout)
    if r is None:
        return TIMED_OUT
    return cli.classify(*r)


def detect(
    clis: tuple[AgentCLI, ...] = CLIS,
    env: dict[str, str] | None = None,
    home: Path | None = None,
    timeout: float = TIMEOUT,
) -> dict[str, str]:
    """Every CLI at once; returns when all answered or ran out of time."""
    out: dict[str, str] = {}
    threads = [
        threading.Thread(target=lambda c=c: out.__setitem__(c.id, check(c, env, home, timeout)), daemon=True)
        for c in clis
    ]
    for t in threads:
        t.start()
    for t in threads:
        t.join(timeout + 3)
    return {c.id: out.get(c.id, TIMED_OUT) for c in clis}


def summary(found: dict[str, str]) -> list[str]:
    """Plain lines for `freefall doctor`: what is signed in and what Freefall does with it."""
    words = {
        SIGNED_IN: "signed in",
        API_KEY_ONLY: "signed in with an API key",
        SIGNED_OUT: "not signed in",
        UNKNOWN: "sign-in state unknown",
        TIMED_OUT: f"no answer within {TIMEOUT:g} s",
        MISSING: "not found",
    }
    lines = []
    for c in CLIS:
        state = found.get(c.id, MISSING)
        line = f"{c.account} ({c.binary}): {words[state]}"
        if state == SIGNED_IN:
            line += f"; use {c.route}"
        lines.append(line)
    return lines
