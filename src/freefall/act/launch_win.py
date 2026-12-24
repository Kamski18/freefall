"""Windows `open "Name"`: switch to the app if it is running, else launch it.

No screenshots and no model: the name is resolved on this PC.

Order for an app name:
  1. a known folder ("Downloads") or an existing folder path -> Explorer
  2. a window of that app is already open -> bring it to the front
  3. a system tool (Notepad, Calculator, ...) -> launch it
  4. a Start-menu shortcut -> launch it
  5. a program registered under App Paths, or an .exe on PATH -> launch it
  6. everything Start knows (Get-StartApps, Store apps too) -> launch it

Only app names and folders are accepted. Never URLs, protocol links, paths to
programs or arguments: the name comes from a model that reads untrusted screen
text, so it must not be able to start arbitrary things.

The matching (make_plan) is pure and unit tested. The Win32 calls (SystemEnv)
only run on Windows.
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import time
from dataclasses import dataclass

# A name: letters, digits, spaces and a few harmless marks. No / \ : " < > | * ?
NAME_OK = re.compile(r"^[\w .'&+()#@!,-]{1,60}$")

FOLDERS = {
    "downloads": "shell:Downloads",
    "documents": "shell:Personal",
    "desktop": "shell:Desktop",
    "pictures": "shell:My Pictures",
    "music": "shell:My Music",
    "videos": "shell:My Video",
}

# System programs by their usual names. Fixed list, resolved in System32 or on PATH.
TOOLS = {
    "notepad": "notepad.exe",
    "calculator": "calc.exe",
    "calc": "calc.exe",
    "paint": "mspaint.exe",
    "command prompt": "cmd.exe",
    "cmd": "cmd.exe",
    "powershell": "powershell.exe",
    "windows terminal": "wt.exe",
    "terminal": "wt.exe",
    "task manager": "taskmgr.exe",
    "file explorer": "explorer.exe",
    "explorer": "explorer.exe",
    "control panel": "control.exe",
    "snipping tool": "snippingtool.exe",
    "settings": "ms-settings:",
}

# Spoken name -> the program's file name (for running windows and App Paths).
EXE_HINTS = {
    "google chrome": "chrome",
    "chrome": "chrome",
    "microsoft edge": "msedge",
    "edge": "msedge",
    "firefox": "firefox",
    "vs code": "code",
    "vscode": "code",
    "visual studio code": "code",
    "word": "winword",
    "microsoft word": "winword",
    "excel": "excel",
    "microsoft excel": "excel",
    "powerpoint": "powerpnt",
    "microsoft powerpoint": "powerpnt",
    "outlook": "outlook",
}

# Windows hosting a terminal: never matched by title ("freefall run ... open Obsidian").
TERMINALS = {"windowsterminal", "powershell", "pwsh", "cmd", "conhost", "openconsole", "wt"}

JUNK_WORDS = ("uninstall", "readme", "release notes", "license", "documentation", "help", "website", "manual")


@dataclass
class OpenResult:
    error: str | None = None
    how: str = ""


@dataclass
class WinInfo:
    hwnd: int
    exe: str  # program name without .exe
    title: str
    minimized: bool = False


@dataclass
class Plan:
    kind: str  # folder | focus | file | appid
    target: object  # folder/file path or uri, hwnd, or AppUserModelID
    how: str


# --------------------------------------------------------------------------- pure matching


def norm(text: str) -> str:
    t = " ".join(text.lower().split())
    for suffix in (".exe", ".lnk", ".app"):
        if t.endswith(suffix):
            t = t[: -len(suffix)]
    return t.strip()


def score(query: str, cand: str) -> int:
    """3 exact, 2 whole words of one inside the other ("chrome" in "google chrome"),
    1 a prefix or a substring, else 0."""
    if not query or not cand:
        return 0
    if query == cand:
        return 3
    qw, cw = set(query.split()), set(cand.split())
    if (len(query) >= 2 and qw <= cw) or (len(cand) >= 2 and cw <= qw):
        return 2
    if len(query) >= 2 and len(cand) >= 2 and (cand.startswith(query) or query.startswith(cand)):
        return 1
    if (len(query) >= 3 and query in cand) or (len(cand) >= 3 and cand in query):
        return 1
    return 0


def _is_junk(query: str, cand: str) -> bool:
    return any(w in cand and w not in query for w in JUNK_WORDS)


def pick_window(key: str, windows: list[WinInfo]) -> WinInfo | None:
    """The topmost window of the app named `key` (windows come top to bottom)."""
    wanted = {key, EXE_HINTS.get(key, key)}
    best: tuple[int, WinInfo] | None = None
    for w in windows:
        s = max(score(q, norm(w.exe)) for q in wanted)
        if s and (best is None or s > best[0]):
            best = (s, w)  # strictly better only: the topmost of equals wins
    if best:
        return best[1]
    for w in windows:  # Store apps share one host program: go by title
        if w.exe.lower() in TERMINALS:
            continue
        if len(key) >= 3 and key in w.title.lower():
            return w
    return None


def pick_named(key: str, items: list[tuple[str, object]]) -> object | None:
    """Best match among (display name, payload) pairs: highest score, then shortest name."""
    best: tuple[int, int, object] | None = None
    for name, payload in items:
        cand = norm(name)
        if _is_junk(key, cand):
            continue
        s = score(key, cand)
        if not s:
            continue
        rank = (s, -len(cand))
        if best is None or rank > (best[0], best[1]):
            best = (s, -len(cand), payload)
    return best[2] if best else None


def parse_startapps(text: str) -> list[tuple[str, str]]:
    """Get-StartApps | ConvertTo-Json -> [(name, AppID)]. One app comes as an object, not a list."""
    try:
        data = json.loads(text)
    except ValueError:
        return []
    if isinstance(data, dict):
        data = [data]
    out = []
    for d in data if isinstance(data, list) else []:
        if isinstance(d, dict) and d.get("Name") and d.get("AppID"):
            out.append((str(d["Name"]), str(d["AppID"])))
    return out


def make_plan(name: str, env, allow_focus: bool = True, allow_shortcuts: bool = True) -> Plan | str:
    """What to do for `open "name"`, or an error text. Does nothing itself."""
    raw = name.strip()
    if not raw:
        return "open needs an app or folder name"
    if any(c in raw for c in "\\/:"):  # looks like a path, a URL or a protocol link
        path = env.expand(raw)
        if env.isdir(path):
            return Plan("folder", path, f"folder {path}")
        return f'{raw!r} is not a folder. Apps are opened by name (open "Chrome"), not by path or link'
    if not NAME_OK.match(raw):
        return f"{raw!r} is not an app or folder name"
    key = norm(raw)
    if key in FOLDERS:
        return Plan("folder", FOLDERS[key], f"folder {key}")
    if allow_focus:
        win = pick_window(key, env.windows())
        if win:
            return Plan("focus", win.hwnd, f"switch to {win.exe} ({win.title[:40]!r})")
    tool = TOOLS.get(key)
    if tool:
        path = tool if tool.endswith(":") else env.system_tool(tool)
        if path:
            return Plan("file", path, f"system tool {tool}")
    exe = EXE_HINTS.get(key, key.replace(" ", ""))
    prog = None
    if key in EXE_HINTS:  # a well-known app: its registered program beats fuzzy Start-menu matching
        prog = env.program(exe) if re.fullmatch(r"[\w.-]+", exe) else None
        if prog:
            return Plan("file", prog, f"program {os.path.basename(prog)}")
    link = pick_named(key, env.shortcuts()) if allow_shortcuts else None
    if link:
        return Plan("file", link, f"Start-menu shortcut {os.path.basename(str(link))}")
    if prog is None and key not in EXE_HINTS:
        prog = env.program(exe) if re.fullmatch(r"[\w.-]+", exe) else None
    if prog:
        return Plan("file", prog, f"program {os.path.basename(prog)}")
    apps = env.start_apps()
    # Prefer a Start app that is a real .exe (a desktop app) over a packaged
    # app id (a Store stub that can do nothing when the package is missing).
    exes = [(n, a) for n, a in apps if os.path.isabs(a) and os.path.isfile(a)]
    app = pick_named(key, exes) or pick_named(key, apps)
    if app:
        return Plan("appid", app, "Start app")
    return f"I could not find an app or folder called {raw!r}"


def open_target(name: str, dry_run: bool = False, env=None) -> OpenResult:
    """Open or switch to `name`. dry_run only resolves it. Never raises."""
    try:
        env = env or SystemEnv()
        plan = make_plan(name, env)
        if isinstance(plan, str):
            return OpenResult(plan)
        if dry_run:
            return OpenResult(None, plan.how)
        err = env.run(plan)
        if err and plan.kind == "focus":  # could not raise the window: start it instead
            plan = make_plan(name, env, allow_focus=False)
            if isinstance(plan, str):
                return OpenResult(plan)
            err = env.run(plan)
        if err and plan.how.startswith("Start-menu shortcut"):
            # A stale shortcut (an app update moves its exe) fails to launch:
            # try the other sources, such as the registered Start app.
            plan = make_plan(name, env, allow_focus=False, allow_shortcuts=False)
            if isinstance(plan, str):
                return OpenResult(plan)
            err = env.run(plan)
        return OpenResult(err, plan.how)
    except Exception as exc:  # a launcher bug must not stop the run
        return OpenResult(f"could not open {name!r}: {exc}")


# --------------------------------------------------------------------------- Windows


def scan_shortcuts(roots: list[str]) -> list[tuple[str, str]]:
    out = []
    for root in roots:
        if not root or not os.path.isdir(root):
            continue
        for dirpath, _dirs, files in os.walk(root):
            for f in files:
                if f.lower().endswith(".lnk"):
                    out.append((f[:-4], os.path.join(dirpath, f)))
    return out


def _exe_stem(kernel32, wintypes, ctypes, pid: int) -> str:
    handle = kernel32.OpenProcess(0x1000, False, pid)  # PROCESS_QUERY_LIMITED_INFORMATION
    if not handle:
        return ""
    try:
        size = wintypes.DWORD(1024)
        path = ctypes.create_unicode_buffer(1024)
        if kernel32.QueryFullProcessImageNameW(handle, 0, path, ctypes.byref(size)):
            return os.path.splitext(os.path.basename(path.value))[0]
        return ""
    finally:
        kernel32.CloseHandle(handle)


def _winapi():
    import ctypes
    from ctypes import wintypes

    user32 = ctypes.WinDLL("user32", use_last_error=True)
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    user32.IsWindowVisible.argtypes = [wintypes.HWND]
    user32.IsIconic.argtypes = [wintypes.HWND]
    user32.GetWindowTextLengthW.argtypes = [wintypes.HWND]
    user32.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
    user32.GetWindow.argtypes = [wintypes.HWND, wintypes.UINT]
    user32.GetWindow.restype = wintypes.HWND
    user32.GetWindowLongW.argtypes = [wintypes.HWND, ctypes.c_int]
    user32.GetWindowLongW.restype = wintypes.LONG
    user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
    user32.GetWindowThreadProcessId.restype = wintypes.DWORD
    user32.GetForegroundWindow.restype = wintypes.HWND
    user32.ShowWindow.argtypes = [wintypes.HWND, ctypes.c_int]
    user32.BringWindowToTop.argtypes = [wintypes.HWND]
    user32.SetForegroundWindow.argtypes = [wintypes.HWND]
    user32.AttachThreadInput.argtypes = [wintypes.DWORD, wintypes.DWORD, wintypes.BOOL]
    kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel32.OpenProcess.restype = wintypes.HANDLE
    kernel32.QueryFullProcessImageNameW.argtypes = [
        wintypes.HANDLE,
        wintypes.DWORD,
        wintypes.LPWSTR,
        ctypes.POINTER(wintypes.DWORD),
    ]
    kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
    kernel32.GetCurrentThreadId.restype = wintypes.DWORD
    return ctypes, wintypes, user32, kernel32


def list_windows() -> list[WinInfo]:
    """Visible app windows, topmost first. Skips tool windows, owned popups, cloaked
    (hidden Store app) windows, the desktop, this process and Freefall's own window."""
    ctypes, wintypes, user32, kernel32 = _winapi()
    try:
        dwm = ctypes.WinDLL("dwmapi")
        dwm.DwmGetWindowAttribute.argtypes = [wintypes.HWND, wintypes.DWORD, ctypes.c_void_p, wintypes.DWORD]
    except OSError:
        dwm = None
    out: list[WinInfo] = []
    me = os.getpid()

    def visit(hwnd, _lparam):
        try:
            if not user32.IsWindowVisible(hwnd):
                return True
            n = user32.GetWindowTextLengthW(hwnd)
            if n == 0 or user32.GetWindow(hwnd, 4):  # GW_OWNER
                return True
            ex = user32.GetWindowLongW(hwnd, -20)  # GWL_EXSTYLE
            if (ex & 0x80) and not (ex & 0x40000):  # WS_EX_TOOLWINDOW without WS_EX_APPWINDOW
                return True
            if dwm is not None:
                cloaked = wintypes.DWORD(0)
                if dwm.DwmGetWindowAttribute(hwnd, 14, ctypes.byref(cloaked), 4) == 0 and cloaked.value:
                    return True
            buf = ctypes.create_unicode_buffer(n + 1)
            user32.GetWindowTextW(hwnd, buf, n + 1)
            title = buf.value
            if title == "Program Manager":
                return True
            pid = wintypes.DWORD()
            user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
            if pid.value == me:
                return True
            exe = _exe_stem(kernel32, wintypes, ctypes, pid.value)
            if exe.lower().startswith("freefall"):
                return True
            out.append(WinInfo(int(hwnd), exe, title, bool(user32.IsIconic(hwnd))))
        except Exception:
            pass
        return True

    proc_type = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    callback = proc_type(visit)  # keep a reference for the whole call
    user32.EnumWindows.argtypes = [proc_type, wintypes.LPARAM]
    user32.EnumWindows(callback, 0)
    return out


