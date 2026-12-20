"""Gemini's generated Select All shortcut belongs to the client keyboard."""

import asyncio
from types import SimpleNamespace

import pytest

from brain_host import SYS_PLATFORM, as_brain_host
from freefall.config import Config
from freefall.providers import Message, gemini_computer_use
from freefall.server.session import Session


@pytest.mark.parametrize(
    ("host", "platform", "shortcut"),
    [
        ("windows", "windows", "ctrl+a"),
        ("linux", "linux", "ctrl+a"),
        ("macos", "macos", "cmd+a"),
        ("windows", None, "ctrl+a"),
        ("macos", None, "cmd+a"),
    ],
)
def test_clear_before_typing_uses_the_session_keyboard(monkeypatch, host, platform, shortcut):
    async def events(*args, **kwargs):
        call = {"name": "type_text_at", "args": {"text": "new", "clear_before_typing": True}}
        yield {"candidates": [{"content": {"parts": [{"functionCall": call}]}}]}

    as_brain_host(monkeypatch, host)
    # The adapter used to read sys.platform directly, treating Linux as macOS.
    monkeypatch.setattr(gemini_computer_use, "sys", SimpleNamespace(platform=SYS_PLATFORM[host]), raising=False)
    monkeypatch.setattr(gemini_computer_use, "sse_json", events)
    monkeypatch.setattr(Config, "api_key", lambda *_: "offline")

    async def commands():
        session = Session(Config(provider="gemini-computer-use:test", decider="fake"))
        try:
            client = {"platform": platform} if platform else {}
            await session.create({"mode": "dry-run", **client})
            provider = session.brain(planning=True).provider
            return [line.strip() async for line in provider.stream([Message("user", "replace the text")])]
        finally:
            session.tasks.close()

    assert asyncio.run(commands()) == [f"press {shortcut}", "press delete", 'type "new"']
