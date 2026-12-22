"""Resolve a spoken target ("the search field", "the second result") to a point.

Order, cheapest first:
1. the accessibility tree from the client (zero model cost, a few ms);
2. a grounding model on the newest frame (configurable: Gemini computer use,
   any vision model through a provider spec, or a local MLX/LM Studio server
   through `openai-compatible:` / `lmstudio:`).

The live model never sends raw coordinates it is unsure of: it names the
target and this module finds it.
"""

from __future__ import annotations

import asyncio
import re
import time
import unicodedata
from dataclasses import dataclass
from typing import Any, Awaitable, Callable

from ..capture.ring import FrameRing
from ..commands import POINTER, Command, element_name, parse_line
from ..elements import ElementStore, ElementTable
from ..providers.base import Message
from ..types import Frame

TEXT_ROLES = {"AXTextField", "AXTextArea", "AXSearchField", "AXComboBox"}
BUTTON_ROLES = {
    "AXButton",
    "AXMenuButton",
    "AXPopUpButton",
    "AXLink",
    "AXCheckBox",
    "AXRadioButton",
    "AXTab",
    "AXMenuItem",
}
ROLE_WORDS: dict[str, set[str]] = {
    "field": TEXT_ROLES,
    "box": TEXT_ROLES,
    "input": TEXT_ROLES,
    "textbox": TEXT_ROLES,
    "searchbox": TEXT_ROLES,
    "bar": TEXT_ROLES,
    "button": BUTTON_ROLES,
    "link": {"AXLink"},
    "checkbox": {"AXCheckBox"},
    "tab": {"AXTab", "AXRadioButton"},
    "menu": {"AXMenuItem", "AXMenuButton", "AXPopUpButton", "AXMenuBarItem"},
}
# What the Windows and Linux clients call the same controls (CONTROLS and
# CONTENT in clients/core/src/privacy.rs). "document" and "terminal" stay out:
# a whole page or console is no text field to pick by name.
SHORT_ROLES = {
    "button": "AXButton",
    "field": "AXTextField",
    "link": "AXLink",
    "tab": "AXTab",
    "menuitem": "AXMenuItem",
    "cell": "AXCell",
    "row": "AXRow",
    "checkbox": "AXCheckBox",
    "radio": "AXRadioButton",
    "combobox": "AXComboBox",
    "slider": "AXSlider",
    "text": "AXStaticText",
    "image": "AXImage",
}
# What takes text by its number, as the clients call it.
TEXT_INPUTS = TEXT_ROLES | {"field", "combobox", "document"}
ORDINALS = {
    "first": 1,
    "1st": 1,
    "second": 2,
    "2nd": 2,
    "third": 3,
    "3rd": 3,
    "fourth": 4,
    "4th": 4,
    "fifth": 5,
    "5th": 5,
    "sixth": 6,
    "6th": 6,
    "seventh": 7,
    "eighth": 8,
    "ninth": 9,
    "tenth": 10,
    "last": -1,
}
STOP = {
    "the",
    "a",
    "an",
    "on",
    "in",
    "of",
    "to",
    "at",
    "for",
    "please",
    "that",
    "this",
    "it",
    "one",
    "item",
    "element",
    "named",
    "called",
    "labeled",
    "with",
    "list",
    "page",
    "screen",
    "window",
    "click",
    "open",
    "press",
    "tap",
}
INTERACTIVE = (
    TEXT_ROLES | BUTTON_ROLES | {"AXCell", "AXRow", "AXMenuBarItem", "AXDisclosureTriangle", "AXImage", "AXStaticText"}
)
# Their value says whether they are on ("1") or off ("0"). It is no word on
# them: "page 1" is not the open tab.
SWITCHES = {"AXCheckBox", "AXRadioButton", "AXTab", "AXButton", "AXMenuItem"}


def words(text: str) -> list[str]:
    text = unicodedata.normalize("NFC", text.casefold())
    out = []
    start = 0
    for i, c in enumerate(text + " "):  # Flush the last word at the trailing space.
        # A mark (e.g. a Hindi vowel sign) can continue a word but cannot start one.
        if c.isalnum() or (not c.isascii() and i > start and unicodedata.category(c).startswith("M")):
            continue
        if i > start:
            w = text[start:i]
            out.append(w[:-1] if len(w) > 3 and w.endswith("s") and not w.endswith("ss") else w)
        start = i + 1
    return out


