//! OCR via the built-in Windows.Media.Ocr engine (WinRT) + the result window
//! and text delivery (clipboard / UTF-8 file / stdout).
//!
//! Recognition runs on a worker thread with its own COM apartment so the UI
//! thread never blocks on WinRT async operations and cannot deadlock.

use std::cell::RefCell;
use std::mem::zeroed;
use std::ptr::null_mut;
use std::sync::OnceLock;
use std::time::Instant;

use tiny_skia::Pixmap;

use windows::core::HSTRING;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, SetFocus, VK_ESCAPE};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::capture;
use crate::cli::{RunOptions, EXIT_FAILED, EXIT_OK};
use crate::config::Config;
use crate::geom::IRect;
use crate::render;
use crate::text;
use crate::theme;

pub struct OcrOutcome {
    pub text: String,
    pub lines: usize,
    pub lang: String,
}

// ---------------------------------------------------------------------------
// Engine (Windows.Media.Ocr)
// ---------------------------------------------------------------------------

/// Remove the extra spaces Windows OCR inserts between CJK characters while
/// keeping spaces between Latin words intact.
pub fn tidy_line(s: &str) -> String {
    let trimmed = s.trim_end();
    let chars: Vec<char> = trimmed.chars().collect();
    let mut out = String::with_capacity(trimmed.len());
    for (i, &c) in chars.iter().enumerate() {
        if c == ' '
            && i > 0
            && i + 1 < chars.len()
            && is_cjk(chars[i - 1])
            && is_cjk(chars[i + 1])
        {
            continue;
        }
        out.push(c);
    }
    out
}

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0x3000..=0x303F | 0xFF00..=0xFFEF
    )
}

fn werr<E: std::fmt::Display>(e: E) -> String {
    format!("OCR 失败: {e}")
}

/// Recognise text in an opaque RGBA buffer. Blocks until done.
pub fn recognize(rgba: &[u8], w: u32, h: u32) -> Result<OcrOutcome, String> {
    if w == 0 || h == 0 {
        return Err("图像尺寸无效".into());
    }
    let Some(pix) = render::pixmap_from_rgba(rgba, w, h) else {
        return Err("图像数据无效".into());
    };
    // The engine has a maximum image dimension; downscale oversized captures.
    let max_dim = 10000u32;
    let pix = if w > max_dim || h > max_dim {
        let s = max_dim as f32 / w.max(h) as f32;
        let nw = ((w as f32 * s) as u32).max(1);
        let nh = ((h as f32 * s) as u32).max(1);
        render::scale_pixmap(&pix, nw, nh).ok_or("缩放图像失败")?
    } else {
        pix
    };
    let (pw, ph) = (pix.width(), pix.height());
    let mut bgra = vec![0u8; (pw as usize) * (ph as usize) * 4];
    for (dst, src) in bgra.chunks_exact_mut(4).zip(pix.data().chunks_exact(4)) {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = 255;
    }
    std::thread::spawn(move || recognize_blocking(&bgra, pw as i32, ph as i32))
        .join()
        .map_err(|_| "OCR 线程异常退出".to_string())?
}

fn language_tags() -> Vec<String> {
    let mut tags = Vec::new();
    if let Ok(list) = OcrEngine::AvailableRecognizerLanguages() {
        let n = list.Size().unwrap_or(0);
        for i in 0..n {
            if let Ok(lang) = list.GetAt(i) {
                if let Ok(tag) = lang.LanguageTag() {
                    tags.push(tag.to_string_lossy());
                }
            }
        }
    }
    tags
}

fn create_engine() -> Result<(OcrEngine, String), String> {
    if let Ok(eng) = OcrEngine::TryCreateFromUserProfileLanguages() {
        let tag = eng
            .RecognizerLanguage()
            .ok()
            .and_then(|l| l.LanguageTag().ok())
            .map(|s| s.to_string_lossy())
            .unwrap_or_default();
        return Ok((eng, tag));
    }
    let tags = language_tags();
    if tags.is_empty() {
        return Err(
            "系统未安装 OCR 语言包（设置 → 时间和语言 → 语言和区域 → 添加语言并勾选“光学字符识别”）"
                .into(),
        );
    }
    // Prefer Simplified Chinese, then any Chinese, then English, then the first.
    let pick = tags
        .iter()
        .find(|t| t.starts_with("zh-Hans") || t.starts_with("zh-CN"))
        .or_else(|| tags.iter().find(|t| t.starts_with("zh")))
        .or_else(|| tags.iter().find(|t| t.starts_with("en")))
        .unwrap_or(&tags[0])
        .clone();
    let lang = Language::CreateLanguage(&HSTRING::from(pick.as_str())).map_err(werr)?;
    let eng = OcrEngine::TryCreateFromLanguage(&lang).map_err(werr)?;
    Ok((eng, pick))
}

