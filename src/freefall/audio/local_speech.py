"""Speech-to-text on this computer: a small catalog of open models, run by
ONNX Runtime on the CPU through onnx-asr.

Specs: `parakeet:v3`, `canary:180m-flash`, `whisper:small`, `whisper:turbo`.
A model is fetched once with `freefall speech-model install <spec>`, pinned to
one revision and checked against the hashes below. After that nothing leaves
the machine to transcribe.

Needs the `local-stt` extra (onnx-asr, onnxruntime, numpy). Freefall.dmg's
brain ships with it (hashed in scripts/brain-lock.txt) and install.sh adds it
on Python 3.12 or 3.13. Nothing installs Python packages at runtime: only
the model files are downloaded, each checked against its SHA-256.
"""

from __future__ import annotations

import asyncio
import hashlib
import importlib.metadata
import os
import shutil
import stat
import sys
import tempfile
import threading
import time
from dataclasses import dataclass
from functools import cache
from pathlib import Path
from typing import Callable, Iterable

import httpx

RATE = 16_000
THREADS = 4  # more is slower for Parakeet on the machines measured
CHUNK = 1 << 20


if sys.platform == "win32":
    _INSTALL = 'From the Freefall source folder, run python -m pip install -e ".[local-stt]"'
    _PYTHON_FIX = f"Create and activate a new virtual environment with a supported Python version. {_INSTALL}"
    _RUNTIME_FIX = f"Activate the virtual environment you use for Freefall. {_INSTALL}"
else:
    _PYTHON_FIX = "Install Python 3.13, delete the .venv folder in the Freefall folder, then run: make app"
    _RUNTIME_FIX = (
        "Freefall.dmg includes it; for a source install with Python 3.12 or 3.13, run in the Freefall folder: make app"
    )

UNSUPPORTED = (
    "On-device speech needs Python 3.12 or 3.13; Freefall runs on "
    f"{sys.version_info[0]}.{sys.version_info[1]} here. {_PYTHON_FIX}"
)
NO_RUNTIME = f"On-device speech is not part of this brain (the local-stt extra). {_RUNTIME_FIX}"


class LocalSpeechError(RuntimeError):
    """The local model cannot run. The message is for the user.

    `detail`: the whole reason, for brain.log, when the message is the short
    line push to talk shows (the app's overlay fits 40 characters)."""

    def __init__(self, message: str, detail: str | None = None):
        super().__init__(message)
        self.detail = detail or message


class EngineCannotStart(LocalSpeechError):
    """The model is downloaded, but its engine does not load. Saying it again
    does not help, unlike a transcription that failed."""


@dataclass(frozen=True)
class LocalModel:
    folder: str
    repo: str
    revision: str
    files: dict[str, tuple[str, int, str]]  # saved name: (name in the repo, bytes, sha256)
    kind: str  # onnx-asr's model type
    variant: str  # the file name suffix onnx-asr looks for
    languages: tuple[str, ...] = ()  # must be told the language, one of these; () detects it