class SeveralFields(LookupError):
    """A request that fits more than one text field. The text names them."""


@dataclass
class Found:
    x: int
    y: int
    label: str
    via: str  # "ax" | "grounder:<name>"
    ms: float
    score: float = 1.0
    role: str = ""
    element_id: str | None = None
    element_name: str | None = None
    # The accessibility entry it came from, with every name the app gives it.
    element: dict | None = None

    def as_dict(self) -> dict[str, Any]:
        return {"x": self.x, "y": self.y, "label": self.label, "via": self.via, "ms": round(self.ms, 1)}


def role_of(c: dict) -> str:
    role = c.get("role", "")
    return SHORT_ROLES.get(role, role)


def named_in(target: str, c: dict) -> int:
    """How well a request names a control: 3 when it is the name, 2 when it
    holds the whole name, 1 when it holds every word of it, else 0. "Save
    button" names "Save" but not "Save As"."""
    name = str(c.get("title") or c.get("label") or c.get("placeholder") or "")
    said, asked = " ".join(name.casefold().split()), " ".join(target.casefold().split()).removeprefix("the ")
    if said and said == asked:
        return 3
    if said and f" {said} " in f" {asked} ":
        return 2
    return int(bool(words(name)) and set(words(name)) <= set(words(target)))


def fits(toks: list[str], c: dict) -> bool:
    """On Windows and Linux every word of a request must be in the control's
    name or say its kind, so "Close dialog" is not the window's own Close."""
    kind = c.get("role", "")
    if kind not in SHORT_ROLES:
        return True
    name = words(candidate_text(c))
    return all(
        w in STOP
        or w in ORDINALS
        or SHORT_ROLES[kind] in ROLE_WORDS.get(w, ())
        or (len(w) > 2 and kind.startswith(w))  # "row", or "combo" in "combo box"
        or any(x.startswith(w) for x in name)
        for w in toks
    )


def candidate_text(c: dict) -> str:
    keys = ("title", "label", "placeholder", "id")
    if role_of(c) not in SWITCHES:
        keys += ("value",)
    return " ".join(str(c.get(k) or "") for k in keys)


def describe(c: dict) -> str:
    name = next((c[k] for k in ("title", "label", "placeholder", "id") if c.get(k)), "")
    return f"{c.get('role', '')} '{name}'".strip()


def score_candidate(target_words: list[str], roles: set[str] | None, c: dict) -> float:
    if c.get("w", 1) <= 0 or c.get("h", 1) <= 0:
        return 0.0
    if not target_words:
        s = 0.6 if roles else 0.0
    else:
        cw = set(words(candidate_text(c)))
        hit = 0
        for w in target_words:
            if w in cw:
                hit += 1
            elif w.isdecimal():
                # "Invoice 12" must not select "Invoice 123" or another invoice by name alone.
                return 0.0
            elif any(x.startswith(w) or w.startswith(x) for x in cw if len(x) > 2):
                hit += 1
        s = hit / len(target_words)
    role = role_of(c)
    if roles:
        s = s + 0.3 if role in roles else s * 0.5
    if role == "AXStaticText":
        s *= 0.8
    elif role not in INTERACTIVE:
        s *= 0.6
    return min(s, 1.0)


def _full_name_matches(target: str, roles: set[str] | None, candidates: list[dict]) -> list[dict]:
    """Shortlist controls whose visible name already earns the maximum score."""
    text = target.strip().lower()
    names = {text}
    parts = text.rsplit(maxsplit=1)
    if parts and parts[-1] in ROLE_WORDS:
        if len(parts) == 1 or parts[0] == "the":
            return []  # A role alone, e.g. "the button".
        names.add(parts[0])
    if text.startswith("the "):
        names |= {name.removeprefix("the ").lstrip() for name in names}

    matches = []
    for c in candidates:
        role = role_of(c)
        if role not in (roles or INTERACTIVE) or role == "AXStaticText":
            continue
        label = c.get("title") or c.get("label") or c.get("placeholder")
        if not isinstance(label, str) or label.strip().lower() not in names:
            continue
        if c.get("w", 1) > 0 and c.get("h", 1) > 0:
            matches.append(c)
    return matches


