"""Stop a running voice task and discard even a full backlog."""

import asyncio
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest

from freefall import audio, cli
from freefall.audio import local_speech, session
from freefall.config import Config
from freefall.decide.local import LocalDecider
from freefall.safety import KillSwitch

SPEECH = b"\x40\x1f" * 1600
SILENCE = bytes(16000)


def answering(results):
    """Fork-only, with #445: answer exactly the questions asked, as a real decider does.

    Each result is an exception to raise or a list of probabilities, each
    given to every question (the address check and, for partials, INTENT_COMPLETE).
    """
    results = iter(results)

    def decide(questions, **_):
        result = next(results)
        if isinstance(result, BaseException):
            raise result
        return [SimpleNamespace(name=q.name, kind=q.kind, probability=p) for p in result for q in questions]

    return decide


def start(monkeypatch, chunks, words, run, switch, log, *, file=False, release=None):
    # Exercise a supported microphone with a simulated lock state on every CI host.
    monkeypatch.setattr(session, "platform", "darwin")
    stt = SimpleNamespace(name="fixture", transcribe=AsyncMock(side_effect=words))
    monkeypatch.setattr(audio, "make_stt", lambda *_: stt)
    monkeypatch.setattr(audio, "wav_chunks" if file else "mic_chunks", chunks)
    args = SimpleNamespace(voice_file="test.wav" if file else None, live=False)
    return session.run_continuous(
        args, SimpleNamespace(stt="fake"), LocalDecider(), switch, run, log.append, release_input=release
    )


@pytest.mark.parametrize("available", [False, True])
def test_required_wake_word_checked_before_input(monkeypatch, available):
    args = SimpleNamespace(voice_file="test.wav", live=False, require_wake_word=True)
    pipe = SimpleNamespace(had_final_decision_failure=False, run=AsyncMock())
    if available:
        pipe.require_wake_word = False
    monkeypatch.setattr(audio, "VoicePipeline", lambda *a, **kw: pipe)
    monkeypatch.setattr(audio, "make_stt", lambda *_: SimpleNamespace(name="fixture"))

    async def chunks():
        yield SILENCE, 16000

    def open_source(*args, **kwargs):
        assert available and pipe.require_wake_word
        return chunks()

    monkeypatch.setattr(audio, "wav_chunks", open_source)
    log = []
    result = asyncio.run(session.run_continuous(args, Config(), LocalDecider(), KillSwitch(), AsyncMock(), log.append))
    if available:
        pipe.run.assert_awaited_once()
        assert result == 1  # no addressed utterance
    else:
        pipe.run.assert_not_awaited()
        assert result == 2 and any("wake word filter is unavailable" in line for line in log)


@pytest.mark.parametrize(
    "ending",
    [
        "stop",
        "spoken French",
        "escape",
        "lock",
        "idle",
        "disconnect",
        "eof",
        "stt",
        "source cancelled",
        "cancel",
    ],
)
def test_stop_with_an_active_task_and_full_queue(monkeypatch, ending):
    async def scenario():
        running, full = asyncio.Event(), asyncio.Event()
        audio_closed, task_closed, released = asyncio.Event(), asyncio.Event(), asyncio.Event()
        switch, log, started = KillSwitch(), [], []
        unlocked = True
        monkeypatch.setattr(session, "desktop_unlocked", lambda: unlocked)
        words = ["open notes"] + ["scroll down"] * session.MAX_PENDING
        words.append(RuntimeError("private STT details") if ending == "stt" else "Freefall, stop!")
        if ending == "spoken French":
            words[-1] = "Arrête, s’il te plaît."

        async def run(text):
            started.append(text)
            running.set()
            try:
                await asyncio.Future()
            except asyncio.CancelledError:
                # Even a provider that suppresses cancellation cannot resume the queue.
                assert released.is_set() and switch.stopped
                return True
            finally:
                task_closed.set()

        async def chunks():
            nonlocal unlocked
            try:
                for i in range(1 + session.MAX_PENDING):
                    yield SPEECH, 16000
                    yield SILENCE, 16000
                    if i == 0:
                        await running.wait()
                full.set()
                if ending == "escape":
                    switch.on_escape(1)
                    switch.on_escape(1.2)
                elif ending == "lock":
                    unlocked = False
                elif ending == "idle":
                    monkeypatch.setattr(session, "IDLE_SECONDS", 0)
                elif ending == "disconnect":
                    raise OSError("lost input")
                elif ending == "source cancelled":
                    raise asyncio.CancelledError
                elif ending == "eof":
                    yield SPEECH, 16000
                    return
                elif ending != "cancel":
                    yield SPEECH, 16000
                    yield SILENCE, 16000
                await asyncio.Future()
            finally:
                audio_closed.set()

        job = asyncio.create_task(start(monkeypatch, chunks, words, run, switch, log, release=released.set))
        await full.wait()
        if ending == "cancel":
            job.cancel()
            with pytest.raises(asyncio.CancelledError):
                await job
        else:
            expected = {"disconnect": 2, "eof": 2, "stt": 3, "source cancelled": 2}
            assert await job == expected.get(ending, 1)
        assert audio_closed.is_set() and task_closed.is_set() and released.is_set() and switch.stopped
        assert started == ["open notes"]
        assert f"({session.MAX_PENDING} waiting)" in " ".join(log)
        assert "private STT details" not in " ".join(log)
        assert log[-1] == "voice listening off"

    asyncio.run(asyncio.wait_for(scenario(), 2))


