"""The always-on live session: one realtime model hears the user and watches
the screen; its function calls become Freefall line commands.

    mic PCM ──────────────┐
    screen frames (≤fps) ─┼─> LiveBackend (Gemini Live / OpenAI Realtime / Qwen)
                          │         │ tool calls          │ transcripts, audio
                          │         v                     v
                          │   act / find / check / say / task   -> client bubble, speaker
                          │     │      │      │            └─ delegate -> planner loop
                          │     │      │      └─ Decider (Decisions API)
                          │     │      └─ Resolver: AX tree -> grounding model
                          │     └─ Session.live_act -> safety gate -> computer.commands
"""

from __future__ import annotations

import asyncio
import json
import re
import time
from dataclasses import dataclass, field
from io import BytesIO
from typing import Any
from weakref import WeakKeyDictionary

from PIL import Image, ImageChops

from .. import draw
from ..audio.utterance import is_stop
from ..commands import MUTATING, NAME_KEYS, POINTER, VERB_ALIASES, Command, Rejected, element_name, parse_line
from ..decide.base import Question
from ..elements import ElementTable, _clean_text
from ..platforms import resolve_platform
from ..providers.base import ProviderError
from ..redact import MARK, error_text, redact_provider_text
from ..types import Frame, ToolSpec
from .base import PER_MINUTE, LiveBackend, LiveEvent, Usage
from .resolve import STOP, TEXT_INPUTS, Found, Resolver, SeveralFields


def live_prompt(platform: str | None = None) -> str:
    """Use the client's keyboard, falling back to the brain's platform for older clients."""
    platform = resolve_platform(platform)
    computer = {"macos": "Mac", "windows": "Windows PC", "linux": "Linux desktop"}[platform]
    return _LIVE_TEMPLATE.format(computer=computer, mod="cmd" if platform == "macos" else "ctrl")


_LIVE_TEMPLATE = """You are Freefall, a voice and screen assistant on the user's {computer}. You hear the user live and see their screen as a video (about one frame per second; the newest frame is the current screen).

Act with tools as soon as the request is clear, even mid-sentence; harmless steps need no permission. Keep spoken replies to a few words and never read out coordinates.

Tools:
- act(lines): run Freefall command lines in order, one per item:
    click @"target"    double @"target"    move @"target"    scroll @"target" 0 400
    type "text"        press enter         press {mod}+a       wait 300
  @"target" is a short description of a visible element ("search field", "Search button", "second result"); Freefall locates it. A ref from find (@t1) also works. Never write pixel coordinates.
  The two numbers of scroll are how far, in pixels to the right and down: 0 400 is about half a page down, 0 -400 up. scroll @"page" 0 400 scrolls in the middle of the window.
  To fill a field: click @"the field", then type "text", then press enter if it should submit.
- find(target): check whether an element exists and where; returns a ref like t1.
- check(question): yes/no question about the current screen, answered by a fast verifier. Use it to confirm an outcome instead of guessing.
- say(text): show a short message on screen (for things the user must read).
- draw(lines): draw on the user's screen to show where, never acting, one line per item:
    circle @"target" 30    step 1 @"target" "Type here"    label @"target" "This one"    arrow 40 40 @"target"
    answer "a written answer with details"    clear
  @"target" becomes the target's centre. Drawings fade after a few seconds; Esc clears them.
- task(op, text): op "delegate" hands long or multi-app jobs to the planner (it works while you keep talking; you get a note when it ends), "add" notes a task for later, "status" lists tasks, "stop" stops the delegated job.

If a tool fails, fix it or tell the user in a few words. If the user corrects you, follow the correction. Spelled letters ("J E V") mean that exact word."""

LIVE_PROMPT = live_prompt()

# Windows and Linux in Background mode: one app, and not the user's keyboard.
ONE_APP = """

Here you see and act on one app only, in the background; the user may be working in another window. Instead of the above:
- To write into a field: type @"the field" "text", without a click. The text is added to what is in it.
- No shortcut with ctrl, alt or win works, so you cannot replace the text that is in a field: say so.
- What opens in another app does not show."""

# The Windows and Linux apps show words and draw nothing.
WORDS_ONLY = """- Nothing can be drawn or pointed at on this computer. The user reads your replies as text, and your voice may be off. To show where something is, name it exactly as it is written on the screen and say where it is ("Export, at the top right").
"""
# How much of a text is shown: the Mac has a small bubble, the others print
# whole lines.
SPOKEN_CHARS, SAY_CHARS, WORDS_CHARS = 400, 300, 4000


def without_drawing(prompt: str) -> str:
    return prompt[: prompt.index("- draw(lines)")] + WORDS_ONLY + prompt[prompt.index("- task(op, text)") :]


ACT_LINE_LIMIT = 12
OUT_RATE = 24_000  # the agent's voice, PCM16 mono, to the client
# Agent voice counts as still playing this long after its estimated end:
# the client starts playing a little after the audio arrives here.
PLAYBACK_SLACK_S = 1.0
NOT_PLAYING = float("-inf")
STALLED_S = 2.0  # a send of sound that takes longer: the line stood still
BARGED_IN = "stopped: the user started talking over you"
HEARD_STOP = "refused: the user said stop; nothing runs until they ask again"
# What a running act has done so far. The answer to a stop or an error says
# it, or the model does it all again.
RAN: WeakKeyDictionary[asyncio.Task, dict] = WeakKeyDictionary()

TOOLS = [
    ToolSpec(
        "act",
        'Run Freefall command lines in order (click @"target", type "text", press KEY, scroll, wait). Use @"description" or a find ref instead of coordinates.',
        {
            "type": "object",
            "properties": {
                "lines": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": f"One command per item, at most {ACT_LINE_LIMIT} per call.",
                }
            },
            "required": ["lines"],
        },
    ),
    ToolSpec(
        "find",
        "Locate a visible UI element by description. Returns a ref (t1, t2...) for act, or found=false.",
        {"type": "object", "properties": {"target": {"type": "string"}}, "required": ["target"]},
    ),
    ToolSpec(
        "check",
        "Ask a fast verifier a yes/no question about the current screen, e.g. 'Does the result list show Jev?'.",
        {"type": "object", "properties": {"question": {"type": "string"}}, "required": ["question"]},
    ),
    ToolSpec(
        "say",
        "Show a short message to the user on screen.",
        {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]},
    ),
    ToolSpec(
        "draw",
        'Draw on the user\'s screen to show where (circle, arrow, step badge, label, answer card, clear). Never acts. Use @"description" for a place.',
        {
            "type": "object",
            "properties": {
                "lines": {"type": "array", "items": {"type": "string"}, "description": "One draw line per item."}
            },
            "required": ["lines"],
        },
    ),
    ToolSpec(
        "task",
        "Task list and delegation. op: delegate (planner runs a long job in the background), add, status, stop.",
        {
            "type": "object",
            "properties": {
                "op": {"type": "string", "enum": ["delegate", "add", "status", "stop"]},
                "text": {"type": "string"},
            },
            "required": ["op"],
        },
    ),
]

# How long after an action `check` waits for a screen that has not moved yet.
SLOW_APP_S = 6.0
# A client sends a picture every second, also when nothing moves.
PICTURE_GAP_S = 2.5
_VERB = re.compile(r"^\s*(?:[-*•>]+\s*|\d+[.)]\s+|`+)?([A-Za-z_]+)\b")
REF = re.compile(r'(?:(?<=^)|(?<=[\s(,]))@(?:"([^"]+)"|\'([^\']+)\'|(t\d+)\b)')
# Lines whose @"target" / @tN become coordinates: pointer actions, and
# Guide's `point` (it shows a place, never acts), whose target is only the
# word right after it: `point "instruction"` is text and stays verbatim.
REF_VERBS = POINTER | {"point"}
RAW_TOLERANCE_PX = 16
SHOWN_S = 1.5  # how long the answer to a step waits for a picture of what it did
NO_CHANGE = "no change to see yet: the app may only be slow, so check before you repeat the step"
NO_PICTURE = "no picture came since the step: check before you repeat it"
# What a scroll may name instead of a control: "the page", "this window".
AREA_WORDS = STOP | {"app", "area", "center", "centre", "content", "contents", "document", "main", "middle", "view"}
# A menu or a caption called View or Page is not what a scroll means by it.
NO_AREA = {"AXStaticText", "AXMenuItem", "AXMenuBarItem", "AXMenuButton", "text", "menuitem"}
_DRAW_TARGET_ID = re.compile(r"t\d+(?![\w-])")


