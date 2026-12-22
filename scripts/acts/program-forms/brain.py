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
# What the planner writes, turn by turn. <x> is the number of the control x, <@x> its place, <@x+73+0> a place beside it; box: is the control, not its label.
SAVE, SAVE_AT = "press #<button:Save>\n", "click <@button:Save>\n"
PLANS = {
 "Customer Anna, all by number": ['type #<box:Customer> "Anna"\n' + SAVE],
 "Customer Anna, click and type, Save by number": ['click <@box:Customer>\ntype "Anna"\n', SAVE],
 "Customer Anna, by number, click Save": ['type #<box:Customer> "Anna"\n', SAVE_AT],
 "Customer Anna, click and type, click Save": ['click <@box:Customer>\ntype "Anna"\n', SAVE_AT],
 "Contact Ben, all by number": ['type #<box:Contact> "Ben"\n' + SAVE],
 "Phone 555-0142 by number": ['type #<box:Phone> "555-0142"\n', SAVE],
 "Phone 555-0142 typed": ['click <@box:Phone>\npress home\ntype "555-0142"\n', SAVE],
 "Birthday by number": ['type #<box:Birthday> "12/24/1990"\n', SAVE],
 "Postcode by number": ['type #<box:Postcode> "12345"\n', SAVE],
 "Visit by number": ['type #<box:Visit> "12/24/2026"\n', SAVE],
 "Visit typed": ['click <@text:Visit+73+0>\ntype "12"\npress right\ntype "24"\npress right\ntype "2026"\npress tab\n', SAVE],
 "Start by number": ['type #<field:> "12/24/2026"\n', SAVE],
 "Start typed": ['click <@field:>\ntype "12/24/2026"\n', SAVE_AT],
 "Start from the calendar": ['press #<button:Show Calendar>\n', 'press #<button:Thursday, December 24>\n', SAVE],
}
def find(els, want):
    role, _, name = want.partition(":")
    ok = [e for e in els if (e[1] != "text" if role == "box" else e[1] == role)]
    return next((e for e in ok if e[2] == name), None) or next((e for e in ok if name and e[2].startswith(name)), None)
class Planner:
    name = "openai:gpt-6-luna"; timing = None
    def __init__(s): s.turn, s.waited = {}, {}
    async def stream(s, messages, *a, **k):
        c = texts(messages[-1]); task = re.search(r"Task: (.*)", c); task = task.group(1) if task else ""
        t = s.turn[task] = s.turn.get(task, 0) + 1
        els = [(int(n), r, ti or "", int(x), int(y)) for n, r, ti, x, y in re.findall(r'^#(\d+) (\w+)(?: "([^"]*)")?.*?@(-?\d+),(-?\d+)', c, re.M)]
        plan = next((v for w, v in PLANS.items() if task.startswith(w + " |")), [])
        t -= s.waited.get(task, 0); out = plan[t - 1] if t <= len(plan) else 'done "Done."\n'
        for at, want, dx, dy in re.findall(r"<(@?)([^>+]+)(?:\+(\d+)\+(\d+))?>", out):
            e = find(els, want); whole = f"<{at}{want}" + (f"+{dx}+{dy}" if dx else "") + ">"
            if e is None:
                log("    NOT LISTED", want, [x[1:3] for x in els][:60])
                if s.waited.get(task, 0) < 2: s.waited[task] = s.waited.get(task, 0) + 1; out = "wait 700\n"
                else: out = 'done "Not listed."\n'
                break
            out = out.replace(whole, f"{e[3] + int(dx or 0)} {e[4] + int(dy or 0)}" if at else str(e[0]), 1)
        log(f"[{task}] turn {t} controls {len(els)}")
        for l in c.splitlines():
            if re.search(r'^#\d+ (?!text|menuitem|image)', l): log("     ", l[:160])
            if l.startswith(("Feedback", "Confirmed", "- ")): log("   ", l[:400])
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
        log("up", freefall.__file__); await asyncio.sleep(6000)
if __name__ == "__main__": asyncio.run(main())