def test_late_transcript_cannot_start_work_or_reopen_a_blocked_source(monkeypatch):
    async def scenario():
        switch, log, run = KillSwitch(), [], AsyncMock()
        monkeypatch.setattr(session, "desktop_unlocked", lambda: True)

        async def late(*args):
            switch.trigger("monitor stopped")
            try:
                await asyncio.Future()
            except asyncio.CancelledError:
                return "scroll down"

        async def chunks():
            yield SPEECH, 16000
            yield SILENCE, 16000
            await asyncio.Future()

        assert await start(monkeypatch, chunks, late, run, switch, log) == 1
        run.assert_not_awaited()
        assert all("scroll down" not in line for line in log)

    asyncio.run(asyncio.wait_for(scenario(), 2))


def test_overflow_drops_only_newest_and_file_drains(monkeypatch):
    async def scenario():
        monkeypatch.setattr(session, "MAX_PENDING", 2)
        running, ready = asyncio.Event(), asyncio.Event()
        switch, log, started = KillSwitch(), [], []
        words = ["open notes", "type stop", "scroll down", "close notes"]

        async def run(text):
            started.append(text)
            running.set()
            await ready.wait()
            return True

        async def chunks(*args, **kwargs):
            for i in range(len(words)):
                yield SPEECH, 16000
                yield SILENCE, 16000
                if i == 0:
                    await running.wait()
            ready.set()

        assert await start(monkeypatch, chunks, words, run, switch, log, file=True) == 0
        assert started == words[:-1]
        assert sum("queue full" in line for line in log) == 1

    asyncio.run(asyncio.wait_for(scenario(), 2))


def test_long_utterances_are_checked_only_once_and_eof_finishes_the_last(monkeypatch, tmp_path):
    monkeypatch.setattr(session, "platform", "linux")
    path = tmp_path / "requests.wav"
    audio.write_wav(path, (SPEECH * 20 + SILENCE * 2) * 2 + SPEECH * 20, 16000)
    words = ["open notes", "unrelated conversation", "then scroll down"]
    stt = SimpleNamespace(name="fixture", transcribe=AsyncMock(side_effect=words))
    run = AsyncMock(return_value=True)
    log = []
    playback = audio.wav_chunks
    monkeypatch.setattr(audio, "wav_chunks", lambda path, realtime: playback(path, realtime=False))
    monkeypatch.setattr(audio, "make_stt", lambda *_: stt)
    args = SimpleNamespace(voice_file=str(path), live=False)
    cfg = SimpleNamespace(stt="fake", partial_every_s=0)
    rc = asyncio.run(session.run_continuous(args, cfg, LocalDecider(), KillSwitch(), run, log.append))
    assert rc == 0 and stt.transcribe.await_count == len(words)
    assert [call.args[0] for call in run.await_args_list] == [words[0], words[2]]
    assert "voice ignored" in log and words[1] not in " ".join(log)


@pytest.mark.parametrize(
    "scores,code",
    [([None], 3), ([None, 0.0], 3), ([0.0], 1), ([None, 1.0], 0)],
)
def test_file_distinguishes_decision_failure_from_background_speech(monkeypatch, scores, code):
    async def chunks(*args, **kwargs):
        for i in range(len(scores)):
            if i:
                yield SILENCE, 16000
            yield SPEECH, 16000  # The last decision happens at EOF.

    answers = [RuntimeError("private detail") if p is None else [p] for p in scores]
    monkeypatch.setattr(LocalDecider, "decide", AsyncMock(side_effect=answering(answers)))
    run, log = AsyncMock(return_value=True), []
    words = ["private transcript", "open notes"][: len(scores)]
    assert asyncio.run(start(monkeypatch, chunks, words, run, KillSwitch(), log, file=True)) == code
    assert [call.args[0] for call in run.await_args_list] == (["open notes"] if code == 0 else [])
    output = " ".join(log)
    assert ("voice decision failed" in output) == (code == 3)
    assert ("--decider" in output) == (code == 3)
    assert ("no utterance addressed" in output) == (code == 1)
    assert "private" not in output


