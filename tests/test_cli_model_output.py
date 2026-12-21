"""Redirected model reports on a Windows code page and on UTF-8 streams."""

import io
import json
from contextlib import redirect_stderr, redirect_stdout
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest
from PIL import Image

from freefall import catalog, cli
from freefall.capture import backends, displays
from freefall.config import Config


@pytest.fixture(autouse=True)
def offline_config(monkeypatch):
    monkeypatch.setattr(cli, "_config_from_args", lambda args: Config())


def run(args, encoding, *, stderr=False):
    buf = io.BytesIO()
    with io.TextIOWrapper(buf, encoding=encoding, write_through=True) as stream:
        with (redirect_stderr if stderr else redirect_stdout)(stream):
            code = cli.main(args)
        return code, buf.getvalue().decode(encoding)


@pytest.mark.parametrize("encoding, text", [("cp1252", r"café-\u6a21\u578b"), ("utf-8", "café-模型")])
def test_models_prints_every_row_and_keeps_json_intact(monkeypatch, encoding, text):
    models = [catalog.Model(name, name, True, True) for name in ("café-模型", "last")]
    cat = catalog.Catalog("openrouter", models, 0, "cache")
    monkeypatch.setattr(catalog, "load", lambda *a, **kw: cat)
    args = ["models", "--provider", cat.vendor]
    code, out = run(args, encoding)
    assert code == 0 and f"openrouter:{text}" in out and "openrouter:last" in out
    code, out = run([*args, "--json"], encoding)
    assert code == 0 and json.loads(out) == catalog.to_json(cat, models)


def test_models_reports_catalog_errors_on_redirected_stderr(monkeypatch):
    def fail(*args, **kwargs):
        raise catalog.CatalogError("模型 unavailable")

    monkeypatch.setattr(catalog, "load", fail)
    code, err = run(["models", "--provider", "vercel"], "cp1252", stderr=True)
    assert code == 1 and r"\u6a21\u578b unavailable" in err


@pytest.mark.parametrize("encoding, text", [("cp1252", r"\u6a21\u578b"), ("utf-8", "模型")])
def test_bench_finishes_all_provider_pings(monkeypatch, encoding, text):
    fake = SimpleNamespace(name="fake", grab=lambda *_: Image.new("RGB", (8, 8)))
    monkeypatch.setattr(displays, "pick_display", lambda *_: None)
    monkeypatch.setattr(backends, "make_backend", lambda *_: fake)
    ping = AsyncMock(return_value=(True, "ok 模型"))
    monkeypatch.setattr(cli, "_ping", ping)
    args = ["bench", "capture", "-n", "1", "--provider", "ollama:模型", "--provider-n", "2"]
    code, out = run(args, encoding)
    assert code == 0 and out.count(f"ollama:{text}: ok {text}") == 2
    assert [call.args[0] for call in ping.await_args_list] == ["ollama:模型"] * 2
