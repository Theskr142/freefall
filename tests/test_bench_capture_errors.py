"""Capture benchmarks use synthetic images and a stub provider ping."""

from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest
from mss.exception import ScreenShotError
from PIL import Image

from freefall import cli
from freefall.capture import backends, displays, gate
from freefall.types import DisplayGeometry


@pytest.fixture
def bench(monkeypatch):
    grab = Mock(return_value=Image.new("RGB", (64, 48)))
    encode = Mock(wraps=gate.encode_jpeg)
    ping = AsyncMock(return_value=(True, "ok"))
    monkeypatch.setattr(cli, "load_config", lambda *_: cli.Config())
    monkeypatch.setattr(displays, "pick_display", lambda _: DisplayGeometry(1, 0, 0, 64, 48))
    monkeypatch.setattr(backends, "make_backend", lambda *_: SimpleNamespace(name="mss", grab=grab))
    monkeypatch.setattr(gate, "encode_jpeg", encode)
    monkeypatch.setattr(cli, "_ping", ping)
    return grab, encode, ping


ARGS = ["bench", "capture", "-n", "3", "--provider", "fake:demo", "--provider-n", "1"]


@pytest.mark.parametrize("sample", [1, 2, 3])
@pytest.mark.parametrize("stage", ["grab", "JPEG"])
def test_failed_sample_stops_benchmark(bench, capsys, sample, stage):
    grab, encode, ping = bench
    if stage == "grab":
        grab.side_effect = [grab.return_value] * (sample - 1) + [ScreenShotError("display lost")]
        reason = "display lost"
    else:
        encode.side_effect = [b"jpeg"] * (sample - 1) + [OSError("encoder failed")]
        reason = "encoder failed"

    assert cli.main(ARGS) == 2
    out, err = capsys.readouterr()
    assert not out
    assert f"sample {sample}/3" in err and stage in err and reason in err
    assert "Traceback" not in err and "median" not in err
    assert grab.call_count == sample
    assert encode.call_count == (sample - 1 if stage == "grab" else sample)
    ping.assert_not_called()


def test_successful_benchmark_still_reports_and_pings(bench, capsys):
    grab, encode, ping = bench
    assert cli.main(ARGS) == 0
    out, err = capsys.readouterr()
    assert not err and "capture mss: 64x48" in out and "grab median" in out and "fake:demo: ok" in out
    assert grab.call_count == encode.call_count == 3
    ping.assert_awaited_once()


def test_interrupt_is_not_a_capture_failure(bench):
    grab, _, ping = bench
    grab.side_effect = KeyboardInterrupt
    with pytest.raises(KeyboardInterrupt):
        cli.main(ARGS)
    ping.assert_not_called()
