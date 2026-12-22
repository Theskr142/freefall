"""On-device speech-to-text: catalog and install, offline."""

import ast
import asyncio
import hashlib
import os
import re
import subprocess
import sys
import tomllib
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Barrier, Event, current_thread
from types import SimpleNamespace

import httpx
import pytest

from freefall.audio import local_speech
from freefall.audio.stt import make_stt
from freefall.cli import main
from freefall.config import Config

SPEC = "whisper:small"


@pytest.fixture
def files(monkeypatch, tmp_path):
    data = {"a.onnx": b"a" * 5000, "vocab.txt": b"b" * 10}
    remote = {"a.onnx": "onnx/a.onnx", "vocab.txt": "vocab.txt"}
    files = {n: (remote[n], len(d), hashlib.sha256(d).hexdigest()) for n, d in data.items()}
    monkeypatch.setitem(
        local_speech.MODELS, SPEC, local_speech.LocalModel("tiny", "org/tiny", "abc123", files, "whisper", "int8")
    )
    monkeypatch.setattr(local_speech, "other_copies", lambda: [])
    monkeypatch.setenv("FREEFALL_MODELS_DIR", str(tmp_path / "models"))
    return data


def web(data, seen=None):
    def handler(request):
        name = request.url.path.rsplit("/", 1)[-1]
        if seen is not None:
            seen.append(str(request.url))
        return httpx.Response(200, content=data[name]) if name in data else httpx.Response(404)

    return httpx.Client(transport=httpx.MockTransport(handler))


def test_install_downloads_a_pinned_revision_and_reports_progress(files):
    seen, steps = [], []
    assert not local_speech.installed(SPEC)
    folder = local_speech.install(SPEC, steps.append, http=web(files, seen))
    assert local_speech.installed(SPEC) and (folder / "a.onnx").read_bytes() == files["a.onnx"]
    assert all(u.startswith("https://huggingface.co/org/tiny/resolve/abc123/") for u in seen)
    assert steps == sorted(steps) and steps[-1] == 1.0
    local_speech.remove(SPEC)
    assert not local_speech.installed(SPEC)


def test_overlapping_speech_installs_keep_each_download_intact(files):
    second_folder = None

    def progress(_):
        nonlocal second_folder
        if second_folder is None:
            # Pause the first write while the other installer completes.
            with web(files) as other_client:
                second_folder = local_speech.install(SPEC, http=other_client)

    with web(files) as client:
        folder = local_speech.install(SPEC, progress, http=client)

    assert folder == second_folder
    assert all((folder / name).read_bytes() == data for name, data in files.items())
    assert not list(folder.glob("*.part"))


def test_a_wrong_or_failed_download_never_looks_installed(files):
    with pytest.raises(local_speech.LocalSpeechError, match="not the expected"):
        local_speech.install(SPEC, http=web({**files, "a.onnx": b"x" * 5000}))
    with pytest.raises(local_speech.LocalSpeechError, match="Download failed"):
        local_speech.install(SPEC, http=web({"a.onnx": files["a.onnx"]}))
    assert not local_speech.installed(SPEC) and not list(local_speech.model_dir(SPEC).glob("*.part"))


def test_reinstall_keeps_verified_model_files_in_place(files, monkeypatch):
    folder = local_speech.install(SPEC, http=web(files))
    steps, seen = [], []
    original_open = Path.open

    def no_temp_writes(path, mode="r", *args, **kwargs):
        if path.parent == folder and "w" in mode:
            pytest.fail(f"unnecessary write to {path.name}")
        return original_open(path, mode, *args, **kwargs)

    monkeypatch.setattr(Path, "open", no_temp_writes)
    # On Windows an open reader can prevent replacing the encoder file.
    with (folder / "a.onnx").open("rb") as reader:
        assert local_speech.install(SPEC, steps.append, http=web({}, seen)) == folder
        assert reader.read() == files["a.onnx"]
    assert not seen and steps == sorted(steps) and steps[-1] == 1.0


