//! SnowShot — a tiny native screenshot tool (Windows, Rust, no WebView).
//!
//! Architecture:
//!   main.rs     controller (hidden window): tray, global hotkey, CLI dispatch
//!   cli.rs      command-line parsing, exit codes, process-wide run options
//!   overlay.rs  full-screen overlay session (selection, annotations, toolbar)
//!   scroll.rs   scrolling (long) screenshot: stitcher + floating control bar
//!   record.rs   screen recording (video only): GDI capture + Media Foundation H.264/MP4 or GIF
//!   gif.rs      dependency-free animated GIF89a encoder (median cut, frame diff, LZW)
//!   ocr.rs      Windows.Media.Ocr recognition, result window, text delivery
//!   deliver.rs  shared image delivery: clipboard / PNG / history / pin
//!   pin.rs      pinned image windows (贴图): drag / zoom / copy / save-as
//!   history.rs  recent captures index + tray submenu source
//!   render.rs   tiny-skia drawing: annotations, mask, chrome, toolbar icons
//!   capture.rs  GDI BitBlt capture, CF_DIB clipboard, PNG saving
//!   text.rs     GDI glyph rasterisation (CJK + IME friendly, cached)
//!   model.rs    annotation shapes + snapshot undo/redo store
//!   geom.rs     pure rectangle / handle geometry
//!   config.rs   %APPDATA%\SnowShot\config.json

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod capture;
mod cli;
mod config;
mod cursor;
mod deliver;
mod geom;
mod gif;
mod history;
mod model;
mod ocr;
mod overlay;
mod pin;
mod record;
mod render;
mod scroll;
mod text;
mod theme;
mod window_pick;

use std::cell::Cell;
use std::fs::OpenOptions;
use std::io::Write;
use std::mem::zeroed;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, ShellExecuteW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO,
    NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use config::Config;

pub static CONFIG: OnceLock<Config> = OnceLock::new();
static RUN: OnceLock<cli::RunOptions> = OnceLock::new();
/// Exit code waiting to be delivered once all pin windows are closed; -1 = none.
static CLI_PENDING: AtomicI32 = AtomicI32::new(-1);

const CTRL_CLASS: &str = "SnowShotController";
const CTRL_TITLE: &str = "SnowShot";
const MUTEX_NAME: &str = "Local\\SnowShot.SingleInstance.v1";

const WM_TRAY: u32 = WM_APP + 10;
const WM_TRIGGER: u32 = WM_APP + 11;
const HOTKEY_ID: i32 = 1;
const TRAY_ID: u32 = 1;
const MENU_CAPTURE: usize = 1;
const MENU_SCROLL: usize = 2;
const MENU_RECORD: usize = 3;
const MENU_EXIT: usize = 4;
const MENU_HISTORY_DIR: usize = 5;
const MENU_RECORD_GIF: usize = 6;
const MENU_HISTORY_BASE: usize = 100;
const HISTORY_MENU_MAX: usize = 12;

thread_local! {
    static CTRL_HWND: Cell<HWND> = const { Cell::new(null_mut()) };
    static TRAY_ON: Cell<bool> = const { Cell::new(false) };
    static TRAY_SCROLL_REQ: Cell<bool> = const { Cell::new(false) };
    static TRAY_RECORD_REQ: Cell<bool> = const { Cell::new(false) };
    static TRAY_GIF_REQ: Cell<bool> = const { Cell::new(false) };
}

/// True once when the tray menu asked for screen recording; consumed by the
/// next overlay session so its selection hands over to `record::start`.
pub fn take_tray_record_request() -> bool {
    TRAY_RECORD_REQ.with(|c| c.replace(false))
}

/// True once when the tray menu asked for a GIF recording; consumed together
/// with the record request by the next overlay session.
pub fn take_tray_gif_request() -> bool {
    TRAY_GIF_REQ.with(|c| c.replace(false))
}

/// True once when the tray menu asked for a scrolling capture; consumed by the
/// next overlay session so its selection hands over to `scroll::start`.
pub fn take_tray_scroll_request() -> bool {
    TRAY_SCROLL_REQ.with(|c| c.replace(false))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn ctrl_class_name() -> &'static [u16] {
    static NAME: OnceLock<Vec<u16>> = OnceLock::new();
    NAME.get_or_init(|| wide(CTRL_CLASS)).as_slice()
}

