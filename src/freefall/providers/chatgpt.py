"""ChatGPT plan provider: plans through the user's own Codex CLI.

`chatgpt:` runs the Codex CLI the user already installed and signed in with
(`codex login`), in app-server mode over stdio (JSON-RPC, one JSON object per
line). People with a ChatGPT plan can then run Freefall without an API key.

What Freefall does and does not do here:

- It finds `codex` in the usual install folders, then absolute PATH folders
  (never empty, relative or current-folder entries), or takes an absolute
  `codex_bin` / FREEFALL_CODEX_BIN. The file and its folder must be owned by
  root or the user and not writable by others. It never installs or downloads
  it, and every Codex command runs with that one path, a trimmed environment
  (no API keys) and the home or an empty folder as working folder.
- It never reads, copies or forwards the user's Codex credentials. It only
  runs the CLI, which signs in by itself; sign-in state comes from the
  protocol's `account/read` (account type and plan, no token) or from
  `codex login status`, whose output is classified and never printed.
- Codex runs locked down: the shell, apps, plugins, browser, computer use,
  image tools, sub-agents and web search are off, every configured MCP server
  is disabled for this process (the list must be read in full, and the running
  app-server must then report no MCP server on, or the provider stops), the sandbox is read-only, approvals are never
  granted, threads are ephemeral (not saved) and the working directory is an
  empty folder. The model gets exactly one tool, `freefall_commands`, which
  hands Freefall command lines back.
- Lines from that tool are yielded as plain text, so they go through the same
  LineParser, safety gate and mode (dry-run, background, drive) as every other
  provider. If Codex starts any other tool, the turn is interrupted and the
  step fails closed.

Each `stream()` call is one ephemeral thread with one turn: the brain sends a
fresh system prompt and context every turn, so no history is kept in Codex.
One app-server process is shared per event loop and binary.
"""

from __future__ import annotations

import asyncio
import atexit
import contextlib
import ctypes
import functools
import json
import os
import re
import subprocess
import sys
from collections import deque
from glob import glob
from pathlib import Path
from typing import Any, AsyncIterator, Callable, Sequence

from .. import __version__
from .base import Delta, Frame, Message, ProviderError, StreamTiming, ToolSpec

TOOL_NAME = "freefall_commands"
MAX_LINES_PER_CALL = 24
MAX_LINE_CHARS = 2000

TOOL_DESCRIPTION = (
    "Hand Freefall the next command lines to run on the user's Mac. Each string is one command in the "
    'Freefall grammar from your instructions (for example: press cmd+t, click 412 230, type "hello", '
    'done "summary"). Freefall checks every line with its safety gate before anything happens.'
)
TOOL_SPEC: dict[str, Any] = {
    "type": "function",
    "name": TOOL_NAME,
    "description": TOOL_DESCRIPTION,
    "inputSchema": {
        "type": "object",
        "properties": {
            "lines": {
                "type": "array",
                "items": {"type": "string"},
                "minItems": 1,
                "maxItems": MAX_LINES_PER_CALL,
                "description": "Command lines, in order, one command per string.",
            }
        },
        "required": ["lines"],
        "additionalProperties": False,
    },
}

TOOL_PREAMBLE = (
    "You are running inside Freefall through the Codex CLI. You have exactly one tool, "
    f"{TOOL_NAME}. Deliver this turn's command lines by calling {TOOL_NAME} once with all of them, "
    "then end your turn. Do not write the commands as chat text and do not use any other tool.\n\n"
)

# Codex features turned off for the Freefall process, when this Codex version
# has them (an unknown `--disable` name makes Codex refuse to start).
DISABLE_FEATURES = (
    "shell_tool",
    "unified_exec",
    "apps",
    "plugins",
    "browser_use",
    "browser_use_external",
    "computer_use",
    "in_app_browser",
    "image_generation",
    "view_image",
    "multi_agent",
    "multi_agent_v2",
    "memories",
    "hooks",
    "goals",
    "sleep_tool",
    "tool_suggest",
    "web_search_request",
    "web_search_cached",
    "standalone_web_search",
    "skill_mcp_dependency_install",
    "request_permissions_tool",
)
# Fail closed: refuse to run a Codex that cannot turn these off.
REQUIRED_DISABLED = ("shell_tool",)
# Thread items a Freefall turn may contain. Anything else means Codex used a
# tool it should not have: the turn is interrupted and the step fails.
ALLOWED_ITEMS = {"userMessage", "agentMessage", "reasoning", "plan", "dynamicToolCall", "contextCompaction"}
_BARE_KEY = re.compile(r"^[A-Za-z0-9_-]+$")
_V1_APPROVALS = {"execCommandApproval", "applyPatchApproval"}
_V2_APPROVALS = {"item/commandExecution/requestApproval", "item/fileChange/requestApproval"}

SIGN_IN_HINT = "Run `codex login` in Terminal and choose Sign in with ChatGPT."
INSTALL_HINT = (
    "Freefall could not find a trusted Codex CLI. Install it yourself (see developers.openai.com/codex), "
    "run `codex login`, or set codex_bin / FREEFALL_CODEX_BIN to its absolute path."
)
MODEL_NOT_ON_PLAN = re.compile(r"model_not_found|model is not supported|model[^.]{0,80}does not exist", re.I)


def codex_error(prefix: str, err: Any, model: str | None) -> str:
    """Codex's error in plain words. Codex often passes the API's JSON body
    on as its message; the readable part is the inner message, which a
    200-character cut of the raw JSON can lose. A model the ChatGPT plan does
    not offer gets a next step: `model` is the name Freefall asked for, "" when
    it asked for none (Codex then uses the model from its own settings), and
    None when the caller does not know."""
    raw = str((err.get("message") if isinstance(err, dict) else None) or "unknown")
    text, code = raw, ""
    start = raw.find("{")
    if start >= 0:
        try:
            body, _ = json.JSONDecoder().raw_decode(raw[start:])
        except ValueError:
            body = None
        inner = body.get("error") if isinstance(body, dict) else None
        inner = inner if isinstance(inner, dict) else body if isinstance(body, dict) else {}
        if isinstance(inner.get("message"), str) and inner["message"].strip():
            text = (raw[:start].strip(" :") + ": " if raw[:start].strip(" :") else "") + inner["message"].strip()
            code = str(inner.get("code") or "")
    out = f"{prefix}: {text[:300]}"
    if code == "model_not_found" or MODEL_NOT_ON_PLAN.search(raw):
        if model:
            out += f' Freefall asked Codex for "{model[:80]}". Set the model to "default" so Codex picks one your ChatGPT plan includes.'
        elif model == "":
            out += (
                ' Freefall asked for no model, so Codex used the model in its own settings (the "model" line in'
                " ~/.codex/config.toml). Remove that line or set a model your ChatGPT plan includes."
            )
        else:
            out += ' Set the model to "default", and check the "model" line in ~/.codex/config.toml.'
    return out


