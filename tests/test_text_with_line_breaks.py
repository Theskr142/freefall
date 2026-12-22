"""Text with line breaks for a numbered field. The Windows and Linux clients
put it straight into the field and press no key, so it does not ask as a
Return would. No real model is called."""

import asyncio

import pytest

from freefall.commands import parse_line
from freefall.decide.fake import FakeDecider
from freefall.elements import parse_table
from freefall.safety.gate import SafetyGate

from brain_host import as_brain_host
from test_elements import payload
from test_gate_round3 import el, run

NOTE = el(3, "field", "Text editor", 2, 50, w=60)
MULTILINE = "multiline text presses Return"
UNKNOWN = "the focused element is unknown"


def verdict(monkeypatch, line, platform, risk=0):
    as_brain_host(monkeypatch, platform)
    cmd = parse_line(line, elements=parse_table(payload(NOTE)))
    return asyncio.run(SafetyGate(FakeDecider({"risk": risk}), platform=platform).check(cmd))


@pytest.mark.parametrize("platform", ["windows", "linux"])
def test_a_list_in_a_numbered_field_runs(monkeypatch, platform):
    line = 'type #3 "milk\\neggs"'
    ran, asked = run(monkeypatch, [NOTE], [line + '\ndone "wrote the list"\n'], platform=platform)
    assert asked == [] and line in ran
    assert verdict(monkeypatch, 'type #3 "Name\\tAda Lovelace"', platform).action == "allow"


@pytest.mark.parametrize(
    "line, platform, reason",
    [
        ('type "milk\\neggs"', "windows", MULTILINE),
        ('type "milk\\neggs"', "linux", MULTILINE),
        ('type "Name\\tAda Lovelace"', "windows", UNKNOWN),
        # The Mac app may fall back to pressing keys.
        ('type #3 "milk\\neggs"', "macos", MULTILINE),
        ('type #3 "Name\\tAda Lovelace"', "macos", UNKNOWN),
    ],
)
def test_text_that_is_typed_with_keys_still_asks(monkeypatch, line, platform, reason):
    v = verdict(monkeypatch, line, platform)
    assert (v.action, v.reason) == ("confirm", reason)


@pytest.mark.parametrize("platform", ["windows", "linux"])
def test_the_other_rules_still_read_the_text(monkeypatch, platform):
    assert verdict(monkeypatch, 'type #3 "hi\\nsudo rm -rf /"', platform).action == "deny"
    assert verdict(monkeypatch, 'type #3 "hi\\nfreefall run x"', platform).action == "confirm"
    assert verdict(monkeypatch, 'type #3 "milk\\neggs"', platform, risk=4).action == "confirm"
