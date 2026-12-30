//! Test target for OCR e2e: a static window rendering large dark text on white,
//! readable by Windows.Media.Ocr.

use std::mem::zeroed;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const W: i32 = 900;
const H: i32 = 360;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn paint(hwnd: HWND) {
    unsafe {
        let mut ps: PAINTSTRUCT = zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        let white = GetStockObject(WHITE_BRUSH);
        let rc = RECT { left: 0, top: 0, right: W, bottom: H };
        FillRect(hdc, &rc, white as HBRUSH);
        SetBkMode(hdc, TRANSPARENT as i32);
        SetTextColor(hdc, 0x00141414); // RGB(20,20,20)

        // OCR_TARGET_PX=14 renders dense small UI-like text (for encoder quality
        // probes); the default 48px two-line layout is the OCR e2e target.
        let px: i32 = std::env::var("OCR_TARGET_PX")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(48);
        let small = px <= 20;
        let face = wide("Microsoft YaHei UI");
        let font = CreateFontW(
            -px,
            0,
            0,
            0,
            if small { 400 } else { 700 },
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            ANTIALIASED_QUALITY as u32,
            (DEFAULT_PITCH | FF_DONTCARE) as u32,
            face.as_ptr(),
        );
        let old = SelectObject(hdc, font as HGDIOBJ);

        if small {
            let lines = [
                "这是一段用于测试录屏清晰度的小号界面文字：截屏与录制工具应当保留细笔画与抗锯齿边缘。",
                "The quick brown fox jumps over the lazy dog 0123456789 — crisp UI text needs enough bitrate.",
                "设置中心 · 功能设置 · 录屏 · 鼠标穿透 · 帧率 20 · 编码器 software · 画质优先",
                "中文标点：，。！？；：“”‘’（）【】《》——……  中英混排 SnowShot v0.4.0 (H.264 High)",
            ];
            let mut y = 18;
            let line_h = px + 12;
            let mut k = 0usize;
            while y + line_h <= H - 8 {
                let line = lines[k % lines.len()];
                let w = wide(line);
                let mut r = RECT { left: 20, top: y, right: W - 12, bottom: y + line_h };
                DrawTextW(
                    hdc,
                    w.as_ptr(),
                    (w.len() - 1) as i32,
                    &mut r,
                    DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                );
                y += line_h;
                k += 1;
            }
        } else {
            let lines = ["你好，世界！Hello SnowShot", "OCR 文字识别测试 2026"];
            let mut y = 60;
            for line in lines {
                let w = wide(line);
                let mut r = RECT { left: 48, top: y, right: W - 20, bottom: y + 90 };
                DrawTextW(
                    hdc,
                    w.as_ptr(),
                    (w.len() - 1) as i32,
                    &mut r,
                    DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX,
                );
                y += 110;
            }
        }
        SelectObject(hdc, old);
        DeleteObject(font as HGDIOBJ);
        EndPaint(hwnd, &ps);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(hwnd);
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
    unsafe {
        let hinstance = GetModuleHandleW(null_mut());
        let cls = wide("SnowShotOcrTarget");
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
        let title = wide("SnowShot OCR Target");
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            cls.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            100,
            100,
            W,
            H,
            null_mut(),
            null_mut(),
            hinstance,
            null_mut(),
        );
        if hwnd.is_null() {
            eprintln!("failed to create ocr target window");
            std::process::exit(1);
        }
        SetWindowPos(hwnd, HWND_TOPMOST, 100, 100, W, H, SWP_SHOWWINDOW);
        println!("ocr_target ready at (100,100) {}x{}", W, H);
        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
