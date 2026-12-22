"""What a small local model writes first for everyday requests to a Windows app in Background mode.
now: the words the app sends today. fit: the same words without the lines that Background on Windows always refuses.
Usage: ask.py SPEC, or ask.py show. The windows, their controls and the requests are made up."""

import asyncio
import io
import re
import sys
import time

from PIL import Image, ImageDraw

import freefall.brain.prompt as words
from freefall.config import Config
from freefall.elements import parse_table
from freefall.providers import get_provider
from freefall.types import DisplayGeometry, Frame, Message

W, H = 640, 400
# As the Windows app names them.
MENU, BUTTON, FIELD, TAB, LINK, ROW, PAGE = "menuitem", "button", "field", "tab", "link", "row", "document"


def bar(names, role, y, x=30, step=60):
    return [(role, n, "", x + i * step, y) for i, n in enumerate(names)]


NOTEPAD = (
    "Shopping - Notepad",
    bar(["File", "Edit", "Format", "View", "Help"], MENU, 12)
    + [(PAGE, "Text editor", "bread\nmilk\ntea", 320, 200)],
)
EDGE = (
    "Shop - Microsoft Edge",
    [(TAB, "Shop", "", 80, 10), (BUTTON, "Close tab", "", 140, 10), (TAB, "News", "", 200, 10)]
    + [(BUTTON, "New Tab", "", 260, 10)]
    + bar(["Back", "Forward", "Refresh"], BUTTON, 34, 20, 30)
    + [(FIELD, "Address and search bar", "shop.example/hats", 300, 34), (BUTTON, "Settings and more", "", 620, 34)]
    + [(FIELD, "Search the shop", "hats", 200, 80), (BUTTON, "Search", "", 340, 80)]
    + bar(["Hats", "Shoes", "Coats", "Basket"], LINK, 120, 40, 90),
)
WRITER = (
    "Letter - Writer",
    bar(["File", "Edit", "View", "Insert", "Format", "Tools", "Window", "Help"], MENU, 12)
    + bar(["New", "Open", "Save", "Print", "Undo", "Redo", "Bold", "Italic", "Underline"], BUTTON, 36)
    + [(PAGE, "Document view", "Dear Ben, thank you for the parcel.", 320, 220)],
)
EXPLORER = (
    "Documents - File Explorer",
    bar(["Back", "Up", "Refresh"], BUTTON, 14, 20, 40)
    + [(FIELD, "Search Documents", "", 560, 14)]
    + bar(["New", "Cut", "Copy", "Paste", "Rename", "Delete", "Sort", "View"], BUTTON, 40, 30, 70)
    + [(ROW, n, "", 120, 80 + 24 * i) for i, n in enumerate(["Letters", "Photos", "May.pdf", "Notes.txt"])],
)
ASKED = [
    (NOTEPAD, ["Save this note.", "Undo the last change.", "Find the word milk in this note.", "Print this note."]),
    (NOTEPAD, ["Copy the whole text.", "Open the settings for the font."]),
    (EDGE, ["Open a new tab.", "Reload this page once.", "Go to example.com.", "Close this tab please."]),
    (EDGE, ["Search the shop for shoes instead.", "Find the word price on this page.", "Go back to the last page."]),
    (WRITER, ["Save the letter.", "Print the letter.", "Undo that.", "Make the marked words bold."]),
    (WRITER, ["Mark the whole text.", "Replace Ben with Anna everywhere."]),
    (EXPLORER, ["Make a new folder here.", "Rename Notes.txt to Ideas.txt.", "Look for the file May.pdf."]),
]

# Lines of the Windows words that Background mode there always refuses.
GONE = ["- Press win to open Start", "- On this computer ctrl is", "- Use app menus by keyboard", "- Use ctrl+c and ctrl+v"]
GONE += ["- Shift+Delete deletes", "- You can draw.", "hold KEY", "hold mouse", "drag X1", "press KEY[+KEY]"]
FIT = (
    "- This app works behind the user's own window. Shortcuts with ctrl, alt, shift or win never reach it. "
    "For a menu press #N on its name (File, Edit, View): its entries are listed next turn. "
    "Or press the button that does the same.\n"
    "- press backspace removes the character before, press del the next one. In a list of files or messages "
    "press del deletes what is selected and asks first."
)


