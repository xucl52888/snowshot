//! Static image target for encoder quality probes: shows a PNG 1:1 in a
//! topmost borderless window at a fixed screen position.
//!
//!   image_target <image.png> [x] [y]

use std::ffi::c_void;
use std::mem::zeroed;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicI32, Ordering};

use tiny_skia::Pixmap;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

struct Img {
    w: i32,
    h: i32,
    bgra: Vec<u8>,
}

/// Vertical scroll offset used when TARGET_SCROLL=1 (px, wraps around).
static SCROLL_Y: AtomicI32 = AtomicI32::new(0);
const SCROLL_STEP: i32 = 12;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn paint(hwnd: HWND, img: &Img) {
    unsafe {
        let mut ps: PAINTSTRUCT = zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: img.w,
                biHeight: -img.h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: (img.w * img.h * 4) as u32,
                ..zeroed()
            },
            bmiColors: [zeroed(); 1],
        };
        let off = SCROLL_Y.load(Ordering::Relaxed).clamp(0, img.h - 1);
        let src = img.bgra.as_ptr() as *const c_void;
        // Top part: rows [off..h) drawn at y=0.
        let h1 = img.h - off;
        StretchDIBits(
            hdc, 0, 0, img.w, h1, 0, off, img.w, h1, src, &bmi, DIB_RGB_COLORS, SRCCOPY,
        );
        if off > 0 {
            // Wrapped bottom part: rows [0..off) drawn at y=h1.
            StretchDIBits(
                hdc, 0, h1, img.w, off, 0, 0, img.w, off, src, &bmi, DIB_RGB_COLORS, SRCCOPY,
            );
        }
        EndPaint(hwnd, &ps);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let img = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Img;
            if !img.is_null() {
                paint(hwnd, &*img);
            }
            0
        }
        WM_TIMER => {
            let img = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Img;
            if !img.is_null() {
                let h = (*img).h;
                let mut v = SCROLL_Y.load(Ordering::Relaxed) + SCROLL_STEP;
                if v >= h {
                    v = 0;
                }
                SCROLL_Y.store(v, Ordering::Relaxed);
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = args.first().expect("usage: image_target <image.png> [x] [y]");
    let x: i32 = args.get(1).and_then(|v| v.parse().ok()).unwrap_or(100);
    let y: i32 = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(100);
    let data = std::fs::read(path).expect("read png");
    let pix = Pixmap::decode_png(&data).expect("decode png");
    let (w, h) = (pix.width() as i32, pix.height() as i32);
    let mut bgra = vec![0u8; (w * h * 4) as usize];
    for (dst, src) in bgra.chunks_exact_mut(4).zip(pix.data().chunks_exact(4)) {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = 255;
    }
    let img = Box::leak(Box::new(Img { w, h, bgra }));

    unsafe {
        let hinstance = GetModuleHandleW(null_mut());
        let cls = wide("RustShotImageTarget");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: GetStockObject(BLACK_BRUSH) as HBRUSH,
            lpszMenuName: std::ptr::null(),
            lpszClassName: cls.as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&wc);
        let title = wide("ImageTarget");
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            cls.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            x,
            y,
            w,
            h,
            null_mut(),
            null_mut(),
            hinstance,
            null_mut(),
        );
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, img as *const Img as isize);
        SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_SHOWWINDOW);
        if std::env::var("TARGET_SCROLL").is_ok() {
            SetTimer(hwnd, 1, 100, None);
        }
        println!("image_target ready at ({x},{y}) {w}x{h}");
        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
