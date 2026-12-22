"""Exercise doctor with a redirected Windows stream and offline probes."""

from contextlib import redirect_stdout
from io import BytesIO, TextIOWrapper
from types import SimpleNamespace

import pytest

from freefall import cli, datadir
from freefall.capture import displays
from freefall.config import Config
from freefall.types import DisplayGeometry


@pytest.fixture
def doctor(monkeypatch):
    cfg = Config(provider="lmstudio:demo", decider="local", stt="fake", key_envs={})

    async def local_servers(config):
        return [("ollama", "not running"), ("lmstudio", "reachable (1 models)")]

    monkeypatch.setattr(cli, "load_config", lambda *_: cfg)
    monkeypatch.setenv("COLUMNS", "100")
    monkeypatch.setattr(datadir, "report", lambda _: ["\nData folder: demo", "  nothing stored yet"])
    monkeypatch.setattr(cli, "_perm_checks", lambda: [])
    monkeypatch.setattr(displays, "list_displays", lambda: [DisplayGeometry(1, 0, 0, 1280, 720, 1)])
    monkeypatch.setattr(displays, "cursor_position", lambda: (0, 0))
    monkeypatch.setattr(cli, "_local_servers", local_servers)
    monkeypatch.setattr(cli, "app_selection", lambda: (None, None))
    monkeypatch.setattr(cli, "_port_open", lambda *_: False)
    monkeypatch.setattr(cli, "agent_accounts_check", lambda: [])
    monkeypatch.setattr(cli, "chatgpt_plan_check", lambda cfg: ("not used", None))
    return cfg


def report(encoding, *args):
    buf = BytesIO()
    with TextIOWrapper(buf, encoding=encoding) as out, redirect_stdout(out):
        assert cli.main(["doctor", *args]) == 0
        assert out.errors == "strict"
        out.flush()
        return buf.getvalue().decode(encoding)


@pytest.mark.parametrize("encoding, shown", [("cp1252", r"café-\u6a21\u578b"), ("utf-8", "café-模型")])
def test_redirected_doctor_keeps_the_selected_model_and_fix(doctor, encoding, shown):
    doctor.provider = "ollama:café-模型"
    text = report(encoding)
    assert f"Configured: provider=ollama:{shown}" in text
    assert f"Selected model: ollama:{shown} (needs no key)" in text
    assert f"1. The configured model ollama:{shown}" in text
    assert "ollama serve" in text and "All good" not in text
    assert doctor.provider == "ollama:café-模型"


def test_redirected_doctor_finishes_after_a_unicode_ping(doctor, monkeypatch):
    async def ping(spec, cfg):
        assert spec == cfg.provider
        return True, "ok, reply '你好'"

    monkeypatch.setattr(cli, "_ping", ping)
    text = report("cp1252", "--ping", "--ping-spec", doctor.provider)
    assert r"ok, reply '\u4f60\u597d'" in text
    assert "ChatGPT plan: not used" in text
    assert "All good" in text


def test_redirected_doctor_reports_failed_pings_and_agent_status(doctor, monkeypatch):
    async def ping(spec, cfg):
        return False, "FAIL 模型"

    monkeypatch.setattr(cli, "_ping", ping)
    monkeypatch.setattr(cli, "agent_accounts_check", lambda: ["account 你好"])
    text = report("cp1252", "--ping", "--ping-spec", doctor.provider)
    assert r"FAIL \u6a21\u578b" in text
    assert r"account \u4f60\u597d" in text
    assert f"Check the ping results above for {doctor.provider}" in text
    assert "All good" not in text


def test_doctor_reports_display_errors_even_when_stdout_has_no_encoding(doctor, monkeypatch):
    def unavailable():
        raise OSError("屏幕")

    monkeypatch.setattr(displays, "list_displays", unavailable)
    buf = BytesIO()
    with TextIOWrapper(buf, encoding="ascii", write_through=True) as out:
        with redirect_stdout(SimpleNamespace(write=out.write, flush=out.flush, encoding=None)):
            assert cli.main(["doctor"]) == 0
        assert rb"\u5c4f\u5e55" in buf.getvalue().partition(b"To fix")[2]
        assert b"ChatGPT plan: not used" in buf.getvalue()


def test_redirected_doctor_preserves_wrapped_data_folder_lines(doctor, monkeypatch):
    monkeypatch.setenv("COLUMNS", "40")
    monkeypatch.setattr(
        datadir, "report", lambda _: ["\nData folder: café", "  saved model list for the local server 模型"]
    )
    original = report("utf-8")
    lines = original.splitlines()
    assert lines[lines.index("  saved model list for the local server") + 1] == "    模型"
    assert report("cp1252") == original.encode("cp1252", errors="backslashreplace").decode("cp1252")
