"""A user config behind a link to a missing place is refused, not replaced.

~/.config (or the freefall folder in it) can be a junction or symlink to
another drive or a synced folder. When that is away, the link points nowhere
and the config read as "none", so Freefall started on the built-in hosted
models and settings instead of the user's, without a word. A config that is
simply not there still means the defaults. Links made in tmp_path only.
"""

import os
import shutil
import sys

import pytest

from freefall import config as config_module
from freefall.config import ConfigError, load_config

LOCAL = 'provider = "ollama:llama3.2-vision"\n'
DEFAULT = config_module.Config().provider


def link_folder(target, link):
    """A junction on Windows (no privilege needed), a symlink elsewhere."""
    if sys.platform == "win32":
        import _winapi

        _winapi.CreateJunction(str(target), str(link))
    else:
        os.symlink(target, link, target_is_directory=True)


def symlink(target, link, **kw):
    try:
        os.symlink(target, link, **kw)
    except (OSError, NotImplementedError):
        pytest.skip("symlinks need Developer Mode or an admin on Windows")


@pytest.fixture
def home(tmp_path, monkeypatch):
    monkeypatch.delenv("FREEFALL_PROVIDER", raising=False)
    home = tmp_path / "home"
    home.mkdir()
    monkeypatch.setattr(config_module, "CONFIG_PATHS", [home / ".config" / "freefall" / "config.toml"])
    return home


@pytest.fixture
def synced(tmp_path):
    folder = tmp_path / "synced" / "config"
    (folder / "freefall").mkdir(parents=True)
    (folder / "freefall" / "config.toml").write_text(LOCAL, encoding="utf-8")
    return folder


@pytest.fixture
def unix_stat(monkeypatch):
    """The platform and stat module of macOS and Linux, where there are no
    junctions and stat has no IO_REPARSE_TAG_MOUNT_POINT, on any runner."""
    import stat
    from types import SimpleNamespace

    monkeypatch.delattr(stat, "IO_REPARSE_TAG_MOUNT_POINT", raising=False)
    monkeypatch.setattr(config_module, "sys", SimpleNamespace(platform="linux", maxsize=sys.maxsize, stderr=sys.stderr))


def away(folder):
    shutil.move(str(folder), str(folder.parent / "offline"))


def test_a_linked_config_folder_that_is_away_is_refused(home, synced):
    link_folder(synced, home / ".config")
    away(synced)
    with pytest.raises(ConfigError) as refused:
        load_config()
    config = home / ".config" / "freefall" / "config.toml"
    assert str(refused.value) == (
        f"cannot read config {config}: {home / '.config'} links to a place that is not there"
        " (reconnect it or remove the link)"
    )


def test_a_linked_freefall_folder_that_is_away_is_refused(home, synced):
    (home / ".config").mkdir()
    link_folder(synced / "freefall", home / ".config" / "freefall")
    away(synced)
    with pytest.raises(ConfigError, match=r"freefall links to a place that is not there"):
        load_config()


def test_a_config_file_symlink_to_a_missing_file_is_refused(home, tmp_path):
    (home / ".config" / "freefall").mkdir(parents=True)
    symlink(tmp_path / "gone.toml", home / ".config" / "freefall" / "config.toml")
    with pytest.raises(ConfigError, match=r"config\.toml: it links to a place that is not there"):
        load_config()


def test_control_a_linked_config_that_resolves_loads(home, synced):
    link_folder(synced, home / ".config")
    assert load_config().provider == "ollama:llama3.2-vision"


def test_control_it_loads_again_once_the_folder_returns(home, synced):
    link_folder(synced, home / ".config")
    away(synced)
    with pytest.raises(ConfigError):
        load_config()
    shutil.move(str(synced.parent / "offline"), str(synced))
    assert load_config().provider == "ollama:llama3.2-vision"


def test_control_no_config_still_means_the_defaults(home):
    assert load_config().provider == DEFAULT


def test_control_a_plain_missing_folder_below_a_working_link_is_no_config(home, synced):
    shutil.rmtree(synced / "freefall")
    link_folder(synced, home / ".config")
    assert load_config().provider == DEFAULT


def test_control_a_dangling_freefall_toml_in_the_working_folder_is_still_skipped(home, tmp_path, monkeypatch):
    work = tmp_path / "repo"
    work.mkdir()
    monkeypatch.chdir(work)
    symlink(tmp_path / "gone.toml", work / "freefall.toml")
    monkeypatch.setattr(
        config_module, "CONFIG_PATHS", [home / ".config" / "freefall" / "config.toml", config_module.CWD_CONFIG]
    )
    assert load_config().provider == DEFAULT


def test_control_an_explicit_config_behind_a_missing_link_keeps_its_message(home, synced):
    link_folder(synced, home / ".config")
    away(synced)
    with pytest.raises(ConfigError) as refused:
        load_config(home / ".config" / "freefall" / "config.toml")
    assert "reconnect" not in str(refused.value)


def test_on_macos_and_linux_no_config_still_means_the_defaults(home, unix_stat):
    assert load_config().provider == DEFAULT


def test_on_macos_and_linux_a_config_symlink_to_a_missing_file_is_refused(home, tmp_path, unix_stat):
    (home / ".config" / "freefall").mkdir(parents=True)
    symlink(tmp_path / "gone.toml", home / ".config" / "freefall" / "config.toml")
    with pytest.raises(ConfigError, match=r"config\.toml: it links to a place that is not there"):
        load_config()
