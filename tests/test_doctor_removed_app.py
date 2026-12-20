"""`freefall doctor` after Freefall.app was moved to the Trash.

The app writes readiness.json in Application Support, and removing the app
leaves it there. Doctor read a fresh, healthy file as an installed app: it
printed the app's grants as fine, turned the terminal's missing grants into
notes, and ended with "All good. Try a request in Freefall.app", which is
not on this Mac any more.
"""

import json
import sys
from pathlib import Path

import pytest

from freefall import app_status
from test_app_status import NOW, run_doctor, status


def places(monkeypatch, tmp_path):
    monkeypatch.setattr(
        app_status, "APP_PLACES", (tmp_path / "nowhere/Freefall.app", Path("Applications/Freefall.app"))
    )
    return tmp_path / "Applications" / "Freefall.app"


def write(home, data):
    path = app_status.status_path(home)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data), encoding="utf-8")


def test_a_check_left_by_a_removed_app_is_cli_only(monkeypatch, tmp_path):
    app = places(monkeypatch, tmp_path)
    write(tmp_path, status(app_path=str(app)))  # recorded just before the app was removed
    lines, fixes, has_app = app_status.check(tmp_path, now=NOW)
    assert not has_app and fixes == []
    assert "CLI only" in lines[0]
    assert lines[1] == f"  Its last recorded check came from {app}, which is no longer there."


def test_the_installed_app_still_reports_its_check(monkeypatch, tmp_path):
    app = places(monkeypatch, tmp_path)
    app.mkdir(parents=True)
    write(tmp_path, status(app_path=str(app)))
    lines, fixes, has_app = app_status.check(tmp_path, now=NOW)
    assert has_app and fixes == []
    assert lines[0].startswith("Freefall.app's own permissions (recorded by the app")


def test_an_installed_app_without_a_check_still_says_open_it_once(monkeypatch, tmp_path):
    app = places(monkeypatch, tmp_path)
    app.mkdir(parents=True)
    lines, fixes, has_app = app_status.check(tmp_path, now=NOW)
    assert has_app and "no check recorded yet" in lines[0] and "open -a Freefall" in fixes[0]


def test_no_app_and_no_check_is_still_cli_only(monkeypatch, tmp_path):
    places(monkeypatch, tmp_path)
    lines, fixes, has_app = app_status.check(tmp_path, now=NOW)
    assert not has_app and fixes == [] and len(lines) == 1 and "CLI only" in lines[0]


def test_a_check_from_a_copy_outside_the_searched_places_is_kept(monkeypatch, tmp_path):
    # Doctor only knows a copy is gone where it looked for one.
    places(monkeypatch, tmp_path)
    write(tmp_path, status(app_path=str(tmp_path / "Downloads" / "Freefall.app")))
    lines, fixes, has_app = app_status.check(tmp_path, now=NOW)
    assert has_app and lines[0].startswith("Freefall.app's own permissions")


@pytest.mark.skipif(sys.platform != "darwin", reason="Freefall.app is macOS only")
def test_doctor_keeps_the_terminal_fixes_when_the_app_is_gone(monkeypatch, capsys, tmp_path):
    monkeypatch.setattr(app_status, "APP_PLACES", (Path("Applications/Freefall.app"),))
    gone = tmp_path / "Applications" / "Freefall.app"
    out = run_doctor(
        monkeypatch, capsys, tmp_path, status(app_path=str(gone)), [("Screen Recording", "MISSING", "capture")]
    )
    flat = " ".join(out.split())
    assert "which is no longer there" in flat
    assert "All good. Try a request in Freefall.app" not in flat
    assert "turn on Ghostty" in flat.split("To fix (")[1]
