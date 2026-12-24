//! The screenshot selection box, like the Snipping Tool drag: a thin outline
//! that grows from the first corner to the pointer while a copy glides over
//! the region. A click-through, topmost layered window; its magenta fill is
//! the transparent color key, so only the border shows.

use std::sync::{Once, OnceLock};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, EndPaint, FillRect, FrameRect, HBRUSH, InvalidateRect, PAINTSTRUCT, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, HWND_TOPMOST, LWA_COLORKEY, RegisterClassW,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetWindowPos, WM_PAINT, WNDCLASSW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

const KEY: COLORREF = COLORREF(0x00FF_00FF);
const WHITE: COLORREF = COLORREF(0x00FF_FFFF);
const DARK: COLORREF = COLORREF(0x0020_2020);

static REGISTER: Once = Once::new();

fn brushes() -> (HBRUSH, HBRUSH, HBRUSH) {
    static B: OnceLock<[isize; 3]> = OnceLock::new();
    let b = B.get_or_init(|| {
        // SAFETY: plain GDI brush creation; one set for the whole process.
        unsafe {
            let mk = |c: COLORREF| CreateSolidBrush(c).0 as isize;
            [mk(KEY), mk(WHITE), mk(DARK)]
        }
    });
    (HBRUSH(b[0] as *mut _), HBRUSH(b[1] as *mut _), HBRUSH(b[2] as *mut _))
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_PAINT {
        // SAFETY: painting our own window with GDI.
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let (key, white, dark) = brushes();
            let _ = FillRect(hdc, &rc, key);
            let outer = RECT {
                left: rc.left,
                top: rc.top,
                right: rc.right,
                bottom: rc.bottom,
            };
            let _ = FrameRect(hdc, &outer, dark);
            for inset in 1..=2 {
                let line = RECT {
                    left: rc.left + inset,
                    top: rc.top + inset,
                    right: rc.right - inset,
                    bottom: rc.bottom - inset,
                };
                let _ = FrameRect(hdc, &line, white);
            }
            let _ = EndPaint(hwnd, &ps);
        }
        return LRESULT(0);
    }
    // SAFETY: default handling for everything else.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// One visible selection outline; destroyed on drop.
pub struct Selection {
    hwnd: HWND,
    origin: (f64, f64),
}

impl Selection {
    /// Create the hidden overlay with its first corner at `origin`.
    pub fn start(origin: (f64, f64)) -> Option<Selection> {
        let (key, _, _) = brushes();
        // SAFETY: module handle for the window class; never freed.
        let instance: HINSTANCE = unsafe { GetModuleHandleW(None).ok()? }.into();
        REGISTER.call_once(|| {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: instance,
                lpszClassName: w!("FreefallSelection"),
                hbrBackground: key,
                ..Default::default()
            };
            // SAFETY: registers the class once for this process.
            unsafe {
                let _ = RegisterClassW(&wc);
            }
        });
        // SAFETY: creates our own hidden popup window.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                w!("FreefallSelection"),
                w!("Freefall"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )
        }
        .ok()?;
        // SAFETY: turns KEY transparent on the layered window.
        unsafe {
            let _ = SetLayeredWindowAttributes(hwnd, KEY, 0, LWA_COLORKEY);
        }
        Some(Selection { hwnd, origin })
    }

    /// Resize the outline to cover `origin` to `to` and show it.
    pub fn grow(&self, to: (f64, f64)) {
        let (x1, y1) = (self.origin.0.min(to.0), self.origin.1.min(to.1));
        let (x2, y2) = (self.origin.0.max(to.0), self.origin.1.max(to.1));
        let (x, y) = (x1.round() as i32, y1.round() as i32);
        let (w, h) = ((x2 - x1).round() as i32, (y2 - y1).round() as i32);
        if w < 4 || h < 4 {
            return;
        }
        // SAFETY: our own window; paint synchronously so the box is visible
        // even without a message loop on this thread.
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = InvalidateRect(Some(self.hwnd), None, true);
            let _ = UpdateWindow(self.hwnd);
        }
    }
}

impl Drop for Selection {
    fn drop(&mut self) {
        // SAFETY: our own window, destroyed on the thread that created it.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
