"""doctor's writable check makes one create in the data folder and reports a
refusal at once.

It used tempfile.mkstemp, which on Windows retries a refused create
(PermissionError) for as long as the folder exists, up to tempfile.TMP_MAX:
os.TMP_MAX, 2**31 - 1, on Python 3.11, 3.12, 3.13.0-3.13.12 and 3.14.0-3.14.3.
A data folder whose access rules refuse new files, or a write-protected
disk, kept `freefall doctor` from ever printing its report. These tests
refuse the create through os.open and set tempfile.TMP_MAX to that old
value, so the old retry loop shows on any Windows Python; a call cap stops it.

A data folder Windows refuses to look at (stat) is not called missing either:
doctor said "missing; not created yet" for it, or on Python 3.11 and 3.12
stopped with a PermissionError traceback from Path.is_dir.
"""

import errno
import os
import tempfile
from pathlib import Path

import pytest

from freefall import datadir

CAP = 100


def joined(lines):
    return "\n".join(lines)


@pytest.fixture
def refused(tmp_path, monkeypatch):
    """Refuse every create in tmp_path with the given reason; count attempts."""
    monkeypatch.setattr(tempfile, "TMP_MAX", 2**31 - 1)
    calls = []
    real_open = os.open

    def refuse_with(strerror):
        def fake_open(path, flags, mode=0o777, *, dir_fd=None):
            if os.path.dirname(os.fspath(path)) == str(tmp_path):
                calls.append(os.fspath(path))
                if len(calls) > CAP:
                    raise RuntimeError(f"the create was retried {len(calls)} times")
                raise PermissionError(errno.EACCES, strerror, os.fspath(path))
            return real_open(path, flags, mode, dir_fd=dir_fd)

        monkeypatch.setattr(os, "open", fake_open)
        return calls

    return refuse_with


@pytest.mark.parametrize("strerror", ["Access is denied", "The media is write protected"])
def test_a_folder_that_refuses_new_files_is_reported_after_one_try(tmp_path, refused, strerror):
    calls = refused(strerror)
    text = joined(datadir.report(tmp_path))
    assert len(calls) == 1, calls
    assert f"not writable ({strerror})" in text, text
    assert list(tmp_path.iterdir()) == []


def test_a_writable_folder_is_reported_and_left_as_it_was(tmp_path):
    (tmp_path / "app-notes.json").write_text('{"apps": {}}', encoding="utf-8")
    before = sorted(p.name for p in tmp_path.iterdir())
    text = joined(datadir.report(tmp_path))
    assert "writable;" in text and "not writable" not in text, text
    assert sorted(p.name for p in tmp_path.iterdir()) == before


def test_a_missing_folder_is_still_reported_as_missing(tmp_path):
    header = datadir.report(tmp_path / "not-there")[0]
    assert "(missing" in header and "writable" not in header, header


def test_the_probe_name_is_as_long_as_mkstemps(tmp_path, monkeypatch):
    """A longer name would make a long folder path, near MAX_PATH, read as
    not writable where it did before."""
    names = []
    real_open = os.open

    def recording_open(path, flags, mode=0o777, *, dir_fd=None):
        if os.path.dirname(os.fspath(path)) == str(tmp_path):
            names.append(os.path.basename(os.fspath(path)))
        return real_open(path, flags, mode, dir_fd=dir_fd)

    monkeypatch.setattr(os, "open", recording_open)
    assert "writable;" in joined(datadir.report(tmp_path))
    fd, made = tempfile.mkstemp(dir=tmp_path, prefix=".doctor-", suffix=".tmp")
    os.close(fd)
    os.unlink(made)
    assert len(names) == 2 and len(names[0]) == len(names[1]) == 20, names


def test_a_taken_name_is_tried_again(tmp_path, monkeypatch):
    taken = iter([b"\x00" * 4, b"\x00" * 4, b"\x01" * 4])
    monkeypatch.setattr(os, "urandom", lambda n: next(taken))
    (tmp_path / ".doctor-00000000.tmp").write_bytes(b"")
    text = joined(datadir.report(tmp_path))
    assert "writable;" in text and "not writable" not in text, text
    assert sorted(p.name for p in tmp_path.iterdir()) == [".doctor-00000000.tmp"]


@pytest.mark.parametrize("is_dir", ["raises (Python 3.11, 3.12)", "says no (Python 3.13 and later)"])
def test_a_folder_windows_refuses_to_look_at_is_not_called_missing(tmp_path, monkeypatch, is_dir):
    folder = tmp_path / "data"
    folder.mkdir()
    (folder / "app-notes.json").write_text('{"apps": {}}', encoding="utf-8")
    real_stat, real_is_dir = Path.stat, Path.is_dir

    def denied(path):
        return PermissionError(errno.EACCES, "Access is denied", str(path))

    def fake_stat(self, *args, **kwargs):
        if self == folder:
            raise denied(self)
        return real_stat(self, *args, **kwargs)

    def fake_is_dir(self, *args, **kwargs):
        if self == folder:
            if is_dir.startswith("raises"):
                raise denied(self)
            return False
        return real_is_dir(self, *args, **kwargs)

    monkeypatch.setattr(Path, "stat", fake_stat)
    monkeypatch.setattr(Path, "is_dir", fake_is_dir)
    lines = datadir.report(folder)
    header = lines[0]
    assert "cannot be read (Access is denied)" in header, header
    assert "missing" not in header and "not created yet" not in header, header
    assert "not checked" in header and "writable" not in header, header
    assert "app-notes.json" in joined(lines[1:])


def test_a_folder_under_a_file_is_still_missing(tmp_path):
    (tmp_path / "file").write_text("", encoding="utf-8")
    header = datadir.report(tmp_path / "file" / "data")[0]
    assert "(missing, missing; not created yet)" in header, header