def test_reinstall_repairs_only_the_damaged_file(files):
    folder = local_speech.install(SPEC, http=web(files))
    (folder / "vocab.txt").write_bytes(b"x" * len(files["vocab.txt"]))
    seen = []
    with (folder / "a.onnx").open("rb"):
        local_speech.install(SPEC, http=web(files, seen))
    assert [u.rsplit("/", 1)[-1] for u in seen] == ["vocab.txt"]
    assert (folder / "vocab.txt").read_bytes() == files["vocab.txt"]
    assert not list(folder.glob("*.part"))


def test_install_reuses_a_verified_copy(files, tmp_path):
    other = tmp_path / "other"
    (other / "tiny/onnx").mkdir(parents=True)
    (other / "tiny/onnx/a.onnx").write_bytes(files["a.onnx"])
    (other / "tiny/vocab.txt").write_bytes(b"z" * 10)  # right size, wrong content
    seen = []
    local_speech.install(SPEC, copies=[other], http=web(files, seen))
    assert local_speech.installed(SPEC) and [u.rsplit("/", 1)[-1] for u in seen] == ["vocab.txt"]


def test_speech_model_command(files, monkeypatch, capsys):
    monkeypatch.setattr(local_speech, "python_supported", lambda: True)
    monkeypatch.setattr(local_speech, "runtime_available", lambda: True)
    assert main(["speech-model", "status"]) == 0
    out = capsys.readouterr().out
    assert f"{SPEC} missing\n" in out and "needs-runtime" not in out
    monkeypatch.setattr(local_speech, "installed", lambda spec: True)
    monkeypatch.setattr(local_speech, "runtime_available", lambda: False)
    assert main(["speech-model", "status"]) == 0
    out = capsys.readouterr().out  # a model without the extra cannot run, so it is offered again
    assert out.startswith("needs-runtime\n") and f"{SPEC} missing\n" in out
    monkeypatch.setattr(local_speech, "python_supported", lambda: False)
    assert main(["speech-model", "status"]) == 0
    status = capsys.readouterr()
    assert status.out == "unavailable\n"
    assert status.err.startswith("On-device speech needs Python 3.12 or 3.13")
    assert main(["speech-model", "install", SPEC]) == 1
    assert capsys.readouterr().out == f"error {status.err}"
    if sys.platform == "win32":
        assert "virtual environment" in status.err
        assert "delete" not in status.err and "make app" not in status.err


@pytest.fixture
def speech_packages(monkeypatch):
    """Simulate complete package metadata independently of native loading."""
    monkeypatch.setattr(local_speech, "python_supported", lambda: True)
    monkeypatch.setattr(local_speech, "installed", lambda spec: spec == SPEC)
    package = SimpleNamespace(read_text=lambda name: "pip")
    metadata = SimpleNamespace(distribution=lambda name: package)
    calls = []
    monkeypatch.setattr(local_speech, "importlib", SimpleNamespace(metadata=metadata, import_module=calls.append))
    local_speech._runtime_imports.cache_clear()
    yield package, calls
    local_speech._runtime_imports.cache_clear()


@pytest.mark.parametrize(
    ("module", "error"),
    [("numpy", ImportError), ("onnx_asr", RuntimeError), ("onnxruntime", OSError)],
)
def test_unloadable_runtime_is_neither_ready_nor_a_fallback(speech_packages, module, error, capsys):
    _, calls = speech_packages

    def load(name):
        calls.append(name)
        if name == module:
            raise error("private native library path")

    local_speech.importlib.import_module = load
    assert main(["speech-model", "status"]) == 0
    out, err = capsys.readouterr()
    assert out.startswith("needs-runtime\n") and f"{SPEC} missing\n" in out
    assert "private native library path" not in out + err
    assert local_speech.installed(SPEC)
    assert local_speech.problem(SPEC) == local_speech.NO_RUNTIME
    assert local_speech.downloaded() is None
    assert calls.count(module) == 1


