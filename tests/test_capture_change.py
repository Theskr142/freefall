"""Offline Python capture with a small control on an otherwise idle screen."""

from types import SimpleNamespace

import pytest
from PIL import Image

from freefall.capture.capturer import Capturer
from freefall.capture.gate import ChangeGate, diff_score, encode_jpeg, thumbnail
from freefall.types import DisplayGeometry


def button(img, x, y):
    result = img.copy()
    result.paste((18, 99, 190), (x, y, x + 56, y + 24))
    return result


@pytest.mark.parametrize("size", [(640, 360), (1280, 720), (721, 1279), (1920, 1080)])
def test_small_control_appearing_and_disappearing(size):
    page = Image.new("RGB", size, "white")
    control = button(page, page.width - 56, page.height - 24)
    mean = diff_score(thumbnail(page), thumbnail(control))
    gate = ChangeGate()
    assert 0 < mean < gate.threshold
    assert gate.check(page, 0) == (True, True, 255.0)
    assert gate.check(control, 0.25) == (True, True, mean)
    assert gate.check(control, 0.50) == (False, False, 0.0)
    assert gate.check(page, 0.75) == (True, True, mean)


def test_small_change_reaches_the_ring_instead_of_verifying_the_old_screen():
    page = Image.new("RGB", (1280, 720), "white")
    control = button(page, 613, 350)
    images = iter([page, control, control, control])
    backend = SimpleNamespace(name="synthetic", grab=lambda *_: next(images))
    clock = SimpleNamespace(now=iter([0.0, 0.25, 0.5, 2.25]).__next__)
    cap = Capturer(backend, DisplayGeometry(1, 0, 0, *page.size, scale=1), clock)
    first = cap.capture_once()
    update = cap.capture_once()
    assert first is not None and "verified_t" not in first.meta
    assert update is not None and cap.ring.changed_after(0.0) is update
    assert update.t == 0.25 and update.jpeg == encode_jpeg(control)
    assert cap.capture_once() is None and update.meta["verified_t"] == 0.5
    heartbeat = cap.capture_once()
    assert heartbeat is not None and not heartbeat.changed and heartbeat.diff == 0
    assert cap.ring.changes == 2


def test_small_noise_does_not_reset_the_change_reference_or_the_heartbeat():
    page = Image.new("RGB", (1280, 720), "white")
    blink = page.copy()
    blink.paste("black", (0, 0, 2, 20))
    dim = page.copy()
    dim.paste((250, 250, 250), (0, 0, 320, 360))
    gate = ChangeGate()
    gate.check(page, 0)
    assert gate.check(blink, 0.25)[:2] == (False, False)
    assert gate.check(dim, 1.75)[:2] == (False, False)
    assert gate.check(page, 2.0) == (True, False, 0.0)


@pytest.mark.parametrize("edge", [16, 24])
def test_moving_a_small_marker_does_not_hide_a_new_control(edge):
    page = Image.new("RGB", (1280, 720), "white")
    left, right = page.copy(), page.copy()
    left.paste("black", (180, 200, 180 + edge, 200 + edge))
    right.paste("black", (820, 200, 820 + edge, 200 + edge))
    gate = ChangeGate()
    gate.check(left, 0)
    assert gate.check(right, 0.25)[:2] == (False, False)
    assert gate.check(button(right, 560, 310), 0.5)[:2] == (True, True)


def test_whole_screen_and_custom_threshold_still_apply():
    page = Image.new("RGB", (1280, 720), "white")
    gate = ChangeGate(threshold=5)
    gate.check(page, 0)
    assert gate.check(button(page, 500, 350), 0.25)[:2] == (False, False)
    assert gate.check(Image.new("L", page.size, 251), 0.5) == (False, False, 4.0)
    assert gate.check(Image.new("L", page.size, 250), 0.75) == (True, True, 5.0)
