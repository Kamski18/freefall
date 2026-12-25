"""Provider registry: "vendor:model" -> Provider instance (lazy imports)."""

from __future__ import annotations

import asyncio
import importlib
import inspect
import sys
from typing import Any

from ..config import Config, ConfigError, split_spec
from .base import Frame, Message, Provider, ProviderError, StreamTiming, ToolSpec

__all__ = [
    "get_provider",
    "planning_provider",
    "failover_specs",
    "FailoverProvider",
    "SwarmProvider",
    "swarm_strong_specs",
    "VENDORS",
    "Provider",
    "Message",
    "Frame",
    "ToolSpec",
    "StreamTiming",
    "ProviderError",
]

# vendor alias -> module name inside freefall.providers
VENDORS: dict[str, str] = {
    "openai": "openai_responses",
    "openai-responses": "openai_responses",
    "openai-realtime": "openai_realtime",
    "realtime": "openai_realtime",
    "anthropic": "anthropic",
    "claude": "anthropic",
    "gemini": "gemini",
    "google": "gemini",
    "gemini-live": "gemini_live",
    "gemini-computer-use": "gemini_computer_use",
    "openrouter": "openrouter",
    "deepseek": "deepseek",
    "vercel": "vercel",
    "nvidia": "openai_compatible",
    "openai-compatible": "openai_compatible",
    "ollama": "openai_compatible",
    "lmstudio": "openai_compatible",
    "vllm": "openai_compatible",
    "chatgpt": "chatgpt",
    "codex": "chatgpt",
    "fake": "fake",
}


def instantiate(module: Any, suffix: str, rest: str, config: Config, **extra: Any) -> Any:
    """Call module.create(rest, config) or fall back to a `*<suffix>` class."""
    create = getattr(module, "create", None)
    if callable(create):
        return create(rest, config, **extra) if extra else create(rest, config)
    for _, cls in inspect.getmembers(module, inspect.isclass):
        if cls.__module__ == module.__name__ and cls.__name__.endswith(suffix):
            params = inspect.signature(cls).parameters
            kwargs: dict[str, Any] = {}
            if "model" in params:
                kwargs["model"] = rest
            if "config" in params:
                kwargs["config"] = config
            kwargs.update({k: v for k, v in extra.items() if k in params})
            return cls(**kwargs)
    raise ValueError(f"{module.__name__} has no create() or *{suffix} class")


def spec_problem(spec: str) -> str | None:
    """Why a provider spec can never make a provider (an unknown vendor, a
    vendor without a model), or None. Builds nothing and needs no key."""
    vendor, model = split_spec(spec)
    if VENDORS.get(vendor) is None:
        return f"unknown provider vendor {vendor!r}; known: {', '.join(sorted(VENDORS))}"
    if not model and vendor not in ("fake", "chatgpt", "codex"):  # chatgpt: = Codex's default model
        return f"provider spec {spec!r} needs a model, e.g. {vendor}:<model>"
    return None


def get_provider(spec: str, config: Config | None = None) -> Provider:
    config = config or Config()
    if why := spec_problem(spec):
        raise ConfigError(why)
    vendor, model = split_spec(spec)
    mod_name = VENDORS[vendor]
    try:
        module = importlib.import_module(f"{__name__}.{mod_name}")
    except ModuleNotFoundError as exc:
        raise ConfigError(f"provider {vendor!r} is not available in this build ({exc.name})") from exc
    extra = {"vendor": vendor} if mod_name == "openai_compatible" else {}
    return instantiate(module, "Provider", model, config, **extra)


# One default model per vendor, used when another vendor's key is out of credit.
FAILOVER_MODELS: dict[str, str] = {
    "gemini": "gemini-3.1-flash-lite",
    "openrouter": "google/gemini-3.1-flash-lite",
    "openai": "gpt-6-luna",
    "anthropic": "claude-haiku-5-5",
    "deepseek": "deepseek-flash",
    "nvidia": "nvidia/nemotron-3.5-super-vl-120b-a12b",
}

