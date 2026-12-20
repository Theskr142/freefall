"""The model picker must show models from the configured server, even offline."""

import httpx
import pytest

from freefall import catalog
from freefall.config import Config


@pytest.mark.parametrize("vendor", ["openrouter", "vercel"])
def test_model_lists_follow_the_configured_endpoint(tmp_path, monkeypatch, vendor):
    cfg = Config(data_dir=str(tmp_path))
    key = f"FREEFALL_{vendor.upper()}_BASE_URL"
    first = "https://gateway.invalid/team-a/v1"
    second = "https://gateway.invalid/team-b/v1"
    requests = []

    def models(request):
        requests.append(str(request.url))
        return httpx.Response(200, json={"data": [{"id": f"model-{len(requests)}"}]})

    transport = httpx.MockTransport(models)
    for base, expected, source in [
        (first, "model-1", "network"),
        (second, "model-2", "network"),
        (first + "/", "model-1", "cache"),
    ]:
        monkeypatch.setenv(key, base)
        result = catalog.load(vendor, cfg, transport=transport)
        assert [m.id for m in result.models] == [expected]
        assert result.source == source
    assert requests == [first + "/models", second + "/models"]
    for path in (tmp_path / "catalog").iterdir():
        assert "gateway.invalid" not in path.name + path.read_text()


@pytest.mark.parametrize("vendor", ["openrouter", "vercel"])
def test_offline_fallback_never_uses_another_servers_catalog(tmp_path, monkeypatch, vendor):
    key = f"FREEFALL_{vendor.upper()}_BASE_URL"
    monkeypatch.delenv(key, raising=False)
    cfg = Config(data_dir=str(tmp_path))
    cfg.base_urls[vendor] = "https://first.invalid/v1"
    online = httpx.MockTransport(lambda _: httpx.Response(200, json={"data": [{"id": "first-model"}]}))
    offline = httpx.MockTransport(lambda _: httpx.Response(503))
    catalog.load(vendor, cfg, transport=online)

    monkeypatch.setenv(key, "https://second.invalid/v1")
    with pytest.raises(catalog.CatalogError, match="no cached copy"):
        catalog.load(vendor, cfg, transport=offline, refresh=True)

    monkeypatch.delenv(key)
    stale = catalog.load(vendor, cfg, transport=offline, refresh=True)
    assert stale.source.startswith("stale cache") and stale.models[0].id == "first-model"


def test_legacy_cache_with_unknown_origin_is_left_alone(tmp_path, monkeypatch):
    monkeypatch.setenv("FREEFALL_OPENROUTER_BASE_URL", "https://new.invalid/v1")
    cfg = Config(data_dir=str(tmp_path))
    old = tmp_path / "catalog" / "openrouter.json"
    old.parent.mkdir()
    old.write_text('{"fetched_at": 123, "models": []}')
    offline = httpx.MockTransport(lambda _: httpx.Response(503))
    with pytest.raises(catalog.CatalogError, match="no cached copy"):
        catalog.load("openrouter", cfg, now=lambda: 124, transport=offline)
    assert old.is_file()
