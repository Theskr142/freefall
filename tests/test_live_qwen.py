"""The provider reported by Live must also work as a provider spec."""

from types import SimpleNamespace

import pytest

from freefall.live import make_backend


@pytest.mark.parametrize(
    ("spec", "expected"),
    [
        ("qwen:fixture", "qwen:fixture"),
        ("dashscope:fixture", "qwen:fixture"),
        ("qwen-omni", "qwen:qwen3.8-omni-flash-realtime"),
        ("openai-realtime:fixture", "openai-realtime:fixture"),
    ],
)
def test_live_provider_name_can_start_the_same_backend(spec, expected):
    cfg = SimpleNamespace(api_key=lambda _: "fixture", base_url=lambda _: "https://live.invalid")
    backend = make_backend(spec, cfg)
    # live.state uses backend.name both when starting and when stopping.
    restarted = make_backend(backend.name, cfg)
    assert restarted.name == backend.name == expected
    assert type(restarted) is type(backend)
    assert restarted.model == backend.model