def test_mic_reports_a_failed_decision_and_keeps_listening(monkeypatch):
    monkeypatch.setattr(session, "desktop_unlocked", lambda: True)
    decisions = AsyncMock(side_effect=answering([[], TimeoutError(), [1.0]]))
    monkeypatch.setattr(LocalDecider, "decide", decisions)
    run, log = AsyncMock(return_value=False), []

    async def chunks():
        for _ in range(3):
            yield SPEECH, 16000
            yield SILENCE, 16000
        await asyncio.Future()

    job = start(monkeypatch, chunks, ["private transcript"] * 2 + ["open notes"], run, KillSwitch(), log)
    assert asyncio.run(asyncio.wait_for(job, 2)) == 1
    run.assert_awaited_once_with("open notes")
    assert sum("voice decision failed" in line and "--decider" in line for line in log) == 1
    assert "private transcript" not in " ".join(log)


def test_locked_desktop_never_opens_the_microphone(monkeypatch):
    monkeypatch.setattr(session, "desktop_unlocked", lambda: False)
    run = AsyncMock()
    rc = asyncio.run(start(monkeypatch, lambda: pytest.fail("opened mic"), [], run, KillSwitch(), []))
    assert rc == 1
    run.assert_not_awaited()


@pytest.mark.parametrize(
    "options,platform,message",
    [
        (["--voice-file", "test.wav", "--live"], "win32", "dry-run only"),
        (["--voice-file", "test.wav", "--live", "--yes-live"], "darwin", "dry-run only"),
        (["--voice"], "linux", "not supported on Linux yet"),
        (["--voice", "--live"], "linux", "not supported on Linux yet"),
    ],
)
def test_unsupported_sources_stop_before_confirmation_capture_or_audio(monkeypatch, capsys, options, platform, message):
    monkeypatch.setattr(session, "platform", platform)
    monkeypatch.setattr(cli, "_run_async", lambda *_: pytest.fail("started capture"))
    monkeypatch.setattr("builtins.input", lambda *_: pytest.fail("prompted for live mode"))
    monkeypatch.setattr(audio, "make_stt", lambda *_: pytest.fail("created speech provider"))
    command = ["run", "--continuous", *options]
    assert cli.main(command) == 2
    assert message in capsys.readouterr().err

    # A direct caller also cannot use a recording for live input.
    args = cli.build_parser().parse_args(command)
    run, log = AsyncMock(), []
    rc = asyncio.run(session.run_continuous(args, Config(), LocalDecider(), KillSwitch(), run, log.append))
    assert rc == 2 and message in log[0]
    run.assert_not_awaited()


def test_continuous_source_checked_before_local_model_and_capture(monkeypatch, capsys):
    monkeypatch.setattr(session, "platform", "darwin")
    monkeypatch.setattr(cli, "_run_async", lambda *_: pytest.fail("started capture"))
    problem = Mock(return_value="speech model is missing")
    monkeypatch.setattr(local_speech, "problem", problem)
    command = ["run", "--continuous", "--stt", "parakeet:v3"]

    assert cli.main([*command, "--voice-file", "test.wav", "--live"]) == 2
    assert "dry-run only" in capsys.readouterr().err
    problem.assert_not_called()

    assert cli.main([*command, "--voice"]) == 2
    assert "speech model is missing" in capsys.readouterr().err
    problem.assert_called_once_with("parakeet:v3")


