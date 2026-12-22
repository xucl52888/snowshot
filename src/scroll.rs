//! Scrolling (long) screenshot.
//!
//! Flow: the overlay hands over a chosen screen rectangle; a small control bar
//! and four accent edge strips appear around it (never overlapping the captured
//! area), and a WM_TIMER periodically grabs the region while the user scrolls
//! the target app. `Stitcher` matches consecutive frames, appends/prepends the
//! newly revealed rows and keeps track of the viewport so scrolling back over
//! already captured content never duplicates rows. Enter / ✓ finishes, Esc / ✕ /
//! right-click cancels; the result is delivered (clipboard / PNG / history) and
//! pinned on screen.

use std::cell::RefCell;
use std::mem::zeroed;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use tiny_skia::Pixmap;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::{BeginPaint, CreateSolidBrush, EndPaint, HBRUSH, PAINTSTRUCT};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE, VK_RETURN};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::capture;
use crate::geom::IRect;
use crate::render;
use crate::text;

pub const TICK_MS: u32 = 200;
const BAR_W: i32 = 452;
const BAR_H: i32 = 44;
const EDGE: i32 = 4;
const TIMER_ID: usize = 1;
const MAX_FAILS: u32 = 12;
const MAX_CANVAS_BYTES: usize = 160 * 1024 * 1024;
const MAX_CANVAS_H: usize = 24000;

const BAR_CLASS: &str = "RustShotScrollBar";
const EDGE_CLASS: &str = "RustShotScrollEdge";

// ---------------------------------------------------------------------------
// Stitcher (pure logic, unit-tested)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameResult {
    /// First frame stored as the canvas.
    First,
    /// Identical to the previous frame (user idle).
    Unchanged,
    /// Content scrolled up by `d`: `n` new rows were appended at the bottom
    /// (`n == 0` when the viewport only moved inside already captured rows).
    Down(usize),
    /// Content scrolled down by `d`: `n` new rows were prepended at the top.
    Up(usize),
    /// No reliable match (scrolled too far in one tick, or unrelated content).
    TooFast,
    /// Not enough detail (texture) to align frames.
    Blank,
    /// Canvas height limit reached; frame ignored, caller should finish.
    Full,
}

/// Maximum average per-pixel luminance difference for two rows to be considered
/// a match. Real screen frames of the same content are near-identical; anything
/// above this is treated as a different scroll position.
const MATCH_MAX_DIFF: f32 = 8.0;
/// Margin used to prefer the smallest scroll offset among near-equal scores.
const TIE_EPS: f32 = 0.35;

#[inline]
fn luma(p: &[u8]) -> u8 {
    ((p[0] as u32 * 77 + p[1] as u32 * 150 + p[2] as u32 * 29) >> 8) as u8
}

fn collect_gray(frame: &[u8], w: usize, out: &mut Vec<u8>) {
    out.clear();
    out.reserve(w * (frame.len() / (w * 4).max(1)));
    for px in frame.chunks_exact(4) {
        out.push(luma(px));
    }
}

/// Horizontal sampling step (keeps matching fast on wide regions).
fn col_step(w: usize) -> usize {
    if w >= 480 {
        (w / 240).max(2)
    } else {
        2
    }
}

/// Per-row texture: sum of |gray(x) - gray(x-step)|. Flat rows are ignored when
/// aligning frames so blank areas cannot produce false matches.
fn row_textures(gray: &[u8], w: usize, h: usize, step: usize) -> Vec<u32> {
    let mut tex = vec![0u32; h];
    if w <= step {
        return tex;
    }
    for y in 0..h {
        let row = &gray[y * w..(y + 1) * w];
        let mut sum = 0u32;
        let mut x = step;
        while x < w {
            sum += (row[x] as i32 - row[x - step] as i32).unsigned_abs();
            x += step;
        }
        tex[y] = sum;
    }
    tex
}

