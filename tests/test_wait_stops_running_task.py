"""While a task runs, "wait" or "that's enough" can only mean stop: anything
else that is said then is refused as busy. When nothing runs it is a request."""

import asyncio

import pytest
from brain_host import as_brain_host
from test_server import client, send, until
from test_voice_e2e import FIRST, RECORDED, finished, local, offline, paused, whisper, wire  # noqa: F401

from freefall.server.session import _means_stop_now


@pytest.mark.parametrize(
    "said",
    [
        "Wait.",
        "Wait, wait!",
        "Hold on.",
        "No, no, no!",
        "Oh no, wait!",
        "Pause.",
        "Please pause.",
        "Okay, that's enough.",
        "That is enough",
        "Enough!",
        "Stop typing.",
        "Stop doing that!",
        "Wait, stop clicking.",
        "Stop right there.",
        "Hold on a second.",
        "Just wait a minute.",
        "No, stop!",
        "Oh, stop!",
        "Just stop.",
        "No, stop it.",
        "Stop, stop, stop, stop.",
        "Stop everything.",
        "Stop the task.",
        "Stop what you're doing.",
        "Stop this.",
    ],
)
def test_phrases_that_mean_stop_during_a_task(said):
    assert _means_stop_now(said)


@pytest.mark.parametrize(
    "said",
    [
        "",
        "No.",
        "Okay.",
        "Please.",
        "Don't stop.",
        "Don't wait.",
        "Do not stop it.",
        "Stop after the third line.",
        "Stop the timer.",
        "Wait for the page to load.",
        "Wait until it is done, then stop typing.",
        "Pause the music.",
        "That's enough for the first page, open the next one.",
        "Type wait.",
    ],
)
def test_other_sentences_do_not(said):
    assert not _means_stop_now(said)


@pytest.mark.parametrize("said", ["Wait!", "That's enough.", "Stop typing.", "No, stop!", "Stop after the third line."])
def test_the_running_task_ends(said, offline, whisper, monkeypatch):  # noqa: F811
    as_brain_host(monkeypatch, "macos")
    whisper.text = RECORDED["en_open_type"]
    stops = "after" not in said

    async def body(c, created, planner):
        c.hold.clear()  # the first command is out and not confirmed yet
        await c.speak("en_open_type")
        await c.wait(lambda e: e["type"] == "computer.commands")
        mark = len(c.events)
        whisper.text = said
        await c.speak("en_stop")
        await c.wait(lambda e: paused(e) or e["type"] == "error", start=mark)
        c.hold.set()
        await c.wait(finished, 10, mark)
        await c.settle()
        assert (c.lines == [FIRST]) is stops
        assert (c.of("task.updated")[-1]["state"] == "stopped") is stops
        assert (c.of("error") == []) is stops

    wire(local("en"), body, monkeypatch)


def test_when_nothing_runs_it_is_a_request(monkeypatch):
    async def run():
        async with client() as (ws, s):
            s.cfg.provider = "fake"
            await send(ws, "input.text.append", text="Wait.", spoken=True)
            assert (await until(ws, "task.updated"))["title"] == "Wait."

    asyncio.run(run())
