"""Weak-model and strict-server tolerances in the decider and provider layers."""

import asyncio

import httpx
import pytest

from freefall import catalog
from freefall.decide.base import Question
from freefall.decide.jev import JevDecider
from freefall.decide.openai_decisions import OpenAIDecisions
from freefall.decide.structured import StructuredDecider
from freefall.providers import anthropic, gemini, openai_compatible
from freefall.providers.anthropic import AnthropicProvider
from freefall.providers.base import Message, ProviderError, blip_delay
from freefall.providers.gemini import GeminiProvider
from freefall.providers.openai_compatible import OpenAICompatibleProvider

Q = Question("done", "predicate", "Is it done?")
CHOICE = Question("target", "choice", "Which?", ["Apply", "Cancel"])


class Reply:
    name = "fixture"

    def __init__(self, raw):
        self.raw = raw

    async def stream(self, messages, *, images=(), max_tokens=0):
        yield self.raw


def decide(raw, questions=(Q,)):
    return asyncio.run(StructuredDecider(Reply(raw)).decide(list(questions)))


def collect(provider, **kw):
    async def go():
        return "".join([c async for c in provider.stream([Message("user", "hi")], **kw)])

    return asyncio.run(go())


def install_sse(monkeypatch, module, responses):
    """Replace a provider module's sse_json with scripted events/errors."""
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


# ---------------------------------------------------------------- structured
def test_structured_tolerates_uppercase_fence_and_kind_case():
    raw = '```JSON\n{"answers": [{"name": "done", "type": "Predicate", "probability": 0.75}]}\n```'
    (answer,) = decide(raw)
    assert answer.probability == 0.75


def test_structured_tolerates_prose_case_and_trailing_commas():
    raw = (
        "Here is the decision:\n"
        '{"answers": [{"name": "target", "type": "Choice", "choice": " apply ", '
        '"probabilities": {"apply": 0.9, "cancel": 0.1},},],}'
    )
    (answer,) = decide(raw, (CHOICE,))
    assert answer.choice == "Apply"
    assert answer.probabilities == {"Apply": 0.9, "Cancel": 0.1}


# --------------------------------------------------------------- missing keys
def test_deciders_report_a_missing_key_without_network(monkeypatch):
    monkeypatch.delenv("TYPESAFE_API_KEY", raising=False)
    monkeypatch.delenv("OPENAI_API_KEY", raising=False)
    with pytest.raises(ProviderError, match="TYPESAFE_API_KEY"):
        asyncio.run(JevDecider().decide([Q]))
    with pytest.raises(ProviderError, match="OPENAI_API_KEY"):
        asyncio.run(OpenAIDecisions().decide([Q]))


# ---------------------------------------------------------- compatible server
def test_compatible_retries_without_a_rejected_optional_field(monkeypatch):
    provider = OpenAICompatibleProvider("m", None, "http://127.0.0.1:9/v1")
    calls = install_sse(
        monkeypatch,
        openai_compatible,
        [
            ProviderError("HTTP 400 from local: unknown field stream_options", status=400),
            [{"choices": [{"delta": {"content": "click 1 2\n"}}]}],
        ],
    )
    assert collect(provider) == "click 1 2\n"
    assert "stream_options" in calls[0] and "temperature" in calls[0]
    assert "stream_options" not in calls[1] and calls[1]["temperature"] == 0.2


def test_compatible_renames_max_tokens_and_marks_truncation(monkeypatch):
    provider = OpenAICompatibleProvider("m", None, "http://127.0.0.1:9/v1")
    calls = install_sse(
        monkeypatch,
        openai_compatible,
        [
            ProviderError("HTTP 400 from local: unsupported parameter max_tokens", status=400),
            [{"choices": [{"delta": {"content": "click 1 2\n"}, "finish_reason": "length"}]}],
        ],
    )
    assert collect(provider, max_tokens=123) == "click 1 2\n"
    assert "max_tokens" not in calls[1] and calls[1]["max_completion_tokens"] == 123
    assert provider.timing.truncated is True


# -------------------------------------------------------------- anthropic/gemini
def test_anthropic_marks_truncation_and_maps_error_status(monkeypatch):
    provider = AnthropicProvider("m", "k", "http://127.0.0.1:9")
    install_sse(
        monkeypatch,
        anthropic,
        [
            [
                {"type": "content_block_delta", "delta": {"type": "text_delta", "text": "x"}},
                {"type": "message_delta", "delta": {"stop_reason": "max_tokens"}, "usage": {"output_tokens": 5}},
                {"type": "message_stop"},
            ]
        ],
    )
    assert collect(provider) == "x"
    assert provider.timing.truncated is True and provider.timing.output_tokens == 5

    install_sse(monkeypatch, anthropic, [[{"type": "error", "error": {"type": "overloaded_error"}}]])
    with pytest.raises(ProviderError) as exc:
        collect(provider)
    assert exc.value.status == 529 and "overloaded_error" in str(exc.value)


def test_gemini_marks_truncation_and_maps_error_status(monkeypatch):
    provider = GeminiProvider("gemini-3.1-flash-lite", "k", "http://127.0.0.1:9")
    install_sse(
        monkeypatch,
        gemini,
        [[{"candidates": [{"content": {"parts": [{"text": "x"}]}, "finishReason": "MAX_TOKENS"}]}]],
    )
    assert collect(provider) == "x"
    assert provider.timing.truncated is True

    install_sse(
        monkeypatch,
        gemini,
        [[{"error": {"status": "RESOURCE_EXHAUSTED", "code": 429, "message": "quota"}}]],
    )
    with pytest.raises(ProviderError) as exc:
        collect(provider)
    assert exc.value.status == 429


# ------------------------------------------------------------------ misc
def test_catalog_skips_entries_with_unexpected_shapes():
    body = {
        "data": [
            {"id": "broken", "architecture": "not an object"},
            {
                "id": "good/model",
                "architecture": {"input_modalities": ["image"], "output_modalities": ["text"]},
                "supported_parameters": ["tools"],
            },
        ]
    }
    assert [m.id for m in catalog.parse("openrouter", body)] == ["good/model"]


@pytest.mark.parametrize("status", [408, 529])
def test_gateway_overload_is_a_blip(status):
    assert blip_delay(ProviderError(f"HTTP {status} from host", status=status)) == 1.0


def test_write_errors_count_as_network_blips():
    assert blip_delay(httpx.WriteError("broken pipe")) == 1.0
