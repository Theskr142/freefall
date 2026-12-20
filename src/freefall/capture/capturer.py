"""Continuous change-gated capture loop on a background thread."""

from __future__ import annotations

import threading
import time
from typing import Callable

from PIL import Image

from ..clock import SessionClock
from ..types import DisplayGeometry, Frame
from .gate import ChangeGate, encode_jpeg
from .ring import FrameRing

# A grab that neither returns nor raises leaves the last frame standing in for
# the screen while the planner keeps acting on it. ScreenCaptureKit gives up
# after 5 s (backends._wait), but mss has no timeout of its own. Past this
# bound a stalled capture counts as lost, like a failed one.
GRAB_STALL_S = 6.0


class Capturer:
    """Grabs the chosen display at up to `fps`, keeps changed (or heartbeat)
    frames, encodes them to JPEG and pushes them into a FrameRing."""

    def __init__(
        self,
        backend,
        display: DisplayGeometry,
        clock: SessionClock,
        ring: FrameRing | None = None,
        *,
        fps: float = 4.0,
        max_edge: int = 1280,
        jpeg_quality: int = 70,
        gate: ChangeGate | None = None,
        on_frame: Callable[[Frame], None] | None = None,
        on_capture_lost: Callable[[], None] | None = None,
    ):
        self.backend = backend
        self.display = display
        self.clock = clock
        self.ring = ring or FrameRing()
        self.fps = fps
        self.max_edge = max_edge
        self.jpeg_quality = jpeg_quality
        self.gate = gate or ChangeGate()
        self.on_frame = on_frame
        self.on_capture_lost = on_capture_lost
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self.stats = {"grabs": 0, "kept": 0, "errors": 0, "grab_ms": 0.0, "encode_ms": 0.0}
        self.last_error: str | None = None
        self._busy_since: float | None = None  # monotonic start of the capture in flight
        self._lost = False
        self._lost_lock = threading.Lock()

    def capture_once(self) -> Frame | None:
        t = self.clock.now()
        t0 = time.monotonic()
        img: Image.Image = self.backend.grab(self.display, self.max_edge)
        t1 = time.monotonic()
        self.stats["grabs"] += 1
        self.stats["grab_ms"] = round((t1 - t0) * 1000, 1)
        with self.gate.candidate(img, t) as (keep, changed, score):
            if not keep:
                # Only a match against a successfully stored image verifies it.
                newest = self.ring.newest()
                if newest is not None:
                    newest.meta["verified_t"] = t
                return None
            jpeg = encode_jpeg(img, self.jpeg_quality)
            self.stats["encode_ms"] = round((time.monotonic() - t1) * 1000, 1)
            frame = Frame(
                jpeg=jpeg,
                width=img.width,
                height=img.height,
                t=t,
                display=self.display,
                changed=changed,
                diff=round(score, 2),
                meta={
                    "grab_ms": self.stats["grab_ms"],
                    "encode_ms": self.stats["encode_ms"],
                    "backend": self.backend.name,
                },
            )
            self.ring.push(frame)
        self.stats["kept"] += 1
        if self.on_frame:
            self.on_frame(frame)
        return frame

    def _report_lost(self) -> None:
        """Call on_capture_lost once, from whichever thread notices first."""
        with self._lost_lock:
            if self._lost or self._stop.is_set():
                return
            self._lost = True
        self.on_capture_lost()

    def _watch(self) -> None:
        """Report a capture that has been in flight longer than GRAB_STALL_S."""
        bound = GRAB_STALL_S
        while not self._stop.wait(min(0.25, bound / 4)) and not self._lost:
            since = self._busy_since
            # As for a failed grab: before the first frame nothing stale is shown.
            if since is not None and time.monotonic() - since > bound and self.ring.newest() is not None:
                self.stats["errors"] += 1
                self.last_error = f"screen capture stalled for more than {bound:g} s"
                self._report_lost()
                return

    def _run(self) -> None:
        period = 1.0 / max(self.fps, 0.1)
        if self.on_capture_lost is not None:
            threading.Thread(target=self._watch, name="freefall-capture-watch", daemon=True).start()
        while not self._stop.is_set():
            start = time.monotonic()
            self._busy_since = start
            try:
                self.capture_once()
            except Exception as exc:
                self.stats["errors"] += 1
                self.last_error = str(exc)
                # Before the first frame there is no stale observation to act on.
                if self.on_capture_lost is not None and not self._stop.is_set() and self.ring.newest() is not None:
                    self._report_lost()
                    break
            finally:
                self._busy_since = None
            if self._lost:  # the watchdog reported this capture as stalled
                break
            elapsed = time.monotonic() - start
            self._stop.wait(max(0.0, period - elapsed))

    def start(self) -> "Capturer":
        if self._thread is None:
            self._thread = threading.Thread(target=self._run, name="freefall-capture", daemon=True)
            self._thread.start()
        return self

    def stop(self) -> None:
        self._stop.set()
        if self._thread:
            self._thread.join(timeout=2.0)
            self._thread = None