def _draw_ref(line: str) -> re.Match[str] | None:
    """Match a point in the leading geometry. Text and drawing ids can
    contain the same spellings as Live targets."""
    pos = line.find("@")
    if pos < 1 or not line.startswith(("@t", '@"', "@'"), pos):
        return None
    if not (line[pos - 1].isspace() or line[pos - 1] in "(,"):
        return None
    verb_match = _VERB.match(line)
    if not verb_match:
        return None
    # Only a verb and numbers can precede a point, never a label or options.
    head = line[verb_match.start(1) : pos].lower().replace("(", " ").replace(",", " ").split()
    if head[0] == "ink":
        head = head[1:]
    if not head:
        return None
    verb = draw.DRAW_ALIASES.get(head[0], head[0])
    coords = head[1:]
    if verb == "answer:":
        verb = "answer"
    elif verb == "answer" and coords == [":"]:
        coords = []
    if verb not in draw.SHAPES or (coords and any(draw._number(t) is None for t in coords)):
        return None

    if line.startswith("@t", pos):
        token = _DRAW_TARGET_ID.match(line, pos + 1)
        if not token:
            return None
        if (verb == "erase" or (verb == "stroke" and len(coords) >= 4)) and isinstance(parse_line(line), Command):
            return None  # erase @id, or a complete stroke followed by its id
    else:
        token = draw._TOKEN.match(line, pos + 1)
        if not token or not draw._quoted(token[0]) or len(token[0]) <= 2:
            return None
    if verb == "answer":
        # The parser also accepts unquoted prose. A positioned answer
        # always has a quoted caption after the point.
        if not line[token.end() :].lstrip(" ,\t").startswith(('"', "'", "“", "„", "‘")):
            return None
    if verb == "step":
        return token if len(coords) == 1 else None
    if verb == "stroke":
        return token if len(coords) % 2 == 0 and len(coords) < 2 * draw.MAX_STROKE_POINTS else None
    if not coords or (len(coords) == 2 and verb in {"line", "arrow"}):
        return token
    return None


# How Live names what the planner writes as `type #N "text"`.
INTO_FIELD = 'type @"the field" "text"'
# The select-all counts only for a line sent with it.
SELECT_AGAIN = {
    "note": f"To send that line again, send press ctrl+a right before it again. {INTO_FIELD} alone adds text."
}
_SELECT_ALL = re.compile(r"press\s+(?:ctrl|control)\s*\+\s*a$", re.IGNORECASE)


def typed_into(line: str) -> tuple[str | None, str | None, str] | None:
    """`type @"the field" "text"` and `type @t1 "text"` as (description, ref,
    quoted text), None for any other line. `type @t1 hello` is text."""
    m = _VERB.match(line)
    if not m or VERB_ALIASES.get(m.group(1).lower(), m.group(1).lower()) != "type":
        return None
    rest = line[m.end() :].lstrip()
    ref = REF.match(rest)
    text = rest[ref.end() :].strip() if ref else ""
    if ref is None or text[:1] not in ('"', "'"):
        return None
    return ref.group(1) or ref.group(2), ref.group(3), text


@dataclass
class LiveMetrics:
    started_t: float = 0.0
    frames_sent: int = 0
    frames_skipped: int = 0
    crops_sent: int = 0
    audio_s: float = 0.0
    dropped_audio_chunks: int = 0
    tool_calls: list[dict] = field(default_factory=list)
    usage: Usage = field(default_factory=Usage)
    decisions: int = 0
    decision_tokens: int = 0
    interrupts: int = 0
    errors: list[str] = field(default_factory=list)
    speech_events: list[tuple[float, bool]] = field(default_factory=list)


@dataclass(frozen=True)
class _RefIdentity:
    """Identity of an AX target captured when a Live reference was made."""

    element_id: str
    role: str
    name: str


@dataclass
class _RefState:
    found: Found
    identity: _RefIdentity | None
    screen_version: tuple[int, int, int, str, str, str]
    query: str | None


def _candidate_name(c: dict) -> str:
    return next((str(c[k]) for k in ("title", "label", "placeholder", "id") if c.get(k)), "")


def _candidate_label(c: dict) -> str:
    name = _candidate_name(c)
    return f"{c.get('role', '')} '{name}'".strip()


def _candidate_center(c: dict) -> tuple[int, int] | None:
    try:
        return int(c["x"] + c["w"] / 2), int(c["y"] + c["h"] / 2)
    except (KeyError, TypeError, ValueError):
        return None


def shown(text: str) -> str:
    """A service's own words for the app: one short line, no key in it, nor
    what is left of one the service masked itself (sk-****wxyz)."""
    line = error_text(ProviderError(redact_provider_text(text)))
    return re.sub(r"\S*\*{3}\S*", MARK, line)


