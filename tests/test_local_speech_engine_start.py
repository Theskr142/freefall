"""A speech model on this computer whose engine cannot start.

The model files and the local-stt packages can be in place while ONNX Runtime
still fails to load; on Windows it raises "DLL load failed" when the Microsoft
C++ runtime is missing. `run --voice-file` used to transcribe the whole file
anyway, try the load again for every partial and final, and end with
"could not transcribe 2 utterances (ImportError); check the speech-to-text
service, its key and the network". A model on this computer has none of those.

Now the model still loads when somebody first speaks, and a failed warm-up
still leaves the last transcription in charge. When the engine cannot start
for that one either, the run ends with the engine's reason instead of listening
on. Offline fakes only: a meta path finder makes `import onnxruntime` fail, and
mock modules stand in for a working engine.
"""

import array
import asyncio
import importlib.abc
import math
import sys
import threading
from types import SimpleNamespace
from unittest.mock import MagicMock

import pytest

from freefall.audio import local_speech, write_wav
from freefall.audio.local_speech import EngineCannotStart, LocalSpeechError
from freefall.audio.stt import make_stt
from freefall.audio.voice import VoicePipeline, stt_failure_reason
from freefall.cli import main
from freefall.config import Config
from freefall.server.session import Session

from test_voice_local import _fake_capture

SPEC = "parakeet:v3"
RATE = local_speech.RATE
DLL = "DLL load failed while importing onnxruntime_pybind11_state: The specified module could not be found."
MESSAGE = (
    f"The speech model {SPEC} could not start: {DLL} "
    "If Windows did not block the file, install the latest Microsoft Visual C++ Redistributable (x64), then start Freefall again."
)
VOICED = b"\x00\x10\x00\xf0" * 80  # speech-like PCM16 for push to talk, not silence


def tone(seconds, amp=8000, freq=220):
    n = int(RATE * seconds)
    return array.array("h", (int(amp * math.sin(2 * math.pi * freq * i / RATE)) for i in range(n))).tobytes()


def silence(seconds):
    return b"\x00\x00" * int(RATE * seconds)


TWO_UTTERANCES = silence(0.3) + tone(1.5) + silence(0.8) + tone(1.5) + silence(0.8)
CHUNK_S = 0.03
STEP = int(RATE * CHUNK_S) * 2  # 30 ms chunks, as wav_chunks and the microphone give


class NoEngine(importlib.abc.MetaPathFinder):
    """`import onnxruntime` fails the way a missing Windows DLL makes it fail."""

    def __init__(self):
        self.attempts = 0

    def find_spec(self, name, path=None, target=None):
        if name == "onnxruntime" or name.startswith("onnxruntime."):
            self.attempts += 1
            raise ImportError(DLL)
        return None


@pytest.fixture
def installed(monkeypatch):
    monkeypatch.setattr(local_speech, "_model", None)
    monkeypatch.setattr(local_speech, "problem", lambda _spec: None)  # files and packages are in place


@pytest.fixture
def broken(installed, monkeypatch):
    monkeypatch.setitem(sys.modules, "numpy", MagicMock())
    monkeypatch.setitem(sys.modules, "onnx_asr", MagicMock())
    monkeypatch.delitem(sys.modules, "onnxruntime", raising=False)
    finder = NoEngine()
    monkeypatch.setattr(sys, "meta_path", [finder, *sys.meta_path])
    return finder


@pytest.fixture
def working(installed, monkeypatch):
    numpy = MagicMock()
    # Long enough for the recognizer, however the samples are scaled.
    for wave in (
        numpy.frombuffer.return_value.astype.return_value.__truediv__.return_value,
        numpy.multiply.return_value,
    ):
        wave.__len__.return_value = RATE
    asr = MagicMock()
    asr.load_model.return_value.recognize.return_value = "Open a new tab."
    monkeypatch.setitem(sys.modules, "numpy", numpy)
    monkeypatch.setitem(sys.modules, "onnx_asr", asr)
    monkeypatch.setitem(sys.modules, "onnxruntime", MagicMock())
    return asr


