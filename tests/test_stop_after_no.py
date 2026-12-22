"""People say "No, stop!" or "Wait, stop!" when Freefall does the wrong thing.
That ends the running task, like "stop" alone."""

import pytest
from brain_host import as_brain_host
from test_voice_e2e import FIRST, RECORDED, finished, local, offline, paused, whisper, wire  # noqa: F401

from freefall.audio.utterance import is_stop


@pytest.mark.parametrize(
    "said",
    [
        "No, stop.",
        "No, no, stop!",
        "Nope, stop it.",
        "Wait, stop!",
        "Wait, no, cancel that.",
        "Hold on, stop.",
        "Oh, stop.",
        "Just stop.",
        "Okay, just stop, please.",
        "Stop right now!",
        "Non, arrête !",
        "Attends, arrête.",
        "Nein, stopp!",
        "Warte, hör auf.",
        "No, para.",
        "Espera, para.",
        "Нет, стоп!",
    ],
)
def test_a_stop_after_no_or_wait_is_a_stop(said):
    assert is_stop(said)


@pytest.mark.parametrize(
    "said",
    [
        "No.",
        "Wait.",
        "Oh no.",
        "No, stop the timer",
        "Wait, open the stopwatch",
        "Just stop the music",
        "No, type stop",
        "Don't stop.",
        "No pare.",  # Spanish: do not stop
        "No parar.",
        "No, no parar.",
        "Não pare.",  # Portuguese: do not stop
        "No cancele.",
        "لا توقف",  # Arabic: do not stop
        "Stop right now and then",
    ],
)
def test_a_request_or_do_not_stop_is_not_a_stop(said):
    assert not is_stop(said)


@pytest.mark.parametrize("said", ["Stop.", "No, stop.", "Wait, stop!"])
def test_nothing_more_goes_out_after_it(said, offline, whisper, monkeypatch):  # noqa: F811
    as_brain_host(monkeypatch, "macos")
    whisper.text = RECORDED["en_open_type"]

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
        assert c.lines == [FIRST]
        assert c.of("task.updated")[-1]["state"] == "stopped"
        assert c.of("error") == []

    wire(local("en"), body, monkeypatch)
