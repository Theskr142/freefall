"""An explicit --config path loads the file the user named.

pathlib drops a leading ./ or .\\, so on Windows .\\~\\test.toml used to load
test.toml from the home folder, and .\\~file.toml from a sibling user's
folder. A path that starts with ./ or .\\, an absolute path and a plain
relative path are used as given. ~ alone, or ~ and a separator, still means
the current home.

Each candidate file sets a different max_turns, so a test sees which file
was read. HOME and USERPROFILE point at a temporary folder: no real user
config is read.
"""

import os
import sys
from pathlib import Path

import pytest

from freefall import config
from freefall.config import ConfigError, load_config

WINDOWS = pytest.mark.skipif(sys.platform != "win32", reason="backslash paths are Windows paths")

FILES = {
    "home/test.toml": 11,  # where ~\test.toml points
    "file.toml": 12,  # where ~file.toml points on Windows: a "file.toml" user's folder
    "work/~/test.toml": 21,
    "work/~file.toml": 22,
    "home/x.toml": 31,
    "work/x.toml": 41,
    "work/conf/x.toml": 42,
    "abs.toml": 51,
    "home/.config/freefall/config.toml": 61,
}


@pytest.fixture
def where(tmp_path, monkeypatch):
    for name, turns in FILES.items():
        f = tmp_path / name
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_text(f"max_turns = {turns}\n", encoding="utf-8")
    home = tmp_path / "home"
    for var in ("HOME", "USERPROFILE"):
        monkeypatch.setenv(var, str(home))
    # Windows guesses another user's folder next to the home folder only when
    # the home folder is named after the current user, as on a real machine.
    monkeypatch.setenv("USERNAME", home.name)
    for var in ("HOMEDRIVE", "HOMEPATH"):
        monkeypatch.delenv(var, raising=False)
    for var in [v for v in os.environ if v.startswith("FREEFALL_")]:
        monkeypatch.delenv(var)
    # The default search list is built at import from the real home folder.
    monkeypatch.setattr(config, "CONFIG_PATHS", [home / ".config" / "freefall" / "config.toml", config.CWD_CONFIG])
    monkeypatch.chdir(tmp_path / "work")
    assert Path.home() == home and Path("~").expanduser() == home
    return tmp_path


def turns(path):
    return load_config(path).max_turns


@pytest.mark.parametrize(
    "path, expected",
    [
        ("./~/test.toml", 21),
        ("./~file.toml", 22),
        pytest.param(".\\~\\test.toml", 21, marks=WINDOWS),
        pytest.param(".\\~file.toml", 22, marks=WINDOWS),
        pytest.param(".\\~/test.toml", 21, marks=WINDOWS),
        pytest.param("./~\\test.toml", 21, marks=WINDOWS),
    ],
)
def test_a_path_from_the_current_folder_loads_that_file(where, path, expected):
    assert turns(path) == expected


@pytest.mark.parametrize(
    "path, expected",
    [
        ("~/x.toml", 31),
        pytest.param("~\\x.toml", 31, marks=WINDOWS),
        ("x.toml", 41),
        ("conf/x.toml", 42),
        pytest.param("conf\\x.toml", 42, marks=WINDOWS),
        ("./x.toml", 41),
        pytest.param(".\\x.toml", 41, marks=WINDOWS),
    ],
)
def test_home_and_plain_relative_paths_are_unchanged(where, path, expected):
    assert turns(path) == expected


def test_an_absolute_path_is_unchanged(where):
    assert turns(str(where / "abs.toml")) == 51
    assert turns(where / "abs.toml") == 51


def test_without_config_the_user_config_still_loads(where):
    assert load_config().max_turns == 61


def test_a_home_path_given_as_a_path_object_still_expands(where):
    assert turns(Path("~") / "x.toml") == 31


@WINDOWS
def test_on_windows_a_tilde_name_is_a_file_here(where):
    # Python would read file.toml next to the home folder, as if a user named
    # file.toml existed.
    assert turns("~file.toml") == 22


def expanded(monkeypatch):
    """Record which paths go through expanduser, which still runs."""
    calls = []
    original = Path.expanduser

    def spy(self):
        calls.append(str(self))
        return original(self)

    monkeypatch.setattr(Path, "expanduser", spy)
    return calls


@pytest.mark.parametrize("name", ["~file.toml", "~bob/x.toml"])
def test_the_windows_branch_never_expands_a_tilde_name(where, monkeypatch, name):
    from freefall.config import explicit_config_path

    monkeypatch.setattr(sys, "platform", "win32")
    calls = expanded(monkeypatch)
    assert explicit_config_path(name) == Path(name) and calls == []


@pytest.mark.parametrize("platform", ["darwin", "linux"])
@pytest.mark.parametrize("name", ["~file.toml", "~bob/x.toml"])
def test_macos_and_linux_still_expand_a_tilde_name_as_before(where, monkeypatch, platform, name):
    # There expanduser takes ~NAME to a real user's home. For a user that does
    # not exist, pathlib raises, as it did before this change.
    from freefall.config import explicit_config_path

    def outcome(resolve):
        try:
            return resolve()
        except RuntimeError as exc:
            return f"RuntimeError: {exc}"

    before = outcome(lambda: Path(name).expanduser())
    monkeypatch.setattr(sys, "platform", platform)
    calls = expanded(monkeypatch)
    assert outcome(lambda: explicit_config_path(name)) == before and calls == [str(Path(name))]


@pytest.mark.parametrize("platform", ["win32", "darwin", "linux"])
@pytest.mark.parametrize("name", ["./~file.toml", "./~/test.toml", "x.toml"])
def test_no_platform_expands_a_path_from_here(where, monkeypatch, platform, name):
    from freefall.config import explicit_config_path

    monkeypatch.setattr(sys, "platform", platform)
    calls = expanded(monkeypatch)
    assert explicit_config_path(name) == Path(name) and calls == []


def test_the_resolved_path_is_not_expanded_again(where):
    from freefall.config import explicit_config_path

    path = explicit_config_path("./~/test.toml")
    assert not path.is_absolute() and path.parts[0] == "~"
    assert path.read_text(encoding="utf-8") == "max_turns = 21\n"


def test_a_missing_file_still_says_which_path(where):
    with pytest.raises(ConfigError, match="cannot read config"):
        load_config("./~/missing.toml")
