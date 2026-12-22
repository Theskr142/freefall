"""The answer to a step starts the next turn of Live's model. So it leaves
after the picture that shows what the step did, as in a typed task. Offline:
no window, no model, and a loop whose clock jumps to the next timer."""

import asyncio
import contextlib
import selectors
from io import BytesIO
from types import SimpleNamespace

import pytest
from PIL import Image

from freefall.capture.ring import FrameRing
from freefall.live import agent as live
from freefall.live.base import LiveEvent
from freefall.live.resolve import Found
from freefall.types import Frame

NEXT = 'click @"Next"'
DID_NEXT = ["click 100 100 (ok)"]


class Jump(selectors.DefaultSelector):
    """Waits for nothing: the time a wait would take is added to `now`."""

    now = 0.0

    def select(self, timeout=None):
        self.now += timeout or 0.0
        return super().select(0)


def in_no_time(main):
    selector = Jump()
    loop = asyncio.SelectorEventLoop(selector)
    loop.time = lambda: selector.now
    try:
        return loop.run_until_complete(main())
    finally:
        loop.close()


class Backend:
    name, burst_fps, prefers_crops, idle_s = "stand-in", 1.0, False, 0.0

    def __init__(self, now, duplex, max_fps, refuses):
        self.now, self.full_duplex, self.max_fps, self.refuses, self.log = now, duplex, max_fps, refuses, []

    async def send_frame(self, frame, note=""):
        if not self.refuses:
            self.log.append(("picture", round(self.now(), 2), frame.t))
        return not self.refuses

    async def send_tool_result(self, call_id, name, result):
        self.log.append((call_id, round(self.now(), 2), dict(result)))

    async def send_text(self, text):
        self.log.append(("note", round(self.now(), 2), text))

    async def close(self):
        pass


class Session:
    """An app that reacts `reacts` seconds after a click, and a client that
    sends a picture every second, at 0, 1, 2 ..."""

    platform, capabilities = None, ()

    def __init__(self, reacts=0.1, mode="background", held=None, pictures=True, click_s=0.05, posted=None, upload=0.0):
        self.now = asyncio.get_running_loop().time
        self.clock, self.ring = SimpleNamespace(now=self.now), FrameRing()
        self.mode, self.frames_held, self.reacts, self.pictures = mode, held, reacts, pictures
        self.click_s, self.posted, self.red, self.live, self.action_times = click_s, posted, 0, None, []
        self.upload = upload  # seconds a picture is on its way

    @contextlib.contextmanager
    def live_turn(self):
        yield True

    async def live_act(self, lines, *more, **named):
        for line in lines:
            if line.startswith("wait"):
                await asyncio.sleep(int(line.split()[1]) / 1000)
                continue
            began = self.now()
            asyncio.get_running_loop().call_later(self.reacts, self.change)
            await asyncio.sleep(self.click_s)
            if self.posted is not None:
                self.action_times.append({"decided_t": began, "posted_t": began + self.posted, "acked_t": self.now()})
        return [f"{line} (ok)" for line in lines]

    def change(self):
        self.red += 120

    async def emit(self, *args, **more):
        pass

    async def picture(self):
        out = BytesIO()
        Image.new("RGB", (320, 200), (self.red, 90, 90)).save(out, "JPEG")
        last = self.ring.newest()
        jpeg, at = out.getvalue(), self.now()
        await asyncio.sleep(self.upload)
        meta = {"client_ts": at + self.upload, "captured": at} if self.upload else {}
        self.ring.push(Frame(jpeg, 320, 200, self.now(), changed=last is None or last.jpeg != jpeg, meta=meta))

    async def client(self):
        while True:
            if self.pictures:
                await self.picture()
            await asyncio.sleep(1.0 - self.upload)


class Finder:
    async def find(self, what, wait_s=0):
        return Found(100, 100, what, "stand-in", 0.0)


