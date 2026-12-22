import asyncio, os, re, sys, time
os.environ["OPENAI_API_KEY"] = "test-key"
import freefall, freefall.server.session as sess
from websockets.asyncio.server import serve
from freefall.config import Config
from freefall.server import Hub
LOG = open(sys.argv[2], "a", encoding="utf-8", buffering=1)
T0 = time.monotonic()
def log(*a): print(f"{time.monotonic()-T0:6.1f}", *a, file=LOG)
def texts(m):
    c = m.content
    return c if isinstance(c, str) else "\n".join(p if isinstance(p, str) else str(getattr(p, "text", "") or "") for p in c)
NOW = [""]
def arrive(): open("C:/n/arrive", "w").close()
def buttons(els, top):
    """The Remove buttons from top to bottom, or the Close buttons of the tabs from left to right."""
    if top == "Remove": return sorted((e for e in els if e[1] == "button" and e[2] == "Remove"), key=lambda e: e[4])
    tabs = [e for e in els if "tab" in e[1] and e[2].startswith("Page ")]
    y = tabs[0][4] if tabs else 20
    row = sorted((e for e in els if e[1] == "button" and re.match(r"Close( tab)?$", e[2]) and abs(e[4] - y) < 25), key=lambda e: e[3])
    return row if len(row) <= len(tabs) or not tabs else row[:len(tabs)]  # the last one closes the window
class Planner:
    name = "openai:gpt-6-luna"; timing = None
    def __init__(s): s.turn = {}
    async def stream(s, messages, *a, **k):
        c = texts(messages[-1]); task = re.search(r"Task: (.*)", c); task = task.group(1) if task else ""
        t = s.turn[task] = s.turn.get(task, 0) + 1
        NOW[0] = task
        els = [(int(n), r, ti or "", int(x), int(y)) for n, r, ti, x, y in re.findall(r'^#(\d+) (\w+)(?: "([^"]*)")?.*? @(-?\d+),(-?\d+)', c, re.M)]
        b = buttons(els, "Close" if "tabs" in task else "Remove"); out = 'done "Done."\n'
        press = lambda e: f"click {e[3]} {e[4]}\n" if "by position" in task else f"press #{e[0]}\n"
        if t == 1: log("    LIST", [e[1:] for e in els if e[2] and e[1] != "menuitem"][:40])
        if len(b) < 2: log("    NOT LISTED", els[:80]); out = 'done "Not listed."\n'
        elif "in one go" in task and t == 1: out = press(b[0]) + press(b[1])
        elif "one at a time" in task and t <= 2: out = press(b[0])
        elif "new entry" in task and t == 1: out = press(b[0])
        log(f"[{task}] turn {t} controls {len(els)}")
        for l in c.splitlines():
            if l.startswith(("Feedback", "Confirmed", "- ")): log("   ", l[:300])
        if "new entry while thinking" in task and t == 1: arrive()
        await asyncio.sleep(1.5)
        log("    writes", repr(out))
        for l in out.splitlines(True): yield l
sess.get_provider = lambda *a, **k: Planner()
import freefall.server.dispatch as disp
async def ask(self, cmd, verdict):
    log("    ASKS", cmd.raw, "|", verdict.reason)
    if "new entry while asked" in NOW[0]: arrive(); await asyncio.sleep(3)
    return True
disp.WireGate.ask = ask
async def main():
    hub = Hub(Config(provider="openai:gpt-6-luna", decider="local", stt="fake:search", data_dir=sys.argv[1]))
    async with serve(hub.websocket, "127.0.0.1", int(sys.argv[3]), max_size=8 << 20, origins=[None]):
        log("up", freefall.__file__); await asyncio.sleep(5000)
asyncio.run(main())
