"""Wake partials only start while speech is going on, never over the closing
silence or after the final transcript is queued."""

import array
import asyncio
import math

from freefall.config import Config
from freefall.server.session import Session

RATE = 24000


def chunk(samples: int, amp: int) -> bytes:
    return array.array("h", (int(amp * math.sin(2 * math.pi * 220 * i / RATE)) for i in range(samples))).tobytes()


def noise(samples: int, amp: int) -> bytes:
    return array.array("h", (amp if i % 2 else -amp for i in range(samples))).tobytes()


def test_wake_partials_skip_quiet_chunks_and_a_queued_final():
    async def run():
        s = Session(Config(stt="fake:x", decider="local", provider="fake:demo"))
        calls = []

        def feed_partial(pcm, voiced_s=None):
            calls.append(voiced_s if voiced_s is not None else -1.0)

        s.feed_partial = feed_partial
        try:
            # Calibration: 0.5 s of steady room noise sets the floor.
            for _ in range(10):
                s.feed_wake(noise(1200, 60))
            assert calls == []
            # Speech opens the VAD; partials are offered with the voiced time.
            for _ in range(30):
                s.feed_wake(chunk(1200, 8000))
            assert calls and all(v >= 0 for v in calls)
            # Closing silence: the VAD ends the utterance and queues the final;
            # no partial may start after that.
            before = len(calls)
            for _ in range(15):
                s.feed_wake(noise(1200, 60))
            assert len(calls) == before
            assert not s.wake_q.empty()
            # While a final is queued, even a loud chunk offers no partial.
            s.feed_wake(chunk(1200, 8000))
            assert len(calls) == before
        finally:
            await s.close()

    asyncio.run(run())


def test_room_calibration_takes_half_a_second_whatever_the_chunk_size():
    """20 ms chunks (the Windows app) calibrate on 0.5 s of room noise, not on
    10 chunks, so the shorter chunks keep the same room floor."""

    async def run():
        s = Session(Config(stt="fake:x", decider="local", provider="fake:demo"))
        try:
            for _ in range(24):
                s.feed_wake(noise(480, 60))  # 20 ms chunks: 0.48 s
            assert s.wake_cal is not None
            s.feed_wake(noise(480, 60))  # 0.5 s
            assert s.wake_cal is None
            assert abs(s.wake_vad.noise_db + 54.7) < 0.5, s.wake_vad.noise_db
        finally:
            await s.close()

    asyncio.run(run())
