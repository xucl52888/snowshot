//! RustShot — a tiny native screenshot tool (Windows, Rust, no WebView).
//!
//! Architecture:
//!   main.rs     controller window (hidden): single instance, tray, global hotkey
//!   overlay.rs  full-screen overlay session (selection, annotations, toolbar)
//!   render.rs   tiny-skia drawing: annotations, mask, chrome, toolbar icons
//!   capture.rs  GDI BitBlt capture, CF_DIB clipboard, PNG saving
//!   text.rs     GDI glyph rasterisation (CJK + IME friendly, cached)
//!   model.rs    annotation shapes + undo/redo store
//!   geom.rs     pure rectangle / handle geometry
//!   config.rs   %APPDATA%\RustShot\config.json

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod capture;
mod config;
mod geom;
mod model;
mod overlay;
mod render;
mod text;

use std::cell::Cell;
use std::fs::OpenOptions;
use std::io::Write;
use std::mem::zeroed;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use config::Config;

pub static CONFIG: OnceLock<Config> = OnceLock::new();

const CTRL_CLASS: &str = "RustShotController";
const CTRL_TITLE: &str = "RustShot";
const MUTEX_NAME: &str = "Local\\RustShot.SingleInstance.v1";

const WM_TRAY: u32 = WM_APP + 10;
const WM_TRIGGER: u32 = WM_APP + 11;
const HOTKEY_ID: i32 = 1;
const TRAY_ID: u32 = 1;
const MENU_CAPTURE: usize = 1;
const MENU_EXIT: usize = 2;

thread_local! {
    static CTRL_HWND: Cell<HWND> = const { Cell::new(null_mut()) };
    static TRAY_ON: Cell<bool> = const { Cell::new(false) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn ctrl_class_name() -> &'static [u16] {
    static NAME: OnceLock<Vec<u16>> = OnceLock::new();
    NAME.get_or_init(|| wide(CTRL_CLASS)).as_slice()
}

/// Append a line to `%APPDATA%\RustShot\rustshot.log`. Never panics.
pub fn log(msg: &str) {
    if cfg!(debug_assertions) {
        eprintln!("[rustshot] {msg}");
    }
    let dir = config::config_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join("rustshot.log");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{msg}");
    }
}

fn show_error(msg: &str) {
    let title = wide("RustShot");
    let text = wide(msg);
    unsafe {
        MessageBoxW(null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR);
    }
}