def test_runtime_imports_only_after_installation_and_only_once(speech_packages, capsys):
    package, calls = speech_packages
    package.read_text = lambda name: None
    assert not local_speech.runtime_available()
    assert calls == []
    package.read_text = lambda name: "pip"
    assert main(["speech-model", "status"]) == 0
    assert f"{SPEC} ready\n" in capsys.readouterr().out
    assert local_speech.downloaded() == SPEC
    assert local_speech.problem(SPEC) is None
    assert calls == ["numpy", "onnx_asr", "onnxruntime"]


@pytest.mark.parametrize("present", [False, True])
def test_fallback_keeps_the_loop_free_during_cold_imports(monkeypatch, speech_packages, present):
    from freefall.server import session

    _, calls = speech_packages
    monkeypatch.setattr(local_speech, "installed", lambda spec: present and spec == SPEC)

    async def fallback():
        loop = asyncio.get_running_loop()
        resumed = Event()

        def load(name):
            calls.append(name)
            if name == "numpy":
                loop.call_soon_threadsafe(resumed.set)
                assert resumed.wait(2), "the event loop is waiting on the import"

        local_speech.importlib.import_module = load
        return await session.Session.transcribe(SimpleNamespace(cfg=Config(stt="off")), b"")

    async def transcribe(pcm, rate):
        return "local transcript"

    def make(spec, cfg):
        if spec == "off":
            raise RuntimeError("configured speech failed")
        assert spec == SPEC
        return SimpleNamespace(transcribe=transcribe)

    monkeypatch.setattr(session, "make_stt", make)
    if present:
        assert asyncio.run(fallback()) == "local transcript"
        assert calls == ["numpy", "onnx_asr", "onnxruntime"]
    else:
        with pytest.raises(RuntimeError, match="configured speech failed"):
            asyncio.run(fallback())
        assert calls == []


@pytest.mark.parametrize("works", [False, True])
def test_serve_starts_before_the_speech_runtime_is_ready(monkeypatch, speech_packages, capsys, works):
    from freefall import cli, server

    started = Event()
    importing = Event()
    workers = []
    loaded = []

    def load(name):
        if name == "numpy":
            workers.append(current_thread())
            importing.set()
            assert started.wait(2), "speech import blocked server startup"
            if not works:
                raise OSError("private library path")

    async def serve(host, port, cfg, *, on_ready=None):
        # Fork-only, with #563: a real serve announces the port once it listens.
        if on_ready is not None:
            on_ready(port)
        started.set()

    local_speech.importlib.import_module = load
    monkeypatch.setattr(local_speech, "_run", lambda spec, pcm: loaded.append(spec))
    monkeypatch.setattr(cli, "_config_from_args", lambda args: Config(stt=SPEC, provider="fake:demo"))
    monkeypatch.setattr(cli, "serve_notes", lambda cfg: [])
    monkeypatch.setattr(server, "serve", serve)
    cli.cmd_serve(SimpleNamespace(host="localhost", port=0))
    assert importing.wait(2) and workers[0] is not current_thread()
    workers[0].join(2)
    assert not workers[0].is_alive()
    out = capsys.readouterr().out
    note = f"note: push to talk will not work yet. {local_speech.NO_RUNTIME}"
    assert out.count(note) == (0 if works else 1)
    assert "private library path" not in out
    assert loaded == ([SPEC] if works else [])


