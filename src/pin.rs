//! Pinned image windows (贴图): borderless, always-on-top popups that display
//! a captured image. Drag to move, wheel to zoom, double-click / × / Esc to
//! close, right-click for copy & save-as.

use std::cell::RefCell;
use std::mem::zeroed;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use tiny_skia::Pixmap;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::Dialogs::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE, VK_RETURN};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::capture;
use crate::geom::IRect;
use crate::overlay::present_pixmap;
use crate::render;

const PIN_CLASS: &str = "RustShotPin";
const PIN_TITLE: &str = "RustShot Pin";
const MIN_SCALE: f32 = 0.1;
const MAX_SCALE: f32 = 8.0;
const BADGE: i32 = 24;
const BADGE_MARGIN: i32 = 5;

const MENU_COPY: usize = 1;
const MENU_SAVE_AS: usize = 2;
const MENU_CLOSE: usize = 3;

thread_local! {
    static PINS: RefCell<Vec<Pin>> = const { RefCell::new(Vec::new()) };
}

static CLASS_NAME: OnceLock<Vec<u16>> = OnceLock::new();

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct Pin {
    hwnd: HWND,
    image: Pixmap,
    scale: f32,
    w: i32,
    h: i32,
    frame: Pixmap,
    present: Vec<u8>,
    dragging: bool,
    drag_cursor: (i32, i32),
    drag_win: (i32, i32),
    hover_close: bool,
}

/// Number of pin windows currently on screen (used to keep CLI mode alive).
pub fn count() -> usize {
    PINS.with(|p| p.borrow().len())
}

/// Close every pin window (used when the tray controller exits).
pub fn close_all() {
    let hwnds: Vec<HWND> = PINS.with(|p| p.borrow().iter().map(|x| x.hwnd).collect());
    for h in hwnds {
        unsafe {
            DestroyWindow(h);
        }
    }
}

fn class_name() -> &'static [u16] {
    CLASS_NAME.get_or_init(|| wide(PIN_CLASS)).as_slice()
}

fn register_class() -> bool {
    unsafe {
        let hinstance = GetModuleHandleW(null_mut());
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DROPSHADOW | CS_DBLCLKS,
            lpfnWndProc: Some(pin_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_SIZEALL),
            hbrBackground: null_mut(),
            lpszMenuName: null_mut(),
            lpszClassName: class_name().as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&wc) != 0
    }
}

fn work_area() -> IRect {
    unsafe {
        let mut rc: RECT = zeroed();
        if SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut rc as *mut _ as *mut _, 0) != 0 {
            return IRect::new(rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top);
        }
    }
    IRect::new(0, 0, 1280, 720)
}

/// Show `image` in a pinned window whose top-left corner tries to be `(x, y)`.
pub fn open(image: Pixmap, x: i32, y: i32) {
    if image.width() == 0 || image.height() == 0 {
        return;
    }
    register_class();
    let work = work_area();
    let iw = image.width() as f32;
    let ih = image.height() as f32;
    // Fit oversized captures into the work area, never upscale on open.
    let fit = (work.w as f32 * 0.92 / iw).min(work.h as f32 * 0.92 / ih).min(1.0);
    let scale = fit.clamp(MIN_SCALE, MAX_SCALE);
    let w = (iw * scale).round().max(1.0) as i32;
    let h = (ih * scale).round().max(1.0) as i32;
    let ax = x.clamp(work.x, (work.right() - w).max(work.x));
    let ay = y.clamp(work.y, (work.bottom() - h).max(work.y));

    let hwnd = unsafe {
        let hinstance = GetModuleHandleW(null_mut());
        let title = wide(PIN_TITLE);
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class_name().as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            ax,
            ay,
            w,
            h,
            null_mut(),
            null_mut(),
            hinstance,
            null_mut(),
        )
    };
    if hwnd.is_null() {
        crate::log("pin: CreateWindowExW failed");
        return;
    }
    let Some(frame) = Pixmap::new(w as u32, h as u32) else {
        unsafe {
            DestroyWindow(hwnd);
        }
        return;
    };

    PINS.with(|p| {
        p.borrow_mut().push(Pin {
            hwnd,
            image,
            scale,
            w,
            h,
            frame,
            present: Vec::new(),
            dragging: false,
            drag_cursor: (0, 0),
            drag_win: (0, 0),
            hover_close: false,
        });
    });
    unsafe {
        SetWindowPos(hwnd, HWND_TOPMOST, ax, ay, w, h, SWP_SHOWWINDOW);
        SetForegroundWindow(hwnd);
    }
    PINS.with(|p| {
        if let Some(pin) = p.borrow_mut().iter_mut().find(|p| p.hwnd == hwnd) {
            render_pin(pin);
        }
    });
    crate::log(&format!("pin open {}x{} scale {:.2} at ({},{})", w, h, scale, ax, ay));
}