fn recognize_blocking(bgra: &[u8], w: i32, h: i32) -> Result<OcrOutcome, String> {
    unsafe {
        // S_OK / S_FALSE / RPC_E_CHANGED_MODE are all fine here.
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
    let (engine, lang) = create_engine()?;

    let writer = DataWriter::new().map_err(werr)?;
    writer.WriteBytes(bgra).map_err(werr)?;
    let ibuf = writer.DetachBuffer().map_err(werr)?;
    let bitmap =
        SoftwareBitmap::CreateCopyFromBuffer(&ibuf, BitmapPixelFormat::Bgra8, w, h).map_err(werr)?;
    let op = engine.RecognizeAsync(&bitmap).map_err(werr)?;
    let result = op.join().map_err(werr)?;

    let line_list = result.Lines().map_err(werr)?;
    let n = line_list.Size().map_err(werr)?;
    let mut lines = Vec::with_capacity(n as usize);
    for i in 0..n {
        let line = line_list.GetAt(i).map_err(werr)?;
        let raw = line.Text().map_err(werr)?;
        lines.push(tidy_line(&raw.to_string_lossy()));
    }
    let text = lines.join("\n").trim().to_string();
    let count = lines.iter().filter(|l| !l.is_empty()).count();
    Ok(OcrOutcome {
        text,
        lines: count,
        lang,
    })
}

// ---------------------------------------------------------------------------
// Text delivery
// ---------------------------------------------------------------------------

/// Deliver recognised text for CLI / host use: clipboard (if enabled), file at
/// `--output` (UTF-8), or stdout when no output path was given.
pub fn deliver_text(text: &str, cfg: &Config, run: &RunOptions) -> Result<(), String> {
    if run.copy.unwrap_or(cfg.copy_to_clipboard) {
        if capture::copy_text_to_clipboard(text) {
            crate::log("ocr text copied to clipboard");
        } else {
            return Err("写入剪贴板失败".into());
        }
    }
    if let Some(path) = run.output.as_ref() {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {e}"))?;
            }
        }
        std::fs::write(path, text.as_bytes()).map_err(|e| format!("写入文本失败: {e}"))?;
        crate::log(&format!("ocr text saved {}", path.display()));
    }
    if run.cli && run.output.is_none() {
        println!("{text}");
    }
    Ok(())
}

