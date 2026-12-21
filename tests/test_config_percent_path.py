"""A Windows data_dir or runs_dir written with a cmd variable, such as
%LOCALAPPDATA%\\Freefall, is refused instead of being used as text.

Freefall expands only ~. The reference stayed part of a relative path, so each
process used a folder under the folder it started in: the Start menu's brain
under the install folder, `freefall doctor` under the terminal's folder.
Only a folder the user set is checked, and only for a variable that is set.
"""

import functools
import os
import sys

import pytest

from freefall import config as config_module
from freefall.config import ConfigError, load_config

VARIABLES = {
    "LOCALAPPDATA": "D:\\Profiles\\a\\AppData\\Local",
    "USERPROFILE": "D:\\Profiles\\a",
    "TEMP": "D:\\Profiles\\a\\AppData\\Local\\Temp",
    "ProgramFiles(x86)": "C:\\Program Files (x86)",
    "APPDATA": "D:\\Profiles\\a\\AppData\\Roaming",
    "My-Data": "D:\\data",
    "My.Data": "D:\\data",
}


@pytest.fixture
def config(tmp_path, monkeypatch):
    """Writes a config file and loads it alone, without this computer's
    user config or FREEFALL_* folders, with the variables above set."""
    for env in ("FREEFALL_DATA_DIR", "FREEFALL_RUNS_DIR", "Q1", "D"):
        monkeypatch.delenv(env, raising=False)
    for env, value in VARIABLES.items():
        monkeypatch.setenv(env, value)

    def load(text="", platform="win32", **overrides):
        monkeypatch.setattr(sys, "platform", platform)
        path = tmp_path / "config.toml"
        path.write_text(text, encoding="utf-8")
        return load_config(path, overrides)

    return load


def test_a_data_dir_from_the_config_file_is_refused(config):
    with pytest.raises(ConfigError) as refused:
        config("data_dir = '%LOCALAPPDATA%\\Freefall'\n")
    assert str(refused.value) == (
        "data_dir has %LOCALAPPDATA%, which Freefall does not expand: use ~ or a full path"
        " (check FREEFALL_DATA_DIR or the config file)"
    )


def test_the_environment_variable_is_named(config, monkeypatch):
    monkeypatch.setenv("FREEFALL_DATA_DIR", "%USERPROFILE%\\Freefall Data")
    with pytest.raises(ConfigError, match=r"^data_dir has %USERPROFILE%.*\(check FREEFALL_DATA_DIR or"):
        config()


@pytest.mark.parametrize(
    "value, variable",
    [
        ("%TEMP%\\runs", "%TEMP%"),
        ("D:\\%ProgramFiles(x86)%\\runs", "%ProgramFiles(x86)%"),
        ("%appdata%\\r", "%appdata%"),
        ("%My-Data%\\runs", "%My-Data%"),
        ("%My.Data%\\runs", "%My.Data%"),
        ("D:\\5%%TEMP%\\runs", "%TEMP%"),
    ],
)
def test_a_runs_dir_is_refused_too(config, monkeypatch, value, variable):
    monkeypatch.setenv("FREEFALL_RUNS_DIR", value)
    with pytest.raises(ConfigError) as refused:
        config()
    assert str(refused.value).startswith(f"runs_dir has {variable}, which Freefall does not expand")
    assert str(refused.value).endswith("(check --runs-dir, FREEFALL_RUNS_DIR or the config file)")


def test_a_flag_is_checked_as_well(config):
    with pytest.raises(ConfigError, match="^runs_dir has %LOCALAPPDATA%"):
        config(runs_dir="%LOCALAPPDATA%\\Freefall\\runs")


@pytest.mark.parametrize(
    "folder",
    [
        "D:\\Profiles\\Jösé Ü\\Dätä Földer with spaces",
        "~\\Fréé Fall Data",
        ".",
        "Freefall data",
        "D:\\50% off\\Freefall",
        "D:\\100%\\Freefall",
        "D:\\Reports %Q1% data",
    ],
    ids=["absolute-non-ascii", "tilde", "dot", "relative", "one-percent", "trailing-percent", "unset-name"],
)
def test_other_folders_still_load(config, monkeypatch, folder):
    monkeypatch.setenv("FREEFALL_DATA_DIR", folder)
    monkeypatch.setenv("FREEFALL_RUNS_DIR", folder)
    cfg = config()
    # As written, or with its ~ already expanded: both are the folder the user named.
    assert cfg.data_dir == cfg.runs_dir
    assert cfg.data_dir in (folder, os.path.expanduser(folder))


def test_the_built_in_folder_is_never_refused(config, monkeypatch):
    """A profile folder that is called R%D%, with D set: the default follows
    the profile, which the user did not write as a setting."""
    monkeypatch.setenv("D", "x")
    home = "D:\\Profiles\\R%D%\\.freefall"
    monkeypatch.setattr(config_module, "Config", functools.partial(config_module.Config, data_dir=home))
    assert config().data_dir == home


@pytest.mark.parametrize("platform", ["darwin", "linux"])
def test_other_systems_are_unchanged(config, platform):
    cfg = config("data_dir = '%LOCALAPPDATA%/Freefall'\n", platform=platform)
    assert cfg.data_dir == "%LOCALAPPDATA%/Freefall"