/// Sum of absolute luminance differences between `a` (row at `ya`) and `b` (row at `yb`),
/// sampling every `step` columns starting at `step`.
#[inline]
fn row_sad(a: &[u8], ya: usize, b: &[u8], yb: usize, w: usize, step: usize) -> u64 {
    let ra = &a[ya * w..(ya + 1) * w];
    let rb = &b[yb * w..(yb + 1) * w];
    let mut sum = 0u64;
    let mut x = step;
    while x < w {
        sum += (ra[x] as i32 - rb[x] as i32).unsigned_abs() as u64;
        x += step;
    }
    sum
}

fn sample_count(w: usize, step: usize) -> usize {
    if w <= step {
        0
    } else {
        (w - step - 1) / step + 1
    }
}

pub struct Stitcher {
    w: usize,
    h: usize,
    row_bytes: usize,
    canvas: Vec<u8>,
    height: usize,
    /// Top row of the current frame, relative to the canvas top (can be negative
    /// only transiently before prepending). Keeps back-and-forth scrolling exact.
    vp: i64,
    prev: Vec<u8>,
    prev_gray: Vec<u8>,
    prev_tex: Vec<u32>,
    has_prev: bool,
    max_height: usize,
    max_d: usize,
}

impl Stitcher {
    pub fn new(w: usize, h: usize, max_height: usize) -> Self {
        let min_overlap = ((h * 25) / 100).max(24).min(h / 2).max(1);
        let max_d = h.saturating_sub(min_overlap).max(1);
        Self {
            w,
            h,
            row_bytes: w * 4,
            canvas: Vec::new(),
            height: 0,
            vp: 0,
            prev: Vec::new(),
            prev_gray: Vec::new(),
            prev_tex: Vec::new(),
            has_prev: false,
            max_height: max_height.max(h),
            max_d,
        }
    }