# ------------------------------------------------------------------ finding the CLI
# Groups whose members can already act as root (macOS): a folder they may write
# to is as trusted as a root-owned one. Homebrew's /opt/homebrew/bin is admin-writable.
_TRUSTED_GIDS = {0, 80}  # wheel, admin
_SYSTEM_PATH = (
    [os.path.join(os.environ.get("SYSTEMROOT", r"C:\Windows"), "System32")]
    if sys.platform == "win32"
    else ["/usr/bin", "/bin", "/usr/sbin", "/sbin"]
)

# Windows trusted SIDs: SYSTEM, Administrators, NT SERVICE\TrustedInstaller.
_WIN_TRUSTED_SIDS = frozenset(
    {
        "S-1-5-18",
        "S-1-5-32-544",
        "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
    }
)
_WIN_WRITE_MASK = (
    0x0002        # FILE_WRITE_DATA
    | 0x0004      # FILE_APPEND_DATA
    | 0x0010      # FILE_WRITE_EA
    | 0x0040      # FILE_DELETE_CHILD
    | 0x0100      # FILE_WRITE_ATTRIBUTES
    | 0x10000     # DELETE
    | 0x40000     # WRITE_DAC
    | 0x80000     # WRITE_OWNER
    | 0x10000000  # GENERIC_ALL
    | 0x40000000  # GENERIC_WRITE
)
_WIN_READ_EXEC_MASK = (
    0x0001        # FILE_READ_DATA
    | 0x0020      # FILE_EXECUTE
    | 0x10000000  # GENERIC_ALL
    | 0x20000000  # GENERIC_EXECUTE
    | 0x80000000  # GENERIC_READ
)
_WIN_CODEX_EXTS = (".exe", ".cmd", ".bat")


@functools.lru_cache(maxsize=1)
def _win_current_user_sid() -> str | None:
    """Return the current process user's SID string on Windows, or None on error."""
    from ctypes import wintypes

    advapi32 = ctypes.WinDLL("advapi32", use_last_error=True)
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.LocalFree.argtypes = [wintypes.HLOCAL]
    advapi32.GetNamedSecurityInfoW.argtypes = [
        wintypes.LPCWSTR,
        wintypes.DWORD,
        wintypes.DWORD,
        ctypes.POINTER(wintypes.LPVOID),
        ctypes.POINTER(wintypes.LPVOID),
        ctypes.POINTER(wintypes.LPVOID),
        ctypes.POINTER(wintypes.LPVOID),
        ctypes.POINTER(wintypes.LPVOID),
    ]
    advapi32.GetNamedSecurityInfoW.restype = wintypes.DWORD
    advapi32.GetAclInformation.argtypes = [wintypes.LPVOID, wintypes.LPVOID, wintypes.DWORD, wintypes.DWORD]
    advapi32.GetAclInformation.restype = wintypes.BOOL
    advapi32.GetAce.argtypes = [wintypes.LPVOID, wintypes.DWORD, ctypes.POINTER(wintypes.LPVOID)]
    advapi32.GetAce.restype = wintypes.BOOL
    advapi32.ConvertSidToStringSidW.argtypes = [wintypes.LPVOID, ctypes.POINTER(wintypes.LPWSTR)]
    advapi32.ConvertSidToStringSidW.restype = wintypes.BOOL
    kernel32.GetCurrentProcess.restype = wintypes.HANDLE
    kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
    kernel32.LocalFree.argtypes = [wintypes.HLOCAL]
    advapi32.OpenProcessToken.argtypes = [wintypes.HANDLE, wintypes.DWORD, ctypes.POINTER(wintypes.HANDLE)]
    advapi32.OpenProcessToken.restype = wintypes.BOOL
    advapi32.GetTokenInformation.argtypes = [
        wintypes.HANDLE,
        wintypes.DWORD,
        wintypes.LPVOID,
        wintypes.DWORD,
        ctypes.POINTER(wintypes.DWORD),
    ]
    advapi32.GetTokenInformation.restype = wintypes.BOOL
    advapi32.ConvertSidToStringSidW.argtypes = [wintypes.LPVOID, ctypes.POINTER(wintypes.LPWSTR)]
    advapi32.ConvertSidToStringSidW.restype = wintypes.BOOL

    token = wintypes.HANDLE()
    if not advapi32.OpenProcessToken(kernel32.GetCurrentProcess(), 0x0008, ctypes.byref(token)):  # TOKEN_QUERY
        return None
    try:
        needed = wintypes.DWORD(0)
        advapi32.GetTokenInformation(token, 1, None, 0, ctypes.byref(needed))  # TokenUser
        if not needed.value:
            return None
        buf = ctypes.create_string_buffer(needed.value)
        if not advapi32.GetTokenInformation(token, 1, buf, needed.value, ctypes.byref(needed)):
            return None
        sid_ptr = ctypes.c_void_p.from_buffer(buf).value
        str_ptr = wintypes.LPWSTR()
        if not advapi32.ConvertSidToStringSidW(sid_ptr, ctypes.byref(str_ptr)):
            return None
        try:
            return str_ptr.value
        finally:
            kernel32.LocalFree(str_ptr)
    finally:
        kernel32.CloseHandle(token)


