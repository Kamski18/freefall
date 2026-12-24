"""What a push-to-talk recording asks for, before anything is planned.

  heard_speech(pcm, rate)   False for silence: nothing is transcribed (or sent
                            to a cloud speech service) for a recording without
                            a single loud enough moment
  clean_transcript(text)    drops the non-speech tags speech-to-text writes for
                            noise ("[BLANK_AUDIO]", "(coughing)", "[gunshot]", "♪")
  is_stop(text)             True when the whole utterance is a stop word
                            ("stop", "arrête", "توقف" ...): the session stops
                            the running task instead of starting a new one

Stop words are whole utterances only, so "stop the timer" stays a task.
"""

from __future__ import annotations

import array
import re
import sys
import unicodedata

from .vad import rms_dbfs

# Quieter than this in every 30 ms window: digital or near silence. Far below
# speech from any microphone (about -40 to -15 dBFS), so a quiet speaker
# still gets through; a noisy room does too and is left to the transcript check.
SILENCE_DBFS = -55.0
_WINDOW_S = 0.03


def heard_speech(pcm: bytes, rate: int) -> bool:
    step = max(2, int(rate * _WINDOW_S) * 2)
    return any(rms_dbfs(pcm[i : i + step]) > SILENCE_DBFS for i in range(0, len(pcm), step))


# [BLANK_AUDIO], [ Silence ], (coughs), (music), *laughs*, ♪ ... ♪
_TAGS = re.compile(r"\[[^\]]*\]|\([^)]*\)|\*[^*]*\*|[♪♫]+")


def clean_transcript(text: str) -> str:
    """The spoken words only; "" when the transcript holds nothing but noise tags."""
    words = _TAGS.sub(" ", text or "")
    if not any(unicodedata.category(ch)[0] in "LN" for ch in words):
        return ""
    return " ".join(words.split())


def _norm(text: str) -> str:
    """Lower case, no punctuation except ' and -, no combining marks (Arabic
    short vowels, decomposed accents), single spaces."""
    s = unicodedata.normalize("NFD", text.replace("’", "'").lower())
    s = "".join(
        " " if unicodedata.category(ch)[0] == "P" and ch not in "'-" else ch
        for ch in s
        if unicodedata.category(ch) != "Mn"
    )
    return " ".join(s.split()).strip(" '-")


_STOP_WORDS = {
    # English
    "stop",
    "stop it",
    "stop now",
    "stop that",
    "stop stop",
    "cancel",
    "cancel that",
    "cancel it",
    "abort",
    "halt",
    "never mind",
    "nevermind",
    "freeze",
    # French
    "arrête",
    "arrete",
    "arrêtez",
    "arretez",
    "arrête-toi",
    "arrête toi",
    "arrête ça",
    "stoppe",
    "annule",
    "annuler",
    # Spanish, Portuguese
    "para",
    "pare",
    "detente",
    "alto",
    "cancela",
    "basta",
    "parar",
    # German
    "stopp",
    "abbrechen",
    "aufhören",
    "hör auf",
    # Arabic (with and without the article and hamza forms)
    "توقف",
    "وقف",
    "قف",
    "أوقف",
    "اوقف",
    "كفى",
    "إلغاء",
    "الغاء",
    "ألغ",
    "الغ",
    # Hindi, Chinese, Japanese, Korean, Russian
    "रुको",
    "बंद करो",
    "रुक जाओ",
    "停",
    "停止",
    "停下",
    "别动",
    "取消",
    "止めて",
    "やめて",
    "ストップ",
    "止まれ",
    "멈춰",
    "그만",
    "정지",
    "стоп",
    "остановись",
    "хватит",
    "отмена",
}
_STOP_WORDS = {_norm(w) for w in _STOP_WORDS}
_POLITE = r"hey|ok|okay|please|freefall|s'il te plait|por favor|bitte|من فضلك"
_LEAD = re.compile(rf"^(?:(?:{_POLITE})\s+)+")
_TRAIL = re.compile(rf"(?:\s+(?:{_POLITE}))+$")