/// Hidden controller window: a valid modal-dialog owner for tray/GUI flows.
pub fn controller_hwnd() -> HWND {
    CTRL_HWND.with(|c| c.get())
}

/// Process-wide run options (tray defaults when unset).
pub fn run_opts() -> cli::RunOptions {
    RUN.get().cloned().unwrap_or_default()
}

/// Called when a CLI capture finished with `code`. If pin windows are still
/// open the quit is deferred until the last pin closes.
pub fn cli_finished(code: i32) {
    CLI_PENDING.store(code, Ordering::SeqCst);
    cli_try_quit();
}

/// Quit the message loop with the pending exit code once no pin is on screen.
pub fn cli_try_quit() {
    if !run_opts().cli {
        return;
    }
    let code = CLI_PENDING.load(Ordering::SeqCst);
    if code < 0 || pin::count() > 0 {
        return;
    }
    unsafe {
        PostQuitMessage(code);
    }
}

/// Append a line to `%APPDATA%\SnowShot\snowshot.log`. Never panics.
pub fn log(msg: &str) {
    if cfg!(debug_assertions) {
        eprintln!("[snowshot] {msg}");
    }
    let dir = config::config_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join("snowshot.log");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{msg}");
    }
}

pub fn show_error(msg: &str) {
    let title = wide("SnowShot");
    let text = wide(msg);
    unsafe {
        MessageBoxW(null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR);
    }
}

/// Report an error to the log and to whichever UI is appropriate: stderr in
/// CLI mode (never a blocking message box for host processes), MessageBox in tray mode.
fn report_error(msg: &str) {
    log(&format!("error: {msg}"));
    if run_opts().cli {
        eprintln!("snowshot: {msg}");
    } else {
        show_error(msg);
    }
}

fn main() {
    unsafe {
        // Per-monitor-v2 DPI awareness so all coordinates are physical pixels.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.is_empty() {
        std::process::exit(run_cli(&args));
    }
    run_tray();
}

// ---------------------------------------------------------------------------
// CLI mode
// ---------------------------------------------------------------------------

fn run_cli(args: &[String]) -> i32 {
    unsafe {
        // Release builds are GUI-subsystem; attach to the parent console so
        // --help and error messages are visible when launched from cmd/PowerShell.
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
    let opts = match cli::parse(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("snowshot: {e}\n\n{}", cli::usage());
            return cli::EXIT_USAGE;
        }
    };
    if opts.help {
        println!("{}", cli::usage());
        return cli::EXIT_OK;
    }
    if opts.version {
        println!("snowshot {}", env!("CARGO_PKG_VERSION"));
        return cli::EXIT_OK;
    }

    let cfg = config::load();
    let _ = CONFIG.set(cfg.clone());
    let _ = RUN.set(cli::RunOptions::from(&opts));
    log(&format!(
        "cli start version {} mode={:?} output={:?} copy={:?} save={:?} pin={}",
        env!("CARGO_PKG_VERSION"),
        opts.mode,
        opts.output,
        opts.copy,
        opts.save,
        opts.pin
    ));

    match opts.mode {
        cli::Mode::Fullscreen | cli::Mode::Primary => {
            let scr = if opts.mode == cli::Mode::Primary {
                capture::primary_screen()
            } else {
                capture::virtual_screen()
            };
            let code = capture_once(scr, &cfg, &opts);
            cli_finished(code);
            if pin::count() > 0 {
                run_message_loop()
            } else {
                code
            }
        }
        cli::Mode::Region | cli::Mode::Scroll | cli::Mode::Record => {
            // Scroll / record modes select a region in the overlay, which then hands
            // over to the scrolling capture / recorder session; both report through cli_finished().
            if !trigger_capture() {
                return cli::EXIT_FAILED;
            }
            run_message_loop()
        }
    }
}

