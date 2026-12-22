"""A Live tool call that finished still answers the model when a stop or a
barge-in lands while its answer is being sent. A real backend can hold that
send on its send lock or on a reconnect. The call ran, so the model must hear
how it went. It is answered once, never twice. Fake Live backends and the
OpenAI backend on a fake socket only."""

import asyncio
import json
from unittest.mock import AsyncMock

import pytest

from freefall.live.agent import LiveAgent
from freefall.live.base import LiveEvent
from freefall.live.fake import FakeLiveBackend
from freefall.live.openai import OpenAIRealtimeBackend
from freefall.safety.gate import SafetyGate, Verdict
from freefall.types import Frame

from test_live import jpeg, live_confirm_session, local_session


class HeldSend(FakeLiveBackend):
    """The first tool answer waits at a barrier until the test lets it go, as
    a send lock or a reconnect would."""

    def __init__(self):
        super().__init__(script=[])
        self.entered = asyncio.Event()
        self.release = asyncio.Event()
        self.hold = 1

    async def send_tool_result(self, call_id, name, result):
        if self.hold:
            self.hold -= 1
            self.entered.set()
            await self.release.wait()
        await super().send_tool_result(call_id, name, result)


async def held_say():
    """A finished `say` call whose answer is stuck in the backend's send."""
    s, _ = local_session()
    s.emit = AsyncMock()
    backend = HeldSend()
    agent = LiveAgent(s, backend, None, None)
    s.live = agent
    await agent._on_event(LiveEvent("tool_call", name="say", args={"text": "one moment"}, call_id="c1"))
    await asyncio.wait_for(backend.entered.wait(), 2)
    (call,) = agent.tasks
    return s, agent, backend, call


async def ended(call):
    await asyncio.wait({call}, timeout=2)
    assert call.done()


@pytest.mark.parametrize("how", ["session stop", "cancel tools", "barge-in"])
def test_a_finished_call_is_answered_when_a_stop_lands_during_its_answer(how):
    async def run():
        s, agent, backend, call = await held_say()
        try:
            if how == "session stop":
                await s.stop()  # the app's Esc, MCP stop, task.dismiss, a spoken stop
            elif how == "cancel tools":
                agent.cancel_tools()
            else:
                await agent._barge_in()
            await asyncio.sleep(0.05)
            backend.release.set()  # the lock frees, the reconnect is done
            await ended(call)
            assert backend.results == [("say", {"ok": True})]
            assert agent._answered["c1"] == {"ok": True}
        finally:
            await s.close()

    asyncio.run(run())


def test_the_live_task_stop_answers_a_call_finishing_beside_it():
    async def run():
        s, agent, backend, call = await held_say()
        try:
            await agent._on_event(LiveEvent("tool_call", call_id="stop", name="task", args={"op": "stop"}))
            await asyncio.sleep(0.05)
            backend.release.set()
            await asyncio.gather(*agent.tasks, return_exceptions=True)
            await ended(call)
            assert sorted(backend.results, key=lambda r: r[0]) == [("say", {"ok": True}), ("task", {"ok": True})]
        finally:
            await s.close()

    asyncio.run(run())


def test_controls_no_answer_for_a_provider_cancel_or_a_closing_live():
    async def run(how):
        s, agent, backend, call = await held_say()
        try:
            if how == "provider cancel":
                # The provider withdrew the call: it wants no answer.
                await agent._on_event(LiveEvent("tool_cancel", args={"ids": ["c1"]}))
            else:
                await agent.close()  # Esc twice: Live itself goes away
            backend.release.set()
            await ended(call)
            assert backend.results == []
        finally:
            await s.close()

    asyncio.run(run("provider cancel"))
    asyncio.run(run("close"))


def test_control_a_slow_answer_with_no_stop_is_sent_once():
    async def run():
        s, agent, backend, call = await held_say()
        try:
            await asyncio.sleep(0.05)
            backend.release.set()
            await ended(call)
            assert backend.results == [("say", {"ok": True})]
        finally:
            await s.close()

    asyncio.run(run())


class PumpedSocket:
    """A Realtime socket where the mic pump takes the send lock right after a
    tool answer's first send, so its `response.create` waits behind it."""

    def __init__(self, backend):
        self.backend = backend
        self.sent: list[dict] = []
        self.pump_holds = asyncio.Event()
        self.pump_go = asyncio.Event()

    async def send(self, data):
        msg = json.loads(data)
        self.sent.append(msg)
        if msg.get("item", {}).get("type") == "function_call_output" and not self.pump_holds.is_set():
            asyncio.ensure_future(self.pump())
            await asyncio.sleep(0)  # the pump now waits for the lock

    async def pump(self):
        async with self.backend._lock:
            self.pump_holds.set()
            await self.pump_go.wait()

    def kinds(self) -> list[str]:
        return [m["item"]["type"] if m["type"] == "conversation.item.create" else m["type"] for m in self.sent]


