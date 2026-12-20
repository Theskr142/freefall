"""Dexter step rows to Freefall command lines (pure, no I/O).

A Dexter step is a few mouse rows 33 ms apart, all aimed at one cursor
target: (x, y) in 0..1 of the capture, left and right button levels, and a
scroll level. The model picks one gesture per step (move, hold, click, double
click, right click, scroll up, scroll down); `classify` reads it back from the
rows. `Lane` turns gestures into ordinary Freefall lines (`move`, `click`,
`double`, `click X Y right`, `scroll`, `drag`), so they go through the same
safety gate, modes and client executor as any planner line.

A hold is never sent as a raw button press. It is remembered and sent as one
`drag X1 Y1 X2 Y2` when Dexter lets go (or a `click` when it did not move), so
a run that stops mid-hold leaves no button down in the target app.

A press can start after a step's first row and last into the next step.
`classify` is told whether each button was down at the end of the step
before, so that is still one press: one click, one right click, or one drag
from the row the button went down at to the row it came up at. The same
goes for the second press of a double click that is still down when its
step ends: it is part of the double click, not a third click.
"""

from __future__ import annotations

from dataclasses import dataclass, field

from .wire import Rect

MOVE_MIN_PX = 3  # smaller moves are not worth a command
DRAG_MIN_PX = 4  # a hold released closer than this is a click
SCROLL_PX = 40  # one wheel line in Freefall's scroll grammar (EventPlan.scrollPxPerLine)


@dataclass(frozen=True)
class Gesture:
    kind: str  # move | hold | release | click | double | right | scroll
    x: float  # 0..1 of the capture
    y: float
    ticks: int = 0  # scroll: + up, - down (wheel lines)
    # hold: where the button went down, when that was in this step; release: where
    # a new press still down at the step's end went down
    at: tuple[float, float] | None = None
    right_down: bool = False  # the right button is still down at the step's end
    left_down: bool = False  # the left button is still down at the step's end
    left_kept: bool = False  # the left button was down on every row of the step
    # release: a click or double click that went down and came up again later
    # in the same step, and where it went down
    then: tuple[str, float, float] | None = None


def _presses(down: list[bool], before: bool) -> int:
    """Times a button goes down in one step, given its level just before."""
    return sum(1 for was, now in zip([before, *down[:-1]], down) if now and not was)


def classify(
    rows,
    held: bool,
    button_threshold: float = 0.5,
    scroll_threshold: float = 0.5,
    scroll_gain: float = 1.0,
    right_held: bool = False,
    double_held: bool = False,
) -> Gesture:
    """The gesture one step's rows perform, given whether left (`held`) and
    right (`right_held`) were down at the end of the step before.
    `double_held`: the left button is still down from a double click or a
    cancelled hold. Neither should start another press."""
    x, y = rows[-1][0], rows[-1][1]
    left = [r[2] > button_threshold for r in rows]
    right = [r[3] > button_threshold for r in rows]
    # The buttons at the step's end, and whether left stayed down all through it.
    buttons = dict(right_down=right[-1], left_down=left[-1], left_kept=all(left))
    # A right button still down from the step before is the same right click.
    if _presses(right, right_held):
        return Gesture("right", x, y, **buttons)
    scroll = sum(r[4] for r in rows if abs(r[4]) >= scroll_threshold) * scroll_gain
    if scroll:
        ticks = int(scroll) or (1 if scroll > 0 else -1)
        return Gesture("scroll", x, y, ticks, **buttons)
    if held and not all(left):
        up = left.index(False)  # let go here, wherever the step then moves
        # A press that goes down and comes up again after that, in the same
        # step, is a click of its own (two: a double click). One still down
        # at the step's end is held from the row it went down at.
        rest = left[up:]
        again = _presses(rest, False) - rest[-1]
        then = at = None
        if again:
            down = up + rest.index(True)
            then = ("double" if again >= 2 else "click", rows[down][0], rows[down][1])
        if rest[-1]:
            down = len(left) - left[::-1].index(False)
            at = (rows[down][0], rows[down][1])
        return Gesture("release", rows[up][0], rows[up][1], at=at, then=then, **buttons)
    # Count only new presses after a double click or a cancelled hold.
    presses = _presses(left, held or double_held)
    if presses >= 2:
        return Gesture("double", x, y, **buttons)
    if held:
        return Gesture("hold", x, y, **buttons)
    if presses and left[-1]:
        # Went down in this step and is still down: a hold from the row it
        # last went down at (after a double click's own press came up).
        down = len(left) - left[::-1].index(False) if not all(left) else 0
        return Gesture("hold", x, y, at=(rows[down][0], rows[down][1]), **buttons)
    if presses:
        return Gesture("click", x, y, **buttons)
    return Gesture("move", x, y, **buttons)


