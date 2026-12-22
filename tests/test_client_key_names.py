"""The Windows and Linux clients know fewer key names than the brain. A key line
goes out under a name they read, and means the key the brain checked.

Fake planner and client: no real key.
"""

import asyncio
import re
from pathlib import Path

import pytest

from freefall.act.keys import ALIASES, KEY_CODES, normalize_key
from freefall.commands import Rejected, parse_line
from freefall.providers.fake import FakeProvider
from freefall.server.dispatch import wire_line

from brain_host import as_brain_host
from test_server import client, send, until

CLIENTS = Path(__file__).parents[1] / "clients"


def codes(platform):
    """The client's own table: key name to key code."""
    source = {"windows": "windows/src/keys.rs", "linux": "linux/src/keysyms.rs"}[platform]
    table = (CLIENTS / source).read_text(encoding="utf-8").partition("const NAMED")[2].partition("];")[0]
    return dict(re.findall(r'\("(\w+)", (0x\w+)\)', table))


@pytest.mark.parametrize("platform", ["windows", "linux"])
@pytest.mark.parametrize("verb", ["press", "hold", "release"])
def test_every_name_the_brain_reads_reaches_the_client_as_that_key(monkeypatch, platform, verb):
    as_brain_host(monkeypatch, platform)
    known = codes(platform)
    assert len(known) > 20
    for name in sorted({*KEY_CODES, *ALIASES} - {"fn", "+", "plus"}):
        cmd, key = parse_line(f"{verb} {name}"), normalize_key(name)
        if isinstance(cmd, Rejected):
            assert name in ",;`", name  # punctuation that is no key line when it stands alone
            continue
        sent = wire_line(cmd, platform).partition(" ")[2]
        if len(key) == 1 or re.fullmatch(r"f\d+", key):
            assert sent == key, name
        else:
            assert known[sent] == known[key], name


@pytest.mark.parametrize(
    ("line", "sent"),
    [
        ("press del", "press forwarddelete"),
        ("press Shift + Del", "press shift+forwarddelete"),
        ("press ctrl+a", "press ctrl+a"),
        ("press ctrl+pgdn", "press ctrl+pagedown"),
        ("press ctrl++", "press ctrl++"),
        ("press ctrl+plus", "press ctrl++"),
        ("press plus", "press plus"),
        ("key enter", "press enter"),
        ("hold arrowdown", "hold down"),
        ("hold mouse right", "hold mouse right"),
        ("release mouse", "release mouse"),
        ("release all", "release all"),
        ('type "press del"', 'type "press del"'),
    ],
)
def test_the_line_that_goes_out(monkeypatch, line, sent):
    as_brain_host(monkeypatch, "windows")
    assert wire_line(parse_line(line), "windows") == wire_line(parse_line(line), "linux") == sent
    assert wire_line(parse_line(line), "macos") == line  # that client reads every name itself


@pytest.mark.parametrize(
    ("line", "sent"),
    [("press del", "forwarddelete"), ("press delete", "forwarddelete"), ("press backspace", "backspace")],
)
def test_a_task_presses_the_key_the_model_wrote(monkeypatch, line, sent):
    as_brain_host(monkeypatch, "windows")
    planner = FakeProvider(script=[line + "\n", 'done "ok"'])
    monkeypatch.setattr("freefall.server.session.get_provider", lambda *_: planner)
    assert first_line(monkeypatch, "press the key") == f"press {sent}"


@pytest.mark.parametrize(
    ("said", "key"),
    [("press backspace", "backspace"), ("press delete", "forwarddelete"), ("press pgdn", "pagedown")],
)
def test_a_spoken_key_is_the_key_that_was_said(monkeypatch, said, key):
    as_brain_host(monkeypatch, "windows")
    assert first_line(monkeypatch, said) == f"press {key}"


def first_line(monkeypatch, request):
    async def run():
        async with client(decider="fake", platform="windows") as (ws, s):
            s.cfg.risk_check = "off"
            await send(ws, "input.text.append", text=request)
            async with asyncio.timeout(6):
                c = (await until(ws, "computer.commands"))["cmds"][0]
            await send(ws, "computer.command.results", results=[dict(cmd_id=c["cmd_id"], at=1, ok=True)])
            return c["line"]

    return asyncio.run(run())
