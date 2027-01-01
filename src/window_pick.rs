//! Window pre-selection: finds the top-level window under the cursor so the
//! capture overlay can highlight it before the user clicks.
//!
//! The overlay itself is a topmost full-screen window, so `WindowFromPoint`
//! would always return the overlay. Instead we enumerate top-level windows in
//! z-order (top-most first) and pick the first visible, non-cloaked window
//! (from another process) whose bounds contain the cursor.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};

use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, GWL_EXSTYLE, WS_EX_TRANSPARENT,
};

use crate::geom::IRect;

/// Minimum side length (physical px) for a window to count as a target; also
/// filters out zero-size helper windows.
const MIN_SIDE: i32 = 8;

/// Shell windows that cover the desktop / taskbar and should never be picked.
const SKIP_CLASSES: [&str; 4] = [
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
];

/// Clip a screen-space rectangle to the overlay client area (`(ox, oy)` is the
/// virtual-screen origin, `(sw, sh)` the overlay size). Returns `None` when the
/// visible part is too small or off screen.
pub fn client_rect(
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    ox: i32,
    oy: i32,
    sw: i32,
    sh: i32,
) -> Option<IRect> {
    let x0 = (left - ox).clamp(0, sw);
    let y0 = (top - oy).clamp(0, sh);
    let x1 = (right - ox).clamp(0, sw);
    let y1 = (bottom - oy).clamp(0, sh);
    if x1 - x0 < MIN_SIDE || y1 - y0 < MIN_SIDE {
        None
    } else {
        Some(IRect::new(x0, y0, x1 - x0, y1 - y0))
    }
}

/// First rectangle in `candidates` (ordered top-most first) containing the
/// point. `IRect::contains` is half-open on the right/bottom edges.
pub fn pick_hover(candidates: &[IRect], px: i32, py: i32) -> Option<IRect> {
    candidates.iter().copied().find(|r| r.contains(px, py))
}

struct Collect {
    pid: u32,
    rects: Vec<RECT>,
}

fn is_skipped_class(hwnd: HWND) -> bool {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if n <= 0 {
        return false;
    }
    let name = String::from_utf16_lossy(&buf[..n as usize]);
    SKIP_CLASSES.iter().any(|c| *c == name)
}

unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> i32 {
    let ctx = &mut *(lparam as *mut Collect);
    if hwnd.is_null() || IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
        return 1;
    }
    // Windows of this process: the overlay itself, its controller and pins.
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == ctx.pid || pid == 0 {
        return 1;
    }
    // Click-through helper layers are never what the user means to capture.
    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
    if ex & (WS_EX_TRANSPARENT as u32) != 0 {
        return 1;
    }
    if is_skipped_class(hwnd) {
        return 1;
    }
    // Cloaked windows (other virtual desktops, suspended UWP apps) are invisible.
    let mut cloaked: u32 = 0;
    let hr = DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED as u32,
        &mut cloaked as *mut u32 as *mut c_void,
        size_of::<u32>() as u32,
    );
    if hr == 0 && cloaked != 0 {
        return 1;
    }
    // Prefer DWM's extended frame bounds (no invisible resize/shadow margins);
    // fall back to GetWindowRect when DWM has nothing for this window.
    let mut rc: RECT = zeroed();
    let hr = DwmGetWindowAttribute(
        hwnd,
        DWMWA_EXTENDED_FRAME_BOUNDS as u32,
        &mut rc as *mut RECT as *mut c_void,
        size_of::<RECT>() as u32,
    );
    if hr != 0 && GetWindowRect(hwnd, &mut rc) == 0 {
        return 1;
    }
    ctx.rects.push(rc);
    1
}