# Words that turn a button's name into its opposite: "Don't Save" is not Save,
# "Ne pas enregistrer" not Enregistrer. "No" and "Undo" do it only in front.
NOT = set(
    words("dont not never without ne pas jamais nicht ohne nie não nao sem sin nunca non senza niet zonder")
    + words("inte utan ikke uden uten nie bez не без ei ilman 안 не")
)
_NOT = re.compile(r"\w\wn['’]t\b|\bsans\b|しない\b|않음\b")


_FIELD_WORD = re.compile(r"\s+(?:text\s+)?(?:field|box|input|bar|line)$", re.IGNORECASE)


def refuses(text: str) -> bool:
    w = words(text)
    return bool(w[:1] in (["no"], ["undo"]) or NOT.intersection(w) or _NOT.search(text.casefold()))


def opposite(target: str, c: dict) -> bool:
    """Named the opposite of what was asked: "Don't Save" for "save", or
    "Save" for "don't save"."""
    name = str(c.get("title") or c.get("label") or "")
    if words(target)[:1] != ["no"]:
        name = re.sub(r"^\s*no\s*[^\w\s]", "", name, flags=re.IGNORECASE)  # "No, keep it" keeps it
    return refuses(name) != refuses(target)


def match_ax(target: str, candidates: list[dict], threshold: float = 0.5) -> tuple[dict, float] | None:
    """Best AX candidate for a description, with ordinals ("second result")."""
    toks = words(target.lower().replace("check box", "checkbox"))
    # A button that does the opposite is no match, not even when it is the only
    # one. A link or a row may just have such a word in its title.
    buttons = ("AXButton", "AXMenuItem")
    candidates = [c for c in candidates if fits(toks, c)]
    turned = [c for c in candidates if role_of(c) in buttons and opposite(target, c)]
    candidates = [c for c in candidates if c not in turned]
    ordinal = next((ORDINALS[t] for t in toks if t in ORDINALS), None)
    roles: set[str] | None = None
    for t in toks:
        if t in ROLE_WORDS:
            roles = (roles or set()) | ROLE_WORDS[t]
    if ordinal is None and len(candidates) > 1:
        # "Save As" can score just as highly as "Save". Prefer the full label before breaking ties by height.
        candidates = _full_name_matches(target, roles, candidates) or candidates
    content = [t for t in toks if t not in STOP and t not in ORDINALS and t not in ROLE_WORDS]
    if not content and not roles:
        # No candidate can score above zero, but a filler word can be a whole
        # name too: the button "Open", the field "To".
        called = [c for c in candidates if named_in(target, c) == 3 and c.get("w", 1) > 0 and c.get("h", 1) > 0]
        called = [c for c in called if role_of(c) != "AXStaticText"] or called
        return (called[0], 1.0) if len(called) == 1 else None

    if ordinal is None:
        # Scores cannot exceed one, so once a perfect match is in, a later
        # candidate can only tie it. If even a perfect score would lose that
        # tie in the ranking below, its label cannot change the result and
        # does not need to be read. Only a numeric height takes this
        # shortcut. Any other value is scored and ranked exactly as before.
        scored = []
        perfect = None
        for c in candidates:
            y = c.get("y", 0)
            numeric = isinstance(y, (int, float))
            skip = not roles or c.get("role") not in SHORT_ROLES  # those have to be counted below
            if skip and numeric and perfect is not None and (bool(c.get("layer")), -y) <= perfect:
                continue
            s = score_candidate(content, roles, c)
            if s <= 0:
                continue
            scored.append((s, c))
            if numeric and s == 1.0 and named_in(target, c) >= 2:
                key = (bool(c.get("layer")), -y)
                if perfect is None or key > perfect:
                    perfect = key
    else:
        scored = [(score_candidate(content, roles, c), c) for c in candidates]
        scored = [(s, c) for s, c in scored if s > 0]
    if not scored:
        return None
    best = max(s for s, _ in scored)
    against = max((score_candidate(content, roles, c) for c in turned), default=0.0)
    if best < threshold or best <= against and best < 1.0:
        return None  # nothing close, or what is as close says the opposite: then not a half match
    if ordinal is None:
        # A control called just what was asked wins: the button "Close tab", not
        # a tab "Closed". Then the best match. Between equal ones it is the one
        # whose whole name was said, then what sits in an open menu, popover,
        # sheet or dialog (it is on top; the one behind may be covered), then
        # the higher.
        def rank(sc: tuple[float, dict]) -> tuple:
            s, c = sc
            n = named_in(target, c)
            called = n == 3 and s >= threshold and role_of(c) != "AXStaticText"
            return called, s, not opposite(target, c), n, bool(c.get("layer"))

        ranks = [rank(sc) for sc in scored]
        first = max(ranks)
        top = [sc for sc, r in zip(scored, ranks) if r == first]
        s, c = min(top, key=lambda sc: sc[1].get("y", 0))
        if roles and len(top) > 1 and c.get("role") in SHORT_ROLES:
            return None  # "Close button": the one in the page or the window's own above it?
        if not content and c.get("role") in SHORT_ROLES and not named_in(target, c):
            return None  # "Menu button" with no control called Menu: the highest one is Minimize or Close there
        return c, s
    # Ordinals: among good matches, keep the most common role (rows of
    # results rather than the heading that also says "results"), then count
    # in reading order.
    group = [(s, c) for s, c in scored if s >= best - 0.15]
    counts: dict[str, int] = {}
    for _, c in group:
        counts[role_of(c)] = counts.get(role_of(c), 0) + 1
    role = max(counts, key=lambda r: (counts[r], r in INTERACTIVE and r != "AXStaticText"))
    group = sorted((c for _, c in group if role_of(c) == role), key=lambda c: (round(c.get("y", 0) / 8), c.get("x", 0)))
    if not group:
        return None
    i = len(group) - 1 if ordinal == -1 else ordinal - 1
    if i >= len(group) or (not content and group[i].get("role") == "button"):
        return None  # On Windows "third button" would be Close
    return group[i], best


