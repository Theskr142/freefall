"""A room never quiet enough to count as silence: a boosted Windows microphone
or a fan next to it, at about EnergyVAD's -45 dBFS speech floor or louder from
the first moment. The floor was learned only from sound below that level, so
it never was: every utterance stayed open until the 20 s cap, one after
another, and `run --voice` sent the room to speech-to-text the whole time.
Now a sound that stays within 9 dB of its quietest moment
for 3 s is taken for the room. Quiet rooms, recorded speech and a long
request in an echoey room give the same boundaries as before.

Generated audio only: seeded low-passed noise at a set level, syllable-like
tones, and the `say` fixtures, alone or in a simulated echoey room.
"""

import array
import asyncio
import math
import random
from pathlib import Path

import pytest

from freefall.audio import EnergyVAD, read_wav
from freefall.audio.sources import resample
from freefall.audio.vad import rms_dbfs
from freefall.audio.voice import VoicePipeline

RATE = 16000
FIX = Path(__file__).parent / "fixtures" / "voice"


def room(seconds, dbfs, seed=7):
    """Steady low-passed noise at `dbfs` (RMS), like a fan or mic hiss."""
    rng = random.Random(seed)
    raw, lp = [], 0.0
    for _ in range(int(RATE * seconds)):
        lp = 0.9 * lp + 0.1 * rng.gauss(0, 1)
        raw.append(lp)
    gain = 32768 * 10 ** (dbfs / 20) / math.sqrt(sum(x * x for x in raw) / len(raw))
    return array.array("h", (int(x * gain) for x in raw))


def request(seconds, dbfs=-20.0):
    """A tone that rises and falls four times a second, like syllables."""
    amp = 32768 * 10 ** (dbfs / 20) * math.sqrt(2)
    return array.array(
        "h",
        (
            int(amp * (0.6 + 0.4 * math.sin(2 * math.pi * 4 * i / RATE)) * math.sin(2 * math.pi * 220 * i / RATE))
            for i in range(int(RATE * seconds))
        ),
    )


def over(noise, speech, at_s):
    out = array.array("h", noise)
    start = int(at_s * RATE)
    for i, v in enumerate(speech):
        out[start + i] = max(-32768, min(32767, out[start + i] + v))
    return out


def utterances(pcm, vad=None, chunk_ms=30):
    """(start, end) in seconds of each utterance the VAD hands on."""
    vad = vad or EnergyVAD(rate=RATE)
    data = pcm.tobytes() if isinstance(pcm, array.array) else pcm
    step = RATE * chunk_ms // 1000 * 2
    out = []
    for i in range(0, len(data), step):
        for e in vad.feed(data[i : i + step], emit_speech=False):
            if e.kind == "end":
                out.append((round(e.t - len(e.pcm) / 2 / RATE, 2), round(e.t, 2)))
    return out


# Where a request starts: its onset (start_ms) less the pre-roll (10 chunks).
ONSET = 0.09 - 0.3


@pytest.mark.parametrize("dbfs", [-45.0, -44.0, -40.0, -35.0])
@pytest.mark.parametrize("chunk_ms", [10, 30, 40])
def test_a_loud_room_ends_one_utterance_and_is_learned(dbfs, chunk_ms):
    # Used to stay open to the 20 s cap and open again at once. Now at most one
    # utterance, over once the room is learned (3 s, then the 0.5 s hangover).
    vad = EnergyVAD(rate=RATE)
    held = utterances(room(12.0, dbfs), vad, chunk_ms)
    assert len(held) <= 1 and all(end <= 3.5 + 0.06 for _, end in held), held
    assert vad.utterance() == b"", "nothing still held open"
    assert vad.noise_db == pytest.approx(dbfs, abs=2.0)  # the room, so it opens nothing more


@pytest.mark.parametrize("dbfs", [-45.0, -44.0, -40.0])
def test_a_request_in_a_loud_room_ends_like_one_in_a_quiet_room(dbfs):
    # The request alone, ending 0.5 s after it, as in a quiet room. Used to
    # be one utterance from 0 s: the room before it, then 0.3-1.4 s more.
    alone = (pytest.approx(5.0 + ONSET, abs=0.06), pytest.approx(5.0 + 1.5 + 0.5, abs=0.06))
    assert utterances(over(room(10.0, -60.0), request(1.5), at_s=5.0)) == [alone]
    loud = utterances(over(room(10.0, dbfs), request(1.5), at_s=5.0))
    assert loud[-1] == alone, loud


