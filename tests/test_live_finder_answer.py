"""Only a click in the finder's answer is the place of a control. A
scroll or a move says that the model does not see it. Offline."""

import asyncio

import pytest

from freefall.config import Config
from freefall.live.resolve import ProviderGrounder
from freefall.providers.fake import FakeProvider
from freefall.types import Frame


def locate(reply, provider=None):
    finder = ProviderGrounder("fake", Config())
    finder.provider = provider or FakeProvider(script=[reply])
    return asyncio.run(finder.locate("Search", Frame(b"", 160, 100, 0.0)))


@pytest.mark.parametrize(
    "reply",
    [
        "scroll 80 50 0 30",
        "move 80 50",
        "inspect 10 15 30 20",
        "drag 10 10 80 50",
        "scroll 80 50 0 30\nclick 35 20",
        "click 35 20\nscroll 80 50 0 30",
        "click 35 20\nclick 80 50",
        'say "not found"',
        "It is not on this picture.",
    ],
)
def test_an_answer_that_is_not_one_click_is_no_place(reply):
    assert locate(reply) is None


@pytest.mark.parametrize(
    "reply",
    [
        "click 35 20",
        # For a file or an icon. What is done there comes from Live's own line.
        "double 35 20",
        "click 35 20 right",
        "click 35 20 left x3",
        "```\nclick 35 20\n```",
        "```text\nclick 35 20\n```",
        "The search box is at the top left.\nclick 35 20",
        "click 35 20\nThat is the search box.",
        "click 35 20\nclick 35 20",
        # What the adapter of the default model writes: its text, and a click
        # with the typing for a text field.
        'say "I click the search box"\nclick 35 20',
        'click 35 20\ntype "x"',
    ],
)
def test_one_click_counts_also_with_text_around_it(reply):
    assert locate(reply) == (35, 20)


def test_the_same_holds_on_a_grid():
    def on_grid(reply):
        provider = FakeProvider(script=[reply])
        provider.coordinate_space = "norm1000"
        return locate(reply, provider)

    assert on_grid("click 500 500") == (80, 50)
    assert on_grid("scroll 500 500 0 300") is None
