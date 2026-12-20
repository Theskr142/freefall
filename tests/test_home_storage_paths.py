"""Task history and timing logs should follow the same home as the model catalog."""

from pathlib import Path

import pytest

from freefall.cli import main
from freefall.config import load_config


@pytest.fixture
def home(tmp_path, monkeypatch):
    profile = tmp_path / "test profile [Zoë]"
    profile.mkdir()
    monkeypatch.setenv("HOME", str(profile))
    monkeypatch.setenv("USERPROFILE", str(profile))
    monkeypatch.delenv("FREEFALL_DATA_DIR", raising=False)
    monkeypatch.delenv("FREEFALL_RUNS_DIR", raising=False)
    monkeypatch.chdir(tmp_path)
    return profile


def test_run_stores_tasks_and_replays_from_another_directory(home, tmp_path, monkeypatch, capsys):
    from test_voice_local import _fake_capture

    _fake_capture(monkeypatch)
    monkeypatch.setattr("freefall.act.backend.live_backend", lambda: pytest.fail("unexpected live input"))
    cfg = tmp_path / "config.toml"
    cfg.write_text('data_dir = "~/history"\nruns_dir = "~/logs"\n', encoding="utf-8")
    script = tmp_path / "reply.txt"
    script.write_text('done "saved locally"\n', encoding="utf-8")
    monkeypatch.setenv("FREEFALL_FAKE_SCRIPT_FILE", str(script))
    assert (
        main(
            [
                "run",
                "--config",
                str(cfg),
                "--provider",
                "fake:scripted",
                "--decider",
                "local",
                "--no-tap",
                "--text",
                "test storage",
            ]
        )
        == 0
    )
    assert (home / "history" / "tasks.sqlite").is_file()
    (log,) = (home / "logs").glob("*.jsonl")
    assert not (tmp_path / "~").exists()
    capsys.readouterr()

    monkeypatch.chdir(home)
    for path in ("~/logs", f"~/logs/{log.name}"):
        assert main(["replay", path]) == 0
        assert "saved locally" in capsys.readouterr().out


def test_storage_paths_expand_after_environment_and_argument_overrides(home, tmp_path, monkeypatch):
    path = tmp_path / "config.toml"
    path.write_text('runs_dir = "~/config"\n', encoding="utf-8")
    monkeypatch.setenv("FREEFALL_DATA_DIR", "~/tasks")
    monkeypatch.setenv("FREEFALL_RUNS_DIR", "~/environment")
    cfg = load_config(path)
    assert Path(cfg.data_dir) == home / "tasks"
    assert Path(cfg.runs_dir) == home / "environment"
    assert Path(load_config(path, {"runs_dir": "~/argument"}).runs_dir) == home / "argument"


def test_replay_expands_a_quoted_log_path(home, capsys):
    (home / "one.jsonl").write_text('{"type":"run_done","t":1,"status":"done","summary":"example"}\n', encoding="utf-8")
    assert main(["replay", str(Path("~") / "one.jsonl")]) == 0
    assert "example" in capsys.readouterr().out


def test_relative_paths_keep_their_meaning(home, tmp_path):
    path = tmp_path / "config.toml"
    path.write_text('data_dir = "local/files"\nruns_dir = "logs/~"\n', encoding="utf-8")
    cfg = load_config(path)
    assert cfg.data_dir == "local/files" and cfg.runs_dir == "logs/~"
