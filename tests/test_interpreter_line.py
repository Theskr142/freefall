"""The brain's startup line says which Python runs it (cli.interpreter_line)."""

from __future__ import annotations

from freefall.cli import interpreter_line


def _line(prefix, base_prefix=None):
    return interpreter_line(executable="python", prefix=str(prefix), base_prefix=str(base_prefix or prefix))


def test_the_mac_app_bundle_is_named(tmp_path):
    py = tmp_path / "Freefall.app" / "Contents" / "Resources" / "brain" / "python"
    py.mkdir(parents=True)
    (py.parent / "manifest.json").write_text("{}")
    assert _line(py).endswith(", bundled in Freefall.app)")


def test_the_windows_msi_python_is_named(tmp_path):
    """Installed by the MSI as <install dir>/brain/python next to freefall-brain.cmd;
    the embedded runtime has prefix == base_prefix and no manifest.json."""
    py = tmp_path / "Freefall" / "brain" / "python"
    py.mkdir(parents=True)
    (tmp_path / "Freefall" / "freefall-brain.cmd").write_text("@echo off\n")
    assert _line(py).endswith(", bundled in the Freefall MSI)")


def test_an_msi_build_with_a_manifest_is_still_the_msi(tmp_path):
    """Found by @hyy829119 on Windows 11: a manifest.json next to an MSI brain
    must not make it read as Freefall.app."""
    py = tmp_path / "Freefall" / "brain" / "python"
    py.mkdir(parents=True)
    (py.parent / "manifest.json").write_text("{}")
    (tmp_path / "Freefall" / "freefall-brain.cmd").write_text("@echo off\n")
    assert _line(py).endswith(", bundled in the Freefall MSI)")


def test_a_brain_python_folder_without_the_msi_launcher_is_not_called_bundled(tmp_path):
    py = tmp_path / "somewhere" / "brain" / "python"
    py.mkdir(parents=True)
    assert _line(py).endswith(", not bundled)")


def test_a_venv_and_a_plain_python_keep_their_names(tmp_path):
    assert _line(tmp_path / "venv", tmp_path / "base").endswith(f", venv {tmp_path / 'venv'})")
    assert _line(tmp_path / "base").endswith(", not bundled)")


def test_a_venv_made_from_the_msi_python_layout_stays_a_venv(tmp_path):
    """The MSI case needs prefix == base_prefix: a venv keeps its own name."""
    py = tmp_path / "Freefall" / "brain" / "python"
    py.mkdir(parents=True)
    (tmp_path / "Freefall" / "freefall-brain.cmd").write_text("@echo off\n")
    assert _line(py, tmp_path / "base").endswith(f", venv {py})")


def test_a_folder_named_like_the_launcher_does_not_count(tmp_path):
    py = tmp_path / "Freefall" / "brain" / "python"
    py.mkdir(parents=True)
    (tmp_path / "Freefall" / "freefall-brain.cmd").mkdir()
    assert _line(py).endswith(", not bundled)")
