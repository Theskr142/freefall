"""Energy VAD with adaptive noise floor and hangover. Pure Python.

The utterance ends after `hangover_ms` of silence. A steady sound below the
speech level (a fan or a hum close to the mic) is not silence to an energy
gate, so on its own it would keep the utterance open until it stops or
`max_utterance_s`. Noise escape: once the sound after the speech has stayed
at least `noise_escape_db` under its loudest part and within
`noise_steady_db` of one level for `noise_escape_ms`, the utterance ends
anyway. Dips between syllables can fall below the speech gate. A deep dip
lasting at least 40 ms breaks the steady run even below that gate.
A shorter hangover was measured and dropped: below 500 ms it cut off words
said after a short pause (docs/benchmarks.md, end-of-speech replay).
"""

from __future__ import annotations

import array
import math
from collections import deque
from dataclasses import dataclass, field


def rms_dbfs(pcm: bytes) -> float:
    s = array.array("h")
    s.frombytes(pcm[: len(pcm) // 2 * 2])
    if not s:
        return -120.0
    if hasattr(math, "sumprod"):
        # Short integer sums are faster on loud PCM on Windows. Divide only once
        # so the final partial block has the same weight per sample.
        block_size = 80
        energy = 0
        for i in range(0, len(s), block_size):
            block = s[i : i + block_size]
            energy += math.sumprod(block, block)
    else:  # Python 3.11
        energy = sum(x * x for x in s)
    acc = energy / len(s)
    if acc <= 0:
        return -120.0
    return 20 * math.log10(math.sqrt(acc) / 32768.0)


@dataclass
class VADEvent:
    kind: str  # start | speech | end
    pcm: bytes = b""  # whole utterance so far (speech) or final (end)
    t: float = 0.0  # seconds since stream start


@dataclass
class EnergyVAD:
    rate: int = 16000
    margin_db: float = 12.0  # above the noise floor
    min_db: float = -45.0  # absolute floor for speech
    start_ms: int = 90  # speech needed to open
    hangover_ms: int = 500  # silence needed to close
    noise_escape_ms: int = 750  # steady noise this long after speech closes too (0: off)
    noise_escape_db: float = 10.0  # at least this far below the loudest speech
    noise_steady_db: float = 6.0  # and within this range of levels the whole time
    max_utterance_s: float = 20.0
    floor_window_ms: int = field(default=3000, kw_only=True)  # steady room noise (0: off)
    noise_db: float = -60.0
    _voiced_samples: int = 0
    _silent_samples: int = 0
    _steady_samples: int = 0  # how long the sound has been steady and quiet
    _steady_lo: float = 0.0  # the range of levels in that run
    _steady_hi: float = 0.0
    _dip_samples: int = field(default=0, init=False)
    _peak_db: float = -120.0  # loudest chunk of this utterance
    _active: bool = False
    _buf: bytearray = field(default_factory=bytearray)
    _pre: list[bytes] = field(default_factory=list)
    _total_samples: int = 0
    _recent: deque[tuple[float, int]] = field(default_factory=deque, init=False, repr=False)
    _recent_samples: int = field(default=0, init=False)
    _room_gate_db: float | None = field(default=None, init=False)
    _onset_gap_samples: int = field(default=0, init=False)

    @property
    def _t(self) -> float:
        return self._total_samples / self.rate

    def feed(self, pcm: bytes, *, emit_speech: bool = True) -> list[VADEvent]:
        """Process every sample. Callers can skip the growing speech snapshot between partials."""
        # Count PCM16 samples so fractional milliseconds survive across chunks.
        if not pcm:
            return []
        samples = len(pcm) // 2
        self._total_samples += samples
        db = rms_dbfs(pcm)
        gate = self.noise_db + self.margin_db
        if self._room_gate_db is not None:
            gate = min(gate, self._room_gate_db)
        voiced = db > max(self.min_db, gate)
        if not voiced and not self._active:
            self.noise_db = 0.95 * self.noise_db + 0.05 * db
        self._room(db, samples)
        out: list[VADEvent] = []
        if not self._active:
            # Over a learned fan, short syllables can be separated by dips
            # below the gate. Keep the first one for up to one hangover of
            # gaps. Only voiced samples count toward start_ms.
            if voiced:
                self._voiced_samples += samples
                self._peak_db = max(self._peak_db, db)
            elif self._voiced_samples:
                self._onset_gap_samples += samples
                if self._room_gate_db is None or self._onset_gap_samples * 1000 >= self.hangover_ms * self.rate:
                    self._voiced_samples = self._onset_gap_samples = 0
                    self._peak_db = -120.0
            if samples:
                self._pre.append(pcm)
            if not self._onset_gap_samples:
                self._pre = self._pre[-10:]
            if self._voiced_samples * 1000 >= self.start_ms * self.rate:
                self._active = True
                self._onset_gap_samples = 0
                self._silent_samples = 0
                self._steady_samples = 0
                self._buf = bytearray(b"".join(self._pre))
                out.append(VADEvent("start", t=self._t))
            return out
        self._buf.extend(pcm)
        if voiced:
            self._peak_db = max(self._peak_db, db)
        self._silent_samples = 0 if voiced else self._silent_samples + samples
        self._steady(db, voiced, samples)
        if emit_speech:
            out.append(VADEvent("speech", bytes(self._buf), self._t))
        escaped = self.noise_escape_ms > 0 and self._steady_samples * 1000 >= self.noise_escape_ms * self.rate
        if escaped:
            # That steady sound is the room now: the next request has to rise
            # above it, and the noise alone opens nothing.
            self.noise_db = max(self.noise_db, self._steady_hi)
        if (
            self._silent_samples * 1000 >= self.hangover_ms * self.rate
            or escaped
            or len(self._buf) / 2 / self.rate >= self.max_utterance_s
        ):
            out.append(VADEvent("end", bytes(self._buf), self._t))
            self._active = False
            self._voiced_samples = 0
            self._peak_db = -120.0
            self._buf = bytearray()
            self._pre = []
        return out

    def utterance(self) -> bytes:
        """The open utterance so far (pre-roll included), or b"" between utterances."""
        return bytes(self._buf) if self._active else b""

    def _steady(self, db: float, voiced: bool, samples: int) -> None:
        """Track quiet, steady sound without counting silence toward its duration."""
        if not voiced and self._steady_samples:
            # A hum can drift across the gate. Only a sustained dip well below
            # its level should separate the similar peaks of quiet syllables.
            level = (self._steady_lo + self._steady_hi) / 2
            if level - db > self.noise_steady_db:
                self._dip_samples += samples
                if self._dip_samples * 1000 >= 40 * self.rate:
                    self._steady_samples = 0
                return
        self._dip_samples = 0
        if not voiced:
            return
        if db > self._peak_db - self.noise_escape_db:
            self._steady_samples = 0  # speech-loud: not noise
            return
        lo, hi = min(self._steady_lo, db), max(self._steady_hi, db)
        if self._steady_samples and hi - lo <= self.noise_steady_db:
            self._steady_lo, self._steady_hi = lo, hi
            self._steady_samples += samples
        else:  # the first quiet chunk, or the level moved: a new run starts here
            self._steady_lo = self._steady_hi = db
            self._steady_samples = samples

    def flush(self) -> list[VADEvent]:
        if self._active and self._buf:
            self._active = False
            pcm, self._buf = bytes(self._buf), bytearray()
            return [VADEvent("end", pcm, self._t)]
        return []

    def _room(self, db: float, samples: int) -> None:
        """Learn steady noise even when it exceeds the speech threshold from startup.

        A fan close to the mic can keep opening utterances up to the time
        limit. Raise the floor only to the quietest chunk in a steady window.
        Quiet sound between utterances can still bring it back down.
        """
        if self.floor_window_ms <= 0 or not samples:
            return
        self._recent.append((db, samples))
        self._recent_samples += samples
        window = self.floor_window_ms * self.rate
        while (self._recent_samples - self._recent[0][1]) * 1000 >= window:
            self._recent_samples -= self._recent.popleft()[1]
        if self._recent_samples * 1000 >= window:
            quietest = min(d for d, _ in self._recent)
            # The 10 ms fan fixture can span 8 dB. Echo can flatten continuous
            # speech to a 10 dB range, inside the default 12 dB speech margin.
            loudest = max(d for d, _ in self._recent)
            if loudest <= quietest + min(self.margin_db, 9.0):
                # Once steady noise has held an utterance open, its measured
                # peak is a better reference than the full speech margin.
                # Cap the gate at twice the peak power (+3 dB) for both
                # onset and hangover so softer words can keep it open.
                if loudest < self.min_db:
                    self._room_gate_db = None
                elif self._active and quietest > self.noise_db:
                    self._room_gate_db = loudest + 3.0
                self.noise_db = max(self.noise_db, quietest)
