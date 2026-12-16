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
- Hint line: Hold `Ctrl+Alt+Space` to open, Instant: "scroll down".
- Mode segments (Dry-run | Background | Drive | Guide) with the sliding
  selected pill and the mode note. Background needs a target app name
  (a field appears under the note); Drive asks for consent once.
- Answer card (`say` text) with Copy and Dismiss.
- Now card: title, elapsed timer, Stop capsule, step rows with the macOS
  glyphs (check / x / pulse) sliding in.
- Confirm card: countdown ring, Cancel and Now for `confirm.request`.
- Recent: last five tasks with glyph, duration and age.
- Footer: Hide, Quit. The panel slides in when shown.

The Drop companion is a separate layered window: it follows the pointer
(offset 24, 20 like macOS), breathes, and shows a capsule pill with the state
dot, word and a stop button while a task runs; the pill and the stop button
take clicks, everything else is click-through. The drop colour follows the
state (canopy, amber when paused, red on error).

Not in the window yet: voice push-to-talk (needs an STT key and microphone
capture in the client), a floating confirm pill next to the companion (the
confirm card is in the panel), speech bubbles for `say`, flight/trail to the
action target, companion drawings, onboarding, History and Settings windows,
and Live mode.

Dry-run is the default. Full screen is the default capture scope; `--private
APP` (the executable name, e.g. `notepad`) binds the session to the topmost
running instance of that app (pid plus process creation time). The client
prints what it shares before the first frame, and Windows draws its yellow
capture border around it while the run lasts. Esc twice stops everything.
Drive mode moves the real pointer and keyboard, so it needs the explicit
`--allow-drive` flag; without it the binary refuses `--mode drive`.

## What each part does

| Part | Windows API | Decisions (tested on any OS) |
|---|---|---|
| Process identity, window list | `OpenProcess` + `GetProcessTimes` (exited processes refused), `EnumWindows`, `IsWindowVisible`, `IsIconic`, `DWMWA_CLOAKED`, `DWMWA_EXTENDED_FRAME_BOUNDS` | `winlist.rs` |
| Capture, full screen | Windows.Graphics.Capture monitor item, D3D11 staging readback, WIC JPEG | `frame.rs` (crop, downscale to 1920 wide) |
| Capture, Private mode | one capture item per top-level window of the target, composited on black; no window or a failed window capture means no frame; `Frame.owner` is the target | `frame.rs` (composite), `winlist.rs` (paint order) |
| Accessibility | `IUIAutomation`, `ElementFromHandleBuildCache` on the target's windows, one cache request (control view, subtree) | `uia.rs` (`to_ax`, rect mapping, re-locating an element) |
| Secure fields | `IsPassword` cached; the value is never in the cache request and is read afterwards for plain fields only, never for a password field or under one; a password field is never acted on by element | `uia.rs` (`reads_value`, `plan_act`) |
| Act, background | `InvokePattern`, `TogglePattern`, `SelectionItemPattern`, `ExpandCollapsePattern`, `ValuePattern.SetValue`, `SetFocus`; raw lines as messages posted to the target's own windows (`WindowFromPoint` checked against the target; keys go to the target thread's focus window, or, when Windows reports none because the app is in the background, its caret window, active window, then topmost window). The pointer never moves. Shortcuts with modifiers need drive mode. | `uia.rs` (`plan_act`), `background.rs`, `winlist.rs` (`first_window`) |
| Act, drive | `SendInput`, every record tagged `EVENT_TAG` in `dwExtraInfo`; refused while the user holds left or right Shift, Ctrl, Alt or Win (keys the agent holds itself are left out); in Private mode every point and press must be on the target's window and keys go out only while it is in front; punctuation through `VkKeyScanExW` on the foreground layout | `keys.rs` (`drive`, `modifier_guard`, `require_on_target`) |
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
physical pixels and every display reports scale 1. Display 1 is the primary
monitor.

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
the release client in `bin\` (added to PATH), a standalone CPython in
`brain\python\` checked against the SHA-256 you pass, the brain installed into
it from this checkout with its exactly pinned dependencies (wheels only), and
`freefall-brain.cmd` to start it on loopback. No path of the build machine
ships: the client is built with `--remap-path-prefix` for the checkout and
the cargo home, pip installs with `--no-compile`, `direct_url.json` and the
`Scripts\` launchers are removed, byte-code is compiled once with
`compileall -s <stage> -p brain\python --invalidation-mode unchecked-hash`,
the brain runs with `-B`, and the build fails if any staged file still names
the checkout, the stage folder or the cargo home. It builds a file; it does
not sign, upload or publish. The `windows-msi` CI job runs it when the
`FREEFALL_PY_URL` and `FREEFALL_PY_SHA256` repository variables are set.

```
pwsh clients/windows/packaging/build-msi.ps1 -PythonUrl <install_only archive URL> -PythonSha256 <hex>
```