def pick_field(target: str, fields: list[dict]) -> tuple[dict | None, list[dict]]:
    """The text field a request names, and all of them when it names several
    as well: "name" is both First name and Last name."""

    def one(fit: list[dict]) -> tuple[dict | None, list[dict]]:
        return (fit[0], []) if len(fit) == 1 else (None, fit)

    fields = [c for c in fields if c.get("w", 1) > 0 and c.get("h", 1) > 0]
    bare = _FIELD_WORD.sub("", target.strip())
    if fit := [c for c in fields if named_in(target, c) == 3]:
        return one(fit)
    said, whole = ([w for w in words(t) if w not in STOP] for t in (bare, target))
    names = [set(words(" ".join(str(c.get(k) or "") for k in ("title", "label", "placeholder", "id")))) for c in fields]
    # "address bar" is Address, or a name with both words in it. With both on the screen it is no guess.
    both = [whole != said and name.issuperset(whole) for name in names]
    if fit := [c for c, all_in in zip(fields, both) if all_in or named_in(bare, c) == 3]:
        return one(fit)
    if said and (fit := [c for c, name in zip(fields, names) if name.issuperset(said)]):
        return one(fit)  # also "last name", which is no count here
    if any(w in ORDINALS for w in said):  # "second address"
        if "name" in said:  # "last name" is no count: it may be called Surname
            return None, []
        m = match_ax(target, fields)
        return (m[0] if m else None), []
    return one([c for c in fields if match_ax(bare, [c], 0.6)])  # not half a name