fn main() {
    unsafe {
        // Per-monitor-v2 DPI awareness so all coordinates are physical pixels.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let cfg = config::load();
    let _ = CONFIG.set(cfg.clone());
    log(&format!(
        "startup version {} hotkey={} copy={} save={}",
        env!("CARGO_PKG_VERSION"),
        cfg.hotkey,
        cfg.copy_to_clipboard,
        cfg.save_to_file
    ));

    // ---- Single instance: a second launch asks the running one to capture ----
    let mutex_name = wide(MUTEX_NAME);
    let mutex = unsafe { CreateMutexW(null(), 0, mutex_name.as_ptr()) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            let existing = FindWindowW(ctrl_class_name().as_ptr(), null());
            if !existing.is_null() {
                PostMessageW(existing, WM_TRIGGER, 0, 0);
            }
        }
        return;
    }

    let hwnd = create_controller_window();
    if hwnd.is_null() {
        show_error("无法创建控制窗口");
        return;
    }

    unsafe {
        // Global hotkey (F1 by default). Failure is non-fatal: tray click still works.
        if RegisterHotKey(hwnd, HOTKEY_ID, 0, cfg.hotkey_vk()) == 0 {
            log(&format!("RegisterHotKey failed for {}", cfg.hotkey));
        } else {
            log(&format!("hotkey registered: {}", cfg.hotkey));
        }
    }

    if !tray_add(hwnd, &cfg.hotkey) {
        log("tray_add failed");
    }

    // ---- Message loop ----
    unsafe {
        let mut msg: MSG = zeroed();
        loop {
            let r = GetMessageW(&mut msg, null_mut(), 0, 0);
            if r <= 0 {
                break;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        // Keep the single-instance mutex alive until the loop exits.
        if !mutex.is_null() {
            let _ = CloseHandle(mutex);
        }
    }
}

fn create_controller_window() -> HWND {
    unsafe {
        let hinstance = GetModuleHandleW(null());
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(ctrl_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: LoadIconW(null_mut(), IDI_APPLICATION),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: ctrl_class_name().as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&wc);
        let title = wide(CTRL_TITLE);
        let hwnd = CreateWindowExW(
            0,
            ctrl_class_name().as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinstance,
            null_mut(),
        );
        if !hwnd.is_null() {
            CTRL_HWND.with(|c| c.set(hwnd));
        }
        hwnd
    }
}

fn tray_add(hwnd: HWND, hotkey: &str) -> bool {
    unsafe {
        let mut nid: NOTIFYICONDATAW = zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_ID;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
        let tip: Vec<u16> = format!("RustShot · {hotkey} 截图").encode_utf16().collect();
        for (i, u) in tip.iter().take(127).enumerate() {
            nid.szTip[i] = *u;
        }
        let ok = Shell_NotifyIconW(NIM_ADD, &nid) != 0;
        TRAY_ON.with(|t| t.set(ok));
        ok
    }
}

fn tray_remove() {
    if !TRAY_ON.with(|t| t.replace(false)) {
        return;
    }
    unsafe {
        let hwnd = CTRL_HWND.with(|c| c.get());
        if hwnd.is_null() {
            return;
        }
        let mut nid: NOTIFYICONDATAW = zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_ID;
        Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn trigger_capture() {
    if overlay::is_open() {
        log("trigger ignored: overlay already open");
        return;
    }
    let scr = capture::virtual_screen();
    match capture::capture_screen(scr.x, scr.y, scr.w, scr.h) {
        Ok(rgba) => match render::pixmap_from_rgba(&rgba, scr.w as u32, scr.h as u32) {
            Some(pix) => {
                if let Err(e) = overlay::open(pix, scr.x, scr.y) {
                    log(&format!("overlay open failed: {e}"));
                    show_error(&e);
                }
            }
            None => {
                log("pixmap_from_rgba failed");
                show_error("抓屏数据无效");
            }
        },
        Err(e) => {
            log(&format!("capture failed: {e}"));
            show_error(&format!("抓屏失败: {e}"));
        }
    }
}

fn show_tray_menu(hwnd: HWND) {
    unsafe {
        let hmenu = CreatePopupMenu();
        if hmenu.is_null() {
            return;
        }
        let hotkey = CONFIG
            .get()
            .map(|c| c.hotkey.clone())
            .unwrap_or_else(|| "F1".to_string());
        let item_capture = wide(&format!("截图  ({hotkey})"));
        let item_exit = wide("退出");
        AppendMenuW(hmenu, MF_STRING, MENU_CAPTURE, item_capture.as_ptr());
        AppendMenuW(hmenu, MF_STRING, MENU_EXIT, item_exit.as_ptr());
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            hmenu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_LEFTALIGN,
            pt.x,
            pt.y,
            0,
            hwnd,
            null(),
        ) as usize;
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(hmenu);
        if cmd == MENU_CAPTURE {
            trigger_capture();
        } else if cmd == MENU_EXIT {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        }
    }
}

unsafe extern "system" fn ctrl_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_HOTKEY => {
            if wparam as i32 == HOTKEY_ID {
                trigger_capture();
            }
            0
        }
        WM_TRIGGER => {
            trigger_capture();
            0
        }
        WM_TRAY => {
            let ev = lparam as u32;
            if ev == WM_LBUTTONUP {
                trigger_capture();
            } else if ev == WM_RBUTTONUP {
                show_tray_menu(hwnd);
            }
            0
        }
        WM_CLOSE => {
            tray_remove();
            UnregisterHotKey(hwnd, HOTKEY_ID);
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            log("controller destroyed, quit");
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