def act(
    monkeypatch, *calls, then=None, during=None, at=2.3, duplex=False, max_fps=1.0, refuses=False, name="act", **session
):
    """What went to the model from `at` on, when it asks for `calls` at once.
    `during(agent, session)` goes on beside it, `then` happens 0.2 s later."""

    async def main():
        s = Session(**session)
        monkeypatch.setattr(live, "time", SimpleNamespace(monotonic=s.now))
        backend = Backend(s.now, duplex, max_fps, refuses)
        agent = s.live = live.LiveAgent(s, backend, Finder(), None)
        agent.loops = [asyncio.create_task(agent._frames()), asyncio.create_task(s.client())]
        await asyncio.sleep(at)
        backend.log.clear()
        if during:
            agent.loops.append(asyncio.create_task(during(agent, s)))
        for i, lines in enumerate(calls, 1):
            args = {"lines": lines} if name == "act" else {"text": "hello"}
            await agent._on_event(LiveEvent("tool_call", call_id=f"c{i}", name=name, args=args))
        await asyncio.sleep(0.2)
        if then:
            await then(agent, s)
        await asyncio.sleep(6)
        await agent.close()
        return backend.log

    return in_no_time(main)


def answers(log):
    return {call: (when, result) for call, when, result in log if call != "picture"}


@pytest.mark.parametrize("max_fps", [1.0, 0.5])
@pytest.mark.parametrize("reacts", [0.0, 0.1, 0.6])
def test_the_picture_of_the_step_goes_out_before_the_answer(monkeypatch, reacts, max_fps):
    log = act(monkeypatch, [NEXT], reacts=reacts, max_fps=max_fps)
    assert [what for what, *_ in log[:2]] == ["picture", "c1"]
    when, result = answers(log)["c1"]
    assert result == {"ok": True, "done": DID_NEXT} and when <= 3.05


def test_a_step_that_changes_nothing_says_so_after_a_second_and_a_half(monkeypatch):
    when, result = answers(act(monkeypatch, [NEXT], reacts=99))["c1"]
    assert result == {"ok": True, "done": DID_NEXT, "screen": live.NO_CHANGE}
    assert 3.8 <= when <= 3.9


@pytest.mark.parametrize(
    "more, says",
    [(dict(pictures=False), {"screen": live.NO_PICTURE}), (dict(refuses=True), {})],
    ids=["none came", "the service took none"],
)
def test_without_a_picture_it_does_not_say_that_nothing_changed(monkeypatch, more, says):
    when, result = answers(act(monkeypatch, [NEXT], **more))["c1"]
    assert result == {"ok": True, "done": DID_NEXT} | says and 3.8 <= when <= 3.9


def test_two_steps_in_one_turn_wait_side_by_side(monkeypatch):
    """Each has a second and a half from its own step on, never one after the other."""
    seen = answers(act(monkeypatch, [NEXT], [NEXT], reacts=99))
    assert 3.8 <= seen["c1"][0] <= seen["c2"][0] <= 3.95
    assert all(result["screen"] == live.NO_CHANGE for _, result in seen.values())


def test_one_picture_answers_two_steps(monkeypatch):
    log = act(monkeypatch, [NEXT], [NEXT])
    assert [what for what, *_ in log[:3]] == ["picture", "c1", "c2"]
    assert answers(log)["c2"][0] <= 3.05


def test_the_second_line_of_a_call_is_the_one_that_counts(monkeypatch):
    """The picture at 3.0 s is from between the two clicks."""
    log = act(monkeypatch, [NEXT, "wait 900", NEXT])
    assert [what for what, *_ in log[:3]] == ["picture", "picture", "c1"] and 4.0 <= answers(log)["c1"][0] <= 4.05


def test_a_step_that_did_something_is_not_told_as_nothing(monkeypatch):
    """The first click changed the screen, the second changed nothing."""

    async def one_page(agent, session):
        session.change = lambda: None

    log = act(monkeypatch, [NEXT, "wait 900", NEXT], then=one_page)
    assert "screen" not in answers(log)["c1"][1] and 4.7 <= answers(log)["c1"][0] <= 4.9


async def stop(agent, session):
    agent.cancel_tools()


async def talk(agent, session):
    await agent._on_event(LiveEvent("activity", active=True))


async def interrupt(agent, session):
    await agent._on_event(LiveEvent("interrupted"))


async def hold(agent, session):
    session.frames_held = ("the app is not sending the screen", session.now())


@pytest.mark.parametrize("duplex, then, error", [(False, stop, "stopped by the user"), (True, talk, live.BARGED_IN)])
def test_a_stop_ends_the_wait_and_the_answer_says_what_ran(monkeypatch, duplex, then, error):
    when, result = answers(act(monkeypatch, [NEXT], then=then, duplex=duplex))["c1"]
    assert result == {"ok": False, "error": error, "done": DID_NEXT} and when < 2.6


