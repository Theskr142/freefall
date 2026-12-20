"""Every number in the timing table has a space before it, however wide it is.

Cells were padded to seven columns with nothing between them. A clock of
1,000,000 ms or more (16 min 40 s) fills all seven, so it ran into the cell
before it, or into the command when it was the first: `9999991000000` reads as
one number, and the reader cannot tell the dispatch time from the app time.
Each cell is now a space and six columns. Under 1,000,000 ms the table is as
wide as before and the numbers sit under their headings as before.
"""

from __future__ import annotations

import pytest

from freefall.brain import timing_table
from freefall.clock import ActionTiming

LONG = "type " + "a very long label for the field " * 3  # cut to the 34-column command
KEYS = ["observation", "transport", "inference", "line", "dispatch", "app_response", "feedback", "total"]
LABEL_ENDS = 5 + 2 + 34  # the "#" column, its gap and the command column


def record(obs, net, inf, line, disp, app, fb, command=LONG):
    """A timing whose clocks are these milliseconds."""
    t = [0.0]
    for ms in (obs, net, inf, line, disp, app, fb):
        t.append(t[-1] + ms / 1000)
    frame, request, headers, start, done, dispatched, app_t, feedback = t
    return ActionTiming(3, 12, command, frame, request, headers, start, done, dispatched, app_t, feedback)


def shown(t):
    c = t.clocks()
    return [f"{c[k]:.0f}" for k in KEYS]


def row(t):
    return timing_table([t]).splitlines()[2]


def read_back(line):
    """The last eight words of a row, which is what a reader splitting it on
    spaces takes for the eight numbers."""
    return line.split()[-8:]


OVERFLOW = {
    "app reaches 1,000,000 ms right after a 6-digit dispatch": (12, 35, 900, 40, 999_999, 1_000_000, 5),
    "obs past 1,000,000 ms right after a full command, net too": (1_200_000, 1_000_000, 900, 40, 3, 60, 5),
    "an 8-digit inference between 6-digit neighbours": (999_000, 999_999, 12_345_678, 40, 3, 999_999, 5),
}
UNDER = {
    "every clock under 1,000,000 ms, 6-digit neighbours": (999_000, 12, 850, 40, 3, 999_999, 5),
    "small clocks": (120, 35, 900, 40, 3, 60, 5),
}


@pytest.mark.parametrize("values", OVERFLOW.values(), ids=list(OVERFLOW))
def test_a_wide_clock_does_not_run_into_its_neighbour(values):
    t = record(*values)
    line = row(t)
    assert read_back(line) == shown(t), line
    assert line[LABEL_ENDS] == " ", line  # the first number is off the command


@pytest.mark.parametrize("values", UNDER.values(), ids=list(UNDER))
def test_under_1_000_000_ms_every_number_reads_back(values):
    t = record(*values)
    assert read_back(row(t)) == shown(t)


@pytest.mark.parametrize("values", UNDER.values(), ids=list(UNDER))
def test_under_1_000_000_ms_the_row_is_as_wide_as_the_header(values):
    head, rule, line = timing_table([record(*values)]).splitlines()
    assert len(line) == len(head) == len(rule)


def test_under_1_000_000_ms_each_number_ends_under_its_heading():
    head, _, line = timing_table([record(999_000, 12, 850, 40, 3, 999_999, 5)]).splitlines()
    for i in range(8):
        end = LABEL_ENDS + 7 * (i + 1)
        assert head[end - 7] == line[end - 7] == " "
        assert head[end - 1] != " " and line[end - 1] != " ", (head, line)


def test_the_header_is_unchanged():
    head = timing_table([]).splitlines()[0]
    assert head == "    #  " + "command".ljust(34) + "    obs    net    inf   line   disp    app     fb  total"


def test_a_missing_clock_is_still_a_dash_in_its_column():
    t = ActionTiming(1, 1, "click 10 10", 0.0, 0.1, 0.2, 0.3, 0.4, 0.5, None, 0.7)
    head, _, line = timing_table([t]).splitlines()
    assert len(line) == len(head)
    assert read_back(line)[5] == "-"
