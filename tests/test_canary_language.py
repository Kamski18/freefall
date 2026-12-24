"""Use the configured language for each utterance, including on a warm model."""

import asyncio
import sys
from unittest.mock import MagicMock

import pytest

from freefall.audio import local_speech
from freefall.audio.stt import make_stt
from freefall.config import Config

CANARY = "canary:180m-flash"
PCM = bytes(6400)


@pytest.fixture
def runtime(monkeypatch):
    # A long enough wave for the recognizer, without the optional ONNX dependencies.
    numpy = MagicMock()
    wave = numpy.frombuffer.return_value.astype.return_value.__truediv__.return_value
    wave.__len__.return_value = len(PCM) // 2
    asr = MagicMock()
    asr.load_model.return_value.recognize.return_value = "test"
    monkeypatch.setitem(sys.modules, "numpy", numpy)
    monkeypatch.setitem(sys.modules, "onnx_asr", asr)
    monkeypatch.setitem(sys.modules, "onnxruntime", MagicMock())
    monkeypatch.setattr(local_speech, "_model", None)
    monkeypatch.setattr(local_speech, "problem", lambda _: None)
    monkeypatch.setenv("FREEFALL_SPEECH_LANGUAGE", "en")
    return asr


def recognize(spec, code):
    stt = make_stt(spec, Config(stt_language=code))
    return asyncio.run(stt.transcribe(PCM, local_speech.RATE))


@pytest.mark.parametrize(
    "code,expected", [("fr-FR", "fr"), ("ES", "es"), ("de_DE", "de"), ("auto", "en"), ("ja", "en")]
)
def test_canary_uses_supported_language_or_system_default(runtime, code, expected):
    assert recognize(CANARY, code) == "test"
    assert runtime.load_model.return_value.recognize.call_args.kwargs["language"] == expected


def test_preloaded_model_does_not_keep_another_requests_language(runtime):
    local_speech._run(CANARY, None)
    for code in ("fr", "es", "", "fr"):
        recognize(CANARY, code)
    assert runtime.load_model.call_count == 1
    calls = runtime.load_model.return_value.recognize.call_args_list
    assert [call.kwargs["language"] for call in calls] == ["fr", "es", "en", "fr"]


def test_parakeet_keeps_its_own_language_detection(runtime):
    recognize("parakeet:v3", "fr")
    assert "language" not in runtime.load_model.return_value.recognize.call_args.kwargs


@pytest.mark.parametrize("spec", ["whisper:small", "whisper:turbo"])
def test_whisper_uses_the_configured_language_and_defaults_to_english(runtime, spec):
    recognize(spec, "")
    assert runtime.load_model.return_value.recognize.call_args.kwargs["language"] == "en"
    recognize(spec, "fr-FR")
    assert runtime.load_model.return_value.recognize.call_args.kwargs["language"] == "fr"
    recognize(spec, "xx")  # not a Whisper language: keeps the default
    assert runtime.load_model.return_value.recognize.call_args.kwargs["language"] == "en"


def test_whisper_decoding_is_capped_for_short_audio(runtime):
    """Noise made Whisper decode to its 448-token limit (about 16 s): the cap
    keeps the decoder work in line with the audio length instead."""
    orig = MagicMock(name="decode")
    runtime.load_model.return_value.asr._decoding = orig
    assert recognize("whisper:small", "") == "test"
    bounded = runtime.load_model.return_value.asr._decoding
    bounded("f", "t", 448)
    # PCM is 0.2 s at 16 kHz: 16 + 8 * 0.2 = 17 tokens, far under 448.
    assert orig.call_args.args == ("f", "t", 17)
    bounded("f", "t", 3)  # the language-detection step keeps its own 3-token cap
    assert orig.call_args.args == ("f", "t", 3)