@pytest.mark.parametrize("works", [True, False])
def test_overlapping_runtime_checks_share_the_first_result(speech_packages, works):
    package, calls = speech_packages
    ready = Barrier(2)
    duplicate = Event()

    def distribution(name):
        if name == "numpy":  # Both callers have reached the last metadata check.
            ready.wait(timeout=5)
        return package

    def load(name):
        calls.append(name)
        if name == "numpy":
            if len(calls) > 1:
                duplicate.set()
            duplicate.wait(timeout=0.25)  # Keep the first import in flight during the other check.
            if not works:
                raise ImportError("broken runtime")

    local_speech.importlib.metadata.distribution = distribution
    local_speech.importlib.import_module = load
    with ThreadPoolExecutor(max_workers=2) as pool:
        checks = [pool.submit(local_speech.runtime_available) for _ in range(2)]
        assert [check.result(timeout=5) for check in checks] == [works, works]
    assert calls == (["numpy", "onnx_asr", "onnxruntime"] if works else ["numpy"])


@pytest.fixture
def no_extra(monkeypatch):
    """A brain without the local-stt extra. Any attempt to install Python
    packages at runtime fails the test: the extra ships with the brain."""
    monkeypatch.setattr(local_speech, "python_supported", lambda: True)
    monkeypatch.setattr(local_speech, "runtime_available", lambda: False)
    for module, name in (
        (subprocess, "run"),
        (subprocess, "Popen"),
        (subprocess, "call"),
        (subprocess, "check_call"),
        (subprocess, "check_output"),
        (os, "system"),
        (asyncio, "create_subprocess_exec"),
        (asyncio, "create_subprocess_shell"),
    ):
        monkeypatch.setattr(module, name, lambda *a, _n=name, **k: pytest.fail(f"{_n} ran {a[:1]!r} at runtime"))


def test_without_the_extra_install_says_so_and_installs_nothing(files, no_extra, monkeypatch, capsys):
    monkeypatch.setattr(local_speech, "install", lambda *a: pytest.fail("downloaded a model that cannot run"))
    assert main(["speech-model", "install", SPEC]) == 1
    out = capsys.readouterr().out
    assert out.startswith("error On-device speech is not part of this brain")
    if sys.platform == "win32":
        assert 'python -m pip install -e ".[local-stt]"' in out
        assert "Freefall.dmg" not in out and "make app" not in out
    else:
        assert "make app" in out


def test_missing_model_points_to_the_download_command(files, monkeypatch):
    monkeypatch.setattr(local_speech, "python_supported", lambda: True)
    monkeypatch.setattr(local_speech, "runtime_available", lambda: True)
    why = local_speech.problem(SPEC)
    assert why is not None
    assert f"freefall speech-model install {SPEC}" in why
    assert ("Settings > Voice" in why) == (sys.platform != "win32")


def test_nothing_installs_python_packages_at_runtime():
    for name in ("install_runtime", "runtime_pins", "_installer"):
        assert not hasattr(local_speech, name), name


# An installer in an argv list ("pip", "-m", "ensurepip", "uv") or a shell
# command line that starts with one. Hints such as "... needs pip install ..."
# in an error message are words in a sentence and do not match.
INSTALLER_ARG = {"pip", "pip3", "uv", "ensurepip", "get-pip.py"}
INSTALLER_SHELL = re.compile(r"^\s*(\S*/)?(pip3?|uv|python3?\s+-m\s+(pip|ensurepip))(\s|$)")


def installer_uses(source: str) -> list[str]:
    found = []
    for node in ast.walk(ast.parse(source)):
        if isinstance(node, ast.Import | ast.ImportFrom):
            names = [a.name for a in node.names] + [getattr(node, "module", None) or ""]
            found += [f"import {n}" for n in names if n.split(".")[0] in {"pip", "ensurepip"}]
        elif isinstance(node, ast.Constant) and isinstance(node.value, str):
            if node.value in INSTALLER_ARG or INSTALLER_SHELL.match(node.value):
                found.append(repr(node.value))
    return found


def test_the_guard_catches_an_installer_in_code_and_skips_hints():
    assert installer_uses('subprocess.run([sys.executable, "-m", "pip", "install", "x"])') == ["'pip'"]
    assert installer_uses('os.system("uv pip install x")') == ["'uv pip install x'"]
    assert installer_uses("import ensurepip") == ["import ensurepip"]
    assert installer_uses('raise RuntimeError("needs the extra: pip install x")') == []


