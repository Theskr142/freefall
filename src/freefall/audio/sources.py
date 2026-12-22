"""Audio sources yielding mono PCM16 chunks: WAV files (real-time paced or
fast) and the live microphone (optional `voice` extra)."""

from __future__ import annotations

import array
import asyncio
import os
import wave
from pathlib import Path
from typing import AsyncGenerator

CHUNK_MS = 30


def read_wav(path: str | Path) -> tuple[bytes, int]:
    """Return (mono PCM16LE bytes, sample_rate). Reject incomplete frames before transcription."""
    with wave.open(str(path), "rb") as w:
        if w.getsampwidth() != 2:
            raise ValueError("only 16-bit PCM WAV is supported")
        rate = w.getframerate()
        ch = w.getnchannels()
        frames = w.getnframes()
        data = w.readframes(frames)
        if len(data) != frames * ch * 2:
            raise ValueError("truncated PCM WAV: audio ends before the declared frame count")
        # getnframes() rounds down. A further read stays inside the WAV data chunk.
        if w.readframes(1):
            raise ValueError("truncated PCM WAV: incomplete final frame")
    if ch == 1:
        return data, rate
    if ch == 2:
        # Advance one iterator twice per frame without copying or slicing the samples.
        stereo = iter(memoryview(data).cast("h"))
        mono = array.array("h", ((left + right) // 2 for left, right in zip(stereo, stereo, strict=True)))
        return mono.tobytes(), rate
    samples = array.array("h")
    samples.frombytes(data)
    mono = array.array("h", (sum(samples[i : i + ch]) // ch for i in range(0, len(samples), ch)))
    return mono.tobytes(), rate


def write_wav(path: str | Path, pcm: bytes, rate: int) -> None:
    if rate <= 0:
        raise ValueError("WAV sample rate must be positive")
    if len(pcm) % 2:
        raise ValueError("PCM16 audio must contain whole samples")
    with wave.open(str(path), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(rate)
        w.writeframes(pcm)


def resample(pcm: bytes, src: int, dst: int) -> bytes:
    """Linear resampling of mono PCM16, good enough for speech."""
    if len(pcm) % 2:
        raise ValueError("PCM16 audio must contain whole samples")
    if src == dst:
        return pcm
    s = array.array("h")
    s.frombytes(pcm)
    n = int(len(s) * dst / src)
    if src > dst > 0 and src % dst == 0:
        # Every output lands on an input sample. Keep the same floor length.
        step = src // dst
        return s[: n * step : step].tobytes()
    out = array.array("h", [0]) * n
    if 2 * src == 3 * dst:
        # 24 kHz to 16 kHz: each triple yields its first sample and the midpoint
        # of the other two. A trailing pair contributes only its first sample.
        out[::2] = s[:-1:3]
        for i, a, b in zip(range(1, n, 2), s[1::3], s[2::3]):
            out[i] = int((a + b) / 2)  # truncate toward zero, including negative halves
        return out.tobytes()
    for i in range(n):
        pos = i * src / dst
        j = int(pos)
        frac = pos - j
        a = s[j] if j < len(s) else 0
        b = s[j + 1] if j + 1 < len(s) else a
        out[i] = int(a + (b - a) * frac)
    return out.tobytes()


def _voice_file(path: str | Path) -> str | Path:
    # PowerShell can pass ~ through to --voice-file. Keep explicit ./~/ paths literal.
    return Path(path).expanduser() if str(path).startswith(("~/", "~" + os.sep)) else path


def _read_voice_file(path: str | Path) -> tuple[bytes, int]:
    source = _voice_file(path)
    try:
        return read_wav(source)
    except OSError as exc:
        # Keep the user's spelling in errors so a profile name cannot break redirected output.
        if exc.filename == str(source):
            exc.filename = str(path)
        raise


def check_voice_file(path: str | Path) -> None:
    """Raise what `wav_chunks` would for a file that is missing or no WAV it
    can play. A pipe can be read only once, so it is left for `wav_chunks`."""
    source = Path(_voice_file(path))
    if not (source.is_fifo() or source.is_char_device()):
        _read_voice_file(path)


async def wav_chunks(
    path: str | Path, realtime: bool = True, chunk_ms: int = CHUNK_MS
) -> AsyncGenerator[tuple[bytes, int], None]:
    pcm, rate = _read_voice_file(path)
    step = rate * chunk_ms // 1000 * 2
    for i in range(0, len(pcm), step):
        if realtime:
            await asyncio.sleep(chunk_ms / 1000)
        yield pcm[i : i + step], rate


async def mic_chunks(rate: int = 16000, chunk_ms: int = CHUNK_MS) -> AsyncGenerator[tuple[bytes, int], None]:
    """Live microphone via sounddevice (pip install 'freefall[voice]')."""
    try:
        import sounddevice as sd
    except ImportError as exc:  # pragma: no cover - optional
        raise RuntimeError("live mic needs the voice extra: pip install 'freefall[voice]'") from exc
    loop = asyncio.get_running_loop()
    q: asyncio.Queue[bytes | RuntimeError] = asyncio.Queue()

    def fail(message: str) -> None:
        # Raise on the reader's side. Normal EOF would flush a cut-off phrase.
        loop.call_soon_threadsafe(q.put_nowait, RuntimeError(message))

    def cb(indata, frames, t, status) -> None:
        if status and status.input_overflow:
            # The device can keep recording across a gap in the request.
            fail("microphone dropped audio. Restart voice input and repeat your request.")
            return
        loop.call_soon_threadsafe(q.put_nowait, bytes(indata))

    def finished() -> None:
        fail("microphone stream stopped unexpectedly. Check your input device and try again.")

    blocksize = rate * chunk_ms // 1000
    with sd.RawInputStream(
        samplerate=rate,
        channels=1,
        dtype="int16",
        blocksize=blocksize,
        callback=cb,
        finished_callback=finished,
    ):
        while True:
            pcm = await q.get()
            if isinstance(pcm, RuntimeError):
                raise pcm
            yield pcm, rate