_VENDOR_ALIASES = {
    "google": "gemini",
    "claude": "anthropic",
    "openai-responses": "openai",
    "openai-realtime": "openai",
    "realtime": "openai",
}


def failover_specs(spec: str, config: Config) -> list[str]:
    """The configured provider first, then every other vendor whose key is set."""
    vendor, _ = split_spec(spec)
    vendor = _VENDOR_ALIASES.get(vendor, vendor)
    specs = [spec]
    for other, model in FAILOVER_MODELS.items():
        if other == vendor or not config.api_key(other):
            continue
        candidate = f"{other}:{model}"
        if candidate not in specs:
            specs.append(candidate)
    return specs


async def _local_specs(config: Config) -> list[str]:
    """Models on local servers, discovered only after every cloud key failed."""
    from . import _http

    async def models(vendor: str) -> list[str]:
        try:
            url = config.base_url(vendor)
            async with asyncio.timeout(1.0):
                response = await _http.client(url).get(f"{url}/models")
            data = response.json().get("data") if response.status_code == 200 else None
            if not isinstance(data, list):
                return []
            return [
                f"{vendor}:{model['id']}"
                for model in data
                if isinstance(model, dict)
                and isinstance(model.get("id"), str)
                and model["id"]
                and not any(tag in model["id"].lower() for tag in ("embed", "whisper"))
            ]
        except Exception:
            return []  # An absent local server must not hide the cloud error.

    found = await asyncio.gather(*(models(vendor) for vendor in ("ollama", "lmstudio", "vllm")))
    return [spec for specs in found for spec in specs]


class FailoverProvider:
    """Tries the configured provider first, then every other vendor whose API
    key is set. When a key is out of credit, or its server or connection
    fails, the same request is retried on the next key, then on a local model.
    Later turns go straight to the one that worked. A request that already
    streamed text is not retried."""

    def __init__(self, specs: list[str], config: Config, factory: Any = None) -> None:
        from . import get_provider as default_factory

        self._specs = specs
        self._config = config
        self._factory = factory or default_factory
        self._index = 0
        self._providers: dict[str, Any] = {}
        self._local_checked = False

    def _at(self, index: int) -> Any:
        spec = self._specs[index]
        p = self._providers.get(spec)
        if p is None:
            p = self._providers[spec] = self._factory(spec, self._config)
        return p

    @property
    def _active(self) -> Any:
        return self._at(self._index)

    @property
    def name(self) -> str:
        return self._active.name

    @property
    def timing(self) -> StreamTiming | None:
        return getattr(self._active, "timing", None)

    @property
    def coordinate_space(self) -> str | None:
        return getattr(self._active, "coordinate_space", None)

    @property
    def supports_images(self) -> bool:
        return bool(getattr(self._active, "supports_images", False))

    @property
    def supports_audio_in(self) -> bool:
        return bool(getattr(self._active, "supports_audio_in", False))

    async def warm(self) -> None:
        w = getattr(self._active, "warm", None)
        if w is not None:
            await w()

    async def stream(self, messages, *, images=(), tools=(), max_tokens: int = 800):
        start = self._index
        last: Exception | None = None
        order = [(start + step) % len(self._specs) for step in range(len(self._specs))]
        position = 0
        while position < len(order):
            index = order[position]
            position += 1
            self._index = index
            spec = self._specs[index]
            try:
                provider = self._at(index)
            except Exception as exc:
                last = exc
            else:
                inner = provider.stream(messages, images=images, tools=tools, max_tokens=max_tokens)
                yielded = False
                try:
                    async for chunk in inner:
                        yielded = True
                        yield chunk
                    return
                except Exception as exc:
                    if yielded:
                        raise
                    last = exc
                    print(
                        f"model failover: {spec} unavailable ({exc}); trying the next provider",
                        file=sys.stderr,
                        flush=True,
                    )
                finally:
                    aclose = getattr(inner, "aclose", None)
                    if aclose is not None:
                        await aclose()
            if position == len(order):
                if not self._local_checked:
                    found = await _local_specs(self._config)
                    self._local_checked = True
                    self._specs.extend(spec for spec in found if spec not in self._specs)
                if len(self._specs) > len(order):
                    order.extend(range(len(order), len(self._specs)))
        if last is not None:
            self._index = start
            raise last