@pytest.mark.parametrize("how", ["session stop", "cancel tools", "barge-in", "no stop (control)"])
def test_a_two_send_answer_cut_between_its_sends_goes_out_once_and_whole(how):
    async def run():
        s, _ = local_session()
        s.emit = AsyncMock()
        backend = OpenAIRealtimeBackend(api_key="test")
        backend._ws = ws = PumpedSocket(backend)
        agent = LiveAgent(s, backend, None, None)
        s.live = agent
        try:
            await agent._on_event(LiveEvent("tool_call", name="say", args={"text": "one moment"}, call_id="c1"))
            await asyncio.wait_for(ws.pump_holds.wait(), 2)
            (call,) = agent.tasks
            if how == "session stop":
                await s.stop()
            elif how == "cancel tools":
                agent.cancel_tools()
            elif how == "barge-in":
                await agent._barge_in()
            await asyncio.sleep(0.05)
            ws.pump_go.set()
            await ended(call)
            await asyncio.sleep(0)
            answer = [k for k in ws.kinds() if k in ("function_call_output", "response.create")]
            assert answer == ["function_call_output", "response.create"]
        finally:
            backend._ws = None
            await s.close()

    asyncio.run(run())


@pytest.mark.parametrize("then", ["provider withdraws it", "Live closes", "another call is withdrawn (control)"])
def test_a_withdrawal_or_close_after_the_stop_still_stops_an_answer_in_flight(then):
    async def run():
        s, agent, backend, call = await held_say()
        try:
            agent.cancel_tools()  # a stop: the answer goes on, waiting for the backend
            await asyncio.sleep(0.05)
            assert not call.done()
            if then == "provider withdraws it":
                await agent._on_event(LiveEvent("tool_cancel", args={"ids": ["c1"]}))
            elif then == "Live closes":
                await agent.close()
            else:
                await agent._on_event(LiveEvent("tool_cancel", args={"ids": ["c2"]}))
            await asyncio.sleep(0.05)
            backend.release.set()
            await ended(call)
            await asyncio.sleep(0)
            expected = [("say", {"ok": True})] if "control" in then else []
            assert backend.results == expected
        finally:
            await s.close()

    asyncio.run(run())


MESSAGE = {"lines": ['type "On my way"', "press return"]}


@pytest.mark.parametrize("how", ["stop", "barge-in"])
@pytest.mark.parametrize("where", ["with the app", "still a question"])
def test_a_stopped_line_is_unsure_only_when_the_app_had_it(monkeypatch, where, how):
    """The real session and gate path: a line the user was still being asked
    about never left, so the model must not hear that it may have run."""

    async def run():
        s, sent = live_confirm_session(monkeypatch)
        reached, client_got = asyncio.Event(), []

        async def assess(self, cmd, *a, **k):
            ask = where == "still a question" and cmd.verb == "press"
            return Verdict("confirm", "risk", 0.9, 1.0) if ask else Verdict("allow", "", 0.0, 1.0)

        async def client():
            while True:
                kind, data = await sent.get()
                if kind == "confirm.request":
                    reached.set()
                for c in data["cmds"] if kind == "computer.commands" else ():
                    client_got.append(c["line"])
                    if c["line"].startswith("press"):
                        reached.set()  # its answer is on the way
                        continue
                    ok = {"results": [{"cmd_id": c["cmd_id"], "at": 1, "ok": True}]}
                    await s.receive(json.dumps({"type": "computer.command.results", "data": ok}))
                    s.ring.push(Frame(jpeg(), 1280, 831, s.clock.now() + 0.1))

        monkeypatch.setattr(SafetyGate, "assess", assess)
        backend = FakeLiveBackend(script=[])
        agent = s.live = LiveAgent(s, backend, None, None)
        app = asyncio.create_task(client())
        try:
            await agent._on_event(LiveEvent("tool_call", name="act", args=MESSAGE, call_id="c1"))
            (call,) = agent.tasks
            await asyncio.wait_for(reached.wait(), 5)
            await (s.stop() if how == "stop" else agent._barge_in())
            await ended(call)
            ((_, answer),) = backend.results
            assert answer.pop("error").startswith("stopped") and not answer.pop("ok")
            want = {"done": ['type "On my way" (ok)']}
            if where == "with the app":
                want["unsure"] = "press return: may have run, look first"
            assert answer == want
            assert len(client_got) == 1 + (where == "with the app")
        finally:
            app.cancel()
            await s.close()

    asyncio.run(run())


@pytest.mark.parametrize("end", ["talked over, then a stop", "an error"])
def test_an_act_that_did_not_finish_says_what_ran(end):
    async def run():
        s, _ = local_session()
        s.emit = AsyncMock()
        backend = HeldSend()
        agent = s.live = LiveAgent(s, backend, None, None)
        at = asyncio.Event()

        async def live_act(lines):
            if lines == ["press return"]:
                at.set()
                if end == "an error":
                    raise ValueError("waiting for a fresh frame")
                await asyncio.Event().wait()
            return [f"{lines[0]} (ok)"]

        s.live_act = live_act
        try:
            await agent._on_event(LiveEvent("tool_call", name="act", args=MESSAGE, call_id="c1"))
            (call,) = agent.tasks
            await asyncio.wait_for(at.wait(), 2)
            if end != "an error":
                await agent._barge_in()
                await asyncio.wait_for(backend.entered.wait(), 2)
                await s.stop()  # while the first answer still waits
            await asyncio.sleep(0.05)
            backend.release.set()
            await ended(call)
            ((_, answer),) = backend.results
            assert not answer["ok"] and answer["done"] == ['type "On my way" (ok)'] and "unsure" not in answer
        finally:
            await s.close()

    asyncio.run(run())