def voiced(pcm: bytes, threshold: float = 0.01) -> bool:
    """Cheap energy check on PCM16LE (RMS over full scale)."""
    import array
    import math

    a = array.array("h")
    a.frombytes(pcm[: len(pcm) // 2 * 2][:4800])  # first 100 ms is plenty
    if not a:
        return False
    return math.sqrt(sum(x * x for x in a[::4]) / len(a[::4])) / 32768 > threshold


@dataclass
class _Screen:
    rgb: Image.Image
    _gray: Image.Image | None = field(default=None, init=False)

    @classmethod
    def decode(cls, jpeg: bytes) -> _Screen:
        with Image.open(BytesIO(jpeg)) as im:
            if im.mode != "RGB":
                return cls(im.convert("RGB"))
            # convert("RGB") would copy all the pixels. Finish decoding here
            # so a broken JPEG still fails before the first send.
            im.load()
            return cls(im)

    @property
    def gray(self) -> Image.Image:
        """Sample only when comparing. The last accepted screen keeps its sample."""
        if self._gray is not None:
            return self._gray
        w = 160
        h = max(1, round(self.rgb.height * w / self.rgb.width))
        gray = self.rgb.convert("L").resize((w, h))
        # A very narrow image can grow enormously at 160 pixels wide.
        # Keep at most 1 MiB of grayscale pixels per screen between frames.
        if w * h <= 1024 * 1024:
            self._gray = gray
        return gray


# What a second look at full size counts as a change: this much brighter or
# darker, and this many pixels both ways. A blinking caret is thinner.
FINE_THRESHOLD, FINE_PX = 64, 3
# A change that only the second look sees may be a clock, and each picture
# costs money: at rest it waits this long after the last picture.
SMALL_GAP_S = 5.0


def diff_box(
    prev: Image.Image | _Screen | None, cur: Image.Image | _Screen, threshold: int = 24
) -> tuple[float, tuple[int, int, int, int] | None, bool]:
    """(changed fraction 0..1, bounding box in `cur` pixels, small) between
    frames. Two looks: a grid 160 wide finds broad and pale changes, but a
    changed digit is averaged away there. It stands out at full size.
    `small`: only that second look saw something."""
    if not isinstance(cur, _Screen):
        cur = _Screen(cur)
    if prev is not None and not isinstance(prev, _Screen):
        prev = _Screen(prev)
    width, height = cur.rgb.size
    if prev is None or prev.rgb.size != cur.rgb.size:
        return 1.0, (0, 0, width, height), False
    a, b = prev.gray, cur.gray
    w, h = b.size
    d = ImageChops.difference(a, b).point(lambda v: 255 if v > threshold else 0)
    box = d.getbbox()
    small = box is None
    if box is not None:
        sx, sy = width / w, height / h
        box = (int(box[0] * sx), int(box[1] * sy), int(box[2] * sx) + 1, int(box[3] * sy) + 1)
    d = ImageChops.difference(prev.rgb, cur.rgb).point(lambda v: 255 if v > FINE_THRESHOLD else 0)
    fine = d.getbbox()
    if fine is not None and min(fine[2] - fine[0], fine[3] - fine[1]) >= FINE_PX:
        box = fine if box is None else (*map(min, box[:2], fine[:2]), *map(max, box[2:], fine[2:]))
    if box is None:
        return 0.0, None, False
    return (box[2] - box[0]) * (box[3] - box[1]) / (width * height), box, small


QUEUED_AFTER_DENY = "skipped: an earlier action was denied, so this one did not run"

# Outcome words that mean the line did not run. They also appear inside text
# the user asked to type, so only the outcome is inspected, never the command.
_ACT_FAIL = ("denied", "error", "skipped", "busy", "refused")


def _escaped(text: str, i: int) -> bool:
    """Whether the quote at text[i] is escaped: an odd run of backslashes
    before it. quote() writes a name ending in a backslash as two backslashes
    and then the closing quote, which is not escaped."""
    n = 0
    while i - n - 1 >= 0 and text[i - n - 1] == "\\":
        n += 1
    return n % 2 == 1


def _trailing_group(text: str) -> str | None:
    """The text inside the last balanced parenthesis group at the end of
    `text`, or None. Parentheses inside double-quoted text (element names,
    typed text; inner quotes are backslash-escaped) do not count."""
    if not text.endswith(")"):
        return None
    depth, quoted = 0, False
    for i in range(len(text) - 1, -1, -1):
        c = text[i]
        if c == '"' and not _escaped(text, i):
            quoted = not quoted
        elif quoted:
            continue
        elif c == ")":
            depth += 1
        elif c == "(":
            depth -= 1
            if depth == 0:
                return text[i + 1 : -1]
    return None


def taken(f: Frame) -> float:
    """When a picture was taken, on the session's clock. A client says so on
    its own clock; without that it is when the picture came in."""
    at, sent = f.meta.get("captured"), f.meta.get("client_ts")
    return f.t if at is None or sent is None else f.t - (sent - at)


def act_denied(status: str) -> bool:
    """True when one `act` or `draw` result says the safety gate or the user
    denied that line: a bare `denied: ...` or the brain's trailing
    `(denied: ...)` group."""
    text = (status or "").strip()
    if text.startswith("denied"):
        return True
    return (_trailing_group(text) or "").startswith("denied")


def act_failed(status: str) -> bool:
    """True when one `act` result says that line did not run.

    A result is either a bare outcome (`busy: ...`, `denied: ...`) or a command
    plus the outcome the brain appends (`type "busy" (ok)`,
    `click 1 2 (denied: risk 1.00 (not confirmed))`).
    """
    text = (status or "").strip()
    if not text or text == "no result":
        return True
    # Only the brain's own trailing group counts: a reason can quote an
    # element name such as button "Send (ok)", which must never read as ok.
    outcome = _trailing_group(text)
    if outcome is None or not outcome.startswith((*_ACT_FAIL, "ok", "pointer ")):
        # No outcome group the brain wrote (bare "busy: ...", or a status
        # that cannot be read): fail closed, so it never lets a batch go on.
        return not text.endswith("(ok)")
    if outcome.startswith("ok"):
        return False
    if outcome.startswith("pointer "):
        kind = outcome.split()[1].rstrip(",") if len(outcome.split()) > 1 else ""
        return kind not in {"done", "pressed"}
    return outcome.startswith(_ACT_FAIL)


def named_target(found: Found) -> dict:
    """What a found target is called, as an element for the safety check. One
    found on the picture has only the words it was looked for with."""
    return found.element if found.element is not None else {"role": found.role, "title": found.label}


def field_number(found: Found, table: ElementTable | None) -> int | None:
    """The number of the text field that was found, in this list: the same
    name and place, or the field under a point found on the picture."""
    for n, el in table.elements.items() if table else ():
        if el["role"] not in TEXT_INPUTS:
            continue
        if (c := found.element) is None:
            if el["x"] <= found.x < el["x"] + el["w"] and el["y"] <= found.y < el["y"] + el["h"]:
                return n
        elif all(el[k] == c.get(k) for k in ("role", "x", "y", "w", "h")) and element_name(el) == element_name(
            {k: _clean_text(c.get(k)) for k in NAME_KEYS}
        ):
            return n
    return None


class LiveAgent:
    def __init__(
        self,
        session,
        backend: LiveBackend,
        resolver: Resolver,
        decider,
        *,
        crop_below: float = 0.3,
        keepalive_s: float = 60.0,
        idle_gap_s: float = 3.0,
        busy_hold_s: float = 4.0,
        burst_s: float = 2.0,
        speak: bool = False,
    ):
        self.s = session
        self.backend = backend
        self.resolver = resolver
        self.decider = decider
        self.crop_below = crop_below
        self.keepalive_s = keepalive_s
        # Frame pacing (LiveKit-style): the backend's max fps while the user
        # speaks or the agent acts, one frame per `idle_gap_s` otherwise.
        self.idle_gap_s = idle_gap_s
        self.busy_hold_s = busy_hold_s
        # For `burst_s` after an act line ran, changed frames go out at the
        # backend's `burst_fps` (public #71): the next step usually depends
        # on what the action just changed on screen.
        self.burst_s = burst_s
        # Spoken replies are opt-in: the model's voice goes to the client only
        # when it asked for it (live.start speak: true); transcripts always do.
        self.speak = speak
        shows_words = getattr(session, "platform", None) in ("windows", "linux")
        self.words_only = shows_words and "draw" not in getattr(session, "capabilities", ())
        self.last_voice_t = -1e9
        self.began_talking = False  # and no picture went out since
        self.last_tool_t = -1e9
        self.trace: list[dict[str, Any]] = []
        self.metrics = LiveMetrics()
        self.refs: dict[str, Found] = {}
        self.ref_states: dict[str, _RefState] = {}
        self.tasks: set[asyncio.Task] = set()
        # Watchers of delegated tasks, kept out of `tasks`: a stop must not
        # cancel them, or the promised "ended" note never goes out. Closing
        # Live cancels them, and with them the delegated job.
        self.delegates: set[asyncio.Task] = set()
        self._tool_tasks: dict[str, asyncio.Task] = {}
        self._cancelled_calls: set[str] = set()
        self.line_targets: list[dict] = []  # what the line just resolved points at (`_resolve_line`)
        # Answers to finished calls by id (the newest 64): a call the
        # server delivers again, after a reconnect, gets its answer again
        # and never runs a second time.
        self._answered: dict[str, dict] = {}
        self.repeated_calls = 0
        self.loops: list[asyncio.Task] = []
        self.audio_q: asyncio.Queue[bytes | None] = asyncio.Queue(maxsize=500)
        self.audio_overrun = False
        self.audio_warning = asyncio.Event()
        self.act_lock = asyncio.Lock()
        # Bumped when an act or draw line is denied. A call queued behind the
        # denied one (waiting on act_lock) sees it change and does not run.
        self.denials = 0
        self.last_act_t: float | None = None
        # When the last step of an act was done, and how many changes of the
        # screen were counted before that act (`_wait_shown`).
        self.step: tuple[float, int] | None = None
        self.sent_t = -1e9  # when the newest picture the model has was taken
        self.spoke = 0  # how often the user started to talk
        self._clear_reply()
        self.user_text = ""
        self.closed = False
        # Full-duplex models (gemini-live-duplex-1) send no `interrupted` and
        # cancel no tool calls: the agent does both when the user talks.
        self.duplex = getattr(backend, "full_duplex", False) is True
        self.playing_until = NOT_PLAYING  # session clock: estimated end of the voice sent
        self._barged: set[str] = set()  # call ids cancelled by a barge-in
        # Set by a spoken "stop" until the user speaks again: the agent's
        # voice is dropped and its tool calls (duplex ones come late) refused.
        self.heard_stop = False

    # ---------------------------------------------------------------- lifecycle
    async def start(self) -> None:
        platform = resolve_platform(getattr(self.s, "platform", None))
        one_app = getattr(self.s, "mode", "") == "background" and platform in ("windows", "linux")
        prompt, tools = live_prompt(platform), TOOLS
        if self.words_only:
            prompt, tools = without_drawing(prompt), [t for t in TOOLS if t.name != "draw"]
        await self.backend.connect(prompt + (ONE_APP if one_app else ""), tools)
        self.metrics.started_t = self.s.clock.now()
        self.loops = [
            asyncio.create_task(self._events()),
            asyncio.create_task(self._frames()),
            asyncio.create_task(self._audio()),
            asyncio.create_task(self._audio_warnings()),
        ]

    async def close(self) -> None:
        for watcher in list(self.delegates):
            watcher.cancel()  # and with it the delegated job
        self.closed = True
        self.cancel_tools()
        # A provider disconnect initiates shutdown from the event loop task itself.
        others = [t for t in self.loops if t is not asyncio.current_task()]
        for t in others:
            t.cancel()
        await asyncio.gather(*others, return_exceptions=True)
        await self.backend.close()

    def cancel_tools(self) -> list[asyncio.Task]:
        """Cancel the running tool calls and return them, so a caller can wait
        until they have let go of the session. The calling task is left
        alone: `task stop` is itself a tool and has to finish Session.stop
        and send its reply."""
        caller = asyncio.current_task()
        cancelled = [t for t in list(self.tasks) if t is not caller and not t.done()]
        for t in cancelled:
            t.cancel()
        return cancelled

    def feed_audio(self, pcm: bytes) -> None:
        """Client mic PCM16 24 kHz. Never blocks the receive loop."""
        if not pcm:
            return
        try:
            self.audio_q.put_nowait(pcm)
        except asyncio.QueueFull:
            self.metrics.dropped_audio_chunks += 1
            if not self.audio_overrun:
                self.audio_overrun = True
                self.audio_warning.set()

    # ------------------------------------------------------------------- pumps
    async def _audio_warnings(self) -> None:
        # A slow client must still be able to send live.stop. Coalesce pending
        # warnings and cancel the writer with the other pumps on shutdown.
        while True:
            await self.audio_warning.wait()
            self.audio_warning.clear()
            await self.s.emit("error", code="audio", message="Live lost audio. Check before retrying.")

    async def _audio(self) -> None:
        while True:
            pcm = await self.audio_q.get()
            if pcm is None:
                return
            self.metrics.audio_s += len(pcm) / 2 / 24000
            if voiced(pcm):
                now = self.s.clock.now()
                self.began_talking |= now - self.last_voice_t >= 1.0
                self.last_voice_t = now
            began = time.monotonic()
            await self.backend.send_audio(pcm, 24000)
            if time.monotonic() - began > STALLED_S:
                # The line stood still. What was said before that is too old to act on.
                while not self.audio_q.empty():
                    self.audio_q.get_nowait()
            # Warn again only after the sender has cleared the backlog.
            if self.audio_overrun and self.audio_q.empty():
                self.audio_overrun = False

    def frame_gap(self) -> float:
        """Seconds between frames right now (see __init__)."""
        now = self.s.clock.now()
        fast = 1.0 / max(0.05, self.backend.max_fps)
        if self.last_act_t is not None and now - self.last_act_t < self.burst_s:
            burst = getattr(self.backend, "burst_fps", self.backend.max_fps)
            return min(fast, 1.0 / max(0.05, burst))
        busy = (
            now - self.last_voice_t < 1.0
            or now - self.last_tool_t < self.busy_hold_s
            or bool(self.tasks or self.delegates)
        )
        return fast if busy else max(fast, self.idle_gap_s)

    def small_gap(self) -> float:
        """The same for a change that only the second look sees. It goes out at
        once after a step or when the user starts to talk. A noisy room or a
        long task is no reason to send each second of a clock."""
        at_once = self.began_talking or self.s.clock.now() - self.last_tool_t < self.busy_hold_s
        return self.frame_gap() if at_once else max(self.frame_gap(), SMALL_GAP_S)

    def frame_held(self, f: Frame) -> bool:
        """True while the client holds frames, or for a frame from before the
        hold cleared (Session.frame_hold): such a frame is never sent, at any
        rate. Without a session hold check, nothing counts as held."""
        hold = getattr(self.s, "frame_hold", None)
        return hold is not None and hold(f) is not None

    async def _frames(self) -> None:
        """Change-gated frames at <= the backend's fps (paced by activity);
        crops of small changes for backends that bill each image separately."""
        ring = self.s.ring
        last_seq, last_attempt, prev = 0, -1e9, None
        accepted_jpeg: bytes | None = None
        small = 0  # the picture with a small change that waits for its turn
        while True:
            f = await ring.wait_for(lambda f, after=last_seq: f.seq > after, timeout=5)
            keepalive = f is None
            if keepalive and (
                prev is None
                or getattr(self.backend, "idle_s", 0.0) <= self.keepalive_s
                or getattr(self.s, "frames_held", None) is not None
            ):
                continue
            # Wait out the gap, but wake early when the user starts talking.
            while (wait := (self.small_gap() if small else self.frame_gap()) - (time.monotonic() - last_attempt)) > 0:
                newer = small and (n := ring.newest()) is not None and n.seq > small
                if newer and self.frame_gap() <= time.monotonic() - last_attempt:
                    break  # it may have a large change, which does not wait that long
                await asyncio.sleep(min(wait, 0.1))
            f, small = ring.newest(), 0
            if f is None:
                continue
            # While the client holds frames the newest one may be stale:
            # never send it as if it were the screen now.
            if self.frame_held(f):
                if not keepalive:
                    last_seq = f.seq
                    self.metrics.frames_skipped += 1
                continue
            # A capture can repeat a declined change. Compare with the last
            # accepted full source, even when the backend received a crop.
            if not keepalive and f.jpeg == accepted_jpeg:
                last_seq = f.seq
                self.metrics.frames_skipped += 1
                continue
            try:
                img = _Screen.decode(f.jpeg)
            except Exception:
                last_seq = f.seq
                continue
            frac, box, only_small = diff_box(prev, img)
            if only_small and not keepalive and self.small_gap() > time.monotonic() - last_attempt:
                small = f.seq  # last_seq stays: look again when it is time
                continue
            if box is None and not keepalive:
                last_seq = f.seq
                self.metrics.frames_skipped += 1
                continue
            send, note = f, ""
            if not keepalive and self.backend.prefers_crops and prev is not None and frac < self.crop_below:
                send, note = self._crop(f, img, box)
            # The backend paces send starts, including keepalives. A refusal
            # leaves the change pending so the next slot picks the newest frame.
            if keepalive and getattr(self.s, "frames_held", None) is not None:
                continue
            last_attempt = time.monotonic()
            if await self.backend.send_frame(send, note):
                self.metrics.frames_sent += 1
                self.sent_t = taken(f)
                if note:
                    self.metrics.crops_sent += 1
                last_seq = f.seq
                prev, self.began_talking = img, False
                accepted_jpeg = f.jpeg

    def _crop(self, f: Frame, screen: _Screen, box) -> tuple[Frame, str]:
        img = screen.rgb
        x0, y0, x1, y1 = box
        pad = 24
        x0, y0 = max(0, x0 - pad), max(0, y0 - pad)
        x1, y1 = min(img.width, x1 + pad), min(img.height, y1 + pad)
        buf = BytesIO()
        img.crop((x0, y0, x1, y1)).save(buf, "JPEG", quality=75)
        note = f"Screen update: only the region x={x0} y={y0} w={x1 - x0} h={y1 - y0} of the {img.width}x{img.height} screen changed; this image is that region."
        return Frame(
            buf.getvalue(), x1 - x0, y1 - y0, f.t, seq=f.seq, meta=dict(f.meta, crop=[x0, y0, x1 - x0, y1 - y0])
        ), note

    async def _events(self) -> None:
        why, at = "", 0.0  # the error that came with the end: its reason
        async for ev in self.backend.events():
            if ev.kind == "error":
                said, now = ev.args.get("why", ev.text), time.monotonic()
                # A close with only a number leaves the words that came just before it.
                if said or not why or now - at >= 2:
                    why, at = said or ev.text, now
            try:
                await self._on_event(ev)
            except asyncio.CancelledError:
                raise
            except Exception as exc:
                self.metrics.errors.append(f"{type(exc).__name__}: {exc}"[:200])
            if ev.kind == "closed":
                if self.s.live is self:
                    # Not one from long ago that Live survived.
                    fresh = why and time.monotonic() - at < 2
                    reason = f"live session closed: {shown(why)}" if fresh else None
                    await self.s.live_stop(disconnected=True, reason=reason)
                return
            if ev.kind != "error":
                why = ""

    def _kept(self, text: str) -> str:
        """As much of a growing text as can still be shown."""
        return text[:WORDS_CHARS] if self.words_only else text[-SPOKEN_CHARS:]

    def _clear_reply(self) -> None:
        self.agent_text = ""
        self._reply_has_text = False

    def _shown(self, text: str, final: bool) -> str:
        """The end of what was said so far. All of it once it is final, where
        it is printed as a line."""
        return text[:WORDS_CHARS] if final and self.words_only else text[-SPOKEN_CHARS:]

    async def _on_event(self, ev: LiveEvent) -> None:
        s = self.s
        if ev.kind == "tool_call":
            if ev.call_id and (ev.call_id in self._tool_tasks or ev.call_id in self._answered):
                # The same call again (a reconnect that resends it): never a
                # second click. A running call answers when it finishes.
                self.repeated_calls += 1
                self.trace.append({"t": round(s.clock.now(), 3), "repeated_call": ev.name})
                if ev.call_id in self._answered:
                    self._answer(ev, self._answered[ev.call_id])
                return
            if self.heard_stop:
                self.trace.append({"t": round(s.clock.now(), 3), "refused_after_stop": ev.name})
                self._answer(ev, {"ok": False, "error": HEARD_STOP})
                return
            t = asyncio.create_task(self._tool(ev))
            self.tasks.add(t)
            if ev.call_id:
                self._tool_tasks[ev.call_id] = t

            def _done(task: asyncio.Task, cid: str = ev.call_id) -> None:
                self.tasks.discard(task)
                if cid:
                    self._cancelled_calls.discard(cid)
                    self._barged.discard(cid)
                    # Cancelled before it answered: still never run again.
                    self._answered.setdefault(cid, {"ok": False, "error": "cancelled"})
                    if self._tool_tasks.get(cid) is task:
                        self._tool_tasks.pop(cid, None)

            t.add_done_callback(_done)
        elif ev.kind == "tool_cancel":
            for cid in ev.args.get("ids") or ():
                cid_str = str(cid)
                task = self._tool_tasks.get(cid_str)
                if task is not None and not task.done():
                    self._cancelled_calls.add(cid_str)
                    task.cancel()
        elif ev.kind == "transcript_in":
            text = self._kept(ev.text if ev.final else self.user_text + ev.text)
            self.user_text = "" if ev.final else text  # a final one is whole: the next words are new
            self.trace.append({"t": round(s.clock.now(), 3), "user": text[-200:]})
            await s.emit("live.transcript", role="user", text=self._shown(text, ev.final), final=ev.final)
            if ev.final and self.duplex and is_stop(ev.text):
                await self._spoken_stop()
        elif ev.kind == "transcript_out":
            if self.heard_stop:
                return
            self.agent_text = self._kept(self.agent_text + ev.text)
            # The last non-space character can scroll out of the window before turn_complete.
            if not self._reply_has_text and ev.text and not ev.text.isspace():
                self._reply_has_text = True
            await s.emit("live.transcript", role="agent", text=self._shown(self.agent_text, False), final=False)
        elif ev.kind == "audio_out":
            if self.speak and not self.heard_stop:
                now = s.clock.now()
                self.playing_until = max(now, self.playing_until) + len(ev.audio) / 2 / OUT_RATE
                await s.emit_media(3, ev.audio)
        elif ev.kind == "activity":
            self.metrics.speech_events.append((s.clock.now(), ev.active))
            self.trace.append({"t": round(s.clock.now(), 3), "vad": "start" if ev.active else "end"})
            if ev.active:
                self.spoke += 1
                self.user_text = ""
                if self.duplex:
                    self.heard_stop = False
                    await self._barge_in()
            await s.emit("live.activity", who="user", active=ev.active)
        elif ev.kind == "interrupted":
            # Discard the partial reply before either turn_complete or the next reply arrives.
            self._clear_reply()
            self.playing_until = NOT_PLAYING
            self.metrics.interrupts += 1
            self.spoke += 1
            await s.emit("live.activity", who="agent", active=False, interrupted=True)
        elif ev.kind == "turn_complete" or ev.kind == "answer_complete" and self.words_only and not self.speak:
            # Without the voice there is nothing left to wait for, or to talk
            # over, once the answer is whole.
            if self._reply_has_text:
                self.trace.append({"t": round(s.clock.now(), 3), "agent": self.agent_text[-200:]})
                await s.emit("live.transcript", role="agent", text=self._shown(self.agent_text, True), final=True)
            self._clear_reply()
        elif ev.kind == "usage" and ev.usage:
            self.metrics.usage.add(ev.usage)
        elif ev.kind == "error":
            self.metrics.errors.append(ev.text[:200])
            if "reason" in ev.args:
                # What came of the answer stays partial on the screen.
                self._clear_reply()
                await s.emit(
                    "error", code="live", message=f"Live did not finish its answer: {shown(ev.args['reason'])}"
                )

    async def _barge_in(self) -> None:
        """The user started talking on a full-duplex backend, which sends no
        `interrupted` and cancels nothing itself: tool calls still running
        stop before their next line and answer that the user talked over
        them, and while the agent's voice is still playing the client is
        told to drop it (`interrupted`), as the server does on other models."""
        s = self.s
        for cid, task in list(self._tool_tasks.items()):
            if not task.done():
                self._barged.add(cid)
                task.cancel()
        if s.clock.now() < self.playing_until + PLAYBACK_SLACK_S:
            self.playing_until = NOT_PLAYING
            self._clear_reply()
            self.metrics.interrupts += 1
            self.trace.append({"t": round(s.clock.now(), 3), "barge_in": True})
            await s.emit("live.activity", who="agent", active=False, interrupted=True)

    async def _spoken_stop(self) -> None:
        """The user's whole utterance was a stop word ("stop", "arrête"...):
        stop like Esc twice (tools, a delegated job), drop the agent's queued
        voice, and refuse its tool calls until the user speaks again."""
        s = self.s
        self.heard_stop = True
        self.playing_until = NOT_PLAYING
        self._clear_reply()
        self.trace.append({"t": round(s.clock.now(), 3), "spoken_stop": True})
        await s.emit("live.activity", who="agent", active=False, interrupted=True)
        await s.stop()

    # ------------------------------------------------------------------- tools
    async def _tool(self, ev: LiveEvent) -> None:
        t0 = self.s.clock.now()
        self.last_tool_t = t0
        handler = {
            "act": self.tool_act,
            "find": self.tool_find,
            "check": self.tool_check,
            "say": self.tool_say,
            "task": self.tool_task,
            "draw": self.tool_draw,
        }.get(ev.name)
        try:
            result = await handler(**ev.args) if handler else {"ok": False, "error": f"unknown tool {ev.name}"}
            if ev.name == "act":
                await self._wait_shown(result)
        except asyncio.CancelledError:
            if ev.call_id in self._cancelled_calls:
                self._cancelled_calls.discard(ev.call_id)
                if (ran := self._what_ran()) and (ran["done"] or "unsure" in ran):
                    self._note_ran(ran)
                raise
            barged = ev.call_id in self._barged
            self._barged.discard(ev.call_id)
            result = {"ok": False, "error": BARGED_IN if barged else "stopped by the user", **self._what_ran()}
            await self._reply_in_full(ev, result)
            raise
        except TypeError as exc:
            result = {"ok": False, "error": f"bad arguments: {exc}"[:200]}
        except Exception as exc:
            result = {"ok": False, "error": f"{type(exc).__name__}: {exc}"[:200]}
        done = self.s.clock.now()
        self.last_tool_t = done
        if "error" in result:
            result = {**self._what_ran(), **result}
        self.metrics.tool_calls.append(
            {"t": t0, "done_t": done, "name": ev.name, "args": ev.args, "ok": bool(result.get("ok", True))}
        )
        self.trace.append(
            {"t": round(t0, 3), "ms": round((done - t0) * 1000), "tool": ev.name, "args": ev.args, "result": result}
        )
        await self._reply_in_full(ev, result)

    async def _wait_shown(self, result: dict) -> None:
        """The answer to a step starts the model's next turn, so the picture
        of what the step did has to be there first. A typed task waits the
        same way (BrainLoop._settle). It ends early when the user talks: a
        service may drop a call that has no answer by then. The microphone
        hears it before the service says so."""
        step, self.step = self.step, None
        if step is None or self.s.mode == "dry-run":
            return
        since, changes = step
        now, loop, ring, spoke = self.s.clock.now(), asyncio.get_running_loop(), self.s.ring, self.spoke
        self.last_tool_t = now  # the step is done: small changes go out at once from here
        end, heard = loop.time() + SHOWN_S - max(0.0, now - since), self.last_voice_t
        while self.sent_t <= since:
            talks = self.spoke != spoke or self.last_voice_t - heard >= 0.3  # a voice after some quiet
            if talks or getattr(self.s, "frames_held", None) is not None:
                return
            heard = self.last_voice_t
            if (left := end - loop.time()) <= 0:
                if (f := ring.newest()) is None or taken(f) <= since:
                    result["screen"] = NO_PICTURE
                elif ring.changes == changes:
                    result["screen"] = NO_CHANGE
                return
            await asyncio.sleep(min(left, 0.02))

    def _note_ran(self, ran: dict) -> None:
        """The service dropped the call, but lines of it had run. Untold, the
        model runs them again."""

        async def tell() -> None:
            lines = "; ".join([*ran["done"], *filter(None, [ran.get("unsure")])])
            try:
                await self.backend.send_text(f"[Freefall note] Your call was dropped, but this ran: {lines}"[:500])
            except Exception as exc:
                self.metrics.errors.append(f"note: {exc}"[:200])

        t = asyncio.create_task(tell())
        self.tasks.add(t)
        t.add_done_callback(self.tasks.discard)

    def _note_step(self, line: str, began: float, changes: int) -> None:
        """`line` ran. Its picture is one taken after the client did it. That
        can reach the brain before the client's word that it did."""
        verb = m[1].lower() if (m := _VERB.match(line)) else ""
        if VERB_ALIASES.get(verb, verb) not in MUTATING - {"copy"} | {"release"}:
            return
        last = (getattr(self.s, "action_times", None) or [{}])[-1]
        did = last.get("posted_t") if last.get("decided_t", -1e9) >= began else None
        self.step = (self.last_act_t if did is None else min(max(did, began), self.last_act_t)), changes

    async def _reply_in_full(self, ev: LiveEvent, result: dict) -> None:
        reply = asyncio.ensure_future(self._reply(ev, result))
        try:
            await asyncio.shield(reply)
        except asyncio.CancelledError:
            # A stop or barge-in landed while the answer was being sent (the
            # backend waits on its send lock or a reconnect). The call ran,
            # so the send goes on to the end, once: a backend that answers
            # in two sends must not repeat the first. Not when the provider
            # cancelled the call itself or Live is closing, also if that
            # comes while the send is still going on.
            while not reply.done():
                if ev.call_id in self._cancelled_calls or self.closed:
                    reply.cancel()
                    break
                try:
                    await asyncio.shield(reply)
                except asyncio.CancelledError:
                    pass  # look again: a withdrawal or a close stops the send
            raise

    def _answer(self, ev: LiveEvent, result: dict) -> None:
        """A reply that runs nothing. In a task of its own: it may have to
        wait for a new connection, and only the reading loop opens one."""
        if ev.call_id:
            self._answered[ev.call_id] = result
        t = asyncio.create_task(self._reply(ev, result))
        self.tasks.add(t)
        t.add_done_callback(self.tasks.discard)

    def _what_ran(self) -> dict:
        """For the answer of an act that did not get to its end."""
        ran = RAN.get(asyncio.current_task())
        if ran is None:
            return {}
        line, before = ran.get("line", ("", None))
        if line and getattr(self.s, "sent_cmd_id", None) != before:
            # It went to the app, and the app has not answered yet.
            return {"done": ran["done"], "unsure": f"{line}: may have run, look first"}
        return {"done": ran["done"]}

    async def _reply(self, ev: LiveEvent, result: dict) -> None:
        if ev.call_id:
            self._answered[ev.call_id] = result
            while len(self._answered) > 64:
                self._answered.pop(next(iter(self._answered)))
        try:
            await self.backend.send_tool_result(ev.call_id, ev.name, result)
        except Exception as exc:
            self.metrics.errors.append(f"tool reply: {exc}"[:200])

    def _ref(
        self,
        found: Found,
        identity: _RefIdentity | None = None,
        screen_version: tuple[int, int, int, str, str, str] | None = None,
        query: str | None = None,
    ) -> str:
        key = f"t{len(self.refs) + 1}"
        self.refs[key] = found
        self.ref_states[key] = _RefState(
            found,
            identity,
            self._screen_version() if screen_version is None else screen_version,
            query,
        )
        return key

    def _screen_version(self) -> tuple[int, int, int, str, str, str]:
        # Pictures that differ, not frames: a client sends the same picture
        # again and again while nothing happens.
        changes = int(getattr(self.s.ring, "changes", 0))
        frame = self.s.ring.newest()
        if frame is None:
            return changes, 0, 0, "", "", ""
        meta = frame.meta or {}
        return (
            changes,
            frame.width,
            frame.height,
            repr(meta.get("display")),
            repr(meta.get("scale")),
            repr(meta.get("region")),
        )

    def _ref_identity(self, found: Found) -> _RefIdentity | None:
        """Keep the AX identity from the same candidate that was resolved."""
        if not found.via.startswith("ax") or not found.element_name:
            return None
        return _RefIdentity(found.element_id or "", found.role, found.element_name)

    async def _refresh_ref(self, key: str) -> tuple[Found | None, str | None]:
        """Resolve a reference against the current screen, fail closed.

        A find reference is tied to the frame in which it was found. Once the
        screen changes, its cached coordinates cannot be trusted. AX targets
        are retargeted by their stable element id; labels are only a fallback
        and must identify exactly one element.
        """
        state = self.ref_states.get(key)
        found = self.refs.get(key)
        if state is None or found is None:
            return None, f"unknown ref {key}"
        current = self._screen_version()
        if current == state.screen_version:
            return found, None
        # The second look below is as fresh as the first look for a name. Only a
        # window that moved meanwhile makes it wrong ([1:]), not a clock or a
        # video in the picture.
        identity = state.identity
        if identity is None:
            if not found.via.startswith("grounder:") or not state.query:
                return None, f"stale ref {key}: screen changed; find the target again"
            try:
                fresh = await self.resolver.find(state.query)
            except Exception:
                fresh = None
            if self._screen_version()[1:] != current[1:]:
                return None, f"stale ref {key}: window moved while verifying; find the target again"
            if fresh is None or fresh.via.startswith("ax"):
                return None, f"stale ref {key}: cannot verify the target on the current screen"
            self.refs[key] = fresh
            self.ref_states[key] = _RefState(fresh, None, current, state.query)
            return fresh, None
        ax_query = getattr(self.resolver, "ax_query", None)
        if ax_query is None:
            return None, f"stale ref {key}: cannot verify the target after the screen changed"
        try:
            candidates = await ax_query()
        except Exception:
            return None, f"stale ref {key}: cannot verify the target right now"
        if self._screen_version()[1:] != current[1:]:
            return None, f"stale ref {key}: window moved while verifying; find the target again"
        if candidates is None:
            return None, f"stale ref {key}: cannot verify the target right now"
        if not candidates:
            return None, f"stale ref {key}: target is no longer on screen"
        if identity.element_id:
            by_id = [c for c in candidates if str(c.get("id") or "") == identity.element_id]
            if len(by_id) > 1:  # rows added since can use the same id
                by_id = [c for c in by_id if _candidate_name(c) == identity.name] or by_id
            if len(by_id) == 1:
                c = by_id[0]
                if str(c.get("role") or "") != identity.role:
                    return None, f"stale ref {key}: target is no longer on screen"
            elif len(by_id) > 1:
                return None, f"stale ref {key}: target is ambiguous; find it again"
            else:
                return None, f"stale ref {key}: target is no longer on screen"
        elif identity.name:
            by_name = [
                c
                for c in candidates
                if _candidate_name(c) == identity.name and str(c.get("role") or "") == identity.role
            ]
            if len(by_name) != 1:
                if len(by_name) > 1:
                    return None, f"stale ref {key}: target is ambiguous; find it again"
                return None, f"stale ref {key}: target is no longer on screen"
            c = by_name[0]
        else:
            return None, f"stale ref {key}: target is no longer on screen"
        center = _candidate_center(c)
        if center is None:
            return None, f"stale ref {key}: target has no valid coordinates"
        fresh = Found(
            center[0],
            center[1],
            found.label,
            found.via,
            found.ms,
            found.score,
            str(c.get("role") or ""),
            identity.element_id or None,
            _candidate_name(c) or None,
            element=c,
        )
        self.refs[key] = fresh
        refreshed_identity = _RefIdentity(identity.element_id, fresh.role, fresh.element_name or "")
        self.ref_states[key] = _RefState(fresh, refreshed_identity, current, state.query)
        return fresh, None

    async def tool_find(self, target: str = "") -> dict:
        version = self._screen_version()
        f = await self.resolver.find(target, wait_s=0.6)
        if f is None:
            return {"ok": True, "found": False, "target": target}
        identity = self._ref_identity(f)
        await self.s.emit(
            "ink.draw",
            shape="circle",
            params={"x": f.x - 14, "y": f.y - 14, "w": 28, "h": 28},
            color="#4285ff",
            ttl_ms=900,
        )
        return {
            "ok": True,
            "found": True,
            "ref": self._ref(f, identity, version, target),
            "label": f.label,
            "via": f.via,
        }

    async def _scroll_area(self, line: str) -> tuple[str | None, str | None] | None:
        """`scroll @"the page" 0 400` as (line, error) like _resolve_line. It
        goes to a control that is called just that, else to the middle of the
        front window when the client says where its windows are, else of the
        picture, as a typed "scroll down" does. The place is good for this one
        line, a later click by numbers there is refused as before. None when
        the line names something else."""
        ref, frame = REF.search(line), self.s.ring.newest()
        name = " ".join((ref.group(1) or ref.group(2) or "").casefold().split()) if ref else ""
        said = set(re.findall(r"\w+", name))
        if frame is None or not said or not said <= AREA_WORDS:
            return None
        x, y = frame.width // 2, frame.height // 2

        def big(w: float, h: float) -> bool:  # no small panel, and no box with the page number
            return w * 6 >= frame.width and h * 6 >= frame.height

        store = getattr(self.s, "elements", None)
        if store is not None and store.latest is not None:
            controls = list(store.latest.elements.values())
        else:
            query = getattr(self.resolver, "ax_query", None)
            controls = await query() if query is not None else None
        if controls is not None and getattr(self.s, "ax_frame", None) == [frame.width, frame.height]:
            for wx, wy, w, h in self.s.ax_windows:  # the front one first
                if big(w, h):
                    x, y = wx + w // 2, wy + h // 2
                    break
        for c in controls or ():
            called = " ".join(str(c.get("title") or c.get("label") or "").casefold().split())
            if called in (name, name.removeprefix("the ")) and c.get("role") not in NO_AREA and big(c["w"], c["h"]):
                x, y = int(c["x"] + c["w"] / 2), int(c["y"] + c["h"] / 2)
                break
        placed = f"{line[: ref.start()]}{x} {y}{line[ref.end() :]}"
        p = parse_line(placed, width=frame.width, height=frame.height)
        if isinstance(p, Command):
            return placed, None
        return None, f"bad line {line!r}: {getattr(p, 'reason', 'not a scroll')}"

    async def _resolve_line(self, line: str) -> tuple[str | None, str | None]:
        """Replace @"target" / @tN with coordinates. Returns (line, error).
        `line_targets` keeps what the line points at: the coordinates alone
        do not say that it is a Send button."""
        found: list[Found] = []
        self.line_targets = []
        m_verb = _VERB.match(line)
        verb = VERB_ALIASES.get(m_verb.group(1).lower(), m_verb.group(1).lower()) if m_verb else ""
        resolved = line
        if verb == "scroll" and (area := await self._scroll_area(line)) is not None:
            return area
        if verb in REF_VERBS and REF.search(resolved):
            parts: list[str] = []
            pos = 0
            target_at = len(line) - len(line[m_verb.end() :].lstrip())
            for m in REF.finditer(resolved):
                if verb == "point" and m.start() != target_at:
                    continue
                parts.append(resolved[pos : m.start()])
                desc = m.group(1) or m.group(2)
                if desc:
                    version = self._screen_version()
                    f = await self.resolver.find(desc)
                    if f is None:
                        hint = '; scroll @"page" scrolls in the middle of the window' if verb == "scroll" else ""
                        return None, f"could not find {desc!r} on screen{hint}"
                    self._ref(f, self._ref_identity(f), version, desc)
                else:
                    key = m.group(3)
                    f, err = await self._refresh_ref(key)
                    if err:
                        return None, err
                parts.append(f"{f.x} {f.y}")
                found.append(f)
                pos = m.end()
            parts.append(resolved[pos:])
            resolved = "".join(parts)
        frame = self.s.ring.newest()
        p = parse_line(resolved, width=frame.width if frame else None, height=frame.height if frame else None)
        if isinstance(p, Rejected):
            return None, f"bad line {line!r}: {p.reason}"
        if p is None:
            return None, f"not a command: {line!r}"
        if p.verb in POINTER:
            pts = (
                [(p.args["x1"], p.args["y1"]), (p.args["x2"], p.args["y2"])]
                if p.verb == "drag"
                else [(p.args["x"], p.args["y"])]
            )
            for x, y in pts:
                near = [
                    f
                    for f in self.refs.values()
                    if abs(f.x - x) <= RAW_TOLERANCE_PX and abs(f.y - y) <= RAW_TOLERANCE_PX
                ]
                if not near:
                    return None, f'{line!r}: use @"description" or a find ref, not raw coordinates'
                if not any((f.x, f.y) == (x, y) for f in found):
                    found += near  # written as numbers: whatever was found there
        self.line_targets = [named_target(f) for f in found]
        return resolved, None

    async def _resolve_type(self, desc: str | None, ref: str | None, text: str) -> tuple:
        """A named field by its number in the client's list of controls, as
        (line, error, list). So it takes text without a click and without the
        keyboard, also in an app that ignores both in the background."""
        if ref:
            f, err = await self._refresh_ref(ref)
            if err:
                return None, err, None
        else:
            try:
                f = await self.resolver.find(desc, fields=True)
            except SeveralFields as exc:
                return None, f'{desc!r} fits several text fields: {exc}. Say the whole name, or "second ..."', None
        table = self.s.elements.latest
        if f is None:
            fields = [el for el in table.elements.values() if el["role"] in TEXT_INPUTS] if table else []
            names = ", ".join(repr(element_name(el)[:40]) for el in fields[:8])
            return None, f"no text field {desc!r}; the text fields here: {names or 'none in the list'}", None
        try:
            async with asyncio.timeout(2.5):  # the list comes right after a picture
                while (n := field_number(f, table)) is None:
                    table = await self.s.elements.next_table(table)
        except TimeoutError:
            return None, f"{desc or ref} is not in the app's list of text fields; click it, then type", None
        line = f"type #{n} {text}"
        p = parse_line(line, elements=table)
        if not isinstance(p, Command):
            return None, f"bad line: {getattr(p, 'reason', line)}", None
        return line, None, table

    async def tool_act(self, lines: list[str] | str = ()) -> dict:
        if isinstance(lines, str):
            lines = [l for l in lines.splitlines() if l.strip()]
        if not lines:
            return {"ok": False, "error": "no lines"}
        # Refuse an oversized batch before taking the turn or sending a line.
        # Running only its first lines and reporting success would make the
        # model retry the whole batch and repeat the part that already ran.
        if len(lines) > ACT_LINE_LIMIT:
            return {"ok": False, "done": [], "error": f"act accepts at most {ACT_LINE_LIMIT} lines. No lines ran."}
        batch = tuple(lines)  # the checked batch, unchanged across awaits
        done: list[str] = []
        denials = self.denials
        async with self.act_lock:
            if self.denials != denials:
                return {"ok": False, "done": done, "error": QUEUED_AFTER_DENY}
            # One turn for the whole batch: a typed request, an instant
            # command or a delegated task cannot start between two lines
            # (while the next target is looked up) and act in the middle.
            with self.s.live_turn() as held:
                if not held:
                    return {
                        "ok": False,
                        "done": done,
                        "error": "busy: another action is running (task stop to cancel it)",
                    }
                self.step, changes = None, self.s.ring.changes
                ran = RAN[asyncio.current_task()] = {"done": done}
                select: list[str] = []  # a select-all that waits for the field whose text the next line replaces
                for line, after in zip(batch, (*batch[1:], "")):
                    line, table = line.strip(), None
                    if into := typed_into(line):
                        resolved, err, table = await self._resolve_type(*into)
                    else:
                        resolved, err = await self._resolve_line(line)
                    if err:
                        return {"ok": False, "done": done, "error": err} | (SELECT_AGAIN if select else {})
                    if _SELECT_ALL.match(line) and typed_into(after.strip()):
                        # In the background it counts only for a `type #N` in the same call.
                        select = [resolved]
                        continue
                    began = self.s.clock.now()
                    ran["line"] = resolved if table is None else line, getattr(self.s, "sent_cmd_id", None)
                    if table is not None:
                        out = await self.s.live_act([*select, resolved], table=table)
                        out = [o.replace(resolved, line, 1) for o in out]
                        if select and len(out) == 1 and not act_failed(out[0]):
                            out.append(f"{line} (denied: stopped before it ran)")
                    elif named := self.line_targets:
                        out = await self.s.live_act([resolved], named)
                    else:
                        out = await self.s.live_act([resolved])
                    del ran["line"]
                    note, select = SELECT_AGAIN if select and len(out) > 1 else {}, []
                    # Live names its fields, it knows no numbers.
                    done += [o.replace("type #N", INTO_FIELD) for o in (out if table is not None else out[-1:])]
                    status = done[-1] if out else "no result"
                    if not out:
                        done.append(status)
                    self.last_act_t = self.s.clock.now()
                    if act_failed(status):
                        if act_denied(status):
                            self.denials += 1
                            note = {}
                        return {"ok": False, "done": done, "error": status} | note
                    self._note_step(resolved, began, changes)
        return {"ok": True, "done": done}

    async def tool_draw(self, lines: list[str] | str = ()) -> dict:
        """Draw lines only (draw.py), through the same path as act: the brain's
        draw limits, the client's checks. Resolve @"target" and @tN only at
        a point. A complete stroke can end with a drawing ID like @t1, so
        use a quoted target to append a point in that position."""
        if isinstance(lines, str):
            lines = [l for l in lines.splitlines() if l.strip()]
        if not lines:
            return {"ok": False, "error": "no lines"}
        frame = self.s.ring.newest()
        ready: list[str] = []
        for line in lines[:ACT_LINE_LIMIT]:
            line = line.strip()
            while m := _draw_ref(line):
                by_id = m[0].startswith("t")
                target = m[0] if by_id else draw.unquote(m[0])
                if by_id:
                    f, err = await self._refresh_ref(target)
                    if err:
                        return {"ok": False, "error": err}
                else:
                    version = self._screen_version()
                    f = await self.resolver.find(target)
                    if f is None:
                        return {"ok": False, "error": f"could not find {target!r} on screen"}
                    self._ref(f, self._ref_identity(f), version, target)
                line = line[: m.start() - 1] + f"{f.x} {f.y}" + line[m.end() :]
            p = parse_line(line, width=frame.width if frame else None, height=frame.height if frame else None)
            if not isinstance(p, Command) or p.verb not in draw.ALL_DRAW_VERBS:
                reason = p.reason if isinstance(p, Rejected) else "not a draw line"
                return {"ok": False, "error": f"{line!r}: {reason}"}
            ready.append(p.raw)
        denials = self.denials
        async with self.act_lock:
            if self.denials != denials:
                return {"ok": False, "done": [], "error": QUEUED_AFTER_DENY}
            out = await self.s.live_act(ready)
            if any(act_denied(o) for o in out):
                self.denials += 1
        failed = any(o.startswith("busy") or "denied" in o or "error" in o or "not drawn" in o for o in out)
        # Lines past the limit, or cut short by a busy client, never ran: the batch is incomplete.
        if len(out) < len(lines):
            failed = True
        return {"ok": not failed, "done": out}

    async def tool_check(self, question: str = "") -> dict:
        # A backend can send act and check together: the action ends first.
        while True:
            async with self.act_lock:
                pass
            if self.last_act_t is None:
                break
            # Then a frame taken after it. The lock is free while the screen catches up.
            acted = self.last_act_t
            if await self.s.ring.wait_for(
                lambda f: not self.act_lock.locked() and f.t > self.last_act_t + 0.15, timeout=1.2
            ):
                break
            if not self.act_lock.locked() and self.last_act_t == acted:
                return {"ok": False, "error": "no fresh screen frame after the action"}
        out = await self._ask_check(question)
        if out.get("answer") != "no" or self.last_act_t is None:
            return out
        now = self.s.clock.now()
        soon = now - self.last_act_t < SLOW_APP_S
        # A task's input after Live's own is not "your action".
        times = getattr(self.s, "action_times", None)
        since = min(times[-1]["decided_t"], self.last_act_t) if times else self.last_act_t
        if (self.s.ring.last_changed_t or 0) <= since:
            # Nothing moved since the input went out: the app may only be slow,
            # and a model that hears "no" sends the message again.
            left = max(0.0, self.last_act_t + SLOW_APP_S - now)
            if await self.s.ring.wait_for(lambda f: f.changed and f.t > since, timeout=left):
                out = await self._ask_check(question)
            elif self.s.clock.now() - self.s.ring.newest().t < PICTURE_GAP_S:
                return {**out, "note": "the screen has not changed since your action"}
        if soon and out.get("answer") == "no":
            # Typed text or a pressed button moved it, not yet the app's answer.
            out["note"] = "the app may still be working: check again before you repeat an action"
        return out

    async def _ask_check(self, question: str) -> dict:
        frame = self.s.ring.newest()
        if frame is None:
            return {"ok": False, "error": "no screen frame"}
        q = Question(name="check", kind="predicate", instructions=question or "Is the task done?")
        async with asyncio.timeout(8):
            answers = await self.decider.decide([q], images=[frame])
        self.metrics.decisions += 1
        p = answers[0].probability if answers else None
        if p is None:
            return {"ok": False, "error": "no answer"}
        # The local decider returns even odds for screen questions it cannot judge.
        if p == 0.5:
            return {"ok": False, "error": "inconclusive screen check"}
        # Keep the direction of a close call visible in the reported probability.
        rounded = round(p, 2)
        return {"ok": True, "answer": "yes" if p > 0.5 else "no", "probability": p if rounded == 0.5 else rounded}

    async def tool_say(self, text: str = "") -> dict:
        room = WORDS_CHARS if self.words_only else SAY_CHARS
        await self.s.emit("say", text=text[:room])
        if len(text) > room:
            return {"ok": True, "note": f"only the first {room} characters are shown"}
        return {"ok": True}

    async def tool_task(self, op: str = "status", text: str = "") -> dict:
        s = self.s
        if op == "delegate":
            if not text.strip():
                return {"ok": False, "error": "delegate needs text"}
            try:
                # The live model wrote this text: never a user task for memory.
                t = await s.start(text, user=False)
            except ValueError as exc:
                return {"ok": False, "error": str(exc)}
            watcher = asyncio.create_task(self._watch_delegate(t["task_id"]))
            self.delegates.add(watcher)
            watcher.add_done_callback(self.delegates.discard)
            return {
                "ok": True,
                "task_id": t["task_id"],
                "state": t["state"],
                "note": "the planner is working; you will get a note when it ends",
            }
        if op == "add":
            t = s.tasks.add(text)
            await s.publish_tasks()
            return {"ok": True, "task_id": t.id}
        if op == "stop":
            await s.stop()
            return {"ok": True}
        return {"ok": True, "tasks": [s.describe(t) for t in s.tasks.recent(8)]}

    async def _watch_delegate(self, task_id: int) -> None:
        job = self.s.job
        if job is not None:
            await asyncio.gather(job, return_exceptions=True)
        d = self.s.describe(self.s.tasks.get(task_id))
        if self.s.stopping and self.s.current == task_id:
            d["state"] = "stopped"  # the stop closes the task after its job ends
        note = (d.get("notes") or [""])[-1]
        await self.backend.send_text(f"[Freefall note] Delegated task #{task_id} ended ({d['state']}): {note}"[:500])

    # ----------------------------------------------------------------- report
    def summary(self) -> dict[str, Any]:
        m = self.metrics
        mins = max(1e-6, (self.s.clock.now() - m.started_t) / 60)
        errors = m.errors[-5:]
        if dropped := m.dropped_audio_chunks:
            unit = "chunk" if dropped == 1 else "chunks"
            errors.append(f"Live audio queue full. Dropped {dropped} {unit}.")
        return {
            "provider": self.backend.name,
            "frames_sent": m.frames_sent,
            "frames_per_min": round(m.frames_sent / mins, 1),
            "crops_sent": m.crops_sent,
            "audio_s": round(m.audio_s, 1),
            "tool_calls": len(m.tool_calls),
            "usage": json.loads(json.dumps(m.usage.__dict__)),
            "cost_usd": round(m.usage.cost(self.backend.model) + mins * PER_MINUTE.get(self.backend.model, 0.0), 5),
            "resolver": dict(self.resolver.stats),
            "decisions": m.decisions,
            "interrupts": m.interrupts,
            "errors": errors[-5:],
        }
