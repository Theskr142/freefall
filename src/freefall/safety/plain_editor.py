"""Writing in Notepad, Word and Excel on Windows: where Enter only starts a
new line or goes on to the next cell, so nothing is sent and the gate need not
ask (the Mac has the same rule by bundle id, `EDITOR_APPS` in gate.py).

It holds only while all of this is known:
- The session is limited to one app and its program is exactly one of APPS.
- The last thing this run clicked (or typed into by number) is that app's own
  writing area, by its control type or its fixed id, not by a word in its name:
  the text of a Notepad window, a page in Word, a cell or the Name Box in Excel.
  A comment, a chat, a prompt or a find box is none of these.
- Since then only typing, Enter, Tab, erasing and moving around in the text:
  any other key, click or line ends it, and so does a window or dialog that
  opens or an area that is gone (`EditingArea.check`).

Excel runs what a formula says, so a cell may hold words, numbers and the
functions in PLAIN_FUNCTIONS over cells of the same workbook. Anything else (a
function that is not listed, a link, another file, a DDE call such as
`=cmd|...`) asks before it goes in. An entry can also become a formula in ways
this does not follow (a sign from a key, a held key, the Name Box), so the
names in _REACHES ask in every text for Excel.
"""

from __future__ import annotations

import re
import unicodedata
from collections.abc import Mapping
from dataclasses import dataclass, replace

from ..commands import Command, element_dialog, element_names

APPS = {"notepad": "text", "winword": "text", "excel": "cells"}
TEXT, CELL, NAME_BOX = "text", "cell", "name box"

_CELL_ID = re.compile(r"[A-Z]{1,3}[1-9][0-9]{0,6}")
_PLACE = re.compile(r"\$?[A-Z]{1,3}\$?[1-9][0-9]{0,6}(?::\$?[A-Z]{1,3}\$?[1-9][0-9]{0,6})?", re.I)
# Word's page (UIA_AutomationId_Word_Page_1) and the text on it.
_WORD_AREA = re.compile(r"UIA_AutomationId_Word_(?:Page_[0-9]+|Content)|Body")
_NOTEPAD_EDIT = "15"  # Notepad's text box before Windows 11, where it is a "document"
STAY_KEYS = {
    "return", "tab", "delete", "forwarddelete", "up", "down", "left", "right",
    "home", "end", "pageup", "pagedown",
}  # fmt: skip
QUIET_VERBS = {"wait", "say", "note", "move", "scroll", "inspect", "point"}


def program(name: str | None) -> str | None:
    """The key in APPS for a target app as the Windows client names it
    (`notepad`, `Notepad.exe` or a full path), else None. The whole file name
    must match: `notepad++.exe` and `notepad-chat.exe` are other apps."""
    stem = re.split(r"[\\/]", (name or "").strip())[-1].lower().removesuffix(".exe")
    return stem if stem in APPS else None


def area_kind(app: str | None, el: object) -> str:
    """TEXT, CELL or NAME_BOX when the element is the app's writing area, else ""."""
    if app not in APPS or not isinstance(el, dict) or el.get("enabled") is False or element_dialog(el):
        return ""
    role, ident = str(el.get("role") or ""), str(el.get("id") or "").strip()
    if app == "notepad":
        return TEXT if role == "document" or (role == "field" and ident == _NOTEPAD_EDIT) else ""
    if app == "winword":
        return TEXT if role in ("document", "field") and _WORD_AREA.fullmatch(ident) else ""
    if role == "cell" and _CELL_ID.fullmatch(ident):
        return CELL
    if role in ("combobox", "field") and (ident == "NameBox" or element_names(el)[:1] == ["Name Box"]):
        return NAME_BOX
    return ""


@dataclass(frozen=True)
class Editing:
    """What the gate needs to know about one line: the area it acts in ("" when
    that is not known) and, for a line that types into Excel, the entry with
    that text and whether the text names something that reaches outside."""

    kind: str = ""
    entry: str = ""
    reaches: bool = False


