"""Canary's default language, using a synthetic Windows preference list."""

import ctypes
from types import SimpleNamespace
from unittest.mock import Mock

import pytest

from freefall import _win32
from freefall.audio import local_speech

SUPPORTED = local_speech.MODELS["canary:180m-flash"].languages


@pytest.fixture
def windows(monkeypatch):
    for module in (local_speech, _win32):
        monkeypatch.setattr(module, "sys", SimpleNamespace(platform="win32"))
    monkeypatch.delenv("FREEFALL_SPEECH_LANGUAGE", raising=False)
    monkeypatch.delenv("LANG", raising=False)
    kernel = Mock()
    monkeypatch.setattr(ctypes, "WinDLL", lambda *a, **kw: kernel, raising=False)
    return kernel.GetUserPreferredUILanguages


def preferences(tags, *, fail_read=False):
    names = "\0".join(tags) + "\0\0"

    def read(flags, count, buffer, size):
        assert flags == 0x8  # MUI_LANGUAGE_NAME
        length = ctypes.cast(size, ctypes.POINTER(ctypes.c_ulong)).contents
        if buffer is None:
            assert length.value == 0
        else:
            assert length.value == len(names)
            buffer[:] = names
            if fail_read:
                return False
        length.value = len(names)
        ctypes.cast(count, ctypes.POINTER(ctypes.c_ulong)).contents.value = len(tags)
        return True

    return read


@pytest.mark.parametrize(
    "tags, expected",
    [
        (["fr-CA", "en-US"], "fr"),
        (["ja-JP", "es-MX", "de-DE"], "es"),
        (["de-AT"], "de"),
        (["ja-JP"], "en"),
    ],
)
def test_canary_uses_first_supported_windows_language(windows, tags, expected):
    windows.side_effect = preferences(tags)
    assert local_speech.language(SUPPORTED) == expected


def test_existing_language_overrides_win_without_querying_windows(windows, monkeypatch):
    monkeypatch.setenv("FREEFALL_SPEECH_LANGUAGE", "es-MX")
    monkeypatch.setenv("LANG", "de_DE.UTF-8")
    assert local_speech.language(SUPPORTED) == "es"
    monkeypatch.delenv("FREEFALL_SPEECH_LANGUAGE")
    assert local_speech.language(SUPPORTED) == "de"
    windows.assert_not_called()


def test_unsupported_environment_language_still_tries_windows(windows, monkeypatch):
    monkeypatch.setenv("LANG", "C")
    windows.side_effect = preferences(["fr-FR"])
    assert local_speech.language(SUPPORTED) == "fr"


def test_failed_windows_query_keeps_the_model_default(windows):
    windows.return_value = False
    assert local_speech.language(SUPPORTED) == "en"
    windows.side_effect = preferences(["fr-FR"], fail_read=True)
    assert local_speech.language(SUPPORTED) == "en"
