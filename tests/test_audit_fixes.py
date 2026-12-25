"""Regression tests for the model/decider audit findings."""

import asyncio

import httpx
import pytest

from freefall import catalog, providers
from freefall.commands import parse_line
from freefall.config import Config
from freefall.decide.base import MalformedDecision, Question
from freefall.decide.jev import JevDecider
from freefall.decide.openai_decisions import OpenAIDecisions
from freefall.decide.structured import StructuredDecider
from freefall.providers import (
    FailoverProvider,
    anthropic,
    gemini,
    gemini_computer_use,
    openai_compatible,
    swarm_strong_specs,
)
from freefall.providers.anthropic import AnthropicProvider
from freefall.providers.base import Message, ProviderError
from freefall.providers.gemini import GeminiProvider
from freefall.providers.gemini_computer_use import GeminiComputerUseProvider
from freefall.providers.openai_compatible import OpenAICompatibleProvider
from freefall.safety.gate import SafetyGate
from brain_host import as_brain_host

Q = Question("done", "predicate", "Is it done?")


@pytest.fixture(autouse=True)
def _mac_brain(monkeypatch):
    as_brain_host(monkeypatch, "macos")


class Reply:
    name = "fixture"

    def __init__(self, raw):
        self.raw = raw

    async def stream(self, messages, *, images=(), max_tokens=0):
        yield self.raw


def structured(raw, questions=(Q,)):
    return asyncio.run(StructuredDecider(Reply(raw)).decide(list(questions)))


def collect(provider, **kw):
    async def go():
        return "".join([c async for c in provider.stream([Message("user", "hi")], **kw)])

    return asyncio.run(go())


def install_sse(monkeypatch, module, responses):
    calls = []

    async def fake(url, *, headers, payload, timing=None, base_url="", model_spec=None):
        calls.append(dict(payload))
        item = responses.pop(0)
        if isinstance(item, Exception):
            raise item
        for event in item:
            yield event

    monkeypatch.setattr(module, "sse_json", fake)
    return calls


# --------------------------------------------------- fail-closed deciders
@pytest.mark.parametrize(
    "raw",
    [
        "not json",
        '{"answers": null}',
        '{"answers": [{"name": "done", "type": "predicate"}]}',
        '{"answers": [{"name": "done", "type": "predicate", "probability": "0.5"}]}',
    ],
)
def test_structured_malformed_reply_is_malformed_decision(raw):
    with pytest.raises(MalformedDecision):
        structured(raw)


@pytest.mark.parametrize(
    "raw",
    [
        "not json",
        '{"answers": [{"name": "risk", "type": "score", "score": 9}]}',
    ],
)
def test_gate_asks_on_malformed_structured_reply(raw):
    gate = SafetyGate(StructuredDecider(Reply(raw)), platform="macos")
    verdict = asyncio.run(gate.check(parse_line("click 500 300"), None, "Task: open the weather app"))
    assert verdict.action == "confirm"
    assert "malformed reply" in verdict.backend


def test_openai_decisions_malformed_reply_fails_closed(monkeypatch):
    import freefall.decide.openai_decisions as od

    for content in (b"<html>oops</html>", b'{"answers": [{"name": "risk", "type": "score", "score": 9}]}'):
        c = httpx.AsyncClient(
            transport=httpx.MockTransport(lambda r, body=content: httpx.Response(200, content=body, request=r))
        )
        monkeypatch.setattr(od, "client", lambda base_url="", c=c: c)
        try:
            with pytest.raises(MalformedDecision):
                asyncio.run(OpenAIDecisions(api_key="sk-test").decide([Question("risk", "score", "?", levels=5)]))
            gate = SafetyGate(OpenAIDecisions(api_key="sk-test"), platform="macos")
            verdict = asyncio.run(gate.check(parse_line("click 500 300"), None, "Task: open the weather app"))
            assert verdict.action == "confirm" and "malformed reply" in verdict.backend
        finally:
            asyncio.run(c.aclose())