    pub fn width(&self) -> usize {
        self.w
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub fn canvas(&self) -> &[u8] {
        &self.canvas
    }

    pub fn push_frame(&mut self, frame: &[u8]) -> FrameResult {
        if self.w == 0 || self.h == 0 || frame.len() != self.w * self.h * 4 {
            return FrameResult::Unchanged;
        }
        if !self.has_prev {
            self.canvas.clear();
            self.canvas.extend_from_slice(frame);
            self.height = self.h;
            self.vp = 0;
            collect_gray(frame, self.w, &mut self.prev_gray);
            self.prev_tex = row_textures(&self.prev_gray, self.w, self.h, col_step(self.w));
            self.prev.clear();
            self.prev.extend_from_slice(frame);
            self.has_prev = true;
            return FrameResult::First;
        }
        if frame == self.prev.as_slice() {
            return FrameResult::Unchanged;
        }

        let step = col_step(self.w);
        let samples_per_row = sample_count(self.w, step);
        let mut gray = Vec::with_capacity(self.w * self.h);
        collect_gray(frame, self.w, &mut gray);
        let tex = row_textures(&gray, self.w, self.h, step);
        let tex_min = (samples_per_row as u32 * 2).max(4);
        let total_textured = tex.iter().filter(|&&t| t >= tex_min).count();
        if total_textured < 3 || samples_per_row == 0 {
            return FrameResult::Blank;
        }

        // Search both directions over all admissible offsets, scoring only
        // textured rows of the incoming frame. Iterating by increasing |d| and
        // requiring a strict improvement makes ties prefer the smallest shift.
        let mut best_score = f32::MAX;
        let mut best: Option<(i64, usize)> = None; // (signed offset, textured rows matched)
        let min_rows = 3usize;
        for d in 1..=self.max_d {
            // Down: content moved up; new[r] ~ prev[r + d].
            {
                let overlap = self.h - d;
                let mut sad = 0u64;
                let mut trows = 0usize;
                for r in 0..overlap {
                    if tex[r] >= tex_min {
                        sad += row_sad(&gray, r, &self.prev_gray, r + d, self.w, step);
                        trows += 1;
                        if trows >= 4 && (sad as f32 / (trows * samples_per_row) as f32) >= best_score + 6.0 {
                            break;
                        }
                    }
                }
                if trows >= min_rows {
                    let score = sad as f32 / (trows * samples_per_row) as f32;
                    if score + TIE_EPS < best_score {
                        best_score = score;
                        best = Some((d as i64, trows));
                    }
                }
            }
            // Up: content moved down; new[r] ~ prev[r - d] for r in d..h.
            {
                let overlap = self.h - d;
                let mut sad = 0u64;
                let mut trows = 0usize;
                for r in d..self.h {
                    if tex[r] >= tex_min {
                        sad += row_sad(&gray, r, &self.prev_gray, r - d, self.w, step);
                        trows += 1;
                        if trows >= 4 && (sad as f32 / (trows * samples_per_row) as f32) >= best_score + 6.0 {
                            break;
                        }
                    }
                }
                if trows >= min_rows && overlap > 0 {
                    let score = sad as f32 / (trows * samples_per_row) as f32;
                    if score + TIE_EPS < best_score {
                        best_score = score;
                        best = Some((-(d as i64), trows));
                    }
                }
            }
        }

        let Some((offset, _)) = best else {
            return FrameResult::TooFast;
        };
        if best_score > MATCH_MAX_DIFF {
            return FrameResult::TooFast;
        }

        if offset > 0 {
            let d = offset as usize;
            let new_vp = self.vp + d as i64;
            let new_bottom = new_vp + self.h as i64;
            let extra = (new_bottom - self.height as i64).max(0) as usize;
            let extra = extra.min(d).min(self.h);
            if extra > 0 && self.height + extra > self.max_height {
                return FrameResult::Full;
            }
            if extra > 0 {
                let start = (self.h - extra) * self.row_bytes;
                self.canvas.extend_from_slice(&frame[start..]);
                self.height += extra;
            }
            self.vp = new_vp;
            self.store_prev(frame, gray, tex);
            FrameResult::Down(extra)
        } else {
            let d = (-offset) as usize;
            let new_vp = self.vp - d as i64;
            if new_vp < 0 {
                let extra = ((-new_vp) as usize).min(d).min(self.h);
                let mut next = Vec::with_capacity(self.canvas.len() + extra * self.row_bytes);
                next.extend_from_slice(&frame[..extra * self.row_bytes]);
                next.extend_from_slice(&self.canvas);
                self.canvas = next;
                self.height += extra;
                self.vp = 0;
                self.store_prev(frame, gray, tex);
                FrameResult::Up(extra)
            } else {
                self.vp = new_vp;
                self.store_prev(frame, gray, tex);
                FrameResult::Up(0)
            }
        }
    }

    fn store_prev(&mut self, frame: &[u8], gray: Vec<u8>, tex: Vec<u32>) {
        self.prev.clear();
        self.prev.extend_from_slice(frame);
        self.prev_gray = gray;
        self.prev_tex = tex;
    }
}

// ---------------------------------------------------------------------------
// Control bar / edge windows
// ---------------------------------------------------------------------------

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

static BAR_NAME: OnceLock<Vec<u16>> = OnceLock::new();
static EDGE_NAME: OnceLock<Vec<u16>> = OnceLock::new();
static CLASSES_REGISTERED: OnceLock<bool> = OnceLock::new();

fn bar_class() -> &'static [u16] {
    BAR_NAME.get_or_init(|| wide(BAR_CLASS)).as_slice()
}

fn edge_class() -> &'static [u16] {
    EDGE_NAME.get_or_init(|| wide(EDGE_CLASS)).as_slice()
}

fn register_classes() -> bool {
    *CLASSES_REGISTERED.get_or_init(|| unsafe {
        let hinstance = GetModuleHandleW(null_mut());
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(bar_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszMenuName: null_mut(),
            lpszClassName: bar_class().as_ptr(),
            hIconSm: null_mut(),
        };
        let ok1 = RegisterClassExW(&wc) != 0;

        // Accent brush for the 4px strips framing the captured region.
        // COLORREF is 0x00BBGGRR: RGB(47,155,255).
        let brush: HBRUSH = CreateSolidBrush(47 | (155 << 8) | (255 << 16));
        let wc2 = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(DefWindowProcW),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: brush,
            lpszMenuName: null_mut(),
            lpszClassName: edge_class().as_ptr(),
            hIconSm: null_mut(),
        };
        let ok2 = RegisterClassExW(&wc2) != 0;
        ok1 && ok2
    })
}