# Stronger models for the planner swarm: used when the fast model gets stuck
# or keeps failing. Only specs whose vendor key is set are used.
SWARM_STRONG_MODELS: dict[str, list[str]] = {
    "gemini": [
        "gemini:gemini-3.5-flash-lite",
        "openrouter:qwen/qwen3-vl-235b-a22b-instruct",
        "gemini:gemini-4-hydrogen",
    ],
    "openrouter": [
        "openrouter:qwen/qwen3-vl-235b-a22b-instruct",
        "gemini:gemini-3.5-flash-lite",
        "openrouter:qwen/qwen3-vl-8b-instruct",
    ],
}


def swarm_strong_specs(spec: str, config: Config) -> list[str]:
    """Provider chain for the strong planner, or [] when none is available."""
    vendor, _ = split_spec(spec)
    vendor = _VENDOR_ALIASES.get(vendor, vendor)
    candidates = SWARM_STRONG_MODELS.get(
        vendor,
        ["gemini:gemini-3.5-flash-lite", "openrouter:qwen/qwen3-vl-235b-a22b-instruct"],
    )
    specs: list[str] = []
    for candidate in candidates:
        if candidate == spec:
            continue
        cv, _ = split_spec(candidate)
        if not config.api_key(_VENDOR_ALIASES.get(cv, cv)):
            continue
        if candidate not in specs:
            specs.append(candidate)
    return specs


class SwarmProvider:
    """A swarm of planners. The fast model plans normally. If it gets stuck or
    keeps failing, the brain calls escalate() and the stronger model takes over
    for the rest of the task. Each model keeps its own failover chain."""

    def __init__(self, fast: Any, strong: Any | None = None) -> None:
        self._fast = fast
        self._strong = strong
        self._active = fast
        self._escalated = False
        self.reason = ""

    @property
    def name(self) -> str:
        return self._active.name

    @property
    def timing(self) -> StreamTiming | None:
        return getattr(self._active, "timing", None)

    @property
    def coordinate_space(self) -> str | None:
        return getattr(self._active, "coordinate_space", None)

    @property
    def supports_images(self) -> bool:
        return bool(getattr(self._active, "supports_images", False))

    @property
    def supports_audio_in(self) -> bool:
        return bool(getattr(self._active, "supports_audio_in", False))

    @property
    def escalated(self) -> bool:
        return self._escalated

    @property
    def strong_name(self) -> str | None:
        return getattr(self._strong, "name", None) if self._strong is not None else None

    def escalate(self, reason: str = "") -> bool:
        if self._escalated or self._strong is None:
            return False
        self._escalated = True
        self._active = self._strong
        self.reason = reason
        return True

    def __getattr__(self, name: str) -> Any:
        if name.startswith("__"):
            raise AttributeError(name)
        return getattr(self._active, name)

    async def warm(self) -> None:
        w = getattr(self._active, "warm", None)
        if w is not None:
            await w()

    async def stream(self, messages, *, images=(), tools=(), max_tokens: int = 800):
        async for chunk in self._active.stream(messages, images=images, tools=tools, max_tokens=max_tokens):
            yield chunk


def planning_provider(spec: str, config: Config | None = None, factory: Any = None) -> Provider:
    """The planner with cloud-key failover, then a running local model.
    When a stronger model is available it is attached as the swarm backup."""
    from . import get_provider as default_factory

    config = config or Config()
    factory = factory or default_factory
    fast = FailoverProvider(failover_specs(spec, config), config, factory)
    strong_specs = swarm_strong_specs(spec, config)
    if not strong_specs:
        return fast
    return SwarmProvider(fast, FailoverProvider(strong_specs, config, factory))