MODELS = {
    "parakeet:v3": LocalModel(
        "parakeet-tdt-0.6b-v3-int8",
        "istupakov/parakeet-tdt-0.6b-v3-onnx",
        "676e7dfc730a954fba4463b3c03611ab513fa273",
        {
            "config.json": ("config.json", 131, "7bca5613d27a6afbd685bc7fed04a216e75370c5e62db1d14dbd97bbdc8b29cd"),
            "vocab.txt": ("vocab.txt", 93939, "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d"),
            "decoder_joint-model.int8.onnx": (
                "decoder_joint-model.int8.onnx",
                18202004,
                "eea7483ee3d1a30375daedc8ed83e3960c91b098812127a0d99d1c8977667a70",
            ),
            "encoder-model.int8.onnx": (
                "encoder-model.int8.onnx",
                652183999,
                "6139d2fa7e1b086097b277c7149725edbab89cc7c7ae64b23c741be4055aff09",
            ),
        },
        "nemo-conformer-tdt",
        "int8",
    ),
    # The int8 encoder invents text on CPUs without VNNI (Intel Macs), so this
    # pairs the full-precision encoder with the int8 decoder.
    "canary:180m-flash": LocalModel(
        "canary-180m-flash-mix",
        "istupakov/canary-180m-flash-onnx",
        "a5a8427ca53ed2a2f3e7ef61b7bb5fe9c77b50cb",
        {
            "config.json": ("config.json", 193, "9aaa81c1b2c812b338e9ad4fbe008ce5e8f0dea54adcf7730b5409af0e494734"),
            "vocab.txt": ("vocab.txt", 53555, "2dae6fc7815f9640645e0c765522b278ee0cef49b482d91f6913e334628d3e77"),
            "decoder-model.mix.onnx": (
                "decoder-model.int8.onnx",
                85230868,
                "ee46ef52e0c998483814808e6fac5e7bb004e1356aadd478b237fb15798fc5bd",
            ),
            "encoder-model.mix.onnx": (
                "encoder-model.onnx",
                497185209,
                "26bb3b5d51019dc52ab2896204e39544b1df38612c36a9f653db44380fa37bff",
            ),
        },
        "nemo-conformer-aed",
        "mix",
        ("en", "de", "es", "fr"),
    ),
    "whisper:small": LocalModel(
        "whisper-small-quantized",
        "onnx-community/whisper-small",
        "36050c46d777d46dc4b5f43f6d90574fc38f8732",
        {
            "config.json": ("config.json", 2227, "457854d452f17661e197d74aee12b8e74fb75ba30ebfaa7426d0d61ea1e08a18"),
            "vocab.json": ("vocab.json", 1036584, "50d6a919f0a0601d56a04eb583c780d18553aa388254ba3158eb6a00f13e2c1a"),
            "added_tokens.json": (
                "added_tokens.json",
                34604,
                "9715fd2243b6f06a5858b5e32950d2853f73dd5bc201aafcf76f5082a2d8acd1",
            ),
            "encoder_model_quantized.onnx": (
                "onnx/encoder_model_quantized.onnx",
                92326160,
                "a43a83f3c5361cd591cfa7c36f14b43cf7cb22f47a415cc14a8d557be800fa92",
            ),
            "decoder_model_merged_quantized.onnx": (
                "onnx/decoder_model_merged_quantized.onnx",
                156750845,
                "ec07c3cbb64172c39791e26ee870a65ac22b458c36722bfe2776b3dbf741e0c9",
            ),
        },
        "whisper",
        "quantized",
    ),
    "whisper:turbo": LocalModel(
        "whisper-large-v3-turbo-quantized",
        "onnx-community/whisper-large-v3-turbo",
        "360ebcde2559d60bb474678be3c1de9ef347d01a",
        {
            "config.json": ("config.json", 1332, "35cd83669f75bc2867f3b3a4461850392d5e308cd6ea951c3700539883c28df1"),
            "vocab.json": ("vocab.json", 1036558, "e2aa043ef015641d363d8288e7c241c85e36a5c761fb303598e0710233344387"),
            "added_tokens.json": (
                "added_tokens.json",
                34648,
                "3c51f66c4c21f9e126970078f11ae77a78c74aee8df606ee9daba86e467108e0",
            ),
            "encoder_model_quantized.onnx": (
                "onnx/encoder_model_quantized.onnx",
                644822195,
                "d2f853dc3254fdc0079f55dd4433ea716ac98ec5574d3b475f288f2a77cebba9",
            ),
            "decoder_model_merged_quantized.onnx": (
                "onnx/decoder_model_merged_quantized.onnx",
                439936716,
                "61481bd3be3a445d5a4b9070e8f8b2c6cc4fbbbbdc9f0e7ed048a132b8b84e0d",
            ),
        },
        "whisper",
        "quantized",
    ),
}
DEFAULT = "parakeet:v3"


def is_local(spec: str) -> bool:
    return spec in MODELS


def models_root() -> Path:
    root = os.environ.get("FREEFALL_MODELS_DIR")
    if root:
        return Path(root).expanduser()
    if sys.platform == "darwin":
        return Path.home() / "Library/Application Support/Freefall/models"
    return Path.home() / ".freefall/models"


def model_dir(spec: str) -> Path:
    return models_root() / MODELS[spec].folder


