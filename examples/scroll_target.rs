//! Test target for scrolling capture e2e: a borderless window showing a tall
//! procedurally generated document. WM_VSCROLL (SB_LINEDOWN/SB_LINEUP) scrolls by
//! 48px and repaints immediately. The content formula is deterministic so the
//! stitched result can be verified pixel-by-pixel (see examples/png_probe.rs).

use std::ffi::c_void;
use std::mem::zeroed;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicI32, Ordering};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const VIEW_W: usize = 640;
const VIEW_H: usize = 420;
const CONTENT_H: usize = 2400;
const LINE_STEP: i32 = 48;

static SCROLL_POS: AtomicI32 = AtomicI32::new(0);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Deterministic document pixel (RGB).
pub fn content_pixel(x: usize, y: usize) -> [u8; 3] {
    let band = (y / 60) % 4;
    let mut r = ((y * 255 / CONTENT_H) as u8).wrapping_add(if band == 2 { 120 } else { 0 });
    let mut g = ((x * 255 / VIEW_W) as u8 / 2) + (band as u8) * 40;
    let mut b = ((y / 3 + x / 5) % 200) as u8 + 30;
    if ((x / 7) + (y / 5)) % 6 == 0 {
        r /= 3;
        g /= 3;
        b /= 3;
    }
    if (x / 16 + y / 16) % 2 == 0 {
        b = b.wrapping_add(40);
    }
    [r, g, b]
}

fn paint(hwnd: HWND) {
    unsafe {
        let mut ps: PAINTSTRUCT = zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        let pos = SCROLL_POS.load(Ordering::SeqCst) as usize;
        let mut bgra = vec![0u8; VIEW_W * VIEW_H * 4];
        for vy in 0..VIEW_H {
            let y = pos + vy;
            for x in 0..VIEW_W {
                let i = (vy * VIEW_W + x) * 4;
                if y < CONTENT_H {
                    let [r, g, b] = content_pixel(x, y);
                    bgra[i] = b;
                    bgra[i + 1] = g;
                    bgra[i + 2] = r;
                }
                bgra[i + 3] = 255;
            }
        }
        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = VIEW_W as i32;
        bmi.bmiHeader.biHeight = -(VIEW_H as i32);
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;
        StretchDIBits(
            hdc,
            0,
            0,
            VIEW_W as i32,
            VIEW_H as i32,
            0,
            0,
            VIEW_W as i32,
            VIEW_H as i32,
            bgra.as_ptr() as *const c_void,
            &bmi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
        EndPaint(hwnd, &ps);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, _lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(hwnd);
            0
        }
        WM_VSCROLL => {
            let max = (CONTENT_H - VIEW_H) as i32;
            let mut pos = SCROLL_POS.load(Ordering::SeqCst);
            match (wparam & 0xFFFF) as u32 {
                x if x == SB_LINEDOWN as u32 => pos += LINE_STEP,
                x if x == SB_LINEUP as u32 => pos -= LINE_STEP,
                x if x == SB_PAGEDOWN as u32 => pos += VIEW_H as i32,
                x if x == SB_PAGEUP as u32 => pos -= VIEW_H as i32,
                _ => {}
            }
            let pos = pos.clamp(0, max);
            SCROLL_POS.store(pos, Ordering::SeqCst);
            InvalidateRect(hwnd, null_mut(), 0);
            UpdateWindow(hwnd);
            0
        }
        WM_MOUSEWHEEL => {
            // With SCROLL_TARGET_IGNORE_POSTED=1 only real (SendInput) wheel
            // input is accepted, simulating apps that drop posted messages.
            if std::env::var("SCROLL_TARGET_IGNORE_POSTED").is_ok() && GetMessageExtraInfo() == 0 {
                return 0;
            }
            // Negative delta (wheel down) scrolls the document down, like a real app.
            let delta = ((wparam >> 16) & 0xFFFF) as u16 as i16 as i32;
            let notches = -delta / 120;
            let max = (CONTENT_H - VIEW_H) as i32;
            let pos = (SCROLL_POS.load(Ordering::SeqCst) + notches * LINE_STEP).clamp(0, max);
            SCROLL_POS.store(pos, Ordering::SeqCst);
            InvalidateRect(hwnd, null_mut(), 0);
            UpdateWindow(hwnd);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, _lparam),
    }
}

fn main() {
    unsafe {
        let hinstance = GetModuleHandleW(null_mut());
        let cls = wide("RustShotScrollTarget");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszMenuName: null_mut(),
            lpszClassName: cls.as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&wc);
        let title = wide("RustShot Scroll Target");
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            cls.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            400,
            80,
            VIEW_W as i32,
            VIEW_H as i32,
            null_mut(),
            null_mut(),
            hinstance,
            null_mut(),
        );
        if hwnd.is_null() {
            eprintln!("failed to create scroll target window");
            std::process::exit(1);
        }
        SetWindowPos(hwnd, HWND_TOPMOST, 400, 80, VIEW_W as i32, VIEW_H as i32, SWP_SHOWWINDOW);
        println!(
            "scroll_target ready at (400,80) {}x{} content_h={} hwnd={:?}",
            VIEW_W, VIEW_H, CONTENT_H, hwnd
        );
        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
