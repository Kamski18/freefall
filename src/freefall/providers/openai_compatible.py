"""OpenAI-compatible Chat Completions streaming: Ollama, LM Studio, vLLM, any
server that speaks /v1/chat/completions. OpenRouter subclasses this."""

from __future__ import annotations

from typing import AsyncIterator, Sequence
from urllib.parse import urlsplit

from ..commands import model_space
from ..config import _is_loopback
from ..redact import redact_provider_text
from ._http import sse_json
from .base import Frame, Message, ProviderError, StreamTiming, ToolSpec

OLLAMA_PORT = 11434
# Thinking off on Ollama. /v1/chat/completions reads `reasoning_effort`
# ("none" turns thinking off; GPT-OSS maps it to "low"); the native /api/chat
# reads `think`. Ollama ignores fields it does not know, so both are sent and
# whichever this Ollama version reads takes effect.
OLLAMA_THINK_OFF = {"reasoning_effort": "none", "think": False}


def build_payload(model: str, messages: list[Message], images: Sequence[Frame], max_tokens: int) -> dict:
    out: list[dict] = [{"role": m.role, "content": m.content} for m in messages]
    if images:
        if not out or out[-1]["role"] != "user":
            out.append({"role": "user", "content": ""})
        text = out[-1]["content"]
        parts: list[dict] = [{"type": "image_url", "image_url": {"url": f.data_url()}} for f in images]
        if text:
            parts.append({"type": "text", "text": text})
        out[-1]["content"] = parts
    return {
        "model": model,
        "messages": out,
        "stream": True,
        "max_tokens": max_tokens,
        "temperature": 0.2,
        "stream_options": {"include_usage": True},
    }


_OPTIONAL_FIELDS = (
    "stream_options",
    "reasoning",
    "thinking",
    "reasoning_effort",
    "keep_alive",
    "think",
    "temperature",
)


def _drop_rejected_field(payload: dict, exc: ProviderError) -> bool:
    """On an HTTP 400 before any text, drop or rename one optional field the
    server complained about, so strict compatible servers still answer."""
    if exc.status != 400:
        return False
    message = str(exc).lower()
    if "reasoning is mandatory" in message:
        return False  # OpenRouterProvider retries with reasoning itself
    if "max_completion_tokens" in message and "max_completion_tokens" in payload:
        value = payload.pop("max_completion_tokens")
        payload.setdefault("max_tokens", min(value, 4096) if isinstance(value, int) else 4096)
        return True
    if "max_tokens" in message and "max_tokens" in payload:
        value = payload["max_tokens"]
        if "max_completion_tokens" in message or any(
            word in message for word in ("unsupported", "not supported", "unknown field", "unrecognized")
        ):
            payload.pop("max_tokens")
            payload.setdefault("max_completion_tokens", value)
            return True
        if any(word in message for word in ("too large", "too long", "exceed", "maximum", "max length")):
            capped = min(value, 4096) if isinstance(value, int) else 4096
            if capped != value:
                payload["max_tokens"] = capped
                return True
            return False
    for field in _OPTIONAL_FIELDS:
        if field in message and field in payload:
            payload.pop(field)
            return True
    if any(
        word in message
        for word in ("unsupported", "unknown", "unrecognized", "not supported", "unexpected", "extra", "not permitted")
    ):
        removed = False
        for field in _OPTIONAL_FIELDS:
            if field in payload:
                payload.pop(field)
                removed = True
        return removed
    return False