def _win_safe_owner(path: Path) -> bool:
    """Windows ACL trust check: owner is user/SYSTEM/Admins/TrustedInstaller,
    no untrusted write/delete ACE, and no deny ACE blocking user read/exec."""
    from ctypes import wintypes

    user_sid = _win_current_user_sid()
    if not user_sid:
        return False
    trusted = _WIN_TRUSTED_SIDS | {user_sid}

    advapi32 = ctypes.WinDLL("advapi32", use_last_error=True)
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.LocalFree.argtypes = [wintypes.HLOCAL]
    advapi32.GetNamedSecurityInfoW.argtypes = [
        wintypes.LPCWSTR,
        wintypes.DWORD,
        wintypes.DWORD,
        ctypes.POINTER(wintypes.LPVOID),
        ctypes.POINTER(wintypes.LPVOID),
        ctypes.POINTER(wintypes.LPVOID),
        ctypes.POINTER(wintypes.LPVOID),
        ctypes.POINTER(wintypes.LPVOID),
    ]
    advapi32.GetNamedSecurityInfoW.restype = wintypes.DWORD
    advapi32.GetAclInformation.argtypes = [wintypes.LPVOID, wintypes.LPVOID, wintypes.DWORD, wintypes.DWORD]
    advapi32.GetAclInformation.restype = wintypes.BOOL
    advapi32.GetAce.argtypes = [wintypes.LPVOID, wintypes.DWORD, ctypes.POINTER(wintypes.LPVOID)]
    advapi32.GetAce.restype = wintypes.BOOL
    advapi32.ConvertSidToStringSidW.argtypes = [wintypes.LPVOID, ctypes.POINTER(wintypes.LPWSTR)]
    advapi32.ConvertSidToStringSidW.restype = wintypes.BOOL

    class _ACL_SIZE_INFO(ctypes.Structure):
        _fields_ = [("AceCount", wintypes.DWORD), ("AclBytesInUse", wintypes.DWORD), ("AclBytesFree", wintypes.DWORD)]

    class _ACE_HEADER(ctypes.Structure):
        _fields_ = [("AceType", ctypes.c_ubyte), ("AceFlags", ctypes.c_ubyte), ("AceSize", wintypes.WORD)]

    owner_sid = ctypes.c_void_p()
    dacl = ctypes.c_void_p()
    sd = ctypes.c_void_p()
    err = advapi32.GetNamedSecurityInfoW(
        str(path),
        1,  # SE_FILE_OBJECT
        0x00000001 | 0x00000004,  # OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION
        ctypes.byref(owner_sid),
        None,
        ctypes.byref(dacl),
        None,
        ctypes.byref(sd),
    )
    if err != 0 or not sd:
        return False

    def _sid_str(ptr: ctypes.c_void_p) -> str | None:
        if not ptr:
            return None
        s = wintypes.LPWSTR()
        if not advapi32.ConvertSidToStringSidW(ptr, ctypes.byref(s)):
            return None
        try:
            return s.value
        finally:
            kernel32.LocalFree(s)

    try:
        if _sid_str(owner_sid) not in trusted:
            return False
        if not dacl:
            return False  # NULL DACL grants Everyone full access.
        trusted_ace_sids = trusted | {"S-1-3-4"}  # OWNER RIGHTS applies only to the verified owner.
        info = _ACL_SIZE_INFO()
        if not advapi32.GetAclInformation(dacl, ctypes.byref(info), ctypes.sizeof(info), 2):  # AclSizeInformation
            return False
        for i in range(info.AceCount):
            ace_ptr = ctypes.c_void_p()
            if not advapi32.GetAce(dacl, i, ctypes.byref(ace_ptr)):
                return False
            hdr = _ACE_HEADER.from_address(ace_ptr.value)
            if hdr.AceFlags & 0x08:  # INHERIT_ONLY_ACE
                continue
            if hdr.AceType in (0, 1, 9, 10):  # ACCESS_ALLOWED(_CALLBACK)_ACE, ACCESS_DENIED(_CALLBACK)_ACE
                mask = wintypes.DWORD.from_address(ace_ptr.value + 4).value
                ace_sid = _sid_str(ctypes.c_void_p(ace_ptr.value + 8))
                if not ace_sid:
                    return False
                if hdr.AceType in (0, 9) and (mask & _WIN_WRITE_MASK) and ace_sid not in trusted_ace_sids:
                    return False
                if hdr.AceType in (1, 10) and (mask & _WIN_READ_EXEC_MASK) and ace_sid == user_sid:
                    return False
            else:
                return False  # Fail closed on unknown/object ACE types (e.g. ACCESS_ALLOWED_OBJECT_ACE_TYPE).
        return True
    finally:
        kernel32.LocalFree(sd)


def _candidate_dirs(home: Path) -> list[str]:
    """Where `codex` usually lives. Searched before PATH, so an earlier PATH
    folder cannot shadow a normal install."""
    if sys.platform == "win32":
        dirs = [str(home / ".local/bin"), str(home / ".npm-global"), str(home / ".bun/bin"), str(home / ".volta/bin"), str(home / ".cargo/bin")]
        if appdata := os.environ.get("APPDATA"):
            dirs.append(os.path.join(appdata, "npm"))
        if local := os.environ.get("LOCALAPPDATA"):
            dirs.append(os.path.join(local, "Programs"))
            dirs.append(os.path.join(local, "Microsoft", "WindowsApps"))
        return dirs
    dirs = [
        str(home / ".local/bin"),
        "/opt/homebrew/bin",
        "/usr/local/bin",
        str(home / ".npm-global/bin"),
        str(home / ".bun/bin"),
        str(home / ".volta/bin"),
        str(home / ".cargo/bin"),
    ]
    dirs += sorted(glob(str(home / ".nvm/versions/node/*/bin")), reverse=True)
    return dirs


def ownership_issue() -> str | None:
    """POSIX needs os.getuid; Windows uses native ACL checks."""
    if sys.platform != "win32" and not hasattr(os, "getuid"):
        return (
            "Freefall could not find a trusted Codex CLI because file ownership checks "
            "are unavailable on this platform. Choose another provider."
        )
    return None


def _safe_owner(path: Path) -> bool:
    """Owned by root/admins/SYSTEM/TrustedInstaller or this user, not writable by others."""
    if ownership_issue():
        return False
    if sys.platform == "win32":
        try:
            if not path.exists():
                return False
        except OSError:
            return False
        return _win_safe_owner(path)
    try:
        st = path.stat()
    except OSError:
        return False
    if st.st_uid not in (0, os.getuid()) or st.st_mode & 0o002:
        return False
    return not (st.st_mode & 0o020) or st.st_gid in _TRUSTED_GIDS


def trusted_executable(path: str | Path) -> str | None:
    """`path` itself (absolute, unresolved) when it is an executable file that
    nobody but root, admins or this user can replace: the file, its folder,
    and the file and folder a symlink points to. Else None."""
    p = Path(path)
    if not p.is_absolute():
        return None
    if sys.platform == "win32" and p.suffix.lower() not in _WIN_CODEX_EXTS:
        return None
    try:
        real = p.resolve(strict=True)
    except (OSError, RuntimeError):
        return None
    if not real.is_file() or not os.access(real, os.X_OK):
        return None
    if all(_safe_owner(x) for x in {p.parent, real, real.parent}):
        return str(p)
    return None


def _win_npm_native(shim: Path) -> Path | None:
    """The native `codex.exe` bundled with an npm `.cmd`/`.bat` wrapper, trusted or not."""
    if sys.platform != "win32" or shim.suffix.lower() not in (".cmd", ".bat"):
        return None
    pkg = shim.parent / "node_modules" / "@openai" / "codex" / "node_modules" / "@openai"
    for arch_pkg, target in (
        ("codex-win32-x64", "x86_64-pc-windows-msvc"),
        ("codex-win32-arm64", "aarch64-pc-windows-msvc"),
    ):
        native = pkg / arch_pkg / "vendor" / target / "bin" / "codex.exe"
        if native.is_file():
            return native
    return None


def _win_resolve_npm_codex(shim: Path) -> tuple[bool, str | None]:
    """If `shim` is an npm `.cmd`/`.bat` wrapper with a bundled native `codex.exe`,
    return `(True, trusted_path_or_None)`; otherwise `(False, None)`."""
    native = _win_npm_native(shim)
    if native is None:
        return False, None
    return True, trusted_executable(native)