@pytest.mark.parametrize("then", [talk, interrupt, hold])
def test_the_wait_ends_when_the_user_talks_or_the_pictures_stop(monkeypatch, then):
    when, result = answers(act(monkeypatch, [NEXT], then=then))["c1"]
    assert result == {"ok": True, "done": DID_NEXT} and when < 2.6


async def taken_back(agent, session):
    """What Gemini sends when the user talks while a call has no answer."""
    await agent._on_event(LiveEvent("interrupted"))
    await agent._on_event(LiveEvent("tool_cancel", args={"ids": ["c1"]}))


@pytest.mark.parametrize("reacts", [0.1, 99])
def test_a_step_that_ran_is_told_when_the_service_drops_the_call(monkeypatch, reacts):
    log = act(monkeypatch, [NEXT], then=taken_back, reacts=reacts)
    ((_, when, note),) = [e for e in log if e[0] != "picture"]
    assert when < 2.6 and note.startswith("[Freefall note]") and DID_NEXT[0] in note


def test_nothing_is_told_about_a_dropped_call_that_did_nothing(monkeypatch):
    log = act(monkeypatch, ["wait 900"], then=taken_back)
    assert [e for e in log if e[0] != "picture"] == []


def test_the_microphone_ends_the_wait_before_the_service_drops_the_call(monkeypatch):
    async def voice_first(agent, session):
        agent.last_voice_t = session.now()
        await asyncio.sleep(0.15)
        await taken_back(agent, session)

    log = [e for e in act(monkeypatch, [NEXT], then=voice_first) if e[0] != "picture"]
    assert [what for what, *_ in log] == ["c1"] and log[0][2] == {"ok": True, "done": DID_NEXT}


def test_a_voice_that_goes_on_does_not_end_it(monkeypatch):
    """The end of what the user said before the step, or a noise all the time."""

    async def goes_on(agent, session):
        for _ in range(60):
            agent.last_voice_t = session.now()
            await asyncio.sleep(0.02)

    when, _ = answers(act(monkeypatch, [NEXT], during=goes_on))["c1"]
    assert 2.95 <= when <= 3.05


async def close(agent, session):
    await agent.close()


def test_a_closed_session_waits_for_nothing(monkeypatch):
    log = act(monkeypatch, [NEXT], then=close)
    assert all(when < 2.6 for _, when, _ in log)


@pytest.mark.parametrize("more", [dict(mode="dry-run"), dict(held=("minimized", 0.0))], ids=["dry run", "held"])
def test_no_wait_when_no_picture_can_show_it(monkeypatch, more):
    assert answers(act(monkeypatch, [NEXT], **more))["c1"][0] < 2.4


@pytest.mark.parametrize("line", ["wait 300", 'move @"Next"'])
def test_no_wait_after_a_rest_a_move_or_a_word(monkeypatch, line):
    when, result = answers(act(monkeypatch, [line]))["c1"]
    assert when <= 2.6 and "screen" not in result
    assert answers(act(monkeypatch, [], name="say"))["c1"][0] < 2.4


def test_a_change_during_a_rest_costs_nothing_more(monkeypatch):
    when, result = answers(act(monkeypatch, [NEXT, "wait 1500"]))["c1"]
    assert when <= 3.9 and "screen" not in result


def test_a_picture_from_before_the_word_that_it_ran_counts(monkeypatch):
    """The client clicked at 2.4 s and its picture came at 3.0 s, its answer
    at 3.3 s. Nothing moves after that."""
    log = act(monkeypatch, [NEXT], click_s=1.0, posted=0.1)
    when, result = answers(log)["c1"]
    assert when <= 3.35 and "screen" not in result


def test_a_picture_from_before_the_click_does_not_count(monkeypatch):
    """The user said yes to the click at 3.3 s. The picture at 3.0 s shows
    the screen before it."""
    log = act(monkeypatch, [NEXT], click_s=1.1, posted=1.0, reacts=1.2)
    assert [what for what, *_ in log[:2]] == ["picture", "c1"] and 4.0 <= answers(log)["c1"][0] <= 4.05


def test_a_picture_that_was_on_its_way_does_not_count(monkeypatch):
    """Taken at 3.0 s, clicked at 3.05 s, arrived at 3.2 s."""
    log = act(monkeypatch, [NEXT, "wait 650", NEXT], upload=0.2, posted=0.05)
    (_, first, _), (_, second, _), (_, answered, _) = log[:3]
    assert first < 3.3 and second > 4.0 and answered >= second
