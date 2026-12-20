"""A model can write a number in another script's digits: `click ٤١٤ ٣٨٤`
(Arabic-Indic) or fullwidth `move １２ ３４`. The brain's parser reads them,
as Python's int and float do, and the gate checks the numbers it read. The
line then went to the client as written, and the clients read only 0-9: the
Swift parser's float conversion and the Rust client's parser both refuse
it, so a line the brain accepted failed on every client.

A pointer or wait line that is not ASCII now goes out in its canonical form,
with the numbers the brain parsed. Text lines keep their text, and ASCII
lines go out exactly as written. The parsers and the parity fixture they
share with the Rust port are unchanged.

The app's brain over real WebSocket frames, with a stand-in planner and a
test client; no model, network or real input.
"""

import asyncio
import json

import pytest
from brain_host import as_brain_host
from test_background_recovery import planner
from test_server import ack, client, send

from freefall.commands import parse_line

AR = str.maketrans("0123456789", "٠١٢٣٤٥٦٧٨٩")  # Arabic-Indic digits
FW = str.maketrans("0123456789", "０１２３４５６７８９")  # fullwidth digits


def sent_lines(monkeypatch, lines):
    """The lines the client receives when the planner writes `lines` in one
    turn and then finishes."""
    as_brain_host(monkeypatch, "macos")
    planner(monkeypatch, [lines, ['done "ok"']], [])

    async def run():
        async with client("background", platform="macos") as (ws, s):
            s.cfg.provider = "openrouter:test/planner"
            s.cfg.max_turns = 3
            s.cfg.app_response_timeout_s = 0.05
            await send(ws, "input.text.append", text="click the button")
            got = []
            async with asyncio.timeout(20):
                while True:
                    msg = json.loads(await ws.recv())
                    kind, data = msg["type"], msg["data"]
                    if kind == "computer.commands":
                        for c in data["cmds"]:
                            got.append(c["line"])
                            await ack(ws, c)
                    elif kind == "task.updated" and data.get("state") in ("done", "stopped"):
                        return got

    return asyncio.run(run())


def test_a_click_in_arabic_indic_digits_reaches_the_client_in_ascii(monkeypatch):
    line = "click 41 38".translate(AR)
    assert sent_lines(monkeypatch, [line]) == ["click 41 38 left", 'done "ok"']


def test_fullwidth_digits_and_a_wait_reach_the_client_in_ascii(monkeypatch):
    lines = ["move 12 34".translate(FW), "wait 500".translate(AR), "drag 10 20 30 40".translate(AR)]
    assert sent_lines(monkeypatch, lines) == ["move 12 34", "wait 500", "drag 10 20 30 40", 'done "ok"']


def test_control_ascii_and_text_lines_go_out_as_written(monkeypatch):
    """Typed text keeps its digits, whatever their script."""
    typed = 'type "' + "123".translate(AR) + '"'
    lines = ["click 10 20", typed, "click(30, 40)"]
    assert sent_lines(monkeypatch, lines) == ["click 10 20", typed, "click 30, 40", 'done "ok"']


@pytest.mark.parametrize(
    "line, wire",
    [
        ("move 12 34", "move 12 34"),
        ("double 12 34", "double 12 34"),
        ("click 500 500 right", "click 500 500 right"),
        ("drag 1 2 3 4", "drag 1 2 3 4"),
        ("scroll 500 500 0 -3", "scroll 500 500 0 -3"),
        ("inspect 1 1 10 10", "inspect 1 1 10 10"),
        ("copy 1 1 10 10", "copy 1 1 10 10"),
        ("wait 250", "wait 250"),
    ],
)
@pytest.mark.parametrize("digits", [AR, FW], ids=["arabic-indic", "fullwidth"])
def test_every_pointer_and_wait_line_goes_out_with_the_numbers_the_brain_read(line, wire, digits):
    from freefall.server.dispatch import wire_line

    cmd = parse_line(line.translate(digits), width=1001, height=1001)
    assert cmd is not None and not hasattr(cmd, "reason")
    assert wire_line(cmd) == wire
    assert wire_line(parse_line(line, width=1001, height=1001)) == line  # ASCII: as written


def test_a_point_label_keeps_its_text():
    from freefall.server.dispatch import wire_line

    cmd = parse_line('point 10 20 "هنا ١"'.translate(AR), width=1001, height=1001)
    assert wire_line(cmd) == 'point 10 20 "هنا ١"'