def _path_dirs(env: dict[str, str]) -> list[str]:
    """PATH folders that may be searched: absolute only, never empty, relative or the current folder."""
    try:
        cwd = os.path.realpath(os.getcwd())
    except OSError:
        cwd = None
    out = []
    for entry in env.get("PATH", "").split(os.pathsep):
        if not entry or not os.path.isabs(entry) or os.path.realpath(entry) == cwd:
            continue
        out.append(entry)
    return out


def _codex_candidates(folder: str, env: dict[str, str]) -> list[str]:
    if sys.platform != "win32":
        return [os.path.join(folder, "codex")]
    raw = [ext.strip().lower() for ext in env.get("PATHEXT", "").split(";") if ext.strip()]
    exts = [ext for ext in raw if ext in _WIN_CODEX_EXTS] or list(_WIN_CODEX_EXTS)
    return [os.path.join(folder, f"codex{ext}") for ext in exts]


def find_codex(config: Any = None, env: dict[str, str] | None = None, home: Path | None = None) -> str | None:
    """Absolute path to the user's Codex CLI, or None. Looks only; never installs.

    An explicit `codex_bin` / FREEFALL_CODEX_BIN must be an absolute path to
    a trusted executable, and nothing else is tried. Otherwise the usual install
    folders come first, then absolute PATH folders (empty, relative and
    current-folder entries are skipped). Every candidate must pass
    `trusted_executable`. Callers keep the returned path and use it for every
    Codex command they run."""
    if ownership_issue():
        return None
    env = os.environ if env is None else env
    explicit = (getattr(config, "codex_bin", "") or env.get("FREEFALL_CODEX_BIN") or "").strip()
    if explicit:
        p = os.path.expanduser(explicit)
        found = trusted_executable(p) if os.path.isabs(p) else None
        if not found:
            return None
        has_native, native = _win_resolve_npm_codex(Path(found))
        return native if has_native else found
    seen: set[str] = set()
    for folder in [*_candidate_dirs(home or Path.home()), *_path_dirs(env)]:
        if folder in seen or not _safe_owner(Path(folder)):
            continue
        seen.add(folder)
        for candidate in _codex_candidates(folder, env):
            found = trusted_executable(candidate)
            if found:
                has_native, native = _win_resolve_npm_codex(Path(found))
                if has_native:
                    if native:
                        return native
                    continue
                return found
    return None


def untrusted_codex(config: Any = None, env: dict[str, str] | None = None, home: Path | None = None) -> str | None:
    """The Codex CLI file that exists but failed the trust check, or None.

    Only for explaining a failed `find_codex()`; it never returns a path that
    `find_codex()` would accept. Mirrors its lookup order and rules."""
    if ownership_issue():
        return None
    env = os.environ if env is None else env
    explicit = (getattr(config, "codex_bin", "") or env.get("FREEFALL_CODEX_BIN") or "").strip()
    if explicit:
        p = os.path.expanduser(explicit)
        if not os.path.isabs(p) or not os.path.isfile(p):
            return None
        found = trusted_executable(p)
        if not found:
            return p
        native = _win_npm_native(Path(found))
        if native is not None and not trusted_executable(native):
            return str(native)
        return None
    seen: set[str] = set()
    for folder in [*_candidate_dirs(home or Path.home()), *_path_dirs(env)]:
        if folder in seen:
            continue
        seen.add(folder)
        for candidate in _codex_candidates(folder, env):
            if not os.path.isfile(candidate):
                continue
            found = trusted_executable(candidate)
            if found:
                native = _win_npm_native(Path(found))
                if native is not None and not trusted_executable(native):
                    return str(native)
                continue
            return candidate
    return None


# Environment the Codex CLI gets: what it needs to run and reach the network,
# never the brain's API keys (OPENAI_API_KEY and friends) or anything else.
_ENV_KEEP = {
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "LANG",
    "TERM",
    "CODEX_HOME",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "https_proxy",
    "http_proxy",
    "no_proxy",
    "all_proxy",
    "__CF_USER_TEXT_ENCODING",
    # Windows process/shim essentials
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "SYSTEMROOT",
    "SystemRoot",
    "COMSPEC",
    "ComSpec",
    "PATHEXT",
    "TEMP",
    "TMP",
    "PROGRAMFILES",
    "ProgramFiles",
    "PROGRAMFILES(X86)",
    "COMMONPROGRAMFILES",
}


def _win_node_dirs(env: dict[str, str]) -> list[str]:
    """Trusted folders that provide `node.exe` for Windows npm shims."""
    if sys.platform != "win32":
        return []
    out: list[str] = []
    for var in ("ProgramFiles", "PROGRAMFILES", "ProgramFiles(x86)", "PROGRAMFILES(X86)"):
        if pf := env.get(var):
            out.append(os.path.join(pf, "nodejs"))
    for folder in _path_dirs(env):
        if _safe_owner(Path(folder)) and trusted_executable(os.path.join(folder, "node.exe")):
            out.append(folder)
            break
    return out


def child_env(codex: str, env: dict[str, str] | None = None, home: Path | None = None) -> dict[str, str]:
    """A trimmed environment for Codex. PATH holds only trusted folders: where
    `codex` was found, where it really lives (an npm install runs
    `#!/usr/bin/env node`), the usual install folders and the system ones."""
    env = os.environ if env is None else env
    out = {k: v for k, v in env.items() if k in _ENV_KEEP or k.startswith("LC_")}
    folders = [
        os.path.dirname(codex),
        os.path.dirname(os.path.realpath(codex)),
        *_candidate_dirs(home or Path.home()),
        *_win_node_dirs(env),
        *_SYSTEM_PATH,
    ]
    path: list[str] = []
    for f in folders:
        if f not in path and os.path.isdir(f) and _safe_owner(Path(f)):
            path.append(f)
    out["PATH"] = os.pathsep.join(path)
    return out


def _run(argv: list[str], timeout: float = 15) -> subprocess.CompletedProcess | None:
    """Run a Codex CLI command: trimmed environment, home folder as the working
    folder (no project config from wherever the brain was started)."""
    try:
        return subprocess.run(
            argv,
            capture_output=True,
            text=True,
            timeout=timeout,
            stdin=subprocess.DEVNULL,
            env=child_env(argv[0]),
            cwd=str(Path.home()),
        )
    except (OSError, subprocess.SubprocessError):
        return None


def login_status(codex: str, run: Callable[..., Any] = _run) -> str:
    """ "chatgpt", "api-key", "signed-out" or "unknown". Runs `codex login status`
    and classifies its words; the output itself is never returned or printed."""
    r = run([codex, "login", "status"])
    if r is None:
        return "unknown"
    text = f"{r.stdout or ''}\n{r.stderr or ''}".lower()
    if r.returncode != 0 or "not logged in" in text:
        return "signed-out"
    if "chatgpt" in text:
        return "chatgpt"
    if "api key" in text:
        return "api-key"
    return "unknown"


