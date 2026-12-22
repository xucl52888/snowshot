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

        let face = wide("Microsoft YaHei UI");
        let font = CreateFontW(
            -48,
            0,
            0,
            0,
            700,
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

        let lines = ["你好，世界！Hello RustShot", "OCR 文字识别测试 2026"];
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
        let cls = wide("RustShotOcrTarget");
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
        let title = wide("RustShot OCR Target");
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