def other_copies() -> list[Path]:
    """Model folders of another app that may hold the same files (Handy)."""
    return [Path.home() / "Library/Application Support/com.pais.handy/models"] if sys.platform == "darwin" else []


def python_supported() -> bool:
    """The versions the extra's pins have wheels for (pyproject.toml)."""
    return (3, 12) <= sys.version_info[:2] < (3, 14)


_runtime_lock = threading.Lock()


@cache
def _runtime_imports() -> Exception | None:
    """The import error, or None. Checked once per brain, without loading a
    model or retrying broken native imports on every utterance."""
    try:
        for module in ("numpy", "onnx_asr", "onnxruntime"):
            importlib.import_module(module)
    except Exception as exc:
        # Native extensions can fail to load even after a complete install.
        return exc.with_traceback(None)
    return None


def _packages_installed() -> bool:
    # pip and uv write INSTALLER last. Avoid importing a partial installation.
    try:
        return all(
            importlib.metadata.distribution(d).read_text("INSTALLER") for d in ("onnx-asr", "onnxruntime", "numpy")
        )
    except importlib.metadata.PackageNotFoundError:
        return False


def runtime_available() -> bool:
    """Whether the local speech packages are installed and can load."""
    if not python_supported() or not _packages_installed():
        return False
    # Concurrent cache misses can both run the imports. Keep this lock
    # separate because _run already holds the model lock here.
    with _runtime_lock:
        return _runtime_imports() is None


def problem(spec: str) -> str | None:
    """Why this model cannot run now and what to do about it, or None."""
    if not python_supported():
        return UNSUPPORTED
    if not runtime_available():
        # Installed, but Windows cannot load it: installing it again does not help.
        if _packages_installed() and (exc := _runtime_imports()) is not None and _DLL_FAILURE in str(exc):
            return str(cannot_start(spec, exc))
        return NO_RUNTIME
    if not installed(spec):
        action = "In a terminal, run:" if sys.platform == "win32" else "Download it in Settings > Voice, or run:"
        return f"The speech model {spec} is not downloaded. {action} freefall speech-model install {spec}"
    return None


def downloaded(exclude: str = "") -> str | None:
    """A speech model on this computer that can run now, other than `exclude`:
    push to talk's fallback when the configured speech-to-text cannot work."""
    for spec in MODELS:
        if spec != exclude and installed(spec) and problem(spec) is None:
            return spec
    return None


def installed(spec: str) -> bool:
    """Sizes only: the hashes were checked when the files were written."""
    folder = model_dir(spec)
    for name, (_, size, _) in MODELS[spec].files.items():
        # A concurrent removal can race separate checks for type and size.
        try:
            info = (folder / name).stat()
        except OSError:
            return False
        if not stat.S_ISREG(info.st_mode) or info.st_size != size:
            return False
    return True


def _verified_file(path: Path, size: int, sha: str) -> bool:
    """A previous install may already have the right file, even after a cancellation."""
    try:
        if not path.is_file() or path.stat().st_size != size:
            return False
        with path.open("rb") as f:
            return hashlib.file_digest(f, "sha256").hexdigest() == sha
    except OSError as exc:
        raise LocalSpeechError(f"Cannot read the speech model: {exc.strerror or exc}") from exc


