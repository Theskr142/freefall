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
FOOD = ("Milk", "Bread", "Cheese", "Butter", "Rice", "Eggs")
def rows(els, tabs):
    """What the list shows now: (name, its button), in order."""
    if tabs:
        names = sorted((e for e in els if e[1] == "tab" and e[2].startswith("Page ")), key=lambda e: e[3])
        shut = sorted((e for e in els if e[1] == "button" and re.match(r"Close( tab)?$", e[2]) and names and abs(e[4] - names[0][4]) < 25 and e[3] < 900), key=lambda e: e[3])
        return [(n[2].split()[1], c) for n, c in zip(names, shut)]
    names = [e for e in els if e[1] == "text" and e[2] in FOOD]
    got = [(n[2], min((e for e in els if e[1] == "button" and e[2] == "Remove" and abs(e[4] - n[4]) < 15), default=None, key=lambda e: abs(e[4] - n[4]))) for n in sorted(names, key=lambda e: e[4])]
    return [g for g in got if g[1]]
class Planner:
    """Knows which entries have to go and presses for those still there, like a model that looks at each picture."""
    name = "openai:gpt-6-luna"; timing = None
    def __init__(s): s.turn = {}; s.want = {}
    async def stream(s, messages, *a, **k):
        c = texts(messages[-1]); task = re.search(r"Task: (.*)", c); task = task.group(1) if task else ""
        t = s.turn[task] = s.turn.get(task, 0) + 1
        NOW[0] = task
        els = [(int(n), r, ti or "", int(x), int(y)) for n, r, ti, x, y in re.findall(r'^#(\d+) (\w+)(?: "([^"]*)")?.*? @(-?\d+),(-?\d+)', c, re.M)]
        now = rows(els, "tabs" in task)
        log("    LIST", now or [e[1:] for e in els if e[2]][:30], [e[2] for e in els if e[1] == "tab"])
        first = False
        if not now and task not in s.want: out = "wait 1000\n" if t <= 5 else 'done "Not listed."\n'
        else:
            if task not in s.want: s.want[task] = ["Milk"] if "new entry" in task else [n for n, _ in now[:2]]; first = True
            left = [e for n, e in now if n in s.want[task]]
            out = "".join(f"press #{e[0]}\n" for e in (left[:1] if "one at a time" in task else left)) if left and t <= 9 else 'done "Done."\n'
        log(f"[{task}] turn {t} controls {len(els)}")
        for l in c.splitlines():
            if l.startswith(("Feedback", "Confirmed", "- ")): log("   ", l[:300])
        if first and "new entry while thinking" in task: arrive()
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