def transcriptions(pcm, chunk_ms):
    """Record exactly what reaches the final transcriber, without partials."""
    heard = []

    class STT:
        name = "fake:count"

        async def transcribe(self, pcm, rate):
            assert rate == RATE
            heard.append(pcm)
            return ""

    async def chunks():
        data = pcm.tobytes()
        step = RATE * chunk_ms // 1000 * 2
        for i in range(0, len(data), step):
            yield data[i : i + step], RATE

    pipeline = VoicePipeline(STT(), None, partial_every_s=3600)
    asyncio.run(pipeline.run(chunks()))
    assert not pipeline.stt_failures
    return heard


@pytest.mark.parametrize("chunk_ms", [30, 40])
def test_voice_sends_a_loud_room_to_speech_to_text_once(chunk_ms):
    heard = transcriptions(room(24.0, -44.0), chunk_ms)
    # Used to be 20 s of room, then the next 4 s of it at the end of input.
    assert [len(pcm) / 2 / RATE for pcm in heard] == [pytest.approx(3.5, abs=0.06)]


@pytest.mark.parametrize("chunk_ms", [30, 40])
@pytest.mark.parametrize("divisor", [1, 5], ids=["original", "quiet"])
@pytest.mark.parametrize("seed", range(120, 130))
def test_voice_hears_the_whole_request_after_learning_the_fan(seed, divisor, chunk_ms):
    # At reduced volume the phrase averages about 10 dB above the fan.
    # Its middle could survive even when the final words were lost.
    clip = dict(fixtures())["en_fast"]
    speech = array.array("h", (int(x / divisor) for x in clip))
    pcm = over(room(8, -40, seed=seed), speech, at_s=5)
    heard = transcriptions(pcm, chunk_ms)
    assert len(heard) == 2, [len(chunk) / 2 / RATE for chunk in heard]
    fan, request_pcm = heard
    assert len(fan) / 2 / RATE == pytest.approx(3.5, abs=0.06)
    phrase = pcm[5 * RATE : 5 * RATE + len(speech)].tobytes()
    assert request_pcm.find(phrase) >= 0, "missing or truncated request"


@pytest.mark.parametrize("chunk_ms", [10, 30, 40])
def test_short_opening_syllables_over_a_fan_are_kept_together(chunk_ms):
    # Either syllable alone is shorter than the 90 ms onset requirement.
    fan = room(8, -40)
    syllable = request(0.06, dbfs=-24)
    start = RATE * 5040 // 1000  # aligned to all three chunk sizes
    first = over(fan, syllable, at_s=5.04)
    assert len(transcriptions(first, chunk_ms)) == 1
    apart = over(first, syllable, at_s=6)
    assert len(transcriptions(apart, chunk_ms)) == 1
    both = over(first, syllable, at_s=5.28)
    heard = transcriptions(both, chunk_ms)
    assert len(heard) == 2
    assert both[start : start + int(0.3 * RATE)].tobytes() in heard[1]


def test_a_request_before_the_room_is_learned_ends_as_before():
    # Said in the first 3 s, before the room is learned: one utterance from
    # 0 s, room and request, which the noise escape ends within 0.8 s of the
    # request and which teaches the floor the room, as on main. Nothing more.
    vad = EnergyVAD(rate=RATE)
    pcm = over(room(30.0, -40.0), request(1.2), at_s=1.0)
    heard = utterances(pcm, vad)
    assert heard == utterances(pcm, EnergyVAD(rate=RATE, floor_window_ms=0))
    assert len(heard) == 1 and heard[0][0] <= 1.0 and 2.2 <= heard[0][1] <= 2.2 + 0.8, heard
    assert vad.utterance() == b""


def test_a_request_said_as_the_room_would_have_been_cut_is_heard_whole():
    # Used to be cut by the 20 s cap on the room utterance that opened at
    # 0 s: half the request in it ("Open a" sent as the task), the rest in the
    # next one.
    heard = utterances(over(room(23.0, -40.0), request(1.2), at_s=19.4))
    assert heard[-1] == (pytest.approx(19.4 + ONSET, abs=0.06), pytest.approx(19.4 + 1.2 + 0.5, abs=0.06)), heard


def test_the_floor_comes_back_down_when_the_room_goes_quiet():
    # Learned in a loud room, then the fan stops: a request too soft to open
    # over the fan (under -40 + 12 dB) is heard again.
    pcm = room(6.0, -40.0) + over(room(4.0, -65.0, seed=8), request(1.0, dbfs=-38.0), at_s=2.0)
    assert utterances(pcm)[-1] == (pytest.approx(8.0 + ONSET, abs=0.06), pytest.approx(9.0 + 0.5, abs=0.06))