/// Non-interactive capture for `--fullscreen` / `--primary`.
fn capture_once(scr: capture::Screen, cfg: &Config, opts: &cli::CliOptions) -> i32 {
    let rgba = match capture::capture_screen(scr.x, scr.y, scr.w, scr.h) {
        Ok(v) => v,
        Err(e) => {
            report_error(&format!("抓屏失败: {e}"));
            return cli::EXIT_FAILED;
        }
    };
    let Some(pix) = render::pixmap_from_rgba(&rgba, scr.w as u32, scr.h as u32) else {
        report_error("抓屏数据无效");
        return cli::EXIT_FAILED;
    };
    let (w, h) = (pix.width() as i32, pix.height() as i32);

    if opts.ocr {
        let run = cli::RunOptions::from(opts);
        return match ocr::recognize(pix.data(), pix.width(), pix.height()) {
            Ok(out) => {
                let chars = out.text.chars().count();
                log(&format!(
                    "ocr ok lang={} lines={} chars={}",
                    out.lang, out.lines, chars
                ));
                match ocr::deliver_text(&out.text, cfg, &run) {
                    Ok(()) => cli::EXIT_OK,
                    Err(e) => {
                        report_error(&e);
                        cli::EXIT_FAILED
                    }
                }
            }
            Err(e) => {
                report_error(&e);
                cli::EXIT_FAILED
            }
        };
    }

    let mut ok = true;

    if opts.copy.unwrap_or(cfg.copy_to_clipboard) {
        if capture::copy_rgba_to_clipboard(w, h, pix.data()) {
            log(&format!("clipboard ok {}x{}", w, h));
        } else {
            report_error("写入剪贴板失败");
            ok = false;
        }
    }

    if let Some(path) = opts.output.as_ref() {
        match capture::save_png_to(&pix, path) {
            Ok(()) => log(&format!("saved {}", path.display())),
            Err(e) => {
                report_error(&e);
                ok = false;
            }
        }
    } else if opts.save.unwrap_or(cfg.save_to_file) {
        match capture::save_png(&pix, &cfg.resolve_save_dir()) {
            Ok(path) => log(&format!("saved {}", path.display())),
            Err(e) => {
                report_error(&e);
                ok = false;
            }
        }
    }

    if opts.pin {
        pin::open(pix, scr.x + 40, scr.y + 40);
    }

    log(&format!("capture done {}x{} ok={}", w, h, ok));
    if ok {
        cli::EXIT_OK
    } else {
        cli::EXIT_FAILED
    }
}