# --------------------------------------------------- structured parser edges
def test_structured_parses_prose_example_before_answer():
    raw = 'Example {"note": 1}; answer {"answers":[{"name":"done","type":"predicate","probability":0.5}]}'
    (answer,) = structured(raw)
    assert answer.probability == 0.5


def test_structured_parses_inline_fence():
    raw = '```json {"answers":[{"name":"done","type":"predicate","probability":0.5}]}```'
    (answer,) = structured(raw)
    assert answer.probability == 0.5


def test_structured_trailing_comma_does_not_corrupt_strings():
    q = Question("target", "choice", "?", ["a,}b", "c"])
    raw = '{"answers":[{"name":"target","type":"choice","choice":"a,}b"},],}'
    (answer,) = structured(raw, (q,))
    assert answer.choice == "a,}b"


def test_structured_case_colliding_options_are_ambiguous():
    q = Question("t", "choice", "?", ["Foo", "foo"])
    raw = '{"answers":[{"name":"t","type":"choice","choice":"FOO"}]}'
    with pytest.raises(MalformedDecision):
        structured(raw, (q,))


def test_structured_duplicate_probability_list_entries_are_rejected():
    raw = (
        '{"answers":[{"name":"done","type":"predicate","probability":0.5,"probabilities":'
        '[{"value":"a","probability":0.1},{"value":"a","probability":0.9}]}]}'
    )
    with pytest.raises(MalformedDecision):
        structured(raw)


# --------------------------------------------------- keys / catalog hygiene
def test_whitespace_keys_are_treated_as_missing(monkeypatch):
    monkeypatch.setenv("TYPESAFE_API_KEY", "   ")
    with pytest.raises(ProviderError, match="TYPESAFE_API_KEY"):
        asyncio.run(JevDecider().decide([Q]))
    monkeypatch.setenv("OPENAI_API_KEY", "  ")
    with pytest.raises(ProviderError, match="OPENAI_API_KEY"):
        asyncio.run(OpenAIDecisions().decide([Q]))
    monkeypatch.setenv("MY_KEY", "   ")
    assert Config(key_envs={"x": ["MY_KEY"]}).api_key("x") is None
    monkeypatch.setenv("MY_KEY", "  key  ")
    assert Config(key_envs={"x": ["MY_KEY"]}).api_key("x") == "key"


def test_catalog_unknown_vendor_is_catalog_error():
    with pytest.raises(catalog.CatalogError):
        catalog.parse("unknown", {"data": [{"id": "x"}]})


# --------------------------------------------------- FailoverProvider chain
class FakeProvider:
    def __init__(self, name, events):
        self.name = name
        self.events = list(events)
        self.calls = 0
        self.timing = None
        self.coordinate_space = None

    async def stream(self, messages, **kw):
        self.calls += 1
        for event in self.events:
            if isinstance(event, BaseException):
                raise event
            yield event


async def _acollect(provider):
    return [c async for c in provider.stream([Message("user", "hi")])]


@pytest.mark.parametrize(
    "exc",
    [
        ProviderError("HTTP 404 from gemini: model not found", status=404),
        ProviderError("HTTP 400 from gemini: model not found", status=400),
        AttributeError("'str' object has no attribute 'get'"),
    ],
)
def test_failover_tries_backup_on_any_error_before_text(exc):
    dead = FakeProvider("gemini:dead", [exc])
    backup = FakeProvider("openrouter:backup", ["backup ok"])
    p = FailoverProvider(["gemini:dead", "openrouter:backup"], Config())
    p._providers.update({"gemini:dead": dead, "openrouter:backup": backup})
    assert asyncio.run(_acollect(p)) == ["backup ok"]
    assert backup.calls == 1


def test_failover_does_not_switch_after_text():
    dead = FakeProvider("gemini:dead", ["partial", ProviderError("HTTP 500 from gemini: busy", status=500)])
    backup = FakeProvider("openrouter:backup", ["backup ok"])
    p = FailoverProvider(["gemini:dead", "openrouter:backup"], Config())
    p._providers.update({"gemini:dead": dead, "openrouter:backup": backup})
    with pytest.raises(ProviderError, match="HTTP 500"):
        asyncio.run(_acollect(p))
    assert backup.calls == 0


