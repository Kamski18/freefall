# Freefall for Windows

The Windows client: the shared Rust core (`../core`) plus real Windows
backends. One binary, `freefall-windows`, talks to the brain over the loopback
WebSocket like the macOS app does.

```
freefall-windows [--brain ws://127.0.0.1:8765/v1/session] [--text "..."]
                 [--mode dry-run|background|guide|drive [--allow-drive]] [--private APP] [--seconds N]
freefall-windows --fake ...      # fake backends, any OS: nothing captured or touched
freefall-windows-app [--mode dry-run|background|drive] [--target APP]
```

The MSI in [this fork's releases](https://github.com/Kamski18/freefall/releases) installs both binaries and the bundled brain (no Python or Rust needed); its Start menu entry **Freefall** runs `freefall-windows-app.exe`, which starts the brain itself.

## The window

`freefall-windows-app` is the native Windows app: a tray icon and a borderless
panel drawn with the macOS design tokens (`Theme.swift`): same colours, type
sizes, radii, spacing, hairline dividers and light/dark palette (follows the
Windows theme; `FREEFALL_THEME=light|dark` overrides it for testing). It
starts the brain itself (`freefall serve`, no console window) when nothing
answers on loopback.

Same parts as the macOS popover, in the same order:

- Header: Drop mark, "Freefall", status dot and word (Ready / Thinking /
  Working / Paused / Waiting for you / Error).
- Sending line: what is shared, or the brain's note/error.
- Ask field ("Ask Freefall to do something"; Enter sends, Esc hides).
- Hint line: Hold `Ctrl+Space` to talk, Instant: "scroll down".
- Wake name field: saved as `wake_name` (default `jarvis`); say it or a clear
  command ("open Notepad", "take a screenshot") to wake the companion.
- Voice check: room noise in dB, live microphone waveform, a **Good / OK /
  Noisy / Too noisy** verdict with advice, and the live transcript
  (`live.transcript`, partial while speaking, final when it stops). The
  verdict uses the same room-noise floor as the wake detector.
- Instant commands: common requests skip the model and run at once, including
  "take a screenshot" (copies the whole screen to the clipboard at full
  resolution, no Snipping Tool), web search, scroll, clipboard shortcuts and
  opening apps. A planner `copy X Y W H` takes a full-resolution still with a
  small edge margin; in Drive mode the pointer glides across the region while
  a selection outline grows, then the picture goes on the clipboard.
- Mode segments (Dry-run | Background | Drive | Guide) with the sliding
  selected pill and the mode note. Background needs a target app name
  (a field appears under the note); Drive asks for consent once.
- Answer card (`say` text) with Copy and Dismiss; the text types on smoothly.
- Now card: title, elapsed timer, Stop capsule, step rows with the macOS
  glyphs (check / x / pulse) sliding in.
- Confirm card: countdown ring, Cancel and Now for `confirm.request`.
- Recent: last five tasks with glyph, duration and age.
- Footer: Hide, Quit. The panel slides in when shown.

The Drop companion is a separate layered window: it follows the pointer
(offset 24, 20 like macOS), breathes, and shows a capsule pill with the state
dot, word and a stop button while a task runs; the pill and the stop button
take clicks, everything else is click-through. The drop colour follows the
state (canopy, amber when paused, red on error). When the wake name is heard,
the companion docks at the top centre as a glowing sphere with a halo,
orbiting sparks and a soft bounce, and a speech bubble under it types out each
reply with the same easing as the Answer card. "stop" puts it back to sleep.

Planner swarm: the brain starts with the fast planner and switches to a
stronger backup model for the rest of the task if the fast one gets stuck,
repeats actions without progress or keeps failing.

- Voice: hold Ctrl+Space to talk (`win/mic.rs`, PCM16 to the brain's speech
  to text), release to send. The panel's hint line shows the shortcut.
- Hotkeys: Ctrl+Alt+Space opens and hides the panel; Ctrl+Alt+Q quits the
  app; Esc hides it; Esc twice within a second stops everything (input
  monitor).

Not in the window yet: a floating confirm pill next to the companion (the
confirm card is in the panel), flight/trail to the action target, companion
drawings, spoken replies, onboarding, History and Settings windows, and Live
mode. Step-by-step use, modes and hotkeys are in
the root README under "The Windows app: install and use".

Drive is the default (use `--mode dry-run` or `--mode background` to change it). Full screen is the default capture scope; `--private
APP` (the executable name, e.g. `notepad`) binds the session to the topmost
running instance of that app (pid plus process creation time). The client
prints what it shares before the first frame, and Windows draws its yellow
capture border around it while the run lasts. Esc twice stops everything.
Drive mode moves the real pointer and keyboard, so it needs the explicit
`--allow-drive` flag; without it the binary refuses `--mode drive`.

Command results and replies go to stdout. The exit status is 0 when the task
is done, when you stopped it with Esc twice, or when there was no `--text`
(a connection check); 1 when the brain stopped the task, `--seconds` ran out
first or the run failed (no brain, for one), with the reason on stderr; 2 for bad arguments, including a blank
`--text`. The Linux client (`freefall-linux`) shares this runner.

If every build script fails on Windows with `LNK1104: cannot open file
...build_script_build-*.exe`, the checkout path is too long: files under
`clients\target` add about 130 characters, and the linker cannot open paths
over 260. Clone to a shorter path, or point Cargo at a short folder for the
session:

```powershell
$env:CARGO_TARGET_DIR = "C:\ft"
```

## What each part does

| Part | Windows API | Decisions (tested on any OS) |
|---|---|---|
| Process identity, window list | `OpenProcess` + `GetProcessTimes` (exited processes refused), `EnumWindows`, `IsWindowVisible`, `IsIconic`, `DWMWA_CLOAKED`, `DWMWA_EXTENDED_FRAME_BOUNDS` | `winlist.rs` |
| Capture, full screen | Windows.Graphics.Capture monitor item, D3D11 staging readback, WIC JPEG | `frame.rs` (crop, downscale to 1280 wide) |
| Capture, Private mode | one capture item per top-level window of the target, composited on black; no window or a failed window capture means no frame; `Frame.owner` is the target | `frame.rs` (composite), `winlist.rs` (paint order) |
| Accessibility | `IUIAutomation`, `ElementFromHandleBuildCache` on the target's windows, one cache request (control view, subtree) | `uia.rs` (`to_ax`, rect mapping, re-locating an element) |
| Secure fields | `IsPassword` cached; the value is never in the cache request and is read afterwards for plain fields only, never for a password field or under one; a password field is never acted on by element | `uia.rs` (`reads_value`, `plan_act`) |
| Act, background | `InvokePattern`, `TogglePattern`, `SelectionItemPattern`, `ExpandCollapsePattern`, `ValuePattern.SetValue`, `SetFocus`; raw lines as messages posted to the target's own windows (`WindowFromPoint` checked against the target; keys go to the target thread's focus window, or, when Windows reports none because the app is in the background, its caret window, active window, then topmost window). The pointer never moves. Shortcuts with modifiers need drive mode. | `uia.rs` (`plan_act`), `background.rs`, `winlist.rs` (`first_window`) |
| Act, drive | `SendInput`, every record tagged `EVENT_TAG` in `dwExtraInfo`; typed text goes one character per call with a 15 ms pause (one burst lost and repeated characters in Windows 11 Notepad, public #939), shorter for lines over 801 characters so all pauses of a line stay within 12 s (6 ms at the 2,000-character cap); before each character after the first, a user key or button press, a scroll, lost hooks, a held modifier or another window in front stops the line and lets go of held keys; refused while the user holds left or right Shift, Ctrl, Alt or Win (keys the agent holds itself are left out); in Private mode every point and press must be on the target's window and keys go out only while it is in front; punctuation through `VkKeyScanExW` on the foreground layout | `keys.rs` (`drive`, `pace_typing`, `modifier_guard`, `require_on_target`) |
| Held keys and buttons | what the agent holds (`hold control`, `hold mouse`) is tracked and let go of on Esc twice, takeover, `release all`, a `SendInput` that Windows cuts short (including a character left half typed) and exit; `computer.input.nack` lists what was released | core `plan::Held`, `Input::release_all`; `keys.rs` |
| Esc twice, takeover | `WH_KEYBOARD_LL` and `WH_MOUSE_LL` on their own thread, never swallowing input; the session polls them between brain messages and before every command; if the hook loop fails (`GetMessageW` returns -1) the session stops as if Esc was pressed twice | `hooks.rs`, core `safety.rs`, `session.rs` (`poll_user`) |

Esc twice stops the session in every mode. Takeover (user input interrupting
the agent) applies while commands run or the agent holds a key or button,
and not in background or guide mode, as in the macOS app: the rest of the
batch never runs and held keys are let go.

Esc twice may not reach Freefall while a window running as administrator
has focus: Windows does not pass input meant for an elevated window to a
non-elevated process's hooks. Click a normal window first, or close the
terminal running `freefall-windows`. The client says so before the first frame.

Drive mode needs explicit consent: the headless binary takes `--allow-drive`
(its consent flag). `--mode drive` without it is refused.

The session sends `platform: "windows"` in `session.create`, so the brain plans
ctrl shortcuts (`cmd` is the Windows key there), the safety gate confirms
Shift+Delete and checks other combos for risk, and typed text goes through
the Windows shell deny rules.

Coordinates: the client is per-monitor DPI aware (v2), so global points are
physical pixels and every display reports scale 1. Full-screen capture uses
the primary monitor (display 1). At startup, `--private APP` picks the monitor
showing the largest part of the app's topmost visible window. It stays on
that monitor for the session. If you move the app to another monitor, start
a new session there.

## Tests

```
make test-windows      # every decision above, on any OS
make check-windows     # the real backends type-check for x86_64-pc-windows-msvc, warnings denied
make test-clients      # plus the real brain: tests/brain_platform.rs checks ctrl is planned for this client
```

`tests/e2e_windows.rs` runs on a real Windows desktop only (the
`windows-latest` CI job sets `FREEFALL_WINDOWS_E2E=1`): it starts the brain
with a scripted fake model and the fixture app (`src/bin/fixture.rs`: a Name
field, a Password field holding a known secret, a button), binds to the
fixture in Private mode, types into the field and presses the button through
UI Automation, and checks that the fixture saw the press, the secret never
appeared in any tree, every read and frame was the fixture's, a full-screen
frame is a JPEG of the primary display, and the hooks turn the user's Esc
twice into a stop while ignoring the agent's own tagged Esc.

## What has run on real Windows

On a Windows 11 desktop, `tests/e2e_windows.rs` passes against the real
backends and the fixture app: full-screen capture, Private-mode background
session (UIA tree, element numbering, password field never read, typing and
pressing through UI Automation), the hooks (Esc twice stops, the agent's own
Esc is ignored) and drive input holds (released on Esc and exit, off-target
points refused). Also checked there with the real brain and a real model: a
Private-mode background session and a `--mode drive --allow-drive` session
typed into the fixture's Name field and pressed its button.

Two fixes came from that run:

- `win::init` keeps the MTA alive with `CoIncrementMTAUsage`: without it, a
  second thread that used a WinRT factory cached by windows-core crashed with
  an access violation after the first session thread exited.
- The headless loop now asks for a frame every 100 ms instead of every 1 s,
  captures right after the brain sends commands, and `Capture::grab` returns
  `Ok(None)` when Windows.Graphics.Capture has no new frame, so unchanged
  screens skip the WIC encode (a 2 s heartbeat still resends). Per action the
  brain now gets the changed frame in about 16 ms instead of up to a second.

The MSI packaging has not been built or installed on a real machine yet.

## Packaging

`packaging/build-msi.ps1` builds `Freefall-<version>-x64.msi` (WiX 5, pinned):
the release client in `bin\` (added to PATH), the python.org Windows
embeddable Python in `brain\python\` (version and SHA-256 pinned in the
script), the brain and its dependencies next to it, `freefall-brain.cmd`
to start it on loopback, and `freefall.cmd`, the Start menu entry.

- **What a user sees.** The installer shows the license, its progress and a
  last page that says where Freefall was installed and that it is in the
  Start menu (WiX's UI extension, pinned to the WiX version). The Start menu
  entry "Freefall" (all users) runs `freefall.cmd`. It first says that the
  Windows preview plans each task and shows what it would do, and does not
  click or type yet. It starts the brain in its own minimized window through
  `freefall-brain.cmd`, unless a brain already answers. It waits up to a
  minute for the connection check to pass (`freefall-windows --fake` with no
  task: fake backends, so the check installs no input hooks and captures no
  screen), then asks for tasks and runs each one with `freefall-windows` in
  dry-run. `cmd.exe` runs both launchers, so no new program ships for them;
  the build writes them with CRLF line ends. Apps and features lists Freefall
  with links to the project and its issues, and removes it.
- **Install check.** The `msi` CI job and the release job run
  `packaging/check-msi.ps1` on the runner after the build. It installs the
  MSI silently and checks the Apps and features entry (name, version,
  publisher, uninstall command), the Start menu entry and its target, the
  installed files, and that the installed brain imports. Then it uninstalls
  and checks that the entry, the Start menu entry and the folder are gone.

- **Signed Python.** Windows Smart App Control, which runs only signed or
  reputable code, blocked the unsigned `_asyncio.pyd` and `_overlapped.pyd` of
  the earlier standalone CPython, so the brain could not start (public #810).
  python.org's embeddable Python is signed, and the build fails unless every
  `.exe`, `.dll` and `.pyd` in it has a valid signature from an exact,
  expected signer, matched by certificate thumbprint and common name: the
  Python Software Foundation for everything except `vcruntime140.dll` and
  `vcruntime140_1.dll`, which are Microsoft's: their own signature ("Microsoft
  Windows Software Compatibility Publisher"), or the Windows system catalog's
  ("Microsoft Windows"), which Windows can report instead because it ships the
  same DLLs. The SHA-256 pin on the archive fixes the files themselves. A
  failed check lists every file that did not match.
- **Hash-locked dependencies,** as the macOS DMG does: every dependency is an
  exact pin in `pyproject.toml` (with `pywin32`, mcp's Windows-only
  dependency, under a `sys_platform == 'win32'` marker), installed from
  `scripts/brain-lock-windows.txt` (`python3 scripts/dmg_brain.py lock`
  regenerates it with `uv pip compile --python-platform x86_64-pc-windows-msvc
  --generate-hashes`) with `--require-hashes --no-deps`, wheels only, from
  PyPI only, with `PIP_CONFIG_FILE` set to the null device and no `PIP_*`
  variable from the build machine. The build fails if the lock and the pins
  differ or if pip installed anything that is not an exact pin. The embeddable
  Python has no pip, so a host Python of the same minor version installs into
  its `Lib\site-packages` through a throwaway build venv, and the brain itself
  is built offline (`--no-build-isolation --no-index`) with the locked
  setuptools.
- **Only what the brain runs,** as the macOS DMG does (`PRUNE_SITE` in
  `scripts/dmg_brain.py`). setuptools is left out after the build: its
  unsigned launchers would ship, and its `distutils-precedence.pth` would run
  at every brain start. Of pywin32 only what mcp imports stays: `pywintypes`,
  `win32api`, `win32con` and `win32job` (with `_win32sysloader` and the
  pywintypes DLL). Pythonwin, COM, ISAPI, the service host, the demos, tests,
  headers and the other extension modules are left out. The build, and the
  install check on the installed copy, import these modules and fail if they
  do not load.
- **Still unsigned:** the client and the compiled parts of some dependency
  wheels (cffi, cryptography, msgpack, pillow, pydantic-core, pywin32,
  rpds-py, websockets). The build prints them; Smart App Control judges those
  by reputation.
- **Isolated brain:** `freefall-brain.cmd` runs `python.exe -I -B`, so user
  site-packages, `PYTHONPATH` and `PYTHONUSERBASE` cannot load code into it.
- **No build-machine paths:** the client is built with `--remap-path-prefix`
  for the checkout and the cargo home, pip installs with `--no-compile`,
  `direct_url.json` and the console-script launchers are removed, byte-code is
  compiled once with
  `python -B -m compileall -f -s <stage> -p brain\python --invalidation-mode unchecked-hash`,
  and the build fails if any staged file still names the checkout, the stage
  folder or the cargo home.

It builds a file; it does not sign, upload or publish. The `msi` CI job runs it
on every pull request, with Python 3.13 as the host.

```
pwsh clients/windows/packaging/build-msi.ps1 -HostPython python
```
