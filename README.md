<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/freefall-logo-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="assets/freefall-logo-light.png">
    <img src="assets/freefall-logo-light.png" alt="Freefall" width="320">
  </picture>
</h1>

<p align="center">
  <a href="https://github.com/Kamski18/freefall/actions/workflows/ci.yml"><img src="https://github.com/Kamski18/freefall/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue" alt="License: MIT"></a>
  <img src="https://img.shields.io/badge/Windows-native%20app-0078D4" alt="Windows native app">
</p>

<p align="center"><b>Freefall Windows fork. Talk, it clicks.</b></p>

<p align="center">
  <img src="assets/freefall-hook-talk-small.gif" alt="Freefall in motion: you say what you want, and the Freefall companion flies to the right spot on screen and does it." width="420">
</p>

> **Fork note.** This is a community fork of [Freefall](https://github.com/walidboulanouar/freefall) by Walid Boulanouar. It keeps the MIT license and the original copyright notice. It adds a native Windows desktop app with wake mode, a room-noise check with a live waveform, a live transcript and a typing animation for answers. It is not the official upstream project. The Windows MSI is published in [this fork's releases](https://github.com/Kamski18/freefall/releases); the macOS and Linux builds come from the upstream tree.

> **Fork scope.** This fork mainly focuses on Windows. We only use free AI tools for this fork, so do not expect too much.

### What this fork adds

This fork is made for everyday use on Windows. It keeps the upstream brain and protocol, and adds:

- **Native Windows app.** A tray icon, a borderless panel and a companion that follows your pointer.
- **Wake mode.** The microphone stays open. Say the wake name (**jarvis** by default) or a clear command such as "open Notepad", "scroll down" or "take a screenshot". Once awake, ask in natural words. It ignores unclear speech and other languages while it waits. Say "stop" to sleep again.
- **Animated companion.** When asleep, the Drop follows your pointer. When it hears the wake name, it docks at the top centre as a glowing sphere with a halo, orbiting sparks and a soft bounce. A speech bubble shows each reply as the words type on.
- **Voice check.** A card in the panel shows the room noise in dB, a live microphone waveform and a verdict: **Good**, **OK**, **Noisy** or **Too noisy**. It uses the same room-noise floor as the wake detector, so you can see whether the room suits voice wake before you speak.
- **Live transcript.** With streaming speech to text, partial words appear under the waveform as you speak. The final text replaces them when you stop. Other speech-to-text models show partial words after 2 seconds of speech.
- **Smooth answer typing.** Replies type on smoothly in the Answer card and in the companion speech bubble (up to 0.9 s for a long reply).
- **Instant commands and screenshots.** Common requests skip the model and run at once, including full-screen screenshots to the clipboard without the Snipping Tool. In Drive mode, a copied screen region shows a growing selection outline while the pointer glides across it. See [Instant commands](#instant-commands-no-model-about-a-millisecond), [Screenshots and copy](#screenshots-and-copy) and [Planner swarm](#planner-swarm).
- **Planner swarm.** The fast planner handles a task. If it gets stuck, repeats actions without progress or keeps failing, a stronger backup model takes over for the rest of the task. The backup runs only when needed and only if its key is set.

Freefall is a voice and screen agent that works with any model: OpenAI, Anthropic, Google Gemini, OpenRouter or a model running on your own machine. It streams your screen and your voice, starts acting while you are still talking, and hands quick judgments to a fast decision model so the big model only plans.

## Install

**Windows (this fork, beta).** Download `Freefall-windows-x64.msi` from [this fork's releases](https://github.com/Kamski18/freefall/releases) and run it, then follow the steps in [The Windows app: install and use](#the-windows-app-install-and-use). The MSI is not code-signed yet, so Windows SmartScreen may warn you: click **More info** then **Run anyway**. Release notes for the current beta: [v0.3.3](docs/release-notes/v0.3.3.md).

To build the Windows app from source instead:

```powershell
git clone https://github.com/Kamski18/freefall
cd freefall
```

Then follow [Option B: from source](#2-install-it). Prebuilt macOS and Linux installers are published by [upstream Freefall](https://github.com/walidboulanouar/freefall/releases). For the macOS app from source (needs the Command Line Tools, `xcode-select --install`, no Xcode, and Python 3.11+ or [uv](https://docs.astral.sh/uv/)):

```bash
git clone https://github.com/Kamski18/freefall && cd freefall
make app                      # Python brain in .venv + Freefall.app, one command
open app/build/Freefall.app
```

The app starts its own brain. Onboarding asks for three permissions, lets you pick a model and paste its key (saved in your login Keychain), tells you plainly what it will send and to whom (see [What leaves your computer](#what-leaves-your-computer)), then runs a **dry run**: Freefall plans steps on your real screen and shows where it would act, and clicks nothing. No key yet? Pick **Demo**, a scripted model that needs no key and no network.

To try the same demo from the command line, run `freefall run --provider fake:demo --decider local --text hi`. If the demo's usual click falls outside the screenshot, it uses the center instead.

Terminal only, no app:

```bash
make demo                     # scripted dry run, no key needed
make doctor                   # what is missing, and how to fix it, in plain words
```

To test provider access, run `freefall doctor --ping`. This sends a short text request to each
supported provider with a key and may incur charges. It uses your configured model for a matching
text provider and defaults for the others. To test just one model, use
`freefall doctor --ping --ping-spec gemini:YOUR_MODEL_ID`. A ping that returns no text within
20 tokens is inconclusive about model access and appears as a failed check.

## How it works

<p align="center">
  <img src="assets/freefall-feature-how-it-works.png" alt="How Freefall works: the screen stream and voice feed a planner model that writes one command per line, a fast decision model answers quick questions, each line passes a safety gate and goes to the executor on your Mac, and fresh frames flow back. Esc twice stops everything; touching the mouse or keyboard pauses it.">
</p>

```mermaid
flowchart LR
    S[Screen stream<br/>change-gated, timestamped] --> P
    V[Voice<br/>partial transcripts] --> D
    D{Decision model<br/>for me? done? risky?} --> P
    P[Planner model<br/>one command per line] -->|each line as it is written| G
    D --> G
    G[Safety gate<br/>rules, risk, confirmation] --> E[Executor<br/>mouse and keyboard]
    E --> M[Your Mac]
    M -->|fresh frames| S
    U[You: Esc twice,<br/>mouse or keyboard] -.->|stop or pause| E
```

## Features

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/freefall-readme-hero-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="assets/freefall-readme-hero-light.png">
    <img src="assets/freefall-readme-hero-light.png" alt="Talk, it clicks. A spoken request, &quot;Find Jev in Directory&quot;, and the Freefall cursor moving to the search field of a contacts app on a Mac.">
  </picture>
</p>

- **Native macOS app.** A menu-bar app with push to talk (hold the talk shortcut, ⌃Space by default), an on-screen companion that shows where it is about to act, and four input modes: Dry-run, Background (works inside another app while your pointer stays put), Drive, and Guide (explains, points and draws, never acts). See [The macOS app](#the-macos-app).
- **Spoken replies, off by default.** Answers are written on screen. Turn on Speak replies (Settings > Voice) and every reply is spoken as it arrives, on your Mac with no key and no network. An OpenAI voice is optional. The talk shortcut (⌃Space by default) or Esc stops it at once.
- **Any model.** One `vendor:model` string picks the planner: OpenAI, Anthropic, Gemini, OpenRouter, Ollama, LM Studio, vLLM or any OpenAI-compatible server. Or your ChatGPT plan, with no API key, through the Codex CLI you already signed in with. No vendor SDKs; every adapter is a thin HTTP client.
- **Continuous screen.** ScreenCaptureKit capture that only sends changed frames, downscaled and timestamped. Retina and multi-display aware. Hide any app from capture with `--exclude-app <bundle id>`.
- **Voice in.** Live microphone or a WAV file. Partial transcripts are checked while you speak, and the agent starts as soon as the request is complete.
- **Voice that stays on your Mac.** `--stt whisper-local` (Settings > Voice > "Voice stays on this Mac") turns speech into text on a local Whisper server on 127.0.0.1; other hosts, redirects and proxies are refused. See [Voice that stays on your Mac](#voice-that-stays-on-your-mac).
- **Speak your language.** `--stt-language es` (or fr, de, pt-BR, ar, hi, zh, ja, ko, ru ...) goes to speech-to-text and tells the planner how to read you; commands stay English.
- **Instant commands, no model.** "Scroll down", "next tab", "zoom in", "press cmd+t", "click", "type hello", "open Safari", and "again" or "a little more" after a scroll run in about a millisecond with no model call and no key, through the same safety gate and mode as everything else. Anything else goes to the model. See [Command grammar](#command-grammar).
- **Commands run as they stream.** The planner writes one command per line (`click`, `type`, `press`, `drag`, `scroll`, ...) and each line runs the moment it is complete.
- **Fast decision model.** Bounded questions (is this speech for me, is the step done, is this action risky, is the plan stale) go to a typed decision backend: OpenAI Decisions, structured output from any provider, TypeSafe, or an offline heuristic.
- **Realtime and computer-use models.** OpenAI Realtime, Gemini Live and Gemini Computer Use are supported providers.
- **Live mode (preview).** An always-on voice and screen session: one realtime model hears you, watches the screen and acts through tools while you talk. See [Live mode](#live-mode-preview).
- **Six clocks.** Every action logs observation, transport, inference, dispatch, app response and feedback time to local JSONL. `freefall replay` prints the table; `freefall bench` measures capture and provider latency.
- **MCP server.** `freefall mcp` lets other agents (Claude Code, Codex, Cursor) watch the screen, start tasks and send commands through the same safety gate. See [Use it from other agents](#use-it-from-other-agents-mcp).
- **Brain server.** `freefall serve` runs the planner, decision model, safety gate and task list behind a local WebSocket. The macOS app streams frames and audio to it.
- **Out of your way.** The app acts in Background mode by default and asks only before sending, deleting, paying or entering a password. Esc twice stops everything. The command line stays dry-run unless you pass `--live`. See [Safety](#safety).

## Command line

`make app` (or `make brain-only` to skip the app) puts the `freefall` command in `.venv`. To install by hand instead:

```bash
python3 -m venv .venv
source .venv/bin/activate
pip install -e ".[dev]"            # add ,voice for the microphone: ".[dev,voice]"
```

Grant Screen Recording, Accessibility and Input Monitoring to the terminal you run it from, then check your setup. `doctor` shows permissions, which API keys it can see (names only, never values), the selected model and whether its key is available (here, and in the app), and which models answer, then lists what to fix in plain words, with the exact System Settings page to open:

```bash
freefall doctor
```

Dry run on your real screen. It prints the commands and the OS events they would cause, and injects nothing:

```bash
export OPENROUTER_API_KEY=...       # and OPENAI_API_KEY for the decision model
freefall run --dry-run --text "search for Jev in the browser" \
  --provider openrouter:anthropic/claude-haiku-5.5 --decider openai:gpt-6-luna
```

When the dry run looks right, go live. Freefall asks you to confirm first. Press **Esc twice** within one second to stop everything; touching the mouse or keyboard pauses the agent.

```bash
freefall run --live --text "search for Jev in the browser" \
  --provider openrouter:anthropic/claude-haiku-5.5 --decider openai:gpt-6-luna
```

Talk instead of typing:

```bash
freefall run --voice --provider gemini:gemini-3.1-flash-lite           # microphone
freefall run --voice-file hello.wav --provider gemini:gemini-3.1-flash-lite
freefall run --voice-file hola.wav --stt whisper-local --stt-language es   # voice stays on this Mac (below)
freefall replay runs/                                                  # timing table of the last run
```

### Voice that stays on your Mac

`--stt whisper-local` (in the app: Settings > Voice > "Voice stays on this Mac") turns speech into text on a Whisper server on this Mac. Freefall sends the audio only to a literal loopback address (127.0.0.1 or ::1), never follows a redirect, ignores proxy settings for this call and sends no key. Live mode is refused while it is on, because Live streams the microphone to its model. The text of your request still goes to the model you picked. No model is bundled; install the server once (tested with whisper.cpp v1.9.5, commit `d1be6fde11ac6e0407606b4e42fe72d34add8037`):

```bash
git clone --depth 1 --branch v1.9.5 https://github.com/ggml-org/whisper.cpp
cmake -S whisper.cpp -B whisper.cpp/build -DCMAKE_BUILD_TYPE=Release -DWHISPER_BUILD_SERVER=ON -DWHISPER_SDL2=OFF -DWHISPER_CURL=OFF
cmake --build whisper.cpp/build -j 8 --target whisper-server
curl -L --fail -o whisper.cpp/models/ggml-base.bin \
  https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-base.bin
shasum -a 256 whisper.cpp/models/ggml-base.bin   # 60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe
whisper.cpp/build/bin/whisper-server --host 127.0.0.1 --port 8178 \
  --inference-path /v1/audio/transcriptions -l auto -m whisper.cpp/models/ggml-base.bin
freefall doctor --stt whisper-local --stt-language es   # does the local server answer?
```

Use a multilingual model (not `.en`) for other languages, and `-l auto` (the server's own default is English). Another port: `FREEFALL_WHISPER_LOCAL_BASE_URL=http://127.0.0.1:PORT/v1`. `--stt-language` takes an ISO 639-1 code (`es`, `fr`, `de`, `pt-BR`, `ar`, `hi`, `zh`, `ja`, `ko`, `ru` ...).

Per-app notes are instructions the model follows in one app only. They are sent with a request only while that app is the target app or in front, never for other apps, and they never turn confirmations off. Up to 10 apps, 5 notes each; stored in `~/.freefall/app-notes.json`. In the app: Settings > Privacy > Notes for one app, which lists the apps that are running under the names your Mac gives them (so on a French Mac, Mail is Courrier). Set `app_notes = false` in the config to never send them:

```bash
freefall notes add Mail "Sign emails with 'Best, Sam'"
freefall notes                                                         # list them
freefall notes remove Mail                                             # or: freefall notes clear
```

## Live mode (preview)

Live mode keeps one realtime multimodal model connected: it hears you continuously, sees the screen as it changes (about one frame per second while you talk, fewer when idle) and acts through tool calls while you are still speaking. It is separate from the `--live` flag, which only turns off dry-run.

- **Tools.** `act` runs command lines, `find` resolves a described target from the target app's accessibility tree first and falls back to a grounding model, `check` asks the decision model whether something is done, `say` shows text in the speech bubble, and `task` hands longer multi-step work to the regular planner.
- **Same safety.** Every action goes through the same gate as the rest of Freefall: confirmation for sends, deletes, payments and credentials, the Dry-run, Background and Drive modes, and Esc twice. Raw coordinates are only accepted near something `find` returned.
- **Privacy.** Live streams your voice and the whole screen to the Live model while it is on. In Private mode only the app you pick is captured and read: accessibility lookups read that app only and anything outside its windows is masked out of the frames. Password field values are never read in either mode.
- **Providers.** `live_provider` in `freefall.toml`: `gemini-live:<model>` (default) or `openai-realtime:<model>`. `qwen:<model>` (Qwen Omni realtime) is experimental and untested: the CLI can use it, the app never offers it. `fake:fixture` runs offline for tests.

Turn it on with **Live** in the app's popover, or headless with `app/build/freefall-client connect --target-app FixtureApp --mode background --live`. `freefall bench live` compares Live mode with the planner loop on `FixtureApp`. It reports the runs, success rate, and median and p95 latencies. For the first action it also splits the time into capture to model response, model response to input posted, and posted to result back. Add `--clients headless,overlay` to run the same requests with the companion overlay the app shows. Every run, failures included, goes to `results.json`.

Live mode is a preview. Results with real models are still being measured, and the OpenAI Realtime backend has not been run against the live API yet.

## The macOS app

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/freefall-app-popover-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="assets/freefall-app-popover-light.png">
    <img src="assets/freefall-app-popover-light.png" alt="The Freefall menu-bar popover: a field to ask Freefall to do something with a Control-Space hint, the Dry-run, Background and Drive mode switch, and a running task, Search for Jev, with its finished steps, a Press Search step waiting 3 seconds, and a Stop button." width="360">
  </picture>
  <img src="assets/freefall-app-onboarding-light.png" alt="Freefall onboarding, step 4 of 6: Pick a model, with a provider menu, the model name, a field to paste the key into the Keychain, and a link to use the Demo model instead." width="440">
</p>

Freefall for Mac is a menu-bar app in `app/` (Swift, macOS 14 or later). It captures the screen, streams it with your voice to the Freefall brain, and runs the brain's commands. Build it with the Command Line Tools; Xcode is not needed.

```bash
make app                             # .venv brain + app/build/Freefall.app, ad-hoc signed
make app-debug                       # same with a faster debug build
```

Every ad-hoc build has a new signature, and macOS ties Screen Recording, Accessibility, Input Monitoring and Microphone to it, so after a rebuild those permissions quietly stop working (System Settings still shows them on, for the old build). If you rebuild often, use `make app-stable`: it creates a self-signed signing identity in its own keychain on the first run (`app/scripts/local-identity.sh`) and signs every later build with it, so the permissions you grant once are kept. The identity stays on your Mac and is not a Developer ID. Switching an existing install from ad-hoc to `make app-stable` needs one last round of granting.

When nothing answers at the brain URL (`ws://127.0.0.1:8765/v1/session` by default), the app starts the brain from this folder's `.venv` (or with `uv run`) using the model you picked, and stops it when you quit. The key you paste in onboarding or Settings is stored in your login Keychain and handed only to that brain process, as its environment: never over the network, never to files or logs. Saving a key or picking another model restarts that brain, so a pasted key works right away. If something is missing, the popover says what to run. The brain's log is `~/Library/Logs/Freefall/brain.log`.

To run the brain yourself (another port, a remote machine, your own keys from the environment), start it first and the app uses it as is, or turn off "Start the brain automatically" in Settings. Keys saved in the app are not sent to a brain you started; export them before `freefall serve`:

```bash
freefall serve --provider openrouter:anthropic/claude-haiku-5.5 --decider openai:gpt-6-luna
```

**Talk: hold ⌃Space** (Control and Space) from any app, and let go when you are done. The default is ⌃⇧Space (Control+Shift+Space) on a Mac with more than one keyboard layout, because macOS switches the input source on ⌃Space there. Or type in the popover. The shortcut is shown on the last onboarding screen, under the popover's ask field and in Settings > Shortcuts. Before you have a model key, try an instant command such as "scroll down" from the onboarding dry run.

If short push-to-talk clips are transcribed in the wrong language, add an ISO 639-1 language code (such as `fr` for French or `zh` for Chinese) at the top level of the brain's `~/.config/freefall/config.toml`:

```toml
stt_language = "fr"
```

Restart the brain for the change to take effect (quit and reopen the app if it starts the brain for you). For a brain you start yourself, you can also set `FREEFALL_STT_LANGUAGE=fr`. The code goes to speech-to-text (OpenAI, Groq, a compatible server, whisper-local or Gemini) and tells the planner how to read you; Live mode detects the language itself. Leave it unset or empty to keep automatic language detection.

The on-device Canary model uses this setting for English (`en`), French (`fr`), German (`de`) and Spanish (`es`). With `auto` or another language, Canary keeps its usual language preference. On-device Parakeet and Whisper still detect the language themselves.

**Permissions.** Onboarding walks you through each one and opens the right System Settings page.

| Permission | Why |
|---|---|
| Screen Recording | frames for the model |
| Accessibility | pressing buttons, focusing fields and inserting text; posting input; noticing when you touch the mouse or keyboard |
| Microphone | push to talk, open only while the talk shortcut (⌃Space by default) is held |
| Input Monitoring | only if macOS refuses the listen-only input tap without it |

If screen capture cannot start, the overlay says why. Check Screen Recording for Freefall under System Settings > Privacy & Security; after granting it, quit and reopen Freefall, since macOS applies the permission only to a new launch. In Private mode, select an app and keep its window visible on the current desktop, then reconnect. Private mode never falls back to sharing your whole display.

**Four modes.** Pick one in the popover.

<p align="center">
  <img src="assets/freefall-feature-modes.png" alt="Three modes. Dry-run shows what it would do and clicks nothing. Background works inside the target app and your pointer never moves. Drive uses your real mouse and keyboard, and you move to take over. Esc twice stops everything.">
</p>

| Mode | What it does | Your pointer | When you touch the mouse or keyboard |
|---|---|---|---|
| Dry-run | Plans the input and shows the companion at the target. Posts nothing. | untouched | the current command stops |
| Background (app default) | Acts in the app it is working on through Accessibility (press, focus, insert text), else sends input to that app only. Another app can stay in front. | never moves | nothing: keep working in other apps |
| Drive | Uses the real mouse and keyboard, like a person. Needs "Allow Drive mode" in Settings. | moves | you take over: the command stops and held keys and buttons are released |
| Guide | Answers "how do I...?" out loud, then flies the companion to the right spot with a label and can circle, highlight or draw an arrow. Never clicks or types: the app refuses every acting command in this mode. | never moves | nothing: you are meant to follow along |

In Drive and Dry-run, moving the mouse or typing can interrupt a request while the model is still planning. Use the confirmation prompt normally when Freefall asks for approval.

In every mode, **Esc twice** within one second stops everything. Actions that need your confirmation show a countdown pill with Cancel and Now:

<p align="center">
  <img src="assets/freefall-app-confirm-light.png" alt="A confirmation pill over a Directory window: Press Search in 30 seconds, with Cancel and Now buttons, while the paused Freefall companion waits on the Search button." width="600">
</p>

The companion shows what Freefall is doing at a glance:

<p align="center">
  <img src="assets/freefall-app-states-dark.png" alt="The Freefall companion in seven states: Idle follows your cursor, Listening shows rings that follow your voice, Thinking shimmers, Working flies and leaves a trail, Paused is amber and still, Error shakes once with a plain message, Done has landed and verified.">
</p>

In Background mode, Freefall checks that Cmd+A selected the entire text field before replacing its contents.

Background mode is tested end to end against `FixtureApp`, a small test app in the package: Freefall typed into its search field and pressed Search, the result label read back "Results for Jev" through Accessibility, and the frontmost app stayed the same.

For scripts and CI there is a headless client with the same stack and no UI:

```bash
app/build/freefall-client doctor           # permissions, displays, keyboard layout
app/build/freefall-client connect --brain ws://127.0.0.1:8765 --mode background --target-app FixtureApp
```

Swift tests run offline (no capture, no microphone, no posted input; one test starts the brain from `.venv` on a free local port when it exists):

```bash
cd app && ./scripts/test.sh                # use this rather than plain `swift test` with only the Command Line Tools
```

## The Windows app: install and use

Freefall for Windows is the desktop app `freefall-windows-app` in `clients/windows`: a tray icon, a borderless panel drawn with the same colours, type and motion as the macOS app, and the Drop companion that follows your pointer.

This is a beta: see the [v0.3.3 release notes](docs/release-notes/v0.3.3.md) for what is new and known limits.

### 1. What you need

- Windows 10 or 11, 64-bit.
- A model that can see screenshots: an OpenRouter key or a Google Gemini key works well (see [Use any model](#use-any-model)).
- A speech-to-text key to talk to it: Google Gemini (`gemini:gemini-transcribe-live-1` streams words as you speak). You can always type instead.
- Python 3.11 or newer, and Rust (`cargo`) only when you build the app from source.

### 2. Install it

**Option A: the installer.** Open [this fork's releases page](https://github.com/Kamski18/freefall/releases) and download `Freefall-windows-x64.msi` under **Assets** of the latest beta (`v0.3.3`). Run it and follow the setup screens. The MSI is not signed yet, so Windows SmartScreen may warn you: click **More info** then **Run anyway**. It installs for all users in `C:\Program Files\Freefall`, puts its tools on your PATH, adds **Freefall** to the Start menu, and the Start menu entry runs the native window, which starts the bundled brain itself.

**Option B: from source.** In PowerShell, in the folder where you want the code:

```powershell
git clone https://github.com/Kamski18/freefall
cd freefall
python -m venv .venv
.\.venv\Scripts\pip install -e .
cargo build --release --locked --manifest-path clients\Cargo.toml -p freefall-windows --bin freefall-windows --bin freefall-windows-app
copy clients\target\release\freefall-windows.exe .venv\Scripts\
copy clients\target\release\freefall-windows-app.exe .venv\Scripts\
```

Then run `.\.venv\Scripts\freefall-windows-app.exe`, or add `.venv\Scripts` to your PATH and type `freefall-windows-app` from any folder. Run `.\.venv\Scripts\freefall.exe` the same way for the command line tools.

A source run does not show up in Windows search by itself. To add **Freefall** to the Start menu and the desktop, run this in PowerShell inside the repo folder:

```powershell
$exe = (Resolve-Path .\.venv\Scripts\freefall-windows-app.exe).Path
$link = (New-Object -ComObject WScript.Shell).CreateShortcut("$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Freefall.lnk")
$link.TargetPath = $exe
$link.WorkingDirectory = (Get-Location).Path
$link.Save()
Copy-Item "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Freefall.lnk" "$([Environment]::GetFolderPath('Desktop'))\Freefall.lnk"
```

If the build fails with `LNK1104`, the folder path is too long for the linker. Clone to a shorter path, or set `$env:CARGO_TARGET_DIR = "C:\ft"` for the build.

### 3. Add your keys

Open a PowerShell window and set the keys the app needs. `setx` saves them for your Windows user; open a new window after it for the change to apply.

```powershell
setx OPENROUTER_API_KEY "sk-or-..."   # the model that plans and reads the screen
setx GEMINI_API_KEY "AIza..."         # speech to text (voice) and Gemini models
```

You can use other providers instead: set their key variable the same way and name them in the config file below (see [Use any model](#use-any-model)). Check what Freefall sees (names only, never the key values). Installed from the MSI:

```powershell
& "$env:ProgramFiles\Freefall\brain\python\python.exe" -I -B -m freefall.cli doctor
```

Built from source:

```powershell
.\.venv\Scripts\freefall.exe doctor
```

Restart the app after setting or changing keys.

### 4. Pick your model and voice (optional)

Freefall works with no config file: it plans with OpenRouter's `google/gemini-3.1-flash-lite` and uses `decider = "local"` for safety checks. To choose your own, create `%USERPROFILE%\.config\freefall\config.toml` (in File Explorer, open your user folder and create `.config\freefall\config.toml`; or run `New-Item -ItemType Directory -Force "$env:USERPROFILE\.config\freefall"` and `notepad "$env:USERPROFILE\.config\freefall\config.toml"` in PowerShell) with:

```toml
provider = "openrouter:google/gemini-3.1-flash-lite"   # the model that plans
stt = "gemini:gemini-transcribe-live-1"               # live speech to text (partials while you speak; audio goes to Google)
decider = "local"                                     # safety checks, offline
drive_allowed = true                                  # lets the app switch to Drive mode
stt_language = "en"                                   # optional: "en", "fr", "ar", ...
wake_name = "jarvis"                                  # say this name to wake it (default: jarvis)
```

Restart the app after you change this file. Without an `stt` line, Freefall uses OpenAI speech to text and needs `OPENAI_API_KEY`. A `freefall.toml` in the folder where the brain starts also works, but that file may not set keys or endpoints.

### 5. Start the app and give it a task

1. Start `freefall-windows-app` (or **Freefall** from the Start menu). The panel opens, a tray icon appears at the taskbar corner, and a small Drop follows your pointer.
2. The app starts the brain itself (the `freefall serve` process, with no console window) when nothing answers on `127.0.0.1:8765`, or on the next free port when another Freefall's brain holds it. The header dot turns green and says **Ready**. The brain log is `%LOCALAPPDATA%\freefall\brain.log`; the app log (launches, brain starts, connection failures) is `%LOCALAPPDATA%\freefall\app.log`.
3. Pick a mode at the top of the panel (see the table below). **Drive** is the default: it uses your real mouse and keyboard and does any task, with no permission prompts. **Dry-run** shows what it would do and clicks nothing. **Background** needs a target app name, for example `chrome` or `notepad`; a field appears under the mode buttons.
4. Give the task: type it in the **Ask** field and press **Enter**, or hold **Ctrl+Space** from any app, say what you want, and let go. You can also say **jarvis** and then your request, or say a clear command such as "take a screenshot". For example: "open my calendar and show me what is important" or "read the MAT group on Telegram in Chrome and tell me what is upcoming due".
5. Watch the **Now** card in the panel. Each step appears as it runs, with a check or a cross, and the timer shows how long it has taken. The Drop shows a pill with the state word (**Thinking**, **Working**, ...) and a stop button.
6. Stop whenever you want: click the **Stop** button on the Now card or on the Drop pill, or press **Esc** twice within one second. In Drive mode, touching your mouse or keyboard stops the command at once and lets go of every held key and button.
7. When Freefall needs your approval (before a send, delete, payment or password), a **Confirm** card shows with a countdown ring, **Cancel** and **Now**. Click **Now** to allow the step or **Cancel** to refuse it.
8. Read the reply in the **Answer** card. The words type on smoothly; the same text appears in the bubble under the companion. **Copy** puts it on the clipboard; **Dismiss** hides it. Finished tasks stay under **Recent** with their duration.
9. To close the panel, press **Esc** or click **Hide**; the task keeps running and the tray icon stays. To stop everything, click **Quit** in the panel footer, or right-click the tray icon and choose **Quit**. That also stops the brain the app started.

### The panel, part by part

| Part | What it shows and does |
|---|---|
| Header | The Drop mark, the word "Freefall", a status dot and the state word: Ready, Listening, Thinking, Working, Paused, Waiting for you, Connecting, Error. |
| Companion | The Drop follows your pointer while asleep. When the wake name is heard it moves to the top centre and becomes an animated sphere (halo, orbiting sparks, soft bounce). A speech bubble under it shows the reply as the words type on, and a state pill with **Stop** shows while a task runs. |
| Sending line | What Freefall shares, or the brain's note or error in plain words. |
| Ask field | Your typed request. Enter sends it. Esc hides the panel. |
| Hint line | The talk shortcut (hold `Ctrl+Space`) and an instant example. |
| Wake name | The name that wakes Freefall, **jarvis** by default. Change it here and press Enter; it is saved in `config.toml` as `wake_name`. |
| Voice check | Room noise in dB, a live waveform of the microphone and a verdict: **Good**, **OK**, **Noisy** or **Too noisy**, with what to do. The verdict uses the room-noise floor: **Good** at -50 dB or less, **OK** to -38 dB, **Noisy** to -30 dB, **Too noisy** above -30 dB. Under it, the live transcript of what Freefall hears: partial words while you speak, then the final text. |
| Mode buttons | Dry-run, Background, Drive, Guide, with a note that says what the selected mode does. Background shows the target app field. |
| Answer card | The assistant's reply (`say` text) with **Copy** and **Dismiss**. The text types on smoothly (up to 0.9 s for a long reply); the companion bubble shows the same animation. |
| Now card | The running task: title, elapsed time, **Stop** button, and each step with a check or a cross. |
| Confirm card | A step that needs your approval: a countdown ring, **Cancel** and **Now**. |
| Recent | The last five tasks, with a check or a cross, the duration and the age. |
| Footer | **Hide** hides the panel to the tray. **Quit** stops the app and the brain it started. |

The panel follows the Windows light or dark theme. For testing, the environment variable `FREEFALL_THEME=light` or `FREEFALL_THEME=dark` forces one.

### The modes

| Mode | What it does | Your pointer and keyboard |
|---|---|---|
| Dry-run | Plans the steps on your real screen and shows where it would act. Nothing is clicked or typed. | Untouched. Moving the mouse or typing can interrupt it. |
| Background | Acts inside the target app only: presses buttons, focuses fields and types through Windows accessibility, else posts input to that app's windows. Another app can stay in front. | Your pointer never moves. Keep working in other apps. |
| Drive | Uses your real mouse and keyboard, like a person. Asks for your consent the first time. | Freefall moves them. Move the mouse or press a key to take over; the command stops and held keys are released. |
| Guide | Answers "how do I...?" questions on screen. It never clicks or types: acting commands are refused in this mode. | Untouched. You do the steps. |

### Voice

- **Always hearing.** The microphone stays open. Freefall hears you all the time and waits for its wake name, **jarvis** by default. Say "jarvis" (or the name in the **Wake name** field, saved in `config.toml` as `wake_name`) and the status becomes **Awake**. Then say what you want. You can also wake it with a clear English command, such as "open Notepad", "scroll down" or "take a screenshot", and skip the name for a one-shot request. While it waits, unclear speech and other languages are ignored. Say "stop" to stop the task and go back to waiting for the wake name. It still hears you after "stop".
- **Animated companion.** While asleep, the Drop follows your pointer. When the wake name is heard, it moves to the top centre and becomes a glowing sphere with a halo, orbiting sparks and a soft bounce. A speech bubble under it types out each reply smoothly. Say "stop" to put it back to sleep and let it follow your pointer again.
- **Spoken confirmations.** When Freefall asks before a step (for example, closing an app or sending an email), the panel opens with the Confirm card without taking focus from your app. Say "yes" to allow it or "no" to refuse it, or click **Now** / **Cancel**. A new spoken request replaces the running task.
- **Standing rules.** Say "jarvis, from now on, send the email whenever I snap my finger". Freefall saves the rule in `%USERPROFILE%\.config\freefall\triggers.json`. When you snap your fingers, it starts the saved request. Sending still needs a confirmation: snap again or say "yes".
- Hold **Ctrl+Space** from any app and speak. The status becomes **Listening**. Let go of the keys when you are done and the status becomes **Thinking**. Push to talk still works while wake mode is on.
- The microphone stays open between talks, so the first word is not cut off.
- With streaming speech to text (`gemini:gemini-transcribe-live-1`), words show while you speak and the final text is ready quickly after you let go. Other speech-to-text models run after you let go. The text goes to the planner like a typed request. Say "stop" to stop a task, like Esc twice.
- If nothing happens, read the note under the header and `%LOCALAPPDATA%\freefall\brain.log`. A missing speech-to-text key, or an OpenAI key without credit, shows there as an error.
- **Voice check.** The panel shows a live waveform and the room noise level. If the verdict says **Noisy** or **Too noisy**, move closer to the microphone or lower the background sound so the wake name is heard. The room noise is the quiet floor of the last 6 seconds, and the check uses the same threshold as the wake detector.
- **Live transcript.** While you speak, the panel shows partial words under the waveform. When you stop, the final text replaces it and the request starts. With streaming speech to text, partial words start as soon as you speak. Other models show partial words after 2 seconds of speech.
- Windows Settings > Privacy & security > Microphone must allow desktop apps.
- Set `stt_language` in the config if short requests come out in the wrong language. Leave it out to detect the language automatically.

### Instant commands (no model, about a millisecond)

Simple requests skip the model and run at once, through the same safety checks and mode:

| Say or type | What it does |
|---|---|
| take a screenshot, screenshot | Copies the whole screen to the clipboard at full resolution. No Snipping Tool and no model call. See [Screenshots and copy](#screenshots-and-copy). |
| google cats, search the web for cats, look up cats | Opens a Google search in your default browser. |
| scroll up, scroll down, scroll down more | Scrolls at your pointer (spoken) or the screen centre (typed). |
| scroll down a page, half a page, 2 pages | Scrolls by whole or part pages; "page up" and "page down" also work. |
| scroll to top, go to the bottom | Jumps to the top or bottom of the page. |
| next tab, previous tab | Presses Ctrl+Tab or Ctrl+Shift+Tab. |
| close this tab, close tab | Presses Ctrl+W in a browser (Cmd+W on macOS). Asks for confirmation first. |
| zoom in, zoom out | Presses Ctrl+= or Ctrl+-. |
| find, back, forward, reload, new tab | Presses the browser shortcut (find, back, forward, reload and new tab work only in a known browser). |
| copy, paste, cut, select all | Presses Ctrl+C, Ctrl+V, Ctrl+X or Ctrl+A in the active app. |
| undo | Presses Ctrl+Z (Cmd+Z on macOS). |
| volume up, volume down 10%, slow down the volume like 10% | Raises or lowers the volume (each key press is about 2% on Windows); also mute and unmute. |
| press ctrl+t, press return | Presses the keys you name. |
| click, double click, right click | Clicks where your pointer is when you let go of the talk keys (spoken only). |
| type hello, type "see you at 5, ok" | Types the text. |
| open Chrome, open Notepad, open Downloads | Opens the app or folder. |
| open example.com | Opens a web page in your default browser. |
| stop | Stops the task, like Esc twice. |
| again, a little more | Repeats your last scroll within 15 seconds. |

Everything else goes to the model.

### Screenshots and copy

- **Full screen.** Say or type "take a screenshot" (also "capture the screen" or "screenshot"). Freefall copies the whole screen to the clipboard at full resolution in about a millisecond, with no model call and without the Snipping Tool or Win+Shift+S. Paste with Ctrl+V in any app that takes pictures.
- **A region.** The planner can also write `copy X Y W H` to copy one part of the screen, for example a dialog box or an error message. Freefall takes a full-resolution still of that region, pads the edges by a small margin so letters are not cut off, and puts the picture on the clipboard.
- **Drive animation.** In Drive mode, the pointer glides smoothly from the top-left corner to the bottom-right corner of the copied region while a thin selection outline grows with it, then stays for a moment so you see what was copied. Background mode copies without moving the pointer; Dry-run plans the copy and puts nothing on the clipboard.
- **No Snipping Tool.** The Windows app uses its own selection outline and the Windows clipboard directly. It never opens the Snipping Tool or sends Win+Shift+S.

### Planner swarm

Freefall starts each task with the fast planner model from your `provider` setting. If that model gets stuck, repeats the same actions without progress, has every action refused or keeps failing, the brain switches to a stronger backup model for the rest of the task. The backup is tried only when the fast model fails and only when its API key is set; a normal task never calls it.

With a Gemini or OpenRouter key, the default backup candidates are Gemini and OpenRouter vision models (for example `gemini:gemini-3.5-flash-lite` after `gemini:gemini-3.1-flash-lite`). Each model keeps its own failover chain, so a provider with no credit or a network error also falls back to the next model in its chain. Swarm switches are recorded in the brain log as `swarm_escalate` with the reason.

### One app at a time (Private mode)

With a target app in Background mode, Freefall limits itself to that app: it captures only that app's windows and reads only that app's accessibility elements. The model then gets the app's elements as a numbered list (`#12 button "Search"`) and can act on them with `press #12`, `type #12 "hello"` or `focus #12`. Windows draws its yellow capture border around the shared app while the run lasts. The target name is the program name without `.exe`: `notepad`, `chrome`, `msedge`, `explorer`.

### Hotkeys

| Keys | Where | What it does |
|---|---|---|
| **Ctrl+Alt+Space** | Anywhere | Open the panel, or hide it if it is open. |
| **Ctrl+Alt+Q** | Anywhere | Quit the app. |
| **Ctrl+Space** (hold) | Anywhere | Talk to Freefall. Let go to send. |
| **Enter** | Ask field | Send the task. |
| **Esc** | Ask or target field, or the panel | Hide the panel. The running task keeps going. |
| **Esc, Esc** (twice within 1 second) | Anywhere | Stop everything at once: the task, Live mode, and every held key or mouse button. |
| Tray icon click or double-click | Taskbar corner | Open or hide the panel. |
| Tray icon right-click | Taskbar corner | **Open Freefall** or **Quit**. |
| Click **Stop** | Now card or Drop pill | Stop the running task. |
| Click **Now** or **Cancel** | Confirm card | Allow or refuse the step that waits for you. |

The Esc-twice monitor counts only your own key presses; keys the agent presses itself do not count.

### Command line on Windows

The app is a thin window around the same brain and client core as the command line:

```powershell
freefall-windows-app --mode dry-run                      # the window; modes: dry-run, background, drive
freefall-windows-app --mode background --target notepad  # with a target app from the start
freefall-windows-app --quit                              # stop a running window and the brains it started

freefall serve                                           # the brain on its own (the app does this for you)
freefall doctor                                          # keys, model, speech to text, and what to fix
freefall-windows --text "open Notepad" --mode dry-run    # headless client, prints commands, no window
freefall replay runs\                                    # timing table of the last run
```

### Not in the Windows app yet

- Spoken replies and Live mode.
- Onboarding, and the History and Settings windows: edit `%USERPROFILE%\.config\freefall\config.toml` instead.
- A floating confirmation pill next to the Drop: approvals show in the Confirm card in the panel.
- Drawings and ink in Guide mode, and the flight or trail animation to the target.
- Reading web pages as text: Chrome content is read from the screenshot and, with a target app, from its accessibility list.

### If something goes wrong

- The header says **Not reachable** or **Connecting**: the note under it shows the error and where the logs are. Check `%LOCALAPPDATA%\freefall\app.log` (launches, brain starts, connection failures) and `%LOCALAPPDATA%\freefall\brain.log` (the brain's output).
- A task fails at once with a key error: check `freefall doctor` and that you opened a new terminal after `setx`.
- Voice does nothing: check `stt` in the config file, the key, and the microphone permission in Windows Settings. Try typing the same request to see whether the planner works.
- Clicking **Drive** makes the session close: add `drive_allowed = true` to `%USERPROFILE%\.config\freefall\config.toml`, then restart the app.
- Closing an app or tab seems to do nothing: look for the **Confirm** card (the panel opens by itself) and click **Now**, or say "yes". In Drive mode, Freefall hands focus back to your app before it sends the close keys.
- Wake mode does not wake: check the **Voice check** verdict. If it says **Noisy** or **Too noisy**, move closer to the microphone or lower the background sound and say the wake name again. Check that the wake name matches the **Wake name** field.
- A screenshot is missing or blank: check the mode at the top of the panel. Dry-run plans the copy and puts nothing on the clipboard; use Drive or Background mode.
- A snap rule does not run: check that it was saved in `%USERPROFILE%\.config\freefall\triggers.json`, and say "jarvis, from now on, send the email whenever I snap my finger" again. Snaps need a loud sharp sound close to the microphone.
- The Drop stays on screen: it is the companion. It goes away when you click **Quit** (panel footer or tray menu) or run `freefall-windows-app --quit`.
- Slow first request after a fresh start: the brain opens its network connections when it starts; the first request can still take an extra second.

## Use it from other agents (MCP)

`freefall mcp` serves MCP over stdio. For HTTP, set `FREEFALL_MCP_TOKEN` to a random secret generated with `openssl rand -hex 32`, start `freefall mcp --http 127.0.0.1:8766`, and send `Authorization: Bearer <token>` on every request to `http://127.0.0.1:8766/mcp`. Put your provider keys in the environment the server starts in. If a client cannot find `freefall`, use the full path from `command -v freefall`.

Claude Code:

```bash
claude mcp add freefall -- freefall mcp
```

Codex (`~/.codex/config.toml`):

```toml
[mcp_servers.freefall]
command = "freefall"
args = ["mcp"]
```

Cursor (`.cursor/mcp.json`):

```json
{ "mcpServers": { "freefall": { "command": "freefall", "args": ["mcp"] } } }
```

Tools:

| Tool | What it does |
|---|---|
| `freefall_observe` | Latest screen frame plus label, mode and tasks |
| `freefall_run_task` | Start a task (`text`, `mode`, optional `provider` and `decider`); returns a task id |
| `freefall_task_status`, `freefall_tasks` | Follow one task or list them |
| `freefall_act` | Send command lines, validated and passed through the safety gate |
| `freefall_decide` | Ask the decision model typed questions about the current frame |
| `freefall_point` | Hand one mouse step (`Click the "Apply" button`) to the optional pointer lane |
| `freefall_stop` | Stop the planner and cancel pending commands |
| `freefall_set_mode` | Switch between `dry-run`, `background`, `drive` and `guide` while idle |

Run `freefall serve` with the app connected and the MCP server drives the app through the same brain. With no app connected, it captures the screen itself and runs in dry-run only.

## Use any model

| Provider string | Uses |
|---|---|
| `openai:<model>` | OpenAI Responses API, streamed |
| `openai-realtime:<model>` | OpenAI Realtime over WebSocket |
| `anthropic:<model>` | Anthropic Messages API, streamed |
| `gemini:<model>` | Google Gemini, streamed |
| `gemini-live:<model>` | Gemini Live API (audio and frames in) |
| `gemini-computer-use:<model>` | Gemini Computer Use, actions converted to commands |
| `openrouter:<model id>` | any model on OpenRouter, e.g. `openrouter:anthropic/claude-haiku-5.5` |
| `deepseek:<model>` | DeepSeek Chat Completions, streamed with thinking off, e.g. `deepseek:deepseek-flash` (`deepseek-v4-pro` cannot read images) |
| `nvidia:<model>` | NVIDIA NIM OpenAI-compatible API, e.g. `nvidia:nvidia/nemotron-3.5-super-vl-120b-a12b` (vision; reasoning off by default) |
| `ollama:<model>`, `lmstudio:<model>`, `vllm:<model>`, `openai-compatible:<model>` | local or self-hosted servers |
| `chatgpt:` or `chatgpt:<model>` | your ChatGPT plan, no API key: runs the Codex CLI you installed and signed in with (`codex login`), locked down (no shell, apps, web search or MCP servers, read-only, ephemeral) to one tool that returns command lines. In the app: Settings > Models > Use my ChatGPT plan |

Decision models (`--decider`): `openai:gpt-6-luna` (OpenAI Decisions API), `structured:<provider string>` (JSON answers from any provider above), `jev` (TypeSafe), `jev:openrouter:typesafe/jev-1.14` (Jev through OpenRouter's Decisions API, same OpenRouter key as the planner), `nemotron` (NVIDIA Nemotron 3.5 Decision 8B on your own vLLM or SGLang server, no key, text only: frames are not sent, the safety gate keeps its offline check as a floor, a malformed or empty reply asks instead of running, and Live mode's `check` tool and MCP `decide` do not work; `FREEFALL_NEMOTRON_BASE_URL`, default `http://127.0.0.1:8000/v1`), `local` (offline heuristics, used when no key is set).

With `run --voice`, Freefall keeps listening if speech-to-text fails or the decision model cannot tell whether you were addressing it. While waiting for the first request, it reports each kind of failure once and points you to `--stt` or `--decider`.

With `run --voice-file`, the decision model checks whether you were addressing Freefall. If the model gives no answer, Freefall skips that utterance and keeps listening. When the file ends without an accepted request, the command exits with code 3 if transcription or a decision failed, or code 1 for silence or background speech alone.

Speech-to-text (`--stt`) for push to talk: `openai:gpt-4o-mini-transcribe` by default, `deepseek:asr`, `gemini:<model>`, or on this computer, with no key (table below). `freefall serve` and the app use `deepseek:asr` by themselves when DeepSeek is the model and no OpenAI key is set.

| Model | Download | Notes |
|---|---|---|
| `parakeet:v3` | 670 MB | recommended, 25 European languages |
| `canary:180m-flash` | 580 MB | English, French, German or Spanish, selected with `stt_language` or your system preference |
| `whisper:small` | 250 MB | 99 languages, weaker on single words |
| `whisper:turbo` | 1.1 GB | 99 languages, slow on Intel Macs |

In the app, download and pick one in Settings > Voice. From the command line: `freefall speech-model install parakeet:v3`, then `freefall serve --stt parakeet:v3`. The speech engine (ONNX Runtime, about 121 MB) comes with Freefall.dmg; a source install adds it when its Python is 3.12 or 3.13 (`make app`, or `pip install -e '.[local-stt]'`). Nothing installs Python packages later: Settings > Voice only downloads the model. While a model here is in use, your voice stays on this Mac and Live mode stays off. Files come from Hugging Face, pinned to a revision and checked by SHA-256; a copy already downloaded by Handy is reused. After that, transcription is offline. Parakeet and Canary are by NVIDIA (CC BY 4.0), Whisper by OpenAI; the ONNX files are by istupakov and onnx-community.

To remove a downloaded model, run `freefall speech-model remove <model>`, for example `freefall speech-model remove parakeet:v3`. If Windows says a file is in use, close the program using the model and retry. The command prints `missing` once the model folder is gone.

Keys are read from environment variables (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `OPENROUTER_API_KEY`, `DEEPSEEK_API_KEY`, `NVIDIA_API_KEY`, ...) at call time and never written to disk. Use another variable name with `--key-env anthropic=MY_CLAUDE_KEY`. See `.env.example`.

Pointer lane (optional): with `FREEFALL_POINTER=dexter` and `FREEFALL_DEXTER_URL=ws://host:port/ws` pointing at a running Dexter-1 server, the planner can write `point "Click the \"Apply\" button"` and a small pointer model finds the target. The clicks, scrolls and drags it returns go through the same safety gate and modes. It only sees frames of the one app the client targets. On an M1 Pro (MLX) a step takes about 0.95 s; a 4090-class GPU is built for about 0.13 s. `freefall doctor` checks the connection. The instruction text and the app's frames go to that server: for a remote one use `wss://` or an SSH tunnel and set `DEXTER_SERVER_KEY` (server) and `FREEFALL_DEXTER_KEY` (Freefall); `ws://` to another host is refused unless `FREEFALL_DEXTER_ALLOW_CLEARTEXT=1`.

## Why it feels fast

- **Continuous screen, not screenshot turns.** Frames stream in as the screen changes, so the planner always sees a recent picture without waiting for a capture step.
- **Commands dispatched line by line.** The first click runs while the model is still writing the second line.
- **Quick judgments on a decision model.** Yes/no and pick-one questions go to a model built for them instead of the planner. On one screenshot, five typed judgments took 736 ms on the OpenAI Decisions API versus 2,619 ms to first text on the Responses API (single run, not a benchmark).
- **Risk checks overlap with streaming.** Each command is assessed as soon as its line arrives, so safety does not wait for the whole reply.

Measured from the end of speech to feedback, the first action and the first answer: [BENCHMARKS.md](BENCHMARKS.md). The benchmark runs offline with no model or network (`make bench-speed`), and the page is rendered from the committed raw runs.

## Freefall compared

<p align="center">
  <img src="assets/freefall-feature-compare.png" alt="Freefall compared with the two products in the table below on open source, models, platforms and price. Freefall: MIT, any model, macOS, free apart from your model usage.">
</p>

| | Freefall | OpenAI Skydive | HeyClicky |
|---|---|---|---|
| Open source | Yes, MIT | No | No (an old MIT snapshot exists) |
| Models | Any: OpenAI, Anthropic, Gemini, OpenRouter, local | OpenAI only | Chosen by the vendor |
| Platforms | macOS; Windows and Linux in preview | macOS | macOS and Windows |
| Price | Free, you pay your model usage | ChatGPT Pro, from $100 a month | Free tier, $20 and $100 plans |

Details for other products as of December 2026.

## Command grammar

```
move X Y            click X Y [left|right|middle] [xN]     double X Y
drag X1 Y1 X2 Y2    scroll X Y DX DY                        type "text"
press KEY[+KEY]     hold KEY | release KEY                  wait MS
hold mouse [left|right|middle] | release mouse
inspect X Y W H     say "short spoken reply"                done "summary"
task add "..." | task activate ID | task done ID | note "..."
point "Click the \"Apply\" button"   (pointer lane, when configured)
press #N            type #N "text"      focus #N             (accessibility element N)
open "Safari"       open "Downloads"                        (open an app or a folder)
open "https://example.com"   open "mailto:hello@example.com"  (Mac app, web page or mail draft)
point X Y ["label"] | point #N ["label"]                     (Guide mode: show, never act)
circle X Y R        arrow X1 Y1 X2 Y2   highlight X Y W H    clear   (ink on the overlay)
```

**Instant commands.** These requests skip the model: the brain matches them first and sends the lines above through the same safety gate and mode.

| Say or type | Runs |
|---|---|
| scroll up / down [N], scroll down a bit | `scroll` at the pointer (push to talk) or the screen centre |
| next tab, previous tab | `press control+tab`, `press control+shift+tab` |
| zoom in, zoom out | `press cmd+=`, `press cmd+-` |
| press cmd+t, press return | `press ...` |
| click, double click, right click | at the pointer when you release the talk shortcut (⌃Space by default) |
| type hello, type "see you at 5, ok" | `type "..."` (quote text that reads like a task) |
| open Safari, open the Downloads folder | `open "..."`: Background opens without taking focus, Drive brings it forward, Dry-run only checks the name |
| open example.com, open github.com/trending | The Mac app adds `https://` to a bare domain and opens it in the default browser. Private mode requires the shared browser. |
| open mailto:hello@example.com?subject=Hello%20there | Start a draft in the default mail app. Only `subject` and `body` are supported. Private mode refuses mail drafts. |
| again, a little more | repeats the last scroll (or half of it) within 15 seconds |

On macOS, `open` can use an app's localized display name even when the Mac uses a different language. After trying filenames and running apps, Freefall checks names and bundle identifiers in the usual Applications folders. A translated name never wins over another app's filename, bundle identifier or Info.plist name. If several installed apps match at the same level, nothing opens: use the exact filename or the bundle identifier. In Private mode, `open` still opens only the shared app, whichever of its names you use.

Coordinates are screenshot pixels; the executor maps them to screen points. When the app limits itself to one target app, each turn also lists that app's accessibility elements as `#N`, and the model can act on an element by its number instead of guessing pixels. The app checks the element again right before acting and refuses if it changed.

For models that use a 0–1000 grid, Guide scales each point of a pen or marker stroke to the screenshot. It clips the bounds of boxes, highlights, ellipses and eraser marks to the frame. If both ends of a line or arrow land on one pixel, Guide rejects it.

## What leaves your computer

While Freefall runs, it streams your screen to the model you pick, like other screen agents. The first time, one screen says so before any frame is sent: "Freefall sends your screen, your voice and the text of the app you are using to <provider>, while it is running." You accept it once. While it is connected, the menu bar shows what goes where: "Screen → OpenAI" while it works for you, "Shared with OpenAI when you ask" while idle, and "OpenRouter (Google model)" when a router passes your request on.

| What | Whole screen (default) | Private mode (one app) |
|---|---|---|
| Screen frames | Every window on the display you use | That app's windows only, the rest black |
| Voice | While you hold the talk shortcut (⌃Space by default), or always while Live is on | Same |
| Accessibility text | The app being acted on; never password fields | That app only; never password fields |

| Who gets it | What | How often |
|---|---|---|
| Your model (OpenRouter, OpenAI, Anthropic, Google, DeepSeek) | Newest frame, task, accessibility text, your notes for the app in use | Once per planning turn |
| Live model (Google by default, or OpenAI) | Voice and screen | While Live is on: about 1 frame a second while you talk |
| DeepSeek, if it is your model, no OpenAI key is saved and no speech model on this Mac is selected | Push-to-talk audio | Per push to talk |
| OpenAI, if its key is saved | Push-to-talk audio, unless a speech model on this Mac is selected; the action and frame for the safety check | Per push to talk; per click or typed text |

A local model keeps it all on your Mac. Settings > Privacy switches between the whole screen and Private mode.

## Safety

Freefall acts for you and stays out of your way, and you can always stop it:

- **Background by default in the app.** It acts in your apps while your pointer stays put. Dry-run (plans, posts nothing) and Drive (real mouse and keyboard, its own opt-in in Settings) are one click away. The command line stays dry-run unless you pass `--live` and confirm.
- **Asks only before what you cannot undo.** Sending a message or email, deleting, purchases and payments, and entering credentials ask first. Everything else runs without a prompt. Settings > Safety turns confirmations off entirely.
- **Esc twice stops everything.** Press it twice within one second; held keys are released. `--live` refuses to start if it cannot listen for this.
- **Your input wins.** In the CLI and in the app's Drive and Dry-run modes, moving the mouse or typing stops the agent. In Background mode you keep working in other apps while it acts, and Esc twice still stops it. With a gamepad, head pointer or other assistive pointer, set Settings > Safety > Pointer tolerance to Assistive: pointer drift no longer counts as taking over, while a deliberate move, a click or a key still does.
- **Passwords stay out.** Password and secure field values are never read or sent.
- **No telemetry.** Timing logs stay on your machine under `runs/`. Frames go only to the model providers you choose; use a local model if that is not acceptable.
- **MCP stays local.** HTTP binds to `127.0.0.1` and requires a bearer token. Anyone with the token can use the same brain and see screen images. Share it only with trusted clients.

Report vulnerabilities privately; see [SECURITY.md](SECURITY.md).

## FAQ

**Do I need an API key?** Not to try it: the Demo model is scripted and runs offline, and a local model through Ollama needs no key. For real work, one OpenRouter key gives you most models; OpenAI, Anthropic and Gemini keys work directly.

**Where do my keys go?** The app keeps them in your login Keychain and passes the ones the brain needs (your model's key, the Live model's key, and OpenAI's for voice) to the brain it starts, as environment variables of that one process. A brain you start yourself, and the command line, read your environment instead. Keys are never written to files or logs, and provider errors that echo a key back are scrubbed before they are shown or logged.

**What leaves my Mac?** Your whole screen while Freefall runs (or one app's windows in Private mode), your voice while you hold the talk shortcut (⌃Space by default) or while Live is on, and the text of the app you are using, sent to the providers you picked. See [What leaves your computer](#what-leaves-your-computer). There is no telemetry. Pick a local model if nothing should leave the machine.

**Will it take over my mouse?** Only in Drive mode, which you have to allow in Settings. Dry-run posts nothing, and Background acts in your apps while your pointer stays put. Esc twice stops everything in every mode.

**What does `network (cache write failed)` mean in `freefall models`?** The list is fresh, but Freefall could not save it for offline use. Check that the `catalog` folder under your configured `data_dir` is writable, then retry with `--refresh`.

**Do I need Xcode?** No. The Command Line Tools build and test everything.

**The app says it cannot find its brain.** Run `make app` in the Freefall folder (it records where the brain lives), then click Retry. `make doctor` explains anything else that is missing.

**Windows or Linux?** This fork publishes a beta Windows MSI (the native desktop app) on [this fork's releases page](https://github.com/Kamski18/freefall/releases); follow [The Windows app: install and use](#the-windows-app-install-and-use). Upstream v0.2.0 has a Windows preview and a Linux preview (an AppImage for X11 and Wayland) on the [upstream releases page](https://github.com/walidboulanouar/freefall/releases). They still need testing on real machines, so expect rough edges and please report what you find.

<a id="intel-mac"></a>**Intel Mac?** Not supported in v0.2.0, and not tested. `Freefall-macOS.dmg` is built for Apple silicon only. A source install (`make app`) stops at the `cryptography` package: since version 49 it ships no ready-made wheel for Intel Macs, so pip builds it, which needs a Rust toolchain and OpenSSL 3 (macOS only has LibreSSL). Freefall does not pin an older `cryptography` because those versions have known security advisories. To try anyway, at your own risk: install Rust with [rustup](https://rustup.rs) and OpenSSL 3 (for example Homebrew's `openssl@3` formula), then run `export OPENSSL_DIR="$(brew --prefix openssl@3)"` and `make app` (the [cryptography install docs](https://cryptography.io/en/latest/installation/#building-cryptography-on-macos) have the details). Other parts may still not work on an Intel Mac.

## Roadmap

- Signed and notarized app downloads, so you do not need to build the app yourself.
- MCP server: more tools and remote brains.
- More providers and decision backends.
- Published latency benchmarks across models.

## Contributing

Pull requests are welcome. Tests run offline with no network and no real input. Read [CONTRIBUTING.md](CONTRIBUTING.md) for setup and the rules that keep this safe to run on people's machines.

```bash
make test                     # Python tests, then Swift tests (CI runs the same on macOS)
```

## License

MIT. See [LICENSE](LICENSE).

The optional pointer lane talks to [Dexter-1 0.8B](https://huggingface.co/SteelmanLabs/Dexter-1-0.8B) by Steelman Labs, whose model and [server code](https://github.com/Steelman-Labs/dexter) are licensed under Apache 2.0. Neither is bundled; you run the server yourself.