/// Finish / cancel button rectangles in bar client coordinates.
pub fn bar_buttons() -> (IRect, IRect) {
    let y = (BAR_H - 36) / 2;
    let cancel = IRect::new(BAR_W - 6 - 36, y, 36, 36);
    let finish = IRect::new(cancel.x - 4 - 36, y, 36, 36);
    (finish, cancel)
}

struct ScrollSession {
    bar: HWND,
    edges: [HWND; 4],
    region: IRect,
    stitcher: Stitcher,
    frame: Pixmap,
    present: Vec<u8>,
    status: String,
    warn: bool,
    hover: Option<usize>,
    fails: u32,
    btn_finish: IRect,
    btn_cancel: IRect,
}

thread_local! {
    static SCROLL: RefCell<Option<ScrollSession>> = const { RefCell::new(None) };
}

fn cursor_pos(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam & 0xFFFF) as u16 as i16 as i32;
    let y = ((lparam >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x, y)
}

fn redraw_bar(s: &mut ScrollSession) {
    let (bw, bh) = (BAR_W as f32, BAR_H as f32);
    render::fill_rect(&mut s.frame, 0.0, 0.0, bw, bh, [23, 24, 28, 255]);
    render::stroke_round_rect(&mut s.frame, 0.5, 0.5, bw - 1.0, bh - 1.0, 9.0, 1.0, [255, 255, 255, 40]);

    // status dot
    let dot = if s.warn {
        [255, 204, 0, 255]
    } else {
        [52, 199, 89, 255]
    };
    render::fill_round_rect(&mut s.frame, 14.0, 18.0, 8.0, 8.0, 4.0, dot);

    // status text (clipped to the room left of the buttons)
    let text_color = if s.warn {
        [255, 214, 90, 255]
    } else {
        [236, 237, 243, 255]
    };
    if let Some(mask) = text::rasterize_cached(&s.status, 13.0) {
        // hard-truncate long statuses to the room left of the buttons
        let max_w = (s.btn_finish.x - 30 - 8).max(20);
        let nw = mask.width.min(max_w);
        if nw > 0 {
            let h = mask.height;
            let mut alpha = Vec::with_capacity((nw * h) as usize);
            for y in 0..h {
                alpha.extend_from_slice(
                    &mask.alpha[(y * mask.width) as usize..(y * mask.width + nw) as usize],
                );
            }
            let m = text::TextMask {
                width: nw,
                height: h,
                alpha,
            };
            let ty = ((BAR_H - h) / 2).max(2);
            render::blend_mask(&mut s.frame, &m, 30, ty, text_color);
        }
    }

    // buttons
    for (idx, rect, is_finish) in [
        (0usize, s.btn_finish, true),
        (1usize, s.btn_cancel, false),
    ] {
        let hovered = s.hover == Some(idx);
        let bg = if hovered {
            [255, 255, 255, 34]
        } else {
            [255, 255, 255, 12]
        };
        render::fill_round_rect(
            &mut s.frame,
            rect.x as f32 + 1.0,
            rect.y as f32 + 1.0,
            rect.w as f32 - 2.0,
            rect.h as f32 - 2.0,
            8.0,
            bg,
        );
        let cx = rect.x as f32 + rect.w as f32 / 2.0;
        let cy = rect.y as f32 + rect.h as f32 / 2.0;
        if is_finish {
            render::draw_check_icon(&mut s.frame, cx, cy, [52, 199, 89, 255], 0.92);
        } else {
            render::draw_cross_icon(&mut s.frame, cx, cy, [255, 110, 100, 255], 0.92);
        }
    }

    crate::overlay::present_pixmap(s.bar, &s.frame, &mut s.present);
}