def test_failover_concurrent_first_call_both_reach_local(monkeypatch):
    async def local_specs(config):
        await asyncio.sleep(0.05)
        return ["local:ok"]

    monkeypatch.setattr(providers, "_local_specs", local_specs)
    dead = FakeProvider("gemini:dead", [ProviderError("HTTP 503 from gemini: busy", status=503)])
    live = FakeProvider("local:ok", ["from local"])
    p = FailoverProvider(
        ["gemini:dead"],
        Config(),
        factory=lambda spec, config: {"gemini:dead": dead, "local:ok": live}[spec],
    )

    async def race():
        return await asyncio.gather(_acollect(p), _acollect(p))

    first, second = asyncio.run(race())
    assert first == ["from local"] and second == ["from local"]
    assert dead.calls >= 2


def test_swarm_strong_specs_excludes_fast_and_weak_defaults(monkeypatch):
    monkeypatch.setenv("GEMINI_API_KEY", "g")
    monkeypatch.setenv("OPENROUTER_API_KEY", "o")
    cfg = Config(key_envs={"gemini": ["GEMINI_API_KEY"], "openrouter": ["OPENROUTER_API_KEY"]})
    strong = swarm_strong_specs("gemini:gemini-3.1-flash-lite", cfg)
    assert strong[0] == "gemini:gemini-3.5-flash-lite"
    assert "gemini:gemini-3.1-flash-lite" not in strong
    assert "openrouter:google/gemini-3.1-flash-lite" not in strong
    strong2 = swarm_strong_specs("gemini:gemini-3.5-flash-lite", cfg)
    assert strong2[0] == "openrouter:qwen/qwen3-vl-235b-a22b-instruct"
    assert "gemini:gemini-3.5-flash-lite" not in strong2


# --------------------------------------------------- malformed adapter events
@pytest.mark.parametrize(
    "events",
    [
        [{"choices": "x"}],
        [{"choices": [None]}],
        [{"choices": ["x"]}],
        [{"choices": [{"delta": "x"}]}],
        [{"choices": [{"delta": {"content": 123}}]}],
    ],
)
def test_openai_compatible_malformed_events_raise_provider_error(monkeypatch, events):
    p = OpenAICompatibleProvider("m", None, "http://127.0.0.1:9/v1")
    install_sse(monkeypatch, openai_compatible, [events])
    with pytest.raises(ProviderError):
        collect(p)


def test_openai_compatible_ignores_malformed_usage(monkeypatch):
    p = OpenAICompatibleProvider("m", None, "http://127.0.0.1:9/v1")
    install_sse(
        monkeypatch,
        openai_compatible,
        [[{"choices": [{"delta": {"content": "ok"}}], "usage": "x"}]],
    )
    assert collect(p) == "ok"


def test_anthropic_malformed_error_type_is_provider_error(monkeypatch):
    p = AnthropicProvider("m", "k", "http://127.0.0.1:9")
    install_sse(monkeypatch, anthropic, [[{"type": "error", "error": {"type": ["x"]}}]])
    with pytest.raises(ProviderError):
        collect(p)


def test_anthropic_malformed_message_start_is_provider_error(monkeypatch):
    p = AnthropicProvider("m", "k", "http://127.0.0.1:9")
    install_sse(monkeypatch, anthropic, [[{"type": "message_start", "message": "x"}, {"type": "message_stop"}]])
    with pytest.raises(ProviderError):
        collect(p)


def test_anthropic_ignores_malformed_usage(monkeypatch):
    p = AnthropicProvider("m", "k", "http://127.0.0.1:9")
    events = [
        {"type": "message_start", "message": {"usage": "x"}},
        {"type": "message_delta", "delta": {"stop_reason": "max_tokens"}, "usage": "x"},
        {"type": "message_stop"},
    ]
    install_sse(monkeypatch, anthropic, [events])
    assert collect(p) == "" and p.timing.truncated is True