class OpenAICompatibleProvider:
    supports_images = True
    supports_audio_in = False
    vendor = "openai-compatible"

    def __init__(
        self,
        model: str,
        api_key: str | None,
        base_url: str,
        vendor: str | None = None,
        think_off: bool = False,
        reasoning_effort: str = "",
        keep_loaded: bool = False,
    ):
        if vendor:
            self.vendor = vendor
        # Ollama thinking models spend seconds thinking before the first
        # command line; off unless config keeps it on (is_ollama, create).
        self.think_off = think_off
        # Config reasoning_effort, only from create() below: the OpenRouter,
        # DeepSeek and Vercel subclasses build their own and never send it.
        self.reasoning_effort = reasoning_effort.strip()
        self.keep_loaded = keep_loaded
        self.model = model
        self.name = f"{self.vendor}:{model}"
        self._key = api_key
        self.base_url = base_url
        self.timing = StreamTiming()
        self.coordinate_space = model_space(model)

    def headers(self) -> dict[str, str]:
        h = {"content-type": "application/json"}
        if self._key:
            h["authorization"] = f"Bearer {self._key}"
        return h

    def payload(self, messages: list[Message], images: Sequence[Frame], max_tokens: int) -> dict:
        p = build_payload(self.model, messages, images, max_tokens)
        if self.think_off:
            p.update(OLLAMA_THINK_OFF)
        elif self.reasoning_effort:
            p["reasoning_effort"] = self.reasoning_effort
        if self.keep_loaded:
            p["keep_alive"] = -1  # keep the local model in memory: no cold reload on the next request
        return p

    async def stream(
        self,
        messages: list[Message],
        *,
        images: Sequence[Frame] = (),
        tools: Sequence[ToolSpec] = (),
        max_tokens: int = 800,
    ) -> AsyncIterator[str]:
        if not self.base_url:
            raise ProviderError(f"no base URL for {self.vendor}")
        self.timing = StreamTiming()
        payload = self.payload(messages, images, max_tokens)
        yielded = False
        while True:
            try:
                async for ev in sse_json(
                    f"{self.base_url}/chat/completions",
                    headers=self.headers(),
                    payload=payload,
                    timing=self.timing,
                    base_url=self.base_url,
                    model_spec=self.name,
                ):
                    if "error" in ev:
                        err = ev["error"]
                        msg = err.get("message", "") if isinstance(err, dict) else err
                        msg = msg if isinstance(msg, str) else str(msg)
                        raise ProviderError(f"{self.vendor} error: {redact_provider_text(msg)[:200]}")
                    choices = ev.get("choices")
                    if choices is not None and not isinstance(choices, list):
                        raise ProviderError(f"{self.vendor} sent malformed choices")
                    for choice in choices or []:
                        if not isinstance(choice, dict):
                            raise ProviderError(f"{self.vendor} sent a malformed choice")
                        if choice.get("finish_reason") in ("length", "max_tokens"):
                            self.timing.truncated = True
                        delta = choice.get("delta")
                        if delta is not None and not isinstance(delta, dict):
                            raise ProviderError(f"{self.vendor} sent a malformed delta")
                        text = (delta or {}).get("content")
                        if text is not None and not isinstance(text, str):
                            raise ProviderError(f"{self.vendor} sent malformed content")
                        if text:
                            self.timing.mark_token()
                            yielded = True
                            yield text
                    usage = ev.get("usage")
                    if isinstance(usage, dict):
                        self.timing.input_tokens = usage.get("prompt_tokens")
                        self.timing.output_tokens = usage.get("completion_tokens")
            except ProviderError as exc:
                if not yielded and _drop_rejected_field(payload, exc):
                    self.timing = StreamTiming()
                    continue
                raise
            break
        self.timing.mark_done()


def is_ollama(vendor: str, base_url: str) -> bool:
    """The `ollama:` spec, or any compatible spec at Ollama's port on this Mac."""
    if vendor == "ollama":
        return True
    try:
        parts = urlsplit(base_url)
        return parts.port == OLLAMA_PORT and _is_loopback(parts.hostname)
    except ValueError:
        return False


def create(model: str, config, vendor: str = "openai-compatible") -> OpenAICompatibleProvider:
    key_vendor = vendor if vendor in config.key_envs else "openai-compatible"
    base_url = config.base_url(vendor)
    ollama = is_ollama(vendor, base_url)
    think_off = ollama and not config.ollama_think(model)
    # NIM's Nemotron reasoning delays the first command line; off unless the
    # user explicitly chose an effort, like Ollama above.
    reasoning_effort = config.reasoning_effort or ("none" if vendor == "nvidia" else "")
    return OpenAICompatibleProvider(
        model,
        config.api_key(key_vendor),
        base_url,
        vendor=vendor,
        think_off=think_off,
        reasoning_effort=reasoning_effort,
        keep_loaded=ollama,
    )
