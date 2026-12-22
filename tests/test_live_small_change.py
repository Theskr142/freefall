"""A number on the screen that changes has to reach Live's model. Two copies of
the screen 160 pixels wide were compared, where a changed digit is averaged
away. Drawn with the font that comes with Pillow and saved as JPEG, as a client
saves it. Offline: no window, no capture, no model, simulated time."""

import array
import asyncio
from functools import cache
from io import BytesIO
from types import SimpleNamespace
from unittest.mock import Mock

import pytest
from PIL import Image, ImageDraw, ImageFont

from freefall.live import agent as live
from freefall.live.fake import FakeLiveBackend
from freefall.types import Frame

FULL_HD, LAPTOP = (1920, 1080), (1366, 768)
PLACES = [(203 + 4 * (i % 3), 151 + 4 * (i // 3)) for i in range(9)]
SPEECH = array.array("h", [4000, -4000] * 240).tobytes()


@cache
def saved(text, size=FULL_HD, px=14, at=(900, 500), dark=False, box=None, fill=None):
    im = Image.new("RGB", size, "#202020" if dark else "#ffffff")
    d = ImageDraw.Draw(im)
    d.text(at, text, font=ImageFont.load_default(px), fill="#ffffff" if dark else "#1a1a1a")
    if box:
        d.rectangle(box, fill=fill)
    out = BytesIO()
    im.save(out, "JPEG", quality=70)
    return out.getvalue()


def screen(*args, **more):
    return Image.open(BytesIO(saved(*args, **more))).convert("RGB")


def diff(before, after):
    frac, box = live.diff_box(before, after)[:2]
    return frac, box


def covers(box, x0, y0, x1, y1):
    return box[0] <= x0 and box[1] <= y0 and box[2] >= x1 and box[3] >= y1


@pytest.mark.parametrize("size", [FULL_HD, LAPTOP], ids=["1920x1080", "1366x768"])
@pytest.mark.parametrize("px", [14, 20])
@pytest.mark.parametrize(
    "before, after", [("4", "5"), ("2 guests", "3 guests"), ("$12.00", "$24.00"), ("10:41", "10:42"), ("45%", "46%")]
)
def test_a_changed_number_is_noticed(before, after, px, size):
    for i, at in enumerate(PLACES):
        pair = [screen(text, size, px, at, dark=bool(i % 2)) for text in (before, after)]
        assert diff(*pair)[1] is not None, f"not noticed at {at}"


def test_the_box_is_where_the_number_is():
    _, box = diff(screen("4"), screen("5"))
    assert box and 895 <= box[0] and box[2] <= 915 and 495 <= box[1] and box[3] <= 525


def test_a_bigger_change_elsewhere_does_not_hide_the_number():
    """OpenAI's Live gets only the part in this box."""
    banner = (100, 100, 500, 200)
    _, box = diff(screen("4", box=banner, fill="#0067c0"), screen("5", box=banner, fill="#c00000"))
    assert covers(box, 110, 110, 490, 190) and covers(box, 902, 506, 906, 510)


def test_the_same_picture_is_no_change():
    assert diff(screen("4"), screen("4")) == (0.0, None)


@pytest.mark.parametrize("dark", [False, True])
def test_a_blinking_caret_is_still_no_change(dark):
    caret = dict(box=(980, 500, 980, 516), fill="#ffffff" if dark else "#000000")
    assert diff(screen("Write here", dark=dark), screen("Write here", dark=dark, **caret))[1] is None


def test_a_pale_row_under_the_pointer_is_still_no_change():
    assert diff(screen("Mail"), screen("Mail", box=(200, 700, 900, 730), fill="#f3f3f3"))[1] is None


def test_a_dialog_and_another_size_are_noticed_as_before():
    frac, box = diff(screen("Mail"), screen("Mail", box=(600, 600, 1200, 1000), fill="#d0d0d0"))
    assert 0.1 < frac < 0.13 and covers(box, 610, 610, 1190, 990)
    assert diff(screen("4", LAPTOP), screen("4")) == (1.0, (0, 0, 1920, 1080))
    assert diff(None, screen("4", LAPTOP)) == (1.0, (0, 0, 1366, 768))


# ------------------------------------------------- how often a picture goes out
def pictures(monkeypatch, shows, until, *, each_second=lambda agent, t: None, talks_at=None):
    """Live's picture loop with a client that sends one a second: [(when, what
    it showed)] of those that went to the model."""
    now, frames, sent, talked = [0.0], [], [], []

    def push():
        while len(frames) <= now[0]:
            t = len(frames)
            each_second(agent, t)
            frames.append(Frame(saved(shows(t), (1280, 720)), 1280, 720, float(t), seq=t + 1))

    async def sleep(seconds):
        now[0] += max(seconds, 1e-3)
        if now[0] >= until:
            raise asyncio.CancelledError
        if talks_at is not None and now[0] >= talks_at and not talked:
            talked.append(now[0])
            for pcm in (SPEECH, None):
                agent.audio_q.put_nowait(pcm)
            await agent._audio()
        push()

    async def wait_for(wanted, timeout=5):
        while not wanted(frames[-1]):
            await sleep(0.05)
        return frames[-1]

    async def send_frame(frame, note=""):
        sent.append((now[0], shows(frame.seq - 1)))
        return True

    session = Mock(frames_held=None, frame_hold=lambda f: None)
    session.clock.now = lambda: now[0]
    session.ring = SimpleNamespace(wait_for=wait_for, newest=lambda: frames[-1])
    backend = FakeLiveBackend()
    backend.send_frame = send_frame
    agent = live.LiveAgent(session, backend, None, None)
    push()
    monkeypatch.setattr(live, "asyncio", SimpleNamespace(sleep=sleep, CancelledError=asyncio.CancelledError))
    monkeypatch.setattr(live, "time", SimpleNamespace(monotonic=lambda: now[0]))
    with pytest.raises(asyncio.CancelledError):
        asyncio.run(agent._frames())
    return sent


def clock(t):
    return f"10:41:{t % 60:02}"


def rest(agent, t):
    pass


def noise(agent, t):
    agent.last_voice_t = float(t)


def long_task(agent, t):
    agent.tasks.add(object())


@pytest.mark.parametrize("busy, most", [(rest, 13), (noise, 16), (long_task, 16)])
def test_a_ticking_clock_does_not_send_every_second(monkeypatch, busy, most):
    """About every five seconds. A few digits, like 07 to 08, are large enough
    for the first look, and those keep the usual pace."""
    assert 10 <= len(pictures(monkeypatch, clock, 60, each_second=busy)) <= most


@pytest.mark.parametrize("at", [6, 7, 11])
@pytest.mark.parametrize("busy, late", [(rest, 3), (noise, 0), (long_task, 0)])
def test_a_dialog_does_not_wait_behind_a_ticking_clock(monkeypatch, busy, late, at):
    dialog = "\n".join(["W" * 90] * 30)
    sent = pictures(monkeypatch, lambda t: clock(t) + (dialog if t >= at else ""), 20, each_second=busy)
    assert next(when for when, text in sent if "W" in text) - at <= late + 0.2


def test_the_last_number_arrives_also_when_nobody_talks(monkeypatch):
    sent = pictures(monkeypatch, lambda t: str(min(t, 4)), 20)
    assert [text for _, text in sent] == ["0", "4"] and sent[1][0] < 5.2


def test_a_number_that_changes_later_goes_out_at_once(monkeypatch):
    [first, (when, text)] = pictures(monkeypatch, lambda t: "4" if t < 10 else "5", 20)
    assert text == "5" and when < 10.2


def test_after_a_step_of_live_it_goes_out_at_once(monkeypatch):
    def step(agent, t):
        if t == 2:
            agent.last_tool_t = 2.0

    sent = pictures(monkeypatch, lambda t: "4" if t < 2 else "5", 10, each_second=step)
    assert [text for _, text in sent] == ["4", "5"] and sent[1][0] < 2.2


def test_when_the_user_starts_to_talk_it_goes_out_at_once(monkeypatch):
    sent = pictures(monkeypatch, lambda t: "4" if t < 2 else "5", 10, talks_at=3.5)
    assert [text for _, text in sent] == ["4", "5"] and 3.5 <= sent[1][0] < 3.7


def test_a_large_change_keeps_its_pace(monkeypatch):
    sent = pictures(monkeypatch, lambda t: "\n".join(["W" * 90] * (t % 2 * 30)), 31)
    assert len(sent) == 11