fn render_pin(pin: &mut Pin) {
    let (w, h) = (pin.w, pin.h);
    if pin.frame.width() as i32 != w || pin.frame.height() as i32 != h {
        let Some(f) = Pixmap::new(w as u32, h as u32) else {
            return;
        };
        pin.frame = f;
    }
    if w == pin.image.width() as i32 && h == pin.image.height() as i32 {
        render::copy_pixmap(&mut pin.frame, &pin.image);
    } else if let Some(scaled) = render::scale_pixmap(&pin.image, w as u32, h as u32) {
        render::copy_pixmap(&mut pin.frame, &scaled);
    }
    // 1px accent border so the pin reads as a separate object on any background.
    render::stroke_round_rect(
        &mut pin.frame,
        0.5,
        0.5,
        w as f32 - 1.0,
        h as f32 - 1.0,
        0.0,
        1.0,
        [47, 155, 255, 210],
    );
    // Close badge (top-right), highlighted on hover.
    let bx = (w - BADGE - BADGE_MARGIN) as f32;
    let by = BADGE_MARGIN as f32;
    let bg = if pin.hover_close {
        [235, 70, 60, 235]
    } else {
        [20, 21, 26, 190]
    };
    render::fill_round_rect(&mut pin.frame, bx, by, BADGE as f32, BADGE as f32, 7.0, bg);
    let cx = bx + BADGE as f32 / 2.0;
    let cy = by + BADGE as f32 / 2.0;
    let r = 5.5;
    draw_x(&mut pin.frame, cx, cy, r, [255, 255, 255, 240]);
    present_pixmap(pin.hwnd, &pin.frame, &mut pin.present);
}

fn draw_x(pix: &mut Pixmap, cx: f32, cy: f32, r: f32, color: [u8; 4]) {
    // tiny diagonal strokes using 2px thick lines drawn as thin rotated rects.
    let pts = [
        ((cx - r, cy - r), (cx + r, cy + r)),
        ((cx + r, cy - r), (cx - r, cy + r)),
    ];
    for ((x0, y0), (x1, y1)) in pts {
        let steps = 12;
        for i in 0..=steps {
            let t = i as f32 / steps as f32;
            let x = x0 + (x1 - x0) * t;
            let y = y0 + (y1 - y0) * t;
            render::fill_round_rect(pix, x - 1.0, y - 1.0, 2.0, 2.0, 1.0, color);
        }
    }
}

fn in_close_badge(pin: &Pin, x: i32, y: i32) -> bool {
    let bx = pin.w - BADGE - BADGE_MARGIN;
    let by = BADGE_MARGIN;
    x >= bx && x < bx + BADGE && y >= by && y < by + BADGE
}

fn apply_zoom(pin: &mut Pin, new_scale: f32) {
    let s = new_scale.clamp(MIN_SCALE, MAX_SCALE);
    let nw = (pin.image.width() as f32 * s).round().max(1.0) as i32;
    let nh = (pin.image.height() as f32 * s).round().max(1.0) as i32;
    if nw == pin.w && nh == pin.h {
        return;
    }
    unsafe {
        let mut rc: RECT = zeroed();
        GetWindowRect(pin.hwnd, &mut rc);
        let cx = (rc.left + rc.right) / 2;
        let cy = (rc.top + rc.bottom) / 2;
        pin.scale = s;
        pin.w = nw;
        pin.h = nh;
        SetWindowPos(pin.hwnd, HWND_TOPMOST, cx - nw / 2, cy - nh / 2, nw, nh, SWP_NOACTIVATE);
    }
    render_pin(pin);
}

fn save_as_dialog(hwnd: HWND, image: &Pixmap) {
    unsafe {
        let mut file = vec![0u16; 1024];
        let default_name = format!("{}.png", capture::timestamp_name());
        for (i, u) in default_name.encode_utf16().enumerate() {
            if i + 1 < file.len() {
                file[i] = u;
            }
        }
        let filter: Vec<u16> = "PNG 图片\0*.png\0所有文件\0*.*\0\0"
            .encode_utf16()
            .collect();
        let title = wide("另存为");
        let mut ofn: OPENFILENAMEW = zeroed();
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.hwndOwner = hwnd;
        ofn.lpstrFilter = filter.as_ptr();
        ofn.nFilterIndex = 1;
        ofn.lpstrFile = file.as_mut_ptr();
        ofn.nMaxFile = file.len() as u32;
        ofn.lpstrTitle = title.as_ptr();
        ofn.Flags = OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_EXPLORER | OFN_NOCHANGEDIR;
        if GetSaveFileNameW(&mut ofn) != 0 {
            let end = file.iter().position(|&u| u == 0).unwrap_or(0);
            let mut path = std::path::PathBuf::from(String::from_utf16_lossy(&file[..end]));
            if path.extension().is_none() {
                path.set_extension("png");
            }
            match capture::save_png_to(image, &path) {
                Ok(()) => crate::log(&format!("pin saved {}", path.display())),
                Err(e) => crate::log(&format!("pin save failed: {e}")),
            }
        }
    }
}

