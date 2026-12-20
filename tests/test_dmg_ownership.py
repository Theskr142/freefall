"""The ownership list may skip bundled libraries. The whole-app check may not."""

from __future__ import annotations

import importlib.util
import os
from pathlib import Path

import pytest


@pytest.fixture(scope="module")
def dmg():
    path = Path(__file__).resolve().parents[1] / "scripts" / "dmg_brain.py"
    spec = importlib.util.spec_from_file_location("dmg_brain", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


@pytest.fixture
def bundle(tmp_path, dmg):
    app = tmp_path / "Test.app"
    runtime = app / dmg.BRAIN_DIR / "python"
    site = runtime / "lib/python3.13/site-packages"
    owned = [
        app / "Contents/MacOS/Freefall",
        app / "Contents/Resources/.index",
        runtime.parent / "manifest",
        runtime.parent / "python-extra/asset",
        site / "freefall/sub/module.py",
        site / "freefall-1.dist-info/METADATA",
    ]
    other = [runtime / "bin/python3", site / "wheel/deep/lib", site / "freefall_extra/module.py"]
    for path in owned + other:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"built-here")
    return app, runtime, owned, other


def test_ownership_does_not_descend_into_the_runtime(dmg, bundle, monkeypatch):
    app, runtime, owned, _ = bundle
    original = os.scandir

    def observe(path):
        # Explicit package lookups inside the runtime are still required.
        assert Path(path) != runtime / "bin", "walked the entire Python runtime to discard its files"
        return original(path)

    monkeypatch.setattr(os, "scandir", observe)
    assert sorted(dmg.own_files(app)) == sorted(owned)


def test_full_scan_still_reads_every_file_once(dmg, bundle, monkeypatch):
    app, _, owned, other = bundle
    other[1].write_bytes(b"common-marker")
    reads = []
    original = Path.read_bytes

    def record(path):
        reads.append(path)
        return original(path)

    monkeypatch.setattr(Path, "read_bytes", record)
    found = dmg.leaks(app, [b"common-marker"], [b"built-here"])
    assert found == [str(p.relative_to(app)) for p in sorted([*owned, other[1]])]
    assert sorted(reads) == sorted(owned + other)
    assert dmg.leaks(app, [b"common-marker"]) == [str(other[1].relative_to(app))]


def test_inventory_ignores_linked_files_without_needing_symlink_permissions(dmg, bundle, monkeypatch):
    app, _, owned, _ = bundle
    linked = owned.pop(1)
    original = Path.is_symlink
    monkeypatch.setattr(Path, "is_symlink", lambda path: path == linked or original(path))
    assert sorted(dmg.own_files(app)) == sorted(owned)


@pytest.mark.parametrize(("index", "missing"), [(0, "app binaries"), (4, "brain package"), (5, "dist-info")])
def test_missing_group_is_still_an_error(dmg, bundle, index, missing):
    app, _, owned, _ = bundle
    owned[index].unlink()
    with pytest.raises(SystemExit, match=missing):
        dmg.leaks(app, [], [b"built-here"])


def test_inventory_read_error_stops_the_check(dmg, bundle, monkeypatch):
    app, runtime, _, _ = bundle
    blocked = runtime.parent / "python-extra"
    original = os.scandir

    def unavailable(path):
        if Path(path) == blocked:
            raise PermissionError("unreadable resource directory")
        return original(path)

    monkeypatch.setattr(os, "scandir", unavailable)
    with pytest.raises(PermissionError, match="unreadable resource"):
        dmg.own_files(app)