def run_cli(tmp_path, monkeypatch, pcm):
    wav = tmp_path / "request.wav"
    write_wav(wav, pcm, RATE)
    script = tmp_path / "script.txt"
    script.write_text('press cmd+t\ndone "opened a new tab"\n')
    monkeypatch.setenv("FREEFALL_FAKE_SCRIPT_FILE", str(script))
    conf = tmp_path / "c.toml"
    conf.write_text(f'data_dir = "{tmp_path.as_posix()}"\nruns_dir = "{(tmp_path / "runs").as_posix()}"\n')
    _fake_capture(monkeypatch)
    argv = ["run", "--config", str(conf), "--provider", "fake:scripted", "--decider", "local", "--no-tap"]
    return main([*argv, "--voice-file", str(wav), "--stt", SPEC])


def test_cli_voice_names_an_engine_that_cannot_start_and_stops(broken, tmp_path, monkeypatch, capsys):
    code = run_cli(tmp_path, monkeypatch, TWO_UTTERANCES)
    out = capsys.readouterr().out
    assert code == 2, out
    assert f"voice input unavailable: {MESSAGE}" in out
    assert "speech-to-text failed" not in out and "(ImportError)" not in out
    assert "Still listening" not in out and "check the speech-to-text service" not in out


def listen(pcm, stt, then=()):
    """Run the pipeline as the CLI does. Returns it and the chunks it read."""
    read = []

    async def source():
        for part in (pcm, *then):
            for i in range(0, len(part), STEP):
                await asyncio.sleep(0)
                read.append(part)
                yield part[i : i + STEP], RATE

    pipe = VoicePipeline(stt, None, partial_every_s=float("inf"), warm_stt=stt.warm)
    return pipe, read, pipe.run(source())


def test_the_first_speech_ends_the_run_when_the_engine_cannot_start(broken):
    later = silence(0.5)
    pipe, read, run = listen(silence(0.3) + tone(1.5) + silence(1.5), make_stt(SPEC, Config()), then=[later])
    with pytest.raises(EngineCannotStart) as err:
        asyncio.run(run)
    assert str(err.value) == MESSAGE
    assert later not in read, "it does not go on listening"
    assert pipe.stt_failures == [] and pipe.events == []


def test_silence_loads_nothing_and_reports_nothing(broken):
    pipe, _, run = listen(silence(2.0), make_stt(SPEC, Config()))
    assert asyncio.run(run) == [] and pipe.stt_failures == []
    assert broken.attempts == 0


@pytest.mark.parametrize("exc", [RuntimeError("out of memory"), LocalSpeechError("not downloaded")])
def test_a_failure_that_may_pass_keeps_listening(working, monkeypatch, exc):
    failed = []

    def transcribe(self, pcm, rate, language_hint=""):
        if not failed:
            failed.append(exc)
            raise exc
        return "Open a new tab."

    monkeypatch.setattr(local_speech.Model, "transcribe", transcribe)
    pipe, _, run = listen(TWO_UTTERANCES, make_stt(SPEC, Config()))
    events = asyncio.run(run)
    assert [e.kind for e in events] == ["stt_error", "final"]
    assert pipe.stt_failures == [type(exc).__name__]


def test_the_warm_up_failing_alone_does_not_end_the_run(working):
    model = working.load_model.return_value
    working.load_model.side_effect = [OSError("file in use"), model, model]
    _, _, run = listen(TWO_UTTERANCES, make_stt(SPEC, Config()))
    assert [e.kind for e in asyncio.run(run)] == ["final", "final"]


def test_a_stopped_continuous_session_gets_the_whole_reason():
    # audio/session.py reports the stop with this text.
    assert stt_failure_reason(local_speech.cannot_start(SPEC, ImportError(DLL))) == MESSAGE
    assert stt_failure_reason(LocalSpeechError("private")) == "LocalSpeechError"


def test_cli_voice_runs_the_task_after_loading_the_model(working, tmp_path, monkeypatch, capsys):
    code = run_cli(tmp_path, monkeypatch, TWO_UTTERANCES)
    out = capsys.readouterr().out
    assert code == 0, out
    assert "task: Open a new tab." in out and "voice input unavailable" not in out
    assert working.load_model.call_count == 1


def test_a_failed_preload_is_one_note_instead_of_a_thread_traceback(broken, monkeypatch, capsys):
    hooks, threads = [], []

    class Recorded(threading.Thread):
        def start(self):
            threads.append(self)
            super().start()

    monkeypatch.setattr(threading, "excepthook", hooks.append)
    monkeypatch.setattr(local_speech.threading, "Thread", Recorded)
    problems = []
    local_speech.preload(SPEC, on_problem=problems.append)
    local_speech.preload(SPEC)  # nobody asked for the reason
    for t in threads:
        t.join(10)
    assert len(threads) == 2 and hooks == []
    assert problems == [MESSAGE]
    assert capsys.readouterr() == ("", "")


