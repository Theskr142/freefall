"""One send the person ordered in so many words ("text Sarah that I am running late").

  order(request)                    the Order, or None when it is not a clear one
  fit(order, app, button, box, on)  whether this press sends exactly that
  beside(button, box, on)           the text a send would send, for the question

Plain rules, no model. In doubt the answer is no, and then the person is asked
as always, so the worst case is one question more. Only for the person's own
words typed or spoken now: whoever calls this checks that, and uses an Order once.
English first: a request in another language is never an Order.
"""

from __future__ import annotations

import re
import unicodedata
from collections.abc import Sequence
from dataclasses import dataclass

from ..instant import is_browser

MAX_REQUEST = 500
SEND_NAMES = frozenset({"send", "send message", "send email"})
# A client's list ends here and cuts each value here (elements.py): what is
# longer was not read in full.
MAX_ELEMENTS, MAX_VALUE = 150, 200
# Frame pixels between the box and its button.
NEAR = 120

_LEAD = re.compile(r"^(?:please |(?:can|could|would|will) you (?:please )?)?(send|text|message|email) (.+)$")
_TO = re.compile(r"^(?:an? |the )?(?:message|text|note|email) to (.+)$")
_QUOTED = re.compile(r'^"([^"]+)" to ([^"]+)$')
_GIVE = re.compile(r"^(.+?) an? (?:message|text|note|email)(?: that says| that| saying|:|,) ?(.+)$")
# What may stand between the name and the message.
_SAYS = re.compile(r"^(?: that says | that | saying | to say |: ?|, )(.+)$")
# Without one of those, the message must start with a word that is no name.
_STARTS = re.compile(
    r"^ ((?:i|i'm|i'll|i've|i'd|we|we're|we'll|we've|it|it's|the|my|our|hi|hello|hey|thanks|thank|yes|no|ok|okay)\b.+)$"
)
# Words that say not now, not yet or not this, and everybody.
_WAIT = re.compile(
    r"\b(?:draft|write|prepare|compose|don't|dont|do not|not|never|unless|if|when|whenever|before|after|later|once|until"
    r"|till|as soon as|first|then|maybe|perhaps|in (?:a|an|one|two|three|\w+) (?:second|minute|hour|day|week|month)s?"
    r"|in \d+|tonight|today|tomorrow|morning|noon|afternoon|evening|midnight"
    r"|(?:mon|tues|wednes|thurs|fri|satur|sun)day|next|at \d+|\d+ ?(?:am|pm)|\d+:\d+|o'clock|wait|hold on|check|show me"
    r"|ask me|read it|let me|everyone|everybody|all|both|each|instead|cancel|stop|schedule|remind)\b"
)
_MONEY = re.compile(
    r"[$€£¥₪₹₽₩]|\b(?:dollars?|euros?|pounds?|bucks|cents|shekels?|rupees?|yen|usd|eur|gbp|ils|nis|cash|money|pay|pays|paid"
    r"|payments?|price|refund|transfer|invoice|venmo|zelle|paypal|bank|iban|bitcoin|btc|crypto|gift cards?)\b"
)
_ADDRESS = re.compile(r"^[^\s@,;<>\"()]+@[^\s@,;<>\"()]+\.[^\s@,;<>\"()]+$")
# How a message box names the person: "Message Sarah Cohen", "Type a message to Sarah".
_BOX_TO = re.compile(r"^(?:message|text|reply to|(?:type|write|send)(?: a)? message to) ?:? @?(.+?)(?:\.\.\.|…)?$")
_TO_FIELD = re.compile(r"^(?:to|recipients?|to recipients?)\W*$")
# A field that is about more than the words of the message.
_OTHER_FIELD = re.compile(r"\b(?:cc|bcc|subject|amount|total|price|attach\w*)\b")
_FILE = re.compile(r"\.(?:pdf|docx?|xlsx?|pptx?|csv|txt|zip|7z|rar|exe|msi|png|jpe?g|gif|heic|mp[34]|mov|wav|eml)\b")