def available_features(codex: str, run: Callable[..., Any] = _run) -> set[str]:
    r = run([codex, "features", "list"])
    if r is None or r.returncode != 0:
        return set()
    return {line.split()[0] for line in r.stdout.splitlines() if line.strip()}


MCP_LIST_FAILED = "could not list Codex MCP servers, so Freefall cannot turn them off"


def mcp_server_names(codex: str, run: Callable[..., Any] = _run, flags: Sequence[str] = ()) -> list[str] | None:
    """Names of every MCP server in the user's Codex config (only the names are
    kept), or None when the list cannot be read completely. `flags` are the
    app-server's `--disable` flags: with plugins off, plugin servers are gone,
    and an override for a server Codex does not have makes it refuse to start."""
    r = run([codex, *flags, "mcp", "list", "--json"])
    if r is None or r.returncode != 0:
        return None
    try:
        data = json.loads(r.stdout)
    except (TypeError, ValueError):
        return None
    if not isinstance(data, list):
        return None
    names = []
    for s in data:
        if not isinstance(s, dict) or not isinstance(s.get("name"), str) or not s["name"]:
            return None  # an entry we cannot name is a server we cannot turn off
        names.append(s["name"])
    return names


def launch_argv(codex: str, run: Callable[..., Any] = _run) -> list[str]:
    """The locked-down `codex app-server` command line. Raises ProviderError when
    this Codex cannot be locked down (fail closed)."""
    features = available_features(codex, run)
    missing = [f for f in REQUIRED_DISABLED if f not in features]
    if missing:
        raise ProviderError(
            f"this Codex CLI cannot turn off {', '.join(missing)}, so Freefall will not run it. "
            "Update Codex (`codex --version`) and try again."
        )
    flags = [x for f in DISABLE_FEATURES if f in features for x in ("--disable", f)]
    names = mcp_server_names(codex, run, flags)
    if names is None:
        raise ProviderError(MCP_LIST_FAILED)
    argv = [codex, "app-server", *flags, "-c", 'web_search="disabled"']
    for name in names:  # every server, also those already off: the override is what we can prove
        if not _BARE_KEY.match(name):
            raise ProviderError(
                f"cannot turn off the Codex MCP server {name!r} for Freefall; rename or disable "
                "it in ~/.codex/config.toml"
            )
        argv += ["-c", f"mcp_servers.{name}.enabled=false"]
    return argv


def disabled_mcp_servers(argv: Sequence[str]) -> set[str]:
    """The MCP server names `launch_argv` turned off."""
    return {
        a[len("mcp_servers.") : -len(".enabled=false")]
        for a in argv
        if a.startswith("mcp_servers.") and a.endswith(".enabled=false")
    }


async def verify_no_mcp(client: "CodexClient", disabled: set[str]) -> None:
    """Ask the running app-server which MCP servers it has. Every one must be a
    server Freefall turned off, with no tools. Anything else, or no answer,
    stops the provider before any thread starts (fail closed)."""
    cursor = None
    for _ in range(50):
        params: dict[str, Any] = {"detail": "toolsAndAuthOnly"}
        if cursor:
            params["cursor"] = cursor
        try:
            page = await client.request("mcpServerStatus/list", params, timeout=30)
        except ProviderError as exc:
            raise ProviderError(
                f"could not confirm that Codex MCP servers are off ({exc}), so Freefall will not use this Codex"
            ) from exc
        data = page.get("data") if isinstance(page, dict) else None
        if not isinstance(data, list):
            raise ProviderError("could not confirm that Codex MCP servers are off (unexpected answer)")
        for server in data:
            name = server.get("name") if isinstance(server, dict) else None
            if name not in disabled or server.get("tools"):
                raise ProviderError(
                    f"the Codex MCP server {name!r} is still on, so Freefall will not use this Codex. "
                    "Disable it in ~/.codex/config.toml"
                )
        cursor = page.get("nextCursor")
        if not cursor:
            return
    raise ProviderError("could not confirm that Codex MCP servers are off (too many pages)")


# ---------------------------------------------------------------------- transport
class Transport:
    """One JSON-RPC peer: newline-delimited JSON objects."""

    async def send(self, msg: dict) -> None:
        raise NotImplementedError

    async def recv(self) -> dict | None:
        """Next message, or None when the peer is gone."""
        raise NotImplementedError

    async def close(self) -> None:
        raise NotImplementedError

    def stderr_tail(self) -> str:
        return ""


_LIVE_PIDS: set[int] = set()


@atexit.register
def _kill_leftovers() -> None:
    for pid in list(_LIVE_PIDS):
        try:
            os.kill(pid, 15)
        except OSError:
            pass


class ProcessTransport(Transport):
    """Runs the Codex CLI as a child process and speaks JSON-RPC on its stdio."""

    def __init__(self, argv: list[str], cwd: str | None = None, env: dict[str, str] | None = None):
        self.argv, self.cwd = argv, cwd
        self.env = child_env(argv[0]) if env is None else env
        self.proc: asyncio.subprocess.Process | None = None
        self._err: deque[str] = deque(maxlen=20)
        self._err_task: asyncio.Task | None = None

    async def start(self) -> None:
        try:
            self.proc = await asyncio.create_subprocess_exec(
                *self.argv,
                cwd=self.cwd,
                env=self.env,
                stdin=asyncio.subprocess.PIPE,
                stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.PIPE,
                limit=32 * 1024 * 1024,
            )
        except OSError as exc:
            raise ProviderError(f"could not start the Codex CLI ({exc.strerror or exc})") from exc
        _LIVE_PIDS.add(self.proc.pid)
        self._err_task = asyncio.create_task(self._drain_stderr())

    async def _drain_stderr(self) -> None:
        assert self.proc and self.proc.stderr
        while line := await self.proc.stderr.readline():
            self._err.append(line.decode("utf-8", "replace").rstrip())

    def stderr_tail(self) -> str:
        return " | ".join(list(self._err)[-3:])[-400:]

    async def send(self, msg: dict) -> None:
        if not self.proc or not self.proc.stdin or self.proc.stdin.is_closing():
            raise ProviderError("the Codex CLI is not running")
        self.proc.stdin.write((json.dumps(msg, separators=(",", ":")) + "\n").encode())
        try:
            await self.proc.stdin.drain()
        except (BrokenPipeError, ConnectionResetError) as exc:
            raise ProviderError("the Codex CLI closed its input") from exc

    async def recv(self) -> dict | None:
        assert self.proc and self.proc.stdout
        while True:
            try:
                line = await self.proc.stdout.readline()
            except (ValueError, asyncio.LimitOverrunError):
                continue  # an oversized line: skip it rather than stall
            if not line:
                return None
            try:
                msg = json.loads(line)
            except ValueError:
                continue
            if isinstance(msg, dict):
                return msg

    async def close(self) -> None:
        p = self.proc
        if p is None:
            return
        if p.returncode is None:
            try:
                if p.stdin and not p.stdin.is_closing():
                    p.stdin.close()
                async with asyncio.timeout(2):
                    await p.wait()
            except (TimeoutError, ProcessLookupError, OSError):
                try:
                    p.kill()
                    await p.wait()
                except ProcessLookupError:
                    pass
        _LIVE_PIDS.discard(p.pid)
        if self._err_task:
            self._err_task.cancel()