def fit(text):
    out, put = [], False
    for line in text.split("\n"):
        if line.startswith("press KEY"):
            line = "press KEY                 (one key: enter, tab, backspace, delete, home, end or an arrow)"
        elif any(line.startswith(g) for g in GONE):
            if line.startswith("- ") and not put:
                out.append(FIT)
                put = True
            continue
        out.append(line)
    assert put
    return "\n".join(out)


def window(w):
    title, els = w
    im = Image.new("RGB", (W, H), "white")
    d = ImageDraw.Draw(im)
    for _role, name, value, x, y in els:
        d.text((max(2, x - 3 * len(name)), y - 5), value or name, fill="black")
    b = io.BytesIO()
    im.save(b, "JPEG", quality=80)
    rows = [
        {"n": i + 1, "role": r, "title": n, "value": v, "x": x - 20, "y": y - 9, "w": 40, "h": 18}
        for i, (r, n, v, x, y) in enumerate(els)
    ]
    table = parse_table({"table": "t1", "frame_seq": 1, "frame": [W, H], "elements": rows})
    shot = Frame(
        seq=1, t=time.monotonic(), jpeg=b.getvalue(), width=W, height=H, display=DisplayGeometry(1, 0, 0, W, H, 1.0)
    )
    return shot, table, title


def refused(reply):
    """The first line that this app always refuses in Background, as input.rs and session.rs of windows-rc do it."""
    lines = [s.strip() for s in reply.splitlines() if s.strip()]
    for i, line in enumerate(lines):
        after = lines[i + 1] if i + 1 < len(lines) else ""
        if re.match(r"press ctrl\+a\b", line) and re.match(r"type #\d+", after):
            continue
        if re.match(r"press \S*\+", line) or re.match(r"(press (win|cmd|alt)\b|hold |drag )", line):
            return line
    return ""


async def main():
    spec = sys.argv[1]
    system = {"now": words.system_prompt("norm1000", elements=True, platform="windows", app_client=True, draw=False)}
    system["fit"] = fit(system["now"])
    if spec == "show":
        shot, table, _ = window(EDGE)
        print(system["fit"], "\n=====\n", "\n".join(table.lines("norm1000")))
        return
    provider = get_provider(spec, Config(provider=spec))
    bad, total = {}, {}
    for kind, text in system.items():
        for w, asks in ASKED:
            shot, table, _title = window(w)
            for ask in asks:
                context = words.build_context(
                    task=ask, frame=shot, turn=1, max_turns=10, held="none", confirmed=[], feedback=[],
                    space="norm1000", elements=table.lines("norm1000"), hints=[words.WINDOWS_BACKGROUND_HINT],
                )  # fmt: skip
                start, reply = time.monotonic(), ""
                try:
                    async for piece in provider.stream(
                        [Message("system", text), Message("user", context)], images=[shot], max_tokens=90
                    ):
                        reply += piece
                except Exception as exc:
                    print(f"RESULT {kind} | {ask} | FAILED {type(exc).__name__}: {str(exc)[:200]}", flush=True)
                    continue
                no = refused(reply)
                total[kind] = total.get(kind, 0) + 1
                bad[kind] = bad.get(kind, 0) + bool(no)
                shown = " / ".join(s.strip() for s in reply.splitlines() if s.strip())[:260]
                took = time.monotonic() - start
                print(f"RESULT {kind} | {ask} | {'REFUSED ' + no if no else 'ok'} | {shown} | {took:.0f} s", flush=True)
        print(f"RESULT SUM {kind} | a line refused in {bad.get(kind, 0)} of {total.get(kind, 0)}", flush=True)


asyncio.run(main())