fn tick(s: &mut ScrollSession, decision: &mut Option<bool>) {
    // Poll global key state: the control bar is WS_EX_NOACTIVATE so the target
    // app keeps keyboard focus; 0x8001 catches both held keys and quick taps.
    unsafe {
        if (GetAsyncKeyState(VK_ESCAPE as i32) as u16 & 0x8001) != 0 {
            *decision = Some(false);
            return;
        }
        if (GetAsyncKeyState(VK_RETURN as i32) as u16 & 0x8001) != 0 {
            *decision = Some(true);
            return;
        }
    }
    let r = s.region;
    match capture::capture_screen(r.x, r.y, r.w, r.h) {
        Ok(frame) => {
            s.fails = 0;
            let res = s.stitcher.push_frame(&frame);
            let height = s.stitcher.height();
            let (status, warn) = match res {
                FrameResult::First => (format!("滚动截图中 · 已拼接 {height} px"), false),
                FrameResult::Unchanged => (format!("等待滚动 · 已拼接 {height} px"), false),
                FrameResult::Down(n) | FrameResult::Up(n) => {
                    if n > 0 {
                        (format!("滚动截图中 · 已拼接 {height} px"), false)
                    } else {
                        (format!("回看已截区域 · 已拼接 {height} px"), false)
                    }
                }
                FrameResult::TooFast => (format!("滚动过快，请放慢一点 · {height} px"), true),
                FrameResult::Blank => (format!("画面缺少细节，无法对齐 · {height} px"), true),
                FrameResult::Full => {
                    *decision = Some(true);
                    return;
                }
            };
            if status != s.status || warn != s.warn {
                s.status = status;
                s.warn = warn;
                redraw_bar(s);
            }
        }
        Err(e) => {
            s.fails += 1;
            crate::log(&format!("scroll capture failed: {e}"));
            if s.fails >= MAX_FAILS {
                *decision = Some(true);
            }
        }
    }
}

fn end_session(ok: bool) {
    let Some(s) = SCROLL.with(|c| c.borrow_mut().take()) else {
        return;
    };
    unsafe {
        KillTimer(s.bar, TIMER_ID);
        for e in s.edges {
            if !e.is_null() {
                DestroyWindow(e);
            }
        }
        if !s.bar.is_null() {
            DestroyWindow(s.bar);
        }
    }
    let run = crate::run_opts();
    if !ok {
        crate::log(&format!(
            "scroll cancelled at {}x{}",
            s.stitcher.width(),
            s.stitcher.height()
        ));
        crate::cli_finished(crate::cli::EXIT_CANCELLED);
        return;
    }
    let cfg = crate::CONFIG.get().cloned().unwrap_or_default();
    let (w, h) = (s.stitcher.width(), s.stitcher.height());
    let Some(pix) = render::pixmap_from_rgba(s.stitcher.canvas(), w as u32, h as u32) else {
        crate::log("scroll: invalid stitched image");
        crate::cli_finished(crate::cli::EXIT_FAILED);
        return;
    };
    let mut errors = Vec::new();
    // Tray captures always preview the stitched result in a pin window; CLI runs
    // only pin when explicitly asked (--pin), otherwise the host process should
    // exit as soon as the file / clipboard is written.
    let pin_after = !run.cli || run.pin;
    crate::deliver::deliver_image(
        pix,
        &cfg,
        &run,
        pin_after,
        s.region.x + 12,
        s.region.y + 12,
        &mut errors,
    );
    for e in &errors {
        crate::log(&format!("error: {e}"));
    }
    if !errors.is_empty() {
        if run.cli {
            eprintln!("rustshot: {}", errors.join("; "));
        } else {
            crate::show_error(&errors.join("\n"));
        }
    }
    crate::log(&format!("scroll done {}x{} errors={}", w, h, errors.len()));
    crate::cli_finished(if errors.is_empty() {
        crate::cli::EXIT_OK
    } else {
        crate::cli::EXIT_FAILED
    });
}

