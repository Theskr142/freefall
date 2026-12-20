"""Pure-Pillow image helpers: downscale, JPEG encode and change gating."""

from __future__ import annotations

import io
from collections.abc import Iterator
from contextlib import contextmanager

from PIL import Image, ImageChops, ImageStat

THUMB = (96, 60)
# Average strong changes over at least this many screenshot pixels. At the
# default threshold it takes the equivalent of 386 black-to-white pixels.
MIN_DETAIL_AREA = 256 * 256


def fit_size(width: int, height: int, max_edge: int) -> tuple[int, int]:
    """Size with the long edge capped at max_edge, aspect kept, never upscaled."""
    long_edge = max(width, height)
    if long_edge <= max_edge:
        return width, height
    s = max_edge / long_edge
    return max(1, round(width * s)), max(1, round(height * s))


def downscale(img: Image.Image, max_edge: int) -> Image.Image:
    size = fit_size(img.width, img.height, max_edge)
    if size == img.size:
        return img
    return img.resize(size, Image.Resampling.BILINEAR)


def encode_jpeg(img: Image.Image, quality: int = 70) -> bytes:
    if img.mode != "RGB":
        img = img.convert("RGB")
    buf = io.BytesIO()
    img.save(buf, format="JPEG", quality=quality, optimize=False)
    return buf.getvalue()


def thumbnail(img: Image.Image) -> Image.Image:
    return img.convert("L").resize(THUMB, Image.Resampling.BILINEAR)


def diff_score(a: Image.Image | None, b: Image.Image) -> float:
    """Mean absolute difference of two gray thumbnails, 0..255. None -> 255."""
    if a is None:
        return 255.0
    delta = ImageChops.difference(a, b)
    if delta.getbbox(alpha_only=False) is None:
        return 0.0
    return float(ImageStat.Stat(delta).mean[0])


def _detail_changed(a: Image.Image, b: Image.Image, pixels: int, threshold: float) -> bool:
    """Catch a control that gets lost in the whole-screen average."""
    # Let a pointer leaving one spot cancel its arrival at another. Only this
    # extra check ignores luma shifts of six or less, as in the Mac frame gate.
    lighter = ImageChops.subtract(b, a).histogram()
    darker = ImageChops.subtract(a, b).histogram()
    net = sum(v * (lighter[v] - darker[v]) for v in range(7, 256))
    samples = sum(lighter[7:]) + sum(darker[7:])
    floor = b.width * b.height * MIN_DETAIL_AREA / pixels
    return abs(net) >= threshold * max(samples, floor)


class ChangeGate:
    """Keep a frame when it differs enough from the last kept frame, or when
    `heartbeat_s` has passed so the model never works from a stale view.

    Either mean can trigger a change. The reported score remains the
    whole-screen mean so existing frame measurements stay comparable.
    """

    def __init__(self, threshold: float = 1.5, heartbeat_s: float = 2.0):
        self.threshold = threshold
        self.heartbeat_s = heartbeat_s
        self.last_thumb: Image.Image | None = None
        self.last_kept_t: float | None = None

    def check(self, img: Image.Image, t: float) -> tuple[bool, bool, float]:
        """Return (keep, changed, score) and immediately accept a kept frame."""
        with self.candidate(img, t) as decision:
            return decision

    @contextmanager
    def candidate(self, img: Image.Image, t: float) -> Iterator[tuple[bool, bool, float]]:
        """Advance the reference image only if the caller finishes storing it."""
        th = thumbnail(img)
        score = diff_score(self.last_thumb, th)
        changed = score >= self.threshold
        # Skip the detail check if even all differences together fall short.
        pixels = img.width * img.height
        if not changed and self.last_thumb is not None and score * pixels >= self.threshold * MIN_DETAIL_AREA:
            changed = _detail_changed(self.last_thumb, th, pixels, self.threshold)
        heartbeat = self.last_kept_t is None or (t - self.last_kept_t) >= self.heartbeat_s
        keep = changed or heartbeat
        yield keep, changed, score
        if keep:
            self.last_thumb = th
            self.last_kept_t = t
