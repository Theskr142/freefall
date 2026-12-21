"""CLI task storage must be ready before capture starts."""

import sqlite3
from unittest.mock import Mock

import pytest

from freefall import cli, telemetry
from freefall.capture import backends, displays
from freefall.capture.capturer import Capturer
from freefall.tasks import TaskStore
from freefall.types import DisplayGeometry


@pytest.mark.parametrize("obstruction", ["data_file", "database_directory", "invalid_database"])
def test_task_database_failure_stops_before_capture(tmp_path, monkeypatch, capsys, obstruction):
    data = tmp_path / "history"
    database = data / "tasks.sqlite"
    if obstruction == "data_file":
        data.write_text("occupied")
    elif obstruction == "database_directory":
        database.mkdir(parents=True)
    else:
        data.mkdir()
        database.write_bytes(b"not a database" * 16)

    cfg = cli.Config(provider="fake:demo", decider="local", data_dir=str(data))
    log = Mock(session_id="dry-run")
    start = Mock()
    monkeypatch.setattr(cli, "load_config", lambda *_: cfg)
    monkeypatch.setattr(telemetry, "Telemetry", lambda *_: log)
    monkeypatch.setattr(displays, "pick_display", lambda *_: DisplayGeometry(1, 0, 0, 320, 240, 1))
    monkeypatch.setattr(backends, "make_backend", lambda *_: Mock())
    monkeypatch.setattr(Capturer, "start", start)

    assert cli.main(["run", "--text", "test", "--no-tap"]) == 2
    error = capsys.readouterr().err
    assert "task database" in error and str(database) in error
    start.assert_not_called()
    log.close.assert_called_once_with()


def test_failed_schema_setup_closes_the_database(monkeypatch):
    db = Mock()
    db.executescript.side_effect = sqlite3.DatabaseError("schema unavailable")
    monkeypatch.setattr(sqlite3, "connect", Mock(return_value=db))

    with pytest.raises(sqlite3.DatabaseError, match="schema unavailable"):
        TaskStore()
    db.close.assert_called_once_with()