# ------------------------------------------------------------------ JSON-RPC client
class CodexClient:
    """JSON-RPC client for `codex app-server`. Routes server requests and
    notifications to the thread they belong to."""

    def __init__(self, transport: Transport):
        self.t = transport
        self._next = 0
        self._pending: dict[Any, asyncio.Future] = {}
        self._starts: dict[int, float] = {}  # when each thread/start and turn/start was sent
        self._threads: dict[str, asyncio.Queue] = {}
        self._reader: asyncio.Task | None = None
        self.closed = False
        self.account: dict | None = None
        self.loop = asyncio.get_running_loop()

    async def start(self) -> None:
        self._reader = asyncio.create_task(self._read_loop())
        await self.request(
            "initialize",
            {
                "clientInfo": {"name": "freefall", "title": "Freefall", "version": __version__},
                "capabilities": {"experimentalApi": True},  # needed for dynamicTools
            },
            timeout=30,
        )
        await self.t.send({"method": "initialized"})
        acct = await self.request("account/read", {}, timeout=30)
        self.account = acct.get("account") if isinstance(acct, dict) else None

    async def _read_loop(self) -> None:
        try:
            while (msg := await self.t.recv()) is not None:
                if "method" in msg:
                    tid = (msg.get("params") or {}).get("threadId") if isinstance(msg.get("params"), dict) else None
                    q = self._threads.get(tid) if tid else None
                    if q is not None:
                        q.put_nowait(msg)
                    elif "id" in msg:  # a server request for no thread we run: refuse it
                        await self._refuse(msg)
                elif "id" in msg:
                    fut = self._pending.pop(msg["id"], None)
                    if fut and not fut.done():
                        fut.set_result(msg)
        except ProviderError:
            pass
        finally:
            self.closed = True
            gone = ProviderError(
                "the Codex CLI stopped" + (f": {self.t.stderr_tail()}" if self.t.stderr_tail() else ""),
                # Ended while it was starting (no account read yet): a setup
                # problem, which a second try would only repeat.
                status=GONE if self.account else None,
            )
            for fut in self._pending.values():
                if not fut.done():
                    fut.set_exception(gone)
            self._pending.clear()
            for q in self._threads.values():
                q.put_nowait(None)

    async def _refuse(self, msg: dict) -> None:
        await self.reply(msg, error={"code": -32601, "message": "not supported by Freefall"})

    async def request(self, method: str, params: dict, timeout: float | None = None) -> Any:
        if self.closed:
            raise ProviderError("the Codex CLI is not running", status=GONE if self.account else None)
        timeout = REQUEST_TIMEOUT_S if timeout is None else timeout
        self._next += 1
        rid = self._next
        fut = asyncio.get_running_loop().create_future()
        self._pending[rid] = fut
        # Codex answers these two before the model starts, so no answer means
        # it is stuck: the next request gets a new one.
        starts = method in ("thread/start", "turn/start")
        if starts:
            self._starts[rid] = self.loop.time()
        try:
            await self.t.send({"method": method, "id": rid, "params": params})
        except ProviderError as exc:
            self._pending.pop(rid, None)
            if self.account:  # it ended, and the reader has not seen that yet
                retire(self)
                exc.status = GONE
            raise
        try:
            # asyncio.timeout, not wait_for: on Python 3.11 wait_for drops a
            # cancel that lands as the reply arrives (see stream()).
            async with asyncio.timeout(timeout):
                msg = await fut
        except TimeoutError as exc:
            self._pending.pop(rid, None)
            if starts:
                retire(self)
            raise ProviderError(
                f"the Codex CLI did not answer {method} in {timeout:.0f} s", status=SILENT if starts else None
            ) from exc
        if "error" in msg:
            err = msg["error"] if isinstance(msg["error"], dict) else {}
            raise ProviderError(codex_error(f"Codex {method} failed", err, None))
        return msg.get("result")

    def silent(self) -> bool:
        """A start request has been open for too long. It may be one that a
        stop cancelled: few people wait until REQUEST_TIMEOUT_S is over."""
        self._starts = {rid: t for rid, t in self._starts.items() if rid in self._pending}
        return any(self.loop.time() - t > SILENT_AFTER_S for t in self._starts.values())

    async def reply(self, request: dict, result: Any = None, error: dict | None = None) -> None:
        body: dict[str, Any] = {"id": request["id"]}
        body.update({"error": error} if error is not None else {"result": result})
        try:
            await self.t.send(body)
        except ProviderError:
            pass

    def subscribe(self, thread_id: str) -> asyncio.Queue:
        q: asyncio.Queue = asyncio.Queue()
        self._threads[thread_id] = q
        if self.closed:
            q.put_nowait(None)
        return q

    def unsubscribe(self, thread_id: str) -> None:
        self._threads.pop(thread_id, None)

    async def close(self) -> None:
        self.closed = True
        await self.t.close()
        if self._reader:
            self._reader.cancel()


# One app-server per command line, on the event loop that started it.
_CLIENTS: dict[tuple[str, ...], CodexClient] = {}
_LOCKS: dict[tuple[str, ...], tuple[asyncio.AbstractEventLoop, asyncio.Lock]] = {}
# Clients handed out no more, and the task that ends each once nobody uses it.
_RETIRED: dict[CodexClient, asyncio.Task] = {}
# `codexErrorInfo` of a turn that failed because of the account: at its usage
# limit, signed out, or signed in elsewhere. Other errors carry other names,
# some as an object.
ACCOUNT_ERRORS = ("usageLimitExceeded", "unauthorized")
# Codex ended, or runs and answers nothing. As HTTP statuses, so the brain
# plans the step once more when nothing of it ran (base.blip_delay).
GONE, SILENT = 502, 504
REQUEST_TIMEOUT_S = 60
SILENT_AFTER_S = 10  # the next request then gets a new Codex; the one that waits may still get its answer


