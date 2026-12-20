"""A nonpositive edge would silently scale every capture to one pixel."""

from unittest.mock import AsyncMock

import pytest

from freefall import cli
from freefall.capture import backends, displays
from freefall.config import ConfigError, load_config


@pytest.mark.parametrize("edge", [0, -1])
def test_max_edge_must_be_positive_after_overrides(edge, tmp_path, monkeypatch):
    config = tmp_path / "config.toml"
    config.write_text(f"max_edge = {edge}\n", encoding="utf-8")
    monkeypatch.delenv("FREEFALL_MAX_EDGE", raising=False)
    with pytest.raises(ConfigError, match="max_edge"):
        load_config(config)
    monkeypatch.setenv("FREEFALL_MAX_EDGE", "1")
    assert load_config(config).max_edge == 1
    monkeypatch.setenv("FREEFALL_MAX_EDGE", str(edge))
    assert load_config(config, {"max_edge": 640}).max_edge == 640


@pytest.mark.parametrize("command", [["bench", "capture", "-n", "1"], ["run", "--text", "demo", "--dry-run"]])
def test_bad_edge_stops_before_capture(command, tmp_path, monkeypatch, capsys):
    config = tmp_path / "config.toml"
    config.write_text("max_edge = 640\n", encoding="utf-8")
    monkeypatch.setenv("FREEFALL_MAX_EDGE", "0")
    start = AsyncMock(return_value=0)
    monkeypatch.setattr(cli, "_run_async", start)
    monkeypatch.setattr(displays, "pick_display", lambda *_: pytest.fail("display selection started"))
    monkeypatch.setattr(backends, "make_backend", lambda *_: pytest.fail("capture started"))
    assert cli.main([*command, "--config", str(config)]) == 2
    output = capsys.readouterr()
    assert "max_edge" in output.err and "FREEFALL_MAX_EDGE" in output.err
    assert not output.out
    start.assert_not_awaited()