unsafe extern "system" fn bar_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_ERASEBKGND {
        return 1;
    }
    let mut decision: Option<bool> = None;
    SCROLL.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            return;
        };
        let Some(s) = borrow.as_mut() else {
            return;
        };
        if s.bar != hwnd {
            return;
        }
        match msg {
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = zeroed();
                BeginPaint(hwnd, &mut ps);
                redraw_bar(s);
                EndPaint(hwnd, &ps);
            }
            WM_MOUSEMOVE => {
                let (x, y) = cursor_pos(lparam);
                let hover = if s.btn_finish.contains(x, y) {
                    Some(0)
                } else if s.btn_cancel.contains(x, y) {
                    Some(1)
                } else {
                    None
                };
                if hover != s.hover {
                    s.hover = hover;
                    redraw_bar(s);
                }
            }
            WM_LBUTTONDOWN => {
                let (x, y) = cursor_pos(lparam);
                if s.btn_finish.contains(x, y) {
                    decision = Some(true);
                } else if s.btn_cancel.contains(x, y) {
                    decision = Some(false);
                }
            }
            WM_RBUTTONUP | WM_CLOSE => {
                decision = Some(false);
            }
            WM_TIMER => {
                if wparam == TIMER_ID {
                    tick(s, &mut decision);
                }
            }
            _ => {}
        }
    });
    if let Some(ok) = decision {
        end_session(ok);
        return 0;
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Start a scrolling capture over `(x, y, w, h)` in virtual-screen pixels.
pub fn start(x: i32, y: i32, w: i32, h: i32) {
    if SCROLL.with(|c| c.borrow().is_some()) {
        crate::log("scroll: already active");
        return;
    }
    let scr = capture::virtual_screen();
    let rx = x.clamp(scr.x, scr.x + scr.w - 16);
    let ry = y.clamp(scr.y, scr.y + scr.h - 16);
    let rw = w.clamp(16, scr.x + scr.w - rx);
    let rh = h.clamp(16, scr.y + scr.h - ry);
    let region = IRect::new(rx, ry, rw, rh);
    register_classes();
    let (btn_finish, btn_cancel) = bar_buttons();

    // Place the bar outside the captured region whenever the screen allows it,
    // so it never ends up in the stitched frames.
    let mut bx = rx + (rw - BAR_W) / 2;
    let by;
    if ry + rh + 12 + BAR_H <= scr.y + scr.h {
        by = ry + rh + 12;
    } else if ry - 12 - BAR_H >= scr.y {
        by = ry - 12 - BAR_H;
    } else {
        by = (ry + 10).clamp(scr.y, (scr.y + scr.h - BAR_H).max(scr.y));
        bx = (rx + 10).clamp(scr.x, (scr.x + scr.w - BAR_W).max(scr.x));
    }
    bx = bx.clamp(scr.x, (scr.x + scr.w - BAR_W).max(scr.x));
    let by = by.clamp(scr.y, (scr.y + scr.h - BAR_H).max(scr.y));

    let Some(frame) = Pixmap::new(BAR_W as u32, BAR_H as u32) else {
        return;
    };
    let budget = (MAX_CANVAS_BYTES / (rw as usize * 4).max(1)).max(rh as usize * 2);
    let max_h = MAX_CANVAS_H.min(budget).max(rh as usize);
    let stitcher = Stitcher::new(rw as usize, rh as usize, max_h);

    unsafe {
        let hinstance = GetModuleHandleW(null_mut());
        let rects = [
            IRect::new(rx - EDGE, ry - EDGE, rw + EDGE * 2, EDGE),
            IRect::new(rx - EDGE, ry + rh, rw + EDGE * 2, EDGE),
            IRect::new(rx - EDGE, ry, EDGE, rh),
            IRect::new(rx + rw, ry, EDGE, rh),
        ];
        let mut edges: [HWND; 4] = [null_mut(); 4];
        for (i, r) in rects.iter().enumerate() {
            let h = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                edge_class().as_ptr(),
                null(),
                WS_POPUP,
                r.x,
                r.y,
                r.w,
                r.h,
                null_mut(),
                null_mut(),
                hinstance,
                null_mut(),
            );
            if !h.is_null() {
                SetWindowPos(h, HWND_TOPMOST, r.x, r.y, r.w, r.h, SWP_SHOWWINDOW | SWP_NOACTIVATE);
            }
            edges[i] = h;
        }
        let title = wide("RustShot Scroll");
        let bar = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            bar_class().as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            bx,
            by,
            BAR_W,
            BAR_H,
            null_mut(),
            null_mut(),
            hinstance,
            null_mut(),
        );
        if bar.is_null() {
            for e in edges {
                if !e.is_null() {
                    DestroyWindow(e);
                }
            }
            crate::log("scroll: failed to create control bar");
            return;
        }
        let session = ScrollSession {
            bar,
            edges,
            region,
            stitcher,
            frame,
            present: Vec::new(),
            status: "滚动截图中 · 开始滚动页面".to_string(),
            warn: false,
            hover: None,
            fails: 0,
            btn_finish,
            btn_cancel,
        };
        SCROLL.with(|c| *c.borrow_mut() = Some(session));
        SetWindowPos(
            bar,
            HWND_TOPMOST,
            bx,
            by,
            BAR_W,
            BAR_H,
            SWP_SHOWWINDOW | SWP_NOACTIVATE,
        );
        // Clear stale key taps from the selection step, then start the timer.
        let _ = GetAsyncKeyState(VK_RETURN as i32);
        let _ = GetAsyncKeyState(VK_ESCAPE as i32);
        SetTimer(bar, TIMER_ID, TICK_MS, None);
    }
    SCROLL.with(|c| {
        if let Some(s) = c.borrow_mut().as_mut() {
            redraw_bar(s);
        }
    });
    crate::log(&format!(
        "scroll start region {}x{} at ({},{}) bar at ({},{})",
        rw, rh, rx, ry, bx, by
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Synthetic "document": every row has a unique base colour plus dark blocks
    /// whose positions depend on the row, guaranteeing strong row texture.
    fn doc(w: usize, h: usize) -> Vec<u8> {
        let mut out = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let block = ((x / 3 + y / 2) % 5) == 0;
                let r = if block { 20 } else { ((y * 5 + x * 3) % 200 + 40) as u8 };
                let g = if block { 25 } else { ((y * 3 + 70) % 220 + 20) as u8 };
                let b = if block { 30 } else { ((y * 7 + x) % 230 + 15) as u8 };
                let i = (y * w + x) * 4;
                out[i] = r;
                out[i + 1] = g;
                out[i + 2] = b;
                out[i + 3] = 255;
            }
        }
        out
    }

    fn view(document: &[u8], w: usize, h: usize, top: usize) -> Vec<u8> {
        let rb = w * 4;
        document[top * rb..(top + h) * rb].to_vec()
    }

    #[test]
    fn stitches_downward_scroll_exactly() {
        let (w, h) = (48, 120);
        let document = doc(w, 400);
        let mut st = Stitcher::new(w, h, 2000);
        assert_eq!(st.push_frame(&view(&document, w, h, 0)), FrameResult::First);
        for top in (30..=270).step_by(30) {
            let res = st.push_frame(&view(&document, w, h, top));
            assert_eq!(res, FrameResult::Down(30), "top={top}");
            assert_eq!(st.height(), top + h);
        }
        // Final 10px step reaches the very bottom of the document (380..400 -> 10 new rows).
        assert_eq!(st.push_frame(&view(&document, w, h, 280)), FrameResult::Down(10));
        assert_eq!(st.height(), 400);
        assert_eq!(st.canvas(), document.as_slice());
    }

    #[test]
    fn unchanged_and_blank_frames_are_ignored() {
        let (w, h) = (48, 120);
        let document = doc(w, 400);
        let mut st = Stitcher::new(w, h, 2000);
        st.push_frame(&view(&document, w, h, 0));
        assert_eq!(st.push_frame(&view(&document, w, h, 0)), FrameResult::Unchanged);
        let blank = vec![250u8; w * h * 4];
        assert_eq!(st.push_frame(&blank), FrameResult::Blank);
        // state intact: a normal scroll still stitches from the original frame
        assert_eq!(st.push_frame(&view(&document, w, h, 30)), FrameResult::Down(30));
        assert_eq!(st.height(), 150);
    }

    #[test]
    fn too_fast_jump_is_rejected_and_recovers() {
        let (w, h) = (48, 120);
        let document = doc(w, 400);
        let mut st = Stitcher::new(w, h, 2000);
        st.push_frame(&view(&document, w, h, 0));
        // max_d = 120 - 30 = 90, so a 150px jump cannot be matched
        assert_eq!(st.push_frame(&view(&document, w, h, 150)), FrameResult::TooFast);
        assert_eq!(st.height(), 120);
        // previous frame was kept, so a normal step still works
        assert_eq!(st.push_frame(&view(&document, w, h, 30)), FrameResult::Down(30));
        assert_eq!(st.height(), 150);
        assert_eq!(&st.canvas()[..w * h * 4], &document[..w * h * 4]);
    }

    #[test]
    fn scrolling_up_prepends_new_rows() {
        let (w, h) = (48, 120);
        let document = doc(w, 400);
        let mut st = Stitcher::new(w, h, 2000);
        st.push_frame(&view(&document, w, h, 200));
        assert_eq!(st.push_frame(&view(&document, w, h, 170)), FrameResult::Up(30));
        assert_eq!(st.push_frame(&view(&document, w, h, 140)), FrameResult::Up(30));
        assert_eq!(st.height(), 180);
        let rb = w * 4;
        assert_eq!(st.canvas(), &document[140 * rb..320 * rb]);
    }

    #[test]
    fn scrolling_back_over_captured_area_does_not_duplicate() {
        let (w, h) = (48, 120);
        let document = doc(w, 400);
        let mut st = Stitcher::new(w, h, 2000);
        st.push_frame(&view(&document, w, h, 0));
        assert_eq!(st.push_frame(&view(&document, w, h, 30)), FrameResult::Down(30));
        assert_eq!(st.height(), 150);
        // back up to the very top: nothing new should be prepended
        assert_eq!(st.push_frame(&view(&document, w, h, 0)), FrameResult::Up(0));
        assert_eq!(st.height(), 150);
        assert_eq!(st.canvas(), &document[..w * h * 4 + 30 * w * 4]);
        // down again past the captured bottom: only the unseen rows are appended
        assert_eq!(st.push_frame(&view(&document, w, h, 60)), FrameResult::Down(30));
        assert_eq!(st.height(), 180);
        let rb = w * 4;
        assert_eq!(st.canvas(), &document[..180 * rb]);
    }

    #[test]
    fn max_height_stops_stitching() {
        let (w, h) = (48, 120);
        let document = doc(w, 400);
        let mut st = Stitcher::new(w, h, 200);
        st.push_frame(&view(&document, w, h, 0));
        assert_eq!(st.push_frame(&view(&document, w, h, 30)), FrameResult::Down(30));
        assert_eq!(st.push_frame(&view(&document, w, h, 60)), FrameResult::Down(30));
        assert_eq!(st.height(), 180);
        assert_eq!(st.push_frame(&view(&document, w, h, 90)), FrameResult::Full);
        assert_eq!(st.height(), 180);
    }

    #[test]
    fn bar_buttons_stay_inside_the_bar() {
        let (finish, cancel) = bar_buttons();
        assert!(finish.x >= 0 && finish.right() < cancel.x);
        assert!(cancel.right() <= BAR_W - 6);
        assert_eq!(finish.y, cancel.y);
        assert_eq!(finish.w, 36);
    }
}
