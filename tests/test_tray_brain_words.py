"""A brain the Windows tray app started names that app's own Settings window.

It told a first-time user to run setx in a terminal, to open "Settings > Models" or
"Settings > Voice", which the tray does not have, or only "See Settings". The tray sets
FREEFALL_TRAY on its brain (clients/windows/src/bin/tray.rs). Offline throughout.
"""

import asyncio
from pathlib import Path

import pytest
from test_firstrun import _clear_keys, _send, _session
from test_missing_key_544 import SPEECH, _next_error

from freefall.audio import local_speech
from freefall.cli import serve_notes
from freefall.config import TRAY_ENV, Config
from freefall.providers._http import model_not_found_hint
from freefall.providers.base import ProviderError, next_step
from freefall.server.dispatch import MissingKey

PLANNER = "openrouter:anthropic/claude-haiku-5.5"


@pytest.fixture
def tray(monkeypatch):
    _clear_keys(monkeypatch)
    monkeypatch.setenv(TRAY_ENV, "1")


def _spoken(cfg):
    async def run():
        async with _session(cfg, "dry-run") as (ws, s):
            await s.listen(SPEECH)
            return (await _next_error(ws))["message"]

    return asyncio.run(run())


def test_the_tray_sets_the_variable_the_brain_reads():
    source = Path(__file__).parents[1] / "clients/windows/src/bin/tray.rs"
    assert f'cmd.env("{TRAY_ENV}", "1");' in source.read_text(encoding="utf-8")


def test_no_key_points_to_the_trays_settings(tray):
    async def run():
        async with _session(Config(provider=PLANNER, decider="local"), "dry-run") as (ws, _):
            await _send(ws, "input.text.append", text="describe my screen")
            return await _next_error(ws)

    err = asyncio.run(run())
    assert err["code"] == "missing_key"
    assert err["message"] == (
        "No key for OpenRouter. Open Settings from the Freefall tray icon, enter the planner model "
        "and its API key, then press Save."
    )


def test_the_start_notes_point_there_too(tray, monkeypatch):
    monkeypatch.setattr("freefall.cli.sys.platform", "win32")
    text = "\n".join(serve_notes(Config(provider=PLANNER, decider="local")))
    assert "enter the planner model and its API key, and press Save" in text
    assert "such as whisper:small" in text
    assert "environment variables" not in text and "Settings >" not in text


@pytest.mark.parametrize("status", [401, 403])
def test_a_rejected_key_points_there(tray, status):
    step = next_step(ProviderError("x", status=status))
    assert step == "Enter the key again in Settings (Freefall tray icon) and press Save."


def test_talk_without_a_speech_model_says_what_to_enter(tray):
    message = _spoken(Config(provider=PLANNER, decider="local", stt="off"))
    assert message.startswith("Talk has no speech model it can use.") and "whisper:small" in message
    assert "Settings >" not in message


def test_talk_with_a_model_not_downloaded_gives_the_command(tray, monkeypatch):
    monkeypatch.setattr(local_speech.sys, "platform", "win32")
    monkeypatch.setattr(local_speech, "python_supported", lambda: True)
    monkeypatch.setattr(local_speech, "runtime_available", lambda: True)
    monkeypatch.setattr(local_speech, "installed", lambda spec: False)
    monkeypatch.setattr(local_speech, "_model", None)
    message = _spoken(Config(provider=PLANNER, decider="local", stt="whisper:small"))
    assert message == (
        "The speech model whisper:small is not downloaded. In a terminal, run: "
        "freefall speech-model install whisper:small"
    )


def test_talk_without_the_local_whisper_server_stays_short(tray, monkeypatch):
    async def no_server(self, pcm, rate):
        raise local_speech.LocalSpeechError("No local Whisper server. See Settings.", "long text for another app")

    monkeypatch.setattr("freefall.audio.stt.LocalWhisper.transcribe", no_server)
    message = _spoken(Config(provider=PLANNER, decider="local", stt="whisper-local"))
    assert message == "No local Whisper server. See Settings."


def test_a_model_the_server_does_not_have(tray):
    hint = model_not_found_hint("openrouter:nope")
    assert "Settings (Freefall tray icon), as openrouter:<model name>" in hint
    assert "Settings >" not in hint and "config.toml" not in hint


def test_control_other_brains_keep_their_words(monkeypatch):
    _clear_keys(monkeypatch)
    monkeypatch.delenv(TRAY_ENV, raising=False)
    assert "setx OPENROUTER_API_KEY" in str(MissingKey("openrouter", "OPENROUTER_API_KEY", "windows"))
    assert next_step(ProviderError("x", status=401)).startswith("Re-enter the key in Settings > Models")
    message = _spoken(Config(provider=PLANNER, decider="local", stt="off"))
    assert message == "Pick a speech model in Settings > Voice."
