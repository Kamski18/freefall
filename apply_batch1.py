#!/usr/bin/env python3
"""Freefall batch-1 patch: run from the repo root.

    python apply_batch1.py

Edits src/freefall/brain/prompt.py and src/freefall/brain/loop.py in place.
Every edit must match exactly once, or nothing is written. Backups are saved
next to each file as *.bak. Line endings (LF or CRLF) are preserved.
"""

from __future__ import annotations

import pathlib
import sys

# Text only this patch adds, per file (a plain word like can_open already exists in loop.py).
SENTINELS = {
    "src/freefall/brain/prompt.py": "OPEN_COMMAND_LINE_WINDOWS",
    "src/freefall/brain/loop.py": "_windows_foreground",
}

# --------------------------------------------------------------------------- prompt.py
PROMPT_EDITS = [
    # 1. New rules for every platform: no relaunching, no "just to be sure" presses, no guessing a chooser.
    (
        r'''- Click the center of targets. Never guess coordinates outside the screenshot.
''',
        r'''- Click the center of targets. Never guess coordinates outside the screenshot.
- Never launch an app that "Confirmed commands" shows you already launched. If its window is not on screen yet it may still be starting: write wait 1500 and end the turn.
- Never press return, or repeat an earlier command, just to be sure. Act only on what the latest screenshot shows.
- If an app asks you to choose something the user did not name (a vault, profile, account or file), do not guess: write say "..." naming the choices, and stop.
''',
    ),
    # 2. Windows wording for `open "Name"`.
    (
        r'''# Background mode acts inside one app at a time without the user's focus or
''',
        r'''# Windows: the same `open "Name"` command, when the executor supports it
# (BrainConfig.can_open). It replaces the Start-menu route.
_WINDOWS_START_LINE = (
    "- Press win to open Start, ctrl+l for the browser address bar, ctrl+t for a new tab and alt+tab to switch apps."
)
_WINDOWS_OPEN_LINES = """- To open an app or a folder, or to switch to an app, write open "Name" (open "Chrome", open "Notepad", open "Downloads"). Do not use the Start menu (press win) for that.
- Prefer keyboard shortcuts inside an app: ctrl+l focuses a browser address bar, ctrl+t opens a new tab, ctrl+n a new window or document, alt+tab switches apps."""
OPEN_COMMAND_LINE_WINDOWS = 'open "Name"               (open an app or folder, or switch to an app: open "Chrome")\n'

# Background mode acts inside one app at a time without the user's focus or
''',
    ),
    # 3. system_prompt() takes can_open.
    (
        r'''    app_client: bool = False,
    draw: bool = True,
''',
        r'''    app_client: bool = False,
    can_open: bool = False,
    draw: bool = True,
''',
    ),
    # 4. ...and uses it on Windows.
    (
        r'''        prompt = prompt.replace(_MAC_SPOTLIGHT_LINE, _MAC_OPEN_LINES).replace(
            "wait MS ", OPEN_COMMAND_LINE + "wait MS ", 1
        )
''',
        r'''        prompt = prompt.replace(_MAC_SPOTLIGHT_LINE, _MAC_OPEN_LINES).replace(
            "wait MS ", OPEN_COMMAND_LINE + "wait MS ", 1
        )
    elif can_open and not guide and platform == "windows":
        prompt = prompt.replace(_WINDOWS_START_LINE, _WINDOWS_OPEN_LINES).replace(
            "wait MS ", OPEN_COMMAND_LINE_WINDOWS + "wait MS ", 1
        )
''',
    ),
]

