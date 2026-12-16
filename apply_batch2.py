#!/usr/bin/env python3
"""Freefall batch-2 patch: Windows `open "Name"`. Run from the repo root.

    python apply_batch2.py

Needs launch_win.py next to this script, and apply_batch1.py already applied.
  - installs src/freefall/act/launch_win.py
  - src/freefall/act/executor.py: runs `open` on Windows, announces supports_open
  - src/freefall/brain/loop.py: offers `open` to the planner when the executor supports it
Every edit must match exactly once or nothing is written. Backups: *.bak.
"""

from __future__ import annotations

import pathlib
import shutil
import sys

EXECUTOR_EDITS = [
    (
        r'''import asyncio
from copy import deepcopy
''',
        r'''import asyncio
import sys
from copy import deepcopy
''',
    ),
    (
        r'''        if cmd.verb == "open" and self.live:
''',
        r'''        if cmd.verb == "open" and sys.platform == "win32":
            return await self._open_windows(cmd, res)
        if cmd.verb == "open" and self.live:
''',
    ),
    (
        r'''    async def _post_events(self, res: ExecResult) -> None:
''',
        r'''    @property
    def supports_open(self) -> bool:
        """This executor runs `open "Name"` itself (Windows), so the planner may use it."""
        return sys.platform == "win32"

    async def _open_windows(self, cmd: Command, res: ExecResult) -> ExecResult:
        """open "Name": switch to the app if it runs, else launch it. Dry-run only resolves the name."""
        from . import launch_win

        if self.killswitch.stopped:
            res.error = "stopped by kill switch"
            return res
        # Resolving can take about a second (Start-menu search): keep the event loop free.
        outcome = await asyncio.get_running_loop().run_in_executor(
            None, launch_win.open_target, cmd.args["text"], not self.live
        )
        res.error = outcome.error
        res.posted_t = self.clock.now()
        res.injected = self.live and outcome.error is None
        return res

    async def _post_events(self, res: ExecResult) -> None:
''',
    ),
]

LOOP_EDITS = [
    (
        r'''            can_open=self.cfg.can_open,
            draw=self.cfg.draw,
''',
        r'''            can_open=self._can_open(),
            draw=self.cfg.draw,
''',
    ),
    (
        r'''                can_open = self.cfg.can_open or (
''',
        r'''                can_open = self._can_open() or (
''',
    ),
    (
        r'''    def _front_matches(self, opened: str) -> bool | None:
''',
        r'''    def _can_open(self) -> bool:
        """May the planner write open "Name"? Configured, or the executor does it itself."""
        return self.cfg.can_open or bool(getattr(self.executor, "supports_open", False))

    def _front_matches(self, opened: str) -> bool | None:
''',
    ),
]

TARGETS = {
    "src/freefall/act/executor.py": ("_open_windows", EXECUTOR_EDITS),
    "src/freefall/brain/loop.py": ("def _can_open", LOOP_EDITS),
}


def patched(path: pathlib.Path, sentinel: str, edits: list[tuple[str, str]]) -> tuple[bytes, bytes] | None:
    raw = path.read_bytes()
    crlf = b"\r\n" in raw
    text = raw.decode("utf-8").replace("\r\n", "\n")
    if sentinel in text:
        print(f"{path.name}: already patched, skipping")
        return None
    for n, (old, new) in enumerate(edits, 1):
        found = text.count(old)
        if found != 1:
            sys.exit(
                f"{path}: edit {n} matches {found} times (needs exactly 1). Nothing was written.\n"
                f"First line of the text it looks for: {old.splitlines()[0]!r}"
            )
        text = text.replace(old, new)
    out = text.replace("\n", "\r\n") if crlf else text
    return raw, out.encode("utf-8")


def main() -> None:
    here = pathlib.Path(__file__).resolve().parent
    root = pathlib.Path.cwd()
    source = here / "launch_win.py"
    if not source.exists():
        sys.exit("launch_win.py must be in the same folder as this script.")
    loop = root / "src/freefall/brain/loop.py"
    if not loop.exists():
        sys.exit("Run this from the repo root (the folder with src\\freefall).")
    if "_windows_foreground" not in loop.read_text(encoding="utf-8"):
        sys.exit("Apply batch 1 first: python apply_batch1.py")
    work: list[tuple[pathlib.Path, bytes, bytes]] = []
    for rel, (sentinel, edits) in TARGETS.items():
        path = root / rel
        if not path.exists():
            sys.exit(f"{rel} not found. Run this from the repo root.")
        result = patched(path, sentinel, edits)
        if result:
            work.append((path, *result))
    dest = root / "src/freefall/act/launch_win.py"
    if dest.exists() and dest.read_bytes() != source.read_bytes():
        shutil.copyfile(dest, dest.with_suffix(".py.bak"))
    shutil.copyfile(source, dest)
    print(f"installed {dest.relative_to(root)}")
    for path, old, new in work:
        path.with_suffix(path.suffix + ".bak").write_bytes(old)
        path.write_bytes(new)
        print(f"patched {path.relative_to(root)} (backup: {path.name}.bak)")
    print("done. Check with: python -m py_compile src/freefall/act/launch_win.py src/freefall/act/executor.py src/freefall/brain/loop.py")


if __name__ == "__main__":
    main()
