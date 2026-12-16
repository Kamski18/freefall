#!/usr/bin/env python3
"""Freefall speech-to-text patch for Gemini. Run from the repo root:

    python apply_stt_patch.py

Edits src/freefall/audio/stt.py in place (backup: stt.py.bak). Every edit must
match exactly once or nothing is written. Keeps the file's BOM and line endings.
"""

from __future__ import annotations

import pathlib
import sys

PATH = "src/freefall/audio/stt.py"
SENTINEL = "thinkingBudget"

EDITS = [
    # 1. sys, for the one-line diagnostic.
    (
        r'''import re
import time
''',
        r'''import re
import sys
import time
''',
    ),
    # 2. One place that sends the request (so it can be retried without the thinking setting).
    (
        r'''        return f"The speaker uses {language_name(self.language)}. " + self._PROMPT

    async def transcribe(self, pcm: bytes, rate: int) -> str:
''',
        r'''        return f"The speaker uses {language_name(self.language)}. " + self._PROMPT

    async def _post(self, payload: dict) -> httpx.Response:
        return await client(self.base_url).post(
            f"{self.base_url}/models/{self.model}:generateContent",
            headers={"x-goog-api-key": self._key, "content-type": "application/json"},
            json=payload,
            timeout=httpx.Timeout(30.0),
        )

    async def transcribe(self, pcm: bytes, rate: int) -> str:
''',
    ),
    # 3. No thinking, room for the text; retry once if the model cannot switch thinking off.
    (
        r'''            "generationConfig": {"temperature": 0.0, "maxOutputTokens": 256},
        }
        t0 = time.perf_counter()
        resp = await client(self.base_url).post(
            f"{self.base_url}/models/{self.model}:generateContent",
            headers={"x-goog-api-key": self._key, "content-type": "application/json"},
            json=payload,
            timeout=httpx.Timeout(30.0),
        )
        self.last_ms = (time.perf_counter() - t0) * 1000
''',
        r'''            # Transcribing needs no reasoning. With thinking on, the thinking tokens count against
            # maxOutputTokens and can leave no text at all (an empty transcript), and it costs seconds.
            "generationConfig": {
                "temperature": 0.0,
                "maxOutputTokens": 1024,
                "thinkingConfig": {"thinkingBudget": 0},
            },
        }
        t0 = time.perf_counter()
        resp = await self._post(payload)
        if resp.status_code == 400 and "thinking" in resp.text.lower():
            # This model cannot switch thinking off: ask again without the setting.
            payload["generationConfig"].pop("thinkingConfig")
            resp = await self._post(payload)
        self.last_ms = (time.perf_counter() - t0) * 1000
''',
    ),
    # 4. Say so when Gemini answers with no text for a reason other than silence.
    (
        r'''        return "".join(parts).strip()
''',
        r'''        text = "".join(parts).strip()
        if not text:
            reasons = [c.get("finishReason") for c in resp.json().get("candidates", []) if c.get("finishReason")]
            reason = reasons[0] if reasons else "no candidates"
            if reason != "STOP":  # STOP with no text is silence, which the prompt asks for
                print(f"stt: Gemini returned no text (finishReason={reason})", file=sys.stderr)
        return text
''',
    ),
]


def main() -> None:
    path = pathlib.Path.cwd() / PATH
    if not path.exists():
        sys.exit(f"{PATH} not found. Run this from the repo root (the folder with src\\freefall).")
    raw = path.read_bytes()
    crlf = b"\r\n" in raw
    text = raw.decode("utf-8").replace("\r\n", "\n")  # a BOM stays as the first character
    if SENTINEL in text:
        print("already patched, nothing to do")
        return
    for n, (old, new) in enumerate(EDITS, 1):
        found = text.count(old)
        if found != 1:
            sys.exit(
                f"edit {n} matches {found} times (needs exactly 1). Nothing was written.\n"
                f"First line of the text it looks for: {old.splitlines()[0]!r}"
            )
        text = text.replace(old, new)
    out = text.replace("\n", "\r\n") if crlf else text
    path.with_suffix(".py.bak").write_bytes(raw)
    path.write_bytes(out.encode("utf-8"))
    print(f"patched {PATH} (backup: stt.py.bak)")
    print("check with: python -m py_compile src/freefall/audio/stt.py")


if __name__ == "__main__":
    main()