def install(
    spec: str,
    progress: Callable[[float], None] = lambda _: None,
    *,
    copies: Iterable[Path] | None = None,
    http: httpx.Client | None = None,
) -> Path:
    """Copy or download the model. A file appears under its name only after
    its hash matched, so a stopped download never looks installed."""
    model = MODELS[spec]
    folder = model_dir(spec)
    try:
        folder.mkdir(parents=True, exist_ok=True)
    except OSError as exc:
        raise LocalSpeechError(f"Cannot create the speech model folder: {exc.strerror or exc}") from exc
    total = sum(size for _, size, _ in model.files.values())
    done = 0
    client = http or httpx.Client(follow_redirects=True, timeout=httpx.Timeout(30.0))
    try:
        for name, (remote, size, sha) in model.files.items():
            target = folder / name

            # The helper runs within this iteration with these file values.
            def save(chunks: Iterable[bytes], target=target, size=size, sha=sha, done=done) -> bool:
                digest, got = hashlib.sha256(), 0
                fd, temp_path = tempfile.mkstemp(prefix=f"{target.name}.", suffix=".part", dir=folder)
                part = Path(temp_path)
                try:
                    with os.fdopen(fd, "wb") as f:
                        for chunk in chunks:
                            got += len(chunk)
                            if got > size:
                                return False
                            f.write(chunk)
                            digest.update(chunk)
                            progress(min(1.0, (done + got) / total))
                    if digest.hexdigest() != sha:
                        return False
                    part.replace(target)
                    return True
                finally:
                    part.unlink(missing_ok=True)

            def read(path: Path) -> Iterable[bytes]:
                with path.open("rb") as f:
                    while chunk := f.read(CHUNK):
                        yield chunk

            # Do not copy a verified file onto itself. It may be open in a
            # running recognizer and a second copy can need hundreds of MB.
            if _verified_file(target, size, sha):
                done += size
                progress(done / total)
                continue

            sources = (d / model.folder / remote for d in (other_copies() if copies is None else copies))
            try:
                ok = any(p.is_file() and p.stat().st_size == size and save(read(p)) for p in sources)
                if not ok:
                    with client.stream(
                        "GET", f"https://huggingface.co/{model.repo}/resolve/{model.revision}/{remote}"
                    ) as resp:
                        resp.raise_for_status()
                        ok = save(resp.iter_bytes(CHUNK))
            except httpx.HTTPStatusError as exc:
                if exc.response.status_code in (404, 410):
                    raise LocalSpeechError(
                        f"Download failed (HTTP {exc.response.status_code}): model files were not found upstream. "
                        "Update Freefall or choose another speech model."
                    ) from exc
                raise LocalSpeechError(
                    f"Download failed (HTTP {exc.response.status_code}). Check your connection and try again."
                ) from exc
            except httpx.HTTPError as exc:
                raise LocalSpeechError(
                    f"Download failed ({type(exc).__name__}). Check your connection and try again."
                ) from exc
            if not ok:
                raise LocalSpeechError(f"The downloaded file {name} is not the expected one. Try again.")
            done += size
    except OSError as exc:
        raise LocalSpeechError(f"Cannot save the speech model: {exc.strerror or exc}") from exc
    finally:
        if http is None:
            client.close()
    return folder


def remove(spec: str) -> None:
    folder = model_dir(spec)
    try:
        shutil.rmtree(folder)
    except OSError as exc:
        if isinstance(exc, FileNotFoundError) and not folder.exists():
            return
        raise LocalSpeechError(f"Cannot remove the speech model: {exc.strerror or exc}") from exc


def _preferred_languages() -> Iterable[str]:
    yield os.environ.get("FREEFALL_SPEECH_LANGUAGE", "")
    if sys.platform == "darwin":
        try:
            from Foundation import NSLocale

            yield from NSLocale.preferredLanguages()
        except ImportError:
            pass
    yield os.environ.get("LANG", "")
    if sys.platform == "win32":
        from .._win32 import preferred_ui_languages

        yield from preferred_ui_languages()


def language(supported: tuple[str, ...]) -> str:
    """The user's first preferred language the model knows, else its first."""
    for tag in _preferred_languages():
        code = tag.replace("_", "-").split("-")[0].lower()
        if code in supported:
            return code
    return supported[0]


