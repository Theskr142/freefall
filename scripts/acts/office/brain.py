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
# What the planner writes, turn by turn; <x> is the number of the control x.
PLANS = {
 "Make the title bigger": ['type #<combobox:Font Size> "24"\npress enter\n'],
 "Make the title a heading": ['type #<combobox:Paragraph style> "Heading 1"\npress enter\n'],
 "Go to B2 and write 12": ['type #<box> "B2"\npress enter\n', 'type "12\\n"\n'],
}
# After "takes text only from the keyboard": what the hint asks for.
AGAIN = {
 "Make the title bigger": 'click <@combobox:Font Size> x3\ntype "24"\npress enter\n',
 "Make the title a heading": 'click <@combobox:Paragraph style> x3\ntype "Heading 1"\npress enter\n',
 "Go to B2 and write 12": 'click <@box> x3\ntype "B2"\npress enter\n',
}
def number(els, want):
    if want.endswith("box"): e = next((e for e in els if e[1] == "field" and re.fullmatch(r"[A-Z]+[0-9]+", e[2])), None)
    else:
        role, name = want.lstrip("@").split(":", 1); e = next((e for e in els if e[1] == role and e[2] == name), None)
    return e and (f"{e[3]} {e[4]}" if want[0] == "@" else e[0])
class Planner:
    name = "openai:gpt-6-luna"; timing = None
    def __init__(s): s.turn = {}
    async def stream(s, messages, *a, **k):
        c = texts(messages[-1]); task = re.search(r"Task: (.*)", c); task = task.group(1) if task else ""
        t = s.turn.get(task, 0); told = t > 0 and "only from the keyboard" in c
        if not told: t += 1
        s.turn[task] = t
        els = [(int(n), r, ti or "", int(x), int(y)) for n, r, ti, x, y in re.findall(r'^#(\d+) (\w+)(?: "([^"]*)")?.*?@(-?\d+),(-?\d+)', c, re.M)]
        plan = next((v for w, v in PLANS.items() if task.startswith(w)), [])
        out = next(v for w, v in AGAIN.items() if task.startswith(w)) if told else plan[t - 1] if t <= len(plan) else 'done "Done."\n'
        for want in re.findall(r"<([^>]+)>", out):
            n = number(els, want)
            if n is None: log("    NOT LISTED", want, els[:60]); out = 'done "Not listed."\n'; break
            out = out.replace(f"<{want}>", str(n))
        log(f"[{task}] turn {t}{' told' if told else ''} controls {len(els)}")
        for l in c.splitlines():
            if re.search(r'^#\d+ (field|combobox|document|cell)', l): log("     ", l[:160])
            if (l.startswith(("Feedback", "Confirmed", "- ")) or "keyboard" in l): log("   ", l[:300])
        log("    writes", repr(out))
        await asyncio.sleep(1.0)
        for l in out.splitlines(True): yield l
sess.get_provider = lambda *a, **k: Planner()
import freefall.server.dispatch as disp
async def ask(self, cmd, verdict): log("    ASKS", cmd.raw, "|", verdict.reason); return True
disp.WireGate.ask = ask
async def main():
    hub = Hub(Config(provider="openai:gpt-6-luna", decider="local", stt="fake:search", data_dir=sys.argv[1]))
    async with serve(hub.websocket, "127.0.0.1", int(sys.argv[3]), max_size=8 << 20, origins=[None]):
        log("up", freefall.__file__); await asyncio.sleep(5000)
asyncio.run(main())
