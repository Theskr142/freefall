"""A finder's reply cut at the token limit is no place to click: `click 640
300` cut to `click 640 3` is a valid line the model never meant. Offline."""

import asyncio

import pytest

from freefall.config import Config
from freefall.live.resolve import ProviderGrounder
from freefall.providers.fake import FakeProvider
from freefall.types import Frame


class CutProvider(FakeProvider):
    """Reports, like a real adapter, that the reply stopped at the limit."""

    async def stream(self, messages, **kw):
        async for piece in super().stream(messages, **kw):
            yield piece
        self.timing.truncated = True


@pytest.mark.parametrize(
    "provider, reply, place",
    [
        (CutProvider, "click 640 3", None),
        (CutProvider, "click 640 300\nclick 640 3", (640, 300)),  # the finished line counts
        (CutProvider, "", None),
        (FakeProvider, "click 640 300", (640, 300)),  # a whole reply needs no line end
    ],
)
def test_a_line_cut_at_the_token_limit_is_no_place(provider, reply, place):
    finder = ProviderGrounder("fake", Config())
    finder.provider = provider(script=[reply])
    assert asyncio.run(finder.locate("Save", Frame(b"", 1280, 800, 0.0))) == place