def fixtures():
    for name in ("en_open_type", "fr_open_type", "ar_open_type", "en_fast", "en_stop", "cough"):
        pcm, rate = read_wav(FIX / f"{name}.wav")
        yield name, array.array("h", resample(pcm, rate, RATE))


@pytest.mark.parametrize("name, clip", list(fixtures()))
def test_quiet_rooms_and_recorded_speech_keep_their_boundaries(name, clip):
    cases = [clip, clip * 3]  # alone, and three times back to back
    for dbfs in (-60.0, -50.0, -46.0):
        lead = room(3.0, dbfs)
        under = room(len(clip) / RATE + 1.5, dbfs, seed=12)
        cases.append(lead + over(under, clip, at_s=0.0))
    for pcm in cases:
        assert utterances(pcm) == utterances(pcm, EnergyVAD(rate=RATE, floor_window_ms=0)), name


def spoken(clip):
    """`clip` without the silence before and after it."""
    step = RATE // 100
    loud = [i for i in range(0, len(clip), step) if rms_dbfs(clip[i : i + step].tobytes()) > -45.0]
    return clip[loud[0] : loud[-1] + step]


def echoey(pcm, rt60, direct_db, dbfs=-25.0):
    """`pcm` heard in a room that rings for `rt60` s (a Schroeder reverb: four
    combs, two all-passes), the direct sound `direct_db` above the echo."""
    n = len(pcm) + RATE
    dry = [float(v) for v in pcm] + [0.0] * RATE
    wet = [0.0] * n
    for ms in (29.7, 37.1, 41.1, 43.7):
        d, g = int(RATE * ms / 1000), 10 ** (-3 * ms / 1000 / rt60)
        comb = [0.0] * n
        for i in range(d, n):
            comb[i] = dry[i - d] + g * comb[i - d]
        wet = [a + b for a, b in zip(wet, comb)]
    for ms in (5.0, 1.7):
        d, g = int(RATE * ms / 1000), 0.7
        y = [0.0] * n
        for i in range(n):
            y[i] = -g * wet[i] + (wet[i - d] + g * y[i - d] if i >= d else 0.0)
        wet = y
    k = math.sqrt(sum(v * v for v in dry) / sum(v * v for v in wet) / 10 ** (direct_db / 10))
    mixed = [a + k * b for a, b in zip(dry, wet)]
    gain = 32768 * 10 ** (dbfs / 20) / math.sqrt(sum(v * v for v in mixed) / n)
    return array.array("h", (max(-32768, min(32767, int(v * gain))) for v in mixed))


@pytest.mark.parametrize(
    "order, gap_s, rt60, direct_db, chunk_ms",
    [
        (("fr_open_type", "en_open_type", "en_fast", "en_open_type", "ar_open_type"), 0.06, 0.8, 0.0, 30),
        (("fr_open_type", "fr_open_type", "en_fast", "ar_open_type", "en_open_type"), 0.0, 0.6, 0.0, 30),
        (("ar_open_type", "ar_open_type", "en_open_type", "en_fast", "ar_open_type"), 0.0, 1.0, 0.0, 30),
        (("fr_open_type", "fr_open_type", "en_fast", "ar_open_type", "en_open_type"), 0.0, 1.0, -3.0, 30),
        (("ar_open_type", "ar_open_type", "en_open_type", "en_fast", "ar_open_type"), 0.0, 1.0, -3.0, 40),
    ],
)
def test_a_long_request_in_an_echoey_room_keeps_its_boundaries(order, gap_s, rt60, direct_db, chunk_ms):
    # 10-13 s said without a pause, the mic far enough that the echo fills the
    # dips between words: no 3 s of it is steady like a room. Taking the room
    # to be the quietest moment alone used to lift the floor into the speech,
    # end the request after 4-10 s and never reopen it.
    clips = {name: spoken(clip) for name, clip in fixtures()}
    said = array.array("h")
    for name in order:
        said += clips[name] + array.array("h", [0] * int(gap_s * RATE))
    wet = echoey(said, rt60, direct_db)
    pcm = over(room(1.5 + len(wet) / RATE + 1.5, -60.0), wet, at_s=1.5)
    before = utterances(pcm, EnergyVAD(rate=RATE, floor_window_ms=0), chunk_ms)
    assert len(before) == 1 and before[0][1] >= 1.5 + len(said) / RATE
    assert utterances(pcm, chunk_ms=chunk_ms) == before
