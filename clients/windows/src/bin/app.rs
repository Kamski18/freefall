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
    use std::ffi::c_void;
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command as Proc, Stdio};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use freefall_client_core::protocol::{BrainEvent, DEFAULT_BRAIN_URL, Mode};
    use freefall_client_core::privacy::CaptureScope;
    use freefall_client_core::safety::ConfirmPolicy;
    use freefall_client_core::transport::WsTransport;
    use freefall_client_core::{Client, ClientConfig};
    use freefall_windows::win;

    use windows::Win32::Foundation::*;
    use windows::Win32::Graphics::Dwm::{
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::Graphics::GdiPlus::*;
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
        SetProcessDpiAwarenessContext,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetFocus, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, ReleaseCapture,
        SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, UnregisterHotKey, VK_SPACE,
    };
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::{PCWSTR, w};

    const W: f32 = 360.0;
    const WM_REFRESH: u32 = WM_APP + 1;
    const WM_TRAY: u32 = WM_APP + 2;
    const HOTKEY_ID: i32 = 1;
    const TIMER_ID: usize = 1;

    const ID_ASK: usize = 101;
    const ID_TARGET: usize = 102;

    const FRAME_EVERY: Duration = Duration::from_millis(100);

    // ---------------------------------------------------------------- theme

    fn argb(rgb: u32, a: u8) -> u32 {
        ((a as u32) << 24) | (rgb & 0x00FF_FFFF)
    }

    fn cref(rgb: u32) -> COLORREF {
        COLORREF((rgb & 0xFF) << 16 | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF))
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
        recent: Vec<TaskRow>,
        confirm: Option<Pending>,
        sending: String,
    }

    enum Cmd {
        Ask(String),
        Stop,
        Confirm(bool),
        Mode(Mode),
        Target(String),
        Quit,
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Hit {
        Ask,
        Target,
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
                let mut lf = LOGFONTW::default();
                lf.lfHeight = -((size * k).round() as i32).max(1);
                lf.lfWidth = 0;
                lf.lfWeight = weight;
                lf.lfCharSet = FONT_CHARSET(1); // DEFAULT_CHARSET
                lf.lfOutPrecision = FONT_OUTPUT_PRECISION(0);
                lf.lfClipPrecision = FONT_CLIP_PRECISION(0);
                lf.lfQuality = FONT_QUALITY(5); // CLEARTYPE_QUALITY
                let name: Vec<u16> = face.encode_utf16().chain(std::iter::once(0)).collect();
                for (i, u) in name.iter().take(31).enumerate() {
                    lf.lfFaceName[i] = *u;
                }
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
                self.f13, self.f13sb, self.f12, self.f12sb, self.f125, self.f11, self.f11sb, self.mono11,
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
            let c = op(c);
            // SAFETY: path and brush are created and freed here.
            unsafe {
                let p = self.round_path(r, rad);
                let mut b: *mut GpSolidFill = std::ptr::null_mut();
                let _ = GdipCreateSolidFill(c, &mut b);
                let _ = GdipFillPath(self.g, b as *mut GpBrush, p);
                let _ = GdipDeleteBrush(b as *mut GpBrush);
                let _ = GdipDeletePath(p);
            }
        }

        unsafe fn fill_round_grad(&self, r: RECT, rad: f32, c1: u32, c2: u32) {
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
            let c = op(c);
            // SAFETY: path and pen are created and freed here.
            unsafe {
                let p = self.round_path(r, rad);
                let mut pen: *mut GpPen = std::ptr::null_mut();
                let _ = GdipCreatePen1(c, width, UnitPixel, &mut pen);
                let _ = GdipDrawPath(self.g, pen, p);
                let _ = GdipDeletePen(pen);
                let _ = GdipDeletePath(p);
            }
        }

        unsafe fn fill_rect(&self, r: RECT, c: u32) {
            let c = op(c);
            // SAFETY: brush is created and freed here.
            unsafe {
                let mut b: *mut GpSolidFill = std::ptr::null_mut();
                let _ = GdipCreateSolidFill(c, &mut b);
                let _ = GdipFillRectangleI(self.g, b as *mut GpBrush, r.left, r.top, r.right - r.left, r.bottom - r.top);
                let _ = GdipDeleteBrush(b as *mut GpBrush);
            }
        }

        /// Top-to-bottom wash over a rectangle: the panel's background.
        unsafe fn fill_rect_grad(&self, r: RECT, c1: u32, c2: u32) {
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
                let _ = GdipFillRectangleI(self.g, b as *mut GpBrush, r.left, r.top, r.right - r.left, r.bottom - r.top);
                let _ = GdipDeleteBrush(b as *mut GpBrush);
            }
        }

        /// Diagonal (top-leading to bottom-trailing) fill, like the Drop's
        /// and the primary button's SwiftUI gradients.
        unsafe fn fill_round_grad_diag(&self, r: RECT, rad: f32, c1: u32, c2: u32) {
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
            let c = op(c);
            // SAFETY: pen is created and freed here.
            unsafe {
                let mut pen: *mut GpPen = std::ptr::null_mut();
                let _ = GdipCreatePen1(c, width, UnitPixel, &mut pen);
                let _ = GdipDrawLine(self.g, pen, x1, y1, x2, y2);
                let _ = GdipDeletePen(pen);
            }
        }

        /// A line with rounded ends: ticks, checkmarks, arcs of glyphs.
        unsafe fn stroke(&self, x1: f32, y1: f32, x2: f32, y2: f32, c: u32, width: f32) {
            let c = op(c);
            // SAFETY: pen is created and freed here.
            unsafe {
                let mut pen: *mut GpPen = std::ptr::null_mut();
                let _ = GdipCreatePen1(c, width, UnitPixel, &mut pen);
                let _ = GdipSetPenStartCap(pen, LineCapRound);
                let _ = GdipSetPenEndCap(pen, LineCapRound);
                let _ = GdipSetPenLineJoin(pen, LineJoinRound);
                let _ = GdipDrawLine(self.g, pen, x1, y1, x2, y2);
                let _ = GdipDeletePen(pen);
            }
        }

        /// Filled ellipse, optionally rotated: the Drop's highlight.
        #[allow(clippy::too_many_arguments)]
        unsafe fn ellipse(&self, cx: f32, cy: f32, rx: f32, ry: f32, deg: f32, c: u32) {
            let c = op(c);
            // SAFETY: brush is created and freed here.
            unsafe {
                let mut b: *mut GpSolidFill = std::ptr::null_mut();
                let _ = GdipCreateSolidFill(c, &mut b);
                if deg != 0.0 {
                    let _ = GdipTranslateWorldTransform(self.g, cx, cy, MatrixOrderAppend);
                    let _ = GdipRotateWorldTransform(self.g, deg, MatrixOrderAppend);
                    let _ = GdipFillEllipse(self.g, b as *mut GpBrush, -rx, -ry, rx * 2.0, ry * 2.0);
                    let _ = GdipResetWorldTransform(self.g);
                } else {
                    let _ = GdipFillEllipse(self.g, b as *mut GpBrush, cx - rx, cy - ry, rx * 2.0, ry * 2.0);
                }
                let _ = GdipDeleteBrush(b as *mut GpBrush);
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
                        self.stroke(cx - r * 0.1, cy + r * 0.35, cx + r * 0.5, cy - r * 0.35, t.canopy, 1.7 * k);
                    }
                    Glyph::Active => {
                        self.circle(cx, cy, r, t.soft(t.canopy, 31));
                        let k = scale();
                        self.circle(cx, cy, 3.0 * k, argb(t.canopy, (110.0 + 145.0 * phase) as u8));
                    }
                    Glyph::Failed => {
                        self.circle(cx, cy, r, t.soft(t.cutaway, 36));
                        let k = scale();
                        self.stroke(cx - r * 0.33, cy - r * 0.33, cx + r * 0.33, cy + r * 0.33, t.cutaway, 1.5 * k);
                        self.stroke(cx + r * 0.33, cy - r * 0.33, cx - r * 0.33, cy + r * 0.33, t.cutaway, 1.5 * k);
                    }
                    Glyph::Todo => {
                        let k = scale();
                        self.ring(cx, cy, r - 1.5 * k, t.ink3, 1.0 * k);
                    }
                }
            }
        }

        unsafe fn circle(&self, cx: f32, cy: f32, r: f32, c: u32) {
            let c = op(c);
            // SAFETY: brush is created and freed here.
            unsafe {
                let mut b: *mut GpSolidFill = std::ptr::null_mut();
                let _ = GdipCreateSolidFill(c, &mut b);
                let _ = GdipFillEllipse(self.g, b as *mut GpBrush, cx - r, cy - r, r * 2.0, r * 2.0);
                let _ = GdipDeleteBrush(b as *mut GpBrush);
            }
        }

        unsafe fn ring(&self, cx: f32, cy: f32, r: f32, c: u32, width: f32) {
            let c = op(c);
            // SAFETY: pen is created and freed here.
            unsafe {
                let mut pen: *mut GpPen = std::ptr::null_mut();
                let _ = GdipCreatePen1(c, width, UnitPixel, &mut pen);
                let _ = GdipDrawEllipse(self.g, pen, cx - r, cy - r, r * 2.0, r * 2.0);
                let _ = GdipDeletePen(pen);
            }
        }

        unsafe fn arc(&self, cx: f32, cy: f32, r: f32, start: f32, sweep: f32, c: u32, width: f32) {
            let c = op(c);
            // SAFETY: pen is created and freed here.
            unsafe {
                let mut pen: *mut GpPen = std::ptr::null_mut();
                let _ = GdipCreatePen1(c, width, UnitPixel, &mut pen);
                let _ = GdipDrawArc(self.g, pen, cx - r, cy - r, r * 2.0, r * 2.0, start, sweep);
                let _ = GdipDeletePen(pen);
            }
        }

        #[allow(clippy::too_many_arguments)]
        unsafe fn text(&self, s: &str, r: RECT, font: *mut GpFont, c: u32, align: i32, wrap: bool, ellipsis: bool) {
            if s.is_empty() {
                return;
            }
            let c = op(c);
            let u: Vec<u16> = s.encode_utf16().collect();
            // SAFETY: all GDI+ objects are created and freed here.
            unsafe {
                let mut fmt: *mut GpStringFormat = std::ptr::null_mut();
                let _ = GdipCreateStringFormat(0, 0, &mut fmt);
                let _ = GdipSetStringFormatAlign(fmt, StringAlignment(align));
                let _ = GdipSetStringFormatLineAlign(fmt, if wrap { StringAlignmentNear } else { StringAlignmentCenter });
                let mut flags = 0;
                if !wrap {
                    flags |= StringFormatFlagsNoWrap.0;
                }
                if wrap {
                    flags |= StringFormatFlagsLineLimit.0;
                }
                let _ = GdipSetStringFormatFlags(fmt, flags);
                if ellipsis {
                    let _ = GdipSetStringFormatTrimming(fmt, StringTrimmingEllipsisCharacter);
                }
                let mut b: *mut GpSolidFill = std::ptr::null_mut();
                let _ = GdipCreateSolidFill(c, &mut b);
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
                    let _ = GdipGetFontSize(font, &mut em);
                    rf.Y -= em / 6.0;
                    rf.Height += em / 3.0;
                }
                let _ = GdipDrawString(self.g, PCWSTR(u.as_ptr()), u.len() as i32, font, &rf, fmt, b as *const GpBrush);
                let _ = GdipDeleteBrush(b as *mut GpBrush);
                let _ = GdipDeleteStringFormat(fmt);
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
            // SAFETY: all GDI+ objects are created and freed here.
            unsafe {
                let mut fmt: *mut GpStringFormat = std::ptr::null_mut();
                let _ = GdipCreateStringFormat(0, 0, &mut fmt);
                let _ = GdipSetStringFormatAlign(fmt, StringAlignmentNear);
                let _ = GdipSetStringFormatLineAlign(fmt, StringAlignmentNear);
                if !wrap {
                    let _ = GdipSetStringFormatFlags(fmt, StringFormatFlagsNoWrap.0);
                }
                let rf = RectF {
                    X: 0.0,
                    Y: 0.0,
                    Width: width,
                    Height: 10000.0,
                };
                let mut bb = RectF::default();
                let _ = GdipMeasureString(self.g, PCWSTR(u.as_ptr()), u.len() as i32, font, &rf, fmt, &mut bb, std::ptr::null_mut(), std::ptr::null_mut());
                let _ = GdipDeleteStringFormat(fmt);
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
            // SAFETY: all GDI+ objects are created and freed here.
            unsafe {
                let mut fmt: *mut GpStringFormat = std::ptr::null_mut();
                let _ = GdipCreateStringFormat(0, 0, &mut fmt);
                let _ = GdipSetStringFormatFlags(fmt, StringFormatFlagsNoWrap.0);
                let rf = RectF { X: 0.0, Y: 0.0, Width: 10000.0, Height: 1000.0 };
                let mut bb = RectF::default();
                let _ = GdipMeasureString(self.g, PCWSTR(u.as_ptr()), u.len() as i32, font, &rf, fmt, &mut bb, std::ptr::null_mut(), std::ptr::null_mut());
                let _ = GdipDeleteStringFormat(fmt);
                bb.Width
            }
        }

        unsafe fn drop(&self, x: f32, y: f32, size: f32, c1: u32, c2: u32) {
            let k = size / 28.0;
            let (c1, c2) = (op(c1), op(c2));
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
                let mut pen: *mut GpPen = std::ptr::null_mut();
                let _ = GdipCreatePen1(argb(0xFFFFFF, 235), 1.2 * k, UnitPixel, &mut pen);
                let _ = GdipDrawPath(self.g, pen, p);
                let _ = GdipDeletePen(pen);
                let _ = GdipDeletePath(p);
                // The highlight: a small white ellipse, upper left.
                let mut hb: *mut GpSolidFill = std::ptr::null_mut();
                let _ = GdipCreateSolidFill(argb(0xFFFFFF, 90), &mut hb);
                let _ = GdipFillEllipse(self.g, hb as *mut GpBrush, x + 9.5 * k, y + 8.5 * k, 7.0 * k, 4.5 * k);
                let _ = GdipDeleteBrush(hb as *mut GpBrush);
            }
        }
    }

    impl Drop for Gp {
        fn drop(&mut self) {
            // SAFETY: self.g was created by Gp::new.
            unsafe {
                let _ = GdipFlush(self.g, FlushIntentionSync);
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

    #[derive(Default)]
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
        let cap_w = unsafe { g.measure_w("Ctrl+Alt+Space", app.fonts.mono11) } as i32 + px(12.0);
        // `measure_w` reports the width GDI+ needs, insets included, so the
        // keycap already sits a readable gap after the word.
        l.cap = RECT {
            left: x0 + hold,
            top: y,
            right: x0 + hold + cap_w,
            bottom: y + px(20.0),
        };
        y += px(20.0);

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
        // SAFETY: our own window's paint DC and scratch GDI objects.
        let mut rc = RECT::default();
        let _ = unsafe { GetClientRect(app.hwnd, &mut rc) };
        let (w, h) = (rc.right, rc.bottom);
        if w <= 0 || h <= 0 {
            return;
        }
        let mem = unsafe { CreateCompatibleDC(Some(hdc)) };
        let bmp = unsafe { CreateCompatibleBitmap(hdc, w, h) };
        let old = unsafe { SelectObject(mem, HGDIOBJ(bmp.0)) };
        unsafe { draw_all(app, mem) };
        let _ = unsafe { BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY) };
        unsafe {
            SelectObject(mem, old);
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            let _ = DeleteDC(mem);
        }
    }

    unsafe fn draw_all(app: &App, hdc: HDC) {
        // SAFETY: hdc is a memory DC for this window.
        let Some(g) = (unsafe { Gp::new(hdc) }) else {
            return;
        };
        let s = app.shared.lock().unwrap();
        let l = layout(app, &g, &s);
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
            g.drop(px(14.0) as f32, px(12.0) as f32, px(16.0) as f32, t.canopy_hi, t.canopy_deep);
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
            g.circle((sx - px(5.0)) as f32, (l.status.top + px(8.0)) as f32, px(3.0) as f32, dot);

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

            // Hold <keycap> to open, and the instant examples.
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
            g.text("Ctrl+Alt+Space", l.cap, f.mono11, t.ink2, 1, false, false);
            g.text(
                "to open",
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
            for i in 0..4 {
                let disabled = i == 2 && !s.consent;
                let color = if disabled { t.ink3 } else { t.ink };
                let font = if i == cur { f.f12sb } else { f.f12 };
                g.text(labels[i], l.segs[i], font, color, 1, false, false);
                hits.push((Hit::Mode(i), l.segs[i]));
            }
            g.text(mode_note(s.mode), l.mode_note, f.f12, t.ink2, 0, true, true);

            if let Some(r) = l.target {
                g.fill_round(r, px(8.0) as f32, t.sunken);
                g.stroke_round(
                    r,
                    px(8.0) as f32,
                    if GetFocus() == app.target { argb(t.canopy, 153) } else { t.hairline },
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
                    g.text(a, text, f.f13, t.ink, 0, true, true);
                }
                // Secondary button (Components.swift `SecondaryButton`).
                let copy_hover = hover == Some(Hit::Copy);
                g.fill_round(
                    l.copy,
                    px(7.0) as f32,
                    if copy_hover { t.bg } else { t.surface },
                );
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
                g.fill_round(
                    l.stop,
                    px(11.0) as f32,
                    if stop_hover { t.bg } else { t.surface },
                );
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
                let active = if s.tone == Tone::Busy { s.steps.len().saturating_sub(1) } else { usize::MAX };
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
                g.step_glyph(
                    cx,
                    cy,
                    &t,
                    if task.ok { Glyph::Done } else { Glyph::Failed },
                    1.0,
                );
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
            Hit::Mode(i) => {
                let m = mode_at(i);
                let mut s = app.shared.lock().unwrap();
                if m == Mode::Background && s.target.trim().is_empty() {
                    s.note = Some("Type the target app name first (for example notepad).".into());
                    drop(s);
                    refresh(app.hwnd);
                    return;
                }
                if m == Mode::Drive && !s.consent {
                    drop(s);
                    // SAFETY: a modal question on our own window.
                    let r = unsafe {
                        MessageBoxW(
                            Some(app.hwnd),
                            w!("Drive mode moves your real mouse and keyboard. Allow it? Hold Esc twice to stop at any time."),
                            w!("Allow Drive mode"),
                            MB_YESNO | MB_ICONWARNING,
                        )
                    };
                    if r != IDYES {
                        return;
                    }
                    app.shared.lock().unwrap().consent = true;
                    s = app.shared.lock().unwrap();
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
            let mut nid = NOTIFYICONDATAW::default();
            nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = app.hwnd;
            nid.uID = 1;
            nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            nid.uCallbackMessage = WM_TRAY;
            nid.hIcon = icon;
            let tip = wide("Freefall");
            for (i, u) in tip.iter().take(127).enumerate() {
                nid.szTip[i] = *u;
            }
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        }
    }

    unsafe fn tray_remove(app: &App) {
        // SAFETY: removing the icon we added.
        unsafe {
            let mut nid = NOTIFYICONDATAW::default();
            nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = app.hwnd;
            nid.uID = 1;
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
        // Enter sends; Escape hides the panel.
        if msg == WM_KEYDOWN && wparam.0 == 0x0D {
            // SAFETY: parent is our window; tell it to send.
            unsafe {
                let parent = GetParent(hwnd).unwrap_or_default();
                let app = GetWindowLongPtrW(parent, GWLP_USERDATA) as *const App;
                if !app.is_null() {
                    send(&*app);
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

    // -------------------------------------------------------------- window proc

    unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        // SAFETY: the pointer was stored in GWLP_USERDATA for this window.
        let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
        if raw == 0 {
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        let app = unsafe { &*(raw as *const App) };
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
                // Fit the panel to its content, keeping the top edge.
                let hdc = GetDC(Some(hwnd));
                let want = if let Some(g) = Gp::new(hdc) {
                    let s = app.shared.lock().unwrap();
                    layout(app, &g, &s).h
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
                        layout(app, &g, &s)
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
                // Slide the panel in after it is shown.
                let anim = *app.slide.lock().unwrap();
                if let Some((start, from, to)) = anim {
                    let e = (start.elapsed().as_secs_f32() / 0.16).clamp(0.0, 1.0);
                    let e = 1.0 - (1.0 - e).powi(3);
                    let y = from + ((to - from) as f32 * e) as i32;
                    let mut rc = RECT::default();
                    let _ = GetWindowRect(hwnd, &mut rc);
                    let _ = SetWindowPos(hwnd, None, rc.left, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                    if e >= 1.0 {
                        *app.slide.lock().unwrap() = None;
                    }
                }
                let _ = InvalidateRect(Some(hwnd), None, false);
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
                let hdc = HDC(wparam.0 as *mut c_void);
                SetTextColor(hdc, cref(app.theme.ink3));
                SetBkMode(hdc, TRANSPARENT);
                LRESULT(GetStockObject(HOLLOW_BRUSH).0 as isize)
            },
            WM_COMMAND => {
                let id = (wparam.0 as u32 & 0xFFFF) as usize;
                let code = ((wparam.0 as u32) >> 16) as u32;
                if (id == ID_ASK || id == ID_TARGET) && (code == 0x100 || code == 0x200 || code == 0x300) {
                    // EN_SETFOCUS / EN_KILLFOCUS / EN_CHANGE: the focus ring,
                    // the placeholder and the target field follow.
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
                    ((W as f32) * k).round() as i32,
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
                if wparam.0 as i32 == HOTKEY_ID {
                    toggle(hwnd, app.ask);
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
                        let cmd = TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_RETURNCMD, pt.x, pt.y, None, hwnd, None);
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
                let _ = app.tx.send(Cmd::Quit);
                PostQuitMessage(0);
                LRESULT(0)
            },
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }


    // -------------------------------------------------------------- companion

    const BUDDY_TIMER: usize = 2;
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
        bmp: *mut GpBitmap,
        bits: *mut u8,
        w: i32,
        h: i32,
        size: f32,
        pos: (f32, f32),
        pill: RECT,
        stop: RECT,
        has_pill: bool,
        start: Instant,
    }

    unsafe fn buddy_draw(b: &mut Buddy) {
        let k = scale();
        let px = |v: f32| (v * k).round() as i32;
        let t = match CUR_THEME.get() {
            Some(m) => *m.lock().unwrap(),
            None => Theme::new(system_dark()),
        };
        let (status, tone) = {
            let s = b.shared.lock().unwrap();
            (s.status.clone(), s.tone)
        };
        let time = b.start.elapsed().as_secs_f32();
        let breath = 0.5 - 0.5 * (time * std::f32::consts::TAU / 3.6).cos();
        let sc = 1.0 + 0.035 * breath;
        let size = b.size * sc;
        let dx = b.size * (1.0 - sc) * 0.5;
        let dy = b.size * (1.0 - sc) * 0.5 - 1.5 * k * breath;
        b.has_pill = status != "Ready" && status != "Not connected";
        b.pill = RECT::default();
        b.stop = RECT::default();

        // SAFETY: b.memdc is our memory DC and all GDI+ objects are local.
        unsafe {
            let mut rawg: *mut GpGraphics = std::ptr::null_mut();
            let _ = GdipGetImageGraphicsContext(b.bmp as *mut GpImage, &mut rawg);
            if rawg.is_null() {
                return;
            }
            let g = Gp::from_raw(rawg);
            // Clear to fully transparent (Gp::clear would make it opaque).
            let _ = GdipGraphicsClear(g.g, 0);
            let (c1, c2) = match tone {
                Tone::Hold => (t.hold, t.hold),
                Tone::Bad => (t.cutaway, t.cutaway),
                _ => (t.canopy_hi, t.canopy_deep),
            };
            // soft glow under the drop
            g.circle(b.size * 0.5, b.size * 0.62, b.size * 0.52, argb(c1, 40));
            g.drop(dx, dy, size, c1, c2);
            // pause bars while paused/waiting
            if tone == Tone::Hold {
                let cx = b.size * 0.5;
                let cy = b.size * 0.5;
                let bar = b.size * 0.08;
                g.fill_round(
                    RECT { left: (cx - b.size * 0.16) as i32, top: (cy - b.size * 0.14) as i32, right: (cx - b.size * 0.16 + bar) as i32, bottom: (cy + b.size * 0.14) as i32 },
                    bar * 0.4,
                    0xFFFFFFFF,
                );
                g.fill_round(
                    RECT { left: (cx + b.size * 0.08) as i32, top: (cy - b.size * 0.14) as i32, right: (cx + b.size * 0.08 + bar) as i32, bottom: (cy + b.size * 0.14) as i32 },
                    bar * 0.4,
                    0xFFFFFFFF,
                );
            }
            if !b.has_pill {
                return;
            }
            let label = status.as_str();
            let f = match FONTS_BUDDY.get() {
                Some(p) => *p as *mut GpFont,
                None => return,
            };
            let tw = if f.is_null() { label.len() as f32 * 6.0 * k } else { g.measure_w(label, f) };
            let padl = px(10.0);
            let gap = px(7.0);
            let dot = px(6.0);
            let stop = px(18.0);
            let padr = px(4.0);
            let top = (b.size + px(6.0) as f32) as i32;
            let h = px(26.0);
            let w = padl + dot + gap + tw as i32 + gap + stop + padr;
            let pill = RECT { left: px(4.0), top, right: px(4.0) + w, bottom: top + h };
            b.pill = pill;
            g.fill_round(pill, (h as f32) * 0.5, argb(t.surface, 230));
            g.stroke_round(pill, (h as f32) * 0.5, t.hairline_strong, 0.5 * k);
            let dotc = match tone {
                Tone::Ready => t.landed,
                Tone::Busy => t.canopy,
                Tone::Hold => t.hold,
                Tone::Bad => t.cutaway,
            };
            g.circle((pill.left + padl + dot / 2) as f32, (top + h / 2) as f32, dot as f32 * 0.5, dotc);
            let tx0 = pill.left + padl + dot + gap;
            g.text(
                label,
                RECT { left: tx0, top, right: tx0 + tw as i32 + px(2.0), bottom: top + h },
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
                RECT { left: scx - sq / 2, top: scy - sq / 2, right: scx - sq / 2 + sq, bottom: scy - sq / 2 + sq },
                1.5 * k,
                t.ink,
            );
            b.stop = RECT { left: scx - stop / 2, top: scy - stop / 2, right: scx + stop / 2, bottom: scy + stop / 2 };
        }
    }

    static FONTS_BUDDY: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

    unsafe fn buddy_tick(b: &mut Buddy) {
        // SAFETY: b is our live buddy state; GDI/GDI+ calls use its own objects.
        unsafe {
            let mut cur = POINT::default();
            let _ = GetCursorPos(&mut cur);
            let k = scale();
            let rest = (cur.x as f32 + 24.0 * k, cur.y as f32 + 20.0 * k);
            let (cx, cy) = b.pos;
            b.pos = (cx + (rest.0 - cx) * 0.22, cy + (rest.1 - cy) * 0.22);
            buddy_draw(b);
            // Copy the premultiplied ARGB pixels into the layered window DIB.
            let mut data = BitmapData::default();
            let rect = Rect { X: 0, Y: 0, Width: b.w, Height: b.h };
            let _ = GdipBitmapLockBits(b.bmp, &rect, ImageLockModeRead.0 as u32, PF_PARGB, &mut data);
            if !data.Scan0.is_null() {
                for row in 0..b.h {
                    let src = (data.Scan0 as *const u8).add((row * data.Stride) as usize);
                    let dst = b.bits.add((row * b.w * 4) as usize);
                    std::ptr::copy_nonoverlapping(src, dst, (b.w * 4) as usize);
                }
                let _ = GdipBitmapUnlockBits(b.bmp, &mut data);
            }

            let dst = POINT { x: b.pos.0.round() as i32, y: b.pos.1.round() as i32 };
            let src = POINT { x: 0, y: 0 };
            let sz = SIZE { cx: b.w, cy: b.h };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let screen = GetDC(None);
            let _ = UpdateLayeredWindow(b.hwnd, Some(screen), Some(&dst), Some(&sz), Some(b.memdc), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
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
            WM_TIMER => {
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

    unsafe fn buddy_create(hinstance: HINSTANCE, shared: Arc<Mutex<Shared>>, tx: Sender<Cmd>, font: *mut GpFont) -> Option<HWND> {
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
            let h = (84.0 * k) as i32;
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
            let mut bmp: *mut GpBitmap = std::ptr::null_mut();
            let _ = GdipCreateBitmapFromScan0(w, h, 0, PF_PARGB, None, &mut bmp);
            if bmp.is_null() {
                return None;
            }
            let b = Box::new(Buddy {
                hwnd,
                shared,
                tx,
                memdc,
                _dib: dib,
                bmp,
                bits: ppv as *mut u8,
                w,
                h,
                size: 28.0 * k,
                pos,
                pill: RECT::default(),
                stop: RECT::default(),
                has_pill: false,
                start: Instant::now(),
            });
            let ptr = Box::into_raw(b);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = SetTimer(Some(hwnd), BUDDY_TIMER, 33, None);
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

    fn start_brain() -> Option<Child> {
        let exe = std::env::current_exe().ok()?;
        let dir = exe.parent()?;
        let mut proc = if dir.join("freefall.exe").exists() {
            let mut p = Proc::new(dir.join("freefall.exe"));
            p.arg("serve");
            p
        } else if let Some(root) = dir.parent()
            && root.join("freefall-brain.cmd").exists()
        {
            let mut p = Proc::new("cmd");
            p.args(["/C", root.join("freefall-brain.cmd").to_string_lossy().as_ref()]);
            p
        } else {
            let mut p = Proc::new("freefall");
            p.arg("serve");
            p
        };
        // No console window for the brain the window starts.
        proc.creation_flags(0x0800_0000);
        let log_dir = std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("Freefall"));
        if let Some(d) = &log_dir {
            let _ = std::fs::create_dir_all(d);
            if let std::result::Result::Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(d.join("brain.log")) {
                if let std::result::Result::Ok(f2) = f.try_clone() {
                    proc.stdout(Stdio::from(f)).stderr(Stdio::from(f2));
                }
            }
        }
        proc.spawn().ok()
    }

    fn on_event(shared: &Arc<Mutex<Shared>>, hwnd: isize, ev: &BrainEvent, c: &Client<WsTransport>) {
        let mut s = match shared.lock() {
            std::result::Result::Ok(s) => s,
            Err(_) => return,
        };
        match ev {
            BrainEvent::Label(l) => {
                let idle = l.label.eq_ignore_ascii_case("listening") || l.label.eq_ignore_ascii_case("ready");
                s.status = if idle { "Ready".into() } else { l.label.clone() };
                s.tone = if idle {
                    Tone::Ready
                } else if l.label.eq_ignore_ascii_case("paused") || l.label.eq_ignore_ascii_case("waiting") {
                    Tone::Hold
                } else {
                    Tone::Busy
                };
            }
            BrainEvent::Say(x) => {
                s.answer = Some(x.text.clone());
            }
            BrainEvent::Error(e) => {
                s.note = Some(format!("{}: {}", e.code, e.message));
                s.tone = Tone::Bad;
            }
            BrainEvent::TaskUpdated(t) => {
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
        refresh(HWND(hwnd as *mut c_void));
    }

    fn worker(hwnd: isize, shared: Arc<Mutex<Shared>>, rx: Receiver<Cmd>, mut mode: Mode, mut target: String) {
        if win::init().is_err() {
            lock_refresh(&shared, hwnd, |s| {
                s.note = Some("Windows capture is not available here".into());
                s.tone = Tone::Bad;
            });
            return;
        }
        let mut brain_child: Option<Child> = None;
        let mut brain_started = false;
        let mut quit = false;
        'outer: loop {
            // Connect; start the brain once if it is not running yet.
            let connect_start = Instant::now();
            let transport = loop {
                while let std::result::Result::Ok(cmd) = rx.try_recv() {
                    match cmd {
                        Cmd::Quit => break 'outer,
                        Cmd::Mode(m) => mode = m,
                        Cmd::Target(t) => target = t,
                        Cmd::Ask(_) | Cmd::Stop | Cmd::Confirm(_) => {}
                    }
                }
                match WsTransport::connect(DEFAULT_BRAIN_URL, Duration::from_secs(2)) {
                    std::result::Result::Ok(t) => break t,
                    Err(e) => {
                        if !brain_started {
                            brain_started = true;
                            brain_child = start_brain();
                        }
                        let note = if connect_start.elapsed() > Duration::from_secs(8) {
                            "Not reachable. Start the brain with `freefall serve` in a terminal; this window connects by itself.".to_string()
                        } else {
                            format!("Connecting to the brain… ({e})")
                        };
                        lock_refresh(&shared, hwnd, |s| {
                            s.status = "Connecting".into();
                            s.tone = Tone::Busy;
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
            let backends = match win::backends(bound) {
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
            cfg.confirm = ConfirmPolicy::Ask;
            cfg.platform = Some("windows".into());
            cfg.drive_consent = shared.lock().map(|s| s.consent).unwrap_or(false);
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
                lock_refresh(&shared, hwnd, |s| {
                    s.note = Some(e);
                    s.tone = Tone::Bad;
                    s.status = "Not reachable".into();
                });
                std::thread::sleep(Duration::from_millis(600));
                continue 'outer;
            }
            let _ = c.capture_once();
            lock_refresh(&shared, hwnd, |s| {
                s.status = "Ready".into();
                s.tone = Tone::Ready;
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
                            let _ = c.reply_confirm(ok);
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
                let wait = next_frame.saturating_duration_since(Instant::now()).min(Duration::from_millis(50));
                match c.pump(wait) {
                    std::result::Result::Ok(Some(ev)) => {
                        on_event(&shared, hwnd, &ev, &c);
                        if matches!(ev, BrainEvent::Commands(_)) {
                            next_frame = Instant::now();
                        }
                    }
                    std::result::Result::Ok(None) => {}
                    Err(e) => {
                        lock_refresh(&shared, hwnd, |s| {
                            s.note = Some(e);
                            s.tone = Tone::Bad;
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
                    }
                } else if let std::result::Result::Ok(mut s) = shared.lock()
                    && s.confirm.is_some()
                {
                    s.confirm = None;
                }
                if Instant::now() >= next_frame {
                    let _ = c.capture_once();
                    next_frame = Instant::now() + FRAME_EVERY;
                }
                // Confirmation timed out: hide it.
                if let std::result::Result::Ok(mut s) = shared.lock()
                    && s.confirm.as_ref().is_some_and(|c| Instant::now() >= c.until)
                {
                    s.confirm = None;
                }
            }
        }
        if let Some(mut child) = brain_child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    // ------------------------------------------------------------------- main

    pub fn run() {
        let mut brain_url_ignored = false;
        let mut mode = Mode::DryRun;
        let mut target = String::new();
        let args: Vec<String> = std::env::args().skip(1).collect();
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

        let shared = Arc::new(Mutex::new(Shared {
            status: "Connecting".into(),
            tone: Tone::Busy,
            note: None,
            mode,
            target: target.clone(),
            consent: false,
            current: None,
            started: Instant::now(),
            steps: Vec::new(),
            answer: None,
            recent: Vec::new(),
            confirm: None,
            sending: "Sharing your screen with the brain on this PC.".into(),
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
                (W as f32) as i32,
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
            let (pw, ph) = (((W as f32) * k).round() as i32, (640.0 * k) as i32);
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
            let target_edit = child(hwnd, w!("EDIT"), &target, edit_style, 26, 210, 308, 22, ID_TARGET, fonts.f13);
            let _ = ShowWindow(target_edit, SW_HIDE);
            // Placeholders are disabled statics: they never take a click, so a
            // click on the field still reaches the panel and focuses the field.
            let ph_style = WINDOW_STYLE(WS_CHILD.0 | WS_DISABLED.0 | 0x0100 | 0x0200); // SS_CENTERIMAGE | SS_NOPREFIX
            let ask_ph = child(hwnd, w!("STATIC"), "Ask Freefall to do something", ph_style, 26, 70, 308, 22, ID_ASK, fonts.f13);
            let target_ph = child(hwnd, w!("STATIC"), "Target app (for example notepad)", ph_style, 26, 210, 308, 22, ID_TARGET, fonts.f13);
            let _ = ShowWindow(target_ph, SW_HIDE);

            let buddy_font = fonts.f12sb;
            let app = Box::new(App {
                shared: shared.clone(),
                tx: tx.clone(),
                hwnd,
                ask,
                ask_ph,
                target: target_edit,
                target_ph,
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
            });
            let app_ptr = Box::into_raw(app);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, app_ptr as isize);
            // Subclass both fields: Enter sends, Escape hides.
            let proc: WNDPROC = Some(ask_proc);
            let old = SetWindowLongPtrW(ask, GWLP_WNDPROC, proc.map_or(0, |f| f as usize as isize));
            (*app_ptr).edit_old = old;
            let _ = SetWindowLongPtrW(target_edit, GWLP_WNDPROC, proc.map_or(0, |f| f as usize as isize));

            tray_add(&*app_ptr);
            let _ = RegisterHotKey(
                Some(hwnd),
                HOTKEY_ID,
                HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0 | MOD_NOREPEAT.0),
                VK_SPACE.0 as u32,
            );
            let _ = SetTimer(Some(hwnd), TIMER_ID, 30, None);
            let _ = buddy_create(HINSTANCE(hinstance.0), shared.clone(), tx.clone(), buddy_font);

            let hwnd_raw = hwnd.0 as isize;
            let shared_w = shared.clone();
            if std::env::var("FREEFALL_PREVIEW").is_err() {
                std::thread::Builder::new()
                    .name("freefall-session".into())
                    .spawn(move || worker(hwnd_raw, shared_w, rx, mode, target))
                    .ok();
            }

            // TEMP: preview the busy surfaces without a brain.
            if std::env::var("FREEFALL_PREVIEW").is_ok() {
                let mut sh = shared.lock().unwrap();
                sh.status = "Working".into();
                sh.tone = Tone::Busy;
                sh.mode = Mode::Background;
                sh.target = "notepad".into();
                sh.answer = Some(
                    "Scrolled the feed down twice and stopped at the first unread post.".into(),
                );
                sh.current = Some("Scroll the feed and open the first new post".into());
                sh.steps = vec![
                    StepRow { line: "Read the window and plan the steps".into(), ok: true, born: Instant::now() },
                    StepRow { line: "Scroll until the next unread post".into(), ok: false, born: Instant::now() },
                    StepRow { line: "Open it".into(), ok: false, born: Instant::now() },
                ];
                sh.confirm = Some(Pending {
                    summary: "Press Reply on the first post".into(),
                    until: Instant::now() + Duration::from_secs(8),
                    total: 8.0,
                });
                sh.recent = vec![
                    TaskRow { title: "Open Notepad and type hello".into(), ok: true, secs: 4.2, started: Instant::now() },
                    TaskRow { title: "Scroll the feed to the top".into(), ok: false, secs: 12.0, started: Instant::now() },
                ];
            }
            // Slide in from just above, like the popover.
            let _ = SetWindowPos(hwnd, None, x, y - (8.0 * k) as i32, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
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
}