/// Entry point when OCR is requested for a captured selection.
/// CLI runs deliver the text and exit with a code; tray runs show the result window.
pub fn handle_selection(crop: Pixmap, hint_x: i32, hint_y: i32) {
    let run = crate::run_opts();
    let cfg = crate::CONFIG.get().cloned().unwrap_or_default();
    match recognize(crop.data(), crop.width(), crop.height()) {
        Ok(out) => {
            let chars = out.text.chars().count();
            crate::log(&format!(
                "ocr ok lang={} lines={} chars={}",
                out.lang, out.lines, chars
            ));
            if run.cli || run.ocr {
                let mut errors: Vec<String> = Vec::new();
                if let Err(e) = deliver_text(&out.text, &cfg, &run) {
                    errors.push(e);
                }
                for e in &errors {
                    crate::log(&format!("error: {e}"));
                }
                if !errors.is_empty() {
                    eprintln!("rustshot: {}", errors.join("; "));
                }
                crate::cli_finished(if errors.is_empty() { EXIT_OK } else { EXIT_FAILED });
            } else {
                show_result_window(&out.text, &out.lang, out.lines, chars, hint_x, hint_y);
            }
        }
        Err(e) => {
            crate::log(&format!("ocr failed: {e}"));
            if run.cli || run.ocr {
                eprintln!("rustshot: {e}");
                crate::cli_finished(EXIT_FAILED);
            } else {
                crate::show_error(&format!("文字识别失败：{e}"));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Result window
// ---------------------------------------------------------------------------

const OCR_CLASS: &str = "RustShotOcrWindow";
const OCR_TITLE: &str = "RustShot OCR";
const HEADER_H: i32 = 52;
/// Dark text-well colour as a GDI COLORREF (0x00BBGGRR) and its brush.
const WELL_COLORREF: u32 = 0x0017_1211;
const EDIT_TEXT_COLORREF: u32 = 0x00F2_ECEA;
const EM_SETMARGINS: u32 = 0x00D3;
const EM_SETBKGNDCOLOR: u32 = 0x044D;
const EDIT_ID: usize = 101;
const OCR_TIMER_ID: usize = 1;

static OCR_NAME: OnceLock<Vec<u16>> = OnceLock::new();
static OCR_CLASS_OK: OnceLock<bool> = OnceLock::new();

thread_local! {
    static OCR_UI: RefCell<Option<OcrWin>> = const { RefCell::new(None) };
}

struct OcrWin {
    hwnd: HWND,
    edit: HWND,
    font: HFONT,
    brush: HBRUSH,
    w: i32,
    h: i32,
    title: String,
    copied: bool,
    hover: Option<usize>,
    hover_amt: [f32; 2],
    ui_last: Instant,
    btn_copy: IRect,
    btn_close: IRect,
    frame: Pixmap,
    present: Vec<u8>,
    dragging: bool,
    drag_cursor: (i32, i32),
    drag_win: (i32, i32),
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn ocr_class() -> &'static [u16] {
    OCR_NAME.get_or_init(|| wide(OCR_CLASS)).as_slice()
}

fn cursor_pos(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam & 0xFFFF) as u16 as i16 as i32;
    let y = ((lparam >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x, y)
}

fn register_class() -> bool {
    *OCR_CLASS_OK.get_or_init(|| unsafe {
        let hinstance = GetModuleHandleW(null_mut());
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(ocr_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszMenuName: null_mut(),
            lpszClassName: ocr_class().as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&wc) != 0
    })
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

fn text_width(s: &str, px: f32, weight: u32) -> i32 {
    text::rasterize_cached_weight(s, px, weight)
        .map(|m| m.width)
        .unwrap_or(40)
}

fn draw_label(pix: &mut Pixmap, s: &str, px: f32, weight: u32, cx: i32, cy: i32, color: [u8; 4]) {
    if let Some(mask) = text::rasterize_cached_weight(s, px, weight) {
        let x = cx - mask.width / 2;
        let y = cy - mask.height / 2;
        render::blend_mask(pix, &mask, x, y, color);
    }
}

fn redraw(win: &mut OcrWin) {
    let (w, h) = (win.w, win.h);
    let hw = w as f32;
    // Header: soft vertical gradient with a hairline shadow separating the body.
    render::fill_round_rect_gradient(
        &mut win.frame,
        0.0,
        0.0,
        hw,
        HEADER_H as f32,
        0.0,
        [39, 41, 50, 255],
        [27, 28, 35, 255],
    );
    render::fill_rect(&mut win.frame, 0.0, (HEADER_H - 2) as f32, hw, 2.0, [0, 0, 0, 80]);
    // Body well behind the native EDIT (visible around its edges).
    render::fill_rect(
        &mut win.frame,
        0.0,
        (HEADER_H - 1) as f32,
        hw,
        (h - HEADER_H + 1) as f32,
        theme::SURFACE_WELL,
    );

    let warn = win.title.contains("未识别到文字");
    let title_color = if warn { theme::WARNING } else { theme::TEXT_PRIMARY };
    render::draw_text_clipped(
        &mut win.frame,
        &win.title,
        13.5,
        600,
        18,
        HEADER_H / 2,
        (win.btn_copy.x - 18 - 12).max(20),
        title_color,
    );

    // Primary action: accent gradient, brightens on hover, turns green once copied.
    let hot = win.hover_amt[0].clamp(0.0, 1.0);
    let r = &win.btn_copy;
    if hot > 0.01 && !win.copied {
        render::fill_round_rect(
            &mut win.frame,
            r.x as f32 - 1.5,
            r.y as f32 + 1.0,
            r.w as f32 + 3.0,
            r.h as f32 + 2.0,
            11.0,
            theme::alpha_over(theme::ACCENT, 0.24 * hot),
        );
    }
    let (top, bottom, ring) = if win.copied {
        (
            [72, 214, 110, 255],
            [42, 176, 80, 255],
            theme::alpha_over(theme::SUCCESS_BRIGHT, 0.55),
        )
    } else {
        (
            theme::mix([64, 150, 247, 255], [96, 176, 255, 255], hot),
            theme::mix([42, 122, 228, 255], [60, 146, 247, 255], hot),
            theme::alpha_over(theme::ACCENT, 0.42 + 0.25 * hot),
        )
    };
    render::fill_round_rect_gradient(
        &mut win.frame,
        r.x as f32,
        r.y as f32,
        r.w as f32,
        r.h as f32,
        9.0,
        top,
        bottom,
    );
    render::stroke_round_rect(
        &mut win.frame,
        r.x as f32 + 0.5,
        r.y as f32 + 0.5,
        r.w as f32 - 1.0,
        r.h as f32 - 1.0,
        8.5,
        1.0,
        ring,
    );
    draw_label(
        &mut win.frame,
        if win.copied { "已复制" } else { "复制文本" },
        13.0,
        600,
        r.x + r.w / 2,
        r.y + r.h / 2,
        [255, 255, 255, 255],
    );

    // Secondary action: quiet ghost button with a hairline border.
    let chot = win.hover_amt[1].clamp(0.0, 1.0);
    let c = &win.btn_close;
    render::fill_round_rect(
        &mut win.frame,
        c.x as f32,
        c.y as f32,
        c.w as f32,
        c.h as f32,
        9.0,
        [255, 255, 255, (16.0 + 26.0 * chot).round() as u8],
    );
    render::stroke_round_rect(
        &mut win.frame,
        c.x as f32 + 0.5,
        c.y as f32 + 0.5,
        c.w as f32 - 1.0,
        c.h as f32 - 1.0,
        8.5,
        1.0,
        [255, 255, 255, (28.0 + 36.0 * chot).round() as u8],
    );
    draw_label(
        &mut win.frame,
        "关闭",
        13.0,
        400,
        c.x + c.w / 2,
        c.y + c.h / 2,
        theme::mix(theme::TEXT_PRIMARY, [255, 255, 255, 255], chot),
    );

    crate::overlay::present_pixmap(win.hwnd, &win.frame, &mut win.present);
}

/// Ease the two header-button hovers. Returns true when a redraw is needed.
fn tick_hover(win: &mut OcrWin, dt_ms: f32) -> bool {
    let mut changed = false;
    for i in 0..2 {
        let target = if win.hover == Some(i) { 1.0 } else { 0.0 };
        let cur = win.hover_amt[i];
        if (cur - target).abs() > 0.002 {
            let next = theme::approach(cur, target, dt_ms, 45.0);
            win.hover_amt[i] = if (next - target).abs() < 0.004 { target } else { next };
            changed = true;
        }
    }
    changed
}

fn read_edit_text(edit: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(edit);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let n = GetWindowTextW(edit, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }
}

fn copy_text(win: &mut OcrWin) {
    let txt = read_edit_text(win.edit);
    if capture::copy_text_to_clipboard(&txt) {
        win.copied = true;
        crate::log(&format!("ocr text copied ({} chars)", txt.chars().count()));
    }
    redraw(win);
}

/// Show the OCR result window with `text`.
pub fn show_result_window(text: &str, lang: &str, lines: usize, chars: usize, _hint_x: i32, _hint_y: i32) {
    register_class();
    // Close a previous result window first (one at a time).
    let prev = OCR_UI.with(|c| c.borrow().as_ref().map(|w| w.hwnd));
    if let Some(h) = prev {
        unsafe {
            DestroyWindow(h);
        }
    }

    let w = 580;
    let body_lines = text.lines().count().max(1) as i32;
    let body_h = (body_lines * 26 + 32).clamp(120, 480);
    let h = HEADER_H + body_h;
    let work = work_area();
    let x = work.x + (work.w - w) / 2;
    let y = work.y + (work.h - h) / 2;

    let title = if chars == 0 {
        "未识别到文字".to_string()
    } else {
        format!("OCR 识别结果 · {lines} 行 · {chars} 字 · {lang}")
    };

    let close_w = text_width("关闭", 13.0, 400) + 30;
    let copy_w = text_width("复制文本", 13.0, 600).max(text_width("已复制", 13.0, 600)) + 32;
    let btn_close = IRect::new(w - 14 - close_w, (HEADER_H - 30) / 2, close_w, 30);
    let btn_copy = IRect::new(btn_close.x - 10 - copy_w, (HEADER_H - 30) / 2, copy_w, 30);

    let Some(frame) = Pixmap::new(w as u32, h as u32) else {
        return;
    };
    let hwnd = unsafe {
        let hinstance = GetModuleHandleW(null_mut());
        let t = wide(OCR_TITLE);
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            ocr_class().as_ptr(),
            t.as_ptr(),
            WS_POPUP,
            x,
            y,
            w,
            h,
            null_mut(),
            null_mut(),
            hinstance,
            null_mut(),
        )
    };
    if hwnd.is_null() {
        crate::log("ocr window: CreateWindowExW failed");
        return;
    }

    let (edit, font, brush) = unsafe {
        let hinstance = GetModuleHandleW(null_mut());
        let edit_cls = wide("EDIT");
        let style: u32 = WS_CHILD
            | WS_VISIBLE
            | (WS_VSCROLL as u32)
            | (ES_MULTILINE as u32)
            | (ES_AUTOVSCROLL as u32)
            | (ES_NOHIDESEL as u32);
        let e = CreateWindowExW(
            0,
            edit_cls.as_ptr(),
            wide("").as_ptr(),
            style,
            0,
            HEADER_H,
            w,
            h - HEADER_H,
            hwnd,
            EDIT_ID as HMENU,
            hinstance,
            null_mut(),
        );
        if e.is_null() {
            crate::log("ocr window: failed to create EDIT");
            DestroyWindow(hwnd);
            return;
        }
        let face = wide("Microsoft YaHei UI");
        let font = CreateFontW(
            -16,
            0,
            0,
            0,
            400,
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
        if !font.is_null() {
            SendMessageW(e, WM_SETFONT, font as usize, 1);
        }
        // Dark well + comfortable text margins so the body matches the header.
        SendMessageW(e, EM_SETBKGNDCOLOR, 0, WELL_COLORREF as isize);
        SendMessageW(e, EM_SETMARGINS, 3, (18 | (20 << 16)) as isize);
        let prev = SetWindowLongPtrW(e, GWLP_WNDPROC, edit_wndproc as *const () as usize as isize);
        SetWindowLongPtrW(e, GWLP_USERDATA, prev);
        // Plain EDIT controls need CRLF to show line breaks.
        let wtxt = wide(&text.replace('\n', "\r\n"));
        SetWindowTextW(e, wtxt.as_ptr());
        let brush = CreateSolidBrush(WELL_COLORREF);
        (e, font, brush)
    };

    let win = OcrWin {
        hwnd,
        edit,
        font,
        brush,
        w,
        h,
        title,
        copied: false,
        hover: None,
        hover_amt: [0.0; 2],
        ui_last: Instant::now(),
        btn_copy,
        btn_close,
        frame,
        present: Vec::new(),
        dragging: false,
        drag_cursor: (0, 0),
        drag_win: (0, 0),
    };
    OCR_UI.with(|c| *c.borrow_mut() = Some(win));
    unsafe {
        SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_SHOWWINDOW);
        SetForegroundWindow(hwnd);
        SetFocus(edit);
        SetTimer(hwnd, OCR_TIMER_ID, 16, None);
    }
    OCR_UI.with(|c| {
        if let Some(win) = c.borrow_mut().as_mut() {
            redraw(win);
            // Repaint header only; the EDIT child owns the body.
        }
    });
    crate::log(&format!("ocr window open {}x{}", w, h));
}

unsafe extern "system" fn edit_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_KEYDOWN && wparam as u16 == VK_ESCAPE {
        let parent = GetParent(hwnd);
        PostMessageW(parent, WM_CLOSE, 0, 0);
        return 0;
    }
    let prev = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    if prev != 0 {
        let f: WNDPROC = std::mem::transmute(prev);
        if let Some(f) = f {
            return f(hwnd, msg, wparam, lparam);
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe extern "system" fn ocr_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_ERASEBKGND {
        return 1;
    }
    if msg == WM_CTLCOLOREDIT {
        let hdc = wparam as HDC;
        SetTextColor(hdc, EDIT_TEXT_COLORREF);
        SetBkColor(hdc, WELL_COLORREF);
        let brush = OCR_UI.with(|c| c.borrow().as_ref().map(|w| w.brush).unwrap_or(null_mut()));
        if !brush.is_null() {
            return brush as LRESULT;
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    if msg == WM_DESTROY {
        unsafe {
            KillTimer(hwnd, OCR_TIMER_ID);
        }
        OCR_UI.with(|c| {
            if let Ok(mut b) = c.try_borrow_mut() {
                if let Some(w) = b.take() {
                    if !w.font.is_null() {
                        DeleteObject(w.font as HGDIOBJ);
                    }
                    if !w.brush.is_null() {
                        DeleteObject(w.brush as HGDIOBJ);
                    }
                }
            }
        });
        return 0;
    }
    let mut close_requested = false;
    OCR_UI.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            return;
        };
        let Some(win) = borrow.as_mut() else {
            return;
        };
        if win.hwnd != hwnd {
            return;
        }
        match msg {
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = zeroed();
                BeginPaint(hwnd, &mut ps);
                redraw(win);
                EndPaint(hwnd, &ps);
            }
            WM_TIMER => {
                if wparam == OCR_TIMER_ID {
                    let now = Instant::now();
                    let dt = now.duration_since(win.ui_last).as_secs_f32() * 1000.0;
                    win.ui_last = now;
                    if tick_hover(win, dt) {
                        redraw(win);
                    }
                }
            }
            WM_MOUSEMOVE => {
                let (x, y) = cursor_pos(lparam);
                if win.dragging {
                    let mut pt = POINT { x: 0, y: 0 };
                    GetCursorPos(&mut pt);
                    let nx = win.drag_win.0 + (pt.x - win.drag_cursor.0);
                    let ny = win.drag_win.1 + (pt.y - win.drag_cursor.1);
                    SetWindowPos(hwnd, HWND_TOPMOST, nx, ny, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
                    return;
                }
                let hover = if win.btn_copy.contains(x, y) {
                    Some(0)
                } else if win.btn_close.contains(x, y) {
                    Some(1)
                } else {
                    None
                };
                if hover != win.hover {
                    win.hover = hover;
                    redraw(win);
                }
            }
            WM_LBUTTONDOWN => {
                let (x, y) = cursor_pos(lparam);
                if win.btn_copy.contains(x, y) {
                    copy_text(win);
                } else if win.btn_close.contains(x, y) {
                    close_requested = true;
                } else if y < HEADER_H {
                    let mut pt = POINT { x: 0, y: 0 };
                    let mut rc: RECT = zeroed();
                    GetCursorPos(&mut pt);
                    GetWindowRect(hwnd, &mut rc);
                    win.dragging = true;
                    win.drag_cursor = (pt.x, pt.y);
                    win.drag_win = (rc.left, rc.top);
                    SetCapture(hwnd);
                }
            }
            WM_LBUTTONUP => {
                if win.dragging {
                    win.dragging = false;
                    ReleaseCapture();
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
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tidy_cjk_spaces_removed_latin_kept() {
        assert_eq!(tidy_line("你 好 ， 世 界"), "你好，世界");
        assert_eq!(tidy_line("Hello  World 123"), "Hello  World 123");
        assert_eq!(tidy_line("你好 World 世界"), "你好 World 世界");
        // two spaces around Latin are left untouched (OCR normally emits one)
        assert_eq!(tidy_line("你好  World 世界"), "你好  World 世界");
        assert_eq!(tidy_line("你好 世界   "), "你好世界");
        assert_eq!(tidy_line(""), "");
        assert_eq!(tidy_line("RustShot"), "RustShot");
    }
}