def is_stop(text: str) -> bool:
    s = _norm(clean_transcript(text))
    s = _TRAIL.sub("", _LEAD.sub("", s)).strip()
    if s in _STOP_WORDS:
        return True
    # "stop, stop" / "arrête arrête"
    parts = s.split()
    return len(parts) in (2, 3) and len(set(parts)) == 1 and parts[0] in _STOP_WORDS


_YES_WORDS = {
    "yes",
    "yeah",
    "yep",
    "yup",
    "ok",
    "okay",
    "sure",
    "confirm",
    "confirmed",
    "approve",
    "approved",
    "allow",
    "do it",
    "go ahead",
    "go",
    "now",
    "run it",
    "send it",
}
_NO_WORDS = {
    "no",
    "nope",
    "cancel",
    "deny",
    "denied",
    "don't",
    "do not",
    "not now",
    "reject",
    "refuse",
}
_YES_WORDS = {_norm(w) for w in _YES_WORDS}
_NO_WORDS = {_norm(w) for w in _NO_WORDS}


def _answer_word(text: str, words: set[str]) -> bool:
    s = _TRAIL.sub("", _LEAD.sub("", _norm(clean_transcript(text)))).strip()
    return s in words


def is_yes(text: str) -> bool:
    """True when the utterance answers yes to a pending confirmation."""
    if _answer_word(text, _YES_WORDS):
        return True
    # "Yes, do it" / "ok go ahead": a leading yes plus a yes phrase.
    s = _TRAIL.sub("", _LEAD.sub("", _norm(clean_transcript(text)))).strip()
    parts = s.split()
    return (
        bool(parts)
        and parts[0] in {"yes", "yeah", "yep", "yup", "ok", "okay", "sure", "confirm"}
        and (len(parts) == 1 or " ".join(parts[1:]) in _YES_WORDS)
    )


def is_no(text: str) -> bool:
    """True when the utterance answers no to a pending confirmation."""
    return _answer_word(text, _NO_WORDS)


# A finger snap: one loud burst under 35 ms, with quiet around it in the
# chunk. Speech, music and typing are longer or quieter than this.
SNAP_PEAK = 9000  # of 32767
SNAP_BURST_MS = (1.5, 35.0)


def is_snap(pcm: bytes, rate: int = 24000) -> bool:
    """True for a sharp hand snap in one PCM16 chunk."""
    n = len(pcm) // 2
    if n < max(1, int(rate * 0.02)):
        return False
    samples = array.array("h")
    samples.frombytes(pcm[: n * 2])
    if sys.byteorder == "big":
        samples.byteswap()
    peak = max(max(samples), -min(samples))
    if peak < SNAP_PEAK:
        return False
    loud = int(peak * 0.35)
    quiet = int(peak * 0.10)
    runs: list[int] = []
    run = 0
    for s in samples:
        if abs(s) >= loud:
            run += 1
        else:
            if run:
                runs.append(run)
                run = 0
    if run:
        runs.append(run)
    if not runs:
        return False
    span_ms = max(runs) * 1000.0 / rate
    if not SNAP_BURST_MS[0] <= span_ms <= SNAP_BURST_MS[1]:
        return False
    if sum(runs) * 1000.0 / rate > SNAP_BURST_MS[1]:
        return False
    calm = sum(1 for s in samples if abs(s) < quiet)
    return calm >= n * 0.45