_FIELDS = frozenset({"field", "combobox", "document", "terminal"})
_NAMES = ("title", "label", "placeholder")
_WORD = re.compile(r"\d+(?:[.,:/]\d+)*|[^\W\d_]+(?:'[^\W\d_]+)*")
_SHORT = {
    "i'm": "i am", "i'll": "i will", "i've": "i have", "we're": "we are", "we'll": "we will", "we've": "we have",
    "it's": "it is", "that's": "that is", "you're": "you are", "you'll": "you will", "he's": "he is",
    "she's": "she is", "they're": "they are", "there's": "there is", "let's": "let us", "can't": "can not",
    "cannot": "can not", "won't": "will not", "isn't": "is not", "aren't": "are not", "wasn't": "was not",
    "doesn't": "does not", "didn't": "did not", "haven't": "have not", "couldn't": "could not",
}  # fmt: skip
# All the assistant may add: a greeting or the name before the message, thanks after it.
_GREETS = frozenset({"hi", "hello", "hey", "dear"})
_THANKS = (["thanks"], ["thank", "you"], ["many", "thanks"])
# Signs that may differ. Any other sign in the box must be in the request.
_PLAIN = frozenset(" \r\n.,!;:'\"")


@dataclass(frozen=True)
class Order:
    verb: str
    rest: str  # from the name on; "" when `who` and `words` are apart
    who: str = ""
    words: str = ""
    asked: str = ""  # the whole request


@dataclass(frozen=True)
class Fit:
    why: str = ""  # why the person is asked, "" when it is the order
    to: str = ""
    words: str = ""

    def __bool__(self) -> bool:
        return not self.why


def _plain(text: str) -> str:
    """One spelling for quotes, case and spaces."""
    text = unicodedata.normalize("NFKC", text).casefold()
    text = text.translate({0x2018: "'", 0x2019: "'", 0x201C: '"', 0x201D: '"'})
    return " ".join(text.split())


def order(request: str) -> Order | None:
    """The one send this request orders, or None: a question, a request that
    says wait, money, more than one reading, or anything that is not English."""
    if not isinstance(request, str) or len(request) > MAX_REQUEST or not _shown(request):
        return None
    text = _plain(request).removesuffix(" please").rstrip(" .!")
    if "?" in text or _WAIT.search(text) or _MONEY.search(text):
        return None
    m = _LEAD.match(text)
    if m is None:
        return None
    verb, rest = m.groups()
    if verb != "send":
        return Order(verb, rest, asked=text)
    if m := _TO.match(rest):
        return Order("email" if " email to " in f" {rest[: m.start(1)]}" else verb, m[1], asked=text)
    if m := _QUOTED.match(rest):
        return Order(verb, "", m[2], m[1], text)
    if m := _GIVE.match(rest):
        return Order(verb, "", m[1], m[2], text)
    return None


def _shown(text: str) -> bool:
    """No characters nobody sees, apart from line ends."""
    return all(c in "\r\n" or unicodedata.category(c) not in ("Cc", "Cf", "Co", "Cn", "Cs") for c in text)


def _said(text: str) -> list[str]:
    out: list[str] = []
    for word in _WORD.findall(_plain(text)):
        out += _SHORT.get(word, word).split()
    return out


def _message(o: Order, to: str, app: str) -> str | None:
    """The words of the message when the order names exactly `to`."""
    name = re.escape(to) if "@" in to else r"[\W_]+".join(map(re.escape, _WORD.findall(to)))
    if not name:
        return None
    if not o.rest:
        return o.words if re.fullmatch(name, o.who) else None
    m = re.match(rf"{name}(?=[ :,])(?: (?:on|in|with|via|using) {re.escape(_plain(app))}(?=[ :,]))?", o.rest)
    if m is None:
        return None
    rest = o.rest[m.end() :]
    m = _SAYS.match(rest) or _STARTS.match(rest)
    return m[1] if m else None


def _same_words(asked: str, message: str, typed: str, to: str) -> bool:
    """The box holds the message: the same words in the same order."""
    if not _shown(typed) or any(c not in _PLAIN and not c.isalnum() and c not in asked for c in _plain(typed)):
        return False
    box, want, name = _said(typed), _said(message), _said(to)
    if not want:
        return False
    greet = [[], *([g] for g in _GREETS)]
    before = [g + n for g in greet for n in ([], name, name[:1])]
    return any(b + want + a == box for b in before for a in ([], *_THANKS))


def _names(el: dict) -> list[str]:
    return [_plain(v) for k in _NAMES if isinstance(v := el.get(k), str) and v.strip()]


def _as_shown(to: str, box: dict) -> str:
    """The name as the app writes it: Sarah Cohen, not sarah cohen."""
    for name in (box.get(k) for k in _NAMES):
        if isinstance(name, str) and (m := re.search(re.escape(to), name, re.I)):
            return m[0]
    return to