def focus_window(hwnd: int) -> bool:
    """Bring a window to the front. True when it is in front afterwards."""
    ctypes, wintypes, user32, kernel32 = _winapi()
    if user32.IsIconic(hwnd):
        user32.ShowWindow(hwnd, 9)  # SW_RESTORE
    fg = user32.GetForegroundWindow()
    cur = kernel32.GetCurrentThreadId()
    fg_tid = user32.GetWindowThreadProcessId(fg, None) if fg else 0
    attached = False
    if fg_tid and fg_tid != cur:  # share input state with the front window so Windows allows the switch
        attached = bool(user32.AttachThreadInput(cur, fg_tid, True))
    try:
        user32.BringWindowToTop(hwnd)
        user32.SetForegroundWindow(hwnd)
    finally:
        if attached:
            user32.AttachThreadInput(cur, fg_tid, False)
    time.sleep(0.05)
    return int(user32.GetForegroundWindow() or 0) == int(hwnd)


_START_APPS: tuple[float, list[tuple[str, str]]] | None = None


def get_start_apps(timeout: float = 12.0) -> list[tuple[str, str]]:
    """Everything in the Start menu, classic and Store apps. Slow (about a second), cached for 5 minutes."""
    global _START_APPS
    if _START_APPS and time.monotonic() - _START_APPS[0] < 300:
        return _START_APPS[1]
    script = "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; Get-StartApps | ConvertTo-Json -Compress"
    r = subprocess.run(
        ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", script],
        capture_output=True,
        timeout=timeout,
        creationflags=0x08000000,  # CREATE_NO_WINDOW
    )
    apps = parse_startapps(r.stdout.decode("utf-8", errors="replace"))
    _START_APPS = (time.monotonic(), apps)
    return apps