class ProviderGrounder:
    """Ask a vision model for one `click X Y` line on the newest frame.

    Works with `gemini-computer-use:<model>` (native computer-use actions on
    a 0-999 grid, mapped back to frame pixels by the adapter), any provider
    that takes images, and local servers (MLX via `mlx_vlm.server` or LM
    Studio) through `openai-compatible:` / `lmstudio:` specs.
    """

    def __init__(self, spec: str, config):
        from ..providers import get_provider

        self.spec = spec
        self.provider = get_provider(spec, config)
        self.name = spec
        self.calls = 0
        self.input_tokens = 0
        self.output_tokens = 0

    async def locate(self, target: str, frame: Frame) -> tuple[int, int] | None:
        from ..commands import GRID, NORM1000, coordinate_space, grid_to_frame

        grid = coordinate_space(self.provider) == NORM1000  # e.g. Gemini models point on a 0-1000 grid
        units = (
            f"on a 0-{GRID} grid (0 0 top-left, {GRID} {GRID} bottom-right)"
            if grid
            else f"in screenshot pixels (the screenshot is {frame.width}x{frame.height})"
        )
        prompt = (
            f"Click the center of: {target}.\n"
            f'Reply with exactly one line `click X Y` {units}, or `say "not found"` if it is not visible.'
        )
        msgs = [
            Message("system", "You are a GUI grounding model. Output one command line only."),
            Message("user", prompt),
        ]
        text, places = "", set()
        self.calls += 1
        async for chunk in self.provider.stream(msgs, images=[frame], max_tokens=200):
            text += chunk
        t = getattr(self.provider, "timing", None)
        self.input_tokens += getattr(t, "input_tokens", 0) or 0
        self.output_tokens += getattr(t, "output_tokens", 0) or 0
        if getattr(t, "truncated", False):  # cut at the token limit: "click 640 3" may be half of "click 640 300"
            text = text[: text.rfind("\n") + 1]
        for line in text.splitlines():
            if grid:
                p = parse_line(line, width=GRID + 1, height=GRID + 1)
                p = grid_to_frame(p, frame.width, frame.height) if isinstance(p, Command) else p
            else:
                p = parse_line(line, width=frame.width, height=frame.height)
            if isinstance(p, Command) and p.verb in POINTER:
                clicks = p.verb in ("click", "double")  # which button does not matter here
                places.add((int(p.args["x"]), int(p.args["y"])) if clicks else None)
        # A scroll or a move names a place too, often the middle of the
        # picture, when the model does not see the target. Two places are none.
        return places.pop() if len(places) == 1 else None


AxQuery = Callable[[], Awaitable[list[dict] | None]]
AX_POLL_S = 0.25