class Model:
    def __init__(self, spec: str):
        import numpy as np
        import onnx_asr
        import onnxruntime as ort

        m = MODELS[spec]
        opts = ort.SessionOptions()
        opts.intra_op_num_threads = min(THREADS, os.cpu_count() or 1)
        opts.log_severity_level = 3
        self.np, self.spec = np, spec
        self.options = {"language": language(m.languages)} if m.languages else {}
        self.asr = onnx_asr.load_model(
            m.kind, str(model_dir(spec)), quantization=m.variant, sess_options=opts, providers=["CPUExecutionProvider"]
        )

    def _waveform(self, pcm: bytes, rate: int):
        np = self.np
        samples = np.frombuffer(pcm, np.int16, count=len(pcm) // 2)
        if rate == 24_000:
            # For the app's 24 kHz audio, sample at 0, 1.5, 3, 4.5 and so on.
            # Each triple gives its first sample and the midpoint of the next
            # two. A trailing pair gives one sample and a lone sample gives none.
            wave = np.empty(len(samples) * 2 // 3, dtype=np.float32)
            wave[::2] = samples[:-1:3]
            # Widen before adding so loud pairs cannot overflow int16.
            np.add(samples[1:-1:3], samples[2::3], out=wave[1::2], dtype=np.float32)
            wave[1::2] *= 0.5
            wave *= 1 / 32768
            return wave
        if rate > RATE and rate % RATE == 0:
            # Integer steps land exactly on input samples. Keep only full steps.
            step = int(rate // RATE)
            samples = samples[: len(samples) // step * step : step]
            rate = RATE
        wave = np.multiply(samples, 1 / 32768, dtype=np.float32)
        if rate != RATE and len(wave):
            at = np.arange(int(len(wave) * RATE / rate)) * rate / RATE
            wave = np.interp(at, np.arange(len(wave)), wave).astype(np.float32)
        return wave

    def transcribe(self, pcm: bytes, rate: int, language_hint: str = "") -> str:
        wave = self._waveform(pcm, rate)
        if len(wave) < RATE // 10:
            return ""
        # The loaded model is shared. Override its default only for this utterance.
        options = {"language": language_hint} if language_hint in MODELS[self.spec].languages else self.options
        return str(self.asr.recognize(wave, sample_rate=RATE, **options)).strip()


_model: Model | None = None
_lock = threading.Lock()  # one load, and one utterance at a time


_DLL_FAILURE = "DLL load failed"  # Python's words when Windows cannot load an extension module


def cannot_start(spec: str, exc: Exception) -> EngineCannotStart:
    """A downloaded model whose engine does not load, with the reason.

    The packages and files can be in place while ONNX Runtime still fails to
    load. Its own message is the only clue, so it is kept; the exception type
    alone reads like a failed request."""
    lines = str(exc).strip().splitlines()
    # NumPy puts the loader's line below a page of general advice.
    line = next((line for line in lines if _DLL_FAILURE in line), lines[0] if lines else "")
    message = f"The speech model {spec} could not start: {line.strip()[:300].rstrip('. ') or type(exc).__name__}."
    if _DLL_FAILURE in line:
        # ONNX Runtime's Windows wheels need the Microsoft C++ runtime. A
        # security policy can block the file too, and Windows says so in its
        # own language. The failed import is remembered until a restart.
        message += (
            " If Windows did not block the file, install the latest Microsoft Visual C++ Redistributable (x64), "
            "then start Freefall again."
        )
    return EngineCannotStart(message)


def _run(spec: str, pcm: bytes | None, rate: int = RATE, language_hint: str = "") -> str:
    global _model
    with _lock:
        if _model is None or _model.spec != spec:
            if why := problem(spec):
                raise LocalSpeechError(why)
            _model = None  # free the other one first
            try:
                _model = Model(spec)
            except Exception as exc:
                raise cannot_start(spec, exc) from exc
        return _model.transcribe(pcm, rate, language_hint) if pcm is not None else ""


def preload(spec: str, *, on_problem: Callable[[str], None] | None = None) -> None:
    """Load the model in the background, so the first request does not wait."""

    def load() -> None:
        why = problem(spec)
        if why is None:
            try:
                _run(spec, None)
            except LocalSpeechError as exc:
                why = str(exc)  # a note, not a thread traceback; push to talk tries the load again
        if why and on_problem is not None:
            on_problem(why)

    threading.Thread(target=load, name="speech-model", daemon=True).start()


class LocalTranscription:
    def __init__(self, spec: str, language_hint: str = ""):
        self.name = spec
        self.language_hint = language_hint
        self.last_ms = 0.0

    async def warm(self) -> None:
        """Load the model now (seconds), so the first request does not wait.
        Raises LocalSpeechError when it cannot run."""
        await asyncio.to_thread(_run, self.name, None)

    async def transcribe(self, pcm: bytes, rate: int) -> str:
        t0 = time.perf_counter()
        text = await asyncio.to_thread(_run, self.name, pcm, rate, self.language_hint)
        self.last_ms = (time.perf_counter() - t0) * 1000
        return text