def test_no_brain_code_runs_an_installer():
    # The brain ships its extras; no code path may install packages at
    # runtime, whatever it would call (subprocess, os.system, asyncio).
    src = Path(__file__).parents[1] / "src"
    hits = [
        f"{p.relative_to(src)}: {u}"
        for p in sorted(src.rglob("*.py"))
        for u in installer_uses(p.read_text(encoding="utf-8"))
    ]
    assert hits == []


def test_a_missing_extra_is_explained(files, no_extra, capsys):
    with pytest.raises(local_speech.LocalSpeechError, match="not part of this brain .the local-stt extra."):
        local_speech._run(SPEC, b"")
    assert main(["run", "--voice-file", "x.wav", "--stt", SPEC, "--provider", "fake:demo"]) == 2


def test_the_extra_stays_out_of_the_default_install():
    project = tomllib.loads((Path(__file__).parents[1] / "pyproject.toml").read_text(encoding="utf-8"))["project"]
    extra = {p.split("==")[0] for p in project["optional-dependencies"]["local-stt"]}
    assert {"onnx-asr", "onnxruntime", "numpy"} <= extra
    assert not extra & {p.split("==")[0] for p in project["dependencies"]}


def test_local_speech_needs_no_key():
    from freefall.cli import serve_notes

    cfg = Config(provider="fake:demo", decider="local", stt="parakeet:v3")
    assert serve_notes(cfg) == [] and cfg.stt == "parakeet:v3"


def test_the_catalog_is_pinned_and_each_spec_makes_a_recognizer():
    assert local_speech.MODELS["parakeet:v3"].revision == "676e7dfc730a954fba4463b3c03611ab513fa273"
    canary = local_speech.MODELS["canary:180m-flash"]
    assert canary.revision == "a5a8427ca53ed2a2f3e7ef61b7bb5fe9c77b50cb"
    assert canary.files["decoder-model.mix.onnx"][1:] == (
        85230868,
        "ee46ef52e0c998483814808e6fac5e7bb004e1356aadd478b237fb15798fc5bd",
    )
    assert canary.files["encoder-model.mix.onnx"][1:] == (
        497185209,
        "26bb3b5d51019dc52ab2896204e39544b1df38612c36a9f653db44380fa37bff",
    )
    for spec, m in local_speech.MODELS.items():
        assert len(m.revision) == 40 and all(len(sha) == 64 and size > 0 for _, size, sha in m.files.values())
        assert make_stt(spec, Config()).name == spec
    assert len({m.folder for m in local_speech.MODELS.values()}) == len(local_speech.MODELS)


def test_language_follows_the_user(monkeypatch):
    monkeypatch.setenv("FREEFALL_SPEECH_LANGUAGE", "fr-FR")
    assert local_speech.language(("en", "de", "es", "fr")) == "fr"


@pytest.mark.parametrize("status", [404, 410])
def test_missing_upstream_model_files_report_not_found_not_connection(files, status):
    # Public #2059: a 404/410 from Hugging Face means the pinned revision is
    # gone upstream, not that the user's connection dropped.
    client = httpx.Client(transport=httpx.MockTransport(lambda _: httpx.Response(status)))
    with pytest.raises(local_speech.LocalSpeechError, match="not found upstream") as exc_info:
        local_speech.install(SPEC, http=client)
    assert "Check your connection" not in str(exc_info.value)


def test_transient_http_error_still_suggests_checking_connection(files):
    client = httpx.Client(transport=httpx.MockTransport(lambda _: httpx.Response(503)))
    with pytest.raises(local_speech.LocalSpeechError, match="HTTP 503.*Check your connection"):
        local_speech.install(SPEC, http=client)