# English action verbs a spoken request starts with. Always-on wake mode uses
# this so room talk, other languages and unclear transcripts start nothing.
_COMMAND_VERBS = {
    "open",
    "close",
    "click",
    "double",
    "drag",
    "scroll",
    "type",
    "press",
    "hold",
    "release",
    "move",
    "take",
    "screenshot",
    "capture",
    "make",
    "go",
    "back",
    "forward",
    "reload",
    "refresh",
    "new",
    "find",
    "search",
    "google",
    "show",
    "hide",
    "play",
    "pause",
    "mute",
    "unmute",
    "volume",
    "turn",
    "zoom",
    "copy",
    "cut",
    "paste",
    "select",
    "delete",
    "remove",
    "add",
    "create",
    "save",
    "send",
    "write",
    "read",
    "put",
    "set",
    "start",
    "launch",
    "switch",
    "minimize",
    "maximize",
    "focus",
    "wait",
    "check",
    "look",
    "use",
    "download",
    "upload",
    "install",
    "enable",
    "disable",
    "clear",
    "undo",
    "redo",
    "tap",
    "hit",
    "choose",
    "pick",
    "change",
    "buy",
    "order",
    "book",
    "call",
    "email",
    "reply",
    "like",
    "follow",
    "share",
    "post",
    "fill",
    "enter",
    "submit",
    "log",
    "sign",
    "ask",
    "tell",
    "translate",
    "summarize",
    "stop",
    "cancel",
    "abort",
    "halt",
    "freeze",
}
_ASK_PREFIX = re.compile(r"^(?:(?:please|hey|ok|okay|can you|could you|would you|will you)\s+)+")
_SOLO_COMMANDS = {
    "mute",
    "unmute",
    "undo",
    "redo",
    "reload",
    "refresh",
    "screenshot",
    "capture",
    "stop",
    "cancel",
    "abort",
}


def is_command(text: str) -> bool:
    """True for a clear English command: ASCII words that start with an action
    verb ("open Chrome", "click the button"). False for other languages,
    gibberish, small talk and unclear one-word requests."""
    s = _TRAIL.sub("", _LEAD.sub("", _norm(clean_transcript(text)))).strip()
    if not s or any(ord(ch) > 127 for ch in s):
        return False
    words = _ASK_PREFIX.sub("", s).split()
    if not words or words[0] not in _COMMAND_VERBS:
        return False
    return len(words) > 1 or words[0] in _SOLO_COMMANDS


def _close_word(got: str, want: str) -> bool:
    """True when `got` is the spoken wake name `want`: exact, a possessive
    ("jarvis's"), or one letter off ("jervis", "harvis"), as speech-to-text
    often writes a name it does not know. Short names stay exact."""
    if got == want:
        return True
    if len(want) < 4:
        return False
    base = got.split("'", 1)[0]
    if base == want:
        return True
    if abs(len(base) - len(want)) > 1:
        return False
    if len(base) == len(want):
        diff = [k for k in range(len(want)) if base[k] != want[k]]
        if len(diff) == 1:
            return True
        # One swapped pair ("javris") is one mishearing too.
        return (
            len(diff) == 2
            and diff[1] == diff[0] + 1
            and base[diff[0]] == want[diff[1]]
            and base[diff[1]] == want[diff[0]]
        )
    short, long_ = (base, want) if len(base) < len(want) else (want, base)
    i = j = 0
    skipped = False
    while i < len(short) and j < len(long_):
        if short[i] == long_[j]:
            i += 1
            j += 1
        elif skipped:
            return False
        else:
            skipped = True
            j += 1
    return True


def is_request(text: str) -> bool:
    """True when `text` holds at least one real word (two letters or more)
    after noise tags are removed. Used once the wake name was heard: from then
    on everything the user says is heard, not only strict command verbs."""
    return any(sum(ch.isalpha() for ch in w) >= 2 for w in clean_transcript(text).split())


def wake_remainder(text: str, name: str) -> str | None:
    """The words after the wake name in `text`, or None when the name is not
    said. "" when the name is the whole utterance. Punctuation, case and
    accents are ignored when looking for the name; small mishearings one letter
    off are accepted too; the words after it keep their original form."""
    want = _norm(name).split()
    if not want:
        return None
    tokens = clean_transcript(text).split()
    # Each spoken token can hold several normalized words ("hey,jarvis" or
    # Arabic particles): flat keeps (word, token index).
    flat = [(w, i) for i, t in enumerate(tokens) for w in _norm(t).split()]
    words = [w for w, _ in flat]
    n = len(want)
    for i in range(0, len(words) - n + 1):
        if all(_close_word(words[i + k], want[k]) for k in range(n)):
            last = flat[i + n - 1][1]
            extra = flat[i + n][0] if i + n < len(flat) and flat[i + n][1] == last else ""
            rest = tokens[last + 1 :]
            return " ".join(([extra] if extra else []) + rest)
    return None