UNKNOWN = Editing()


class EditingArea:
    """The writing area keys go to, as far as this run knows it. In Excel also
    what was typed since the last finished entry, area known or not: a formula
    can be typed in pieces, in the formula bar or before the first click."""

    def __init__(self) -> None:
        self.typed = ""
        self.formula = False  # the entry was begun as one, or may hold one already
        self.signs = False  # some entry of this run starts like a formula
        self.put: dict[str, str] = {}  # cell id -> what this run put in by number
        self.last = ""  # the end of all text typed into Excel, wherever it went
        self.cut = False  # the element table does not hold every control
        self.leave()

    def leave(self) -> None:
        self.kind = ""
        self.el: dict | None = None
        self.windows: object = None
        self.place = ""  # typed in the Name Box

    def refused(self) -> None:
        """A planned line did not run: what it would have typed is not there."""
        self.leave()
        self.typed = "=" if self.formula else ""

    def check(self, elements: Mapping[int, dict] | None, windows: object, cut: bool = False) -> None:
        """At the start of a turn: the same number of windows (a menu is one), no
        dialog, and the area is still there. A cell may have scrolled away or
        moved on, so any cell in sight is enough. `cut`: the table is not
        complete, so a prompt box on a Word page may be missing from it."""
        self.cut = cut
        if not self.kind:
            return
        els = list(elements.values()) if elements else []
        if windows != self.windows or any(map(element_dialog, els)):
            self.leave()
        elif self.kind == CELL:
            if not any(area_kind("excel", e) == CELL for e in els):
                self.leave()
        elif not any(_same(e, self.el) for e in els) or (cut and area_kind("winword", self.el)):
            self.leave()

    def after(self, cmd: Command, app: str | None, hit: dict | None, held: bool, windows: object) -> Editing:
        """What this line writes in, and move on to where the keys go after it.
        `hit`: the element the line lands on. `held`: a key or button is down,
        which turns typing into shortcuts."""
        now = self._after(cmd, app, hit, held, windows)
        if app == "excel" and cmd.verb in ("type", "el_type"):
            text = _plain_signs(self.last + cmd.args["text"])
            seen, self.last = len(self.last), text[-KEEP:]
            if any(m.end() > seen for m in _REACHES.finditer(text)):
                return replace(now, reaches=True)
        return now

    def _after(self, cmd: Command, app: str | None, hit: dict | None, held: bool, windows: object) -> Editing:
        v, a = cmd.verb, cmd.args
        if app is None or held:
            self.leave()
        elif v in ("click", "double") and a.get("button", "left") == "left":
            self._enter("" if self.cut and app == "winword" else area_kind(app, hit), hit, windows)
            # A click inside a formula adds the cell to it, and a double click
            # opens what is already in the cell.
            self.formula = self.formula or v == "double" or a.get("count", 1) > 1
            if self.kind == CELL:
                self.typed = "=" if self.formula else ""
            elif self.kind == NAME_BOX and self.formula:
                self.leave()  # inside a formula it lists functions
            return Editing(self.kind)
        elif v == "el_type":
            # The client puts the text into the element without moving the
            # focus. Notepad has one writing area, so keys go there too.
            kind = area_kind(app, hit)
            if kind == TEXT and app == "notepad":
                self._enter(kind, hit, windows)
            else:
                self.leave()
            if app == "excel":
                return Editing(kind, self._by_number(hit, a["text"]))
            return Editing("" if self.cut and app == "winword" else kind)
        elif v in QUIET_VERBS:
            return Editing(self.kind)
        elif v == "type" and app == "excel" and self.kind != NAME_BOX:
            return self._type_cell(a["text"])
        elif v == "type" and self.kind:
            return self._type(a["text"])
        elif v in ("press", "hold") and app == "excel" and self.kind != NAME_BOX:
            return self._press_cell(set(a["keys"]) if v == "press" else {a.get("key")})
        elif v == "press" and self.kind and len(a["keys"]) == 1 and set(a["keys"]) <= STAY_KEYS:
            return self._press(a["keys"][0])
        else:
            self.leave()
        return UNKNOWN

    def _enter(self, kind: str, el: dict | None, windows: object) -> None:
        self.leave()
        if kind:
            self.kind, self.el, self.windows = kind, el, windows

    def _by_number(self, el: dict | None, text: str) -> str:
        """The client adds the text to what the element holds."""
        el = el or {}
        ident = str(el.get("id") or "")
        now = self.put.get(ident, "") + text
        self.put[ident] = now
        # What it held before this run, or what keys put there, is not known.
        return "=" + now if self.signs or str(el.get("value") or "").strip() else now

    def _type(self, text: str) -> Editing:
        """In Notepad, Word and Excel's Name Box."""
        ends = "\n\r\t" if self.kind == TEXT else ""
        if _control(text, ends):
            self.leave()  # a control character may be a shortcut or leave the box
            return UNKNOWN
        self.place += text
        return Editing(self.kind)

    def _press(self, key: str) -> Editing:
        now = Editing(self.kind)
        if self.kind == NAME_BOX:
            if key in ("return", "tab"):
                if key != "return" or not _PLACE.fullmatch(self.place.strip()):
                    self.leave()
                    return now if key == "return" else UNKNOWN
                self.kind, self.typed, self.formula = CELL, "", False
            self.place = "?"  # what it holds now is not known
        return now

    def _type_cell(self, text: str) -> Editing:
        self.typed += text
        now = self.typed
        if _control(text, "\n\r\t"):
            self.leave()
        lines = entries(now)
        self.typed = lines[-1]
        self.formula = _starts(self.typed) or (self.formula and len(lines) == 1)
        self.signs = self.signs or any(map(_starts, lines))
        return Editing(self.kind, now)

    def _press_cell(self, keys: set) -> Editing:
        now = Editing(self.kind)
        if not (len(keys) == 1 and keys <= STAY_KEYS):
            self.leave()
        if keys <= {"return", "tab"}:
            self.typed = entries(self.typed + "\n")[-1]
            self.formula = bool(self.typed)
        elif keys <= {"delete", "forwarddelete"} and self.kind and self.typed and not self.formula:
            # Plain words with the caret behind them: "delete" is Backspace, and
            # the other one finds nothing to delete there.
            self.typed = self.typed[:-1] if "delete" in keys else self.typed
        elif "f2" in keys or self.formula or (self.typed and (not self.kind or keys & {"delete", "forwarddelete"})):
            # Changing an entry, not beginning one: what is typed next may turn
            # it into a formula, so it is read as one.
            self.typed, self.formula = "=" + self.typed.lstrip("="), True
        elif self.kind:
            self.typed = ""  # moving on ends plain words
        return now if self.kind else UNKNOWN


