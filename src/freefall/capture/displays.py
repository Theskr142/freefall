"""Display enumeration and cursor position: Quartz on macOS, Win32 on Windows."""

from __future__ import annotations

import sys

from ..types import DisplayGeometry


def _quartz():
    import Quartz  # noqa: N813

    return Quartz


def _list_displays_quartz() -> list[DisplayGeometry]:
    Q = _quartz()
    err, ids, count = Q.CGGetActiveDisplayList(16, None, None)
    if err:
        return []
    main = Q.CGMainDisplayID()
    out = []
    for did in list(ids)[:count]:
        b = Q.CGDisplayBounds(did)
        mode = Q.CGDisplayCopyDisplayMode(did)
        scale = 1.0
        if mode is not None and Q.CGDisplayModeGetWidth(mode):
            scale = Q.CGDisplayModeGetPixelWidth(mode) / Q.CGDisplayModeGetWidth(mode)
        out.append(
            DisplayGeometry(
                display_id=int(did),
                x=float(b.origin.x),
                y=float(b.origin.y),
                width_pt=float(b.size.width),
                height_pt=float(b.size.height),
                scale=float(scale),
                is_main=int(did) == int(main),
            )
        )
    out.sort(key=lambda d: (not d.is_main, d.x, d.y))
    return out


def _cursor_position_quartz() -> tuple[float, float]:
    Q = _quartz()
    p = Q.CGEventGetLocation(Q.CGEventCreate(None))
    return float(p.x), float(p.y)


def list_displays() -> list[DisplayGeometry]:
    if sys.platform == "win32":
        from .displays_win import list_displays as _win_list

        return _win_list()
    return _list_displays_quartz()


def cursor_position() -> tuple[float, float]:
    if sys.platform == "win32":
        from .displays_win import cursor_position as _win_cursor

        return _win_cursor()
    return _cursor_position_quartz()


def display_at(x: float, y: float, displays: list[DisplayGeometry] | None = None) -> DisplayGeometry | None:
    for d in displays or list_displays():
        if d.x <= x < d.x + d.width_pt and d.y <= y < d.y + d.height_pt:
            return d
    return None


def validate_display_index(index: int, count: int) -> None:
    """An unavailable monitor must never redirect capture to another screen."""
    if not count:
        raise RuntimeError("no active display: the screen is asleep or locked, wake it and retry")
    if not 0 <= index <= count:
        raise ValueError(
            f"--display {index} is unavailable. Use --display 0 for the cursor "
            "or a display number listed by freefall doctor."
        )


def pick_display(index: int = 0) -> DisplayGeometry:
    """index 0 = display under the cursor; 1..N = sorted list (main first)."""
    displays = list_displays()
    validate_display_index(index, len(displays))
    if index > 0:
        return displays[index - 1]
    x, y = cursor_position()
    display = display_at(x, y, displays)
    if display is None and sys.platform == "win32":
        # The layout can change between enumeration and reading the cursor.
        raise RuntimeError("cursor is outside all active displays. Move it onto a display and retry.")
    return display or displays[0]