@pytest.mark.parametrize(
    "events",
    [
        [{"error": {"status": ["x"]}}],
        [{"candidates": "x"}],
        [{"candidates": [None]}],
        [{"candidates": [{"content": "x"}]}],
        [{"candidates": [{"content": {"parts": "x"}}]}],
        [{"candidates": [{"content": {"parts": ["x"]}}]}],
        [{"candidates": [{"content": {"parts": [{"text": 5}]}}]}],
    ],
)
def test_gemini_malformed_events_raise_provider_error(monkeypatch, events):
    p = GeminiProvider("gemini-3.1-flash-lite", "k", "http://127.0.0.1:9")
    install_sse(monkeypatch, gemini, [events])
    with pytest.raises(ProviderError):
        collect(p)


def test_gemini_skips_missing_content_and_parts_and_bad_usage(monkeypatch):
    p = GeminiProvider("gemini-3.1-flash-lite", "k", "http://127.0.0.1:9")
    events = [
        {"usageMetadata": "x"},
        {"candidates": [{"content": None}]},
        {"candidates": [{"content": {"parts": None}}]},
        {"candidates": [{"content": {"parts": [{"text": "x"}]}}]},
    ]
    install_sse(monkeypatch, gemini, [events])
    assert collect(p) == "x"


def test_gemini_computer_use_malformed_events(monkeypatch):
    p = GeminiComputerUseProvider(api_key="k")
    install_sse(monkeypatch, gemini_computer_use, [[{"error": "boom"}]])
    with pytest.raises(ProviderError):
        collect(p)
    p2 = GeminiComputerUseProvider(api_key="k")
    install_sse(monkeypatch, gemini_computer_use, [[{"candidates": "x"}]])
    with pytest.raises(ProviderError):
        collect(p2)
    p3 = GeminiComputerUseProvider(api_key="k")
    install_sse(monkeypatch, gemini_computer_use, [[{"error": {"status": "UNAVAILABLE", "code": 503}}]])
    with pytest.raises(ProviderError) as exc:
        collect(p3)
    assert exc.value.status == 503


# --------------------------------------------------- 400 retry hygiene
def test_compatible_permanent_400_does_not_retry(monkeypatch):
    p = OpenAICompatibleProvider("m", None, "http://127.0.0.1:9/v1")
    calls = install_sse(
        monkeypatch,
        openai_compatible,
        [ProviderError("HTTP 400 from local: model not found", status=400)],
    )
    with pytest.raises(ProviderError):
        collect(p)
    assert len(calls) == 1


def test_compatible_clamps_too_large_max_tokens(monkeypatch):
    p = OpenAICompatibleProvider("m", None, "http://127.0.0.1:9/v1")
    calls = install_sse(
        monkeypatch,
        openai_compatible,
        [
            ProviderError("HTTP 400 from local: max_tokens is too large", status=400),
            [{"choices": [{"delta": {"content": "ok"}}]}],
        ],
    )
    assert collect(p, max_tokens=999999) == "ok"
    assert calls[0]["max_tokens"] == 999999
    assert calls[1]["max_tokens"] == 4096 and "max_completion_tokens" not in calls[1]


def test_compatible_rejected_max_completion_tokens_restores_capped_max_tokens(monkeypatch):
    p = OpenAICompatibleProvider("m", None, "http://127.0.0.1:9/v1")
    calls = install_sse(
        monkeypatch,
        openai_compatible,
        [
            ProviderError("HTTP 400 from local: unsupported parameter max_tokens", status=400),
            ProviderError("HTTP 400 from local: max_completion_tokens is not supported", status=400),
            [{"choices": [{"delta": {"content": "ok"}}]}],
        ],
    )
    assert collect(p, max_tokens=9999) == "ok"
    assert calls[1]["max_completion_tokens"] == 9999
    assert calls[2]["max_tokens"] == 4096 and "max_completion_tokens" not in calls[2]
