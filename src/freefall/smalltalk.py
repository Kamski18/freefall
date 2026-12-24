"""Small talk answered locally: greetings, thanks and goodbyes need no model.

Without this, "hello" went to the configured model: slower than speaking it,
and a failure when the key has no credit or the service is down. The whole
utterance must be small talk; a request ("hello, open Notepad") goes to the
instant grammar or the model as before.
"""

from __future__ import annotations

import re

GREETING = "Hi! How can I help?"
HOW_ARE_YOU = "Doing well, thanks. What can I do for you?"
THANKS = "You're welcome."
BYE = "Goodbye."
WHO = "I'm Freefall, your assistant for this computer."
HELP = 'Ask me in plain words, for example "open Notepad" or "take a screenshot".'

_ADDRESS = ("there", "again", "everyone", "everybody", "friend", "buddy", "mate", "assistant")
_LEAD = {"ok", "okay", "well", "so", "um", "uh", "oh", "and", "then", "please"}
_GREETINGS = ("hi", "hello", "hey", "hiya", "howdy", "yo", "greetings", "hola")
_NAMES = ("jarvis", "freefall")


def _phrases() -> dict[str, str]:
    phrases: dict[str, str] = {}

    def add(reply: str, *variants: str) -> None:
        for variant in variants:
            phrases[variant] = reply

    for g in _GREETINGS:
        add(GREETING, g, *(f"{g} {a}" for a in ("there", "again", *_NAMES)))
    for g in ("good morning", "good afternoon", "good evening", "good day"):
        add(GREETING, g, f"{g} there", *(f"{g} {n}" for n in _NAMES))
    add(
        HOW_ARE_YOU,
        "how are you",
        "how are you doing",
        "how are you today",
        "how's it going",
        "how is it going",
        "how are things",
        "how have you been",
        "how do you do",
        "what's up",
        "whats up",
        "sup",
        "you okay",
        "you good",
    )
    add(
        THANKS,
        "thanks",
        "thank you",
        "thanks a lot",
        "thanks so much",
        "thank you so much",
        "thank you very much",
        "many thanks",
        "cheers",
        "appreciate it",
        "much appreciated",
        "thanks jarvis",
        "thank you jarvis",
        "thanks freefall",
    )
    add(
        BYE,
        "bye",
        "bye bye",
        "goodbye",
        "good bye",
        "see you",
        "see ya",
        "see you later",
        "see you soon",
        "good night",
        "goodnight",
        "farewell",
        "later",
        "bye jarvis",
    )
    add(WHO, "who are you", "what are you", "what's your name", "whats your name", "what is your name", "your name")
    add(HELP, "what can you do", "what can you do for me", "what do you do", "help me", "help")
    return phrases


_PHRASES = _phrases()
_TAGS = re.compile(r"\[[^\]]*\]|\([^)]*\)|\*[^*]*\*")
_WORD = re.compile(r"[a-z']+")


def _words(text: str) -> list[str]:
    return _WORD.findall(_TAGS.sub(" ", (text or "").lower().replace("\u2019", "'")))


def reply(text: str, wake_name: str = "") -> str | None:
    """The local answer to `text`, or None when it is not small talk."""
    words = _words(text)
    name = tuple(_words(wake_name))
    # The wake name often lands at either end ("hey Jarvis", "Jarvis, thank you").
    if name:
        for _ in range(2):
            if tuple(words[: len(name)]) == name:
                words = words[len(name) :]
            if tuple(words[-len(name) :]) == name:
                words = words[: -len(name)]
    while words and words[0] in _LEAD:
        words = words[1:]
    if words and words[-1] == "please":
        words = words[:-1]
    hit = _PHRASES.get(" ".join(words))
    if hit is None and words and words[-1] in _ADDRESS:
        hit = _PHRASES.get(" ".join(words[:-1]))
    return hit
