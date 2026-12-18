"""A speech model on this computer whose engine cannot start.

The model files and the local-stt packages can be in place while ONNX Runtime
still fails to load; on Windows it raises "DLL load failed" when the Microsoft
C++ runtime is missing. `run --voice-file` used to transcribe the whole file
anyway, try the load again for every partial and final, and end with
"could not transcribe 2 utterances (ImportError); check the speech-to-text
service, its key and the network". A model on this computer has none of those.

Now the voice pipeline loads the model while it reads the audio, transcribes
nothing until the model is in, and stops with the engine's reason when it
cannot start. Offline fakes only: a meta path finder makes `import
onnxruntime` fail, and mock modules stand in for a working engine.
"""

import array
import asyncio
import importlib.abc
import math
import sys
import threading
import time
from unittest.mock import MagicMock

import pytest

from freefall.audio import local_speech, write_wav
from freefall.audio.local_speech import LocalSpeechError
from freefall.audio.stt import make_stt
from freefall.audio.voice import VoicePipeline
from freefall.cli import main
from freefall.config import Config
from freefall.server.session import Session

from test_voice_local import _fake_capture

SPEC = "parakeet:v3"
RATE = local_speech.RATE
DLL = "DLL load failed while importing onnxruntime_pybind11_state: The specified module could not be found."
MESSAGE = (
    f"The speech model {SPEC} could not start: {DLL} "
    "On Windows, install the latest Microsoft Visual C++ Redistributable (x64), then try again."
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
    wave = numpy.frombuffer.return_value.astype.return_value.__truediv__.return_value
    wave.__len__.return_value = RATE  # long enough for the recognizer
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


def chunks(pcm, read, pace_s=0.005):
    async def gen():
        for i in range(0, len(pcm), STEP):
            await asyncio.sleep(pace_s)  # a source waits for audio between chunks
            read.append(i)
            yield pcm[i : i + STEP], RATE

    return gen()


def live_mic(pcm):
    """A microphone that records from its first read on, in real time. What
    was said before that read is lost, as with the stream sounddevice opens."""
    said_from = time.monotonic()  # the request starts once listening is announced

    async def gen():
        i = int((time.monotonic() - said_from) / CHUNK_S) * STEP
        while i < len(pcm):
            await asyncio.sleep(max(0.0, said_from + (i // STEP + 1) * CHUNK_S - time.monotonic()))
            yield pcm[i : i + STEP], RATE
            i += STEP

    return gen()


def slow_load(asr, seconds):
    asr.load_model.side_effect = lambda *a, **kw: time.sleep(seconds) or asr.load_model.return_value


def test_cli_voice_names_an_engine_that_cannot_start_and_stops(broken, tmp_path, monkeypatch, capsys):
    code = run_cli(tmp_path, monkeypatch, TWO_UTTERANCES)
    out = capsys.readouterr().out
    assert code == 2, out
    assert f"voice input unavailable: {MESSAGE}" in out
    assert "speech-to-text failed" not in out and "(ImportError)" not in out
    assert broken.attempts == 1, "one load, not one per partial and final"


def test_nothing_is_transcribed_and_the_run_stops_when_the_engine_cannot_start(broken):
    read = []
    pipe = VoicePipeline(make_stt(SPEC, Config()), None)
    # A microphone in real time, with a second of silence before anyone speaks.
    with pytest.raises(LocalSpeechError) as err:
        asyncio.run(pipe.run(chunks(silence(1.0) + tone(1.5) + silence(0.8), read, pace_s=CHUNK_S)))
    assert str(err.value) == MESSAGE
    assert pipe.stt_failures == [] and pipe.events == [] and broken.attempts == 1
    # The failed load stops the run at the next chunk, not at the end of an utterance.
    assert read and read[-1] < int(1.0 * RATE * 2), "it stops before the speech starts"


def test_speech_during_a_slow_load_is_heard_in_full(working, monkeypatch):
    heard = []

    def transcribe(self, pcm, rate, language_hint=""):
        samples = array.array("h")
        samples.frombytes(pcm[: len(pcm) // 2 * 2])
        heard.append(sum(1 for s in samples if abs(s) > 1000) / rate)  # seconds of tone
        return "Open a new tab."

    monkeypatch.setattr(local_speech.Model, "transcribe", transcribe)
    slow_load(working, 0.5)
    pipe = VoicePipeline(make_stt(SPEC, Config()), None)
    events = asyncio.run(pipe.run(live_mic(silence(0.2) + tone(1.0) + silence(0.8))))
    assert [e.text for e in events if e.kind == "final"] == ["Open a new tab."]
    assert working.load_model.call_count == 1
    # 92% of a 1.0 s tone is above the threshold. The tone starts at 0.2 s,
    # so a microphone opened only after the 0.5 s load would keep 0.64 s.
    assert max(heard) > 0.85, heard


def test_stopping_while_the_model_loads_does_not_wait_for_it(working):
    slow_load(working, 1.5)
    pipe = VoicePipeline(make_stt(SPEC, Config()), None)

    async def go():
        run = asyncio.create_task(pipe.run(chunks(TWO_UTTERANCES, [], pace_s=CHUNK_S)))
        await asyncio.sleep(0.2)
        t0 = time.monotonic()
        run.cancel()
        await asyncio.gather(run, return_exceptions=True)
        return time.monotonic() - t0

    assert asyncio.run(go()) < 0.5


def test_cli_voice_runs_the_task_after_loading_the_model(working, tmp_path, monkeypatch, capsys):
    code = run_cli(tmp_path, monkeypatch, TWO_UTTERANCES)
    out = capsys.readouterr().out
    assert code == 0, out
    assert "task: Open a new tab." in out and "voice input unavailable" not in out
    assert working.load_model.call_count == 1


def test_serve_prints_one_note_instead_of_a_thread_traceback(broken, monkeypatch, capsys):
    hooks, threads = [], []

    class Recorded(threading.Thread):
        def start(self):
            threads.append(self)
            super().start()

    monkeypatch.setattr(threading, "excepthook", hooks.append)
    monkeypatch.setattr(local_speech.threading, "Thread", Recorded)
    local_speech.preload(SPEC)
    for t in threads:
        t.join(10)
    out = capsys.readouterr()
    assert len(threads) == 1 and hooks == []
    assert out.out.splitlines() == [f"note: push to talk will not work yet. {MESSAGE}"]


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
        (MemoryError(), "MemoryError", False),
        (OSError("."), "OSError", False),
        (OSError("first line\nsecond line"), "first line", False),
    ],
)
def test_the_reason_is_kept_and_only_a_dll_failure_gets_the_windows_hint(exc, reason, hint):
    message = str(local_speech.cannot_start(SPEC, exc))
    assert message.startswith(f"The speech model {SPEC} could not start: {reason}.")
    assert ("Visual C++ Redistributable" in message) is hint
