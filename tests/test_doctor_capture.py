"""Doctor checks Windows capture options without opening a capture backend."""

from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from freefall import cli
from freefall.capture import backends, displays
from freefall.types import DisplayGeometry


@pytest.mark.parametrize(
    "platform, options, config, problem",
    [
        ("win32", ["--capture-backend", "sck"], "", "--capture-backend mss"),
        ("win32", ["--exclude-app", "example.app"], "", "--exclude-app"),
        ("win32", [], 'exclude_bundle_ids = ["example.app"]', "exclude_bundle_ids"),
        ("win32", [], "", None),
        ("win32", ["--capture-backend", "mss"], "exclude_bundle_ids = []", None),
        ("darwin", ["--capture-backend", "sck", "--exclude-app", "example.app"], "", None),
    ],
)
def test_doctor_capture_options(monkeypatch, tmp_path, capsys, platform, options, config, problem):
    def unexpected(*args, **kwargs):
        pytest.fail("doctor must not start capture")

    for module in (cli, backends):
        monkeypatch.setattr(module, "sys", SimpleNamespace(platform=platform))
    monkeypatch.setattr(backends, "MSSBackend", unexpected)
    monkeypatch.setattr(backends, "SCKBackend", unexpected)
    monkeypatch.setattr(displays, "list_displays", lambda: [DisplayGeometry(1, 0, 0, 640, 480)])
    monkeypatch.setattr(displays, "cursor_position", lambda: (0, 0))
    monkeypatch.setattr(cli, "_perm_checks", lambda: [("Screen capture", "ok", "ready")])
    monkeypatch.setattr(cli, "app_selection", lambda: (None, None))
    monkeypatch.setattr(cli, "_port_open", lambda *_: False)
    monkeypatch.setattr(cli, "agent_accounts_check", lambda: [])
    monkeypatch.setattr(cli, "_local_servers", AsyncMock(return_value=[("ollama", "reachable (1 models)")]))
    for name in ("voice_check", "pointer_check", "chatgpt_plan_check"):
        monkeypatch.setattr(cli, name, lambda _: ("off", None))
    monkeypatch.delenv("FREEFALL_PROVIDER", raising=False)
    monkeypatch.delenv("FREEFALL_EXCLUDE_BUNDLE_IDS", raising=False)
    path = tmp_path / "capture.toml"
    path.write_text(f'provider = "fake:demo"\ndecider = "local"\n{config}\n', encoding="utf-8")
    assert cli.main(["doctor", "--config", str(path), *options]) == 0
    output = capsys.readouterr().out
    row = next(line for line in output.splitlines() if "Screen capture" in line)
    if problem:
        assert "All good" not in output and "unsupported" in row
        assert "To fix (1)" in output and problem in output
        assert "example.app" not in output
    else:
        assert "All good" in output and "ok" in row
