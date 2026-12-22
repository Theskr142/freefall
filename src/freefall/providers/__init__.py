"""Provider registry: "vendor:model" -> Provider instance (lazy imports)."""

from __future__ import annotations

import importlib
import inspect
from difflib import get_close_matches
from typing import Any

from ..config import Config, ConfigError, split_spec
from .base import Frame, Message, Provider, ProviderError, StreamTiming, ToolSpec

__all__ = [
    "get_provider",
    "provider_spec_error",
    "VENDORS",
    "Provider",
    "Message",
    "Frame",
    "ToolSpec",
    "StreamTiming",
    "ProviderError",
]

# vendor alias -> module name inside freefall.providers
VENDORS: dict[str, str] = {
    "openai": "openai_responses",
    "openai-responses": "openai_responses",
    "openai-realtime": "openai_realtime",
    "realtime": "openai_realtime",
    "anthropic": "anthropic",
    "claude": "anthropic",
    "gemini": "gemini",
    "google": "gemini",
    "gemini-live": "gemini_live",
    "gemini-computer-use": "gemini_computer_use",
    "openrouter": "openrouter",
    "deepseek": "deepseek",
    "vercel": "vercel",
    "openai-compatible": "openai_compatible",
    "ollama": "openai_compatible",
    "lmstudio": "openai_compatible",
    "vllm": "openai_compatible",
    "chatgpt": "chatgpt",
    "codex": "chatgpt",
    "fake": "fake",
}


def instantiate(module: Any, suffix: str, rest: str, config: Config, **extra: Any) -> Any:
    """Call module.create(rest, config) or fall back to a `*<suffix>` class."""
    create = getattr(module, "create", None)
    if callable(create):
        return create(rest, config, **extra) if extra else create(rest, config)
    for _, cls in inspect.getmembers(module, inspect.isclass):
        if cls.__module__ == module.__name__ and cls.__name__.endswith(suffix):
            params = inspect.signature(cls).parameters
            kwargs: dict[str, Any] = {}
            if "model" in params:
                kwargs["model"] = rest
            if "config" in params:
                kwargs["config"] = config
            kwargs.update({k: v for k, v in extra.items() if k in params})
            return cls(**kwargs)
    raise ValueError(f"{module.__name__} has no create() or *{suffix} class")


def unknown_vendor(vendor: str) -> str | None:
    """What to tell the user about a model provider that does not exist: the
    closest name that does ("olama" -> ollama) and the whole list. None for a
    known one."""
    if vendor in VENDORS:
        return None
    names = [name for name in VENDORS if name != "fake"]
    close = get_close_matches(vendor, names, 1)
    hint = f"Did you mean {close[0]}? " if close else ""
    return (
        f"Unknown model provider {vendor!r}. {hint}Write the model as provider:model, with one of: {', '.join(names)}."
    )


def provider_spec_error(spec: str, before: str = "") -> str | None:
    """Check the configured name without loading a provider or making a request.

    What to tell the user about a `provider:model` that no request can use: a
    provider that does not exist, or one without its model. `before` goes in
    front of the spec in the advice."""
    vendor, model = split_spec(spec)
    if (why := unknown_vendor(vendor)) is not None:
        return why
    if model or vendor in ("fake", "chatgpt", "codex"):  # chatgpt: = Codex's default model
        return None
    return f"The provider {vendor} needs a model too. Write {before}{vendor}:MODEL."


def get_provider(spec: str, config: Config | None = None, platform: str | None = None) -> Provider:
    config = config or Config()
    if error := provider_spec_error(spec):
        raise ConfigError(error)
    vendor, model = split_spec(spec)
    mod_name = VENDORS[vendor]
    try:
        module = importlib.import_module(f"{__name__}.{mod_name}")
    except ModuleNotFoundError as exc:
        raise ConfigError(f"provider {vendor!r} is not available in this build ({exc.name})") from exc
    extra = {"vendor": vendor} if mod_name == "openai_compatible" else {}
    if mod_name == "gemini_computer_use" and platform is not None:
        extra["platform"] = platform
    return instantiate(module, "Provider", model, config, **extra)