def _control(text: str, ends: str) -> bool:
    return any(unicodedata.category(ch) == "Cc" and ch not in ends for ch in text)


def _same(a: dict, b: dict | None) -> bool:
    return b is not None and all(a.get(k) == b.get(k) for k in ("role", "id", "title", "label"))


# Functions that only calculate over the cells they are given. Not here, so
# they ask: WEBSERVICE, IMAGE, RTD, CALL, HYPERLINK, INDIRECT, PY and every
# name that is not known.
PLAIN_FUNCTIONS = frozenset(
    "ABS AND AVERAGE AVERAGEA AVERAGEIF AVERAGEIFS CEILING CHOOSE COLUMN COLUMNS CONCAT CONCATENATE COUNT COUNTA "
    "COUNTBLANK COUNTIF COUNTIFS DATE DATEDIF DATEVALUE DAY DAYS EDATE EOMONTH EXACT EXP FILTER FIND FLOOR FV HLOOKUP "
    "HOUR IF IFERROR IFNA IFS INDEX INT ISBLANK ISERROR ISEVEN ISNUMBER ISODD ISTEXT LARGE LEFT LEN LN LOG LOG10 "
    "LOOKUP LOWER MATCH MAX MAXIFS MEDIAN MID MIN MINIFS MINUTE MOD MODE MONTH NETWORKDAYS NOT NOW NPER OR PERCENTILE "
    "PI PMT POWER PRODUCT PROPER PV QUOTIENT RAND RANDBETWEEN RANK RATE REPLACE REPT RIGHT ROUND ROUNDDOWN ROUNDUP ROW "
    "ROWS SEARCH SECOND SEQUENCE SMALL SORT SORTBY SQRT STDEV SUBSTITUTE SUBTOTAL SUM SUMIF SUMIFS SUMPRODUCT SWITCH "
    "TEXT TEXTJOIN TIME TODAY TRANSPOSE TRIM TRUE FALSE TRUNC UNIQUE UPPER VALUE VAR VLOOKUP WEEKDAY WEEKNUM WORKDAY "
    "XLOOKUP XMATCH YEAR YEARFRAC".split()
)
_STARTS = ("=", "+", "-", "@")
_CALL = re.compile(r"(?<![\w.])(?![\d.]+\s*+\()([\w.]++)\s*+\(")  # "+1 (212)" is no call
# What reaches out of the workbook, in any text for Excel, formula or not.
_REACHES = re.compile(
    r"(?<![A-Za-z])(?:RTD|WEBSERVICE|CALL|REGISTER(?:\.ID)?|IMAGE|HYPERLINK|INDIRECT|PY|STOCKHISTORY|CUBE[A-Z]+|"
    r"TRANSLATE|DETECTLANGUAGE|COPILOT|IMPORTDATA)\(|\|[^\n\r|]*!",
    re.I,
)
KEEP = 300  # characters of earlier text a name may have begun in
# DDE, another file or address, a table or array, `name!` that is no cell of
# another sheet, and a call on a result: `=CHOOSE(1,RTD)(A1)`.
_OUTSIDE = re.compile(r"""[|\[\]\\{}`]|//|\.\w+'?!|!(?!\$?[A-Z]{1,3}(?:\$?[0-9]|:))|\)\s*+\(""", re.I)
# Excel does not take a formula that ends here: it shows a message and goes on
# with the same entry.
_OPEN_END = "-+*/^&=<>,;(@!:"