async def shared_client(
    argv: list[str], cwd: str | None, transport_factory: Callable[[list[str], str | None], Transport] | None = None
) -> CodexClient:
    loop = asyncio.get_running_loop()
    key = tuple(argv)
    if (kept := _CLIENTS.get(key)) is not None and kept.loop is loop and kept.silent():
        retire(kept)
    if key not in _LOCKS or _LOCKS[key][0] is not loop:
        _LOCKS[key] = (loop, asyncio.Lock())
    async with _LOCKS[key][1]:
        client = _CLIENTS.get(key)
        if client is not None and not client.closed and client.loop is loop:
            return client
        if transport_factory is not None:
            transport = transport_factory(argv, cwd)
        else:
            transport = ProcessTransport(argv, cwd)
        if hasattr(transport, "start"):
            await transport.start()
        client = CodexClient(transport)
        try:
            await client.start()
            await verify_no_mcp(client, disabled_mcp_servers(argv))
        except BaseException:
            await client.close()
            raise
        if not client.account:
            # A signed-out app-server is never kept: it read the login once at
            # start, so after `codex login` the next request must start a new
            # one to see it (public #1533).
            await client.close()
            raise ProviderError(f"the Codex CLI is not signed in. {SIGN_IN_HINT}")
        _CLIENTS[key] = client
        return client


def retire(client: CodexClient) -> None:
    """Hand this app-server out no more. Codex reads the login only when it
    starts, so after `codex login` (another account, or the same one again) the
    next request needs a new one. Steps that still run on this one finish."""
    for key in [k for k, kept in _CLIENTS.items() if kept is client]:
        del _CLIENTS[key]
        _RETIRED[client] = asyncio.create_task(_close_when_idle(client))


async def _close_when_idle(client: CodexClient) -> None:
    loop = asyncio.get_running_loop()
    # No request waits longer than this. One that was cancelled (a stop) keeps
    # its place until Codex answers it, and a stuck Codex never does.
    until = loop.time() + REQUEST_TIMEOUT_S
    idle = 0
    while idle < 2 and not client.closed:  # twice: a step may be between its thread/start and its thread
        await asyncio.sleep(0.1)
        waiting = client._pending and loop.time() < until
        idle = 0 if client._threads or waiting else idle + 1
    await client.close()
    _RETIRED.pop(client, None)


async def close_all() -> None:
    """Stop every app-server this process started (tests, shutdown)."""
    for client, task in list(_RETIRED.items()):
        _RETIRED.pop(client, None)
        if not task.done():
            task.cancel()
        await client.close()
    for key, client in list(_CLIENTS.items()):
        _CLIENTS.pop(key, None)
        await client.close()
    _LOCKS.clear()


# ------------------------------------------------------------------------ provider
def split_lines(raw: Any) -> list[str]:
    """Tool arguments -> clean command lines (strings only, no blank lines, capped)."""
    items = raw.get("lines") if isinstance(raw, dict) else raw
    if isinstance(items, str):
        items = [items]
    if not isinstance(items, list):
        return []
    out: list[str] = []
    for item in items[:MAX_LINES_PER_CALL]:
        if not isinstance(item, str):
            continue
        for line in item.replace("\r", "\n").split("\n"):
            line = line.strip()
            if line:
                out.append(line[:MAX_LINE_CHARS])
    return out[:MAX_LINES_PER_CALL]


def build_input(messages: Sequence[Message], images: Sequence[Frame]) -> tuple[str, list[dict]]:
    """(instructions, turn input). Images go inline as data URLs, never to disk."""
    system = "\n\n".join(m.content for m in messages if m.role == "system" and m.content)
    convo = [m for m in messages if m.role != "system" and m.content]
    if len(convo) == 1:
        text = convo[0].content
    else:
        text = "\n\n".join(f"[{m.role}]\n{m.content}" for m in convo)
    items: list[dict] = [{"type": "image", "url": f.data_url()} for f in images]
    items.append(
        {"type": "text", "text": text or "Look at the screen and choose the next commands.", "text_elements": []}
    )
    return TOOL_PREAMBLE + system, items


