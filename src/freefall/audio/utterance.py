"""What a push-to-talk recording asks for, before anything is planned.

  heard_speech(pcm, rate)   False for silence: nothing is transcribed (or sent
                            to a cloud speech service) for a recording without
                            a single loud enough moment
  clean_transcript(text)    drops the non-speech tags speech-to-text writes for
                            noise ("[BLANK_AUDIO]", "(coughing)", "[gunshot]", "♪")
  is_stop(text)             True when the whole utterance is a stop word
                            ("stop", "arrête", "توقف" ...): the session stops
                            the running task instead of starting a new one

Stop words are whole utterances only, so "stop the timer" stays a task.
"""

from __future__ import annotations

import re
import unicodedata

from .vad import rms_dbfs

# Quieter than this in every 30 ms window: digital or near silence. Far below
# speech from any microphone (about -40 to -15 dBFS), so a quiet speaker
# still gets through; a noisy room does too and is left to the transcript check.
SILENCE_DBFS = -55.0
_WINDOW_S = 0.03


def heard_speech(pcm: bytes, rate: int) -> bool:
    step = max(2, int(rate * _WINDOW_S) * 2)
    silence = bytes(min(step, len(pcm)))
    for i in range(0, len(pcm), step):
        # Skip digital silence without copying each window. A short tail still gets measured.
        if pcm.startswith(silence, i):
            continue
        if rms_dbfs(pcm[i : i + step]) > SILENCE_DBFS:
            return True
    return False


# [BLANK_AUDIO], [ Silence ], (coughs), (music), *laughs*, ♪ ... ♪
# A digit between ( ) or * * is something that was said: "(212) 555-0100", "5 * 3 * 2".
_TAGS = re.compile(r"\[[^\]]*\]|\([^()\d]*\)|\*[^*\d]*\*|[♪♫]+")

# In 'type "Call (212) 555-0147"', the area code belongs to the text.
# Match through the closing quote, past any apostrophes or inner quotes.
# The recognizer can still add punctuation and noise tags after the request.
_CLEANUP = re.compile(
    r"""(\btype)\s+(".*?"|'.*?'|“.*?”|‘.*?’)"""
    rf"(?=(?:{_TAGS.pattern}|[\s.,!?]|please\b)*+$)"
    rf"|(?:{_TAGS.pattern}|\s)+",
    re.IGNORECASE,
)


def clean_transcript(text: str) -> str:
    """The spoken words only; "" when the transcript holds nothing but noise tags."""
    words = _CLEANUP.sub(lambda m: f"{m[1]} {m[2]}" if m[1] else " ", text or "").strip()
    if not any(unicodedata.category(ch)[0] in "LN" for ch in words):
        return ""
    return words


def _norm(text: str) -> str:
    """Lower case, no punctuation except ' and -, no combining marks (Arabic
    short vowels, decomposed accents), single spaces."""
    s = unicodedata.normalize("NFD", text.replace("’", "'").lower())
    s = "".join(
        " " if unicodedata.category(ch)[0] == "P" and ch not in "'-" else ch
        for ch in s
        if unicodedata.category(ch) != "Mn"
    )
    return " ".join(s.split()).strip(" '-")


_STOP_WORDS = {
    # English
    "stop",
    "stop it",
    "stop now",
    "stop that",
    "stop stop",
    "cancel",
    "cancel that",
    "cancel it",
    "abort",
    "halt",
    "never mind",
    "nevermind",
    "that's enough",
    "freeze",
    # French
    "arrête",
    "arrete",
    "arrêtez",
    "arretez",
    "arrête-toi",
    "arrête toi",
    "arrête ça",
    "stoppe",
    "annule",
    "annuler",
    "arrêter",
    "arrête maintenant",
    "ça suffit",
    # Spanish, Portuguese
    "para",
    "pare",
    "detente",
    "alto",
    "cancela",
    "basta",
    "parar",
    "para ya",
    "detener",
    "cancelar",
    "ya basta",
    "pare agora",
    "chega",
    # German
    "stopp",
    "abbrechen",
    "aufhören",
    "hör auf",
    "stoppen",
    "anhalten",
    "es reicht",
    # Italian, Polish
    "ferma",
    "fermati",
    "annulla",
    "zatrzymaj",
    "przestań",
    "anuluj",
    # Arabic (with and without the article and hamza forms)
    "توقف",
    "وقف",
    "قف",
    "أوقف",
    "اوقف",
    "كفى",
    "إلغاء",
    "الغاء",
    "ألغ",
    "الغ",
    # Hebrew
    "עצור",
    "עצרי",
    "תעצור",
    "תעצרי",
    "עצור עכשיו",
    "הפסק",
    "הפסיקי",
    "תפסיק",
    "תפסיקי",
    "מספיק",
    "די",
    "ביטול",
    "בטל",
    "תבטל",
    "עזוב",
    "לא משנה",
    "סטופ",
    # Hindi, Chinese, Japanese, Korean, Russian
    "रुको",
    "बंद करो",
    "रुक जाओ",
    "रुकिए",
    "रोको",
    "बस करो",
    "रद्द करो",
    "停",
    "停止",
    "停下",
    "别动",
    "取消",
    "止めて",
    "やめて",
    "ストップ",
    "止まれ",
    "止まって",
    "やめてください",
    "止めてください",
    "停止してください",
    "キャンセル",
    "中止",
    "멈춰",
    "그만",
    "정지",
    "그만해",
    "그만하세요",
    "멈춰줘",
    "멈추세요",
    "취소",
    "중지",
    "стоп",
    "остановись",
    "хватит",
    "отмена",
    "остановитесь",
    "стой",
    "прекрати",
    "перестань",
    "отмени",
}
_STOP_WORDS = {_norm(w) for w in _STOP_WORDS}
_POLITE = "|".join(
    _norm(w)
    for w in "hey|ok|okay|please|freefall|s'il te plait|por favor|bitte|من فضلك|"
    "בבקשה|пожалуйста|주세요|per favore|proszę".split("|")
)
_LEAD = re.compile(rf"^(?:(?:{_POLITE})\s+)+")
_TRAIL = re.compile(rf"(?:\s+(?:{_POLITE}))+$")


def is_stop(text: str) -> bool:
    s = _norm(clean_transcript(text))
    s = _TRAIL.sub("", _LEAD.sub("", s)).strip()
    if s in _STOP_WORDS:
        return True
    # "stop, stop" / "arrête arrête"
    parts = s.split()
    return len(parts) in (2, 3) and len(set(parts)) == 1 and parts[0] in _STOP_WORDS