/// Top-level window under the screen-space point `(px, py)`, returned as an
/// overlay-client rectangle. `(ox, oy)` is the virtual-screen origin and
/// `(sw, sh)` the overlay size; both in physical pixels.
pub fn window_at(px: i32, py: i32, ox: i32, oy: i32, sw: i32, sh: i32) -> Option<IRect> {
    let mut ctx = Collect {
        pid: unsafe { GetCurrentProcessId() },
        rects: Vec::new(),
    };
    unsafe {
        EnumWindows(Some(enum_proc), &mut ctx as *mut Collect as LPARAM);
    }
    // Desktop / taskbar shell windows are filtered out by class in `enum_proc`,
    // so full-screen apps (maximized browser, video, games) stay selectable.
    let mut candidates = Vec::with_capacity(ctx.rects.len());
    for rc in &ctx.rects {
        if let Some(r) = client_rect(rc.left, rc.top, rc.right, rc.bottom, ox, oy, sw, sh) {
            candidates.push(r);
        }
    }
    let lx = (px - ox).clamp(0, (sw - 1).max(0));
    let ly = (py - oy).clamp(0, (sh - 1).max(0));
    pick_hover(&candidates, lx, ly)
}

/// Physical screen rectangle of the monitor containing (or nearest to) the
/// screen-space point `(px, py)`. Used by Ctrl+A "select current screen".
pub fn monitor_rect_at(px: i32, py: i32) -> Option<IRect> {
    unsafe {
        let hmon = MonitorFromPoint(POINT { x: px, y: py }, MONITOR_DEFAULTTONEAREST);
        if hmon.is_null() {
            return None;
        }
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(hmon, &mut mi) == 0 {
            return None;
        }
        let rc = mi.rcMonitor;
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        (w > 0 && h > 0).then(|| IRect::new(rc.left, rc.top, w, h))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_rect_clips_to_overlay_and_rejects_tiny_or_offscreen() {
        // Fully inside: offset by the virtual-screen origin.
        assert_eq!(
            client_rect(150, 120, 450, 320, 100, 100, 1000, 800),
            Some(IRect::new(50, 20, 300, 200))
        );
        // Partially off the left/top edges: clipped to the overlay.
        assert_eq!(
            client_rect(60, 80, 300, 200, 100, 100, 1000, 800),
            Some(IRect::new(0, 0, 200, 100))
        );
        // Partially off the right/bottom edges: clipped too.
        assert_eq!(
            client_rect(900, 700, 1400, 1200, 100, 100, 1000, 800),
            Some(IRect::new(800, 600, 200, 200))
        );
        // Completely off screen or thinner than the minimum side.
        assert_eq!(client_rect(0, 0, 90, 300, 100, 100, 1000, 800), None);
        assert_eq!(client_rect(200, 200, 205, 400, 100, 100, 1000, 800), None);
        assert_eq!(client_rect(5000, 5000, 5200, 5200, 100, 100, 1000, 800), None);
    }

    #[test]
    fn monitor_rect_is_a_sane_screen_rectangle() {
        // The runner always has a primary display; if the API fails we accept
        // None, but any returned rect must be a positive, on-screen rectangle.
        if let Some(m) = monitor_rect_at(0, 0) {
            assert!(m.w >= 640 && m.h >= 480, "monitor {m:?} too small");
            assert!(m.x <= 0 && m.y <= 0, "primary monitor should include origin");
        }
    }

    #[test]
    fn pick_hover_picks_topmost_candidate_containing_point() {
        let top = IRect::new(100, 100, 200, 100);
        let below = IRect::new(50, 50, 400, 400);
        let other = IRect::new(500, 500, 100, 100);
        let list = [top, below, other];
        // Inside the top window: the top one wins, not the bigger one below.
        assert_eq!(pick_hover(&list, 150, 150), Some(top));
        // Outside the top window but inside the lower one.
        assert_eq!(pick_hover(&list, 80, 80), Some(below));
        // Right/bottom edges are half-open: (300,300) leaves the top window
        // but still hits the larger one below; (450,450) leaves both.
        assert_eq!(pick_hover(&list, 300, 300), Some(below));
        assert_eq!(pick_hover(&list, 450, 450), None);
        assert_eq!(pick_hover(&list, 550, 550), Some(other));
        assert_eq!(pick_hover(&[], 10, 10), None);
    }
}