class Resolver:
    """Tiers: AX fuzzy match (free, ms) -> a choice question over the numbered
    AX table (Decisions API, text only) -> pixel grounder on the frame."""

    def __init__(
        self,
        ax_query: AxQuery | None,
        grounder: ProviderGrounder | None,
        frame: Callable[[], Frame | None],
        chooser=None,
        max_choices: int = 40,
        *,
        elements: ElementStore | None = None,
        ring: FrameRing | None = None,
    ):
        self.ax_query = ax_query
        self.elements = elements
        self.ring = ring  # a changed frame wakes a pending AX retry
        self.grounder = grounder
        self.frame = frame
        self.chooser = chooser  # a Decider; None disables the choice tier
        self.max_choices = max_choices
        self.stats = {"ax": 0, "ax_choice": 0, "grounder": 0, "miss": 0}

    def _found(self, c: dict, cands: list[dict], via: str, t0: float, score: float) -> Found:
        # On Windows every row of a list can use the same id for its button,
        # and an id of digits is a place in the list (File Explorer). Neither
        # says which control it was, so the name has to.
        own_id = str(c.get("id") or "")
        if own_id.isdigit() or sum(str(o.get("id") or "") == own_id for o in cands) > 1:
            own_id = ""
        name = next((str(c[k]) for k in ("title", "label", "placeholder", "id") if c.get(k)), "")
        return Found(
            int(c["x"] + c["w"] / 2),
            int(c["y"] + c["h"] / 2),
            describe(c),
            via,
            (time.perf_counter() - t0) * 1000,
            score,
            c.get("role", ""),
            own_id or None,
            name or None,
            element=c,
        )

    async def _choose(self, target: str, cands: list[dict]) -> dict | None:
        from ..decide.base import Question

        usable = [c for c in cands if c.get("w", 0) > 0 and c.get("h", 0) > 0][: self.max_choices]
        if not usable:
            return None
        # Reading order, numbered, so "second" and "below X" are answerable.
        usable.sort(key=lambda c: (round(c.get("y", 0) / 8), c.get("x", 0)))
        options = [
            f"{i + 1}. {describe(c)}" + (f" = {c['value'][:40]!r}" if c.get("value") else "")
            for i, c in enumerate(usable)
        ]
        no_match = "none of these"
        options.append(no_match)
        q = Question(
            name="target",
            kind="choice",
            instructions=f"Elements of the app on screen, in reading order (top to bottom). Which one does the user mean by: {target!r}?",
            options=options,
        )
        try:
            async with asyncio.timeout(6):
                answers = await self.chooser.decide([q])
        except Exception:
            return None
        a = answers[0] if answers else None
        if a is None or not a.choice or a.choice == no_match:
            return None
        # With one unrelated element the local decider ties it with "none of these" at 0.5.
        probabilities = a.probabilities or {}
        p = probabilities.get(a.choice, a.confidence)
        if p is not None and (p < 0.4 or p <= probabilities.get(no_match, 0.0)):
            return None
        return usable[options.index(a.choice)] if a.choice in options else None

    async def _matching_table(self, target: str, previous: ElementTable | None) -> None:
        while True:
            previous = await self.elements.next_table(previous)
            if match_ax(target, list(previous.elements.values())):
                return

    async def _wait_for_retry(self, target: str, previous: ElementTable | None, delay: float, seq: int) -> None:
        """Wait up to `delay` for a reason to query AX again: a pushed table
        that matches (never act on its coordinates) or a changed screen frame
        after `seq` (public #71: the control usually appears with the frame,
        so the retry runs then instead of at the end of a fixed delay)."""
        waits = []
        if self.elements is not None:
            waits.append(self._matching_table(target, previous))
        if self.ring is not None:
            waits.append(self.ring.wait_for(lambda f: f.seq > seq and f.changed, timeout=delay))
        if not waits:
            await asyncio.sleep(delay)
            return
        tasks = [asyncio.ensure_future(w) for w in waits]
        try:
            # The table can be truncated or the client may not push one: the delay still bounds the wait.
            await asyncio.wait(tasks, timeout=delay, return_when=asyncio.FIRST_COMPLETED)
        finally:
            for t in tasks:
                t.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)

    async def find(self, target: str, *, wait_s: float = 1.5, fields: bool = False) -> Found | None:
        """AX first (retrying briefly: the element may be about to appear),
        then the grounder. `fields`: text fields only, and no guess, since
        text in the wrong field is worse than none (SeveralFields)."""
        # Only a genuinely blank description can skip all tiers. A symbol
        # or a name outside the tokenizer's vocabulary can still be visible.
        if not target.strip():
            self.stats["miss"] += 1
            return None
        t0 = time.perf_counter()
        deadline = t0 + wait_s
        cands: list[dict] | None = None
        while self.ax_query is not None:
            # A table can arrive while the client is answering ax.query.
            previous = self.elements.latest if self.elements is not None else None
            seq = self.ring.seq if self.ring is not None else 0  # a frame during the query wakes the retry
            cands = await self.ax_query()
            if cands is None:  # client cannot answer AX queries
                break
            if fields:  # not the label or the button of the same name
                cands = [c for c in cands if c.get("role") in TEXT_INPUTS]
                c, several = pick_field(target, cands)
                if several:
                    raise SeveralFields(", ".join(repr(element_name(c)[:40]) for c in several[:8]))
                m = c and (c, 1.0)
            else:
                m = match_ax(target, cands)
            if m:
                c, s = m
                self.stats["ax"] += 1
                return self._found(c, cands, "ax", t0, s)
            remaining = deadline - time.perf_counter()
            if remaining <= 0:
                break
            await self._wait_for_retry(target, previous, min(AX_POLL_S, remaining), seq)
        if fields:
            self.stats["miss"] += 1
            return None
        if cands and self.chooser is not None:
            c = await self._choose(target, cands)
            if c is not None:
                self.stats["ax_choice"] += 1
                return self._found(c, cands, "ax+choice", t0, 0.8)
        frame = self.frame()
        if self.grounder is not None and frame is not None:
            try:
                async with asyncio.timeout(15):
                    pt = await self.grounder.locate(target, frame)
            except Exception:
                pt = None
            if pt:
                self.stats["grounder"] += 1
                return Found(
                    pt[0], pt[1], target, f"grounder:{self.grounder.name}", (time.perf_counter() - t0) * 1000, 0.7
                )
        self.stats["miss"] += 1
        return None
