//! The native Windows window: the macOS popover, drawn with the same design
//! tokens (Theme.swift) in Win32 + GDI+.
//!
//! Tray icon, a borderless panel (status, ask field, mode segments, target app,
//! current task with steps, answer, confirmation, recent tasks, footer),
//! Ctrl+Alt+Space to open it. The work runs in the shared client core on a
//! worker thread (same 10 Hz capture tick and change-gated frames as the CLI),
//! so the window only draws and forwards clicks.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(not(windows))]
fn main() {
    eprintln!("the Freefall window runs on Windows only");
}

#[cfg(windows)]
fn main() {
    app::run();
}

#[cfg(windows)]
mod app {
    #![allow(dead_code)]
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};
    use std::ffi::c_void;
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Child, Command as Proc, Stdio};
    use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use freefall_client_core::privacy::CaptureScope;
    use freefall_client_core::protocol::brain::Speaker;
    use freefall_client_core::protocol::{BrainEvent, DEFAULT_BRAIN_URL, Mode, Point};
    use freefall_client_core::safety::ConfirmPolicy;
    use freefall_client_core::transport::WsTransport;
    use freefall_client_core::{Client, ClientConfig};
    use freefall_windows::win;

    use windows::Win32::Foundation::*;
    use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::Graphics::GdiPlus::*;
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::Win32::System::Threading::{
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE, OpenProcess, PROCESS_SYNCHRONIZE,
        SetWaitableTimer, TIMER_ALL_ACCESS, WaitForSingleObject,
    };
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, GetFocus, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey,
        ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, UnregisterHotKey,
        VK_CONTROL, VK_MENU, VK_Q, VK_SPACE,
    };
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::{PCWSTR, w};

    const W: f32 = 360.0;
    const WM_REFRESH: u32 = WM_APP + 1;
    const WM_TRAY: u32 = WM_APP + 2;
    /// The companion's own high-rate tick (its follow clock, not the panel's).
    const WM_BUDDY_TICK: u32 = WM_APP + 3;
    const HOTKEY_ID: i32 = 1;
    /// Ctrl+Alt+Q anywhere quits the app, like the tray menu's Quit.
    const HOTKEY_QUIT_ID: i32 = 2;
    const TIMER_ID: usize = 1;
    /// UI tick: 60 fps while something animates, 4 Hz when the panel is idle.
    const TICK_MS: u32 = 16;
    /// Microphone chunks drawn in the voice check waveform.
    const WAVE_BARS: usize = 44;
    /// Chunks (0.5 s) before the room verdict settles; also the brain's calibration size.
    const WAKE_CAL_CHUNKS: usize = (500 / win::mic::CHUNK_MS) as usize;
    /// Recent mic chunks (6 s) used to compute the room-noise floor.
    const ROOM_WINDOW: usize = (6000 / win::mic::CHUNK_MS) as usize;

    const ID_ASK: usize = 101;
    const ID_TARGET: usize = 102;
    const ID_WAKE: usize = 103;

    const FRAME_EVERY: Duration = Duration::from_millis(100);

    // ---------------------------------------------------------------- theme

    fn argb(rgb: u32, a: u8) -> u32 {
        ((a as u32) << 24) | (rgb & 0x00FF_FFFF)
    }

    /// Mix a colour toward white: the lit side of the sphere.
    fn lighter(rgb: u32, f: f32) -> u32 {
        let ch = |s: u32| {
            let v = (rgb >> s) & 0xFF;
            (v as f32 + (255.0 - v as f32) * f) as u32
        };
        (ch(16) << 16) | (ch(8) << 8) | ch(0)
    }

    fn cref(rgb: u32) -> COLORREF {
        COLORREF((rgb & 0xFF) << 16 | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF))
    }

    /// Seconds an answer takes to type on: 22 ms a character, capped at 0.9 s
    /// (the macOS bubble's pace, so long answers still finish promptly).
    fn type_seconds(text: &str) -> f32 {
        (0.022 * text.chars().count() as f32).min(0.9)
    }

    /// The part of `text` shown `age` seconds after it arrived, eased so the
    /// reveal glides instead of lurching. Never past the whole text.
    fn typed_prefix(text: &str, age: f32) -> &str {
        let total = text.chars().count();
        if total == 0 || age <= 0.0 {
            return "";
        }
        let dur = type_seconds(text);
        if age >= dur {
            return text;
        }
        let t = age / dur;
        let e = t * t * (3.0 - 2.0 * t);
        let shown = ((e * total as f32).ceil() as usize).min(total);
        match text.char_indices().nth(shown) {
            Some((i, _)) => &text[..i],
            None => text,
        }
    }

    /// RMS level of one PCM16 mono chunk in dBFS (the brain's rms_dbfs).
    fn pcm_dbfs(pcm: &[u8]) -> f32 {
        let mut acc = 0.0f64;
        let mut n = 0u32;
        for c in pcm.chunks_exact(2) {
            let s = i16::from_le_bytes([c[0], c[1]]) as f64 / 32768.0;
            acc += s * s;
            n += 1;
        }
        if n == 0 || acc <= 0.0 {
            return -120.0;
        }
        (20.0 * (acc / n as f64).sqrt().log10()) as f32
    }

    /// A chunk level as a 0..1 bar height: -60 dBFS is the floor, 0 dBFS full.
    fn wave_unit(db: f32) -> f32 {
        ((db + 60.0) / 60.0).clamp(0.04, 1.0)
    }

    /// One bar of the voice waveform: the newest chunk is the rightmost bar
    /// at once, and every older bar slides toward the next chunk by `phase`
    /// (0..1 through the chunk time since it arrived), so the wave moves every
    /// frame without trailing the mic. None before the first chunk (leading
    /// bars stay dark). `wave` is oldest first, bar 0 the left.
    fn wave_bar(wave: &[f32], i: usize, bars: usize, phase: f32) -> Option<f32> {
        let n = wave.len();
        if n == 0 || i + n < bars {
            return None;
        }
        let src = i + n - bars;
        let cur = wave[src];
        let next = wave.get(src + 1).copied().unwrap_or(cur);
        Some(cur + (next - cur) * phase)
    }

    /// The quiet fifth of the first half second: the brain VAD's room floor.
    fn room_floor(levels: &[f32]) -> f32 {
        let mut v = levels.to_vec();
        v.sort_by(|a, b| a.total_cmp(b));
        v[v.len() / 5]
    }

    /// Whether the current room suits the wake word, with advice and a tone.
    fn room_verdict(noise_db: f32, ready: bool, failed: bool) -> (&'static str, &'static str, Tone) {
        if failed {
            return (
                "No mic",
                "Microphone unavailable. Check Windows privacy settings.",
                Tone::Bad,
            );
        }
        if !ready {
            return ("Starting", "Listening to the room. Wait a moment.", Tone::Hold);
        }
        if noise_db <= -50.0 {
            ("Good", "Suitable for voice wake. Room is quiet.", Tone::Ready)
        } else if noise_db <= -38.0 {
            ("OK", "Usable. Light background noise.", Tone::Hold)
        } else if noise_db <= -30.0 {
            ("Noisy", "Not ideal. Move closer or lower the noise.", Tone::Bad)
        } else {
            ("Too noisy", "Not suitable. Move closer or quiet the room.", Tone::Bad)
        }
    }

    /// Record one mic chunk for the voice check card.
    fn record_audio(s: &mut Shared, chunk: &[u8]) {
        let db = pcm_dbfs(chunk);
        s.mic_failed = false;
        s.wave.push(wave_unit(db));
        s.wave_at = Instant::now();
        if s.wave.len() > WAVE_BARS {
            let drop = s.wave.len() - WAVE_BARS;
            s.wave.drain(0..drop);
        }
        // The room floor follows the last 6 s, so a fan turned on or off shows
        // in the verdict within seconds. Digital silence from a starting mic
        // says nothing about the room.
        if db > -90.0 {
            s.levels.push(db);
            if s.levels.len() > ROOM_WINDOW {
                let drop = s.levels.len() - ROOM_WINDOW;
                s.levels.drain(0..drop);
            }
            s.noise_db = room_floor(&s.levels);
        }
        s.mic_ready = s.levels.len() >= WAKE_CAL_CHUNKS;
    }

    fn transcript_line(text: &str, final_: bool) -> String {
        if final_ {
            format!("You said: {text}")
        } else {
            format!("You: {text}\u{2026}")
        }
    }

    /// Theme.swift's Palette, light and dark, plus the two ends of the panel's
    /// very shallow background gradient (a flat fill reads as a dead panel).
    #[derive(Clone, Copy)]
    struct Theme {
        bg: u32,
        bg2: u32,
        surface: u32,
        sunken: u32,
        ink: u32,
        ink2: u32,
        ink3: u32,
        canopy: u32,
        canopy_hi: u32,
        canopy_deep: u32,
        sky: u32,
        hold: u32,
        cutaway: u32,
        landed: u32,
        hairline: u32,
        hairline_strong: u32,
    }

    impl Theme {
        fn new(dark: bool) -> Theme {
            if dark {
                Theme {
                    bg: 0x1B1D24,
                    bg2: 0x171920,
                    surface: 0x1D1F26,
                    sunken: 0x15171C,
                    ink: 0xF3F4F7,
                    ink2: 0xA4A9B5,
                    ink3: 0x6D7380,
                    canopy: 0xFF7246,
                    canopy_hi: 0xFF9C73,
                    canopy_deep: 0xF0582B,
                    sky: 0x7EAFFF,
                    hold: 0xFFBB2E,
                    cutaway: 0xFF5577,
                    landed: 0x38C98B,
                    hairline: argb(0xFFFFFF, 23),
                    hairline_strong: argb(0xFFFFFF, 41),
                }
            } else {
                Theme {
                    bg: 0xFFFFFF,
                    bg2: 0xF7F8FA,
                    surface: 0xFFFFFF,
                    sunken: 0xF2F3F5,
                    ink: 0x15171C,
                    ink2: 0x5A606C,
                    ink3: 0x8C919C,
                    canopy: 0xFF6233,
                    canopy_hi: 0xFF8F61,
                    canopy_deep: 0xE34A1C,
                    sky: 0x5E9BFF,
                    hold: 0xF2A600,
                    cutaway: 0xE3365A,
                    landed: 0x1FA971,
                    hairline: argb(0x15171C, 26),
                    hairline_strong: argb(0x15171C, 41),
                }
            }
        }

        /// A tint of a colour: what `Palette.canopySoft` and friends are in SwiftUI.
        fn soft(&self, c: u32, alpha: u8) -> u32 {
            argb(c, alpha)
        }
    }

    fn system_dark() -> bool {
        if let std::result::Result::Ok(v) = std::env::var("FREEFALL_THEME") {
            if v.eq_ignore_ascii_case("light") {
                return false;
            }
            if v.eq_ignore_ascii_case("dark") {
                return true;
            }
        }
        let path = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        let name = wide("AppsUseLightTheme");
        let mut v: u32 = 1;
        let mut cb: u32 = 4;
        // SAFETY: the buffers outlive the call.
        let st = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(path.as_ptr()),
                PCWSTR(name.as_ptr()),
                RRF_RT_REG_DWORD,
                None,
                Some(&mut v as *mut u32 as *mut c_void),
                Some(&mut cb),
            )
        };
        st.is_ok() && v == 0
    }

    // ---------------------------------------------------------------- state

    #[derive(Clone, Copy, PartialEq)]
    enum Tone {
        Ready,
        Busy,
        Hold,
        Bad,
    }

    struct StepRow {
        line: String,
        ok: bool,
        born: Instant,
    }

    struct TaskRow {
        title: String,
        ok: bool,
        secs: f64,
        started: Instant,
    }

    struct Pending {
        summary: String,
        until: Instant,
        total: f64,
    }

    struct Shared {
        status: String,
        tone: Tone,
        note: Option<String>,
        mode: Mode,
        target: String,
        consent: bool,
        current: Option<String>,
        started: Instant,
        steps: Vec<StepRow>,
        answer: Option<String>,
        /// When the answer arrived: drives the type-on reveal.
        answer_born: Instant,
        /// A short line to show in the speech bubble under the companion.
        say: Option<(String, Instant)>,
        recent: Vec<TaskRow>,
        confirm: Option<Pending>,
        sending: String,
        /// The user holds the talk keys: the mic is open.
        talking: bool,
        /// The wake name was heard: the companion docks as a sphere.
        awake: bool,
        /// The name that wakes it (always hearing).
        wake: String,
        /// Recent mic levels (0..1) for the voice check waveform.
        wave: Vec<f32>,
        /// When the newest level in `wave` arrived (smooth motion between chunks).
        wave_at: Instant,
        /// Recent chunk levels in dBFS, for the room-noise floor.
        levels: Vec<f32>,
        /// Current room-noise floor in dBFS (what the wake VAD uses).
        noise_db: f32,
        mic_ready: bool,
        mic_failed: bool,
        /// Live transcript of what the user is saying.
        transcript: Option<String>,
        transcript_final: bool,
    }

    enum Cmd {
        Ask(String),
        Stop,
        Confirm(bool),
        Mode(Mode),
        Target(String),
        Audio(Vec<u8>),
        AudioEnd(Point),
        WakeAudio(Vec<u8>),
        WakeName(String),
        Quit,
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Hit {
        Ask,
        Target,
        Wake,
        Mode(usize),
        Stop,
        Copy,
        Dismiss,
        ConfirmNow,
        ConfirmCancel,
        Hide,
        Quit,
    }

    struct App {
        shared: Arc<Mutex<Shared>>,
        tx: Sender<Cmd>,
        hwnd: HWND,
        ask: HWND,
        ask_ph: HWND,
        target: HWND,
        target_ph: HWND,
        wake: HWND,
        wake_ph: HWND,
        fonts: Fonts,
        theme: Theme,
        brush_sunken: HBRUSH,
        hits: Mutex<Vec<(Hit, RECT)>>,
        hover: Mutex<Option<Hit>>,
        pressed: Mutex<Option<Hit>>,
        edit_old: isize,
        seg_anim: Mutex<Option<(Instant, usize, usize)>>,
        slide: Mutex<Option<(Instant, i32, i32)>>,
        opened: Instant,
        back: Mutex<BackBuf>,
        layout_cache: Mutex<Option<(u64, Layout)>>,
        /// Dirty rectangles for the next animation paint (empty = full).
        anim_clips: Mutex<Vec<(i32, i32, i32, i32)>>,
        last_full: Mutex<Instant>,
        next_paint: Mutex<Instant>,
        mic: Arc<Mutex<Option<win::mic::Mic>>>,
        audio_sent: Mutex<bool>,
        talk_failed: Mutex<bool>,
    }

    /// The panel's reusable back buffer: no bitmap allocation per paint.
    struct BackBuf {
        w: i32,
        h: i32,
        dc: HDC,
        bmp: HBITMAP,
        old: HGDIOBJ,
    }

    impl BackBuf {
        fn empty() -> BackBuf {
            BackBuf {
                w: 0,
                h: 0,
                dc: HDC(std::ptr::null_mut()),
                bmp: HBITMAP(std::ptr::null_mut()),
                old: HGDIOBJ(std::ptr::null_mut()),
            }
        }
    }

    impl Drop for BackBuf {
        fn drop(&mut self) {
            if self.dc.0.is_null() {
                return;
            }
            // SAFETY: these GDI objects were created together in `paint`.
            unsafe {
                SelectObject(self.dc, self.old);
                let _ = DeleteObject(HGDIOBJ(self.bmp.0));
                let _ = DeleteDC(self.dc);
            }
        }
    }

    /// Layout scale: device pixels per design pixel, from the monitor's DPI.
    /// Read by both windows, updated when the panel is dragged to another
    /// monitor (WM_DPICHANGED).
    static SCALE: AtomicU32 = AtomicU32::new(0x3F80_0000); // 1.0_f32.to_bits()
    static CUR_THEME: std::sync::OnceLock<Mutex<Theme>> = std::sync::OnceLock::new();

    fn scale() -> f32 {
        f32::from_bits(SCALE.load(Ordering::Relaxed))
    }

    fn set_scale(k: f32) {
        SCALE.store(k.max(0.5).to_bits(), Ordering::Relaxed);
    }

    /// Effective DPI of the monitor a window is on, as device pixels per
    /// design pixel. `GetDpiForWindow` is not used: on a window that is still
    /// hidden it reports the system DPI, not the monitor's.
    fn monitor_scale(hwnd: HWND) -> f32 {
        let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY) };
        let mut dx: u32 = 96;
        let mut dy: u32 = 96;
        // SAFETY: mon is a live monitor handle (or the primary one).
        let st = unsafe { GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
        if st.is_err() || dx == 0 {
            return 1.0;
        }
        (dx as f32 / 96.0).max(0.5)
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe fn text_of(h: HWND) -> String {
        let mut buf = [0u16; 1024];
        // SAFETY: buf is a valid buffer for GetWindowTextW.
        let n = unsafe { GetWindowTextW(h, &mut buf) };
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }

    unsafe fn set_text(h: HWND, s: &str) {
        let w = wide(s);
        // SAFETY: the string outlives the call.
        let _ = unsafe { SetWindowTextW(h, PCWSTR(w.as_ptr())) };
    }

    // ---------------------------------------------------------------- fonts

    /// Theme.Typography, as real Windows fonts. Created from a LOGFONT so the
    /// size is in device pixels (13 means 13 px at any DPI, exactly like a
    /// SwiftUI point size) and GDI+ hints them the way the shell does.
    struct Fonts {
        f13: *mut GpFont,
        f13sb: *mut GpFont,
        f12: *mut GpFont,
        f12sb: *mut GpFont,
        f125: *mut GpFont,
        f11: *mut GpFont,
        f11sb: *mut GpFont,
        mono11: *mut GpFont,
        mono11sb: *mut GpFont,
    }

    const WEIGHT_REGULAR: i32 = 400;
    const WEIGHT_SEMIBOLD: i32 = 600;

    impl Fonts {
        unsafe fn new(k: f32) -> Fonts {
            // SAFETY: the screen DC is only needed for the logfont's DPI.
            let screen = unsafe { GetDC(None) };
            let make = |face: &str, size: f32, weight: i32| -> *mut GpFont {
                let mut face_name = [0u16; 32];
                for (i, u) in face.encode_utf16().take(31).enumerate() {
                    face_name[i] = u;
                }
                let lf = LOGFONTW {
                    lfHeight: -((size * k).round() as i32).max(1),
                    lfWeight: weight,
                    lfCharSet: FONT_CHARSET(1), // DEFAULT_CHARSET
                    lfOutPrecision: FONT_OUTPUT_PRECISION(0),
                    lfClipPrecision: FONT_CLIP_PRECISION(0),
                    lfQuality: FONT_QUALITY(5), // CLEARTYPE_QUALITY
                    lfFaceName: face_name,
                    ..Default::default()
                };
                let mut f: *mut GpFont = std::ptr::null_mut();
                // SAFETY: screen is a live DC, lf outlives the call.
                let _ = unsafe { GdipCreateFontFromLogfontW(screen, &lf, &mut f) };
                f
            };
            let ui = "Segoe UI";
            let mono = "Consolas";
            let fonts = Fonts {
                f13: make(ui, 13.0, WEIGHT_REGULAR),
                f13sb: make(ui, 13.0, WEIGHT_SEMIBOLD),
                f12: make(ui, 12.0, WEIGHT_REGULAR),
                f12sb: make(ui, 12.0, WEIGHT_SEMIBOLD),
                f125: make(ui, 12.5, WEIGHT_REGULAR),
                f11: make(ui, 11.0, WEIGHT_REGULAR),
                f11sb: make(ui, 11.0, WEIGHT_SEMIBOLD),
                mono11: make(mono, 11.0, WEIGHT_REGULAR),
                mono11sb: make(mono, 11.0, WEIGHT_SEMIBOLD),
            };
            let _ = unsafe { ReleaseDC(None, screen) };
            fonts
        }

        /// Every pointer, for the DPI-change rebuild.
        fn all(&self) -> [*mut GpFont; 9] {
            [
                self.f13,
                self.f13sb,
                self.f12,
                self.f12sb,
                self.f125,
                self.f11,
                self.f11sb,
                self.mono11,
                self.mono11sb,
            ]
        }

        unsafe fn free(&self) {
            for f in self.all() {
                if !f.is_null() {
                    // SAFETY: created by Fonts::new.
                    let _ = unsafe { GdipDeleteFont(f) };
                }
            }
        }
    }

    // ------------------------------------------------------------- drawing

    struct Gp {
        g: *mut GpGraphics,
    }

    fn op(c: u32) -> u32 {
        if (c >> 24) == 0 { c | 0xFF00_0000 } else { c }
    }

    thread_local! {
        static GP_BRUSHES: RefCell<HashMap<u32, usize>> = RefCell::new(HashMap::new());
        static GP_PENS: RefCell<HashMap<(u32, u32, bool), usize>> = RefCell::new(HashMap::new());
        static GP_FORMATS: RefCell<HashMap<(i32, bool, bool, bool), usize>> = RefCell::new(HashMap::new());
        /// Dirty rectangles of an animation frame; empty means draw everything.
        static DRAW_CLIPS: RefCell<Vec<(i32, i32, i32, i32)>> = const { RefCell::new(Vec::new()) };
    }

    fn clip_hit(r: RECT) -> bool {
        DRAW_CLIPS.with(|c| {
            let c = c.borrow();
            c.is_empty()
                || c.iter()
                    .any(|&(l, t, rr, b)| r.left < rr && r.right > l && r.top < b && r.bottom > t)
        })
    }

    fn clip_box(x1: f32, y1: f32, x2: f32, y2: f32) -> RECT {
        RECT {
            left: x1.floor() as i32,
            top: y1.floor() as i32,
            right: x2.ceil() as i32,
            bottom: y2.ceil() as i32,
        }
    }

    /// Solid GDI+ pens reused for the process (color, width bits, round caps).
    unsafe fn solid_pen(c: u32, width: f32, round: bool) -> *mut GpPen {
        let key = (op(c), width.to_bits(), round);
        GP_PENS.with(|m| {
            if let Some(p) = m.borrow().get(&key) {
                return *p as *mut GpPen;
            }
            let mut pen: *mut GpPen = std::ptr::null_mut();
            // SAFETY: plain GDI+ pen creation on the UI thread.
            unsafe {
                let _ = GdipCreatePen1(key.0, width, UnitPixel, &mut pen);
                if round {
                    let _ = GdipSetPenStartCap(pen, LineCapRound);
                    let _ = GdipSetPenEndCap(pen, LineCapRound);
                    let _ = GdipSetPenLineJoin(pen, LineJoinRound);
                }
            }
            m.borrow_mut().insert(key, pen as usize);
            pen
        })
    }

    /// Solid GDI+ brushes reused for the process: drawing makes dozens a frame.
    unsafe fn solid_brush(c: u32) -> *mut GpSolidFill {
        let c = op(c);
        GP_BRUSHES.with(|m| {
            if let Some(b) = m.borrow().get(&c) {
                return *b as *mut GpSolidFill;
            }
            let mut b: *mut GpSolidFill = std::ptr::null_mut();
            // SAFETY: plain GDI+ brush creation on the UI thread.
            unsafe {
                let _ = GdipCreateSolidFill(c, &mut b);
            }
            m.borrow_mut().insert(c, b as usize);
            b
        })
    }

    /// StringFormats reused for the process (align, line near, no wrap, ellipsis).
    unsafe fn string_format(align: i32, line_near: bool, nowrap: bool, ellipsis: bool) -> *mut GpStringFormat {
        let key = (align, line_near, nowrap, ellipsis);
        GP_FORMATS.with(|m| {
            if let Some(f) = m.borrow().get(&key) {
                return *f as *mut GpStringFormat;
            }
            let mut f: *mut GpStringFormat = std::ptr::null_mut();
            // SAFETY: plain GDI+ format creation on the UI thread.
            unsafe {
                let _ = GdipCreateStringFormat(0, 0, &mut f);
                let _ = GdipSetStringFormatAlign(f, StringAlignment(align));
                let _ = GdipSetStringFormatLineAlign(
                    f,
                    if line_near {
                        StringAlignmentNear
                    } else {
                        StringAlignmentCenter
                    },
                );
                let mut flags = 0;
                if nowrap {
                    flags |= StringFormatFlagsNoWrap.0;
                }
                if line_near && !nowrap {
                    flags |= StringFormatFlagsLineLimit.0;
                }
                let _ = GdipSetStringFormatFlags(f, flags);
                if ellipsis {
                    let _ = GdipSetStringFormatTrimming(f, StringTrimmingEllipsisCharacter);
                }
            }
            m.borrow_mut().insert(key, f as usize);
            f
        })
    }

    impl Gp {
        /// Pixels in, pixels out: no page-unit or DPI scaling between our
        /// layout numbers and the device, so text measures what it draws.
        unsafe fn tune(g: *mut GpGraphics) {
            // SAFETY: g is a live GDI+ graphics.
            unsafe {
                let _ = GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
                let _ = GdipSetTextRenderingHint(g, TextRenderingHintClearTypeGridFit);
                let _ = GdipSetPixelOffsetMode(g, PixelOffsetModeHalf);
                let _ = GdipSetPageUnit(g, UnitPixel);
                let _ = GdipSetInterpolationMode(g, InterpolationModeHighQualityBicubic);
            }
        }

        unsafe fn new(hdc: HDC) -> Option<Gp> {
            let mut g: *mut GpGraphics = std::ptr::null_mut();
            // SAFETY: hdc is a live device context.
            let st = unsafe { GdipCreateFromHDC(hdc, &mut g) };
            if st.0 != 0 || g.is_null() {
                return None;
            }
            // SAFETY: g is a live GDI+ graphics.
            unsafe { Gp::tune(g) };
            Some(Gp { g })
        }

        unsafe fn from_raw(g: *mut GpGraphics) -> Gp {
            if !g.is_null() {
                // SAFETY: g is a live GDI+ graphics.
                unsafe { Gp::tune(g) };
            }
            Gp { g }
        }

        unsafe fn clear(&self, c: u32) {
            // SAFETY: self.g is live.
            let _ = unsafe { GdipGraphicsClear(self.g, op(c)) };
        }

        unsafe fn round_path(&self, r: RECT, rad: f32) -> *mut GpPath {
            let (x, y) = (r.left as f32, r.top as f32);
            let (w, h) = ((r.right - r.left) as f32, (r.bottom - r.top) as f32);
            let d = (rad * 2.0).min(w).min(h);
            let mut p: *mut GpPath = std::ptr::null_mut();
            // SAFETY: plain GDI+ path building.
            unsafe {
                let _ = GdipCreatePath(FillModeAlternate, &mut p);
                let _ = GdipAddPathArc(p, x, y, d, d, 180.0, 90.0);
                let _ = GdipAddPathArc(p, x + w - d, y, d, d, 270.0, 90.0);
                let _ = GdipAddPathArc(p, x + w - d, y + h - d, d, d, 0.0, 90.0);
                let _ = GdipAddPathArc(p, x, y + h - d, d, d, 90.0, 90.0);
                let _ = GdipClosePathFigure(p);
            }
            p
        }

        unsafe fn fill_round(&self, r: RECT, rad: f32, c: u32) {
            if !clip_hit(r) {
                return;
            }
            // SAFETY: path is created and freed here; brush is cached.
            unsafe {
                let p = self.round_path(r, rad);
                let b = solid_brush(c);
                let _ = GdipFillPath(self.g, b as *mut GpBrush, p);
                let _ = GdipDeletePath(p);
            }
        }

        unsafe fn fill_round_grad(&self, r: RECT, rad: f32, c1: u32, c2: u32) {
            if !clip_hit(r) {
                return;
            }
            let (c1, c2) = (op(c1), op(c2));
            // SAFETY: path and brush are created and freed here.
            unsafe {
                let p = self.round_path(r, rad);
                let rf = RectF {
                    X: r.left as f32,
                    Y: r.top as f32,
                    Width: (r.right - r.left) as f32,
                    Height: (r.bottom - r.top) as f32,
                };
                let mut b: *mut GpLineGradient = std::ptr::null_mut();
                let _ = GdipCreateLineBrushFromRect(&rf, c1, c2, LinearGradientModeVertical, WrapModeTile, &mut b);
                let _ = GdipFillPath(self.g, b as *mut GpBrush, p);
                let _ = GdipDeleteBrush(b as *mut GpBrush);
                let _ = GdipDeletePath(p);
            }
        }

        unsafe fn stroke_round(&self, r: RECT, rad: f32, c: u32, width: f32) {
            if !clip_hit(r) {
                return;
            }
            // SAFETY: path is created and freed here; pen is cached.
            unsafe {
                let p = self.round_path(r, rad);
                let pen = solid_pen(c, width, false);
                let _ = GdipDrawPath(self.g, pen, p);
                let _ = GdipDeletePath(p);
            }
        }

        unsafe fn fill_rect(&self, r: RECT, c: u32) {
            if !clip_hit(r) {
                return;
            }
            // SAFETY: brush is cached.
            unsafe {
                let b = solid_brush(c);
                let _ = GdipFillRectangleI(
                    self.g,
                    b as *mut GpBrush,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                );
            }
        }

        /// Top-to-bottom wash over a rectangle: the panel's background.
        unsafe fn fill_rect_grad(&self, r: RECT, c1: u32, c2: u32) {
            if !clip_hit(r) {
                return;
            }
            let (c1, c2) = (op(c1), op(c2));
            // SAFETY: brush is created and freed here.
            unsafe {
                let rf = RectF {
                    X: r.left as f32,
                    Y: r.top as f32,
                    Width: (r.right - r.left) as f32,
                    Height: (r.bottom - r.top) as f32,
                };
                let mut b: *mut GpLineGradient = std::ptr::null_mut();
                let _ = GdipCreateLineBrushFromRect(&rf, c1, c2, LinearGradientModeVertical, WrapModeTile, &mut b);
                let _ = GdipFillRectangleI(
                    self.g,
                    b as *mut GpBrush,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                );
                let _ = GdipDeleteBrush(b as *mut GpBrush);
            }
        }

        /// Diagonal (top-leading to bottom-trailing) fill, like the Drop's
        /// and the primary button's SwiftUI gradients.
        unsafe fn fill_round_grad_diag(&self, r: RECT, rad: f32, c1: u32, c2: u32) {
            if !clip_hit(r) {
                return;
            }
            let (c1, c2) = (op(c1), op(c2));
            // SAFETY: path and brush are created and freed here.
            unsafe {
                let p = self.round_path(r, rad);
                let p1 = PointF {
                    X: r.left as f32,
                    Y: r.top as f32,
                };
                let p2 = PointF {
                    X: r.right as f32,
                    Y: r.bottom as f32,
                };
                let mut b: *mut GpLineGradient = std::ptr::null_mut();
                let _ = GdipCreateLineBrush(&p1, &p2, c1, c2, WrapModeTile, &mut b);
                let _ = GdipFillPath(self.g, b as *mut GpBrush, p);
                let _ = GdipDeleteBrush(b as *mut GpBrush);
                let _ = GdipDeletePath(p);
            }
        }

        unsafe fn line(&self, x1: f32, y1: f32, x2: f32, y2: f32, c: u32, width: f32) {
            if !clip_hit(clip_box(
                x1.min(x2) - width,
                y1.min(y2) - width,
                x1.max(x2) + width,
                y1.max(y2) + width,
            )) {
                return;
            }
            // SAFETY: pen is cached.
            unsafe {
                let pen = solid_pen(c, width, false);
                let _ = GdipDrawLine(self.g, pen, x1, y1, x2, y2);
            }
        }

        /// A line with rounded ends: ticks, checkmarks, arcs of glyphs.
        unsafe fn stroke(&self, x1: f32, y1: f32, x2: f32, y2: f32, c: u32, width: f32) {
            if !clip_hit(clip_box(
                x1.min(x2) - width,
                y1.min(y2) - width,
                x1.max(x2) + width,
                y1.max(y2) + width,
            )) {
                return;
            }
            // SAFETY: pen is cached.
            unsafe {
                let pen = solid_pen(c, width, true);
                let _ = GdipDrawLine(self.g, pen, x1, y1, x2, y2);
            }
        }

        /// Filled ellipse, optionally rotated: the Drop's highlight.
        #[allow(clippy::too_many_arguments)]
        unsafe fn ellipse(&self, cx: f32, cy: f32, rx: f32, ry: f32, deg: f32, c: u32) {
            let m = rx.max(ry);
            if !clip_hit(clip_box(cx - m, cy - m, cx + m, cy + m)) {
                return;
            }
            // SAFETY: brush is cached.
            unsafe {
                let b = solid_brush(c);
                if deg != 0.0 {
                    let _ = GdipTranslateWorldTransform(self.g, cx, cy, MatrixOrderAppend);
                    let _ = GdipRotateWorldTransform(self.g, deg, MatrixOrderAppend);
                    let _ = GdipFillEllipse(self.g, b as *mut GpBrush, -rx, -ry, rx * 2.0, ry * 2.0);
                    let _ = GdipResetWorldTransform(self.g);
                } else {
                    let _ = GdipFillEllipse(self.g, b as *mut GpBrush, cx - rx, cy - ry, rx * 2.0, ry * 2.0);
                }
            }
        }

        /// The 16 pt step glyph (Components.swift `StepGlyph`): a soft disc
        /// with a mark in it. `phase` drives the pulsing active dot.
        fn step_glyph(&self, cx: f32, cy: f32, t: &Theme, kind: Glyph, phase: f32) {
            let r = 8.0 * scale();
            // SAFETY: every object is created and freed inside each helper.
            unsafe {
                match kind {
                    Glyph::Done => {
                        self.circle(cx, cy, r, t.soft(t.canopy, 31));
                        let k = scale();
                        self.stroke(cx - r * 0.45, cy, cx - r * 0.1, cy + r * 0.35, t.canopy, 1.7 * k);
                        self.stroke(
                            cx - r * 0.1,
                            cy + r * 0.35,
                            cx + r * 0.5,
                            cy - r * 0.35,
                            t.canopy,
                            1.7 * k,
                        );
                    }
                    Glyph::Active => {
                        self.circle(cx, cy, r, t.soft(t.canopy, 31));
                        let k = scale();
                        self.circle(cx, cy, 3.0 * k, argb(t.canopy, (110.0 + 145.0 * phase) as u8));
                    }
                    Glyph::Failed => {
                        self.circle(cx, cy, r, t.soft(t.cutaway, 36));
                        let k = scale();
                        self.stroke(
                            cx - r * 0.33,
                            cy - r * 0.33,
                            cx + r * 0.33,
                            cy + r * 0.33,
                            t.cutaway,
                            1.5 * k,
                        );
                        self.stroke(
                            cx + r * 0.33,
                            cy - r * 0.33,
                            cx - r * 0.33,
                            cy + r * 0.33,
                            t.cutaway,
                            1.5 * k,
                        );
                    }
                    Glyph::Todo => {
                        let k = scale();
                        self.ring(cx, cy, r - 1.5 * k, t.ink3, 1.0 * k);
                    }
                }
            }
        }

        unsafe fn circle(&self, cx: f32, cy: f32, r: f32, c: u32) {
            if !clip_hit(clip_box(cx - r, cy - r, cx + r, cy + r)) {
                return;
            }
            // SAFETY: brush is cached.
            unsafe {
                let b = solid_brush(c);
                let _ = GdipFillEllipse(self.g, b as *mut GpBrush, cx - r, cy - r, r * 2.0, r * 2.0);
            }
        }

        unsafe fn ring(&self, cx: f32, cy: f32, r: f32, c: u32, width: f32) {
            if !clip_hit(clip_box(cx - r - width, cy - r - width, cx + r + width, cy + r + width)) {
                return;
            }
            // SAFETY: pen is cached.
            unsafe {
                let pen = solid_pen(c, width, false);
                let _ = GdipDrawEllipse(self.g, pen, cx - r, cy - r, r * 2.0, r * 2.0);
            }
        }

        #[allow(clippy::too_many_arguments)]
        unsafe fn arc(&self, cx: f32, cy: f32, r: f32, start: f32, sweep: f32, c: u32, width: f32) {
            if !clip_hit(clip_box(cx - r - width, cy - r - width, cx + r + width, cy + r + width)) {
                return;
            }
            // SAFETY: pen is cached.
            unsafe {
                let pen = solid_pen(c, width, false);
                let _ = GdipDrawArc(self.g, pen, cx - r, cy - r, r * 2.0, r * 2.0, start, sweep);
            }
        }

        #[allow(clippy::too_many_arguments)]
        unsafe fn text(&self, s: &str, r: RECT, font: *mut GpFont, c: u32, align: i32, wrap: bool, ellipsis: bool) {
            if s.is_empty() || !clip_hit(r) {
                return;
            }
            let u: Vec<u16> = s.encode_utf16().collect();
            let fmt = unsafe { string_format(align, wrap, !wrap, ellipsis) };
            let b = unsafe { solid_brush(c) };
            let mut rf = RectF {
                X: r.left as f32,
                Y: r.top as f32,
                Width: (r.right - r.left) as f32,
                Height: (r.bottom - r.top) as f32,
            };
            // Drawing adds the same sixth of an em of padding that
            // measuring reports, so give wrapped text that room back:
            // the box stays as tight as the layout made it.
            if wrap {
                let mut em = 0.0f32;
                // SAFETY: font is a live GpFont.
                unsafe {
                    let _ = GdipGetFontSize(font, &mut em);
                }
                rf.Y -= em / 6.0;
                rf.Height += em / 3.0;
            }
            // SAFETY: fmt and b are cached; font is a live GpFont.
            unsafe {
                let _ = GdipDrawString(
                    self.g,
                    PCWSTR(u.as_ptr()),
                    u.len() as i32,
                    font,
                    &rf,
                    fmt,
                    b as *const GpBrush,
                );
            }
        }

        /// Height needed to draw a (possibly wrapped) string: GDI+ reports its
        /// bounding box with a sixth of an em of padding on every side, and
        /// only the text itself should take room in a stack.
        unsafe fn measure(&self, s: &str, font: *mut GpFont, width: f32, wrap: bool) -> f32 {
            if s.is_empty() {
                return 0.0;
            }
            let u: Vec<u16> = s.encode_utf16().collect();
            let fmt = unsafe { string_format(0, true, !wrap, false) };
            // SAFETY: fmt is cached; font is a live GpFont.
            unsafe {
                let rf = RectF {
                    X: 0.0,
                    Y: 0.0,
                    Width: width,
                    Height: 10000.0,
                };
                let mut bb = RectF::default();
                let _ = GdipMeasureString(
                    self.g,
                    PCWSTR(u.as_ptr()),
                    u.len() as i32,
                    font,
                    &rf,
                    fmt,
                    &mut bb,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
                let mut em = 0.0f32;
                let _ = GdipGetFontSize(font, &mut em);
                (bb.Height - em / 3.0).max(0.0)
            }
        }

        unsafe fn measure_w(&self, s: &str, font: *mut GpFont) -> f32 {
            if s.is_empty() {
                return 0.0;
            }
            let u: Vec<u16> = s.encode_utf16().collect();
            let fmt = unsafe { string_format(0, true, true, false) };
            // SAFETY: fmt is cached; font is a live GpFont.
            unsafe {
                let rf = RectF {
                    X: 0.0,
                    Y: 0.0,
                    Width: 10000.0,
                    Height: 1000.0,
                };
                let mut bb = RectF::default();
                let _ = GdipMeasureString(
                    self.g,
                    PCWSTR(u.as_ptr()),
                    u.len() as i32,
                    font,
                    &rf,
                    fmt,
                    &mut bb,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
                bb.Width
            }
        }

        unsafe fn drop(&self, x: f32, y: f32, size: f32, c1: u32, c2: u32, a: u8) {
            if a == 0 || !clip_hit(clip_box(x, y, x + size, y + size)) {
                return;
            }
            let k = size / 28.0;
            let fade = |c: u32| -> u32 {
                let a0 = if (c >> 24) == 0 { 255 } else { c >> 24 };
                argb(c, ((a0 * a as u32) / 255) as u8)
            };
            let (c1, c2) = (fade(c1), fade(c2));
            // SAFETY: path, brush and pen are created and freed here.
            unsafe {
                let mut p: *mut GpPath = std::ptr::null_mut();
                let _ = GdipCreatePath(FillModeAlternate, &mut p);
                let _ = GdipAddPathLine(p, x + 3.0 * k, y + 3.0 * k, x + 18.43 * k, y + 7.34 * k);
                let _ = GdipAddPathArc(p, x + 7.0 * k, y + 7.0 * k, 18.0 * k, 18.0 * k, -74.3, 238.6);
                let _ = GdipClosePathFigure(p);
                let rf = RectF {
                    X: x,
                    Y: y,
                    Width: size,
                    Height: size,
                };
                let mut b: *mut GpLineGradient = std::ptr::null_mut();
                let _ = GdipCreateLineBrushFromRect(&rf, c1, c2, LinearGradientModeVertical, WrapModeTile, &mut b);
                let _ = GdipFillPath(self.g, b as *mut GpBrush, p);
                let _ = GdipDeleteBrush(b as *mut GpBrush);
                let pen = solid_pen(argb(0xFFFFFF, (a as u32 * 235 / 255) as u8), 1.2 * k, false);
                let _ = GdipDrawPath(self.g, pen, p);
                let _ = GdipDeletePath(p);
                // The highlight: a small white ellipse, upper left.
                let hb = solid_brush(argb(0xFFFFFF, (a as u32 * 90 / 255) as u8));
                let _ = GdipFillEllipse(self.g, hb as *mut GpBrush, x + 9.5 * k, y + 8.5 * k, 7.0 * k, 4.5 * k);
            }
        }

        /// A lit sphere: radial gradient, soft specular highlight and rim.
        #[allow(clippy::too_many_arguments)]
        unsafe fn orb(&self, cx: f32, cy: f32, rx: f32, ry: f32, c_center: u32, c_edge: u32, a: u8) {
            let m = rx.max(ry);
            if a == 0 || rx <= 0.0 || ry <= 0.0 || !clip_hit(clip_box(cx - m, cy - m, cx + m, cy + m)) {
                return;
            }
            let fade = |c: u32| -> u32 {
                let a0 = if (c >> 24) == 0 { 255 } else { c >> 24 };
                argb(c, ((a0 * a as u32) / 255) as u8)
            };
            // SAFETY: path and gradient brush are created and freed here.
            unsafe {
                let mut p: *mut GpPath = std::ptr::null_mut();
                let _ = GdipCreatePath(FillModeAlternate, &mut p);
                let _ = GdipAddPathEllipse(p, cx - rx, cy - ry, rx * 2.0, ry * 2.0);
                let mut b: *mut GpPathGradient = std::ptr::null_mut();
                let _ = GdipCreatePathGradientFromPath(p, &mut b);
                let _ = GdipSetPathGradientCenterColor(b, fade(c_center));
                let surround = [fade(c_edge)];
                let mut count = 1;
                let _ = GdipSetPathGradientSurroundColorsWithCount(b, surround.as_ptr(), &mut count);
                let center = PointF {
                    X: cx - rx * 0.34,
                    Y: cy - ry * 0.38,
                };
                let _ = GdipSetPathGradientCenterPoint(b, &center);
                let _ = GdipFillPath(self.g, b as *mut GpBrush, p);
                let _ = GdipDeleteBrush(b as *mut GpBrush);
                let _ = GdipDeletePath(p);
            }
            // SAFETY: the helpers use our own live graphics.
            unsafe {
                self.ellipse(
                    cx - rx * 0.32,
                    cy - ry * 0.38,
                    rx * 0.30,
                    ry * 0.16,
                    -28.0,
                    argb(0xFFFFFF, (a as u32 * 150 / 255) as u8),
                );
                self.circle(
                    cx - rx * 0.52,
                    cy - ry * 0.20,
                    rx * 0.07,
                    argb(0xFFFFFF, (a as u32 * 120 / 255) as u8),
                );
                self.arc(
                    cx,
                    cy,
                    rx * 0.76,
                    32.0,
                    86.0,
                    argb(0xFFFFFF, (a as u32 * 55 / 255) as u8),
                    (rx * 0.08).max(1.0),
                );
            }
        }
    }

    impl Drop for Gp {
        fn drop(&mut self) {
            // SAFETY: self.g was created by Gp::new.
            unsafe {
                let _ = GdipFlush(self.g, FlushIntentionFlush);
                let _ = GdipDeleteGraphics(self.g);
            }
        }
    }

    // --------------------------------------------------------------- layout

    /// What a 16 px step glyph shows. Mirrors `StepGlyph` in Components.swift.
    #[derive(Clone, Copy, PartialEq)]
    enum Glyph {
        Done,
        Active,
        Failed,
        Todo,
    }

    #[derive(Default, Clone)]
    struct Layout {
        h: i32,
        header: RECT,
        status: RECT,
        sending: Option<RECT>,
        ask: RECT,
        hint: RECT,
        cap: RECT,
        track: RECT,
        segs: [RECT; 4],
        mode_note: RECT,
        wake: RECT,
        voice_head: RECT,
        voice_card: RECT,
        voice_wave: RECT,
        voice_note: RECT,
        voice_text: Option<RECT>,
        target: Option<RECT>,
        answer_head: Option<RECT>,
        answer_card: Option<RECT>,
        answer_text: Option<RECT>,
        copy: RECT,
        dismiss: RECT,
        now_head: Option<RECT>,
        now_card: Option<RECT>,
        now_title: Option<RECT>,
        elapsed: RECT,
        stop: RECT,
        steps: Vec<RECT>,
        confirm_head: Option<RECT>,
        confirm_card: Option<RECT>,
        confirm_text: Option<RECT>,
        confirm_now: RECT,
        confirm_cancel: RECT,
        recent_head: Option<RECT>,
        recent_rows: Vec<RECT>,
        recent_empty: Option<RECT>,
        hide: RECT,
        quit: RECT,
        hairlines: Vec<i32>,
    }

    fn mode_index(m: Mode) -> usize {
        match m {
            Mode::DryRun => 0,
            Mode::Background => 1,
            Mode::Drive => 2,
            Mode::Guide => 3,
        }
    }

    fn mode_at(i: usize) -> Mode {
        match i {
            1 => Mode::Background,
            2 => Mode::Drive,
            3 => Mode::Guide,
            _ => Mode::DryRun,
        }
    }

    fn mode_note(m: Mode) -> &'static str {
        match m {
            Mode::DryRun => "Shows what it would do. Nothing is clicked.",
            Mode::Background => "Acts in your apps while you keep working. Your pointer stays put.",
            Mode::Drive => "Uses your real mouse and keyboard. Move to take over.",
            Mode::Guide => "Explains, points and draws. You do the clicking; it never acts.",
        }
    }

    /// A cheap fingerprint of everything `layout` reads, so animation frames
    /// reuse the measured layout instead of measuring every string again.
    fn layout_key(s: &Shared) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        s.status.hash(&mut h);
        s.note.hash(&mut h);
        s.mode.as_str().hash(&mut h);
        s.target.hash(&mut h);
        s.current.hash(&mut h);
        s.answer.hash(&mut h);
        s.transcript.hash(&mut h);
        s.sending.hash(&mut h);
        s.consent.hash(&mut h);
        s.talking.hash(&mut h);
        s.steps.len().hash(&mut h);
        for st in &s.steps {
            st.line.hash(&mut h);
            st.ok.hash(&mut h);
        }
        s.recent.len().hash(&mut h);
        for r in &s.recent {
            r.title.hash(&mut h);
            r.ok.hash(&mut h);
            r.secs.to_bits().hash(&mut h);
        }
        if let Some(c) = &s.confirm {
            c.summary.hash(&mut h);
            c.total.to_bits().hash(&mut h);
        }
        s.confirm
            .as_ref()
            .is_some_and(|c| Instant::now() < c.until)
            .hash(&mut h);
        scale().to_bits().hash(&mut h);
        h.finish()
    }

    fn layout_cached(app: &App, g: &Gp, s: &Shared) -> Layout {
        let key = layout_key(s);
        if let std::result::Result::Ok(cache) = app.layout_cache.lock()
            && let Some((k, l)) = cache.as_ref()
            && *k == key
        {
            return l.clone();
        }
        let l = layout(app, g, s);
        if let std::result::Result::Ok(mut cache) = app.layout_cache.lock() {
            *cache = Some((key, l.clone()));
        }
        l
    }

    fn layout(app: &App, g: &Gp, s: &Shared) -> Layout {
        let k = scale();
        let px = |v: f32| (v * k).round() as i32;
        let w = px(W);
        let pad = px(14.0);
        let x0 = pad;
        let x1 = w - pad;
        let inner = x1 - x0;
        let mut l = Layout::default();
        let mut y = px(12.0);

        // Header: the Drop, the name, the status pill.
        l.header = RECT {
            left: x0,
            top: y,
            right: x1,
            bottom: y + px(16.0),
        };
        l.status = l.header;
        y += px(16.0) + px(10.0);

        // What streams to the brain, or why it cannot reach it (macOS: the
        // sending line, then the brain-problem note).
        if s.note.is_some() || s.status != "Not connected" {
            let text = s.note.clone().unwrap_or_else(|| s.sending.clone());
            let h = if text.is_empty() {
                px(16.0)
            } else {
                (unsafe { g.measure(&text, app.fonts.f12, (inner - px(12.0)) as f32, true) } as i32)
                    .clamp(px(16.0), px(32.0))
            };
            l.sending = Some(RECT {
                left: x0,
                top: y,
                right: x1,
                bottom: y + h,
            });
            y += h + px(10.0);
        }

        // Ask field: 40 high, radius 8 (Theme.Radius.field).
        l.ask = RECT {
            left: x0,
            top: y,
            right: x1,
            bottom: y + px(40.0),
        };
        y += px(40.0) + px(6.0);

        // The talk shortcut in words, and the instant examples.
        l.hint = RECT {
            left: x0,
            top: y,
            right: x1,
            bottom: y + px(20.0),
        };
        let hold = unsafe { g.measure_w("Hold", app.fonts.f11) } as i32;
        let cap_w = unsafe { g.measure_w("Ctrl+Space", app.fonts.mono11) } as i32 + px(12.0);
        // `measure_w` reports the width GDI+ needs, insets included, so the
        // keycap already sits a readable gap after the word.
        l.cap = RECT {
            left: x0 + hold,
            top: y,
            right: x0 + hold + cap_w,
            bottom: y + px(20.0),
        };
        y += px(20.0);

        // Wake name: say it and Freefall starts listening.
        y += px(6.0);
        let wake_label = unsafe { g.measure_w("Wake name", app.fonts.f11) } as i32;
        l.wake = RECT {
            left: x0 + wake_label + px(8.0),
            top: y,
            right: x1,
            bottom: y + px(30.0),
        };
        y += px(30.0) + px(4.0);

        // Voice check: room noise, live waveform and the live transcript.
        let card_top = y;
        let head_top = card_top + px(8.0);
        l.voice_head = RECT {
            left: x0 + px(10.0),
            top: head_top,
            right: x1 - px(10.0),
            bottom: head_top + px(14.0),
        };
        let wave_top = head_top + px(14.0) + px(4.0);
        l.voice_wave = RECT {
            left: x0 + px(10.0),
            top: wave_top,
            right: x1 - px(10.0),
            bottom: wave_top + px(32.0),
        };
        let note_top = l.voice_wave.bottom + px(5.0);
        l.voice_note = RECT {
            left: x0 + px(10.0),
            top: note_top,
            right: x1 - px(10.0),
            bottom: note_top + px(15.0),
        };
        let mut bottom = l.voice_note.bottom;
        if let Some(t) = &s.transcript {
            let line = transcript_line(t, s.transcript_final);
            let h = (unsafe { g.measure(&line, app.fonts.f12, (inner - px(20.0)) as f32, true) } as i32)
                .clamp(px(15.0), px(30.0));
            let text_top = bottom + px(4.0);
            l.voice_text = Some(RECT {
                left: x0 + px(10.0),
                top: text_top,
                right: x1 - px(10.0),
                bottom: text_top + h,
            });
            bottom = text_top + h;
        }
        l.voice_card = RECT {
            left: x0,
            top: card_top,
            right: x1,
            bottom: bottom + px(8.0),
        };
        y = l.voice_card.bottom + px(4.0);

        // Mode block: segments on a sunken track, then the mode in words.
        y += px(10.0);
        l.track = RECT {
            left: x0,
            top: y,
            right: x1,
            bottom: y + px(28.0),
        };
        let sx = x0 + px(2.0);
        let usable = inner - px(4.0);
        for i in 0..4 {
            l.segs[i] = RECT {
                left: sx + usable * i as i32 / 4,
                top: l.track.top + px(2.0),
                right: sx + usable * (i as i32 + 1) / 4,
                bottom: l.track.bottom - px(2.0),
            };
        }
        y += px(28.0) + px(7.0);
        let note_h = (unsafe { g.measure(mode_note(s.mode), app.fonts.f12, inner as f32, true) } as i32)
            .clamp(px(15.0), px(40.0));
        l.mode_note = RECT {
            left: x0,
            top: y,
            right: x1,
            bottom: y + note_h,
        };
        y += note_h + px(12.0);

        if s.mode == Mode::Background {
            l.target = Some(RECT {
                left: x0,
                top: y,
                right: x1,
                bottom: y + px(30.0),
            });
            y += px(30.0) + px(10.0);
        }

        // Answer: a section header, then a sunken card with the words and
        // the Copy button (macOS `answerCard`).
        if let Some(a) = &s.answer {
            l.hairlines.push(y);
            let head_top = y + 1 + px(14.0);
            l.answer_head = Some(RECT {
                left: x0,
                top: head_top,
                right: x1,
                bottom: head_top + px(16.0),
            });
            l.dismiss = RECT {
                left: x1 - px(60.0),
                top: head_top,
                right: x1,
                bottom: head_top + px(16.0),
            };
            let top = head_top + px(16.0) + px(8.0);
            let text_h = (unsafe { g.measure(a, app.fonts.f13, (inner - px(20.0)) as f32, true) } as i32)
                .clamp(px(17.0), px(17.0) * 6);
            let card_h = px(10.0) + text_h + px(8.0) + px(28.0) + px(10.0);
            l.answer_card = Some(RECT {
                left: x0,
                top,
                right: x1,
                bottom: top + card_h,
            });
            l.answer_text = Some(RECT {
                left: x0 + px(10.0),
                top: top + px(10.0),
                right: x1 - px(10.0),
                bottom: top + px(10.0) + text_h,
            });
            l.copy = RECT {
                left: x0 + px(10.0),
                top: top + card_h - px(10.0) - px(28.0),
                right: x0 + px(10.0) + px(56.0),
                bottom: top + card_h - px(10.0),
            };
            y = top + card_h + px(14.0);
        }

        // Now: the running task, its timer, Stop, and the steps.
        if let Some(title) = &s.current {
            l.hairlines.push(y);
            let head_top = y + 1 + px(14.0);
            l.now_head = Some(RECT {
                left: x0,
                top: head_top,
                right: x1,
                bottom: head_top + px(16.0),
            });
            let top = head_top + px(16.0) + px(8.0);
            let n = s.steps.len().min(6);
            let card_h = px(10.0) + px(22.0) + px(8.0) + n as i32 * px(24.0) + px(10.0);
            l.now_card = Some(RECT {
                left: x0,
                top,
                right: x1,
                bottom: top + card_h,
            });
            l.stop = RECT {
                left: x1 - px(10.0) - px(58.0),
                top: top + px(9.0),
                right: x1 - px(10.0),
                bottom: top + px(31.0),
            };
            let title_right = l.stop.left - px(52.0);
            l.now_title = Some(RECT {
                left: x0 + px(10.0),
                top: top + px(10.0),
                right: title_right,
                bottom: top + px(32.0),
            });
            l.elapsed = RECT {
                left: title_right,
                top: top + px(10.0),
                right: l.stop.left - px(8.0),
                bottom: top + px(32.0),
            };
            let _ = title;
            for i in 0..n {
                let ty = top + px(10.0) + px(22.0) + px(8.0) + i as i32 * px(24.0);
                l.steps.push(RECT {
                    left: x0 + px(10.0),
                    top: ty,
                    right: x1 - px(10.0),
                    bottom: ty + px(24.0),
                });
            }
            y = top + card_h + px(14.0);
        }

        // Confirm: countdown ring, what it wants to do, Cancel and Now.
        if let Some(c) = &s.confirm
            && Instant::now() < c.until
        {
            l.hairlines.push(y);
            let head_top = y + 1 + px(14.0);
            l.confirm_head = Some(RECT {
                left: x0,
                top: head_top,
                right: x1,
                bottom: head_top + px(16.0),
            });
            let top = head_top + px(16.0) + px(8.0);
            let card_h = px(10.0) + px(24.0) + px(10.0);
            l.confirm_card = Some(RECT {
                left: x0,
                top,
                right: x1,
                bottom: top + card_h,
            });
            l.confirm_now = RECT {
                left: x1 - px(10.0) - px(52.0),
                top: top + px(10.0),
                right: x1 - px(10.0),
                bottom: top + px(34.0),
            };
            l.confirm_cancel = RECT {
                left: l.confirm_now.left - px(6.0) - px(60.0),
                top: l.confirm_now.top,
                right: l.confirm_now.left - px(6.0),
                bottom: l.confirm_now.bottom,
            };
            l.confirm_text = Some(RECT {
                left: x0 + px(10.0) + px(22.0) + px(8.0),
                top: top + px(10.0),
                right: l.confirm_cancel.left - px(8.0),
                bottom: top + px(34.0),
            });
            y = top + card_h + px(14.0);
        }

        // Recent: 26 pt rows, 16 pt glyph, duration and how long ago.
        l.hairlines.push(y);
        let head_top = y + 1 + px(14.0);
        l.recent_head = Some(RECT {
            left: x0,
            top: head_top,
            right: x1,
            bottom: head_top + px(16.0),
        });
        y = head_top + px(16.0) + px(6.0);
        let rows = s.recent.len().min(5);
        if rows == 0 {
            l.recent_empty = Some(RECT {
                left: x0,
                top: y,
                right: x1,
                bottom: y + px(26.0),
            });
            y += px(26.0);
        } else {
            for i in 0..rows {
                let ty = y + i as i32 * px(26.0);
                l.recent_rows.push(RECT {
                    left: x0,
                    top: ty,
                    right: x1,
                    bottom: ty + px(26.0),
                });
            }
            y += rows as i32 * px(26.0);
        }
        y += px(14.0);

        l.hairlines.push(y);
        y += 1 + px(9.0);
        l.hide = RECT {
            left: x0,
            top: y,
            right: x0 + px(44.0),
            bottom: y + px(20.0),
        };
        l.quit = RECT {
            left: x1 - px(44.0),
            top: y,
            right: x1,
            bottom: y + px(20.0),
        };
        y += px(20.0) + px(9.0);
        l.h = y.max(px(300.0));
        l
    }

    // ---------------------------------------------------------------- paint

    unsafe fn paint(app: &App, hdc: HDC) {
        // SAFETY: our own window's paint DC; the back buffer is reused.
        let mut rc = RECT::default();
        let _ = unsafe { GetClientRect(app.hwnd, &mut rc) };
        let (w, h) = (rc.right, rc.bottom);
        if w <= 0 || h <= 0 {
            return;
        }
        let mut back = app.back.lock().unwrap();
        if back.w != w || back.h != h {
            // SAFETY: creating a compatible memory DC and bitmap for this window.
            let dc = unsafe { CreateCompatibleDC(Some(hdc)) };
            let bmp = unsafe { CreateCompatibleBitmap(hdc, w, h) };
            let old = unsafe { SelectObject(dc, HGDIOBJ(bmp.0)) };
            *back = BackBuf { w, h, dc, bmp, old };
            app.anim_clips.lock().unwrap().clear();
        }
        let clips = std::mem::take(&mut *app.anim_clips.lock().unwrap());
        if clips.is_empty() {
            *app.last_full.lock().unwrap() = Instant::now();
        }
        DRAW_CLIPS.with(|c| *c.borrow_mut() = clips.clone());
        unsafe { draw_all(app, back.dc) };
        DRAW_CLIPS.with(|c| c.borrow_mut().clear());
        if clips.is_empty() {
            let _ = unsafe { BitBlt(hdc, 0, 0, w, h, Some(back.dc), 0, 0, SRCCOPY) };
        } else {
            for (l, t, r, b) in clips {
                let _ = unsafe { BitBlt(hdc, l, t, r - l, b - t, Some(back.dc), l, t, SRCCOPY) };
            }
        }
    }

    unsafe fn draw_all(app: &App, hdc: HDC) {
        // SAFETY: hdc is a memory DC for this window.
        let Some(g) = (unsafe { Gp::new(hdc) }) else {
            return;
        };
        // An animation frame clips GDI+ to the dirty boxes, so only they rasterize.
        DRAW_CLIPS.with(|c| {
            let c = c.borrow();
            for (i, &(l, t, r, b)) in c.iter().enumerate() {
                let mode = if i == 0 { CombineModeReplace } else { CombineModeUnion };
                // SAFETY: g is a live GDI+ graphics.
                unsafe {
                    let _ = GdipSetClipRect(g.g, l as f32, t as f32, (r - l) as f32, (b - t) as f32, mode);
                }
            }
        });
        let s = app.shared.lock().unwrap();
        let l = layout_cached(app, &g, &s);
        let t = app.theme;
        let f = &app.fonts;
        let k = scale();
        let px = |v: f32| (v * k).round() as i32;
        let now = Instant::now();
        let time = app.opened.elapsed().as_secs_f32();
        let hover = *app.hover.lock().unwrap();
        let w = px(W);
        let pad = px(14.0);
        let x1 = w - pad;
        let mut hits: Vec<(Hit, RECT)> = Vec::new();

        // SAFETY: all drawing calls use live GDI+ objects.
        unsafe {
            // The panel: a wash from bg to bg2 instead of one flat fill.
            let mut rc = RECT::default();
            let _ = GetClientRect(app.hwnd, &mut rc);
            g.fill_rect_grad(
                RECT {
                    left: 0,
                    top: 0,
                    right: rc.right,
                    bottom: rc.bottom,
                },
                t.bg,
                t.bg2,
            );

            // ------------------------------------------------ header
            g.drop(
                px(14.0) as f32,
                px(12.0) as f32,
                px(16.0) as f32,
                t.canopy_hi,
                t.canopy_deep,
                255,
            );
            g.text(
                "Freefall",
                RECT {
                    left: px(38.0),
                    top: l.header.top - px(1.0),
                    right: px(206.0),
                    bottom: l.header.bottom + px(1.0),
                },
                f.f13sb,
                t.ink,
                0,
                false,
                false,
            );
            let dot = match s.tone {
                Tone::Ready => t.landed,
                Tone::Busy => t.canopy,
                Tone::Hold => t.hold,
                Tone::Bad => t.cutaway,
            };
            let sw = g.measure_w(&s.status, f.f11);
            let sx = ((x1 as f32 - sw) as i32).max(px(120.0));
            g.text(
                &s.status,
                RECT {
                    left: sx,
                    top: l.status.top,
                    right: x1,
                    bottom: l.status.bottom,
                },
                f.f11,
                t.ink2,
                2,
                false,
                false,
            );
            g.circle(
                (sx - px(5.0)) as f32,
                (l.status.top + px(8.0)) as f32,
                px(3.0) as f32,
                dot,
            );

            // ---------------------------------- what streams (or why not)
            if let Some(r) = l.sending {
                let (text, color) = match &s.note {
                    Some(n) => (n.as_str(), t.cutaway),
                    None => (s.sending.as_str(), t.ink2),
                };
                let inset = if s.note.is_none() { px(12.0) } else { 0 };
                if s.note.is_none() {
                    g.circle((px(17.0)) as f32, (r.top + px(7.0)) as f32, px(3.0) as f32, t.canopy);
                }
                g.text(
                    text,
                    RECT {
                        left: px(14.0) + inset,
                        top: r.top,
                        right: x1,
                        bottom: r.bottom,
                    },
                    f.f12,
                    color,
                    0,
                    true,
                    true,
                );
            }

            // ------------------------------------------------ ask field
            // Theme.Radius.field, hairline edge, canopy ring while focused.
            let focused = GetFocus() == app.ask;
            g.fill_round(l.ask, px(8.0) as f32, t.sunken);
            g.stroke_round(
                l.ask,
                px(8.0) as f32,
                if focused { argb(t.canopy, 153) } else { t.hairline },
                if focused { 1.5 * k } else { 0.5 * k },
            );
            hits.push((Hit::Ask, l.ask));

            // Hold <keycap> to talk, and the instant examples.
            g.text(
                "Hold",
                RECT {
                    left: px(14.0),
                    top: l.hint.top,
                    right: x1,
                    bottom: l.hint.bottom,
                },
                f.f11,
                t.ink2,
                0,
                false,
                false,
            );
            g.fill_round(l.cap, px(5.0) as f32, t.surface);
            g.stroke_round(l.cap, px(5.0) as f32, t.hairline_strong, 0.5 * k);
            g.text("Ctrl+Space", l.cap, f.mono11, t.ink2, 1, false, false);
            g.text(
                "to talk",
                RECT {
                    left: l.cap.right + px(6.0),
                    top: l.hint.top,
                    right: x1 - px(112.0),
                    bottom: l.hint.bottom,
                },
                f.f11,
                t.ink2,
                0,
                false,
                true,
            );
            g.text(
                "Instant: \u{201C}scroll down\u{201D}",
                RECT {
                    left: x1 - px(112.0),
                    top: l.hint.top,
                    right: x1,
                    bottom: l.hint.bottom,
                },
                f.f11,
                t.ink3,
                2,
                false,
                true,
            );

            // ------------------------------------------- wake name field
            g.text(
                "Wake name",
                RECT {
                    left: px(14.0),
                    top: l.wake.top,
                    right: l.wake.left - px(6.0),
                    bottom: l.wake.bottom,
                },
                f.f11,
                t.ink2,
                0,
                false,
                false,
            );
            let wake_focus = GetFocus() == app.wake;
            g.fill_round(l.wake, px(8.0) as f32, t.sunken);
            g.stroke_round(
                l.wake,
                px(8.0) as f32,
                if wake_focus { argb(t.canopy, 153) } else { t.hairline },
                if wake_focus { 1.5 * k } else { 0.5 * k },
            );
            hits.push((Hit::Wake, l.wake));

            // ------------------------------------------- voice check card
            g.fill_round(l.voice_card, px(10.0) as f32, t.sunken);
            let (verdict, advice, vtone) = room_verdict(s.noise_db, s.mic_ready, s.mic_failed);
            let vcolor = match vtone {
                Tone::Ready => t.landed,
                Tone::Busy => t.canopy,
                Tone::Hold => t.hold,
                Tone::Bad => t.cutaway,
            };
            g.text("Voice check", l.voice_head, f.f11, t.ink3, 0, false, false);
            let vw = g.measure_w(verdict, f.f12sb);
            g.text(
                verdict,
                RECT {
                    left: l.voice_head.right - vw as i32 - px(10.0),
                    top: l.voice_head.top,
                    right: l.voice_head.right,
                    bottom: l.voice_head.bottom,
                },
                f.f12sb,
                vcolor,
                2,
                false,
                false,
            );
            g.circle(
                l.voice_head.right as f32 - vw - px(4.0) as f32,
                (l.voice_head.top + l.voice_head.bottom) as f32 * 0.5,
                px(3.0) as f32,
                vcolor,
            );

            // Waveform: one bar per recent 20 ms chunk, newest on the right,
            // sliding between chunks so it moves smoothly every frame.
            let wr = l.voice_wave;
            let bars = WAVE_BARS;
            let gap = px(2.0).max(1);
            let bw = ((wr.right - wr.left - gap * (bars as i32 - 1)) / bars as i32).max(2);
            let cy = (wr.top + wr.bottom) as f32 * 0.5;
            let max_h = (wr.bottom - wr.top) as f32 * 0.5;
            g.line(wr.left as f32, cy, wr.right as f32, cy, t.hairline, 1.0 * k);
            let chunk_s = win::mic::CHUNK_MS as f32 / 1000.0;
            let phase = (Instant::now().duration_since(s.wave_at).as_secs_f32() / chunk_s).clamp(0.0, 1.0);
            for i in 0..bars {
                let (unit, active) = match wave_bar(&s.wave, i, bars, phase) {
                    Some(unit) => (unit, true),
                    None => (0.0, false),
                };
                let bh = (unit * max_h).max(1.5 * k);
                let bx = wr.left + i as i32 * (bw + gap);
                let color = if active { argb(t.canopy, 225) } else { t.hairline };
                g.fill_round(
                    RECT {
                        left: bx,
                        top: (cy - bh) as i32,
                        right: bx + bw,
                        bottom: (cy + bh) as i32,
                    },
                    (bw as f32 * 0.5).min(2.5 * k),
                    color,
                );
            }
            let note = if s.mic_ready {
                format!("{:.0} dB room noise. {}", s.noise_db, advice)
            } else {
                advice.to_string()
            };
            g.text(&note, l.voice_note, f.f11, t.ink2, 0, false, true);
            if let (Some(text), Some(r)) = (&s.transcript, l.voice_text) {
                let line = transcript_line(text, s.transcript_final);
                let color = if s.transcript_final { t.ink } else { t.ink2 };
                g.text(&line, r, f.f12, color, 0, true, true);
            }

            // ------------------------------------------- mode segments
            // Sunken track, white pill with a soft shadow (Components.swift
            // `ModeSegments`).
            g.fill_round(l.track, px(9.0) as f32, t.sunken);
            let cur = mode_index(s.mode);
            let mut pill = l.segs[cur];
            if let Some((start, from, to)) = *app.seg_anim.lock().unwrap() {
                let e = start.elapsed().as_secs_f32() / 0.18;
                if e < 1.0 {
                    let e = 1.0 - (1.0 - e).powi(3);
                    let a = l.segs[from];
                    let b = l.segs[to];
                    pill = RECT {
                        left: a.left + ((b.left - a.left) as f32 * e) as i32,
                        top: a.top,
                        right: a.right + ((b.right - a.right) as f32 * e) as i32,
                        bottom: a.bottom,
                    };
                }
            }
            g.fill_round(
                RECT {
                    left: pill.left,
                    top: pill.top + px(1.0),
                    right: pill.right,
                    bottom: pill.bottom + px(1.0),
                },
                px(7.0) as f32,
                argb(0x000000, 26),
            );
            g.fill_round(pill, px(7.0) as f32, t.surface);
            let labels = ["Dry-run", "Background", "Drive", "Guide"];
            for (i, label) in labels.iter().enumerate() {
                let disabled = i == 2 && !s.consent;
                let color = if disabled { t.ink3 } else { t.ink };
                let font = if i == cur { f.f12sb } else { f.f12 };
                g.text(label, l.segs[i], font, color, 1, false, false);
                hits.push((Hit::Mode(i), l.segs[i]));
            }
            g.text(mode_note(s.mode), l.mode_note, f.f12, t.ink2, 0, true, true);

            if let Some(r) = l.target {
                g.fill_round(r, px(8.0) as f32, t.sunken);
                g.stroke_round(
                    r,
                    px(8.0) as f32,
                    if GetFocus() == app.target {
                        argb(t.canopy, 153)
                    } else {
                        t.hairline
                    },
                    0.5 * k,
                );
                hits.push((Hit::Target, r));
            }

            // ---------------------------------------------- answer card
            if let (Some(head), Some(card), Some(text)) = (l.answer_head, l.answer_card, l.answer_text) {
                g.text(
                    "Answer",
                    RECT {
                        left: head.left,
                        top: head.top,
                        right: head.right - px(70.0),
                        bottom: head.bottom,
                    },
                    f.f11,
                    t.ink3,
                    0,
                    false,
                    false,
                );
                let link = if hover == Some(Hit::Dismiss) { t.ink } else { t.ink2 };
                g.text("Dismiss", l.dismiss, f.f12, link, 2, false, false);
                hits.push((Hit::Dismiss, l.dismiss));

                g.fill_round(card, px(10.0) as f32, t.sunken);
                if let Some(a) = &s.answer {
                    let shown = typed_prefix(a, now.duration_since(s.answer_born).as_secs_f32());
                    g.text(shown, text, f.f13, t.ink, 0, true, true);
                }
                // Secondary button (Components.swift `SecondaryButton`).
                let copy_hover = hover == Some(Hit::Copy);
                g.fill_round(l.copy, px(7.0) as f32, if copy_hover { t.bg } else { t.surface });
                g.stroke_round(l.copy, px(7.0) as f32, t.hairline_strong, 0.5 * k);
                g.text("Copy", l.copy, f.f125, t.ink, 1, false, false);
                hits.push((Hit::Copy, l.copy));
            }

            // ------------------------------------------------- now card
            if let (Some(head), Some(card), Some(title)) = (l.now_head, l.now_card, l.now_title) {
                g.text(
                    "Now",
                    RECT {
                        left: head.left,
                        top: head.top,
                        right: head.right,
                        bottom: head.bottom,
                    },
                    f.f11,
                    t.ink3,
                    0,
                    false,
                    false,
                );
                g.fill_round(card, px(10.0) as f32, t.sunken);
                if let Some(name) = &s.current {
                    g.text(name, title, f.f13sb, t.ink, 0, false, true);
                }
                let secs = s.started.elapsed().as_secs();
                g.text(
                    &format!("{}:{:02}", secs / 60, secs % 60),
                    l.elapsed,
                    f.mono11,
                    t.ink2,
                    2,
                    false,
                    false,
                );

                // Stop capsule (PopoverView.swift `now`).
                let stop_hover = hover == Some(Hit::Stop);
                g.fill_round(l.stop, px(11.0) as f32, if stop_hover { t.bg } else { t.surface });
                g.stroke_round(l.stop, px(11.0) as f32, t.hairline_strong, 0.5 * k);
                g.fill_round(
                    RECT {
                        left: l.stop.left + px(8.0),
                        top: l.stop.top + px(7.5),
                        right: l.stop.left + px(15.0),
                        bottom: l.stop.top + px(14.5),
                    },
                    px(1.5) as f32,
                    t.cutaway,
                );
                g.text(
                    "Stop",
                    RECT {
                        left: l.stop.left + px(19.0),
                        top: l.stop.top,
                        right: l.stop.right - px(6.0),
                        bottom: l.stop.bottom,
                    },
                    f.f12sb,
                    t.ink,
                    0,
                    false,
                    false,
                );
                hits.push((Hit::Stop, l.stop));

                // Steps: a hairline spine, the 16 pt glyph, the words.
                let active = if s.tone == Tone::Busy {
                    s.steps.len().saturating_sub(1)
                } else {
                    usize::MAX
                };
                let base = s.steps.len().saturating_sub(l.steps.len());
                if l.steps.len() > 1 {
                    let first = l.steps[0];
                    let last = *l.steps.last().unwrap();
                    g.line(
                        (first.left + px(8.0)) as f32,
                        (first.top + px(12.0)) as f32,
                        (first.left + px(8.0)) as f32,
                        (last.top + px(12.0)) as f32,
                        t.hairline_strong,
                        1.0 * k,
                    );
                }
                for (i, r) in l.steps.iter().enumerate() {
                    let Some(step) = s.steps.get(base + i) else {
                        continue;
                    };
                    let e = ((now - step.born).as_secs_f32() / 0.18).clamp(0.0, 1.0);
                    let dy = ((1.0 - e) * px(8.0) as f32) as i32;
                    let alpha = (e * 255.0) as u8;
                    let cx = (r.left + px(8.0)) as f32;
                    let cy = (r.top + px(12.0) + dy) as f32;
                    let kind = if !step.ok {
                        Glyph::Failed
                    } else if base + i == active {
                        Glyph::Active
                    } else {
                        Glyph::Done
                    };
                    let phase = 0.5 + 0.5 * (time * 4.0).cos();
                    g.step_glyph(cx, cy, &t, kind, phase);
                    g.text(
                        &step.line,
                        RECT {
                            left: r.left + px(22.0),
                            top: r.top + dy,
                            right: r.right,
                            bottom: r.bottom + dy,
                        },
                        f.f13,
                        argb(t.ink, alpha),
                        0,
                        false,
                        true,
                    );
                }
            }

            // -------------------------------------------- confirm card
            if let (Some(head), Some(card), Some(text)) = (l.confirm_head, l.confirm_card, l.confirm_text)
                && let Some(c) = &s.confirm
            {
                g.text(
                    "Confirm",
                    RECT {
                        left: head.left,
                        top: head.top,
                        right: head.right,
                        bottom: head.bottom,
                    },
                    f.f11,
                    t.ink3,
                    0,
                    false,
                    false,
                );
                g.fill_round(card, px(10.0) as f32, t.sunken);

                // Countdown ring (BuddyViews.swift `ConfirmPill`).
                let remaining = (c.until - now).as_secs_f32().max(0.0);
                let frac = if c.total > 0.0 {
                    (remaining / c.total as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let cx = (card.left + px(10.0) + px(11.0)) as f32;
                let cy = (card.top + px(10.0) + px(12.0)) as f32;
                let rr = px(9.5) as f32;
                g.ring(cx, cy, rr, t.soft(t.ink, 31), 2.2 * k);
                g.arc(cx, cy, rr, -90.0, 360.0 * frac, t.hold, 2.2 * k);
                g.text(
                    &format!("{}", remaining.ceil() as i32),
                    RECT {
                        left: (cx - rr) as i32,
                        top: (cy - rr) as i32,
                        right: (cx + rr) as i32,
                        bottom: (cy + rr) as i32,
                    },
                    f.mono11sb,
                    t.ink,
                    1,
                    false,
                    false,
                );
                g.text(&c.summary, text, f.f12sb, t.ink, 0, false, true);

                // Cancel (secondary) and Now (primary, Components.swift).
                let cancel_hover = hover == Some(Hit::ConfirmCancel);
                g.fill_round(
                    l.confirm_cancel,
                    px(7.0) as f32,
                    if cancel_hover { t.bg } else { t.surface },
                );
                g.stroke_round(l.confirm_cancel, px(7.0) as f32, t.hairline_strong, 0.5 * k);
                g.text("Cancel", l.confirm_cancel, f.f125, t.ink, 1, false, false);
                hits.push((Hit::ConfirmCancel, l.confirm_cancel));
                g.fill_round_grad(l.confirm_now, px(7.0) as f32, t.canopy_hi, t.canopy);
                g.text("Now", l.confirm_now, f.f12sb, 0xFFFFFF, 1, false, false);
                hits.push((Hit::ConfirmNow, l.confirm_now));
            }

            // ------------------------------------------------ recent
            if let Some(head) = l.recent_head {
                g.text(
                    "Recent",
                    RECT {
                        left: head.left,
                        top: head.top,
                        right: head.right,
                        bottom: head.bottom,
                    },
                    f.f11,
                    t.ink3,
                    0,
                    false,
                    false,
                );
            }
            if let Some(r) = l.recent_empty {
                g.text(
                    "Nothing yet. Ask for something above.",
                    r,
                    f.f12,
                    t.ink2,
                    0,
                    false,
                    true,
                );
            }
            for (i, r) in l.recent_rows.iter().enumerate() {
                let Some(task) = s.recent.get(i) else { continue };
                let cx = (r.left + px(8.0)) as f32;
                let cy = (r.top + px(13.0)) as f32;
                g.step_glyph(cx, cy, &t, if task.ok { Glyph::Done } else { Glyph::Failed }, 1.0);
                g.text(
                    &task.title,
                    RECT {
                        left: r.left + px(22.0),
                        top: r.top,
                        right: r.right - px(96.0),
                        bottom: r.bottom,
                    },
                    f.f13,
                    t.ink,
                    0,
                    false,
                    true,
                );
                let dur = if task.secs < 10.0 {
                    format!("{:.1} s", task.secs)
                } else if task.secs < 60.0 {
                    format!("{:.0} s", task.secs)
                } else if task.secs < 3600.0 {
                    format!("{:.0} min", task.secs / 60.0)
                } else {
                    format!("{:.0} h", task.secs / 3600.0)
                };
                g.text(
                    &dur,
                    RECT {
                        left: r.right - px(88.0),
                        top: r.top,
                        right: r.right - px(40.0),
                        bottom: r.bottom,
                    },
                    f.mono11,
                    t.ink3,
                    2,
                    false,
                    false,
                );
                let ago = task.started.elapsed().as_secs();
                let ago = if ago < 3600 {
                    format!("{} m", (ago / 60).max(1))
                } else {
                    format!("{} h", ago / 3600)
                };
                g.text(
                    &ago,
                    RECT {
                        left: r.right - px(34.0),
                        top: r.top,
                        right: r.right,
                        bottom: r.bottom,
                    },
                    f.f11,
                    t.ink3,
                    2,
                    false,
                    false,
                );
            }

            // Hairlines, then the footer links.
            for y in &l.hairlines {
                g.line(0.0, *y as f32, w as f32, *y as f32, t.hairline, 1.0);
            }
            let hide_color = if hover == Some(Hit::Hide) { t.ink } else { t.ink2 };
            let quit_color = if hover == Some(Hit::Quit) { t.ink } else { t.ink2 };
            g.text("Hide", l.hide, f.f12, hide_color, 0, false, false);
            g.text("Quit", l.quit, f.f12, quit_color, 2, false, false);
            hits.push((Hit::Hide, l.hide));
            hits.push((Hit::Quit, l.quit));
        }

        *app.hits.lock().unwrap() = hits;
    }

    // ------------------------------------------------------------ hit tests

    fn hit_test(app: &App, x: i32, y: i32) -> Option<Hit> {
        let hits = app.hits.lock().unwrap();
        for (h, r) in hits.iter() {
            if x >= r.left && x < r.right && y >= r.top && y < r.bottom {
                return Some(*h);
            }
        }
        None
    }

    // -------------------------------------------------------------- actions

    // The last foreground window that was not ours. In Drive mode the client
    // posts keys to the foreground window; without handing focus back after
    // Enter or Now, alt+f4 would close the panel instead of the target app.
    static LAST_OTHER: AtomicIsize = AtomicIsize::new(0);

    fn note_foreground(ours: HWND) {
        // SAFETY: plain window queries.
        let fg = unsafe { GetForegroundWindow() };
        if fg.0.is_null() || fg == ours {
            return;
        }
        let mut pid = 0u32;
        // SAFETY: valid out pointer.
        unsafe { GetWindowThreadProcessId(fg, Some(&mut pid)) };
        if pid != 0 && pid != std::process::id() {
            LAST_OTHER.store(fg.0 as isize, Ordering::Relaxed);
        }
    }

    fn restore_foreground() {
        let h = LAST_OTHER.load(Ordering::Relaxed);
        if h != 0 {
            // SAFETY: the stored handle is a window that was foreground before.
            unsafe {
                let _ = SetForegroundWindow(HWND(h as *mut c_void));
            }
        }
    }

    fn send(app: &App) {
        // SAFETY: our own edit controls.
        let text = unsafe { text_of(app.ask) }.trim().to_string();
        if text.is_empty() {
            return;
        }
        unsafe { set_text(app.ask, "") };
        let target = unsafe { text_of(app.target) }.trim().to_string();
        {
            let mut s = app.shared.lock().unwrap();
            if s.target != target {
                s.target = target.clone();
                let _ = app.tx.send(Cmd::Target(target));
            }
            s.current = Some(text.clone());
            s.started = Instant::now();
            s.steps.clear();
            s.status = "Thinking".into();
            s.tone = Tone::Busy;
            s.note = None;
        }
        let _ = app.tx.send(Cmd::Ask(text));
        restore_foreground();
    }

    fn config_path() -> Option<std::path::PathBuf> {
        std::env::var_os("USERPROFILE").map(|h| {
            std::path::PathBuf::from(h)
                .join(".config")
                .join("freefall")
                .join("config.toml")
        })
    }

    /// The wake name from config.toml, else "jarvis".
    fn load_wake_name() -> String {
        let Some(p) = config_path() else { return "jarvis".into() };
        let std::result::Result::Ok(text) = std::fs::read_to_string(&p) else {
            return "jarvis".into();
        };
        for line in text.lines() {
            let t = line.trim_start();
            if let Some((k, v)) = t.split_once('=')
                && k.trim() == "wake_name"
            {
                let v = v.trim().trim_start_matches('"');
                if let Some(end) = v.find('"') {
                    let name = v[..end].replace("\\\"", "\"").replace("\\\\", "\\");
                    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
                    if !name.is_empty() {
                        return name;
                    }
                }
            }
        }
        "jarvis".into()
    }

    /// Write wake_name to config.toml, keeping every other line.
    fn save_wake_name(name: &str) {
        let Some(p) = config_path() else { return };
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let old = std::fs::read_to_string(&p).unwrap_or_default();
        let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
        let new_line = format!("wake_name = \"{escaped}\"");
        let mut out: Vec<String> = Vec::new();
        let mut replaced = false;
        for line in old.lines() {
            let t = line.trim_start();
            let is_wake = t.split_once('=').is_some_and(|(k, _)| k.trim() == "wake_name");
            if is_wake {
                if !replaced {
                    out.push(new_line.clone());
                    replaced = true;
                }
            } else {
                out.push(line.to_string());
            }
        }
        if !replaced {
            out.push(new_line);
        }
        let mut text = out.join("\n");
        text.push('\n');
        let _ = std::fs::write(&p, text);
    }

    /// The wake field changed: save it and restart the session with the new name.
    fn apply_wake(app: &App) {
        let raw = unsafe { text_of(app.wake) };
        let name = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        let name = if name.is_empty() { "jarvis".to_string() } else { name };
        unsafe { set_text(app.wake, &name) };
        let changed = {
            let mut s = app.shared.lock().unwrap();
            if s.wake != name {
                s.wake = name.clone();
                true
            } else {
                false
            }
        };
        if changed {
            save_wake_name(&name);
            let _ = app.tx.send(Cmd::WakeName(name));
        }
        refresh(app.hwnd);
    }

    fn copy_answer(app: &App) {
        let text = app.shared.lock().unwrap().answer.clone();
        let Some(text) = text else { return };
        let u: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: clipboard calls with a buffer that outlives the call.
        unsafe {
            if OpenClipboard(Some(app.hwnd)).is_err() {
                return;
            }
            let _ = EmptyClipboard();
            let bytes = u.len() * 2;
            if let std::result::Result::Ok(h) = GlobalAlloc(GMEM_MOVEABLE, bytes) {
                let p = GlobalLock(h);
                if !p.is_null() {
                    std::ptr::copy_nonoverlapping(u.as_ptr() as *const u8, p as *mut u8, bytes);
                    let _ = GlobalUnlock(h);
                    let _ = SetClipboardData(13, Some(HANDLE(h.0)));
                }
            }
            let _ = CloseClipboard();
        }
    }

    fn act(app: &App, hit: Hit) {
        match hit {
            Hit::Ask => unsafe {
                let _ = SetFocus(Some(app.ask));
            },
            Hit::Target => unsafe {
                let _ = SetFocus(Some(app.target));
            },
            Hit::Wake => unsafe {
                let _ = SetFocus(Some(app.wake));
            },
            Hit::Mode(i) => {
                let m = mode_at(i);
                let mut s = app.shared.lock().unwrap();
                if m == Mode::Background && s.target.trim().is_empty() {
                    s.note = Some("Type the target app name first (for example notepad).".into());
                    drop(s);
                    refresh(app.hwnd);
                    return;
                }
                let cur = mode_index(s.mode);
                if cur != i {
                    s.mode = m;
                    s.note = None;
                    *app.seg_anim.lock().unwrap() = Some((Instant::now(), cur, i));
                    let _ = app.tx.send(Cmd::Mode(m));
                }
            }
            Hit::Stop => {
                let _ = app.tx.send(Cmd::Stop);
                let mut s = app.shared.lock().unwrap();
                s.status = "Paused".into();
                s.tone = Tone::Hold;
            }
            Hit::Copy => copy_answer(app),
            Hit::Dismiss => {
                app.shared.lock().unwrap().answer = None;
            }
            Hit::ConfirmNow => {
                restore_foreground();
                let _ = app.tx.send(Cmd::Confirm(true));
                app.shared.lock().unwrap().confirm = None;
            }
            Hit::ConfirmCancel => {
                let _ = app.tx.send(Cmd::Confirm(false));
                app.shared.lock().unwrap().confirm = None;
            }
            Hit::Hide => unsafe {
                let _ = ShowWindow(app.hwnd, SW_HIDE);
            },
            Hit::Quit => unsafe {
                let _ = DestroyWindow(app.hwnd);
            },
        }
        refresh(app.hwnd);
    }

    // ------------------------------------------------------------------ tray

    unsafe fn tray_add(app: &App) {
        // SAFETY: tray calls on our own window with a live struct.
        unsafe {
            let icon = LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
            let tip = wide("Freefall");
            let mut sz_tip = [0u16; 128];
            for (i, u) in tip.iter().take(127).enumerate() {
                sz_tip[i] = *u;
            }
            let nid = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: app.hwnd,
                uID: 1,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                uCallbackMessage: WM_TRAY,
                hIcon: icon,
                szTip: sz_tip,
                ..Default::default()
            };
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        }
    }

    unsafe fn tray_remove(app: &App) {
        // SAFETY: removing the icon we added.
        unsafe {
            let nid = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: app.hwnd,
                uID: 1,
                ..Default::default()
            };
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
    }

    unsafe fn show_window(hwnd: HWND, ask: HWND) {
        // SAFETY: our own window and edit control.
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(ask));
        }
    }

    fn toggle(hwnd: HWND, ask: HWND) {
        // SAFETY: plain window visibility query and show.
        unsafe {
            if IsWindowVisible(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_HIDE);
            } else {
                show_window(hwnd, ask);
            }
        }
    }

    // ------------------------------------------------------------------ edit

    unsafe extern "system" fn ask_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        // Enter sends; in the wake field it saves the name. Escape hides the panel.
        if msg == WM_KEYDOWN && wparam.0 == 0x0D {
            // SAFETY: parent is our window; tell it to send.
            unsafe {
                let parent = GetParent(hwnd).unwrap_or_default();
                let app = GetWindowLongPtrW(parent, GWLP_USERDATA) as *const App;
                if !app.is_null() {
                    if hwnd == (*app).wake {
                        apply_wake(&*app);
                    } else {
                        send(&*app);
                    }
                }
            }
            return LRESULT(0);
        }
        if msg == WM_KEYDOWN && wparam.0 == 0x1B {
            // SAFETY: hide our own window.
            unsafe {
                let parent = GetParent(hwnd).unwrap_or_default();
                let _ = ShowWindow(parent, SW_HIDE);
            }
            return LRESULT(0);
        }
        // SAFETY: call the previous proc with the same arguments.
        unsafe {
            let parent = GetParent(hwnd).unwrap_or_default();
            let app = GetWindowLongPtrW(parent, GWLP_USERDATA) as *const App;
            let old = if app.is_null() { 0 } else { (*app).edit_old };
            if old == 0 {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            } else {
                CallWindowProcW(std::mem::transmute::<isize, WNDPROC>(old), hwnd, msg, wparam, lparam)
            }
        }
    }

    /// How soon the panel needs another frame, and which small rectangles
    /// changed when only the pulsing dot or the countdown ring moves.
    fn panel_frame(app: &App) -> (u64, Vec<(i32, i32, i32, i32)>) {
        if app.slide.lock().map(|g| g.is_some()).unwrap_or(false)
            || app.seg_anim.lock().map(|g| g.is_some()).unwrap_or(false)
        {
            return (16, Vec::new());
        }
        let std::result::Result::Ok(s) = app.shared.lock() else {
            return (250, Vec::new());
        };
        let now = Instant::now();
        if s.answer
            .as_deref()
            .is_some_and(|a| now.duration_since(s.answer_born).as_secs_f32() < type_seconds(a))
        {
            return (16, Vec::new());
        }
        if s.steps
            .iter()
            .any(|st| now.duration_since(st.born) < Duration::from_millis(220))
        {
            return (16, Vec::new());
        }
        let confirm = s.confirm.as_ref().is_some_and(|c| now < c.until);
        let pulse = s.tone == Tone::Busy && s.steps.last().is_some_and(|st| st.ok);
        // The voice waveform moves while the mic streams and the panel is open.
        let voice = s.mic_ready && unsafe { IsWindowVisible(app.hwnd).as_bool() };
        // Once a second a full frame refreshes the elapsed timer and ages.
        let stale = app
            .last_full
            .lock()
            .map(|t| now.duration_since(*t) >= Duration::from_millis(900))
            .unwrap_or(true);
        if (confirm || pulse || voice) && !stale {
            // Only the moving boxes are repainted: the ring, the active dot
            // and the voice card waveform.
            let key = layout_key(&s);
            let cached = app
                .layout_cache
                .lock()
                .ok()
                .and_then(|c| c.as_ref().filter(|(k, _)| *k == key).map(|(_, l)| l.clone()));
            if let Some(l) = cached {
                let k = scale();
                let px = |v: f32| (v * k).round() as i32;
                let mut clips = Vec::new();
                if confirm && let Some(card) = l.confirm_card {
                    let cx = card.left + px(10.0) + px(11.0);
                    let cy = card.top + px(10.0) + px(12.0);
                    let rr = px(9.5) + px(4.0);
                    clips.push((cx - rr, cy - rr, cx + rr, cy + rr));
                }
                if pulse && let Some(r) = l.steps.last() {
                    clips.push((r.left, r.top, r.left + px(24.0), r.bottom));
                }
                if voice {
                    let r = l.voice_card;
                    clips.push((r.left, r.top, r.right, r.bottom));
                }
                if !clips.is_empty() {
                    return (if voice { 16 } else { 50 }, clips);
                }
            }
            return (50, Vec::new());
        }
        // The elapsed timer and the "x m" ages change once a second.
        if s.current.is_some() || !s.recent.is_empty() {
            return (250, Vec::new());
        }
        (500, Vec::new())
    }

    /// Hold Ctrl+Space to talk (macOS: hold ⌃Space). Polled on the UI tick
    /// so it works in any app; chunks go to the worker in order, then end.
    /// The microphone stays open between talks: opening it takes about 0.5 s,
    /// which would cut off the first word if done on the key press. Chunks
    /// are discarded until the keys go down, so only speech is sent.
    unsafe fn talk_tick(app: &App) {
        // SAFETY: GetAsyncKeyState is a global key-state query.
        let down = |vk: u16| (unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000) != 0;
        let held = down(VK_CONTROL.0) && down(VK_SPACE.0) && !down(VK_MENU.0);
        if !held {
            *app.talk_failed.lock().unwrap() = false;
        }
        let mut mic = app.mic.lock().unwrap();
        if held && mic.is_none() && !*app.talk_failed.lock().unwrap() {
            // The startup open is not ready yet (or failed): try once now.
            match win::mic::Mic::start() {
                std::result::Result::Ok(m) => {
                    *mic = Some(m);
                }
                Err(e) => {
                    *app.talk_failed.lock().unwrap() = true;
                    if let std::result::Result::Ok(mut s) = app.shared.lock() {
                        s.note = Some(e);
                        s.tone = Tone::Bad;
                        s.mic_failed = true;
                    }
                    refresh(app.hwnd);
                    return;
                }
            }
        }
        let Some(m) = mic.as_mut() else {
            return;
        };
        let chunks = m.drain();
        if !chunks.is_empty()
            && let std::result::Result::Ok(mut s) = app.shared.lock()
        {
            for chunk in &chunks {
                record_audio(&mut s, chunk);
            }
        }
        if held {
            let talking = app.shared.lock().map(|s| s.talking).unwrap_or(false);
            if !talking {
                // Drop anything captured before the keys went down.
                if let std::result::Result::Ok(mut s) = app.shared.lock() {
                    s.talking = true;
                    s.status = "Listening".into();
                    s.tone = Tone::Busy;
                    s.note = None;
                }
                *app.audio_sent.lock().unwrap() = false;
                refresh(app.hwnd);
                return;
            }
            let mut any = false;
            for chunk in chunks {
                if app.tx.send(Cmd::Audio(chunk)).is_ok() {
                    any = true;
                }
            }
            if any {
                *app.audio_sent.lock().unwrap() = true;
            }
        } else {
            let talking = app.shared.lock().map(|s| s.talking).unwrap_or(false);
            if !talking {
                // Always hearing: stream audio to the brain for the wake name.
                for chunk in chunks {
                    let _ = app.tx.send(Cmd::WakeAudio(chunk));
                }
                return;
            }
            let mut sent = *app.audio_sent.lock().unwrap();
            for chunk in chunks {
                if app.tx.send(Cmd::Audio(chunk)).is_ok() {
                    sent = true;
                }
            }
            if sent {
                let mut pt = POINT::default();
                // SAFETY: pointer position query.
                let _ = unsafe { GetCursorPos(&mut pt) };
                let _ = app.tx.send(Cmd::AudioEnd(Point {
                    x: pt.x as f64,
                    y: pt.y as f64,
                }));
                if let std::result::Result::Ok(mut s) = app.shared.lock() {
                    s.talking = false;
                    s.status = "Thinking".into();
                    s.tone = Tone::Busy;
                }
            } else if let std::result::Result::Ok(mut s) = app.shared.lock() {
                s.talking = false;
                s.status = "Ready".into();
                s.tone = Tone::Ready;
            }
            refresh(app.hwnd);
        }
    }

    // -------------------------------------------------------------- window proc

    unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        // SAFETY: the pointer was stored in GWLP_USERDATA for this window.
        let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
        if raw == 0 {
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        let app = unsafe { &*(raw as *const App) };
        if msg == quit_message() {
            let _ = app.tx.send(Cmd::Quit);
            // Close the window through the normal path: tray icon, hotkey
            // and the worker (with the brain it started) are cleaned up.
            let _ = unsafe { DestroyWindow(hwnd) };
            return LRESULT(0);
        }
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => unsafe {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                paint(app, hdc);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            },
            WM_REFRESH => unsafe {
                // A state change repaints the whole panel, never a dirty box.
                app.anim_clips.lock().unwrap().clear();
                // Fit the panel to its content, keeping the top edge.
                let hdc = GetDC(Some(hwnd));
                let want = if let Some(g) = Gp::new(hdc) {
                    let s = app.shared.lock().unwrap();
                    layout_cached(app, &g, &s).h
                } else {
                    0
                };
                ReleaseDC(Some(hwnd), hdc);
                let mut rc = RECT::default();
                let _ = GetWindowRect(hwnd, &mut rc);
                let cur_h = rc.bottom - rc.top;
                if want > 0 && want != cur_h {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        rc.left,
                        rc.top,
                        rc.right - rc.left,
                        want,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                // Place the two edit fields inside their drawn fields. The
                // 12 pt inset keeps them clear of the rounded corners, and the
                // 22 pt height centres 13 pt text in a 40 pt field.
                let hdc = GetDC(Some(hwnd));
                if let Some(g) = Gp::new(hdc) {
                    let l = {
                        let s = app.shared.lock().unwrap();
                        layout_cached(app, &g, &s)
                    };
                    let k = scale();
                    let px = |v: f32| (v * k).round() as i32;
                    // The field keeps its placeholder while it is empty and
                    // not focused, like a native cue banner.
                    let place = |field: HWND, ph: HWND, r: RECT| {
                        let left = r.left + px(12.0);
                        let tall = px(22.0);
                        let top = r.top + ((r.bottom - r.top) - tall) / 2;
                        let wide = r.right - r.left - px(24.0);
                        let _ = SetWindowPos(field, None, left, top, wide, tall, SWP_NOZORDER | SWP_NOACTIVATE);
                        let _ = SetWindowPos(ph, None, left, top, wide, tall, SWP_NOZORDER | SWP_NOACTIVATE);
                        let show = text_of(field).is_empty() && GetFocus() != field;
                        let _ = ShowWindow(ph, if show { SW_SHOW } else { SW_HIDE });
                    };
                    place(app.ask, app.ask_ph, l.ask);
                    place(app.wake, app.wake_ph, l.wake);
                    match l.target {
                        Some(t) => {
                            let _ = ShowWindow(app.target, SW_SHOW);
                            place(app.target, app.target_ph, t);
                        }
                        None => {
                            let _ = ShowWindow(app.target, SW_HIDE);
                            let _ = ShowWindow(app.target_ph, SW_HIDE);
                        }
                    }
                }
                ReleaseDC(Some(hwnd), hdc);
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            },
            WM_TIMER => unsafe {
                note_foreground(hwnd);
                talk_tick(app);
                // Slide the panel in after it is shown.
                let anim = *app.slide.lock().unwrap();
                let mut animating = false;
                if let Some((start, from, to)) = anim {
                    animating = true;
                    let e = (start.elapsed().as_secs_f32() / 0.16).clamp(0.0, 1.0);
                    let e = 1.0 - (1.0 - e).powi(3);
                    let y = from + ((to - from) as f32 * e) as i32;
                    let mut rc = RECT::default();
                    let _ = GetWindowRect(hwnd, &mut rc);
                    let _ = SetWindowPos(hwnd, None, rc.left, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                    if e >= 1.0 {
                        *app.slide.lock().unwrap() = None;
                        animating = false;
                    }
                }
                // Repaint at 60 fps only while something moves; otherwise 4 Hz.
                let now = Instant::now();
                let mut next = app.next_paint.lock().unwrap();
                if animating || now >= *next {
                    let (ms, clips) = if animating { (16, Vec::new()) } else { panel_frame(app) };
                    // SetTimer(16) really fires every ~15.6 ms: aim a little
                    // early so every tick paints instead of every other one.
                    *next = now + Duration::from_millis(ms.saturating_sub(4));
                    *app.anim_clips.lock().unwrap() = clips;
                    drop(next);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            },
            WM_MOUSEMOVE => unsafe {
                let x = (lparam.0 as i32) & 0xFFFF;
                let y = ((lparam.0 as i32) >> 16) & 0xFFFF;
                let hit = hit_test(app, x, y);
                let mut h = app.hover.lock().unwrap();
                if *h != hit {
                    *h = hit;
                    drop(h);
                    app.anim_clips.lock().unwrap().clear();
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
                LRESULT(0)
            },
            0x02A3 => {
                *app.hover.lock().unwrap() = None;
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                LRESULT(0)
            }
            WM_LBUTTONDOWN => unsafe {
                let x = (lparam.0 as i32) & 0xFFFF;
                let y = ((lparam.0 as i32) >> 16) & 0xFFFF;
                *app.pressed.lock().unwrap() = hit_test(app, x, y);
                let _ = SetCapture(hwnd);
                LRESULT(0)
            },
            WM_LBUTTONUP => unsafe {
                let _ = ReleaseCapture();
                let x = (lparam.0 as i32) & 0xFFFF;
                let y = ((lparam.0 as i32) >> 16) & 0xFFFF;
                let pressed = app.pressed.lock().unwrap().take();
                if let Some(p) = pressed
                    && hit_test(app, x, y) == Some(p)
                {
                    act(app, p);
                }
                LRESULT(0)
            },
            WM_KEYDOWN => {
                if wparam.0 == 0x1B {
                    let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
                }
                LRESULT(0)
            }
            WM_NCHITTEST => unsafe {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let _ = ScreenToClient(hwnd, &mut pt);
                if pt.y < (40.0 * scale()) as i32 {
                    LRESULT(HTCAPTION as isize)
                } else {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            },
            WM_CTLCOLOREDIT => unsafe {
                let hdc = HDC(wparam.0 as *mut c_void);
                let t = app.theme;
                SetTextColor(hdc, cref(t.ink));
                SetBkColor(hdc, cref(t.sunken));
                LRESULT(app.brush_sunken.0 as isize)
            },
            WM_CTLCOLORSTATIC => unsafe {
                // The placeholder statics paint an opaque field background, so
                // a moved or repainted placeholder leaves no old text behind.
                let hdc = HDC(wparam.0 as *mut c_void);
                SetTextColor(hdc, cref(app.theme.ink3));
                SetBkColor(hdc, cref(app.theme.sunken));
                SetBkMode(hdc, OPAQUE);
                LRESULT(app.brush_sunken.0 as isize)
            },
            WM_COMMAND => {
                let id = (wparam.0 as u32 & 0xFFFF) as usize;
                let code = (wparam.0 as u32) >> 16;
                if (id == ID_ASK || id == ID_TARGET || id == ID_WAKE)
                    && (code == 0x100 || code == 0x200 || code == 0x300)
                {
                    // EN_SETFOCUS / EN_KILLFOCUS / EN_CHANGE: the focus ring,
                    // the placeholder and the target field follow.
                    if id == ID_WAKE && code == 0x200 {
                        apply_wake(app);
                    }
                    refresh(hwnd);
                }
                LRESULT(0)
            }
            WM_DPICHANGED => unsafe {
                // Dragged to a monitor with other scaling: re-lay everything
                // out at the new DPI instead of stretching the old pixels.
                let k = ((wparam.0 & 0xFFFF) as f32 / 96.0).max(0.5);
                set_scale(k);
                let app = &mut *(raw as *mut App);
                app.fonts.free();
                app.fonts = Fonts::new(k);
                let r = &*(lparam.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    (W * k).round() as i32,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                refresh(hwnd);
                LRESULT(0)
            },
            WM_SETCURSOR => unsafe {
                // Links read as links: a hand over Copy, Dismiss, Hide, Quit.
                let link = matches!(
                    *app.hover.lock().unwrap(),
                    Some(Hit::Copy) | Some(Hit::Dismiss) | Some(Hit::Hide) | Some(Hit::Quit)
                );
                if link {
                    let hand = LoadCursorW(None, IDC_HAND).unwrap_or_default();
                    SetCursor(Some(hand));
                    return LRESULT(1);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            },
            WM_SETTINGCHANGE => unsafe {
                let t = Theme::new(system_dark());
                let _ = DeleteObject(HGDIOBJ(app.brush_sunken.0));
                let brush = CreateSolidBrush(cref(t.sunken));
                let app = &mut *(raw as *mut App);
                app.theme = t;
                app.brush_sunken = brush;
                if let Some(m) = CUR_THEME.get() {
                    *m.lock().unwrap() = t;
                }
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            },
            WM_HOTKEY => {
                match wparam.0 as i32 {
                    HOTKEY_ID => toggle(hwnd, app.ask),
                    HOTKEY_QUIT_ID => unsafe {
                        let _ = DestroyWindow(hwnd);
                    },
                    _ => {}
                }
                LRESULT(0)
            }
            WM_TRAY => unsafe {
                let ev = (lparam.0 as u32) & 0xFFFF;
                if ev == WM_LBUTTONUP || ev == WM_LBUTTONDBLCLK {
                    toggle(hwnd, app.ask);
                } else if ev == WM_RBUTTONUP {
                    if let std::result::Result::Ok(menu) = CreatePopupMenu() {
                        let _ = AppendMenuW(menu, MF_STRING, 1, w!("Open Freefall"));
                        let _ = AppendMenuW(menu, MF_STRING, 2, w!("Quit"));
                        let mut pt = POINT::default();
                        let _ = GetCursorPos(&mut pt);
                        let _ = SetForegroundWindow(hwnd);
                        let cmd = TrackPopupMenu(
                            menu,
                            TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_RETURNCMD,
                            pt.x,
                            pt.y,
                            None,
                            hwnd,
                            None,
                        );
                        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
                        let _ = DestroyMenu(menu);
                        if cmd.0 == 1 {
                            show_window(hwnd, app.ask);
                        } else if cmd.0 == 2 {
                            let _ = DestroyWindow(hwnd);
                        }
                    }
                }
                LRESULT(0)
            },
            WM_CLOSE => unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
                LRESULT(0)
            },
            WM_DESTROY => unsafe {
                tray_remove(app);
                let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID);
                let _ = UnregisterHotKey(Some(hwnd), HOTKEY_QUIT_ID);
                let _ = app.tx.send(Cmd::Quit);
                PostQuitMessage(0);
                LRESULT(0)
            },
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    // -------------------------------------------------------------- companion

    const PF_PARGB: i32 = 0x000E_200B;

    /// The Drop that follows the pointer, with the state pill under it
    /// (macOS Overlay.swift / BuddyViews.swift). A layered, click-through
    /// window: only the stop button takes clicks.
    struct Buddy {
        hwnd: HWND,
        shared: Arc<Mutex<Shared>>,
        tx: Sender<Cmd>,
        memdc: HDC,
        _dib: HBITMAP,
        _bmp: *mut GpBitmap,
        /// Image graphics drawing straight into the DIB's pixels (no copy).
        rawg: *mut GpGraphics,
        bits: *mut u8,
        w: i32,
        h: i32,
        size: f32,
        pos: (f32, f32),
        vel: (f32, f32),
        /// 0 = Drop following the pointer, 1 = sphere docked at top center.
        morph: f32,
        mvel: f32,
        pill: RECT,
        stop: RECT,
        has_pill: bool,
        start: Instant,
        last: Instant,
    }

    unsafe fn buddy_draw(b: &mut Buddy) {
        let k = scale();
        let px = |v: f32| (v * k).round() as i32;
        let t = match CUR_THEME.get() {
            Some(m) => *m.lock().unwrap(),
            None => Theme::new(system_dark()),
        };
        let (status, tone, mut said, awake) = {
            let s = b.shared.lock().unwrap();
            (s.status.clone(), s.tone, s.say.clone(), s.awake)
        };
        // A said line stays about 8 s, fading out at the end.
        const SAY_FOR: f32 = 8.0;
        if let Some((_, born)) = &said
            && born.elapsed().as_secs_f32() >= SAY_FOR + 0.4
        {
            if let std::result::Result::Ok(mut s) = b.shared.lock() {
                s.say = None;
            }
            said = None;
        }
        let time = b.start.elapsed().as_secs_f32();
        let m_raw = b.morph;
        let m = m_raw.clamp(0.0, 1.0);
        // Bouncy idle: a hop, squash and stretch driven by its own velocity.
        let phase = time * 1.9;
        let hop = -(phase.sin().abs()) * 4.5 * k * m;
        let stretch = phase.cos() * 0.055 * m;
        let breath = 0.5 - 0.5 * (time * std::f32::consts::TAU / 3.2).cos();
        let drop_half = b.size * 0.5;
        let orb_r = b.size * 1.07;
        let orb_cy = orb_r + 18.0 * k;
        let cx = drop_half + m * (b.w as f32 * 0.5 - drop_half);
        let cy = drop_half + m * (orb_cy - drop_half) - 1.5 * k * breath * (1.0 - m) + hop;
        let sc = 1.0 + 0.035 * breath;
        let dsize = b.size * sc * (1.0 - 0.32 * m);
        let (c1, c2) = match tone {
            Tone::Hold => (t.hold, t.hold),
            Tone::Bad => (t.cutaway, t.cutaway),
            _ => (t.canopy_hi, t.canopy_deep),
        };
        let shape_half = drop_half + m * (orb_r - drop_half);
        let bottom = cy + shape_half;
        b.has_pill = status != "Ready" && status != "Not connected";
        b.pill = RECT::default();
        b.stop = RECT::default();

        // SAFETY: b.rawg is our persistent image graphics; pixels are the DIB's.
        unsafe {
            let g = std::mem::ManuallyDrop::new(Gp { g: b.rawg });
            // Clear to fully transparent (Gp::clear would make it opaque).
            let _ = GdipGraphicsClear(g.g, 0);
            // The drop fades out as the sphere pops in.
            if m < 0.99 {
                let a = ((1.0 - m) * 255.0).round() as u8;
                g.circle(cx, cy + drop_half * 0.24, drop_half * 1.04, argb(c1, a / 6));
                g.drop(cx - dsize * 0.5, cy - dsize * 0.5, dsize, c1, c2, a);
            }
            if m > 0.01 {
                let a = (m * 255.0).round() as u8;
                // The spring's overshoot becomes a little pop on landing.
                let bounce = 1.0 + 0.30 * (m_raw - 1.0).max(0.0) + 0.045 * breath;
                let rx = orb_r * bounce * (1.0 - stretch * 0.75);
                let ry = orb_r * bounce * (1.0 + stretch);
                // Soft echoes ripple out while it waits for a task.
                if awake && status.eq_ignore_ascii_case("Awake") {
                    for i in 0..2 {
                        let ph = (time * 0.55 + i as f32 * 0.5) % 1.0;
                        let rr = orb_r * (0.98 + 0.85 * ph);
                        let aa = ((1.0 - ph).powi(2) * 120.0 * m) as u8;
                        g.ring(cx, cy, rr, argb(c1, aa), (1.6 * k).max(1.0));
                    }
                }
                // Soft halo behind the sphere.
                g.circle(cx, cy, orb_r * 1.65, argb(c1, (m * 22.0) as u8));
                g.circle(cx, cy, orb_r * 1.30, argb(c1, (m * 42.0) as u8));
                g.orb(cx, cy, rx, ry, lighter(c1, 0.5), c2, a);
                // Slow orbiting sparks and a glint drifting across the sphere.
                let rot = time * 1.35;
                for i in 0..2 {
                    let ang = rot + i as f32 * std::f32::consts::PI + 0.5;
                    let rr = orb_r * 1.18;
                    let aa = (m * (155.0 + 70.0 * (time * 2.4 + i as f32).sin())) as u8;
                    g.circle(
                        cx + ang.cos() * rr,
                        cy + ang.sin() * rr * 0.92,
                        1.6 * k,
                        argb(lighter(c1, 0.65), aa),
                    );
                }
                let glint = (time * 0.9).sin();
                g.ellipse(
                    cx - rx * 0.34 + glint * rx * 0.10,
                    cy - ry * 0.40,
                    rx * 0.13,
                    ry * 0.07,
                    -28.0,
                    argb(0xFFFFFF, (a as u32 * 110 / 255) as u8),
                );
            }
            // pause bars while paused/waiting
            if tone == Tone::Hold && m > 0.2 {
                let bar = shape_half * 0.18;
                let tall = shape_half * 0.78;
                for sx in [-shape_half * 0.24, shape_half * 0.24] {
                    g.fill_round(
                        RECT {
                            left: (cx + sx - bar * 0.5) as i32,
                            top: (cy - tall * 0.5) as i32,
                            right: (cx + sx + bar * 0.5) as i32,
                            bottom: (cy + tall * 0.5) as i32,
                        },
                        bar * 0.45,
                        0xFFFFFFFF,
                    );
                }
            }
            let f = match FONTS_BUDDY.get() {
                Some(p) => *p as *mut GpFont,
                None => {
                    let _ = GdipFlush(g.g, FlushIntentionSync);
                    return;
                }
            };
            if let Some((text, born)) = &said {
                // Speech bubble under the drop: fades and slides in, then
                // fades out after a few seconds. It takes the pill's place
                // while it is up.
                let age = born.elapsed().as_secs_f32();
                let tin = (age / 0.24).min(1.0);
                let back = 1.70158;
                let tin = 1.0 + (back + 1.0) * (tin - 1.0).powi(3) + back * (tin - 1.0).powi(2);
                let tout = ((SAY_FOR + 0.4 - age) / 0.4).clamp(0.0, 1.0);
                let a = (tin.min(1.0).min(tout) * 255.0).round() as u8;
                if a > 0 {
                    let maxw = (196.0 * k).round();
                    let padx = (10.0 * k).round();
                    let pady = (7.0 * k).round();
                    let inner = (maxw - padx * 2.0).max(40.0);
                    let th = g.measure(text, f, inner, true);
                    let tw = g.measure_w(text, f).min(inner);
                    let bw = (tw + padx * 2.0 + 6.0 * k).min(maxw).max(64.0 * k).round() as i32;
                    let bh = (th + pady * 2.0).round() as i32;
                    let slide = ((1.0 - tin) * 10.0 * k).round() as i32;
                    let left = ((cx - bw as f32 * 0.5).round() as i32).clamp(px(2.0), b.w - bw - px(2.0));
                    let top = (bottom + 8.0 * k).round() as i32 + slide;
                    let bubble = RECT {
                        left,
                        top,
                        right: left + bw,
                        bottom: top + bh,
                    };
                    let r = (10.0 * k).min(bh as f32 * 0.5);
                    g.fill_round(bubble, r, argb(t.surface, a.saturating_sub(6).max(1)));
                    g.stroke_round(bubble, r, argb(t.hairline_strong, a / 2), 0.5 * k);
                    g.text(
                        typed_prefix(text, age),
                        RECT {
                            left: bubble.left + padx as i32,
                            top: bubble.top + pady as i32,
                            right: bubble.right - padx as i32,
                            bottom: bubble.bottom - pady as i32,
                        },
                        f,
                        argb(t.ink, a),
                        0,
                        true,
                        false,
                    );
                }
                let _ = GdipFlush(g.g, FlushIntentionSync);
                return;
            }
            if !b.has_pill {
                let _ = GdipFlush(g.g, FlushIntentionSync);
                return;
            }
            let label = status.as_str();
            let tw = if f.is_null() {
                label.len() as f32 * 6.0 * k
            } else {
                g.measure_w(label, f)
            };
            let padl = px(10.0);
            let gap = px(7.0);
            let dot = px(6.0);
            let stop = px(18.0);
            let padr = px(4.0);
            let top = (bottom + 6.0 * k).round() as i32;
            let h = px(26.0);
            let w = padl + dot + gap + tw as i32 + gap + stop + padr;
            let left = ((cx - w as f32 * 0.5).round() as i32).clamp(px(2.0), b.w - w - px(2.0));
            let pill = RECT {
                left,
                top,
                right: left + w,
                bottom: top + h,
            };
            b.pill = pill;
            g.fill_round(pill, (h as f32) * 0.5, argb(t.surface, 230));
            g.stroke_round(pill, (h as f32) * 0.5, t.hairline_strong, 0.5 * k);
            let dotc = match tone {
                Tone::Ready => t.landed,
                Tone::Busy => t.canopy,
                Tone::Hold => t.hold,
                Tone::Bad => t.cutaway,
            };
            g.circle(
                (pill.left + padl + dot / 2) as f32,
                (top + h / 2) as f32,
                dot as f32 * 0.5,
                dotc,
            );
            let tx0 = pill.left + padl + dot + gap;
            g.text(
                label,
                RECT {
                    left: tx0,
                    top,
                    right: tx0 + tw as i32 + px(2.0),
                    bottom: top + h,
                },
                f,
                t.ink,
                0,
                false,
                false,
            );
            let scx = tx0 + tw as i32 + gap + stop / 2;
            let scy = top + h / 2;
            g.circle(scx as f32, scy as f32, (stop as f32) * 0.5, argb(t.ink, 26));
            let sq = px(7.0);
            g.fill_round(
                RECT {
                    left: scx - sq / 2,
                    top: scy - sq / 2,
                    right: scx - sq / 2 + sq,
                    bottom: scy - sq / 2 + sq,
                },
                1.5 * k,
                t.ink,
            );
            b.stop = RECT {
                left: scx - stop / 2,
                top: scy - stop / 2,
                right: scx + stop / 2,
                bottom: scy + stop / 2,
            };
            let _ = GdipFlush(g.g, FlushIntentionSync);
        }
    }

    static FONTS_BUDDY: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

    /// One step of a damped spring (semi-implicit Euler): fast, smooth,
    /// with a small bounce when under-damped.
    fn spring_step(x: &mut f32, v: &mut f32, target: f32, k: f32, c: f32, dt: f32) {
        *v += ((target - *x) * k - *v * c) * dt;
        *x += *v * dt;
    }

    unsafe fn buddy_tick(b: &mut Buddy) {
        // SAFETY: b is our live buddy state; GDI/GDI+ calls use its own objects.
        unsafe {
            let mut cur = POINT::default();
            let _ = GetCursorPos(&mut cur);
            let k = scale();
            let now = Instant::now();
            let dt = now.duration_since(b.last).as_secs_f32().clamp(0.001, 0.05);
            b.last = now;
            let awake = b.shared.lock().map(|s| s.awake).unwrap_or(false);
            // Drop <-> sphere: an under-damped spring makes the change pop.
            let mt = if awake { 1.0 } else { 0.0 };
            spring_step(&mut b.morph, &mut b.mvel, mt, 150.0, 12.0, dt);
            if (mt - b.morph).abs() < 0.001 && b.mvel.abs() < 0.01 {
                b.morph = mt;
                b.mvel = 0.0;
            }
            let m = b.morph.clamp(0.0, 1.0);
            // The shape's centre inside the layered window (the window is
            // wider than the orb so the bubble and pill can centre on it).
            let anchor_x = b.size * 0.5 + m * (b.w as f32 * 0.5 - b.size * 0.5);
            let orb_cy = b.size * 1.07 + 18.0 * k;
            let anchor_y = b.size * 0.5 + m * (orb_cy - b.size * 0.5);
            let target = if awake {
                // Top centre of the screen's work area.
                let mut wa = RECT::default();
                let ok = SystemParametersInfoW(
                    SPI_GETWORKAREA,
                    0,
                    Some(&mut wa as *mut RECT as *mut c_void),
                    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                )
                .is_ok();
                let (left, top, right) = if ok && wa.right > wa.left {
                    (wa.left as f32, wa.top as f32, wa.right as f32)
                } else {
                    (0.0, 0.0, GetSystemMetrics(SM_CXSCREEN) as f32)
                };
                let radius = b.size * 1.07;
                let cx = (left + right) * 0.5;
                let cy = top + 18.0 * k + radius;
                (cx - anchor_x, cy - anchor_y)
            } else {
                (cur.x as f32 + 24.0 * k, cur.y as f32 + 20.0 * k)
            };
            let near = (target.0 - b.pos.0).abs() <= 0.6 && (target.1 - b.pos.1).abs() <= 0.6;
            if awake || m > 0.001 || !near {
                // Glide to the top centre and back with a springy overshoot.
                spring_step(&mut b.pos.0, &mut b.vel.0, target.0, 150.0, 15.0, dt);
                spring_step(&mut b.pos.1, &mut b.vel.1, target.1, 150.0, 15.0, dt);
                if !awake && m <= 0.001 && (target.0 - b.pos.0).abs() < 0.8 && (target.1 - b.pos.1).abs() < 0.8 {
                    b.pos = target;
                    b.vel = (0.0, 0.0);
                }
            } else {
                // Hug the pointer: a short glide only, snapped on far jumps so
                // the Drop never trails across the screen.
                let (cx, cy) = b.pos;
                let far = (target.0 - cx).abs() > 200.0 || (target.1 - cy).abs() > 200.0;
                let ease = 1.0 - (-dt / if far { 0.008 } else { 0.022 }).exp();
                let nx = cx + (target.0 - cx) * ease;
                let ny = cy + (target.1 - cy) * ease;
                b.pos = if (target.0 - nx).abs() < 0.5 && (target.1 - ny).abs() < 0.5 {
                    target
                } else {
                    (nx, ny)
                };
            }
            buddy_draw(b);
            let dst = POINT {
                x: b.pos.0.round() as i32,
                y: b.pos.1.round() as i32,
            };
            let src = POINT { x: 0, y: 0 };
            let sz = SIZE { cx: b.w, cy: b.h };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let screen = GetDC(None);
            let _ = UpdateLayeredWindow(
                b.hwnd,
                Some(screen),
                Some(&dst),
                Some(&sz),
                Some(b.memdc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            ReleaseDC(None, screen);
        }
    }

    unsafe extern "system" fn buddy_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
        if raw == 0 {
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        let b = unsafe { &mut *(raw as *mut Buddy) };
        match msg {
            WM_BUDDY_TICK => {
                unsafe { buddy_tick(b) };
                LRESULT(0)
            }
            WM_NCHITTEST => unsafe {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let _ = ScreenToClient(hwnd, &mut pt);
                let st = b.stop;
                if b.has_pill && pt.x >= st.left && pt.x < st.right && pt.y >= st.top && pt.y < st.bottom {
                    LRESULT(HTCLIENT as isize)
                } else {
                    LRESULT(HTTRANSPARENT as isize)
                }
            },
            WM_LBUTTONUP => unsafe {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let _ = ScreenToClient(hwnd, &mut pt);
                let st = b.stop;
                if b.has_pill && pt.x >= st.left && pt.x < st.right && pt.y >= st.top && pt.y < st.bottom {
                    let _ = b.tx.send(Cmd::Stop);
                    let mut s = b.shared.lock().unwrap();
                    s.status = "Paused".into();
                    s.tone = Tone::Hold;
                }
                LRESULT(0)
            },
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    /// A high-resolution waitable timer posts `WM_BUDDY_TICK` about 145 times
    /// a second: the companion follows the pointer at the display's own rate
    /// instead of stepping at the 60 Hz timer tick.
    unsafe fn buddy_clock(hwnd: HWND) {
        // SAFETY: plain Win32 timer; the thread only posts to our own window.
        unsafe {
            let target = hwnd.0 as isize;
            let timer = match CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            ) {
                std::result::Result::Ok(t) => t,
                Err(_) => {
                    // No waitable timer: a plain sleep clock still follows.
                    let _ = std::thread::Builder::new()
                        .name("freefall-buddy".into())
                        .spawn(move || {
                            loop {
                                std::thread::sleep(Duration::from_millis(7));
                                // SAFETY: posting to the buddy window; it fails once the window is gone.
                                if PostMessageW(Some(HWND(target as *mut c_void)), WM_BUDDY_TICK, WPARAM(0), LPARAM(0))
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        });
                    return;
                }
            };
            let due: i64 = -6_900 * 10; // 6.9 ms, in 100 ns units
            let raw = timer.0 as isize;
            let _ = std::thread::Builder::new()
                .name("freefall-buddy".into())
                .spawn(move || {
                    let timer = HANDLE(raw as *mut c_void);
                    loop {
                        // One-shot relative timer, re-armed every tick: a
                        // waitable timer with period 0 fires only once.
                        if SetWaitableTimer(timer, &due, 0, None, None, false).is_err() {
                            break;
                        }
                        if WaitForSingleObject(timer, INFINITE) != WAIT_EVENT(0) {
                            break;
                        }
                        // SAFETY: posting to the buddy window; it fails once the window is gone.
                        if PostMessageW(Some(HWND(target as *mut c_void)), WM_BUDDY_TICK, WPARAM(0), LPARAM(0)).is_err()
                        {
                            break;
                        }
                    }
                    let _ = CloseHandle(timer);
                });
        }
    }

    unsafe fn buddy_create(
        hinstance: HINSTANCE,
        shared: Arc<Mutex<Shared>>,
        tx: Sender<Cmd>,
        font: *mut GpFont,
    ) -> Option<HWND> {
        // SAFETY: plain window creation and GDI objects on the UI thread.
        unsafe {
            let _ = FONTS_BUDDY.set(font as usize);
            let k = scale();
            let class = wide("FreefallBuddy");
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: WNDCLASS_STYLES(0),
                lpfnWndProc: Some(buddy_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinstance,
                hIcon: LoadIconW(None, IDI_APPLICATION).unwrap_or_default(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: HBRUSH(std::ptr::null_mut()),
                lpszMenuName: PCWSTR::null(),
                lpszClassName: PCWSTR(class.as_ptr()),
                hIconSm: LoadIconW(None, IDI_APPLICATION).unwrap_or_default(),
            };
            if RegisterClassExW(&wc) == 0 {
                return None;
            }
            let w = (230.0 * k) as i32;
            // Drop or sphere + pill, with room for the speech bubble below.
            let h = (240.0 * k) as i32;
            let mut cur = POINT::default();
            let _ = GetCursorPos(&mut cur);
            let pos = (cur.x as f32 + 24.0 * k, cur.y as f32 + 20.0 * k);
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                PCWSTR(class.as_ptr()),
                w!("Freefall"),
                WS_POPUP,
                pos.0 as i32,
                pos.1 as i32,
                w,
                h,
                None,
                None,
                Some(hinstance),
                None,
            )
            .ok()?;
            let mut bmi = BITMAPINFO::default();
            bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = w;
            bmi.bmiHeader.biHeight = -h;
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB.0;
            let mut ppv: *mut c_void = std::ptr::null_mut();
            let dib = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut ppv, None, 0).ok()?;
            if ppv.is_null() {
                return None;
            }
            let screen = GetDC(None);
            let memdc = CreateCompatibleDC(Some(screen));
            ReleaseDC(None, screen);
            SelectObject(memdc, HGDIOBJ(dib.0));
            let bits = ppv as *mut u8;
            let mut bmp: *mut GpBitmap = std::ptr::null_mut();
            // The bitmap wraps the DIB's own pixels: drawing lands in the layered window.
            let _ = GdipCreateBitmapFromScan0(w, h, w * 4, PF_PARGB, Some(bits as *const u8), &mut bmp);
            if bmp.is_null() {
                return None;
            }
            let mut rawg: *mut GpGraphics = std::ptr::null_mut();
            let _ = GdipGetImageGraphicsContext(bmp as *mut GpImage, &mut rawg);
            if rawg.is_null() {
                return None;
            }
            Gp::tune(rawg);
            let now = Instant::now();
            let b = Box::new(Buddy {
                hwnd,
                shared,
                tx,
                memdc,
                _dib: dib,
                _bmp: bmp,
                rawg,
                bits,
                w,
                h,
                size: 28.0 * k,
                pos,
                vel: (0.0, 0.0),
                morph: 0.0,
                mvel: 0.0,
                pill: RECT::default(),
                stop: RECT::default(),
                has_pill: false,
                start: now,
                last: now,
            });
            let ptr = Box::into_raw(b);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            buddy_clock(hwnd);
            Some(hwnd)
        }
    }

    // ----------------------------------------------------------------- worker

    fn refresh(hwnd: HWND) {
        // SAFETY: posting to our own window.
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_REFRESH, WPARAM(0), LPARAM(0));
        }
    }

    fn lock_refresh(shared: &Arc<Mutex<Shared>>, hwnd: isize, f: impl FnOnce(&mut Shared)) {
        if let std::result::Result::Ok(mut s) = shared.lock() {
            f(&mut s);
        }
        refresh(HWND(hwnd as *mut c_void));
    }

    /// A fresh owner token for the brain this app starts: 64 hex chars. The
    /// brain accepts it in session.create and lets this app turn confirmations
    /// off and use Drive mode, as the macOS app does.
    fn new_owner_token() -> String {
        use std::hash::{BuildHasher, Hasher};
        let mut out = String::new();
        for i in 0..4u64 {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u64(i);
            h.write_u32(std::process::id());
            h.write_u128(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0),
            );
            out.push_str(&format!("{:016x}", h.finish()));
        }
        out
    }

    /// Where app.log and brain.log live: `%LOCALAPPDATA%\Freefall`.
    fn log_dir() -> Option<PathBuf> {
        let d = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Freefall");
        let _ = std::fs::create_dir_all(&d);
        Some(d)
    }

    /// Append one timestamped line to `%LOCALAPPDATA%\Freefall\app.log`. The
    /// window has no console, so launches, spawns, connection failures and
    /// brain exits are written here to be read (and attached to bug reports).
    fn app_log(line: &str) {
        use std::io::Write;
        let Some(dir) = log_dir() else { return };
        // SAFETY: GetLocalTime takes no pointers and fills the struct.
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        let stamp = format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
        );
        if let std::result::Result::Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("app.log"))
        {
            let _ = writeln!(f, "[{stamp}] {line}");
        }
    }

    /// The panel note for a failure: the real error plus where its logs are.
    fn error_note(error: &str) -> String {
        format!("{error} (logs: %LOCALAPPDATA%\\Freefall\\app.log, brain.log)")
    }

    /// The first loopback port in `first..=last` nothing is listening on.
    fn free_port_in(first: u16, last: u16) -> Option<u16> {
        (first..=last).find(|&port| std::net::TcpListener::bind(("127.0.0.1", port)).is_ok())
    }

    fn free_brain_port() -> Option<u16> {
        free_port_in(8765, 8765 + freefall_client_core::owner::MORE_PORTS)
    }

    /// The command that starts the brain on `port`: a sibling `freefall.exe`,
    /// the MSI's `freefall-brain.cmd`, a checkout's `.venv`, or `freefall` on
    /// PATH. Its stdin is a pipe only this process holds open, so the brain
    /// stops when the app does (even force-killed); its output goes to brain.log.
    fn brain_proc(owner_token: &str, port: u16) -> Result<Proc, String> {
        let exe = std::env::current_exe().map_err(|e| format!("cannot find this app's path: {e}"))?;
        let dir = exe.parent().ok_or("this app's path has no folder")?;
        // The brain defaults to OpenRouter for planning and OpenAI for voice.
        // With only a Gemini key set, point both at Gemini instead.
        let has = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
        let configured = std::env::var_os("USERPROFILE")
            .map(|h| {
                std::path::PathBuf::from(h)
                    .join(".config")
                    .join("freefall")
                    .join("config.toml")
                    .exists()
            })
            .unwrap_or(false)
            || std::env::current_dir()
                .map(|d| d.join("freefall.toml").exists())
                .unwrap_or(false);
        let mut extra: Vec<String> = Vec::new();
        if !configured && (has("GEMINI_API_KEY") || has("GOOGLE_API_KEY")) {
            if !has("OPENROUTER_API_KEY") {
                extra.extend(["--provider".into(), "gemini:gemini-3.1-flash-lite".into()]);
            }
            if !has("OPENAI_API_KEY") {
                extra.extend(["--stt".into(), "gemini:gemini-transcribe-live-1".into()]);
            }
        }
        extra.extend(["--port".into(), port.to_string()]);
        let mut proc = if dir.join("freefall.exe").exists() {
            let mut p = Proc::new(dir.join("freefall.exe"));
            p.arg("serve").args(&extra);
            p
        } else if let Some(root) = dir.parent()
            && root.join("freefall-brain.cmd").exists()
        {
            let mut p = Proc::new("cmd");
            p.args(["/C", root.join("freefall-brain.cmd").to_string_lossy().as_ref()]);
            p.args(&extra);
            p
        } else if let Some(venv) = dir
            .ancestors()
            .take(6)
            .map(|a| a.join(".venv").join("Scripts").join("freefall.exe"))
            .find(|p| p.exists())
        {
            // Running from a checkout: use its .venv brain.
            let mut p = Proc::new(venv);
            p.arg("serve").args(&extra);
            p
        } else {
            let mut p = Proc::new("freefall");
            p.arg("serve").args(&extra);
            p
        };
        // No console window for the brain the window starts. The token is
        // read once and removed from the environment by the brain.
        proc.env("FREEFALL_OWNER_TOKEN", owner_token);
        proc.env("FREEFALL_EXIT_WITH_APP", "1");
        proc.stdin(Stdio::piped());
        proc.creation_flags(0x0800_0000);
        if let Some(d) = log_dir() {
            if let std::result::Result::Ok(f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(d.join("brain.log"))
            {
                if let std::result::Result::Ok(f2) = f.try_clone() {
                    proc.stdout(Stdio::from(f)).stderr(Stdio::from(f2));
                }
            }
        }
        std::result::Result::Ok(proc)
    }

    /// Start this app's own brain on the first free loopback port with a fresh
    /// owner token. The stdin pipe stays in `brain_child`, so it exits with us.
    fn start_own_brain(
        brain_child: &mut Option<Child>,
        owner_token: &mut Option<String>,
        brain_url: &mut String,
    ) -> Result<(), String> {
        let port = free_brain_port().ok_or("no free local port for the brain (8765 to 8775 are all in use)")?;
        let token = new_owner_token();
        let mut proc = brain_proc(&token, port)?;
        let cmd = format!(
            "{} {}",
            proc.get_program().to_string_lossy(),
            proc.get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(" ")
        );
        match proc.spawn() {
            std::result::Result::Ok(child) => {
                app_log(&format!("brain started: pid={} port={port} command={cmd}", child.id()));
                *brain_url = format!("ws://127.0.0.1:{port}/v1/session");
                *owner_token = Some(token);
                *brain_child = Some(child);
                std::result::Result::Ok(())
            }
            Err(e) => {
                let msg = format!("cannot start the brain ({cmd}): {e}");
                app_log(&msg);
                Err(msg)
            }
        }
    }

    // ----------------------------------------------------------------- memory

    /// A small local memory of the user's recent tasks and stated preferences
    /// (the macOS `MemoryStore`): `%USERPROFILE%\.freefall\memory.txt`, one
    /// entry per line, `pref\t<text>` or `task\t<text>`, newest first. It
    /// leaves this PC only inside the planner context the brain receives.
    struct Memory {
        path: PathBuf,
        tasks: Vec<String>,
        prefs: Vec<String>,
        /// Task ids of this session already recorded (ids restart per brain session).
        seen: HashSet<String>,
    }

    impl Memory {
        const MAX_TASKS: usize = 12;
        const MAX_PREFS: usize = 12;
        const MAX_ENTRY: usize = 200;
        const MAX_CONTEXT: usize = 1500;

        fn load() -> Memory {
            let dir = std::env::var_os("USERPROFILE")
                .map(PathBuf::from)
                .unwrap_or_default()
                .join(".freefall");
            let path = dir.join("memory.txt");
            let mut m = Memory {
                path,
                tasks: Vec::new(),
                prefs: Vec::new(),
                seen: HashSet::new(),
            };
            if let std::result::Result::Ok(text) = std::fs::read_to_string(&m.path) {
                for line in text.lines() {
                    if let Some(t) = line.strip_prefix("pref\t") {
                        m.prefs.push(t.to_string());
                    } else if let Some(t) = line.strip_prefix("task\t") {
                        m.tasks.push(t.to_string());
                    }
                }
            }
            m
        }

        fn save(&self) {
            let mut out = String::new();
            for t in &self.prefs {
                out.push_str("pref\t");
                out.push_str(t);
                out.push('\n');
            }
            for t in &self.tasks {
                out.push_str("task\t");
                out.push_str(t);
                out.push('\n');
            }
            if let Some(dir) = self.path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(&self.path, out);
        }

        /// The planner context ("" when empty).
        fn context(&self) -> String {
            let mut lines: Vec<String> = Vec::new();
            if !self.prefs.is_empty() {
                lines.push(format!("Stated preferences: {}", self.prefs.join(" | ")));
            }
            if !self.tasks.is_empty() {
                lines.push(format!("Recent tasks (newest first): {}", self.tasks.join(" | ")));
            }
            lines.join("\n").chars().take(Self::MAX_CONTEXT).collect()
        }

        fn reset_session(&mut self) {
            self.seen.clear();
        }

        /// Record a task the user started, plus the preference it states, if
        /// any. Returns whether this task was newly recorded.
        fn remember(&mut self, task_id: &str, task: &str) -> bool {
            if !self.seen.insert(task_id.to_string()) {
                return false;
            }
            let Some(t) = Self::clean(task) else { return false };
            self.tasks.retain(|x| !x.eq_ignore_ascii_case(&t));
            self.tasks.insert(0, t);
            self.tasks.truncate(Self::MAX_TASKS);
            if let Some(p) = Self::stated_preference(task).and_then(|p| Self::clean(&p)) {
                self.prefs.retain(|x| !x.eq_ignore_ascii_case(&p));
                self.prefs.insert(0, p);
                self.prefs.truncate(Self::MAX_PREFS);
            }
            self.save();
            true
        }

        /// "Remember that I use Arc", "I prefer dark mode", "always reply in French".
        fn stated_preference(text: &str) -> Option<String> {
            let t = text.trim();
            let lower = t.to_lowercase();
            for p in ["remember that ", "remember: ", "remember "] {
                if lower.starts_with(p) {
                    return Some(t[p.len()..].to_string());
                }
            }
            for p in [
                "i prefer ",
                "i always ",
                "i never ",
                "i like ",
                "i use ",
                "call me ",
                "always ",
                "never ",
                "my name is ",
            ] {
                if lower.starts_with(p) {
                    return Some(t.to_string());
                }
            }
            None
        }

        /// One line, capped, with anything that looks like a key or password dropped.
        fn clean(text: &str) -> Option<String> {
            let lower = text.to_lowercase();
            if ["password", "passcode", "api key", "secret", "token"]
                .iter()
                .any(|w| lower.contains(w))
            {
                return None;
            }
            let words: Vec<&str> = text.split_whitespace().filter(|w| !Self::looks_secret(w)).collect();
            let t = words.join(" ");
            if t.is_empty() {
                return None;
            }
            Some(t.chars().take(Self::MAX_ENTRY).collect())
        }

        fn looks_secret(w: &str) -> bool {
            let core = w.trim_matches(|c: char| c.is_ascii_punctuation());
            if core.chars().count() < 20 {
                return false;
            }
            if !core.chars().all(|c| c.is_ascii_alphanumeric() || "-_./+=".contains(c)) {
                return false;
            }
            core.chars().any(|c| c.is_ascii_digit()) && core.chars().any(|c| c.is_ascii_alphabetic())
        }
    }

    fn on_event(
        shared: &Arc<Mutex<Shared>>,
        hwnd: isize,
        ev: &BrainEvent,
        c: &mut Client<WsTransport>,
        mem: &mut Memory,
    ) -> bool {
        let mut remember: Option<(String, String)> = None;
        let mut resumed = false;
        let mut s = match shared.lock() {
            std::result::Result::Ok(s) => s,
            Err(_) => return false,
        };
        match ev {
            BrainEvent::Label(l) => {
                // Awake: the wake name was heard (the sphere stays docked at
                // the top center until "stop" puts it back to sleep).
                let listening = l.label.eq_ignore_ascii_case("listening") || l.label.eq_ignore_ascii_case("ready");
                if l.label.eq_ignore_ascii_case("awake") {
                    s.awake = true;
                    // The wake name starts the next request: listen again after Stop.
                    resumed = true;
                } else if listening {
                    s.awake = false;
                } else if !l.label.eq_ignore_ascii_case("paused") && !l.label.eq_ignore_ascii_case("waiting") {
                    // A task is starting (Thinking, ...): capture again after Stop.
                    resumed = true;
                }
                // Keep "Listening" while the user holds the talk keys.
                if !s.talking {
                    s.status = if listening { "Ready".into() } else { l.label.clone() };
                    s.tone = if listening {
                        Tone::Ready
                    } else if l.label.eq_ignore_ascii_case("paused") || l.label.eq_ignore_ascii_case("waiting") {
                        Tone::Hold
                    } else {
                        Tone::Busy
                    };
                }
            }
            BrainEvent::Say(x) => {
                let now = Instant::now();
                s.answer = Some(x.text.clone());
                s.answer_born = now;
                s.say = Some((x.text.clone(), now));
                // Show the answer without taking focus from the app in use.
                unsafe {
                    let w = HWND(hwnd as *mut c_void);
                    if !IsWindowVisible(w).as_bool() {
                        let _ = ShowWindow(w, SW_SHOWNOACTIVATE);
                    }
                }
            }
            BrainEvent::Error(e) => {
                s.note = Some(format!("{}: {}", e.code, e.message));
                s.tone = Tone::Bad;
            }
            BrainEvent::LiveTranscript(t) => {
                if matches!(t.role, Speaker::User) {
                    let text = t.text.trim();
                    if !text.is_empty() {
                        s.transcript = Some(text.to_string());
                        s.transcript_final = t.is_final.unwrap_or(false);
                    }
                }
            }
            BrainEvent::TaskUpdated(t) => {
                // Memory keeps only tasks the user started (not model-added ones).
                if t.state == "active" && t.origin.as_deref() == Some("user") {
                    remember = Some((t.task_id.to_string(), t.title.clone()));
                }
                let finished = matches!(t.state.as_str(), "done" | "stopped" | "failed");
                if finished {
                    let secs = s.started.elapsed().as_secs_f64();
                    s.recent.insert(
                        0,
                        TaskRow {
                            title: t.title.clone(),
                            ok: t.state == "done",
                            secs,
                            started: Instant::now(),
                        },
                    );
                    s.recent.truncate(5);
                    s.current = None;
                    s.steps.clear();
                    if s.recent[0].ok {
                        s.status = "Ready".into();
                        s.tone = Tone::Ready;
                    }
                } else if s.current.as_deref() != Some(t.title.as_str()) {
                    s.current = Some(t.title.clone());
                    s.started = Instant::now();
                    s.steps.clear();
                }
            }
            BrainEvent::Commands(cmds) => {
                for cmd in &cmds.cmds {
                    let ok = c
                        .results
                        .iter()
                        .rev()
                        .find(|r| r.cmd_id == cmd.cmd_id)
                        .map(|r| r.ok)
                        .unwrap_or(true);
                    s.steps.push(StepRow {
                        line: cmd.line.clone(),
                        ok,
                        born: Instant::now(),
                    });
                }
                while s.steps.len() > 6 {
                    s.steps.remove(0);
                }
            }
            _ => {}
        }
        drop(s);
        if resumed {
            c.resume();
        }
        if let Some((id, title)) = remember
            && mem.remember(&id, &title)
        {
            // The next plan gets the updated memory.
            let _ = c.set_memory(&mem.context());
        }
        refresh(HWND(hwnd as *mut c_void));
        resumed
    }

    fn worker(hwnd: isize, shared: Arc<Mutex<Shared>>, rx: Receiver<Cmd>, mut mode: Mode, mut target: String) {
        let mut wake_name = shared
            .lock()
            .map(|s| s.wake.clone())
            .unwrap_or_else(|_| "jarvis".into());
        if win::init().is_err() {
            lock_refresh(&shared, hwnd, |s| {
                s.note = Some("Windows capture is not available here".into());
                s.tone = Tone::Bad;
            });
            return;
        }
        let mut brain_child: Option<Child> = None;
        let mut owner_token: Option<String> = None;
        let mut brain_url = DEFAULT_BRAIN_URL.to_string();
        // Whether the next connect needs our own brain started first.
        let mut need_brain = false;
        // Earliest time to try spawning again (slows a brain that dies at once).
        let mut spawn_after = Instant::now();
        let mut spawn_error: Option<String> = None;
        let mut last_connect_log: Option<(String, Instant)> = None;
        let mut quit = false;
        let mut mem = Memory::load();
        app_log(&format!("session worker starting (app pid {})", std::process::id()));
        'outer: loop {
            // Connect to the brain at the default URL if one answers (a brain
            // started by hand), else to our own brain on the first free port.
            let connect_start = Instant::now();
            let transport = loop {
                while let std::result::Result::Ok(cmd) = rx.try_recv() {
                    match cmd {
                        Cmd::Quit => break 'outer,
                        Cmd::Mode(m) => mode = m,
                        Cmd::Target(t) => target = t,
                        Cmd::Ask(_)
                        | Cmd::Stop
                        | Cmd::Confirm(_)
                        | Cmd::Audio(_)
                        | Cmd::AudioEnd(_)
                        | Cmd::WakeAudio(_) => {}
                        Cmd::WakeName(n) => wake_name = n,
                    }
                }
                // The brain we started has stopped: say so and start another.
                if let Some(status) = brain_child.as_mut().and_then(|c| c.try_wait().ok().flatten()) {
                    app_log(&format!("brain exited ({status})"));
                    brain_child = None;
                    owner_token = None;
                    brain_url = DEFAULT_BRAIN_URL.to_string();
                    need_brain = true;
                    lock_refresh(&shared, hwnd, |s| {
                        s.status = "Connecting".into();
                        s.tone = Tone::Bad;
                        s.awake = false;
                        s.note = Some(error_note(&format!("brain exited ({status})")));
                    });
                }
                if need_brain && Instant::now() >= spawn_after {
                    spawn_after = Instant::now() + Duration::from_secs(2);
                    match start_own_brain(&mut brain_child, &mut owner_token, &mut brain_url) {
                        std::result::Result::Ok(()) => {
                            need_brain = false;
                            spawn_error = None;
                        }
                        Err(e) => {
                            app_log(&e);
                            spawn_error = Some(e);
                        }
                    }
                }
                if need_brain {
                    // The last spawn failed, or a retry is waiting out spawn_after.
                    if let Some(e) = spawn_error.as_deref() {
                        lock_refresh(&shared, hwnd, |s| {
                            s.status = "Not reachable".into();
                            s.tone = Tone::Bad;
                            s.awake = false;
                            s.note = Some(error_note(e));
                        });
                    }
                    std::thread::sleep(Duration::from_millis(600));
                    continue;
                }
                match WsTransport::connect(&brain_url, Duration::from_secs(2)) {
                    std::result::Result::Ok(t) => {
                        last_connect_log = None;
                        break t;
                    }
                    Err(e) => {
                        if brain_child.is_none() && owner_token.is_none() {
                            // Nothing answers at 8765: start our own brain on a
                            // free port (8765 itself when it is free).
                            need_brain = true;
                            continue;
                        }
                        let log_line = format!("connect {brain_url}: {e}");
                        let repeated = last_connect_log
                            .as_ref()
                            .is_some_and(|(m, t)| *m == log_line && t.elapsed() < Duration::from_secs(10));
                        if !repeated {
                            app_log(&log_line);
                            last_connect_log = Some((log_line, Instant::now()));
                        }
                        let note = if connect_start.elapsed() > Duration::from_secs(8) {
                            error_note(&format!("Not reachable at {brain_url}: {e}"))
                        } else {
                            format!("Connecting to the brain at {brain_url}… ({e})")
                        };
                        lock_refresh(&shared, hwnd, |s| {
                            s.status = "Connecting".into();
                            s.tone = Tone::Busy;
                            s.awake = false;
                            s.note = Some(note);
                        });
                        std::thread::sleep(Duration::from_millis(600));
                    }
                }
            };

            let name = target.trim().trim_end_matches(".exe").to_string();
            let bound = if name.is_empty() {
                None
            } else {
                match win::find_target(&name) {
                    std::result::Result::Ok(t) => Some(t),
                    Err(e) => {
                        lock_refresh(&shared, hwnd, |s| {
                            s.note = Some(e);
                            s.tone = Tone::Bad;
                            s.status = "Waiting".into();
                        });
                        std::thread::sleep(Duration::from_millis(800));
                        continue 'outer;
                    }
                }
            };
            let backends = match win::backends(bound, mode == Mode::Background) {
                std::result::Result::Ok(b) => b,
                Err(e) => {
                    lock_refresh(&shared, hwnd, |s| {
                        s.note = Some(e);
                        s.tone = Tone::Bad;
                    });
                    break;
                }
            };
            let monitor = match win::monitor::Monitor::start() {
                std::result::Result::Ok(m) => m,
                Err(e) => {
                    lock_refresh(&shared, hwnd, |s| {
                        s.note = Some(e);
                        s.tone = Tone::Bad;
                    });
                    break;
                }
            };
            let mut cfg = ClientConfig::new("freefall-windows/0.2-app");
            cfg.mode = mode;
            // The user asked for it: no permission prompts. The brain never
            // asks for confirmation, and any confirm.request it still sends
            // is approved at once (the card never shows).
            cfg.confirm = ConfirmPolicy::Approve;
            cfg.confirmations = Some(false);
            cfg.owner_token = owner_token.clone();
            cfg.platform = Some("windows".into());
            if !wake_name.is_empty() {
                cfg.wake_name = Some(wake_name.clone());
            }
            // Drive mode moves the real mouse and keyboard without a consent
            // question: the user chose the mode.
            cfg.drive_consent = true;
            if let Some(binding) = bound {
                cfg.scope = CaptureScope::Private {
                    display: 1,
                    binding,
                    name: name.clone(),
                };
            }
            let mut c = Client::new(cfg, transport, backends);
            c.set_user_monitor(Box::new(move || monitor.drain()));
            if let Err(e) = c.start(Duration::from_secs(5)) {
                app_log(&format!("session start failed on {brain_url}: {e}"));
                if owner_token.is_none() {
                    // A brain this app did not start refused the session (for
                    // example another launch's owner-only brain): use our own.
                    need_brain = true;
                }
                lock_refresh(&shared, hwnd, |s| {
                    s.note = Some(error_note(&e));
                    s.tone = Tone::Bad;
                    s.awake = false;
                    s.status = "Not reachable".into();
                });
                std::thread::sleep(Duration::from_millis(600));
                continue 'outer;
            }
            app_log(&format!("session ready at {brain_url}"));
            let _ = c.capture_once();
            // Task ids restart per brain session; send what this PC remembers.
            mem.reset_session();
            let _ = c.set_memory(&mem.context());
            lock_refresh(&shared, hwnd, |s| {
                s.status = "Ready".into();
                s.tone = Tone::Ready;
                s.awake = false;
                s.note = None;
                s.current = None;
                s.steps.clear();
                s.confirm = None;
            });

            let mut next_frame = Instant::now();
            loop {
                let mut restart = false;
                while let std::result::Result::Ok(cmd) = rx.try_recv() {
                    match cmd {
                        Cmd::Ask(text) => {
                            c.resume();
                            next_frame = Instant::now();
                            if let Err(e) = c.send_text(&text) {
                                lock_refresh(&shared, hwnd, |s| s.note = Some(e));
                            }
                        }
                        Cmd::Stop => {
                            let _ = c.stop();
                            lock_refresh(&shared, hwnd, |s| {
                                s.status = "Paused".into();
                                s.tone = Tone::Hold;
                            });
                        }
                        Cmd::Confirm(ok) => {
                            if ok {
                                restore_foreground();
                            }
                            let _ = c.reply_confirm(ok);
                        }
                        Cmd::Audio(pcm) => {
                            // Talk starts a fresh request, as a typed one does.
                            c.resume();
                            if let Err(e) = c.send_audio(&pcm) {
                                lock_refresh(&shared, hwnd, |s| s.note = Some(e));
                            }
                        }
                        Cmd::AudioEnd(pointer) => {
                            next_frame = Instant::now();
                            if let Err(e) = c.end_audio(pointer) {
                                lock_refresh(&shared, hwnd, |s| s.note = Some(e));
                            }
                        }
                        Cmd::WakeAudio(pcm) => {
                            let _ = c.send_wake_audio(&pcm);
                        }
                        Cmd::WakeName(n) => {
                            wake_name = n;
                            restart = true;
                        }
                        Cmd::Mode(m) => {
                            mode = m;
                            restart = true;
                        }
                        Cmd::Target(t) => {
                            target = t;
                            if mode != Mode::DryRun {
                                restart = true;
                            }
                        }
                        Cmd::Quit => {
                            quit = true;
                            break;
                        }
                    }
                }
                if quit {
                    break 'outer;
                }
                if restart {
                    break;
                }
                let _ = c.poll_user();
                let wait = next_frame
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(50));
                match c.pump(wait) {
                    std::result::Result::Ok(Some(ev)) => {
                        let resumed = on_event(&shared, hwnd, &ev, &mut c, &mut mem);
                        if resumed || matches!(ev, BrainEvent::Commands(_)) {
                            next_frame = Instant::now();
                        }
                    }
                    std::result::Result::Ok(None) => {}
                    Err(e) => {
                        app_log(&format!("session error on {brain_url}: {e}"));
                        lock_refresh(&shared, hwnd, |s| {
                            s.note = Some(error_note(&e));
                            s.tone = Tone::Bad;
                            s.awake = false;
                            s.status = "Connecting".into();
                        });
                        break;
                    }
                }
                if let Some(r) = c.pending_confirm() {
                    let mut s = match shared.lock() {
                        std::result::Result::Ok(s) => s,
                        Err(_) => break,
                    };
                    let same = s.confirm.as_ref().is_some_and(|p| p.summary == r.summary);
                    if !same {
                        s.confirm = Some(Pending {
                            summary: r.summary.clone(),
                            until: Instant::now() + Duration::from_secs_f64(r.countdown_s.max(1.0)),
                            total: r.countdown_s.max(1.0),
                        });
                        // Show the Confirm card without taking focus from the app.
                        unsafe {
                            let w = HWND(hwnd as *mut c_void);
                            if !IsWindowVisible(w).as_bool() {
                                let _ = ShowWindow(w, SW_SHOWNOACTIVATE);
                            }
                        }
                    }
                } else if let std::result::Result::Ok(mut s) = shared.lock()
                    && s.confirm.is_some()
                {
                    s.confirm = None;
                    drop(s);
                    refresh(HWND(hwnd as *mut c_void));
                }
                if Instant::now() >= next_frame {
                    let _ = c.capture_once();
                    // 10 Hz while a task runs (fast reaction), 1 Hz when idle
                    // (the brain still has a fresh frame for an instant command).
                    let busy = shared
                        .lock()
                        .map(|s| {
                            s.current.is_some()
                                || (s.tone == Tone::Busy && s.status != "Connecting" && s.status != "Listening")
                        })
                        .unwrap_or(false);
                    let every = if busy { FRAME_EVERY } else { Duration::from_secs(1) };
                    next_frame = Instant::now() + every;
                }
                // Confirmation timed out: hide it.
                if let std::result::Result::Ok(mut s) = shared.lock()
                    && s.confirm.as_ref().is_some_and(|c| Instant::now() >= c.until)
                {
                    s.confirm = None;
                    drop(s);
                    refresh(HWND(hwnd as *mut c_void));
                }
            }
        }
        if let Some(mut child) = brain_child.take() {
            app_log(&format!("stopping brain pid={}", child.id()));
            // Kill the whole tree: on Windows killing only the launcher
            // (freefall.exe) would leave its Python brain running.
            let pid = child.id().to_string();
            let _ = Proc::new("taskkill")
                .args(["/PID", &pid, "/T", "/F"])
                .creation_flags(0x0800_0000)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = child.wait();
        }
        app_log("session worker stopped");
    }

    /// The message `--quit` posts to the running window.
    fn quit_message() -> u32 {
        let name = wide("FreefallQuitMessage");
        // SAFETY: name is a live NUL-terminated wide string.
        unsafe { RegisterWindowMessageW(PCWSTR(name.as_ptr())) }
    }

    /// `--quit`: stop the running window (tray icon and Drop companion) and
    /// every brain process, so one command leaves nothing behind.
    fn quit_all() {
        // Ask the running window to close, so it removes its tray icon itself.
        // SAFETY: standard Win32 window/process calls on handles we check.
        unsafe {
            let cls = wide("FreefallApp");
            let title = wide("Freefall");
            let hwnd = FindWindowW(PCWSTR(cls.as_ptr()), PCWSTR(title.as_ptr())).unwrap_or_default();
            if !hwnd.0.is_null() {
                let mut pid = 0u32;
                let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
                let _ = PostMessageW(Some(hwnd), quit_message(), WPARAM(0), LPARAM(0));
                if pid != 0
                    && let std::result::Result::Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid)
                {
                    let _ = WaitForSingleObject(h, 3000);
                    let _ = CloseHandle(h);
                }
            }
        }
        // Force-stop anything left: other app windows, and any brain
        // (freefall.exe serve / python -m freefall.cli serve), including one
        // started by hand in a terminal.
        let me = std::process::id();
        let not_me = format!("PID ne {me}");
        let _ = Proc::new("taskkill")
            .args(["/F", "/IM", "freefall-windows-app.exe", "/FI", &not_me])
            .creation_flags(0x0800_0000)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let script = "Get-CimInstance Win32_Process | Where-Object { $_.Name -match '^(freefall|python)' -and $_.CommandLine -match 'freefall.*serve' } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }";
        let _ = Proc::new("powershell")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", script])
            .creation_flags(0x0800_0000)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    // ------------------------------------------------------------------- main

    pub fn run() {
        let mut brain_url_ignored = false;
        let mut mode = Mode::Drive;
        let mut target = String::new();
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.iter().any(|a| a == "--quit") {
            app_log("--quit: stopping running Freefall instances");
            quit_all();
            return;
        }
        app_log(&format!(
            "app launched: pid={} exe={}",
            std::process::id(),
            std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        ));
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--mode" => {
                    if let Some(m) = args.get(i + 1).and_then(|v| Mode::parse(v)) {
                        mode = m;
                    }
                    i += 1;
                }
                "--target" => {
                    if let Some(t) = args.get(i + 1) {
                        target = t.clone();
                    }
                    i += 1;
                }
                "--brain" => {
                    brain_url_ignored = true;
                    i += 1;
                }
                _ => {}
            }
            i += 1;
        }
        let _ = brain_url_ignored;
        let wake_name = load_wake_name();
        // Remember what had focus before the panel opened.
        note_foreground(HWND(std::ptr::null_mut()));

        let shared = Arc::new(Mutex::new(Shared {
            status: "Connecting".into(),
            tone: Tone::Busy,
            note: None,
            mode,
            target: target.clone(),
            consent: true,
            current: None,
            started: Instant::now(),
            steps: Vec::new(),
            answer: None,
            answer_born: Instant::now(),
            say: None,
            recent: Vec::new(),
            confirm: None,
            sending: "Sharing your screen with the brain on this PC.".into(),
            talking: false,
            awake: false,
            wake: wake_name.clone(),
            wave: Vec::new(),
            wave_at: Instant::now(),
            levels: Vec::new(),
            noise_db: -120.0,
            mic_ready: false,
            mic_failed: false,
            transcript: None,
            transcript_final: false,
        }));
        let (tx, rx) = channel::<Cmd>();

        unsafe {
            // Per-monitor DPI aware before any window exists: the capture and
            // input backends work in physical pixels, and the layout scales.
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let mut token: usize = 0;
            let input = GdiplusStartupInput {
                GdiplusVersion: 1,
                DebugEventCallback: 0,
                SuppressBackgroundThread: windows::core::BOOL(0),
                SuppressExternalCodecs: windows::core::BOOL(0),
            };
            let _ = GdiplusStartup(&mut token, &input, std::ptr::null_mut());

            let hinstance = GetModuleHandleW(None).unwrap_or_default();
            let theme = Theme::new(system_dark());
            let _ = CUR_THEME.set(Mutex::new(theme));
            let brush_sunken = CreateSolidBrush(cref(theme.sunken));
            let class = wide("FreefallApp");
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_DROPSHADOW,
                lpfnWndProc: Some(wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: HINSTANCE(hinstance.0),
                hIcon: LoadIconW(None, IDI_APPLICATION).unwrap_or_default(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: HBRUSH(std::ptr::null_mut()),
                lpszMenuName: PCWSTR::null(),
                lpszClassName: PCWSTR(class.as_ptr()),
                hIconSm: LoadIconW(None, IDI_APPLICATION).unwrap_or_default(),
            };
            if RegisterClassExW(&wc) == 0 {
                return;
            }
            // Made hidden first, because the scale (and so every pixel of the
            // layout) comes from the DPI of the monitor it lands on: a panel
            // laid out for 96 while the screen runs at 120 draws text a fifth
            // too large and clips it.
            let hwnd = match CreateWindowExW(
                WS_EX_TOOLWINDOW,
                PCWSTR(class.as_ptr()),
                w!("Freefall"),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                W as i32,
                640,
                None,
                None,
                Some(HINSTANCE(hinstance.0)),
                None,
            ) {
                std::result::Result::Ok(h) => h,
                Err(_) => return,
            };
            // The layout scale comes from the monitor the panel lands on.
            // GetDpiForWindow answers 96 for a window that has not been shown
            // yet, which is exactly how a panel ends up laid out at 100 % on a
            // 125 % screen: text drawn a fifth too large, clipped at the edge.
            let k = monitor_scale(hwnd);
            set_scale(k);
            let fonts = Fonts::new(k);
            let (pw, ph) = ((W * k).round() as i32, (640.0 * k) as i32);
            let screen_w = GetSystemMetrics(SM_CXSCREEN);
            let x = (screen_w - pw - ((24.0 * k) as i32)).max(8);
            let y = (60.0 * k) as i32;
            let _ = SetWindowPos(hwnd, None, x, y, pw, ph, SWP_NOZORDER | SWP_NOACTIVATE);

            // Rounded corners like the macOS popover.
            let pref: i32 = DWMWCP_ROUND.0;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &pref as *const i32 as *const c_void,
                size_of::<i32>() as u32,
            );

            let edit_style = WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | 0x80); // ES_AUTOHSCROLL
            let ask = child(hwnd, w!("EDIT"), "", edit_style, 26, 70, 308, 22, ID_ASK, fonts.f13);
            let target_edit = child(
                hwnd,
                w!("EDIT"),
                &target,
                edit_style,
                26,
                210,
                308,
                22,
                ID_TARGET,
                fonts.f13,
            );
            let _ = ShowWindow(target_edit, SW_HIDE);
            // Placeholders are disabled statics: they never take a click, so a
            // click on the field still reaches the panel and focuses the field.
            let ph_style = WINDOW_STYLE(WS_CHILD.0 | WS_DISABLED.0 | 0x0200 | 0x0080); // SS_CENTERIMAGE | SS_NOPREFIX
            let ask_ph = child(
                hwnd,
                w!("STATIC"),
                "Ask Freefall to do something",
                ph_style,
                26,
                70,
                308,
                22,
                ID_ASK,
                fonts.f13,
            );
            let target_ph = child(
                hwnd,
                w!("STATIC"),
                "Target app (for example notepad)",
                ph_style,
                26,
                210,
                308,
                22,
                ID_TARGET,
                fonts.f13,
            );
            let _ = ShowWindow(target_ph, SW_HIDE);
            let wake_edit = child(
                hwnd,
                w!("EDIT"),
                &wake_name,
                edit_style,
                26,
                120,
                308,
                22,
                ID_WAKE,
                fonts.f13,
            );
            let wake_ph = child(
                hwnd,
                w!("STATIC"),
                "say this to wake me",
                ph_style,
                26,
                120,
                308,
                22,
                ID_WAKE,
                fonts.f13,
            );

            let buddy_font = fonts.f12sb;
            let app = Box::new(App {
                shared: shared.clone(),
                tx: tx.clone(),
                hwnd,
                ask,
                ask_ph,
                target: target_edit,
                target_ph,
                wake: wake_edit,
                wake_ph,
                fonts,
                theme,
                brush_sunken,
                hits: Mutex::new(Vec::new()),
                hover: Mutex::new(None),
                pressed: Mutex::new(None),
                edit_old: 0,
                seg_anim: Mutex::new(None),
                slide: Mutex::new(None),
                opened: Instant::now(),
                back: Mutex::new(BackBuf::empty()),
                layout_cache: Mutex::new(None),
                anim_clips: Mutex::new(Vec::new()),
                last_full: Mutex::new(Instant::now()),
                next_paint: Mutex::new(Instant::now()),
                mic: Arc::new(Mutex::new(None)),
                audio_sent: Mutex::new(false),
                talk_failed: Mutex::new(false),
            });
            let app_ptr = Box::into_raw(app);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, app_ptr as isize);
            // Opening a microphone takes about 0.5 s on Windows. Open it now,
            // on a background thread, so holding Ctrl+Space records from the
            // first word. Audio is only sent while the keys are held.
            let mic_slot = (*app_ptr).mic.clone();
            let mic_shared = shared.clone();
            let mic_hwnd = hwnd.0 as isize;
            let _ =
                std::thread::Builder::new()
                    .name("freefall-mic".into())
                    .spawn(move || match win::mic::Mic::start() {
                        std::result::Result::Ok(m) => {
                            if let std::result::Result::Ok(mut g) = mic_slot.lock() {
                                *g = Some(m);
                            }
                        }
                        Err(e) => {
                            if let std::result::Result::Ok(mut s) = mic_shared.lock() {
                                s.mic_failed = true;
                                s.note = Some(e);
                                s.tone = Tone::Bad;
                            }
                            refresh(HWND(mic_hwnd as *mut c_void));
                        }
                    });
            // Subclass both fields: Enter sends, Escape hides.
            let proc: WNDPROC = Some(ask_proc);
            let old = SetWindowLongPtrW(ask, GWLP_WNDPROC, proc.map_or(0, |f| f as usize as isize));
            (*app_ptr).edit_old = old;
            let _ = SetWindowLongPtrW(target_edit, GWLP_WNDPROC, proc.map_or(0, |f| f as usize as isize));
            let _ = SetWindowLongPtrW(wake_edit, GWLP_WNDPROC, proc.map_or(0, |f| f as usize as isize));

            tray_add(&*app_ptr);
            let _ = RegisterHotKey(
                Some(hwnd),
                HOTKEY_ID,
                HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0 | MOD_NOREPEAT.0),
                VK_SPACE.0 as u32,
            );
            let _ = RegisterHotKey(
                Some(hwnd),
                HOTKEY_QUIT_ID,
                HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0 | MOD_NOREPEAT.0),
                VK_Q.0 as u32,
            );
            let _ = SetTimer(Some(hwnd), TIMER_ID, TICK_MS, None);
            let _ = buddy_create(HINSTANCE(hinstance.0), shared.clone(), tx.clone(), buddy_font);

            let hwnd_raw = hwnd.0 as isize;
            let shared_w = shared.clone();
            std::thread::Builder::new()
                .name("freefall-session".into())
                .spawn(move || worker(hwnd_raw, shared_w, rx, mode, target))
                .ok();

            // Slide in from just above, like the popover.
            let _ = SetWindowPos(
                hwnd,
                None,
                x,
                y - (8.0 * k) as i32,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            *(*app_ptr).slide.lock().unwrap() = Some((Instant::now(), y - (8.0 * k) as i32, y));
            // Fit the panel to its content while it is still hidden, so it
            // never flashes at the wrong height, then slide it in.
            let _ = SendMessageW(hwnd, WM_REFRESH, Some(WPARAM(0)), Some(LPARAM(0)));
            show_window(hwnd, ask);
            refresh(hwnd);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            // Give the worker a moment to let go of held keys and stop the
            // brain it started, then exit.
            let _ = KillTimer(Some(hwnd), TIMER_ID);
            std::thread::sleep(Duration::from_millis(400));
            drop(Box::from_raw(app_ptr));
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn child(
        parent: HWND,
        class: PCWSTR,
        text: &str,
        style: WINDOW_STYLE,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        id: usize,
        font: *mut GpFont,
    ) -> HWND {
        let k = scale();
        let (x, y, w, h) = (
            (x as f32 * k).round() as i32,
            (y as f32 * k).round() as i32,
            (w as f32 * k).round() as i32,
            (h as f32 * k).round() as i32,
        );
        let title = wide(text);
        // SAFETY: parent is a live window, the title outlives the call.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                PCWSTR(title.as_ptr()),
                style,
                x,
                y,
                w,
                h,
                Some(parent),
                Some(HMENU(id as *mut c_void)),
                GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0)),
                None,
            )
        }
        .unwrap_or_default();
        if !hwnd.0.is_null() {
            // A Segoe UI font at 13 px for the edit fields.
            let f = unsafe { make_edit_font(13.0 * k) };
            // SAFETY: WM_SETFONT on a child control we just made.
            unsafe {
                SendMessageW(hwnd, WM_SETFONT, Some(WPARAM(f.0 as usize)), Some(LPARAM(1)));
            }
        }
        let _ = font;
        hwnd
    }

    unsafe fn make_edit_font(size: f32) -> HFONT {
        // SAFETY: plain GDI font creation.
        unsafe {
            CreateFontW(
                -(size.round() as i32),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                FONT_CHARSET(0),
                FONT_OUTPUT_PRECISION(0),
                FONT_CLIP_PRECISION(0),
                FONT_QUALITY(5),
                0,
                w!("Segoe UI"),
            )
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn wake_sphere_spring_overshoots_then_settles() {
            let dt = 1.0 / 145.0;
            let (mut x, mut v) = (0.0f32, 0.0f32);
            let mut peak = 0.0f32;
            for _ in 0..600 {
                spring_step(&mut x, &mut v, 1.0, 150.0, 12.0, dt);
                peak = peak.max(x);
            }
            assert!(peak > 1.05, "under-damped spring bounces: peak {peak}");
            assert!((x - 1.0).abs() < 0.002, "settles on the sphere: {x}");
        }

        #[test]
        fn lighter_mixes_toward_white() {
            assert_eq!(lighter(0x000000, 0.5), 0x7F7F7F);
            assert_eq!(lighter(0xFFFFFF, 0.5), 0xFFFFFF);
        }

        #[test]
        fn answer_types_on_smoothly_to_the_whole_text() {
            let text = "Found Jev. One result.";
            assert_eq!(typed_prefix(text, 0.0), "");
            let early = typed_prefix(text, 0.1);
            assert!(!early.is_empty() && early.len() < text.len());
            assert!(text.starts_with(early));
            assert!(typed_prefix(text, 0.2).len() >= early.len());
            assert_eq!(typed_prefix(text, type_seconds(text)), text);
            assert_eq!(typed_prefix(text, 99.0), text);

            // Long answers share the same 0.9 s cap.
            let long = "word ".repeat(100);
            assert_eq!(type_seconds(&long), 0.9);
            assert_eq!(typed_prefix(&long, 0.9), long);

            // Multi-byte characters never split or panic.
            let unicode = "héllo 世界, done";
            for age in [0.02, 0.05, 0.1, 0.2, 0.5] {
                assert!(unicode.starts_with(typed_prefix(unicode, age)));
            }
        }

        #[test]
        fn answer_typing_never_goes_backwards() {
            let text = "One two three four five six seven eight nine ten";
            let total = text.chars().count();
            let mut last = 0;
            for step in 0..=100 {
                let age = step as f32 * 0.01;
                let n = typed_prefix(text, age).chars().count();
                assert!(n >= last, "went backwards at {age}s: {last} -> {n}");
                last = n;
            }
            assert_eq!(last, total);
        }

        #[test]
        fn room_verdict_says_when_the_room_is_suitable() {
            assert_eq!(room_verdict(-60.0, true, false).0, "Good");
            assert_eq!(room_verdict(-55.0, true, false).0, "Good");
            assert_eq!(room_verdict(-42.0, true, false).0, "OK");
            assert_eq!(room_verdict(-33.0, true, false).0, "Noisy");
            assert_eq!(room_verdict(-20.0, true, false).0, "Too noisy");
            assert_eq!(room_verdict(-60.0, false, false).0, "Starting");
            assert_eq!(room_verdict(-60.0, false, true).0, "No mic");
        }

        #[test]
        fn mic_chunk_floor_matches_the_brain_vad() {
            let silence = vec![0u8; 100];
            let loud = [0x00u8, 0x40].repeat(100); // 16384: about -6 dBFS
            assert!(pcm_dbfs(&silence) <= -120.0);
            assert!((pcm_dbfs(&loud) + 6.0).abs() < 0.2, "{}", pcm_dbfs(&loud));
            assert!(wave_unit(-6.0) > wave_unit(-50.0));
            assert_eq!(room_floor(&[-60.0, -55.0, -50.0, -45.0, -40.0]), -55.0);
            assert_eq!(room_floor(&[-52.0]), -52.0);
        }

        #[test]
        fn voice_wave_shows_the_newest_chunk_at_once_and_slides_older_bars() {
            let wave = [0.1f32, 0.5, 0.9];
            let bars = 5;
            // No chunks yet: leading bars stay dark.
            assert_eq!(wave_bar(&[], 4, bars, 0.0), None);
            // 3 of 5 bars filled: the first two are empty, the rest hold samples.
            assert_eq!(wave_bar(&wave, 1, bars, 1.0), None);
            assert_eq!(wave_bar(&wave, 2, bars, 0.0), Some(0.1));
            assert_eq!(wave_bar(&wave, 2, bars, 1.0), Some(0.5));
            // The newest chunk is the rightmost bar at once, never a chunk late.
            assert_eq!(wave_bar(&wave, 4, bars, 0.0), Some(0.9));
            assert_eq!(wave_bar(&wave, 4, bars, 1.0), Some(0.9));
            // The bar beside it slides from its own level to the newest one.
            assert_eq!(wave_bar(&wave, 3, bars, 0.0), Some(0.5));
            let mid = wave_bar(&wave, 3, bars, 0.5).unwrap();
            assert!((mid - 0.7).abs() < 1e-6, "mid {mid}");
            assert_eq!(wave_bar(&wave, 3, bars, 1.0), Some(0.9));
            // A full history slides one bar right as the phase runs.
            let full = [0.2f32, 0.4, 0.6, 0.8];
            assert_eq!(wave_bar(&full, 0, full.len(), 0.0), Some(0.2));
            let mid = wave_bar(&full, 1, full.len(), 0.5).unwrap();
            assert!((mid - 0.5).abs() < 1e-6, "mid {mid}");
            assert_eq!(wave_bar(&full, 0, full.len(), 1.0), Some(0.4));
            assert_eq!(wave_bar(&full, 3, full.len(), 0.0), Some(0.8));
            assert_eq!(wave_bar(&full, 3, full.len(), 1.0), Some(0.8));
        }

        #[test]
        fn a_busy_brain_port_is_skipped_for_the_next_free_one() {
            let held = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let port = held.local_addr().unwrap().port();
            let last = port.saturating_add(50);
            let picked = free_port_in(port, last);
            assert_ne!(picked, Some(port), "an occupied port is never picked");
            if last > port {
                assert!(picked.is_some(), "a free port in {port}..={last} is picked");
            }
        }

        #[test]
        fn the_brain_gets_its_port_and_exits_with_the_app() {
            let cmd = brain_proc(&"a".repeat(64), 8766).unwrap();
            let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
            assert!(args.iter().any(|a| a == "serve"), "{args:?}");
            assert!(args.windows(2).any(|w| w[0] == "--port" && w[1] == "8766"), "{args:?}");
            let envs: Vec<(String, String)> = cmd
                .get_envs()
                .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
                .collect();
            assert!(
                envs.iter().any(|(k, v)| k == "FREEFALL_EXIT_WITH_APP" && v == "1"),
                "{envs:?}"
            );
            assert!(envs.iter().any(|(k, _)| k == "FREEFALL_OWNER_TOKEN"), "{envs:?}");
        }
    }
}