class SystemEnv:
    """The real PC. Everything is looked up when asked, so a name that matches early costs nothing more."""

    def expand(self, path: str) -> str:
        return os.path.expandvars(os.path.expanduser(path))

    def isdir(self, path: str) -> bool:
        return os.path.isdir(path)

    def windows(self) -> list[WinInfo]:
        return list_windows()

    def system_tool(self, exe: str) -> str | None:
        root = os.environ.get("SystemRoot", r"C:\Windows")
        for d in (os.path.join(root, "System32"), root):
            p = os.path.join(d, exe)
            if os.path.isfile(p):
                return p
        return self.program(os.path.splitext(exe)[0])

    def shortcuts(self) -> list[tuple[str, str]]:
        roots = [
            os.path.join(os.environ.get("ProgramData", ""), "Microsoft", "Windows", "Start Menu", "Programs"),
            os.path.join(os.environ.get("APPDATA", ""), "Microsoft", "Windows", "Start Menu", "Programs"),
        ]
        return scan_shortcuts(roots)

    def program(self, exe: str) -> str | None:
        """App Paths registry, then PATH. Never the current folder, and only .exe files."""
        import winreg

        sub = rf"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{exe}.exe"
        for hive in (winreg.HKEY_CURRENT_USER, winreg.HKEY_LOCAL_MACHINE):
            try:
                with winreg.OpenKey(hive, sub) as key:
                    value, _ = winreg.QueryValueEx(key, "")
                value = os.path.expandvars(str(value).strip('"'))
                if os.path.isfile(value):
                    return value
            except OSError:
                continue
        for d in os.environ.get("PATH", "").split(os.pathsep):
            d = d.strip('"')
            if d and d != ".":
                p = os.path.join(d, exe + ".exe")
                if os.path.isfile(p):
                    return p
        return None

    def start_apps(self) -> list[tuple[str, str]]:
        return get_start_apps()

    def run(self, plan: Plan) -> str | None:
        """Do it. Returns an error text, or None."""
        if plan.kind == "focus":
            return None if focus_window(int(plan.target)) else "could not bring the window to the front"
        if plan.kind in ("folder", "file"):
            try:
                os.startfile(str(plan.target))  # type: ignore[attr-defined]  # Windows only
            except OSError as exc:
                return f"could not open {str(plan.target)!r}: {exc}"
            return None
        if plan.kind == "appid":
            target = str(plan.target)
            if os.path.isabs(target) and os.path.isfile(target):  # a desktop app: start its .exe
                try:
                    os.startfile(target)  # type: ignore[attr-defined]  # Windows only
                except OSError as exc:
                    return f"could not open {target!r}: {exc}"
                return None
            subprocess.Popen(
                ["explorer.exe", "shell:AppsFolder\\" + target],
                creationflags=0x08000000,
            )
            return None
        return f"unknown plan {plan.kind}"
