"""Small talk is answered locally: no model call, no key."""

import asyncio
import json
from types import SimpleNamespace

import pytest

from freefall import smalltalk
from freefall.config import Config
from freefall.server.session import Session


@pytest.mark.parametrize(
    "text,expected",
    [
        ("Hello!", smalltalk.GREETING),
        ("hey jarvis", smalltalk.GREETING),
        ("Good morning, Freefall.", smalltalk.GREETING),
        ("hi there", smalltalk.GREETING),
        ("how are you?", smalltalk.HOW_ARE_YOU),
        ("Thank you so much", smalltalk.THANKS),
        ("thanks jarvis", smalltalk.THANKS),
        ("bye bye", smalltalk.BYE),
        ("what can you do", smalltalk.HELP),
    ],
)
def test_common_small_talk_gets_a_local_reply(text, expected):
    assert smalltalk.reply(text, "jarvis") == expected


@pytest.mark.parametrize(
    "text",
    ["open hello", "hello, open Notepad", "say hello to everyone", "set the volume to 50%", "", "merci beaucoup"],
)
def test_requests_and_other_languages_are_not_small_talk(text):
    assert smalltalk.reply(text, "jarvis") is None


def test_hello_runs_without_a_key_or_model(monkeypatch):
    monkeypatch.delenv("GEMINI_API_KEY", raising=False)

    async def run():
        events = []

        async def send(raw):
            events.append(json.loads(raw))

        session = Session(
            Config(provider="gemini:gemini-3.1-flash-lite", decider="local", stt="fake"),
            ws=SimpleNamespace(send=send),
        )
        try:
            task = await session.start("hello", user=True)
            await session.job
            assert any(e["type"] == "say" and e["data"]["text"] == smalltalk.GREETING for e in events)
            assert session.describe(session.tasks.get(task["task_id"]))["state"] == "done"
            assert not session.turn_busy()
        finally:
            await session.close()

    asyncio.run(run())
