"""Exercise monitor selection without reading a real desktop."""

import asyncio

import pytest

from freefall import cli, config
from freefall.capture import backends, displays
from freefall.types import DisplayGeometry


@pytest.fixture
def monitors(monkeypatch):
    # OS IDs need not match the positions in the main-first list.
    main = DisplayGeometry(4, 0, 0, 1920, 1080, 1)
    left = DisplayGeometry(1, -1280, 0, 1280, 1024, 1, False)
    monkeypatch.setattr(displays, "list_displays", lambda: [main, left])
    monkeypatch.setattr(displays, "cursor_position", lambda: (-1, 200))
    monkeypatch.setattr(backends, "make_backend", lambda *_: pytest.fail("unexpected capture backend"))
    return main, left


def test_display_indices_match_doctor(monitors, capsys):
    main, left = monitors
    assert displays.pick_display() is left
    assert displays.pick_display(1) is main
    assert displays.pick_display(2) is left

    cli._print_displays(2)
    report = capsys.readouterr().out
    assert "--display 0" in report
    assert "--display 1 (id 4 main)" in report
    assert "--display 2 (id 1)" in report
    with pytest.raises(ValueError, match="--display 4"):
        cli._print_displays(4)


@pytest.mark.parametrize("index", [-1, 3])
@pytest.mark.parametrize("command", ["bench", "run"])
def test_invalid_display_stops_before_capture(command, index, monitors, monkeypatch, tmp_path, capsys):
    monkeypatch.setattr(config, "CONFIG_PATHS", [])
    args = [command, "--display", str(index)]
    if command == "run":
        args += [
            "--provider",
            "fake:demo",
            "--decider",
            "local",
            "--text",
            "demo",
            "--no-tap",
            "--runs-dir",
            str(tmp_path),
        ]
    assert cli.main(args) == 2
    out, err = capsys.readouterr()
    assert f"--display {index}" in out + err
    assert "freefall doctor" in out + err


def test_local_observe_refuses_unavailable_display(monitors):
    from freefall.server.session import Session

    async def run():
        session = Session(config.Config(display=3))
        try:
            with pytest.raises(ValueError, match="--display 3"):
                await session.call("observe")
            assert session.capture is None
        finally:
            await session.close()

    asyncio.run(run())


def test_no_active_display(monkeypatch):
    monkeypatch.setattr(displays, "list_displays", lambda: [])
    monkeypatch.setattr(displays, "cursor_position", lambda: pytest.fail("no display to query"))
    with pytest.raises(RuntimeError, match="no active display"):
        displays.pick_display()
    with pytest.raises(RuntimeError, match="no active display"):
        cli._print_displays(0)
