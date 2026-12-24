"""Standing voice rules stored between sessions.

A rule like "from now on, send the email whenever I snap my finger" is kept in
~/.config/freefall/triggers.json. The wake loop reads it when it hears a snap.
"""

from __future__ import annotations

import json
import os
import re
from pathlib import Path


def rules_path() -> Path:
    return Path.home() / ".config" / "freefall" / "triggers.json"


def parse_snap_rule(text: str) -> str | None:
    """The action in a standing snap rule, or None."""
    s = " ".join(text.strip().lower().split()).strip(" .!,")
    if "snap" not in s or "finger" not in s:
        return None
    m = re.match(
        r"^(?:from now on|from now)\s*,?\s+(.+?)\s+(?:whenever|every\s*time|when)\s+i\s+snap\b",
        s,
    )
    if m:
        action = m.group(1)
    else:
        m = re.match(r"^(?:whenever|every\s*time|when)\s+i\s+snap\b[^,]*[, ]+(.+)$", s)
        if m:
            action = m.group(1)
        else:
            m = re.match(r"^(.+?)\s+(?:whenever|every\s*time|when)\s+i\s+snap\b", s)
            if not m:
                return None
            action = m.group(1)
    action = re.sub(r"^(?:please\s+)?(?:can you\s+|could you\s+)", "", action.strip(" ,.!"))
    return action.strip(" ,.!") or None


def load_snap() -> str | None:
    try:
        data = json.loads(rules_path().read_text("utf-8"))
    except Exception:
        return None
    rows = data.get("rules") if isinstance(data, dict) else None
    if not isinstance(rows, list):
        return None
    for row in rows:
        if (
            isinstance(row, dict)
            and row.get("trigger") == "snap"
            and isinstance(row.get("action"), str)
            and row["action"].strip()
        ):
            return row["action"].strip()
    return None


def save_snap(action: str) -> None:
    p = rules_path()
    p.parent.mkdir(parents=True, exist_ok=True)
    rules: list = []
    try:
        data = json.loads(p.read_text("utf-8"))
        if isinstance(data, dict) and isinstance(data.get("rules"), list):
            rules = [r for r in data["rules"] if isinstance(r, dict) and r.get("trigger") != "snap"]
    except Exception:
        pass
    rules.append({"trigger": "snap", "action": action})
    tmp = p.with_suffix(".tmp")
    tmp.write_text(json.dumps({"rules": rules}, ensure_ascii=False, indent=2), "utf-8")
    os.replace(tmp, p)
