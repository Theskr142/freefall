"""doctor must not say "All good" when the selected local provider cannot serve a model (#113)."""

import httpx
import pytest

from freefall import cli
from freefall.capture import displays
from freefall.cli import doctor_fixes, main
from freefall.config import Config, ConfigError
from freefall.types import DisplayGeometry

ALL_OK = [
    ("Screen Recording", "ok", ""),
    ("Input Monitoring", "ok", ""),
    ("Post events", "ok", ""),
    ("Accessibility", "ok", ""),
    ("Microphone", "ok", ""),
]
PORTS = {"ollama": 11434, "lmstudio": 1234, "vllm": 8000}
MODELS = {"object": "list", "data": [{"id": "m"}]}


def _clear_keys(monkeypatch):
    for name in (
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "CLAUDE_API_KEY",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
        "OPENROUTER_API_KEY",
        "TYPESAFE_API_KEY",
    ):
        monkeypatch.delenv(name, raising=False)


def _doctor(monkeypatch, capsys, tmp_path, provider: str, handler) -> str:
    """Run `freefall doctor` end to end with the OS checks stubbed and the local servers mocked."""
    _clear_keys(monkeypatch)
    # Voice is set up (its default needs this key), so only the planner is checked.
    monkeypatch.setenv("OPENAI_API_KEY", "x")
    monkeypatch.chdir(tmp_path)
    toml = tmp_path / "freefall.toml"
    toml.write_text(f'provider = "{provider}"\ndecider = "local"\n')
    real = cli._local_servers
    monkeypatch.setattr(cli, "_local_servers", lambda cfg: real(cfg, transport=httpx.MockTransport(handler)))
    monkeypatch.setattr(cli, "_perm_checks", lambda: ALL_OK)
    # A headless runner should not add a display failure to the provider report.
    monkeypatch.setattr(displays, "list_displays", lambda: [DisplayGeometry(1, 0, 0, 1920, 1080, 1)])
    monkeypatch.setattr(displays, "cursor_position", lambda: (100, 100))
    monkeypatch.setattr(cli, "app_selection", lambda: (None, None))
    monkeypatch.setattr(cli, "_port_open", lambda host, port: True)
    monkeypatch.setattr(cli, "pointer_check", lambda cfg: ("ok", None))
    monkeypatch.setattr(cli, "chatgpt_plan_check", lambda cfg: ("not used", None))
    monkeypatch.setattr(cli, "agent_accounts_check", lambda: [])  # no real CLI runs
    assert main(["doctor", "--config", str(toml)]) == 0
    return capsys.readouterr().out


def _only(vendor: str, response):
    """A handler where only `vendor`'s port gives `response`; the others answer with a model list."""

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.port != PORTS[vendor]:
            return httpx.Response(200, json=MODELS)
        if isinstance(response, Exception):
            raise response
        return response

    return handler


BROKEN = {
    "refused": httpx.ConnectError("connection refused"),
    "http 503": httpx.Response(503, text="Service Unavailable"),
    "no models": httpx.Response(200, json={"object": "list", "data": []}),
    "null models": httpx.Response(200, json={"object": "list", "data": None}),
    "not json": httpx.Response(200, text="<html>not a model server</html>"),
}


@pytest.mark.parametrize("vendor", sorted(PORTS))
@pytest.mark.parametrize("case", sorted(BROKEN))
def test_doctor_flags_selected_local_provider_that_cannot_serve(monkeypatch, capsys, tmp_path, vendor, case):
    out = _doctor(monkeypatch, capsys, tmp_path, f"{vendor}:fixture", _only(vendor, BROKEN[case]))
    assert "All good" not in out
    assert "To fix (1):" in out
    assert f"The configured model {vendor}:fixture" in out


@pytest.mark.parametrize("vendor", sorted(PORTS))
def test_doctor_all_good_when_selected_local_provider_lists_models(monkeypatch, capsys, tmp_path, vendor):
    out = _doctor(monkeypatch, capsys, tmp_path, f"{vendor}:fixture", lambda request: httpx.Response(200, json=MODELS))
    assert "All good" in out