def test_push_to_talk_keeps_the_overlay_short_and_logs_the_reason(broken):
    async def go():
        session = Session(Config(stt=SPEC, provider="fake:scripted", decider="local"))
        events = []

        async def emit(kind, **data):
            events.append((kind, data))

        session.emit = emit
        await session.listen(VOICED)
        await session.close()
        return events, session.last_error

    events, last_error = asyncio.run(go())
    # The engine could not transcribe, so the app may use its own speech-to-text.
    short = {"code": "audio", "message": "Speech model not ready. See Settings.", "speech_fallback": True}
    assert events == [("error", short)]
    assert last_error == MESSAGE


def test_a_failed_load_is_tried_again_once_the_engine_works(broken, monkeypatch):
    with pytest.raises(LocalSpeechError):
        local_speech._run(SPEC, None)
    monkeypatch.setattr(sys, "meta_path", [f for f in sys.meta_path if f is not broken])
    monkeypatch.setitem(sys.modules, "onnxruntime", MagicMock())
    local_speech._run(SPEC, None)
    assert local_speech._model is not None and sys.modules["onnx_asr"].load_model.call_count == 1


@pytest.mark.parametrize(
    "exc, reason, hint",
    [
        (ImportError(DLL), DLL.rstrip("."), True),
        (
            RuntimeError("[ONNXRuntimeError] : 7 : INVALID_PROTOBUF : Load model failed:Protobuf parsing failed."),
            "[ONNXRuntimeError] : 7 : INVALID_PROTOBUF : Load model failed:Protobuf parsing failed",
            False,
        ),
        (
            ImportError(f"\n\nIMPORTANT: PLEASE READ THIS\n\nOriginal error was: {DLL}\n"),
            f"Original error was: {DLL[:-1]}",
            True,
        ),
        (MemoryError(), "MemoryError", False),
        (OSError("."), "OSError", False),
        (OSError("first line\nsecond line"), "first line", False),
    ],
)
def test_the_reason_is_kept_and_only_a_dll_failure_gets_the_windows_hint(exc, reason, hint):
    message = str(local_speech.cannot_start(SPEC, exc))
    assert message.startswith(f"The speech model {SPEC} could not start: {reason}.")
    assert ("Visual C++ Redistributable" in message) is hint


@pytest.fixture
def unloadable(monkeypatch):
    """The packages are installed, but Windows cannot load the engine."""
    package = SimpleNamespace(read_text=lambda _name: "pip")
    calls = []

    def load(name):
        calls.append(name)
        if name == "onnxruntime":
            raise ImportError(DLL)

    fake = SimpleNamespace(metadata=SimpleNamespace(distribution=lambda _name: package), import_module=load)
    monkeypatch.setattr(local_speech, "importlib", fake)
    monkeypatch.setattr(local_speech, "python_supported", lambda: True)
    monkeypatch.setattr(local_speech, "installed", lambda _spec: True)
    monkeypatch.setattr(local_speech, "_model", None)
    local_speech._runtime_imports.cache_clear()
    yield calls
    local_speech._runtime_imports.cache_clear()


def test_the_readiness_check_names_the_missing_runtime_not_a_reinstall(unloadable, tmp_path, monkeypatch, capsys):
    assert local_speech.problem(SPEC) == MESSAGE
    assert not local_speech.runtime_available() and local_speech.downloaded() is None
    assert main(["speech-model", "status"]) == 0
    assert capsys.readouterr().out.startswith("needs-runtime\n")
    monkeypatch.setattr(local_speech, "install", lambda *a: pytest.fail("downloaded a model that cannot run"))
    assert main(["speech-model", "install", SPEC]) == 1
    assert capsys.readouterr().out == f"error {MESSAGE}\n"
    assert run_cli(tmp_path, monkeypatch, TWO_UTTERANCES) == 2
    assert f"error: {MESSAGE}" in capsys.readouterr().err
    with pytest.raises(LocalSpeechError) as err:
        local_speech._run(SPEC, None)
    assert str(err.value) == MESSAGE
    assert unloadable.count("onnxruntime") == 1, "the failed import is not repeated"
