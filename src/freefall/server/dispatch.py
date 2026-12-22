"""Per-run bridge from the streaming planner to an acknowledging client."""

import asyncio
import base64
import math
import os
import uuid
from contextlib import suppress
from io import BytesIO

from PIL import Image
from .. import draw
from ..act.quartz import DryRunBackend
from ..act.executor import Executor, ExecResult
from ..brain.loop import STOPPED_BEFORE_SEND, Brain
from ..clock import ActionTiming
from ..commands import (
    COORD_VERBS,
    ELEMENT_REF_VERBS,
    ELEMENT_VERBS,
    GUIDE_VERBS,
    MUTATING,
    Command,
    describe_command,
    parse_line,
)
from ..elements import TEXT_KEYS, _clean_text
from ..config import from_tray
from ..platforms import resolve_platform
from ..providers import unknown_vendor
from ..providers.base import BLIP_MAX_WAIT_S
from ..act.keys import normalize_key
from ..safety.gate import FORMULA_REASON, MODIFIER_KEYS, SELECTION_REASON, SafetyGate, Verdict, _unside
from ..safety.plain_editor import program
from ..tasks.routines import Recording


def target(cmd, frame):
    if cmd.verb in ELEMENT_REF_VERBS:
        el = cmd.args["element"]
        return dict(x=el["x"] + el["w"] // 2, y=el["y"] + el["h"] // 2, display=frame.meta.get("display", 0))
    if cmd.verb not in COORD_VERBS:
        return None
    a = cmd.args
    return dict(
        x=a.get("x", a.get("x1")),
        y=a.get("y", a.get("y1")),
        display=frame.meta.get("display", 0),
    )


CLIPBOARD_NOTICE = "I copied a picture to your clipboard. It replaced what you had copied before."
LIMIT_NOTICE = "The model takes no more requests for now, so I wait {:.0f} seconds."

# Windows Drive types one character per SendInput call with a 15 ms pause
# (keys.rs TYPE_GAP_MS, public #939, #1129): 1,000 characters take about 15 s,
# inside the 30 s the brain waits for a command. A longer line is refused here
# before it gets a command id, and the model is told to split it.
WINDOWS_DRIVE_TYPE_CHARS = 1_000


def type_too_long(cmd: Command, mode: str, platform: str | None) -> str | None:
    """The refusal for a Windows Drive `type` line over
    WINDOWS_DRIVE_TYPE_CHARS characters, else None."""
    if cmd.verb != "type" or mode != "drive" or resolve_platform(platform) != "windows":
        return None
    n = len(cmd.args.get("text", ""))
    if n <= WINDOWS_DRIVE_TYPE_CHARS:
        return None
    return (
        f"type of {n} characters refused: Windows Drive types at most {WINDOWS_DRIVE_TYPE_CHARS} "
        f"characters in one type line. Nothing was typed. Split the text into type lines of at most "
        f"{WINDOWS_DRIVE_TYPE_CHARS} characters each."
    )


def crop_png(frame, a):
    """`copy X Y W H`: that region of `frame` as a base64 PNG with its size,
    clipped to the frame, or None when nothing of it is inside."""
    try:
        img = Image.open(BytesIO(frame.jpeg))
        box = (max(0, a["x"]), max(0, a["y"]), min(img.width, a["x"] + a["w"]), min(img.height, a["y"] + a["h"]))
        if box[2] - box[0] < 2 or box[3] - box[1] < 2:
            return None
        crop = img.crop(box).convert("RGB")
        buf = BytesIO()
        crop.save(buf, "PNG")
    except Exception:
        return None
    return dict(png=base64.b64encode(buf.getvalue()).decode("ascii"), width=crop.width, height=crop.height)


# Coordinate lines that post no input and read the turn's own frame (the
# brain crops inspect's zoom from it before the client runs the line): a
# screen that changed since cannot make them act on the wrong thing.
READS_ITS_FRAME = frozenset({"inspect"})


def stale(cmd, frame, latest, now):
    if cmd.verb in ELEMENT_REF_VERBS:
        return False  # the client re-reads the element itself before acting
    if cmd.verb in READS_ITS_FRAME:
        return False  # posts no input; its zoom comes from the turn's own frame (public #938)
    point = target(cmd, frame)
    if not point or latest is frame:
        return False
    # Clients map coordinates using the original frame. Even an identical
    # JPEG can now cover a different part of the desktop after a window moves.
    if (frame.width, frame.height) != (latest.width, latest.height):
        return True
    if any(frame.meta.get(k) != latest.meta.get(k) for k in ("display", "scale", "region")):
        return True
    if now - frame.t <= 1.5 or frame.jpeg == latest.jpeg:
        return False
    x, y = point["x"], point["y"]
    u, v = cmd.args.get("x2", x), cmd.args.get("y2", y)
    box = (min(x, u) - 8, min(y, v) - 8, max(x, u) + 9, max(y, v) + 9)

    def pixels(f):
        with Image.open(BytesIO(f.jpeg)) as im:
            return im.crop(box).tobytes()

    return pixels(frame) != pixels(latest)


def _reported_name(name: str) -> str:
    """A client's held-key name as the gate names it: mouse_left -> mouse,
    ctrl -> control, alt -> option, win -> cmd, rightctrl -> control. A name
    normalize_key does not know stays as sent, lowercased."""
    k = name.strip().lower()
    if k.startswith("mouse"):
        return "mouse"
    return _unside(normalize_key(k) or k)


class WireGate(SafetyGate):
    lands_on: tuple[dict, ...] = ()  # the controls a line of `SessionBrain.raw` points at, for the question

    def __init__(self, session, decider):
        self.s = session
        cfg = session.cfg
        live = session.mode != "dry-run"
        super().__init__(
            decider,
            live=live,
            confirm=self.ask,
            threshold=cfg.risk_threshold,
            timeout_s=cfg.risk_timeout_s,
            # risk_check = "off" only applies to dry runs. In background and
            # drive mode, sends, deletes, purchases, payments and credentials
            # are always risk-checked, whatever the config file says; they ask
            # first unless the user turned confirmations off in the app.
            mode=cfg.risk_check if not live else "mutating",
            confirmations=getattr(session, "confirmations", True),
            platform=getattr(session, "platform", None),
            fast_path=cfg.risk_fast_path,
        )

        self.held = session.held
        self.line = session.typed_line
        self.user_wait = session.user_wait

    def reported_held(self) -> set[str]:
        """Keys the client says are down (client.state `held`), named as the
        gate names them (mouse_left is the mouse). The Windows and Linux
        clients send ctrl, alt and win, the gate's rules say control, option
        and cmd, so each name goes through normalize_key and loses its side
        (rightctrl is control). A report the gate cannot read counts as every
        modifier held."""
        names = self.s.state.get("held") or []
        if not isinstance(names, list) or not all(isinstance(k, str) for k in names):
            return set(MODIFIER_KEYS)
        return {_reported_name(k) for k in names}

    # The gate's own held set holds only keys it approved; the client
    # reports what is really down. After a desync (a reconnect with cmd
    # still down, the set cleared on Paused or Listening) either can miss a
    # key, so a key either one holds counts: `press delete` under a reported
    # cmd asks like `press cmd+delete`.
    def held_keys(self, held=()):
        return super().held_keys(set(held) | self.reported_held())

    def mouse_held(self, held=()):
        return super().mouse_held(set(held) | self.reported_held())

    asked_cmd = None  # the last command the user was asked about

    async def ask(self, cmd, verdict):
        s = self.s
        self.asked_cmd = s.cmd_id
        key = uuid.uuid4().hex
        await s.label("Waiting for you")
        # A floor on the target names what the line lands on: `press space
        # (button "Delete selected")`, `press #2 (button "OK" in dialog ...)`.
        target = (
            verdict.reason.removeprefix("target is ")
            if verdict.reason.startswith("target is ")
            else (
                verdict.reason
                if verdict.reason.startswith(("the focused element", SELECTION_REASON, FORMULA_REASON))
                else ""
            )
        ) or ", ".join(dict.fromkeys(self._describe(cmd, "", [el]) for el in self.lands_on))
        what = f"{cmd.raw} ({target})" if target else describe_command(cmd)
        approved = await s.request(
            key,
            "confirm.request",
            60,
            confirm_id=key,
            cmd_id=s.cmd_id,
            summary=what + (" (held: " + ", ".join(sorted(self.held)) + ")" if self.held else ""),
            countdown_s=60,
        )
        await s.label("Working")
        return approved is True

    async def finalize(self, cmd, v):
        v = self.ordered_verdict(cmd, v)
        s = self.s
        s.open_check = None  # this event ends the client's pending check
        await s.emit(
            "computer.safety.finished",
            cmd_id=s.cmd_id,
            outcome="block" if v.action == "deny" else v.action,
            risk=v.risk,
            reason=v.reason,
        )
        return await super().finalize(cmd, v)


class DryRunOnly(ValueError):
    """A scripted (fake:) planner asked to act outside dry-run."""

    MESSAGE = (
        "The Demo model is scripted and runs in dry-run only. "
        "Switch to Dry-run, or pick a real model for Background or Drive."
    )

    def __init__(self, message: str = MESSAGE):
        super().__init__(message)


# How the apps name each keyed vendor (Settings > Models).
VENDOR_NAMES = {
    "openrouter": "OpenRouter",
    "openai": "OpenAI",
    "anthropic": "Anthropic",
    "gemini": "Gemini",
    "deepseek": "DeepSeek",
    "vercel": "Vercel AI Gateway",
    "typesafe": "Typesafe",
}


class MissingKey(ValueError):
    """The chosen model needs an API key that is not set (code `missing_key`).

    The message leads with "No key for <provider>." so it survives the Mac
    overlay's 40 characters. A provider that does not exist ("olama") has no key
    to ask for: it gets the same code, on which the apps end the request at
    once, with words that say so."""

    def __init__(self, vendor: str, env: str, platform: str | None = None):
        """`platform`: the client's, from session.create (the Mac app sends none)."""
        self.vendor, self.env = vendor, env
        if (why := unknown_vendor(vendor)) is not None:
            super().__init__(why)
            return
        name = VENDOR_NAMES.get(vendor, vendor)
        if from_tray():
            super().__init__(
                f"No key for {name}. Open Settings from the Freefall tray icon, enter the planner model "
                "and its API key, then press Save."
            )
        elif os.environ.get("FREEFALL_APP_KEYS") is not None:
            # Freefall.app started this brain (cli.APP_KEYS_ENV) and strips
            # inherited keys from it: a variable would never reach it.
            super().__init__(f"No key for {name}. Paste it in Settings > Models.")
        elif platform == "windows":
            # The Windows client has no settings screen. The brain keeps the
            # user's environment, and setx keeps the key for every later start.
            # Terminals that are open, also the one setx ran in, never see it.
            super().__init__(
                f"No key for {name}. Run setx {env} <your key> in a terminal, close every terminal window, "
                "then start Freefall again."
            )
        elif platform == "linux":
            super().__init__(f"No key for {name}. Run export {env}=<your key>, then start Freefall from that terminal.")
        else:
            super().__init__(f"No key for {name}. Add it in Settings > Models, or export {env}=<your key>.")


# Names the Windows and Linux clients read as the brain does. Every other name goes out as the brain checked it.
SHARED_KEY_WORDS = frozenset({"ctrl", "alt", "win", "enter", "esc", "backspace"})


def key_line(cmd) -> str:
    """The key line a Windows or Linux client runs. The brain knows more names
    than those clients (`press del`, `press pgdn`, `press arrowleft`), and on
    Windows `press delete` is forward Delete here but Backspace there."""
    keys = cmd.args["keys"] if cmd.verb == "press" else [cmd.args["key"]]
    if keys[0] in ("mouse", "all") or keys == ["+"]:
        return cmd.raw
    written = cmd.raw.partition(" ")[2].replace(" ", "").lower().split("+")
    for i, word in enumerate(written[: len(keys)]):
        if word in SHARED_KEY_WORDS and normalize_key(word) == keys[i]:
            keys = [*keys[:i], word, *keys[i + 1 :]]
    return f"{cmd.verb} {'+'.join(keys)}"


def wire_line(cmd, platform=None) -> str:
    """The line the client parses and runs. A model can write a number in
    another script's digits (`click ٤١٤ ٣٨٤`, fullwidth `１２`): the brain
    reads them, but the clients read only 0-9 and refuse the line. A pointer
    or wait line that is not ASCII goes out in its canonical form, with the
    numbers the brain parsed and the gate checked. Text lines (type, say,
    open...) keep their text, digits included. `platform` is the client's."""
    from ..commands import format_command

    if platform in ("windows", "linux") and cmd.verb in ("press", "hold", "release"):
        return key_line(cmd)
    if cmd.raw.isascii():
        return cmd.raw
    if cmd.verb == "wait":
        return f"wait {cmd.args['ms']}"
    if cmd.verb in COORD_VERBS:
        return format_command(cmd)
    return cmd.raw


SCRIPTED_VENDORS = {"fake"}


def scripted(spec: str | None) -> bool:
    """True for providers that replay a fixed script instead of looking at the screen."""
    return (spec or "").partition(":")[0].strip().lower() in SCRIPTED_VENDORS


class WireSink(Executor):
    def __init__(self, session, scripted=False):
        super().__init__(DryRunBackend(), session.clock)
        self.s = session
        # Set when a scripted planner drives this sink: its lines never leave dry-run.
        self.scripted = scripted
        self.clipboard_said = False
        # The brain's stop check (SessionBrain sets it): asked again after the
        # last await before a line is posted.
        self.stopping = lambda: False
        self.releasing = lambda: False

    async def _stale_target(self, cmd, frame):
        if cmd.verb not in COORD_VERBS or cmd.verb in READS_ITS_FRAME:
            return False
        s = self.s
        latest = s.ring.newest()
        if latest is None:
            return True
        # Older clients may send only JPEGs. If just one mapping is
        # missing, give its metadata a chance to catch up.
        if frame.meta.get("meta_received") != latest.meta.get("meta_received"):
            pending = latest if frame.meta.get("meta_received") else frame
            if not await s.wait_for_frame_meta(pending) or s.ring.newest() is not latest:
                return True
        remapped = getattr(s, "remapped", None)  # stand-in sessions map no pointer
        if remapped is not None and remapped(frame):
            # The frame's first metadata arrived after the server mapped the
            # pointer into it, and it names another display or crop. The
            # metadata updates the frame in place, so stale() compares the
            # frame with itself and cannot see it.
            return True
        return stale(cmd, frame, latest, s.clock.now())

    async def execute(self, cmd, frame):
        s = self.s
        if self.scripted and not s.scripted_ok(s.mode):
            return ExecResult(cmd, error="dry_run_only")
        if s.mode == "guide" and cmd.verb not in GUIDE_VERBS:
            # The brain refuses these first; this holds even if a caller skips it.
            return ExecResult(cmd, error="guide_mode: Guide never acts")
        if cmd.verb in MUTATING and cmd.verb != "scroll":
            # "again" repeats a scroll only while nothing else has gone out
            # since: after a click, key or typed text (even one that failed)
            # the old scroll is no longer what the user is looking at.
            s.last_scroll = None
        if cmd.verb == "say":
            await s.emit("say", text=cmd.args["text"])
        if cmd.verb == "task":
            await s.publish_tasks()
        if s.local:
            s.sent_cmd_id = s.cmd_id  # runs here, in the brain: not withdrawn
            res = await super().execute(cmd, frame)
            if cmd.verb == "scroll" and res.error is None:
                s.last_scroll = (s.clock.now(), cmd.args["dx"], cmd.args["dy"])
            return res
        s.validate_mode(s.mode)
        if cmd.verb == "inspect":
            await s.emit("ink.draw", shape="rect", params=cmd.args, color="#4285ff", ttl_ms=1200)
        item = dict(
            cmd_id=s.cmd_id,
            line=wire_line(cmd, resolve_platform(s.platform)),
            seq=frame.seq,
            frame_seq=frame.seq,
            mode=s.mode,
        )
        if cmd.verb == "copy":
            # The picture is cut from the frame the model looked at, so it is
            # exactly what it asked for and nothing the client did not send.
            image = crop_png(frame, cmd.args)
            if image is None:
                return ExecResult(cmd, error="bad_command: nothing to copy in that region")
            item["image"] = image
        if cmd.verb in ELEMENT_REF_VERBS:
            if cmd.args.get("table") is None:
                return ExecResult(cmd, error="no element table")
            # The client resolves #N in this table and re-reads the element.
            item["element"] = dict(table=cmd.args["table"], n=cmd.args["el"])
            if cmd.args.get("ax_only"):
                # The line took the gate's fast path: no click or keys at the
                # element's centre if AX focus fails (ax_focus_failed).
                item["ax_only"] = True
        decided = s.clock.now()
        await s.label("Working")
        # The window can move during the label. Check stop and hold after
        # the metadata wait too, so they still take priority.
        outdated = await self._stale_target(cmd, frame)
        if self.stopping():
            return ExecResult(cmd, error=STOPPED_BEFORE_SEND)
        if cmd.verb != "release" and not self.releasing() and s.frame_hold(frame) is not None:
            # A hold can arrive during the gate, confirmation or label. Even
            # after recovery this line still belongs to its pre-hold frame.
            return ExecResult(cmd, error=s.held_message())
        if outdated:
            return ExecResult(cmd, error="stale_target")
        if point := target(cmd, frame):
            item["target"] = point
        s.sent_cmd_id = s.cmd_id
        if cmd.verb in MUTATING:
            s.unanswered.append((s.clock.now(), cmd.verb, cmd.raw))
        reply = await s.request(s.cmd_id, "computer.commands", 30, cmds=[item])
        if cmd.verb in MUTATING and reply is not None:
            s.unanswered.pop()  # it ran, or the app refused it
        if not reply or reply.get("ok") is not True:
            return ExecResult(cmd, error=(reply or {}).get("error") or "no acknowledgement")
        if cmd.verb in MUTATING:
            acked = s.clock.now()
            s.acted.append((acked, cmd.verb, cmd.raw))
            s.action_times.append(
                dict(
                    line=cmd.raw,
                    frame_t=frame.t,
                    decided_t=decided,
                    posted_t=client_to_session(reply.get("at"), s.ring.newest()),
                    acked_t=acked,
                )
            )
        if cmd.verb == "copy" and s.mode != "dry-run" and not self.clipboard_said:
            # The picture replaced whatever the user had copied: say so, once per task.
            self.clipboard_said = True
            await s.emit("say", text=CLIPBOARD_NOTICE)
        if cmd.verb == "scroll":  # "again" / "a little more" repeat it (instant.py)
            s.last_scroll = (s.clock.now(), cmd.args["dx"], cmd.args["dy"])
        at = reply.get("at")
        client_t = (
            float(at) if isinstance(at, (int, float)) and not isinstance(at, bool) and math.isfinite(at) else None
        )
        result = ExecResult(cmd, posted_t=s.clock.now(), posted_client_t=client_t)
        observed = reply.get("observed")
        if cmd.verb == "open" and isinstance(observed, dict) and observed.get("open") in OPEN_KINDS:
            result.opened_kind = observed["open"]
        if cmd.verb == "open" and s.mode == "drive" and isinstance(observed, dict):
            display = observed.get("opened_app")
            if isinstance(display, str) and display.isprintable() and len(display) <= 256:
                result.opened_app = display
        return result


# Client refusals the planner can work around. Nothing was posted for any of
# them, so another turn is safe. A safety denial, a failed post or anything
# unknown still stops the task, and so does every refusal in Drive mode, where
# the real pointer and keyboard are in play.
# What a client's `observed.open` may say an `open` opened (docs/PROTOCOL.md).
OPEN_KINDS = frozenset({"app", "folder", "url", "draft"})

RECOVERY_HINTS = {
    "no_target_app": 'no app is receiving input yet. Write open "App name" for the app you need, or click '
    "inside one of its windows first; system-wide shortcuts such as Spotlight do not work here.",
    "open_not_found": "no app or folder has that name on this computer. Use the exact app name, or do the job "
    "in an app that is already open.",
    "off_target_app": "this session is limited to one app, so another app or a folder cannot be opened. Do the "
    "task inside the shared app, or tell the user with say what you need them to share.",
    "element_disabled": "that element is disabled right now. Look at the screenshot for what must happen first.",
    "off_target_element": "that element is not in the app you are working in. Use the elements listed this turn.",
    # Windows Background mode waits until the app takes what is typed.
    "app_not_responding": "the app does not answer right now. What went out before may still happen. Write "
    "wait 3000, then look at the new screenshot and do only what is missing. If the app stays like this, tell "
    "the user with say.",
    "emoji_only_in_front": "this app takes an emoji only while its window is in front, so nothing of that text was "
    "typed. Type it again without the emoji and say so with say. If the emoji matter, ask the user to click the "
    "app's window once.",
    "background_focus": "focusing that element would bring its app to the front, which Background mode never "
    "does. Click it by its position, or type into it with type #N; if it really needs focus, say so with say "
    "and ask the user to switch to Drive mode.",
    "other_window": "the keyboard is in another window of this app, which the user may be typing in, so nothing "
    "was typed. If that window is the one you need, click in it first. Otherwise use type #N and press #N, which "
    "do not need the keyboard.",
    "background_click": "this app does not take that click or scroll by position in Background mode, so nothing "
    "changed. Use press #N or type #N with an element listed this turn, or say so with say.",
    # Windows: with another app in front, most apps drop text unless a field was clicked.
    "no_text_field": "no text field of this app has the keyboard, so nothing was typed. If the field is listed, use "
    "type #N. If not, click in the field first, then type. If you just did that, this app takes text only with "
    "type #N; if no field is listed, tell the user with say.",
    # Windows, Background mode: refused before anything was sent to the app.
    "value_refused": "that control did not take the value and still shows the old one. Write a plain number in its "
    "range, or click it by its position and use the arrow keys.",
    "element_no_press": "that control has no press action, so nothing was pressed. A slider or number box takes its "
    'number with type #N "8". Otherwise click it by its position, use '
    "another listed element that leads to the same place, or say so with say.",
    "element_read_only": "that field cannot be written to, so nothing was typed. Look for another way to change it, "
    "or say so with say.",
    "background_drag": "the mouse button cannot be held down in Background mode on Windows, so nothing was drawn, "
    "selected or moved. Use the listed elements, menus or single keys instead, or say so with say.",
    "web_page": "the app shows a web page in that place, which Background mode cannot click, scroll or type into. "
    "Use the listed elements (press #N, type #N) if one of them does the job. If not, tell the user with say what "
    "to click or type there themselves.",
}
# The Windows client says these as bad_command, before it sends anything.
WINDOWS_REFUSALS = {
    "bad_command: element has no press action": "element_no_press",
    "bad_command: the field is read-only": "element_read_only",
    "bad_command: could not read the current field value": "element_read_only",
    "bad_command: no point for the click": "background_drag",
    "bad_command: dragging with a button held": "background_drag",
}
MAX_RECOVERIES = 2  # refusals in a row before the task stops
STALE_NUMBERS = (
    "The text around that control keeps changing, so its number is out of date each time. "
    "Click the control by its position in the screenshot instead."
)
FOCUS_REPORT_LAG_S = 1.2  # a client.state this long after a focus move reflects it


def _cmd_serial(cmd_id) -> int:
    """c_000000000012 -> 12; 0 for anything else (no command run yet)."""
    if isinstance(cmd_id, str) and cmd_id.startswith("c_") and cmd_id[2:].isdigit() and len(cmd_id) <= 24:
        return int(cmd_id[2:])
    return 0


def recoverable(error, mode):
    """The planner hint for a client refusal it may recover from, else None."""
    if not isinstance(error, str) or mode not in ("background", "dry-run"):
        return None
    code = next((code for text, code in WINDOWS_REFUSALS.items() if error.startswith(text)), error.split(":")[0])
    return RECOVERY_HINTS.get(code.strip())


def in_parts(cmd):
    """The Windows app sends these as several messages and looks for another
    window over the point before each, so a refused one may be half done. A
    text with a Return or Tab in it may be sent the same way."""
    return (
        cmd.verb in ("click", "double", "drag")
        or (cmd.verb == "scroll" and cmd.args["dx"] and cmd.args["dy"])
        or (cmd.verb == "type" and any(c in cmd.args["text"] for c in "\n\r\t"))
    )


def cut_short(error):
    """The Windows app typed a text up to a Tab that left the field."""
    return isinstance(error, str) and error.split(":")[0] == "text_cut_short"


def covered(error, cmd, session):
    """The feedback for a Background line the Windows app refused because
    another window is in front there, or got the keyboard during a text with a
    Return or Tab in it, else None. Not for a drag, which may have let go in the
    wrong place. The Mac app says "off_target_window: ..." for other causes."""
    if session.mode != "background" or session.platform != "windows" or cmd.verb == "drag":
        return None
    if error == "other_window" and cmd.verb == "type" and in_parts(cmd):
        return (
            f"{cmd.raw} was refused: the keyboard is in another window of this app, which the user may be typing in. "
            "The text may be partly typed, so look at the new screenshot and type only what is missing. If that "
            "window is the one you need, click in it first. Otherwise use type #N and press #N, which do not need "
            "the keyboard."
        )
    if cut_short(error):
        return (
            f"{cmd.raw} stopped at a Tab: after it no text field of this app has the keyboard. What stands before "
            "the Tab is typed, so look at the new screenshot and type only what is missing, each field with type #N."
        )
    if error != "off_target_window":
        return None
    instead = (
        "Use a listed element (press #N, type #N) where there is one: that works behind other windows. "
        "If there is none, ask the user with say to bring the window back."
    )
    if in_parts(cmd):
        return (
            f"{cmd.raw} was refused: another window is over that place. It may have been partly done, so look at "
            f"the new screenshot before you try again. {instead}"
        )
    return f"{cmd.raw} did not run: another window is in front there, or the app's window is minimized. {instead}"


def held_back(error, session, frame):
    """A line that did not run because the client holds its pictures: the brain
    kept it, or the client refused it while the window was out of view."""
    return isinstance(error, str) and (
        error.startswith("held:")
        or (error in ("stale_target", "off_target_window") and session.frame_hold(frame) is not None)
    )


def posted_nothing(error, cmd, session):
    """A refusal after which the app has surely done nothing."""
    if cut_short(error) or (error in ("off_target_window", "other_window") and in_parts(cmd)):
        return False
    return (
        held_back(error, session, None)
        or error == "stale_target"
        or bool(covered(error, cmd, session) or recoverable(error, session.mode))
    )


def client_to_session(at, frame):
    """A client-clock time on the session clock, offset by the newest frame
    (its client timestamp vs when it reached the brain; on loopback the
    upload time, a few ms, is the error). None without both."""
    client_ts = frame.meta.get("client_ts") if frame is not None else None
    if not isinstance(at, (int, float)) or not isinstance(client_ts, (int, float)):
        return None
    return at + (frame.t - client_ts)


class SessionBrain(Brain):
    recording: Recording | None = None
    _recoveries = 0
    _skip_settle = False
    _refused_line = None  # the last action line, when the client refused it
    _stale_numbers = 0  # lines with a number in a row that found their control changed
    _named: tuple[dict, ...] = ()  # see `raw`
    stops_on_refused_line = False  # _dispatch below stops or recovers on each line

    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        if isinstance(self.executor, WireSink):
            self.executor.stopping = self._stopping
            self.executor.releasing = lambda: self._releasing

    async def _waits_for_model(self, seconds):
        if seconds > BLIP_MAX_WAIT_S:
            await self.executor.s.emit("say", text=LIMIT_NOTICE.format(seconds))

    def frontmost_app(self):
        """The client's last report (client.state); None in Private mode when
        another app is in front, or before the first report."""
        name = self.executor.s.state.get("frontmost_app")
        return name if isinstance(name, str) else None

    def notes_app(self):
        """The target app when the session has one (input goes only there),
        else the app the client reports in front."""
        return self.executor.s.target_app or self.frontmost_app()

    def shows_one_app(self):
        return bool(self.executor.s.private_capture)

    def clicks_keep_app(self):
        """Keys go to the target's process whatever a click hits: Background
        mode with a target app, or Private capture (Drive posts keys to the
        target's pid there). In Drive with Screen capture, or without a
        target, keys follow the app in front or the app last pointed at, and a
        click on a covered part of a window moves them."""
        s = self.executor.s
        return bool(s.target_app) and (s.mode == "background" or bool(s.private_capture))

    async def front_bundle(self):
        """The bundle id the client reports for the app input goes to
        (client.state `frontmost_bundle`: in Private mode the target's, only
        while it is in front). Trusted only from a report whose focus was read
        after the last command this session sent finished (`after_cmd` is that
        command): an older one may name Notes while a scroll since sent keys
        to Slack (a move or scroll does not mark focus as moved). No report
        that fresh: None, and Return asks."""
        s = self.executor.s
        bundle = s.state.get("frontmost_bundle")
        if not isinstance(bundle, str) or len(bundle) > 255 or self.client_focus() is None:
            return None
        focus = s.state.get("ax_focus")
        if not isinstance(focus, dict) or _cmd_serial(focus.get("after_cmd")) != s.serial:
            return None
        return bundle

    def plain_app(self):
        """A Windows client keeps input in its one app: the program the user
        chose (`notepad`, `Excel.exe`). Not in Drive, where keys follow the
        window in front."""
        s = self.executor.s
        if s.local or not s.private_capture or s.mode not in ("background", "dry-run"):
            return None
        return program(s.target_app) if resolve_platform(s.platform) == "windows" else None

    def _note_focus_moved(self):
        # Kept on the session, not this brain: each task (and each Insert)
        # gets a new brain, and the client's report may predate any of them.
        super()._note_focus_moved()
        s = self.executor.s
        s.focus_moved_t = self._focus_moved_t
        s.focus_moved_serial = s.serial

    def client_focus(self):
        """The focused element of the target app (the frontmost app without
        one) from the client's last client.state `ax_focus`: {role, title,
        context?}, where context is the title and text of the dialog around
        it. Untrusted app text, read only by the safety gate.

        None when the report may predate the last line that moved focus.
        `after_cmd` names the last command the client had run when it started
        reading focus; a focus-moving line with a later id makes the report
        stale however recently it arrived (a slow read reports old focus).
        A report without `after_cmd` counts only before any line moved focus.
        Also, a report counts only once it arrived FOCUS_REPORT_LAG_S after
        that line ran."""
        s = self.executor.s
        if getattr(s, "state_t", 0.0) < getattr(s, "focus_moved_t", 0.0) + FOCUS_REPORT_LAG_S:
            return None
        f = s.state.get("ax_focus")
        if not isinstance(f, dict):
            return None
        after = _cmd_serial(f.get("after_cmd"))
        if after < getattr(s, "focus_moved_serial", 0) or after > s.serial:
            # Older than the last focus move, or naming a command this
            # session never sent (c_999999999999): not a report to trust.
            return None
        role, title, context = (_clean_text(f.get(k)) for k in ("role", "title", "context"))
        if not role:
            return None
        el = {"role": role[:64]}
        if title:
            el["title"] = title
        if context:
            el["dialog"] = context
        return el

    async def _dispatch(self, cmd, timing, frame, assessment=None, plan=None):
        if cmd.verb == "point" or self.refuses(cmd):
            # Not sent to the client: the pointer lane returns lines, and each
            # one comes back through this method (cmd id, gate, client ack).
            # Guide mode refuses acting lines before they get a command id.
            return await Brain._dispatch(self, cmd, timing, frame, assessment, plan)
        s = self.executor.s
        if (self.interrupted.is_set() or self.killswitch.stopped) and not self._releasing:
            self._not_run(cmd)
            timing.extra["skipped"] = "interrupted"  # no mutation for the early completion judge
            if assessment:
                assessment.cancel()
            return
        if self.refuses_draw(cmd, timing, assessment):
            return  # over a limit or not drawable on this client: no command id, the run goes on
        if self.skips_past_stroke_limit(cmd, timing, assessment):
            return  # past this turn's mouse-drawing limit: no command id, the run goes on next turn
        if self.refuses_long_type(cmd, timing, assessment):
            return  # too long for Windows Drive: no command id, the model splits it next turn
        if not s.local:
            self.executor.held.keys = list(s.state.get("held", []))
        s.serial += 1
        s.cmd_id = f"c_{s.serial:012d}"
        # Where the line will act, so the overlay can fly there while the gate
        # decides (feedback only: nothing is posted before the gate allows it,
        # and a denied or stopped line never reaches the client).
        preview = target(cmd, frame) if cmd.verb in MUTATING and cmd.verb != "copy" and s.mode != "guide" else None
        cmd_id = s.cmd_id
        s.open_check = cmd_id  # until the gate closes it (finalize emits safety.finished)
        if preview:
            await s.emit("computer.safety.started", cmd_id=cmd_id, target=preview, frame_seq=frame.seq)
        else:
            await s.emit("computer.safety.started", cmd_id=cmd_id)
        previous_dispatch = self._last_dispatch_t
        previous_dispatch_client = self._last_dispatch_client_t
        previous_client_t = self._last_posted_client_t
        try:
            await super()._dispatch(cmd, timing, frame, assessment, plan)
        finally:
            if preview and s.sent_cmd_id != cmd_id and (not s.local or not timing.extra.get("skipped")):
                # Withdraw an unsent preview on the remote client even when
                # the gate already closed its check before the interruption.
                with suppress(Exception):
                    await s.emit("computer.safety.finished", cmd_id=cmd_id, withdrawn=True)
        if timing.extra.get("skipped"):
            # A stop or takeover landed while the line was still ours: nothing
            # was posted, so it leaves no clock report and no timing record.
            # Close the client's pending check only if the gate never closed
            # it (a completed check may still have no action to report).
            if self.timings and self.timings[-1] is timing:
                self.timings.pop()  # a skipped line has no timing
            if s.open_check == cmd_id:
                s.open_check = None
                await self.gate.finalize(cmd, Verdict("deny", "interrupted"))
            return
        timing.extra["cmd_id"] = s.cmd_id
        await self.report(timing)
        if timing.extra.get("repeat_skipped") and self._refused_line == cmd.as_written:
            # The app refused this same line last time: skipping it now and
            # taking the `done` after it would end the task as if it had run.
            self._done_summary = None
            self.killswitch.trigger("command failed or denied")
            return
        if timing.extra.get("repeat_skipped"):
            return  # The repeat guard skips this line. A different action may follow.
        error = timing.extra.get("error")
        if error and (cmd.verb in draw.ALL_DRAW_VERBS or cmd.verb in READS_ITS_FRAME):
            # A drawing the client could not show (over a password field, too
            # many on screen, drawing paused), or an inspect the client failed:
            # the model gets the feedback line, nothing was acted on, the run
            # goes on. Interrupting here dropped the turn's `done` (public #938).
            return
        if error or timing.extra.get("verdict") == "deny":
            self._done_summary = None
            # A previous click may have succeeded. Its screen cannot verify the refused step.
            self._refused_turn = True
            self._refused_line = cmd.as_written
            if (
                self._turn_actions
                and self._turn_actions[-1] == cmd.as_written
                and self.gate.asked_cmd != s.cmd_id
                and posted_nothing(error, cmd, s)
            ):
                # Trying it again is no repeat. A line the user had to approve
                # still is: they are not asked a third time.
                self._turn_actions.pop()
                self._turn_points.pop()
                self._turn_cmds.pop()
            if error == "stale_target" or held_back(error, s, frame):
                # The picture was too old or held, nobody refused the line: this
                # turn is not one of the three that end a run as refused.
                self._refused_streak, self._unread_streak = -1, 0
            self.interrupt("command rejected")
            if held_back(error, s, frame):
                pass  # the next turn waits for the pictures, at most frames_held_max_s
            elif error == "stale_target":
                self._stale_numbers += cmd.verb in ELEMENT_VERBS
                clicks = s.mode != "background" or resolve_platform(s.platform) != "linux"
                if self._stale_numbers >= 2 and clicks:
                    # A dialog that counts down or shows a percentage differs
                    # again by the time the planner has answered. Linux takes no
                    # click in the background, so there the number is all there is.
                    self.feedback.append(STALE_NUMBERS)
                if not await s.ring.wait_for(lambda f: f.seq > frame.seq, 5):
                    self.killswitch.trigger("no fresh frame")
            elif (why := covered(error, cmd, s)) and self._recoveries < MAX_RECOVERIES:
                self._recoveries += 1
                self.feedback.append(why)
                seen = s.ring.newest()
                if in_parts(cmd) and not await s.ring.wait_for(lambda f: f.seq > seen.seq, 5):
                    self.killswitch.trigger("no fresh frame")
            elif (hint := recoverable(error, s.mode)) and self._recoveries < MAX_RECOVERIES:
                # Nothing was posted. Keep both clocks on the last real input
                # and wait only if an earlier action still needs a reaction.
                self._last_dispatch_t = previous_dispatch
                self._last_dispatch_client_t = previous_dispatch_client
                self._last_posted_client_t = previous_client_t
                self._skip_settle = self._last_mutating_cmd is None
                self._recoveries += 1
                self.feedback.append(f"{cmd.raw} did not run ({error.split(':')[0]}): {hint}")
            else:
                self.killswitch.trigger("command failed or denied")
        elif cmd.verb == "note":
            await s.publish_tasks()
        elif cmd.verb in MUTATING:
            self._recoveries = self._stale_numbers = 0
            self._refused_line = None
            if self.recording is not None and timing.extra.get("verdict") in ("allow", "confirm"):
                hit = None
                if cmd.verb in COORD_VERBS:
                    x, y = ("x1", "y1") if cmd.verb == "drag" else ("x", "y")
                    hit = self._hit(cmd.args[x], cmd.args[y])
                self.recording.acknowledge(cmd, hit)

    async def _settle(self) -> bool:
        if self._skip_settle:
            return False
        return await super()._settle()

    async def _watch_app_response(self, timing: ActionTiming) -> None:
        # Don't attribute a later screen change to an action the client refused.
        if isinstance(self.executor, WireSink) and recoverable(timing.extra.get("error"), self.executor.s.mode):
            return
        await super()._watch_app_response(timing)

    def refuses_long_type(self, cmd, timing, assessment) -> bool:
        """A Windows Drive `type` line over WINDOWS_DRIVE_TYPE_CHARS is refused
        before it gets a command id or reaches the gate. The rest of the turn
        is skipped (a Return after it must not submit half a text) and the
        model is told to split the line; refused too often in a row, the task
        stops, as for a client refusal."""
        s = self.executor.s
        why = type_too_long(cmd, s.mode, s.platform)
        if why is None:
            return False
        self._not_run(cmd)
        if assessment is not None:
            assessment.cancel()
        timing.dispatched_t = self.clock.now()
        timing.extra["verdict"] = "deny"
        timing.extra["type_too_long"] = True
        self.confirmed.append(f"type ({len(cmd.args['text'])} characters) (refused: too long for Windows Drive)")
        self.print(f"  REFUSED type of {len(cmd.args['text'])} characters: over {WINDOWS_DRIVE_TYPE_CHARS}")
        self._log("type_too_long", chars=len(cmd.args["text"]))
        self._finish_timing(timing)
        self._done_summary = None
        self._refused_turn = True
        self.interrupt("command rejected")
        if self._recoveries < MAX_RECOVERIES:
            self._recoveries += 1
            self.feedback.append(why)
        else:
            self.killswitch.trigger("command failed or denied")
        return True

    async def report(self, timing):
        cmd_id = timing.extra.get("cmd_id")
        if cmd_id is None:
            # Refused in the brain before it got a command id (a system
            # shortcut in Background mode, guide mode, a drawing past its
            # limit): the client never ran it, so there is nothing to time.
            # Outside dry-run such a line still gets an app-response watcher,
            # and report_updates used to crash the task here (public #1226).
            return
        c = timing.clocks()
        await self.executor.s.emit(
            "clock.report",
            cmd_id=cmd_id,
            obs=c["observation"],
            net=c["transport"],
            inf=c["inference"],
            line=c["line"],
            disp=c["dispatch"],
            app=c["app_response"],
            fb=c["feedback"],
        )

    async def report_updates(self):
        """Re-send clocks that gained app response or feedback since."""
        for t in self.timings:
            if t.app_response_t is not None and t.extra.get("reported") != (
                t.app_response_t,
                t.feedback_t,
            ):
                await self.report(t)
                t.extra["reported"] = (t.app_response_t, t.feedback_t)

    async def _turn(self, turn):
        self._skip_settle = False
        try:
            result = await super()._turn(turn)
        except Exception as exc:
            # The task's error keeps only the text (Brain.run), so brain.log
            # also gets where Freefall's own code raised it. The loop counts
            # every error of the stream as the model's, also a bug in the line
            # parser or the stream guard: only a ProviderError, or an error a
            # library raised under an adapter (a network error), is the model
            # call's own. A bug in the adapter's own code still gets its site.
            from ..providers.base import ProviderError
            from .session import crash_site, log  # session imports this module

            site = crash_site(exc)
            tb = exc.__traceback__
            while tb is not None and tb.tb_next is not None:
                tb = tb.tb_next
            raised_in = tb.tb_frame.f_globals.get("__name__") if tb is not None else None
            library = not (isinstance(raised_in, str) and raised_in.split(".", 1)[0] == "freefall")
            adapter = site.startswith("freefall.providers.") and library
            model = self._model_failed and (isinstance(exc, ProviderError) or adapter)
            if site and not model:
                log(f"turn {turn} raised {type(exc).__name__} at {site}")
            raise
        await self.report_updates()
        return result

    async def run(self, task):
        result = await super().run(task)
        await self.report_updates()
        return result

    def _plan(self, cmd):
        """The controls the caller of `raw` found where a pointer line lands
        count as targets too, after the one in the element table. There is a
        table only with a target app, and it can lack what was found on the
        picture. One more target can only add a reason to ask."""
        plan = super()._plan(cmd)
        self.gate.lands_on = ()
        if self._named and cmd.verb in ("click", "double", "drag"):
            plan["targets"] = [*plan["targets"], *self._named]
            self.gate.lands_on = tuple(plan["targets"])
        return plan

    async def raw(self, lines, named=(), table=None, *, frame=None):
        """`named`: what the caller already knows is under these lines, as
        element dicts (Live finds a control by name and sends its centre).
        `table`: the list its `type #N` lines were numbered in."""
        self._named = tuple({k: v for k in ("role", *TEXT_KEYS) if (v := _clean_text(el.get(k)))} for el in named)
        if frame is None:
            frame = self.ring.newest()
        if not frame or not lines:
            raise ValueError("need a frame and at least one command")
        # The table read for this frame, as a planner turn waits for it
        # (BrainLoop._turn): the client sends it just after the frame.
        if table is None and self.elements:
            table = await self.elements.wait_for(frame.seq, frame.width, frame.height)
        commands = [parse_line(line, width=frame.width, height=frame.height, elements=table) for line in lines]
        if any(not isinstance(c, Command) or "\n" in line or "\r" in line for c, line in zip(commands, lines)):
            raise ValueError("invalid command batch")
        self.task = "Direct commands"
        # Keys an earlier act holds down turn these lines into chords, as in a turn.
        self._planned_held = set(self.gate.held)
        with self.acting():
            try:
                for i, cmd in enumerate(commands, 1):
                    if self.elements:
                        # The gate names what a pixel click lands on from this
                        # table (`_plan`, then the name and dialog floors). A
                        # direct command has no task words for the offline
                        # decider to score, so without it a click on Send ran
                        # as an ordinary click (public #1573). Each line reads
                        # the table for the newest frame: an earlier line of
                        # the batch may have opened a dialog.
                        newest = self.ring.newest() or frame
                        self.table = await self.elements.wait_for(newest.seq, frame.width, frame.height)
                    t = self.clock.now()
                    await self._dispatch(cmd, ActionTiming.unplanned(1, i, cmd.raw, frame.t, t), frame)
                    if self.interrupted.is_set() or self.killswitch.stopped:
                        break  # a skipped line leaves no timing to read
                    last = self.timings[-1].extra
                    if last["verdict"] == "deny" and not last.get("soft"):
                        break
            finally:
                # MCP act, Live act and Insert end here, and the caller then goes
                # back to Listening: never leave the mouse button down.
                task = asyncio.current_task()
                before = task.cancelling() if task is not None else 0
                await self._let_go_bounded("direct commands ended")
            # Cleanup catches cancellation to finish releasing input. Only a
            # new cancellation during cleanup should turn success into Stop.
            if task is not None and task.cancelling() > before:
                raise asyncio.CancelledError
        return self.confirmed

    async def _release_after_stalled_move(self):
        """The move back stalled: send `release mouse` without waiting for
        its acknowledgement. The client runs lines in order, so the button
        goes up after the move, where it went down."""
        s = self.executor.s
        frame = self.ring.newest()
        if s.local or frame is None:
            return
        s.serial += 1
        s.cmd_id = f"c_{s.serial:012d}"
        item = dict(cmd_id=s.cmd_id, line="release mouse", seq=frame.seq, frame_seq=frame.seq, mode=s.mode)
        await s.emit("computer.commands", cmds=[item])