@pytest.mark.parametrize(
    "spec, reason",
    [
        ("ollama:", "needs a model"),
        ("lmstudio", "needs a model"),
        ("vllm:   ", "needs a model"),
        ("openai:", "needs a model"),
        ("olama:fixture", "Unknown model provider"),
    ],
)
def test_doctor_reports_invalid_specs_even_when_servers_are_up(monkeypatch, capsys, tmp_path, spec, reason):
    from freefall import providers

    def no_provider(*args, **kwargs):
        pytest.fail("checking a provider spec should not start a provider")

    monkeypatch.setattr(providers, "instantiate", no_provider)
    with pytest.raises(ConfigError, match=reason) as error:
        providers.get_provider(spec)
    out = _doctor(monkeypatch, capsys, tmp_path, spec, lambda request: httpx.Response(200, json=MODELS))
    out = " ".join(out.split())  # Doctor wraps long messages to the terminal width.
    assert "All good" not in out and "To fix (1):" in out
    assert " ".join(str(error.value).split()) in out
    assert "invalid provider setting" in out
    assert "olama key" not in out


@pytest.mark.parametrize("spec", ["fake:", "chatgpt:", "codex:", "ollama:qwen:7b"])
def test_doctor_keeps_allowed_default_models_and_model_tags(monkeypatch, capsys, tmp_path, spec):
    models = {"object": "list", "data": [{"id": "qwen:7b"}]}
    out = _doctor(monkeypatch, capsys, tmp_path, spec, lambda request: httpx.Response(200, json=models))
    assert "All good" in out


def test_invalid_spec_keeps_unrelated_permission_advice():
    fixes = doctor_fixes([("Microphone", "DENIED", "")], set(), set(), Config(provider="ollama:"))
    assert any("Microphone" in fix for fix in fixes)
    assert any("needs a model" in fix for fix in fixes)
    assert not any("OPENROUTER_API_KEY" in fix for fix in fixes)


def test_invalid_terminal_spec_keeps_the_apps_missing_key_advice():
    fixes = doctor_fixes(ALL_OK, set(), set(), Config(provider="ollama:"), app=("Anthropic", False))
    assert len(fixes) == 2
    assert "needs a model" in fixes[0]
    assert "ANTHROPIC_API_KEY" in fixes[1]


def test_doctor_fix_names_the_server_and_another_local_one(monkeypatch):
    _clear_keys(monkeypatch)
    fixes = doctor_fixes(ALL_OK, set(), {"lmstudio"}, Config(provider="ollama:llama3", decider="local"))
    assert len(fixes) == 1
    assert "Ollama" in fixes[0] and "ollama serve" in fixes[0] and "--provider lmstudio:" in fixes[0]


def test_doctor_flags_selected_local_server_even_with_another_local_up_and_a_key(monkeypatch):
    # Another local server lists models and a cloud key is set: neither runs the selected model.
    _clear_keys(monkeypatch)
    monkeypatch.setenv("OPENROUTER_API_KEY", "x")
    fixes = doctor_fixes(ALL_OK, {"openrouter"}, {"ollama", "vllm"}, Config(provider="lmstudio:qwen", decider="local"))
    assert len(fixes) == 1 and "LM Studio" in fixes[0] and "--provider ollama:" in fixes[0]


def test_doctor_fix_for_unreachable_local_provider_with_a_key_for_another(monkeypatch):
    _clear_keys(monkeypatch)
    monkeypatch.setenv("OPENROUTER_API_KEY", "x")
    fixes = doctor_fixes(ALL_OK, {"openrouter"}, set(), Config(provider="vllm:qwen", decider="local"))
    assert len(fixes) == 1 and "vLLM" in fixes[0] and "--provider openrouter:" in fixes[0]


def test_local_servers_with_no_models_are_not_up():
    local = [
        ("ollama", "reachable at http://127.0.0.1:11434/v1 (0 models)"),
        ("lmstudio", "reachable at http://127.0.0.1:1234/v1 (2 models)"),
        ("vllm", "not running (http://127.0.0.1:8000/v1)"),
    ]
    assert cli._local_up(local) == {"lmstudio"}