/// Dispatch messages until WM_QUIT; returns the quit code passed to PostQuitMessage.
fn run_message_loop() -> i32 {
    unsafe {
        let mut msg: MSG = zeroed();
        loop {
            let r = GetMessageW(&mut msg, null_mut(), 0, 0);
            if r == 0 {
                return msg.wParam as i32;
            }
            if r < 0 {
                return cli::EXIT_FAILED;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

// ---------------------------------------------------------------------------
// Tray mode (resident controller)
// ---------------------------------------------------------------------------

fn run_tray() {
    let cfg = config::load();
    let _ = CONFIG.set(cfg.clone());
    let _ = RUN.set(cli::RunOptions::default());
    log(&format!(
        "startup version {} hotkey={} copy={} save={} history_limit={}",
        env!("CARGO_PKG_VERSION"),
        cfg.hotkey,
        cfg.copy_to_clipboard,
        cfg.save_to_file,
        cfg.history_limit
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
        let tip: Vec<u16> = format!("SnowShot · {hotkey} 截图").encode_utf16().collect();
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

fn trigger_capture() -> bool {
    if overlay::is_open() {
        log("trigger ignored: overlay already open");
        return false;
    }
    let scr = capture::virtual_screen();
    match capture::capture_screen(scr.x, scr.y, scr.w, scr.h) {
        Ok(rgba) => match render::pixmap_from_rgba(&rgba, scr.w as u32, scr.h as u32) {
            Some(pix) => match overlay::open(pix, scr.x, scr.y) {
                Ok(()) => true,
                Err(e) => {
                    report_error(&e);
                    false
                }
            },
            None => {
                report_error("抓屏数据无效");
                false
            }
        },
        Err(e) => {
            report_error(&format!("抓屏失败: {e}"));
            false
        }
    }
}

fn open_history_folder() {
    let dir = history::history_dir();
    let _ = std::fs::create_dir_all(&dir);
    let op = wide("open");
    let target = wide(&dir.to_string_lossy());
    unsafe {
        ShellExecuteW(null_mut(), op.as_ptr(), target.as_ptr(), null(), null(), SW_SHOWNORMAL);
    }
}

fn copy_history_to_clipboard(path: &str) {
    match tiny_skia::Pixmap::load_png(Path::new(path)) {
        Ok(pix) => {
            let ok = capture::copy_rgba_to_clipboard(
                pix.width() as i32,
                pix.height() as i32,
                pix.data(),
            );
            log(&format!("history copy {} -> {}", path, ok));
        }
        Err(e) => log(&format!("history load failed {}: {e}", path)),
    }
}

/// Show a tray balloon notification (ignored when the tray icon is not active,
/// e.g. CLI runs). Text is truncated to the NOTIFYICONDATAW limits.
pub fn tray_notify(title: &str, text: &str) {
    if !TRAY_ON.with(|t| t.get()) {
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
        nid.uFlags = NIF_INFO;
        nid.dwInfoFlags = NIIF_INFO;
        for (i, u) in title.encode_utf16().take(63).enumerate() {
            nid.szInfoTitle[i] = u;
        }
        for (i, u) in text.encode_utf16().take(255).enumerate() {
            nid.szInfo[i] = u;
        }
        Shell_NotifyIconW(NIM_MODIFY, &nid);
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
        let item_scroll = wide("长截图（选区后滚动自动拼接）");
        let item_record = wide("录屏（选区后开始，无声音）");
        let item_gif = wide("录制 GIF（选区后开始）");
        let item_exit = wide("退出");
        AppendMenuW(hmenu, MF_STRING, MENU_CAPTURE, item_capture.as_ptr());
        AppendMenuW(hmenu, MF_STRING, MENU_SCROLL, item_scroll.as_ptr());
        AppendMenuW(hmenu, MF_STRING, MENU_RECORD, item_record.as_ptr());
        AppendMenuW(hmenu, MF_STRING, MENU_RECORD_GIF, item_gif.as_ptr());

        // ---- Recent captures submenu ----
        let entries = history::list();
        let existing: Vec<&history::HistoryEntry> = entries
            .iter()
            .filter(|e| Path::new(&e.path).exists())
            .take(HISTORY_MENU_MAX)
            .collect();
        let sub = CreatePopupMenu();
        if sub.is_null() {
            return;
        }
        if existing.is_empty() {
            let empty = wide("暂无记录");
            AppendMenuW(sub, MF_STRING | MF_GRAYED, 0, empty.as_ptr());
        } else {
            for (i, e) in existing.iter().enumerate() {
                let label = wide(&format!("{}   {}×{}", e.time, e.w, e.h));
                AppendMenuW(sub, MF_STRING, MENU_HISTORY_BASE + i, label.as_ptr());
            }
            AppendMenuW(sub, MF_SEPARATOR, 0, null());
            let open = wide("打开历史文件夹");
            AppendMenuW(sub, MF_STRING, MENU_HISTORY_DIR, open.as_ptr());
        }
        let hist_label = wide("最近截图（点击复制到剪贴板）");
        AppendMenuW(hmenu, MF_POPUP, sub as usize, hist_label.as_ptr());

        AppendMenuW(hmenu, MF_SEPARATOR, 0, null());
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
        } else if cmd == MENU_SCROLL {
            TRAY_SCROLL_REQ.with(|c| c.set(true));
            if !trigger_capture() {
                TRAY_SCROLL_REQ.with(|c| c.set(false));
            }
        } else if cmd == MENU_RECORD {
            TRAY_RECORD_REQ.with(|c| c.set(true));
            if !trigger_capture() {
                TRAY_RECORD_REQ.with(|c| c.set(false));
            }
        } else if cmd == MENU_RECORD_GIF {
            TRAY_RECORD_REQ.with(|c| c.set(true));
            TRAY_GIF_REQ.with(|c| c.set(true));
            if !trigger_capture() {
                TRAY_RECORD_REQ.with(|c| c.set(false));
                TRAY_GIF_REQ.with(|c| c.set(false));
            }
        } else if cmd == MENU_EXIT {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        } else if cmd == MENU_HISTORY_DIR {
            open_history_folder();
        } else if cmd >= MENU_HISTORY_BASE && cmd < MENU_HISTORY_BASE + HISTORY_MENU_MAX {
            if let Some(e) = existing.get(cmd - MENU_HISTORY_BASE) {
                copy_history_to_clipboard(&e.path);
            }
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
            record::shutdown();
            pin::close_all();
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
