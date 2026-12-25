"""Real-time streaming speech-to-text (Gemini Live transcription)."""

import array
import asyncio
import base64
import json
import math
from unittest.mock import patch

import pytest

from freefall.audio.stt import GeminiLiveTranscription, MissingSTTKey, make_stt
from freefall.config import Config
from freefall.server.session import HEADER
from test_server import client, send, until

RATE = 24000


def voiced(ms, rate=RATE):
    return b"\x00\x10\x00\xf0" * (rate * ms // 1000 // 2)


def quiet(ms, rate=RATE):
    return b"\x00\x00" * (rate * ms // 1000)


class FakeWS:
    def __init__(self):
        self.inbox = asyncio.Queue()
        self.sent = []

    async def send(self, raw):
        self.sent.append(json.loads(raw))

    async def recv(self):
        return await self.inbox.get()

    def reply(self, payload):
        self.inbox.put_nowait(json.dumps(payload))


def test_gemini_live_transcription_streams_partials_and_final():
    async def run():
        ws = FakeWS()
        ws.reply({"setupComplete": {}})
        partials = []
        got_partial = asyncio.Event()

        async def on_partial(text):
            partials.append(text)
            got_partial.set()

        with patch("freefall.audio.stt.connect") as connect:
            connect.return_value.__aenter__.return_value = ws
            stt = GeminiLiveTranscription(
                "gemini-transcribe-live-1",
                "test-key",
                "https://generativelanguage.googleapis.com/v1beta",
                "en",
            )
            stream = stt.open_stream(on_partial)
            audio = voiced(20, rate=24000)[:960]  # 20 ms at 24 kHz
            stream.feed(audio, 24000)
            for _ in range(100):
                if len(ws.sent) >= 2:
                    break
                await asyncio.sleep(0.01)
            assert ws.sent[0]["setup"]["model"] == "models/gemini-transcribe-live-1"
            assert ws.sent[0]["setup"]["generationConfig"]["responseModalities"] == ["TEXT"]
            assert ws.sent[0]["setup"]["inputAudioTranscription"]["languageCodes"] == ["en"]
            sent = ws.sent[1]["realtimeInput"]["audio"]
            assert sent["mimeType"] == "audio/pcm;rate=16000"
            assert len(base64.b64decode(sent["data"])) == 640  # 20 ms resampled to 16 kHz

            ws.reply({"serverContent": {"interimInputTranscription": {"text": "Open the"}}})
            await asyncio.wait_for(got_partial.wait(), 1)
            assert partials == ["Open the"]

            result = stream.finish()
            for _ in range(100):
                if any("audioStreamEnd" in m.get("realtimeInput", {}) for m in ws.sent):
                    break
                await asyncio.sleep(0.01)
            ws.reply({"serverContent": {"inputTranscription": {"text": "Open the Notes."}}})
            ws.reply({"serverContent": {"generationComplete": True}})
            assert await asyncio.wait_for(result, 1) == "Open the Notes."
            await stream.close()

    asyncio.run(run())


def test_make_stt_selects_live_transcription_and_needs_the_gemini_key(monkeypatch):
    monkeypatch.delenv("GEMINI_API_KEY", raising=False)
    cfg = Config(stt="gemini:gemini-transcribe-live-1")
    stt = make_stt(cfg.stt, cfg)
    assert isinstance(stt, GeminiLiveTranscription)
    assert stt.key_missing

    async def run():
        with pytest.raises(MissingSTTKey):
            await stt.transcribe(b"\x00\x10" * 100, RATE)

    asyncio.run(run())


class LiveStream:
    def __init__(self, stt, on_partial):
        self.stt = stt
        self.on_partial = on_partial
        self.fed = []
        self.partial_sent = False
        self.finished = False
        self.closed = False

    def feed(self, pcm, rate=24000):
        self.fed.append(pcm)
        if not self.partial_sent:
            self.partial_sent = True
            asyncio.get_running_loop().create_task(self.on_partial(self.stt.partial))

    def finish(self):
        self.finished = True
        fut = asyncio.get_running_loop().create_future()
        fut.set_result(self.stt.stream_text)
        return fut

    async def close(self):
        self.closed = True


class LiveSTT:
    name = "fake:live"

    def __init__(self, text="search for jev", partial="search", stream_text=...):
        self.text = text
        self.partial = partial
        self.stream_text = text if stream_text is ... else stream_text
        self.calls = 0
        self.streams = []

    async def transcribe(self, pcm, rate):
        self.calls += 1
        return self.text

    def open_stream(self, on_partial):
        stream = LiveStream(self, on_partial)
        self.streams.append(stream)
        return stream


def test_push_to_talk_streams_partials_and_final_without_batch(monkeypatch):
    stt = LiveSTT()
    monkeypatch.setattr("freefall.server.session.make_stt", lambda spec, cfg: stt)

    async def run():
        async with client() as (ws, s):
            seen = []
            original = s.emit

            async def emit(kind, **data):
                if kind == "live.transcript":
                    seen.append((data["text"], data["final"]))
                await original(kind, **data)

            s.emit = emit
            seq = 1
            speech = voiced(400)
            for i in range(0, len(speech), 960):
                await ws.send(HEADER.pack(2, 0, seq) + speech[i : i + 960])
                seq += 1
            await asyncio.sleep(0.05)
            await send(ws, "input.audio.end")
            await until(ws, "task.updated", title=stt.text)

            assert stt.calls == 0  # the batch recognizer was not called
            (stream,) = stt.streams
            assert stream.finished and stream.closed
            assert sum(len(p) for p in stream.fed) == len(speech)
            assert ("search", False) in seen
            assert seen[-1] == (stt.text, True)

    asyncio.run(run())


def test_push_to_talk_falls_back_to_batch_when_the_stream_fails(monkeypatch):
    stt = LiveSTT(text="search for jev", stream_text=None)
    monkeypatch.setattr("freefall.server.session.make_stt", lambda spec, cfg: stt)

    async def run():
        async with client() as (ws, s):
            seen = []
            original = s.emit

            async def emit(kind, **data):
                if kind == "live.transcript":
                    seen.append((data["text"], data["final"]))
                await original(kind, **data)

            s.emit = emit
            await ws.send(HEADER.pack(2, 0, 1) + voiced(200))
            await send(ws, "input.audio.end")
            await until(ws, "task.updated", title=stt.text)
            assert stt.calls == 1
            assert stt.streams[0].finished and stt.streams[0].closed
            assert seen[-1] == ("search for jev", True)

    asyncio.run(run())


def test_wake_mode_uses_the_streaming_transcript(monkeypatch):
    stt = LiveSTT(text="Jarvis open Chrome", partial="Jarvis open")
    monkeypatch.setattr("freefall.server.session.make_stt", lambda spec, cfg: stt)

    def fan(seconds, seed=4):
        import random

        rng = random.Random(seed)
        return array.array(
            "h", (max(-32768, min(32767, int(rng.gauss(0, 300)))) for _ in range(int(RATE * seconds)))
        ).tobytes()

    def say(seconds):
        return array.array(
            "h", (int(8000 * math.sin(2 * math.pi * 220 * i / RATE)) for i in range(int(RATE * seconds)))
        ).tobytes()

    async def run():
        from freefall.server.session import Session

        cfg = Config(stt="fake:x", decider="local", dry_run=False)
        s = Session(cfg)
        s.wake_name = "jarvis"
        seen = []
        started = []

        async def emit(kind, **data):
            if kind == "live.transcript":
                seen.append((data["text"], data["final"]))

        async def fake_start(text, user=False):
            started.append(text)
            return {}

        async def noop(*args, **kwargs):
            pass

        s.emit = emit
        s.start = fake_start
        s.stop = noop
        handled = []
        wake = s.handle_wake

        async def spy_wake(pcm, stream=None):
            handled.append(pcm)
            return await wake(pcm, stream)

        s.handle_wake = spy_wake
        step = RATE // 20 * 2  # 50 ms chunks
        audio = fan(0.6) + say(2.4) + fan(0.8)
        for i in range(0, len(audio), step):
            s.feed_wake(audio[i : i + step])
            await asyncio.sleep(0)
        await asyncio.sleep(0.02)
        assert stt.calls == 0  # batch transcribe not used
        assert len(stt.streams) == 1
        assert len(handled) == 1
        assert b"".join(stt.streams[0].fed) == handled[0]  # every sample once
        assert ("Jarvis open", False) in seen
        assert seen[-1] == ("Jarvis open Chrome", True)
        assert started == ["open Chrome"]

    asyncio.run(run())