@pytest.mark.parametrize(
    "spec,endpoint,cloud",
    [
        ("openai:whisper-1", "https://speech.example/v1", True),
        ("groq:whisper", "https://speech.example/v1", True),
        ("gemini:flash", "https://speech.example/v1beta", True),
        ("deepseek:asr", "https://speech.example", True),
        ("openai-compatible:asr", "https://speech.example/v1", True),
        ("openai-compatible:asr", "http://localhost:8000/v1", False),
        ("openai:whisper-1", "http://[::1]:8000/v1", False),
        ("whisper-local", "http://127.0.0.1:8178/v1", False),
        ("parakeet:v3", "", False),
        ("canary:180m-flash", "", False),
        ("whisper:small", "", False),
        ("whisper:turbo", "", False),
        ("fake:test", "", False),
    ],
)
def test_listening_line_discloses_cloud_speech_before_microphone_opens(monkeypatch, spec, endpoint, cloud):
    cfg = Config(stt=spec)
    monkeypatch.setattr(Config, "api_key", lambda *_: "fixture")
    vendor = spec.split(":")[0]
    monkeypatch.setenv(f"FREEFALL_{vendor.upper().replace('-', '_')}_BASE_URL", endpoint)
    monkeypatch.setattr(session, "platform", "win32")
    monkeypatch.setattr(session, "desktop_unlocked", lambda: True)
    args = SimpleNamespace(voice_file=None, live=False)
    switch, log, run = KillSwitch(), [], AsyncMock()

    async def chunks():
        switch.trigger("test complete")
        yield SILENCE, 16000

    def open_microphone():
        (line,) = [line for line in log if line.startswith("LISTENING continuously")]
        assert ("every utterance is sent to cloud speech-to-text" in line.lower()) == cloud
        assert "speech.example" not in line
        return chunks()

    monkeypatch.setattr(audio, "mic_chunks", open_microphone)
    rc = asyncio.run(session.run_continuous(args, cfg, LocalDecider(), switch, run, log.append))
    assert rc == 1 and switch.reason == "test complete"
    run.assert_not_awaited()


@pytest.mark.parametrize("policy", [False, True], ids=["explicit", "kept-local"])
@pytest.mark.parametrize("entry", ["cli", "session"])
def test_continuous_speech_off_refuses_before_capture(monkeypatch, capsys, policy, entry):
    from freefall.safety.egress import keep_unnamed_local

    cfg = Config(provider="ollama:demo", decider="local", stt="off")
    if policy:
        cfg.stt = "openai:example"
        keep_unnamed_local(cfg, "local planner")
        assert cfg.stt == "off"
    monkeypatch.setattr(session, "platform", "win32")
    monkeypatch.setattr(session, "desktop_unlocked", lambda: True)
    monkeypatch.setattr(audio, "mic_chunks", lambda: pytest.fail("opened microphone"))
    command = ["run", "--voice", "--continuous", "--no-tap"]
    if entry == "cli":
        monkeypatch.setattr(cli, "_config_from_args", lambda _: cfg)
        monkeypatch.setattr(cli, "_run_async", lambda *_: pytest.fail("started capture"))
        assert cli.main(command) == 2
        message = capsys.readouterr().err
    else:
        args = cli.build_parser().parse_args(command)
        run, log = AsyncMock(), []
        assert asyncio.run(session.run_continuous(args, cfg, LocalDecider(), KillSwitch(), run, log.append)) == 2
        run.assert_not_awaited()
        message = "\n".join(log)
    assert "speech-to-text is off" in message and "--stt" in message
    assert "LISTENING" not in message and "cloud" not in message


def test_missing_speech_key_never_opens_continuous_input(monkeypatch):
    monkeypatch.setattr(session, "platform", "win32")
    monkeypatch.setattr(session, "desktop_unlocked", lambda: True)
    monkeypatch.setattr(Config, "api_key", lambda *_: None)
    monkeypatch.setattr(audio, "mic_chunks", lambda: pytest.fail("microphone opened"))
    args = SimpleNamespace(voice_file=None, live=False)
    log, run = [], AsyncMock()
    cfg = Config(stt="gemini:gemini-3.1-flash-lite")
    rc = asyncio.run(session.run_continuous(args, cfg, LocalDecider(), KillSwitch(), run, log.append))
    assert rc == 2 and "nothing was recorded" in log[0]
    assert not any("LISTENING" in line for line in log)
    run.assert_not_awaited()


@pytest.mark.parametrize(
    "args",
    [
        [],
        ["--text", "open notes"],
        ["--voice", "--text", "open notes"],
        ["--voice", "--voice-file", "fixture.wav"],
        ["--voice", "--voice-file", ""],
        ["--voice-file", " "],
        ["--voice", "--live", "--no-tap"],
        ["--voice", "--live", "--no-confirm"],
        ["--voice", "--live", "--stt", "fake:scroll down"],
        ["--voice", "--live", "--decider", "fake"],
    ],
)
def test_invalid_continuous_options_never_start_capture(monkeypatch, args):
    monkeypatch.setattr(session, "platform", "win32")
    monkeypatch.setattr(cli, "_run_async", lambda *_: pytest.fail("started the CLI"))
    assert cli.main(["run", "--continuous", *args]) == 2