# --------------------------------------------------------------------------- loop.py
LOOP_EDITS = [
    # 1. A folder opens in Explorer on Windows (Finder on macOS).
    (
        r'''    return bool(a and b) and (a in b or b in a or b == "finder")''',
        r'''    return bool(a and b) and (a in b or b in a or b in ("finder", "explorer"))''',
    ),
    # 2. The foreground window on Windows, asked from the OS (module level).
    (
        r'''class Brain:
    def __init__(
''',
        r'''def _windows_foreground() -> tuple[str, str] | None:
    """(program name, window title) of the foreground window on Windows.

    None off Windows or when the OS will not say. Never raises."""
    if sys.platform != "win32":
        return None
    try:
        import ctypes
        import os
        from ctypes import wintypes

        user32 = ctypes.WinDLL("user32", use_last_error=True)
        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        user32.GetForegroundWindow.restype = wintypes.HWND
        user32.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
        user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
        kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
        kernel32.OpenProcess.restype = wintypes.HANDLE
        kernel32.QueryFullProcessImageNameW.argtypes = [
            wintypes.HANDLE,
            wintypes.DWORD,
            wintypes.LPWSTR,
            ctypes.POINTER(wintypes.DWORD),
        ]
        kernel32.CloseHandle.argtypes = [wintypes.HANDLE]

        hwnd = user32.GetForegroundWindow()
        if not hwnd:
            return None
        buf = ctypes.create_unicode_buffer(512)
        user32.GetWindowTextW(hwnd, buf, 512)
        title = buf.value
        pid = wintypes.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
        exe = ""
        handle = kernel32.OpenProcess(0x1000, False, pid.value)  # PROCESS_QUERY_LIMITED_INFORMATION
        if handle:
            try:
                size = wintypes.DWORD(1024)
                path = ctypes.create_unicode_buffer(1024)
                if kernel32.QueryFullProcessImageNameW(handle, 0, path, ctypes.byref(size)):
                    exe = os.path.splitext(os.path.basename(path.value))[0]
            finally:
                kernel32.CloseHandle(handle)
        return exe, title
    except Exception:
        return None


class Brain:
    def __init__(
''',
    ),
    # 3. BrainConfig.can_open
    (
        r'''    app_client: bool = False
    # Background mode:''',
        r'''    app_client: bool = False
    # The executor can `open "Name"` (any platform): the planner prompt offers
    # it instead of the Start menu or Spotlight.
    can_open: bool = False
    # Background mode:''',
    ),
    # 4. Background-mode refusal feedback mentions open when it exists.
    (
        r'''                can_open = self.cfg.app_client and resolve_platform(self.cfg.platform) == "macos"
''',
        r'''                can_open = self.cfg.can_open or (
                    self.cfg.app_client and resolve_platform(self.cfg.platform) == "macos"
                )
''',
    ),
    # 5. After `open "X"` ran: wait until X is in front, so the next screenshot shows it.
    (
        r'''        if cmd.verb == "open" and res.error is None:
            self._opened = cmd.args["text"]
''',
        r'''        if cmd.verb == "open" and res.error is None:
            self._opened = cmd.args["text"]
            await self._wait_front(self._opened)
''',
    ),
    # 6. The planner prompt gets can_open.
    (
        r'''            app_client=self.cfg.app_client,
            draw=self.cfg.draw,
''',
        r'''            app_client=self.cfg.app_client,
            can_open=self.cfg.can_open,
            draw=self.cfg.draw,
''',
    ),
    # 7. Front-app helpers: real on Windows, and the app check that uses them.
    (
        r'''    def frontmost_app(self) -> str | None:
        """The frontmost app's name, when the client reports it (None: unknown)."""
        return None

    def _app_check(self) -> str | None:
        """After `open "X"`: why the screen does not show X in front, or None.
        Unknown (no report, dry run) is None: step_done still judges the frame.
        Only where `open` activates the app (Drive). Background opens it
        without bringing it forward, so another app in front is normal there."""
        if self._opened is None or self.cfg.dry_run or self.cfg.background:
            return None
        front = self.frontmost_app()
        if not front or same_app(self._opened, front):
            return None
        return f'"{self._opened}" is not in front (the frontmost app is "{front}")'
''',
        r'''    def frontmost_app(self) -> str | None:
        """The frontmost app's name when known (None: unknown). A client that
        reports it overrides this; on Windows the brain asks the OS itself."""
        fg = _windows_foreground()
        if fg is None:
            return None
        exe, title = fg
        return exe or title or None

    def frontmost_title(self) -> str | None:
        """Title of the frontmost window when known. Only this machine's own
        window: a client that overrides frontmost_app reports its own."""
        if type(self).frontmost_app is not Brain.frontmost_app:
            return None
        fg = _windows_foreground()
        if fg is None:
            return None
        return fg[1] or None

    def _front_matches(self, opened: str) -> bool | None:
        """Is `opened` the app in front? None when the front app is unknown."""
        front = self.frontmost_app()
        if not front:
            return None
        if same_app(opened, front):
            return True
        title = self.frontmost_title()
        want = opened.strip().lower().removesuffix(".app").strip()
        return bool(title and want and want in title.lower())

    def _app_check(self) -> str | None:
        """After `open "X"`: why the screen does not show X in front, or None.
        Unknown (no report, dry run) is None: step_done still judges the frame.
        Only where `open` activates the app (Drive). Background opens it
        without bringing it forward, so another app in front is normal there."""
        if self._opened is None or self.cfg.dry_run or self.cfg.background:
            return None
        if self._front_matches(self._opened) is not False:
            return None
        return f'"{self._opened}" is not in front (the frontmost app is "{self.frontmost_app()}")'

    async def _wait_front(self, name: str, timeout: float = 5.0) -> None:
        """After `open "name"` ran: wait (bounded) until that app is in front,
        so the next screenshot shows the app and not the screen before it
        started. A planner that sees the old screen launches the app again."""
        if self.cfg.dry_run or self.cfg.background:
            return
        if self._front_matches(name) is None:
            return  # the front app is not reported: nothing to wait for
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline and not self.killswitch.stopped:
            if self._front_matches(name):
                self.print(f'  "{name}" is in front')
                return
            await asyncio.sleep(0.2)
        self.print(f'  "{name}" is not in front after {timeout:.0f} s')
        self.feedback.append(
            f'open "{name}" ran, but the app is not in front yet. It may still be starting: '
            "wait 2000 and look again. Do not launch it a second time."
        )

    def _task_is_just_open(self) -> bool:
        """Is the whole task `open <app>`? Uses the instant-command grammar."""
        try:
            from .. import instant  # lazy: instant imports commands and act.keys

            intent = instant.match(self.task, platform=self.cfg.platform)
        except Exception:
            return False
        return intent is not None and intent.kind == "open"

    def _open_confirmed(self) -> bool:
        """The task was only `open X` and X is in front: nothing left to judge,
        so no model or decider guess is needed."""
        if self._opened is None or self.cfg.dry_run or self.cfg.background:
            return False
        if self._front_matches(self._opened) is not True:
            return False
        return self._task_is_just_open()
''',
    ),
    # 8. early step_done: the open check settles it without the decider.
    (
        r'''        if self._app_check():
            return 0.0
''',
        r'''        if self._app_check():
            return 0.0
        if self._open_confirmed():
            self.print(f'"{self._opened}" is in front: the open task is complete')
            return 0.95
''',
    ),
    # 9. ...and the model's own `done`.
    (
        r'''            self.feedback.append(f"You wrote done, but {why}. Check the screen and continue, or say what went wrong.")
            return 0.0
''',
        r'''            self.feedback.append(f"You wrote done, but {why}. Check the screen and continue, or say what went wrong.")
            return 0.0
        if self._open_confirmed():
            self.print(f'"{self._opened}" is in front: the open task is complete')
            return 0.95
''',
    ),
]

TARGETS = {
    "src/freefall/brain/prompt.py": PROMPT_EDITS,
    "src/freefall/brain/loop.py": LOOP_EDITS,
}


def patched(path: pathlib.Path, rel: str, edits: list[tuple[str, str]]) -> tuple[bytes, bytes] | None:
    raw = path.read_bytes()
    crlf = b"\r\n" in raw
    text = raw.decode("utf-8").replace("\r\n", "\n")
    if SENTINELS[rel] in text:
        print(f"{path}: already patched, skipping")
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
    root = pathlib.Path.cwd()
    work: list[tuple[pathlib.Path, bytes, bytes]] = []
    for rel, edits in TARGETS.items():
        path = root / rel
        if not path.exists():
            sys.exit(f"{rel} not found. Run this from the repo root (the folder with src\\freefall).")
        result = patched(path, rel, edits)
        if result:
            work.append((path, *result))
    for path, old, new in work:
        path.with_suffix(path.suffix + ".bak").write_bytes(old)
        path.write_bytes(new)
        print(f"patched {path.relative_to(root)} (backup: {path.name}.bak)")
    if work:
        print("done. Check with: python -m py_compile src/freefall/brain/loop.py src/freefall/brain/prompt.py")


if __name__ == "__main__":
    main()
