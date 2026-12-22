"""A window that does not fit a local model's default context: is the first request refused and the smaller second one
taken? Usage: second_try.py SPEC SECONDS CASE, as in short100 or long150. The brain and the made-up Windows app are the checkout's own (tests/), the
model server is a real one on this computer. Nothing is clicked."""

import asyncio
import base64
import json
import re
import sys
import time
from io import BytesIO
from pathlib import Path

import pytest
from PIL import Image

sys.path.insert(0, str(Path.cwd() / "tests"))
import test_little_room as room  # noqa: E402

from freefall.providers import _http  # noqa: E402

SPEC, SECONDS, CASE = sys.argv[1], float(sys.argv[2]), sys.argv[3]
LONG = [f"{name}: what changed this week in this part of the city" for name in room.NAMES]
asked = []


async def sent(request):
    body = json.loads(request.content)
    last = body["messages"][-1]
    if request.url.path == "/api/chat":  # Ollama's own form: one message
        text, image = last["content"], last["images"][0]
    else:
        text = next(p["text"] for p in last["content"] if p["type"] == "text")
        image = last["content"][0]["image_url"]["url"].split(",", 1)[1]
    with Image.open(BytesIO(base64.b64decode(image))) as im:
        size = f"{im.width}x{im.height}"
    asked.append(
        dict(path=request.url.path, controls=len(re.findall(r"^#\d+ (?:button|link|row) ", text, re.M)), picture=size,
             characters=len(body["messages"][0]["content"]) + len(text), at=time.monotonic())
    )  # fmt: skip


async def answered(response):
    asked[-1].update(status=response.status_code, seconds=round(time.monotonic() - asked[-1]["at"], 1))


def watched(client, base_url=""):
    c = client(base_url)
    if sent not in c.event_hooks["request"]:
        c.event_hooks = {"request": [sent], "response": [answered]}
    return c


async def one(names, count):
    asked.clear()
    room.NAMES = names
    lines, read = [], "still working"
    try:
        async with room.windows_app(SPEC.partition(":")[2], count) as (ws, _):
            await room.send(ws, "input.text.append", text="press the Search button please")
            async with asyncio.timeout(SECONDS):
                while True:
                    event = json.loads(await ws.recv())
                    kind, d = event["type"], event["data"]
                    if kind == "error":
                        read = d["message"]
                        break
                    if kind == "computer.commands":  # the model answered; that is all this asks
                        lines, read = [c["line"] for c in d["cmds"]], None
                        break
                    if kind == "task.updated" and d.get("state") == "done":
                        read = "done"
                        break
    except TimeoutError:
        pass
    print(json.dumps(dict(controls=count, title_characters=len(names[0]), lines=lines, read=read)))
    for i, a in enumerate(asked, 1):
        waited = round(time.monotonic() - a.pop("at"), 1)
        print(f"  request {i}:", json.dumps(a if "status" in a else {**a, "status": f"no refusal in {waited} s"}))
    sys.stdout.flush()


async def main():
    await one(LONG if CASE.startswith("long") else room.NAMES, int(re.sub(r"\D", "", CASE)))


with pytest.MonkeyPatch.context() as patch:
    room.as_brain_host(patch, "windows")
    client = _http.client
    patch.setattr(_http, "client", lambda base_url="": watched(client, base_url))
    asyncio.run(main())
