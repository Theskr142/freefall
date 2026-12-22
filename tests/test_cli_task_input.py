"""Validate the request before starting a CLI session, including in dry-run mode."""

from unittest.mock import AsyncMock, Mock

import pytest

from freefall import cli
from freefall.audio import write_wav


@pytest.mark.parametrize("args", [[], ["--text", ""], ["--text", " \t\n"], ["--live", "--text", "  "]])
def test_empty_run_stops_before_confirmation_or_session_setup(monkeypatch, capsys, args):
    start = AsyncMock(return_value=0)
    confirm = Mock(return_value="live")
    monkeypatch.setattr(cli, "_run_async", start)
    monkeypatch.setattr("builtins.input", confirm)

    assert cli.main(["run", "--provider", "ollama:test", *args]) == 2
    assert "pass --text or --voice/--voice-file" in capsys.readouterr().out
    confirm.assert_not_called()
    start.assert_not_awaited()


@pytest.mark.parametrize("path", ["", " \t "])
@pytest.mark.parametrize("other", [[], ["--voice"], ["--text", "read this"]])
def test_blank_voice_file_never_falls_back_to_another_input(monkeypatch, capsys, path, other):
    start = AsyncMock(return_value=0)
    monkeypatch.setattr(cli, "_run_async", start)
    assert cli.main(["run", "--provider", "fake:demo", "--voice-file", path, *other]) == 2
    assert "--voice-file" in capsys.readouterr().err
    start.assert_not_awaited()


@pytest.mark.parametrize("args", [["--text", "  keep spaces  "], ["--voice"], ["--voice-file", "  voice sample.wav"]])
def test_text_and_voice_requests_reach_session_setup_unchanged(monkeypatch, tmp_path, args):
    monkeypatch.chdir(tmp_path)
    write_wav("  voice sample.wav", bytes(320), 16000)
    start = AsyncMock(return_value=0)
    monkeypatch.setattr(cli, "_run_async", start)

    assert cli.main(["run", "--provider", "fake:demo", *args]) == 0
    start.assert_awaited_once()
    request, _ = start.await_args.args
    assert request.text == ("  keep spaces  " if "--text" in args else None)
    assert request.voice == ("--voice" in args)
    assert request.voice_file == ("  voice sample.wav" if "--voice-file" in args else None)


@pytest.mark.parametrize(
    ("path", "why"),
    [
        ("missing.wav", "No such file or directory"),
        (".", ""),
        ("notes.txt", "RIFF"),
        ("cut.wav", "truncated"),
        ("empty.wav", "the file is empty"),
    ],
)
@pytest.mark.parametrize("live", [[], ["--live"]])
def test_an_unusable_voice_file_stops_before_confirmation_or_session_setup(
    monkeypatch, tmp_path, capsys, path, why, live
):
    monkeypatch.chdir(tmp_path)
    (tmp_path / "notes.txt").write_text("not a recording")
    (tmp_path / "empty.wav").touch()
    write_wav("whole.wav", bytes(3200), 16000)
    (tmp_path / "cut.wav").write_bytes((tmp_path / "whole.wav").read_bytes()[:-400])
    start = AsyncMock(return_value=0)
    confirm = Mock(return_value="live")
    monkeypatch.setattr(cli, "_run_async", start)
    monkeypatch.setattr("builtins.input", confirm)

    assert cli.main(["run", "--provider", "ollama:test", "--voice-file", path, *live]) == 2
    err = capsys.readouterr().err
    assert err.startswith("error: cannot use --voice-file: ") and why in err
    confirm.assert_not_called()
    start.assert_not_awaited()


@pytest.mark.parametrize("kind", ["is_fifo", "is_char_device"])
def test_a_pipe_is_not_read_before_the_run(monkeypatch, kind):
    monkeypatch.setattr(cli, "_run_async", AsyncMock(return_value=0))
    monkeypatch.setattr(f"pathlib.Path.{kind}", lambda self: True)
    read = Mock()
    monkeypatch.setattr("freefall.audio.sources.read_wav", read)
    assert cli.main(["run", "--provider", "fake:demo", "--voice-file", "pipe"]) == 0
    read.assert_not_called()