def to_px(x: float, y: float, capture: Rect) -> tuple[int, int]:
    """0..1 of the capture to frame pixels (same rule as Dexter's own client)."""
    px = round(capture.x + min(max(x, 0.0), 1.0) * capture.w)
    py = round(capture.y + min(max(y, 0.0), 1.0) * capture.h)
    return min(px, capture.x + capture.w - 1), min(py, capture.y + capture.h - 1)


@dataclass
class Lane:
    """Gesture to command lines, with the hold and last-commanded-point state."""

    capture: Rect
    cursor: tuple[int, int] | None = None  # last commanded point, frame px
    hold_from: tuple[int, int] | None = None
    right_held: bool = False  # the right button was down at the end of the last step
    double_held: bool = False  # still down from a double click or a cancelled hold
    sent: list[str] = field(default_factory=list)

    @property
    def held(self) -> bool:
        return self.hold_from is not None

    def lines(self, g: Gesture) -> list[str]:
        x, y = to_px(g.x, g.y, self.capture)
        out: list[str] = []
        self.right_held = g.right_down
        # A scroll or right click drops a pending hold. Remember its press
        # until it comes up, even if that happens inside the cancelling step.
        dropped = self.held and g.kind in ("scroll", "right") and g.left_kept
        keeps = self.double_held and g.kind in ("move", "scroll", "right") and g.left_kept
        self.double_held = (g.kind == "double" and g.left_down) or dropped or keeps
        if g.kind == "hold":
            if self.hold_from is None:
                self.hold_from = to_px(*g.at, self.capture) if g.at else (x, y)
        elif g.kind == "release":
            sx, sy = self.hold_from or (x, y)
            self.hold_from = None
            if abs(sx - x) + abs(sy - y) < DRAG_MIN_PX:
                out.append(f"click {sx} {sy}")
            else:
                out.append(f"drag {sx} {sy} {x} {y}")
            if g.then:
                verb, tx, ty = g.then
                x, y = to_px(tx, ty, self.capture)
                out.append(f"{verb} {x} {y}")
            if g.at:
                self.hold_from = to_px(*g.at, self.capture)
        elif self.held:
            # Any other gesture while a hold is pending: Dexter changed its
            # mind. Drop the hold (nothing was pressed) and do the gesture.
            self.hold_from = None
        if g.kind == "click":
            out.append(f"click {x} {y}")
        elif g.kind == "double":
            out.append(f"double {x} {y}")
        elif g.kind == "right":
            out.append(f"click {x} {y} right")
        elif g.kind == "scroll":
            out.append(f"scroll {x} {y} 0 {-g.ticks * SCROLL_PX}")
        elif g.kind == "move":
            last = self.cursor
            if last is None or abs(last[0] - x) + abs(last[1] - y) >= MOVE_MIN_PX:
                out.append(f"move {x} {y}")
                # Only a sent move changes where the pointer really is; a
                # dropped step must stay measured from the last one sent.
                self.cursor = (x, y)
        else:
            self.cursor = (x, y)
        self.sent.extend(out)
        return out


def presses_twice(rows, threshold: float = 0.5) -> bool:
    """A double click: wait for the whole step before asking again."""
    for column in (2, 3):
        down = [r[column] >= threshold for r in rows]
        if sum(1 for before, now in zip([False, *down[:-1]], down) if now and not before) >= 2:
            return True
    return False