/// Show the context menu; returns true when the pin should be closed.
fn show_menu(pin: &mut Pin) -> bool {
    unsafe {
        let hmenu = CreatePopupMenu();
        if hmenu.is_null() {
            return false;
        }
        let items = [
            (MENU_COPY, wide("复制图片")),
            (MENU_SAVE_AS, wide("另存为...")),
            (MENU_CLOSE, wide("关闭")),
        ];
        for (id, label) in &items {
            AppendMenuW(hmenu, MF_STRING, *id, label.as_ptr());
        }
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        // Required so the popup menu dismisses correctly for a foreground-less window.
        SetForegroundWindow(pin.hwnd);
        let cmd = TrackPopupMenu(
            hmenu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_LEFTALIGN,
            pt.x,
            pt.y,
            0,
            pin.hwnd,
            null(),
        ) as usize;
        PostMessageW(pin.hwnd, WM_NULL, 0, 0);
        DestroyMenu(hmenu);
        match cmd {
            MENU_COPY => {
                let (w, h) = (pin.image.width() as i32, pin.image.height() as i32);
                if capture::copy_rgba_to_clipboard(w, h, pin.image.data()) {
                    crate::log("pin copied to clipboard");
                }
            }
            MENU_SAVE_AS => save_as_dialog(pin.hwnd, &pin.image),
            MENU_CLOSE => return true,
            _ => {}
        }
    }
    false
}

fn pt_from_lparam(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam & 0xFFFF) as u16 as i16 as i32;
    let y = ((lparam >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x, y)
}

unsafe extern "system" fn pin_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_DESTROY {
        PINS.with(|p| {
            if let Ok(mut pins) = p.try_borrow_mut() {
                pins.retain(|x| x.hwnd != hwnd);
            }
        });
        crate::log("pin closed");
        crate::cli_try_quit();
        return 0;
    }

    if msg == WM_SETCURSOR && (lparam & 0xFFFF) as u32 == HTCLIENT {
        let hover = PINS.with(|cell| {
            cell.try_borrow()
                .ok()
                .and_then(|pins| pins.iter().find(|p| p.hwnd == hwnd).map(|p| p.hover_close))
                .unwrap_or(false)
        });
        let cur = if hover { IDC_HAND } else { IDC_SIZEALL };
        SetCursor(LoadCursorW(null_mut(), cur));
        return 1;
    }

    let mut close_requested = false;
    let mut want_menu = false;
    PINS.with(|cell| {
        let Ok(mut pins) = cell.try_borrow_mut() else {
            return;
        };
        let Some(pin) = pins.iter_mut().find(|p| p.hwnd == hwnd) else {
            return;
        };
        match msg {
            WM_ERASEBKGND => {}
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = zeroed();
                BeginPaint(hwnd, &mut ps);
                render_pin(pin);
                EndPaint(hwnd, &ps);
            }
            WM_LBUTTONDOWN => {
                let (x, y) = pt_from_lparam(lparam);
                if in_close_badge(pin, x, y) {
                    close_requested = true;
                } else {
                    let mut pt = POINT { x: 0, y: 0 };
                    let mut rc: RECT = zeroed();
                    GetCursorPos(&mut pt);
                    GetWindowRect(hwnd, &mut rc);
                    pin.dragging = true;
                    pin.drag_cursor = (pt.x, pt.y);
                    pin.drag_win = (rc.left, rc.top);
                    SetCapture(hwnd);
                    SetForegroundWindow(hwnd);
                }
            }
            WM_MOUSEMOVE => {
                let (x, y) = pt_from_lparam(lparam);
                let hover = in_close_badge(pin, x, y);
                if hover != pin.hover_close {
                    pin.hover_close = hover;
                    if !pin.dragging {
                        render_pin(pin);
                    }
                }
                if pin.dragging {
                    let mut pt = POINT { x: 0, y: 0 };
                    GetCursorPos(&mut pt);
                    let nx = pin.drag_win.0 + (pt.x - pin.drag_cursor.0);
                    let ny = pin.drag_win.1 + (pt.y - pin.drag_cursor.1);
                    SetWindowPos(hwnd, HWND_TOPMOST, nx, ny, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
                }
            }
            WM_LBUTTONUP => {
                if pin.dragging {
                    pin.dragging = false;
                    ReleaseCapture();
                }
            }
            WM_LBUTTONDBLCLK => {
                close_requested = true;
            }
            WM_RBUTTONUP => {
                pin.dragging = false;
                want_menu = true;
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam >> 16) as u16 as i16) as f32 / 120.0;
                if delta != 0.0 {
                    apply_zoom(pin, pin.scale * 1.1_f32.powf(delta));
                }
            }
            WM_KEYDOWN => {
                let vk = wparam as u16;
                if vk == VK_ESCAPE || vk == VK_RETURN {
                    close_requested = true;
                }
            }
            WM_CLOSE => {
                close_requested = true;
            }
            _ => {}
        }
    });

    if close_requested {
        DestroyWindow(hwnd);
        return 0;
    }
    if want_menu {
        // Run the modal popup only after the state borrow has been released so
        // re-entrant messages (paint, destroy) can access the pin list safely.
        let close = PINS.with(|cell| {
            let Ok(mut pins) = cell.try_borrow_mut() else {
                return false;
            };
            match pins.iter_mut().find(|p| p.hwnd == hwnd) {
                Some(pin) => show_menu(pin),
                None => false,
            }
        });
        if close {
            DestroyWindow(hwnd);
            return 0;
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}