class ChatGPTProvider:
    """Plans with the user's ChatGPT plan through their own Codex CLI."""

    supports_images = True
    supports_audio_in = False
    coordinate_space = "pixels"

    def __init__(
        self,
        model: str = "",
        *,
        codex_bin: str | None = None,
        workdir: str | None = None,
        effort: str = "low",
        argv: list[str] | None = None,
        transport_factory: Callable[[list[str], str | None], Transport] | None = None,
        turn_timeout_s: float = 90.0,
    ):
        self.model = "" if model in ("", "default") else model
        self.name = f"chatgpt:{self.model or 'default'}"
        self.codex_bin = codex_bin
        self.workdir = workdir
        self.effort = effort
        self._argv = argv
        self._factory = transport_factory
        self.turn_timeout_s = turn_timeout_s
        self.timing = StreamTiming()

    def _launch(self) -> list[str]:
        if self._argv is None:
            if not self.codex_bin:
                raise ProviderError(ownership_issue() or INSTALL_HINT)
            self._argv = launch_argv(self.codex_bin)
        return self._argv

    async def _client(self) -> CodexClient:
        argv = await asyncio.to_thread(self._launch) if self._argv is None else self._argv
        if self.workdir:
            Path(self.workdir).mkdir(mode=0o700, parents=True, exist_ok=True)
        client = await shared_client(argv, self.workdir, self._factory)
        if not client.account:
            raise ProviderError(f"the Codex CLI is not signed in. {SIGN_IN_HINT}")
        return client

    async def warm(self) -> None:
        """Start the shared app-server now (no thread, no turn, nothing sent
        about the screen), so the first request does not wait for it. A
        failure here changes nothing: the first request reports it as before."""
        await self._client()

    def _failed(self, client: CodexClient, prefix: str, err: Any) -> ProviderError:
        if isinstance(err, dict) and err.get("codexErrorInfo") in ACCOUNT_ERRORS:
            retire(client)
        return ProviderError(codex_error(prefix, err, self.model))

    def _thread_params(self, instructions: str) -> dict:
        p: dict[str, Any] = {
            "baseInstructions": instructions,
            "sandbox": "read-only",
            "approvalPolicy": "never",
            "ephemeral": True,
            "dynamicTools": [TOOL_SPEC],
            "config": {"web_search": "disabled"},
            "serviceName": "freefall",
        }
        if self.workdir:
            p["cwd"] = self.workdir
        if self.model:
            p["model"] = self.model
        return p

    async def stream(
        self,
        messages: list[Message],
        *,
        images: Sequence[Frame] = (),
        tools: Sequence[ToolSpec] = (),
        max_tokens: int = 800,
    ) -> AsyncIterator[str]:
        self.timing = StreamTiming()
        client = await self._client()
        instructions, items = build_input(messages, images)
        started = await client.request("thread/start", self._thread_params(instructions))
        thread_id = str(((started or {}).get("thread") or {}).get("id") or "")
        if not thread_id:
            raise ProviderError("Codex thread/start returned no thread id")
        queue = client.subscribe(thread_id)
        turn_id = ""
        finished = False
        sent_lines = 0
        text: list[str] = []
        # Each tool call runs once: Codex can deliver a call again (the same
        # callId), also after a retry (an `error` with willRetry), which
        # continues the reply rather than writing it again. The lines go out
        # as Deltas at their offset in the reply, so the brain passes on only
        # what did not already run (brain/stream_guard.py).
        calls_seen: set[str] = set()
        attempt = 0
        attempt_len = 0
        timer: asyncio.TimerHandle | None = None
        try:
            turn_params: dict[str, Any] = {"threadId": thread_id, "input": items}
            if self.effort:
                turn_params["effort"] = self.effort
            turn = await client.request("turn/start", turn_params)
            turn_id = str(((turn or {}).get("turn") or {}).get("id") or "")
            self.timing.mark_headers()
            loop = asyncio.get_running_loop()
            deadline = loop.time() + self.turn_timeout_s
            # One timer for the whole turn: when it fires it wakes only this
            # turn's queue, never the brain's own task (the consumer may be
            # doing its own work at a yield below). A plain queue.get() also
            # keeps a caller's cancel that lands as the message arrives: on
            # Python 3.11, wait_for dropped it and the brain then waited
            # forever for a turn it had cancelled (an early done during the
            # Codex turn).
            expired = object()
            timer = loop.call_at(deadline, queue.put_nowait, expired)
            received = 0
            while True:
                if received == 64:  # Give the timer and a cancellation a chance during a burst of queued deltas.
                    await asyncio.sleep(0)
                    received = 0
                msg = await queue.get()
                if msg is expired or loop.time() >= deadline:
                    raise TimeoutError
                received += 1
                if msg is None:
                    raise ProviderError(
                        "the Codex CLI stopped mid-turn"
                        + (f": {client.t.stderr_tail()}" if client.t.stderr_tail() else ""),
                        status=GONE,
                    )
                method = msg.get("method")
                params = msg.get("params") or {}
                if "id" in msg:  # a request from Codex
                    if method == "item/tool/call" and params.get("tool") == TOOL_NAME and not params.get("namespace"):
                        call = str(params.get("callId") or "")
                        lines = split_lines(params.get("arguments"))
                        repeat = bool(call) and call in calls_seen
                        calls_seen.add(call)
                        if repeat:
                            lines = []  # already queued: answer again, run nothing
                        await client.reply(
                            msg,
                            {
                                "success": True,
                                "contentItems": [
                                    {
                                        "type": "inputText",
                                        "text": f"Freefall received {len(lines)} line(s). Each one goes through its safety "
                                        "gate; you will see the result in the next screenshot. End your turn now.",
                                    }
                                ],
                            },
                        )
                        for line in lines:
                            self.timing.mark_token()
                            sent_lines += 1
                            yield Delta(line + "\n", attempt_len, attempt)
                            attempt_len += len(line) + 1
                        continue
                    await self._deny(client, msg)
                    raise ProviderError(
                        f"Codex asked for {method or 'a tool'}, which Freefall does not allow; the step was stopped"
                    )
                if method == "item/started":
                    kind = (params.get("item") or {}).get("type")
                    tool = (params.get("item") or {}).get("tool")
                    if kind not in ALLOWED_ITEMS or (kind == "dynamicToolCall" and tool != TOOL_NAME):
                        raise ProviderError(
                            f"Codex started a {kind} step, which Freefall does not allow; the step was stopped"
                        )
                elif method == "item/agentMessage/delta":
                    text.append(str(params.get("delta") or ""))
                elif method == "thread/tokenUsage/updated":
                    last = (params.get("tokenUsage") or {}).get("last") or {}
                    self.timing.input_tokens = last.get("inputTokens", self.timing.input_tokens)
                    self.timing.output_tokens = last.get("outputTokens", self.timing.output_tokens)
                elif method == "error" and not params.get("willRetry"):
                    err = params.get("error") or {}
                    raise self._failed(client, "Codex error", err)
                elif method == "error":
                    # Codex retries the request but continues the reply: a
                    # tool call it finished was saved before it ran, so the
                    # retry does not write those lines again. Only the failed
                    # attempt's chat text is dropped. The lines already sent
                    # keep their place (attempt and offset unchanged), so a
                    # deliberate second "press tab" still runs; a call
                    # delivered twice is caught by its callId above.
                    text = []
                elif method == "turn/completed":
                    finished = True
                    t = params.get("turn")
                    status = t.get("status") if isinstance(t, dict) else None
                    if status == "failed":
                        raise self._failed(client, "Codex turn failed", t.get("error"))
                    if status == "interrupted":
                        # Never release the chat text an interrupted turn wrote.
                        raise ProviderError("Codex turn was interrupted")
                    if status != "completed":
                        raise ProviderError("Codex turn did not complete")
                    break
            if not sent_lines and "".join(text).strip():
                # The model wrote its lines as chat text: the parser and the
                # safety gate decide what they are, as for any text provider.
                self.timing.mark_token()
                yield "".join(text).strip() + "\n"
        except TimeoutError as exc:
            raise ProviderError(f"the Codex turn took longer than {self.turn_timeout_s:.0f} s") from exc
        finally:
            if timer is not None:
                timer.cancel()
            client.unsubscribe(thread_id)
            if not client.closed:
                # Fire and forget, so cancellation is never held up.
                try:
                    task = asyncio.ensure_future(self._let_go(client, thread_id, "" if finished else turn_id))
                    task.add_done_callback(lambda t: t.cancelled() or t.exception())
                except RuntimeError:
                    pass  # the event loop is already shutting down
            self.timing.mark_done()

    @staticmethod
    async def _let_go(client: CodexClient, thread_id: str, running_turn: str) -> None:
        """Stop a turn that still runs (Esc twice, a new utterance, an error),
        then unsubscribe: Codex keeps every thread this connection follows in
        memory, with its screenshot, and the connection lasts as long as the
        brain. A Codex that does not know the request refuses it, and nothing
        changes."""
        if running_turn:
            with contextlib.suppress(ProviderError):
                await client.request("turn/interrupt", {"threadId": thread_id, "turnId": running_turn}, timeout=5)
        await client.request("thread/unsubscribe", {"threadId": thread_id}, timeout=5)

    @staticmethod
    async def _deny(client: CodexClient, msg: dict) -> None:
        method = msg.get("method")
        if method in _V2_APPROVALS:
            await client.reply(msg, {"decision": "cancel"})
        elif method in _V1_APPROVALS:
            await client.reply(msg, {"decision": "abort"})
        else:
            await client.reply(msg, error={"code": -32601, "message": "not supported by Freefall"})


def create(model: str, config: Any) -> ChatGPTProvider:
    data_dir = Path(getattr(config, "data_dir", "") or Path.home() / ".freefall").expanduser()
    return ChatGPTProvider(
        model,
        codex_bin=find_codex(config),
        workdir=str(data_dir / "chatgpt-workdir"),
        effort=getattr(config, "codex_effort", "low"),
    )