def _plain_signs(text: str) -> str:
    """Excel also takes the wide signs of Japanese and Chinese keyboards, and
    what cannot be seen must not hide a sign behind it."""
    return "".join(ch for ch in unicodedata.normalize("NFKC", text) if unicodedata.category(ch) != "Cf")


def _starts(entry: str) -> bool:
    return entry.strip()[:1] in _STARTS


def entries(text: str) -> list[str]:
    """The cell entries in what was typed. A line break or a Tab goes on to the
    next cell, unless a formula is not finished yet. The last one is open."""
    out: list[str] = []
    entry: list[str] = []
    formula: bool | None = None
    depth, end = 0, ""
    for n, line in enumerate(re.split(r"[\n\r\t]", _plain_signs(text))):
        if n and not (formula and (depth > 0 or end in _OPEN_END)):
            out.append("".join(entry))
            entry, formula, depth, end = [], None, 0, ""
        entry.append(line)
        if words := line.strip():
            formula = _starts(words) if formula is None else formula
            depth += words.count("(") - words.count(")")
            end = words[-1]
    return [*out, "".join(entry)]


def plain_cell_text(entry: str) -> bool:
    """Words, a number, or a formula that only calculates in this workbook."""
    for line in entries(entry):
        line = line.strip()
        if line[:1] == "/":
            return False  # opens Excel's menu
        if line[:1] in _STARTS and (
            _OUTSIDE.search(line) or any(m.group(1).upper() not in PLAIN_FUNCTIONS for m in _CALL.finditer(line))
        ):
            return False
    return True