def _rect(el: dict) -> tuple[int, int, int, int] | None:
    r = tuple(el.get(k) for k in "xywh")
    return r if all(type(v) is int for v in r) and r[2] > 0 and r[3] > 0 else None


def _near(a: dict, b: dict) -> bool:
    ra, rb = _rect(a), _rect(b)
    if ra is None or rb is None:
        return False
    gap = [max(ra[i], rb[i]) - min(ra[i] + ra[i + 2], rb[i] + rb[i + 2]) for i in (0, 1)]
    return max(gap) <= NEAR


def _is(el: dict, other: dict) -> bool:
    """The same element, wherever it is now."""
    return all((el.get(k) or None) == (other.get(k) or None) for k in ("role", *_NAMES, "id"))


def beside(button: dict | None, box: dict | None, elements: Sequence[dict]) -> str:
    """`, Message Sarah: "I am late"`: the box last typed into, else the one box
    with words next to the button. "" when there is not exactly one."""
    fields = [e for e in elements if e.get("role") in _FIELDS]
    found = [e for e in fields if box is not None and _is(e, box)]
    if box is None and button is not None:
        found = [e for e in fields if (e.get("value") or "").strip() and _near(e, button)]
    if len(found) != 1 or not (words := " ".join((found[0].get("value") or "").split())):
        return ""
    name = next((" ".join(v.split()) for k in _NAMES if (v := found[0].get(k))), "the text")
    if len(found[0]["value"]) >= MAX_VALUE:
        return f', {name}: a long text that starts with "{words[:60]}"'
    return f', {name}: "{words}"'


def fit(o: Order, app: str, button: dict, box: dict, elements: Sequence[dict]) -> Fit:
    """Is pressing `button` in `app` exactly this order? `box`: the text box
    this run typed the message into. `elements`: the app's elements, read
    after the typing, with their values."""
    if not app or is_browser(app):
        return Fit("a web page can look like anything")
    if len(elements) >= MAX_ELEMENTS:
        return Fit("the app shows more than was read")
    sends = [e for e in elements if e.get("role") == "button" and SEND_NAMES & set(_names(e))]
    if len(sends) != 1 or not _is(sends[0], button) or not set(_names(sends[0])) <= SEND_NAMES:
        return Fit("not the app's one Send button")
    send = sends[0]
    if send.get("enabled") is False or send.get("dialog") or box.get("dialog"):
        return Fit("the Send button is in a dialog or off")
    fields = [e for e in elements if e.get("role") in _FIELDS]
    found = [e for e in fields if _is(e, box)]
    if len(found) != 1:
        return Fit("the message box is not there once")
    box, others = found[0], [e for e in fields if e is not found[0]]
    typed = box.get("value")
    if not isinstance(typed, str) or not typed.strip():
        return Fit("the message cannot be read")
    if len(typed) >= MAX_VALUE:
        return Fit("the message is too long to read in full")
    if box.get("dialog"):
        return Fit("the message box is in a dialog")
    if any(_OTHER_FIELD.search(n) for e in [box, *others] if (e.get("value") or "").strip() for n in _names(e)):
        return Fit("there is more than a message to send")
    if any(_FILE.search(n) for e in elements if e is not box and _near(e, box) for n in _names(e)):
        return Fit("a file may go with it")

    to_fields = [e for e in others if any(_TO_FIELD.match(n) for n in _names(e))]
    if to_fields or o.verb == "email":
        to = (to_fields[0].get("value") or "").strip() if len(to_fields) == 1 else ""
        if not _ADDRESS.match(to):
            return Fit("the To field does not show one address")
        if not _near(send, box) and not _near(send, to_fields[0]):
            return Fit("the Send button is somewhere else")
    else:
        to = {m[1] for n in _names(box) if (m := _BOX_TO.match(n))}
        if len(to) != 1:
            return Fit("the box does not name one person")
        to = to.pop()
        if set(to) & set("#,&+@") or " and " in f" {to} ":
            return Fit("the box names more than one person")
        if not _near(send, box):
            return Fit("the Send button is somewhere else")
    message = _message(o, _plain(to), app)
    if message is None:
        return Fit("the person asked for another name", to)
    if not _same_words(o.asked, message, typed, to):
        return Fit("the message is not in the person's own words", to, typed)
    return Fit("", _as_shown(to, box), typed)
