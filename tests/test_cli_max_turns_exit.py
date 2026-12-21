"""A live run that runs out of turns failed; a dry run that does still exits 0."""

import asyncio

import pytest

from freefall import cli
from freefall.act import backend, focus
from freefall.providers.fake import FakeProvider
from test_voice_local import _fake_capture


def run(monkeypatch, tmp_path, capsys, script, *, live):
    _fake_capture(monkeypatch)
    monkeypatch.setattr("freefall.providers.get_provider", lambda *_: FakeProvider(script=script))
    # A live run here still posts nothing: every event goes to the recorder.
    recorder = backend.make_input_backend(False)
    monkeypatch.setattr(backend, "make_input_backend", lambda live: recorder)
    monkeypatch.setattr(focus, "make_front_app", lambda: None)
    cfg = cli.Config(
        provider="fake:scripted",
        decider="fake",
        data_dir=str(tmp_path),
        runs_dir=str(tmp_path / "runs"),
        max_turns=1,
    )
    args = cli.build_parser().parse_args(["run", "--text", "job", "--no-tap", *(["--live"] if live else [])])
    code = asyncio.run(cli._run_async(args, cfg))
    return code, capsys.readouterr().out, recorder.posted


def test_a_live_run_that_runs_out_of_turns_exits_1(monkeypatch, tmp_path, capsys):
    code, out, posted = run(monkeypatch, tmp_path, capsys, 'note "still working"\n', live=True)
    assert "mode=LIVE" in out and "result: max_turns after 1 turn(s)" in out
    assert code == 1
    assert posted == []


def test_a_dry_run_that_runs_out_of_turns_still_exits_0(monkeypatch, tmp_path, capsys):
    code, out, _ = run(monkeypatch, tmp_path, capsys, 'note "still working"\n', live=False)
    assert "mode=dry-run" in out and "result: max_turns after 1 turn(s)" in out
    assert code == 0


@pytest.mark.parametrize("live", [True, False], ids=["live", "dry-run"])
def test_a_run_that_asks_the_user_still_exits_0(monkeypatch, tmp_path, capsys, live):
    code, out, _ = run(monkeypatch, tmp_path, capsys, 'say "Which file?"\n', live=live)
    assert "result: asked after 1 turn(s)" in out
    assert code == 0
