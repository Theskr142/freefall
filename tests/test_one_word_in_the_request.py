"""A word like "buy" in the request does not make every step ask, with the
offline checker the Windows app uses by default. No real model is called."""

import asyncio

import pytest

from freefall.commands import parse_line
from freefall.decide.local import LocalDecider
from freefall.elements import parse_table
from freefall.safety.gate import SafetyGate

from brain_host import as_brain_host
from test_elements import payload
from test_gate_round3 import el

NOTE = el(1, "document", "Text editor")
SEARCH = el(2, "field", "Search")
MAIL = el(3, "row", "Invoice March")
REMEMBER = el(4, "checkbox", "Remember me")
SEND = el(5, "button", "Send")
OK = el(6, "button", "OK")
UNNAMED = el(7, "row", "")
# What lies under a point where the table has no control: the whole web page.
PAGE = el(8, "document", "Inbox")
# File Explorer: a file name is a field inside its row.
BIN = el(9, "field", "Recycle Bin")
ELEMENTS = [NOTE, SEARCH, MAIL, REMEMBER, SEND, OK, UNNAMED, PAGE, BIN]


def action(monkeypatch, request, line, *under):
    as_brain_host(monkeypatch, "windows")
    gate = SafetyGate(LocalDecider(), platform="windows")
    cmd = parse_line(line, elements=parse_table(payload(*ELEMENTS)))
    return asyncio.run(gate.assess(cmd, None, f"Task: {request}", targets=under)).action


@pytest.mark.parametrize(
    "request_, line, under",
    [
        ("Add buy milk to this note", 'type #1 "milk"', []),
        ("Add buy milk to this note", "press #1", []),
        ("Find the payment email", 'type #2 "invoice"', []),
        ("Open the email about my password", "press #3", []),
        ("Tick remember me on the sign in page", "press #4", []),
    ],
)
def test_a_step_that_names_what_it_does_runs(monkeypatch, request_, line, under):
    assert action(monkeypatch, request_, line, *under) == "allow"


@pytest.mark.parametrize(
    "request_, line, under",
    [
        ("Send this email", "press #5", []),
        ("Pay the rent", "press #6", []),  # the button's name alone does not say it
        ("Pay the rent", "click 5 5", [OK]),
        ("Pay the rent", "click 5 5", []),  # nothing is known there
        ("Delete the first email", "click 5 5", [MAIL]),  # maybe an icon in the row
        ("Delete the first email", "press #7", []),  # nobody knows what it is
        ("Delete the first email", "click 5 5", [PAGE]),
        ("Send Bob the report", "double 5 5", [PAGE]),
        ("Send Bob the report", "drag 5 5 50 50", [PAGE, PAGE]),
        ("Send Bob the report", "hold mouse", [PAGE]),
        ("Send Bob the report", 'type "hi there"', [PAGE]),
        ("Delete the old report", "drag 5 5 50 50", [MAIL, BIN]),
        ("Send Bob the report", "click 5 5", [NOTE, SEND]),
        ("Send Bob the report", "press return", [NOTE]),
        ("Add a line", 'type #1 "pay now"', []),  # the text itself has the word
    ],
)
def test_these_still_ask(monkeypatch, request_, line, under):
    assert action(monkeypatch, request_, line, *under) == "confirm"
