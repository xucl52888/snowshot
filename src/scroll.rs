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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tiny_skia::Pixmap;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, EndPaint, ScreenToClient, HBRUSH, PAINTSTRUCT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, IsWindowEnabled, SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_WHEEL,
    MOUSEINPUT, VK_ESCAPE, VK_RETURN,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::capture;
use crate::geom::IRect;
use crate::render;
use crate::theme;

pub const TICK_MS: u32 = 50;
const BAR_W: i32 = 452;
const BAR_H: i32 = 44;
const EDGE: i32 = 4;
const TIMER_ID: usize = 1;
const AUTO_TIMER_ID: usize = 2;
const AUTO_TICK_MS: u32 = 10;
/// Auto-scroll speed target, in viewport heights per second.
const AUTO_TARGET_VIEWPORT_PER_SEC: f64 = 0.8;
/// Initial guess for how much one wheel notch scrolls (fraction of viewport).
const AUTO_ASSUMED_PX_PER_NOTCH: f64 = 0.15;
const AUTO_QUICK_SAMPLE_MS: f64 = 64.0;
const AUTO_SAMPLE_MS: f64 = 320.0;
const AUTO_MIN_INTERVAL_MS: f64 = 10.0;
const AUTO_MAX_INTERVAL_MS: f64 = 200.0;
const AUTO_START_GRACE_MS: u64 = 450;
const AUTO_BOTTOM_MS: u64 = 900;
const AUTO_CHANGE_HOLD_MS: u64 = 3000;
/// Tag put into synthetic wheel input so it can be told apart from the user.
const SYNTH_WHEEL_MARK: usize = 0x5253_4854;
const WHEEL_NOTCH: i32 = 120;
const MAX_FAILS: u32 = 12;
const MAX_CANVAS_BYTES: usize = 192 * 1024 * 1024;
const MAX_CANVAS_H: usize = 36000;

const BAR_CLASS: &str = "SnowShotScrollBar";
const EDGE_CLASS: &str = "SnowShotScrollEdge";

// ---------------------------------------------------------------------------
// Stitcher (pure logic, unit-tested)
//
// The matching core follows the same ideas as SnowAir's LongMatch: frames are
// sampled into compact luminance/colour profiles, only pixels that actually
// changed between consecutive frames vote, static top/bottom bands (sticky
// headers, footers, scrollbars) are ignored, and a frame's landing position is
// decided against the already stitched canvas (not only against the previous
// frame) with a uniqueness check.  Growing the canvas overwrites a small
// overlap strip with the newest pixels so seams disappear.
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

/// Grey-level difference treated as "same content".
const MATCH_TOL: i32 = 6;
/// Max fraction of mismatching changed pixels for a shift to be accepted.
const ACCEPT_BAD: f64 = 0.55;
/// Second-best must be worse by this margin to be unambiguous.
const SECOND_GAP: f64 = 0.12;
/// Shifts larger than this fraction of the viewport are not used as a
/// prediction (they may still be recovered via the canvas).
const TRUSTED_PCT: usize = 75;
/// Search range for adjacent-frame shift estimation.
const SEARCH_PCT: usize = 80;
const MIN_OVERLAP_ROWS: usize = 24;
/// Luma tolerance when matching a frame against the stitched canvas.
const ANCHOR_TOL: i32 = 12;
const PLACE_BAD_CAP: f64 = 0.55;
const PLACE_GAP: f64 = 0.06;
const TIE_EPS: f64 = 0.02;
const TIE_SPAN: i64 = 40;
/// Consecutive frames that clearly moved but could not be placed before we
/// append them geometrically (page-down jumps).
const RELOCALIZE: u32 = 10;

fn sample_cols(w: usize) -> (usize, usize) {
    let mut cols = (w / 3).clamp(32, 320);
    if cols > w {
        cols = w;
    }
    let step = (w / cols).max(1);
    (cols, step)
}

#[derive(Clone, Default)]
struct FrameProfile {
    cols: usize,
    /// Sampled luminance, `cols * h`.
    lum: Vec<u8>,
    /// Sampled colour, `cols * h * 3` (r, g, b).
    rgb: Vec<u8>,
    /// 1 where this sample changed compared with the previous frame.
    mask: Vec<u8>,
    /// Number of changed samples per row.
    row_mask: Vec<u32>,
}

impl FrameProfile {
    fn build(frame: &[u8], w: usize, h: usize) -> Self {
        let (cols, step_x) = sample_cols(w);
        let mut lum = vec![0u8; cols * h];
        let mut rgb = vec![0u8; cols * h * 3];
        for y in 0..h {
            let row = &frame[y * w * 4..(y + 1) * w * 4];
            for c in 0..cols {
                let mut x = c * step_x + step_x / 2;
                if x >= w {
                    x = w - 1;
                }
                let p = &row[x * 4..x * 4 + 3];
                let i = y * cols + c;
                lum[i] = ((p[0] as u32 * 77 + p[1] as u32 * 150 + p[2] as u32 * 29) >> 8) as u8;
                rgb[i * 3] = p[0];
                rgb[i * 3 + 1] = p[1];
                rgb[i * 3 + 2] = p[2];
            }
        }
        Self {
            cols,
            lum,
            rgb,
            mask: vec![0u8; cols * h],
            row_mask: vec![0u32; h],
        }
    }

    fn same_as(&self, o: &FrameProfile) -> bool {
        self.cols == o.cols && self.lum == o.lum && self.rgb == o.rgb
    }

    fn mark_changed(&mut self, prev: &FrameProfile) {
        let n = self.lum.len();
        let h = self.row_mask.len();
        if prev.cols != self.cols || prev.lum.len() != n {
            self.mask.fill(1);
            for r in 0..h {
                self.row_mask[r] = self.cols as u32;
            }
            return;
        }
        let cols = self.cols;
        for r in 0..h {
            let base = r * cols;
            let mut cnt = 0u32;
            for c in 0..cols {
                let i = base + c;
                let dl = (self.lum[i] as i32 - prev.lum[i] as i32).abs();
                let j = i * 3;
                let dr = (self.rgb[j] as i32 - prev.rgb[j] as i32).abs()
                    + (self.rgb[j + 1] as i32 - prev.rgb[j + 1] as i32).abs()
                    + (self.rgb[j + 2] as i32 - prev.rgb[j + 2] as i32).abs();
                let m = if dl > 4 || dr > 12 { 1u8 } else { 0u8 };
                self.mask[i] = m;
                cnt += m as u32;
            }
            self.row_mask[r] = cnt;
        }
    }

    /// Rows that contain horizontal detail (luma range >= 12).
    fn textured_rows(&self, h: usize) -> usize {
        let cols = self.cols;
        if cols < 2 {
            return 0;
        }
        let mut count = 0usize;
        for y in 0..h {
            let row = &self.lum[y * cols..(y + 1) * cols];
            let mut mn = 255u8;
            let mut mx = 0u8;
            for &v in row {
                mn = mn.min(v);
                mx = mx.max(v);
            }
            if mx - mn >= 12 {
                count += 1;
            }
        }
        count
    }
}

/// Rows identical to the previous frame at the top or bottom, ignoring the
/// 1px window border and the right-hand scrollbar strip (they repaint on their
/// own and would otherwise look like "changed content").
fn identical_edge_run(a: &[u8], b: &[u8], w: usize, h: usize, from_bottom: bool) -> usize {
    if w < 8 || h < 4 {
        return 0;
    }
    let right_ignore = (w / 40).clamp(16, 40);
    let x0 = 1usize;
    let x1 = (x0 + 8).max(w.saturating_sub(right_ignore)).min(w);
    if x1 <= x0 {
        return 0;
    }
    let row_bytes = w * 4;
    let mut run = 0usize;
    for i in 0..h {
        let y = if from_bottom { h - 1 - i } else { i };
        let a0 = y * row_bytes + x0 * 4;
        let a1 = y * row_bytes + x1 * 4;
        if a[a0..a1] != b[a0..a1] {
            break;
        }
        run += 1;
    }
    run
}

/// Is a static band at the top/bottom a real sticky bar (has texture and the
/// content directly inside it really changed), rather than empty margin?
fn edge_is_bar(cur: &FrameProfile, h: usize, cols: usize, run: usize, from_top: bool) -> bool {
    if run < 6 || run >= h * 9 / 10 {
        return false;
    }
    let step = (run / 8).max(1);
    let mut tex = 0.0f64;
    let mut n = 0usize;
    let mut i = 0usize;
    while i < run {
        let y = if from_top { i } else { h - 1 - i };
        let row = &cur.lum[y * cols..(y + 1) * cols];
        let mut mn = 255u8;
        let mut mx = 0u8;
        for &v in row {
            mn = mn.min(v);
            mx = mx.max(v);
        }
        tex += (mx - mn) as f64;
        n += 1;
        i += step;
    }
    if n == 0 || tex / (n as f64) < 8.0 {
        return false;
    }
    let mut inside_changed = 0usize;
    for i in 0..4usize {
        let y = if from_top {
            run + i
        } else {
            match h.checked_sub(run + i + 2) {
                Some(v) => v,
                None => continue,
            }
        };
        if y < h && cur.row_mask[y] > 0 {
            inside_changed += 1;
        }
    }
    inside_changed > 0
}

#[derive(Clone, Copy, Default)]
struct Step {
    shift: i64,
    static_top: usize,
    static_bottom: usize,
    top_is_bar: bool,
    bottom_is_bar: bool,
    confident: bool,
    out_of_range: bool,
}

struct Matcher;

impl Matcher {
    /// Estimate how far the content moved between two consecutive frames.
    /// A positive `shift` means content moved down (page scrolled up); the
    /// frame's top in canvas coordinates moves up accordingly.
    fn match_step(
        prev: &FrameProfile,
        prev_pixels: &[u8],
        cur: &FrameProfile,
        cur_pixels: &[u8],
        w: usize,
        h: usize,
        hint: i64,
        have_hint: bool,
    ) -> Step {
        let mut st = Step::default();
        let cols = prev.cols;
        if h < 24 || cols < 8 || cur.cols != cols || prev.lum.len() != cols * h || cur.lum.len() != cols * h {
            return st;
        }
        if prev_pixels.len() != w * h * 4 || cur_pixels.len() != w * h * 4 {
            return st;
        }
        st.static_top = identical_edge_run(prev_pixels, cur_pixels, w, h, false);
        st.static_bottom = identical_edge_run(prev_pixels, cur_pixels, w, h, true);

        // Index of changed sample points, grouped by row.
        let mut mask_cols: Vec<u16> = Vec::new();
        let mut row_begin: Vec<u32> = vec![0; h + 1];
        let mut active_rows = 0usize;
        for r in 0..h {
            row_begin[r] = mask_cols.len() as u32;
            let base = r * cols;
            let mut n = 0usize;
            for c in 0..cols {
                if cur.mask[base + c] != 0 {
                    mask_cols.push(c as u16);
                    n += 1;
                }
            }
            if n > 0 {
                active_rows += 1;
            }
        }
        row_begin[h] = mask_cols.len() as u32;
        let masked = mask_cols.len();
        if masked == 0 {
            return st;
        }
        if active_rows < (h / 16).max(12) || masked < 400 {
            return st;
        }
        st.top_is_bar = edge_is_bar(cur, h, cols, st.static_top, true);
        st.bottom_is_bar = edge_is_bar(cur, h, cols, st.static_bottom, false);

        // Sticky bars are not document content: never compare them.
        let skip_top = st.static_top.min(h);
        let skip_bottom = st.static_bottom.min(h.saturating_sub(skip_top));
        let min_overlap = MIN_OVERLAP_ROWS.max(h / 6);
        let max_shift = ((h * SEARCH_PCT) / 100).max(8) as i64;
        let skip_delta = |r: usize, d: i64| -> Option<usize> {
            let rr = r as i64 + d;
            if rr < skip_top as i64 || rr >= (h - skip_bottom) as i64 {
                None
            } else {
                Some(rr as usize)
            }
        };

        // Coarse pass: sparse changed samples from the previous frame.
        let mut samples: Vec<(u16, u16, u8)> = Vec::new();
        let row_step = (h / 180).max(1);
        let mut r = 0usize;
        while r < h {
            if r >= skip_top && r < h - skip_bottom {
                let b = row_begin[r] as usize;
                let e = row_begin[r + 1] as usize;
                if e > b {
                    let stride = ((e - b) / 12).max(1);
                    let mut i = b;
                    while i < e && samples.len() < 4096 {
                        let c = mask_cols[i] as usize;
                        samples.push((r as u16, c as u16, prev.lum[r * cols + c]));
                        i += stride;
                    }
                }
            }
            if samples.len() >= 4096 {
                break;
            }
            r += row_step;
        }
        if samples.len() < 64 {
            return st;
        }

        let coarse_bad = |d: i64| -> f64 {
            let mut matched = 0i64;
            let mut total = 0i64;
            for &(sr, sc, v) in &samples {
                let Some(rr) = skip_delta(sr as usize, d) else {
                    continue;
                };
                let cv = cur.lum[rr * cols + sc as usize];
                if (v as i32 - cv as i32).abs() <= MATCH_TOL {
                    matched += 1;
                }
                total += 1;
            }
            if total < (samples.len() / 6).max(48) as i64 {
                return 1e9;
            }
            1.0 - matched as f64 / total as f64
        };

        let mut peaks: Vec<(i64, f64)> = Vec::new();
        let mut d = -max_shift;
        while d <= max_shift {
            let s = coarse_bad(d);
            if s < 1e8 {
                peaks.push((d, s));
            }
            d += 1;
        }
        if peaks.is_empty() {
            return st;
        }
        let hint_scale = (h / 8).max(8) as f64;
        let rank = |dd: i64, bad: f64| -> f64 {
            if !have_hint {
                bad
            } else {
                let dev = ((dd - hint).abs() as f64 / hint_scale).min(1.0);
                bad + 0.15 * dev
            }
        };
        peaks.sort_by(|a, b| {
            rank(a.0, a.1)
                .partial_cmp(&rank(b.0, b.1))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.0.abs().cmp(&b.0.abs()))
        });
        let mut cands: Vec<i64> = vec![0];
        let mut centers: Vec<i64> = Vec::new();
        for &(pd, _) in &peaks {
            if centers.iter().any(|&c| (c - pd).abs() < 8) {
                continue;
            }
            centers.push(pd);
            for k in -2..=2 {
                cands.push(pd + k);
            }
            if centers.len() >= 2 {
                break;
            }
        }
        cands.sort_unstable();
        cands.dedup();

        let fine_bad = |d: i64| -> f64 {
            if d.abs() >= h as i64 {
                return 1e9;
            }
            let r0 = (-d).max(0) as usize;
            let r1 = (h as i64 - d).clamp(0, h as i64) as usize;
            if r1 <= r0 || r1 - r0 < min_overlap {
                return 1e9;
            }
            let mut rows: Vec<(u32, u32)> = Vec::new();
            for rr0 in r0..r1 {
                if rr0 < skip_top || rr0 >= h - skip_bottom {
                    continue;
                }
                let Some(rr) = skip_delta(rr0, d) else {
                    continue;
                };
                let b = row_begin[rr0] as usize;
                let e = row_begin[rr0 + 1] as usize;
                if e <= b {
                    continue;
                }
                let mut miss = 0u32;
                for &mc in &mask_cols[b..e] {
                    let c = mc as usize;
                    let av = prev.lum[rr0 * cols + c] as i32;
                    let cv = cur.lum[rr * cols + c] as i32;
                    if (av - cv).abs() > MATCH_TOL {
                        miss += 1;
                    }
                }
                rows.push(((e - b) as u32, miss));
            }
            if rows.len() < (min_overlap / 2).max(8) {
                return 1e9;
            }
            rows.sort_by(|a, b| {
                (a.1 as f64 / a.0 as f64)
                    .partial_cmp(&(b.1 as f64 / b.0 as f64))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            let keep = (rows.len() * 9 / 10).max(1);
            let mut total = 0u64;
            let mut miss = 0u64;
            for &(n, m) in &rows[..keep] {
                total += n as u64;
                miss += m as u64;
            }
            if total == 0 {
                return 1e9;
            }
            miss as f64 / total as f64
        };

        let mut best_d = 0i64;
        let mut best_bad = 1e9f64;
        for &dd in &cands {
            if dd.abs() > max_shift {
                continue;
            }
            let c = fine_bad(dd);
            if c >= 1e8 {
                continue;
            }
            if c < best_bad - 0.003 || (c <= best_bad + 0.003 && rank(dd, c) < rank(best_d, best_bad)) {
                best_bad = best_bad.min(c);
                best_d = dd;
            }
        }
        if best_bad > 1e8 {
            return st;
        }
        let mut second_bad = 1e9f64;
        let mut second_d = 0i64;
        for &dd in &cands {
            if (dd - best_d).abs() < 6 {
                continue;
            }
            let c = fine_bad(dd);
            if c < second_bad {
                second_bad = c;
                second_d = dd;
            }
        }
        if best_d == 0 {
            return st;
        }
        if best_bad > ACCEPT_BAD {
            return st;
        }
        if second_bad < best_bad + SECOND_GAP && (second_d - best_d).abs() >= 8 {
            return st;
        }
        if best_d.abs() > (h * TRUSTED_PCT / 100) as i64 {
            st.out_of_range = true;
            st.shift = best_d;
            return st;
        }
        st.shift = best_d;
        st.confident = true;
        st
    }
}

#[derive(Clone, Copy, Default)]
struct Placed {
    ok: bool,
    top: i64,
}

pub struct Stitcher {
    w: usize,
    h: usize,
    row_bytes: usize,
    cols: usize,
    canvas: Vec<u8>,
    /// Sampled luminance mirror of the canvas, `cols * height`.
    canvas_lum: Vec<u8>,
    height: usize,
    /// Canvas row of the previous baseline frame's first row.
    pos: i64,
    /// Predicted canvas row for the next frame's first row.
    predicted: i64,
    prev: FrameProfile,
    prev_pixels: Vec<u8>,
    started: bool,
    too_long: bool,
    fixed_top: usize,
    fixed_bottom: usize,
    cand_top: usize,
    cand_bottom: usize,
    top_hits: u32,
    bottom_hits: u32,
    top_miss: u32,
    bottom_miss: u32,
    last_shift: i64,
    have_shift: bool,
    lost_motion: u32,
    last_motion: i64,
    max_height: usize,
}

impl Stitcher {
    pub fn new(w: usize, h: usize, max_height: usize) -> Self {
        let cols = sample_cols(w).0;
        Self {
            w,
            h,
            row_bytes: w * 4,
            cols,
            canvas: Vec::new(),
            canvas_lum: Vec::new(),
            height: 0,
            pos: 0,
            predicted: 0,
            prev: FrameProfile::default(),
            prev_pixels: Vec::new(),
            started: false,
            too_long: false,
            fixed_top: 0,
            fixed_bottom: 0,
            cand_top: 0,
            cand_bottom: 0,
            top_hits: 0,
            bottom_hits: 0,
            top_miss: 0,
            bottom_miss: 0,
            last_shift: 0,
            have_shift: false,
            lost_motion: 0,
            last_motion: 0,
            max_height: max_height.max(h),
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

    /// Pixels the last pushed frame moved on the canvas (0 when it was not
    /// accepted). Used by the auto-scroll speed controller.
    pub fn last_moved_px(&self) -> usize {
        self.last_motion.unsigned_abs() as usize
    }

    fn content_top(&self) -> usize {
        self.fixed_top
    }

    fn content_bottom(&self) -> usize {
        (self.fixed_top + 8).max(self.h.saturating_sub(self.fixed_bottom))
    }

    fn set_baseline(&mut self, cur: FrameProfile, frame: &[u8]) {
        self.prev = cur;
        self.prev_pixels.clear();
        self.prev_pixels.extend_from_slice(frame);
    }

    fn trim_bottom(&mut self, rows: usize) {
        let rows = rows.min(self.height.saturating_sub(1));
        if rows == 0 {
            return;
        }
        self.canvas.truncate(self.canvas.len() - rows * self.row_bytes);
        self.canvas_lum.truncate(self.canvas_lum.len() - rows * self.cols);
        self.height -= rows;
    }

    fn trim_top(&mut self, rows: usize) {
        let rows = rows.min(self.height.saturating_sub(1));
        if rows == 0 {
            return;
        }
        self.canvas.drain(..rows * self.row_bytes);
        self.canvas_lum.drain(..rows * self.cols);
        self.height -= rows;
    }

    fn splice_crop(content_h: usize, grow: usize) -> usize {
        let quarter = (content_h + 3) / 4;
        (content_h / 2).max(quarter + grow).clamp(1, content_h)
    }

    /// Fraction of masked pixels that disagree with the canvas when the frame
    /// is placed at `frame_top`.  Returns 1e9 when there is not enough overlap
    /// to judge.
    fn canvas_bad_at(&self, cur: &FrameProfile, frame_top: i64, row_step: usize, col_step: usize) -> f64 {
        let h = self.h;
        let cols = self.cols;
        let mut matched = 0i64;
        let mut total = 0i64;
        let mut rows = 0i64;
        let mut r = 0usize;
        while r < h {
            let cy = frame_top + r as i64;
            if cy >= 0 && (cy as usize) < self.height && cur.row_mask[r] > 0 {
                let base = r * cols;
                let cbase = cy as usize * cols;
                let mut used = false;
                let mut c = 0usize;
                while c < cols {
                    if cur.mask[base + c] != 0 {
                        let lf = cur.lum[base + c] as i32;
                        let lc = self.canvas_lum[cbase + c] as i32;
                        if (lf - lc).abs() <= ANCHOR_TOL {
                            matched += 1;
                        }
                        total += 1;
                        used = true;
                    }
                    c += col_step;
                }
                if used {
                    rows += 1;
                }
            }
            r += row_step;
        }
        let need_rows = 6usize.max((h / 8).max(16) / row_step.max(1));
        let need_total = 48usize.max(200 / (row_step * col_step).max(1));
        if (total as usize) < need_total || (rows as usize) < need_rows {
            return 1e9;
        }
        1.0 - matched as f64 / total as f64
    }

    fn geometric_top(&self, predicted: i64) -> i64 {
        let append_side = predicted + self.h as i64 / 2 >= self.height as i64 / 2;
        if append_side {
            self.height as i64 - self.content_top() as i64
        } else {
            -(self.content_bottom() as i64)
        }
    }

    fn scan_around(&self, cur: &FrameProfile, predicted: i64, win: i64) -> Placed {
        let h = self.h as i64;
        let ch = self.height as i64;
        let min_span = 48i64.max(h / 6);
        let lo = (-h + min_span).max(predicted - win);
        let hi = (ch - min_span).min(predicted + win);
        if hi < lo {
            return Placed::default();
        }
        let step = ((hi - lo) / 100).max(2);
        let mut scan: Vec<(i64, f64)> = Vec::new();
        let mut top = lo;
        while top <= hi {
            let bad = self.canvas_bad_at(cur, top, 4, 4);
            if bad < 1e8 {
                scan.push((top, bad));
            }
            top += step;
        }
        if scan.is_empty() {
            return Placed::default();
        }
        let mut bi = 0usize;
        for i in 1..scan.len() {
            if scan[i].1 < scan[bi].1 {
                bi = i;
            }
        }
        let mut best_top = scan[bi].0;
        let mut best_bad = scan[bi].1;
        let refine_lo = lo.max(best_top - step);
        let refine_hi = hi.min(best_top + step);
        let mut t = refine_lo;
        while t <= refine_hi {
            let bad = self.canvas_bad_at(cur, t, 1, 2);
            if bad < best_bad {
                best_bad = bad;
                best_top = t;
            }
            t += 1;
        }
        if best_bad > PLACE_BAD_CAP {
            return Placed::default();
        }
        // Uniqueness: a far-away alternative must be clearly worse.
        let mut alt_bad = 1e9f64;
        for &(st, sb) in &scan {
            if (st - best_top).abs() < 8 {
                continue;
            }
            alt_bad = alt_bad.min(sb);
        }
        if alt_bad >= best_bad + PLACE_GAP || alt_bad >= 1e8 {
            return Placed {
                ok: true,
                top: best_top,
            };
        }
        // Equally good positions: scrolling is continuous, prefer the one
        // nearest the prediction; reject when ties are far apart.
        let mut tie_top = best_top;
        let mut tie_dist = (best_top - predicted).abs();
        for &(st, sb) in &scan {
            if sb > best_bad + TIE_EPS {
                continue;
            }
            let d = (st - predicted).abs();
            if d < tie_dist {
                tie_dist = d;
                tie_top = st;
            }
        }
        let mut far_tie = false;
        for &(st, sb) in &scan {
            if sb > best_bad + TIE_EPS {
                continue;
            }
            if (st - tie_top).abs() > TIE_SPAN {
                far_tie = true;
            }
        }
        if !far_tie && tie_dist <= 48.max(h / 6) {
            return Placed {
                ok: true,
                top: tie_top,
            };
        }
        Placed::default()
    }

    fn locate(&self, cur: &FrameProfile, predicted: i64, win: i64) -> Placed {
        let h = self.h as i64;
        let min_span = 48i64.max(h / 6);
        let overlap_rows = (self.height as i64).min(predicted + h) - predicted.max(0);
        if overlap_rows < min_span.max(h / 4) {
            return Placed {
                ok: true,
                top: self.geometric_top(predicted),
            };
        }
        let mut out = self.scan_around(cur, predicted, win);
        if !out.ok {
            out = self.scan_around(cur, predicted, (h / 2).max(96));
        }
        out
    }

    fn grow_down(&mut self, frame: &[u8], cur: &FrameProfile) -> Option<usize> {
        let ct = self.content_top();
        let cb = self.content_bottom();
        let content_h = cb.saturating_sub(ct);
        let need = (self.pos + cb as i64 - self.height as i64).max(0) as usize;
        let grow = need.min(content_h);
        if grow == 0 {
            return Some(0);
        }
        let crop = Self::splice_crop(content_h, grow);
        let overlap = crop.saturating_sub(grow).min(self.height.saturating_sub(1));
        let take = overlap + grow;
        let src_top = ct.max(cb.saturating_sub(take));
        let actual = cb.saturating_sub(src_top);
        if actual == 0 {
            return Some(0);
        }
        let net = actual.saturating_sub(overlap);
        if self.height + net > self.max_height {
            self.too_long = true;
            return None;
        }
        if overlap > 0 {
            self.trim_bottom(overlap);
        }
        let rb = self.row_bytes;
        self.canvas
            .extend_from_slice(&frame[src_top * rb..(src_top + actual) * rb]);
        let cols = self.cols;
        self.canvas_lum
            .extend_from_slice(&cur.lum[src_top * cols..(src_top + actual) * cols]);
        self.height += actual;
        Some(net)
    }

    fn grow_up(&mut self, frame: &[u8], cur: &FrameProfile) -> Option<usize> {
        let ct = self.content_top();
        let cb = self.content_bottom();
        let content_h = cb.saturating_sub(ct);
        let need = (-(self.pos + ct as i64)).max(0) as usize;
        let grow = need.min(content_h);
        if grow == 0 {
            return Some(0);
        }
        let crop = Self::splice_crop(content_h, grow);
        let overlap = crop.saturating_sub(grow).min(self.height.saturating_sub(1));
        let take = overlap + grow;
        let src_end = cb.min(ct + take);
        let actual = src_end.saturating_sub(ct);
        if actual == 0 {
            return Some(0);
        }
        let net = actual.saturating_sub(overlap);
        if self.height + net > self.max_height {
            self.too_long = true;
            return None;
        }
        if overlap > 0 {
            self.trim_top(overlap);
        }
        let rb = self.row_bytes;
        let cols = self.cols;
        self.canvas
            .splice(0..0, frame[ct * rb..(ct + actual) * rb].iter().copied());
        self.canvas_lum
            .splice(0..0, cur.lum[ct * cols..(ct + actual) * cols].iter().copied());
        self.height += actual;
        self.pos += net as i64;
        Some(net)
    }

    /// Sticky top/bottom bars are recognised only when the same textured band
    /// stays static on several consecutive frames while inner content moves.
    fn update_bands(&mut self, s: &Step) {
        fn upd(
            run: usize,
            is_bar: bool,
            fixed: &mut usize,
            cand: &mut usize,
            hits: &mut u32,
            miss: &mut u32,
            h: usize,
        ) {
            let cap = (h * 2 / 5).max(8);
            if run >= 6 && is_bar && run <= cap {
                if (*cand as i64 - run as i64).abs() <= 3 {
                    *hits += 1;
                } else {
                    *cand = run;
                    *hits = 1;
                }
                *miss = 0;
                if *fixed == 0 {
                    if *hits >= 2 || run >= 24 {
                        *fixed = *cand;
                    }
                } else if *hits >= 2 && (*cand as i64 - *fixed as i64).abs() > 2 {
                    *fixed = *cand;
                }
            } else {
                *hits = 0;
                if *fixed > 0 && run + 6 >= *fixed {
                    *miss = 0;
                    return;
                }
                *miss += 1;
                if *miss >= 3 {
                    *fixed = 0;
                    *cand = 0;
                    *hits = 0;
                    *miss = 0;
                }
            }
        }
        let h = self.h;
        upd(
            s.static_top,
            s.top_is_bar,
            &mut self.fixed_top,
            &mut self.cand_top,
            &mut self.top_hits,
            &mut self.top_miss,
            h,
        );
        upd(
            s.static_bottom,
            s.bottom_is_bar,
            &mut self.fixed_bottom,
            &mut self.cand_bottom,
            &mut self.bottom_hits,
            &mut self.bottom_miss,
            h,
        );
        if self.fixed_top + self.fixed_bottom > h * 3 / 5 {
            self.fixed_top = 0;
            self.fixed_bottom = 0;
            self.cand_top = 0;
            self.cand_bottom = 0;
            self.top_hits = 0;
            self.bottom_hits = 0;
        }
    }

    pub fn push_frame(&mut self, frame: &[u8]) -> FrameResult {
        self.last_motion = 0;
        if self.w == 0 || self.h == 0 || frame.len() != self.w * self.h * 4 {
            return FrameResult::Unchanged;
        }
        if self.too_long {
            return FrameResult::Full;
        }
        let mut cur = FrameProfile::build(frame, self.w, self.h);
        if cur.textured_rows(self.h) < 3 {
            return FrameResult::Blank;
        }
        if !self.started {
            self.canvas.clear();
            self.canvas.extend_from_slice(frame);
            self.canvas_lum = cur.lum.clone();
            self.height = self.h;
            self.pos = 0;
            self.predicted = 0;
            self.set_baseline(cur, frame);
            self.started = true;
            return FrameResult::First;
        }
        if cur.same_as(&self.prev) {
            return FrameResult::Unchanged;
        }
        cur.mark_changed(&self.prev);

        let step = Matcher::match_step(
            &self.prev,
            &self.prev_pixels,
            &cur,
            frame,
            self.w,
            self.h,
            self.last_shift,
            self.have_shift,
        );
        let trusted = step.confident && !step.out_of_range;
        if trusted {
            self.predicted -= step.shift;
        }
        let changed_rows = cur.row_mask.iter().filter(|&&n| n > 0).count();
        let saw_motion = step.shift != 0 || changed_rows >= (self.h / 8).max(8);

        let win = if trusted {
            (self.h / 24).max(32) as i64
        } else {
            (self.h / 2).max(96) as i64
        };
        let mut placed = self.locate(&cur, self.predicted, win);
        if !placed.ok && saw_motion {
            self.lost_motion += 1;
            if self.lost_motion >= RELOCALIZE {
                // The page moved but the canvas has no usable overlap (e.g. a
                // page-down jump): append geometrically rather than stall.
                self.lost_motion = 0;
                let top = self.geometric_top(self.predicted);
                placed = Placed { ok: true, top };
            }
        }
        if !placed.ok {
            self.set_baseline(cur, frame);
            return if saw_motion {
                FrameResult::TooFast
            } else {
                FrameResult::Unchanged
            };
        }
        self.lost_motion = 0;

        let old_pos = self.pos;
        self.pos = placed.top;
        let shift = old_pos - self.pos;
        let mut result = if shift < 0 {
            FrameResult::Down(0)
        } else if shift > 0 {
            FrameResult::Up(0)
        } else {
            FrameResult::Unchanged
        };
        if shift != 0 {
            self.update_bands(&step);
            if self.pos + (self.content_bottom() as i64) > self.height as i64 {
                match self.grow_down(frame, &cur) {
                    Some(d) => result = FrameResult::Down(d),
                    None => return FrameResult::Full,
                }
            } else if self.pos + (self.content_top() as i64) < 0 {
                match self.grow_up(frame, &cur) {
                    Some(d) => result = FrameResult::Up(d),
                    None => return FrameResult::Full,
                }
            }
        }
        self.predicted = self.pos;
        self.last_shift = shift;
        self.last_motion = shift;
        self.have_shift = true;
        self.set_baseline(cur, frame);
        result
    }
}

// ---------------------------------------------------------------------------
// Capture worker: grabs and stitches off the UI thread
// ---------------------------------------------------------------------------

/// One stitched frame's outcome, handed from the capture worker to the UI.
#[derive(Clone, Copy, Debug)]
struct FrameOutcome {
    res: FrameResult,
    moved: usize,
    height: usize,
}

enum WorkerMsg {
    Frame(FrameOutcome),
    Failed(String),
}

/// Background capture loop. Keeping GDI capture + pixel matching here means
/// the control-bar timer only drains results, so large regions never stall the
/// window, the auto-scroll pulse or the hover animations.
struct ScrollWorker {
    handle: Option<JoinHandle<Stitcher>>,
    stop: Arc<AtomicBool>,
    msgs: Arc<Mutex<Vec<WorkerMsg>>>,
    w: usize,
    h: usize,
    max_h: usize,
}

impl ScrollWorker {
    fn spawn(region: IRect, stitcher: Stitcher, w: usize, h: usize, max_h: usize) -> Option<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let msgs: Arc<Mutex<Vec<WorkerMsg>>> = Arc::new(Mutex::new(Vec::new()));
        let (stop_w, msgs_w) = (stop.clone(), msgs.clone());
        let handle = thread::Builder::new()
            .name("snowshot-scroll".into())
            .spawn(move || worker_loop(region, stitcher, &stop_w, &msgs_w))
            .ok()?;
        Some(Self {
            handle: Some(handle),
            stop,
            msgs,
            w,
            h,
            max_h,
        })
    }

    /// Take all pending messages (non-blocking).
    fn drain(&self) -> Vec<WorkerMsg> {
        let mut g = match self.msgs.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        std::mem::take(&mut *g)
    }

    /// Stop the worker, wait for an in-flight capture to finish, and take back
    /// the stitcher (or an empty one if the thread could not complete).
    fn shutdown(&mut self) -> Stitcher {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            if let Ok(st) = handle.join() {
                return st;
            }
            crate::log("scroll worker: thread panicked, canvas lost");
        }
        Stitcher::new(self.w, self.h, self.max_h)
    }
}

fn worker_loop(
    region: IRect,
    mut stitcher: Stitcher,
    stop: &AtomicBool,
    msgs: &Mutex<Vec<WorkerMsg>>,
) -> Stitcher {
    let push = |m: WorkerMsg| {
        if let Ok(mut g) = msgs.lock() {
            g.push(m);
        }
    };
    let mut cap = match capture::CaptureSurface::new(region.w, region.h) {
        Ok(c) => c,
        Err(e) => {
            push(WorkerMsg::Failed(format!("抓屏初始化失败: {e}")));
            return stitcher;
        }
    };
    let mut frame = vec![0u8; region.w as usize * region.h as usize * 4];
    let mut fails = 0u32;
    let period = Duration::from_millis(TICK_MS as u64);
    // First slot matches the old SetTimer cadence (fires one period after start).
    let mut next_due = Instant::now() + period;
    loop {
        // Sleep until the next slot in short slices so shutdown is prompt.
        while !stop.load(Ordering::Relaxed) {
            let now = Instant::now();
            if now >= next_due {
                break;
            }
            thread::sleep((next_due - now).min(Duration::from_millis(4)));
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let t0 = Instant::now();
        if let Err(e) = cap.grab(region.x, region.y) {
            fails += 1;
            crate::log(&format!("scroll capture failed: {e}"));
            if fails >= MAX_FAILS {
                push(WorkerMsg::Failed(e));
                break;
            }
        } else {
            fails = 0;
            // The DIB is BGRA; swap R/B (AVX2/SSE2) into the RGBA frame buffer
            // the stitcher expects.
            render::swap_rb(cap.bytes(), &mut frame);
            let res = stitcher.push_frame(&frame);
            let outcome = FrameOutcome {
                res,
                moved: stitcher.last_moved_px(),
                height: stitcher.height(),
            };
            if std::env::var_os("SNOWSHOT_DBG").is_some() {
                crate::log(&format!(
                    "scroll worker: frame {:?} height={} moved={} take_ms={:.2}",
                    res,
                    outcome.height,
                    outcome.moved,
                    t0.elapsed().as_secs_f64() * 1000.0
                ));
            }
            push(WorkerMsg::Frame(outcome));
            if matches!(res, FrameResult::Full) {
                break;
            }
        }
        next_due += period;
        let now = Instant::now();
        if next_due < now {
            next_due = now;
        }
    }
    stitcher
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

/// Auto-scroll (play / pause) button, placed left of the finish button.
pub fn bar_auto_button() -> IRect {
    let (finish, _) = bar_buttons();
    let y = (BAR_H - 36) / 2;
    IRect::new(finish.x - 4 - 36, y, 36, 36)
}

struct ScrollSession {
    bar: HWND,
    edges: [HWND; 4],
    region: IRect,
    worker: ScrollWorker,
    /// Latest stitched canvas height reported by the worker.
    height: usize,
    frame: Pixmap,
    present: Vec<u8>,
    /// UI scale of the control bar (physical pixels per 96-DPI logical pixel).
    scale: f32,
    status: String,
    warn: bool,
    hover: Option<usize>,
    hover_amt: [f32; 3],
    ui_last: Instant,
    btn_auto: IRect,
    btn_finish: IRect,
    btn_cancel: IRect,
    auto_on: bool,
    auto_done: bool,
    auto_started: Instant,
    auto_last_motion: Instant,
    auto_last_change: Instant,
    auto_window_start: Instant,
    auto_moved_px: f64,
    auto_total_moved: f64,
    auto_quick_samples: u32,
    auto_accum_ms: f64,
    auto_last_tick: Instant,
    auto_pulse_interval_ms: f64,
    auto_inject: bool,
    auto_stall_since: Option<Instant>,
    auto_target: HWND,
    auto_target_ms: Instant,
}

thread_local! {
    static SCROLL: RefCell<Option<ScrollSession>> = const { RefCell::new(None) };
}

fn cursor_pos(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam & 0xFFFF) as u16 as i16 as i32;
    let y = ((lparam >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x, y)
}

impl ScrollSession {
    /// Physical mouse coordinates -> logical bar coordinates.
    fn logical_pt(&self, x: i32, y: i32) -> (i32, i32) {
        if (self.scale - 1.0).abs() < 0.001 {
            (x, y)
        } else {
            ((x as f32 / self.scale).round() as i32, (y as f32 / self.scale).round() as i32)
        }
    }
}

fn redraw_bar(s: &mut ScrollSession) {
    // Everything below draws in 96-DPI logical coordinates; the draw guard maps
    // them onto the scaled frame (BAR_W x BAR_H logical, scaled physical).
    render::with_draw_scale(s.scale, || redraw_bar_scaled(s));
    crate::overlay::present_pixmap(s.bar, &s.frame, &mut s.present);
}

fn redraw_bar_scaled(s: &mut ScrollSession) {
    let (bw, bh) = (BAR_W as f32, BAR_H as f32);
    // Flat SnowAir-style bar: solid dark fill + hairline border, no shadow.
    render::fill_rect(&mut s.frame, 0.0, 0.0, bw, bh, theme::SURFACE);
    render::stroke_round_rect(
        &mut s.frame,
        0.5,
        0.5,
        bw - 1.0,
        bh - 1.0,
        9.5,
        1.0,
        theme::EDGE_BORDER,
    );

    // Status dot with a soft glow while auto-scroll is running.
    let (dot, pulse) = if s.warn {
        (theme::WARNING, 0.0)
    } else if s.auto_on {
        (
            theme::ACCENT,
            theme::pulse(s.auto_started.elapsed().as_secs_f32() * 1000.0, 1300.0),
        )
    } else {
        (theme::SUCCESS, 0.0)
    };
    if s.auto_on {
        render::fill_circle(
            &mut s.frame,
            18.0,
            22.0,
            5.2 + 3.4 * pulse,
            theme::alpha_over(dot, 0.26 * (1.0 - 0.55 * pulse)),
        );
    }
    render::fill_circle(
        &mut s.frame,
        18.0,
        22.0,
        4.0,
        if s.auto_on {
            theme::mix(dot, theme::ACCENT_BRIGHT, 0.35 + 0.65 * pulse)
        } else {
            dot
        },
    );

    // Status text, clipped to the room left of the buttons.
    let text_color = if s.warn {
        theme::WARNING
    } else {
        theme::mix(theme::TEXT_SECONDARY, theme::TEXT_PRIMARY, 0.75)
    };
    let max_w = (s.btn_auto.x - 34 - 8).max(20);
    render::draw_text_clipped(&mut s.frame, &s.status, 13.0, 400, 32, 22, max_w, text_color);

    // Buttons: auto-scroll toggle (2), finish (0), cancel (1).
    for (idx, rect, kind) in [
        (2usize, s.btn_auto, 0u8),
        (0usize, s.btn_finish, 1u8),
        (1usize, s.btn_cancel, 2u8),
    ] {
        let hot = s.hover_amt[idx].clamp(0.0, 1.0);
        let cx = rect.x as f32 + rect.w as f32 / 2.0;
        let cy = rect.y as f32 + rect.h as f32 / 2.0;
        match kind {
            0 => {
                // Neutral ghost button for play / pause.
                let fill_a = (14.0 + 24.0 * hot).round() as u8;
                let border_a = (26.0 + 40.0 * hot).round() as u8;
                render::fill_round_rect(
                    &mut s.frame,
                    rect.x as f32 + 1.0,
                    rect.y as f32 + 1.0,
                    rect.w as f32 - 2.0,
                    rect.h as f32 - 2.0,
                    10.0,
                    [255, 255, 255, fill_a],
                );
                render::stroke_round_rect(
                    &mut s.frame,
                    rect.x as f32 + 1.5,
                    rect.y as f32 + 1.5,
                    rect.w as f32 - 3.0,
                    rect.h as f32 - 3.0,
                    9.5,
                    1.0,
                    [255, 255, 255, border_a],
                );
                if s.auto_on {
                    render::draw_pause_icon(
                        &mut s.frame,
                        cx,
                        cy,
                        theme::mix(theme::ACCENT, theme::ACCENT_BRIGHT, hot),
                        0.80,
                    );
                } else {
                    render::draw_play_icon(
                        &mut s.frame,
                        cx + 1.0,
                        cy,
                        theme::mix(theme::TEXT_PRIMARY, [255, 255, 255, 255], hot),
                        0.80,
                    );
                }
            }
            1 => {
                let base = theme::mix(theme::SUCCESS, theme::SUCCESS_BRIGHT, hot);
                if hot > 0.01 {
                    render::fill_circle(
                        &mut s.frame,
                        cx,
                        cy,
                        12.2 + 1.6 * hot,
                        theme::alpha_over(theme::SUCCESS, 0.22 * hot),
                    );
                }
                render::fill_circle(&mut s.frame, cx, cy, 10.5, base);
                render::draw_check_icon(&mut s.frame, cx, cy, [255, 255, 255, 255], 0.80);
            }
            _ => {
                let base = theme::mix(theme::DANGER, theme::DANGER_BRIGHT, hot);
                if hot > 0.01 {
                    render::fill_circle(
                        &mut s.frame,
                        cx,
                        cy,
                        12.2 + 1.6 * hot,
                        theme::alpha_over(theme::DANGER, 0.22 * hot),
                    );
                }
                render::fill_circle(&mut s.frame, cx, cy, 10.5, base);
                render::draw_cross_icon(&mut s.frame, cx, cy, [255, 255, 255, 255], 0.74);
            }
        }
    }

}

/// Ease hover intensities towards the hovered button. Returns true on change.
fn ease_hover(s: &mut ScrollSession, dt_ms: f32) -> bool {
    let mut changed = false;
    for i in 0..3 {
        let target = if s.hover == Some(i) { 1.0 } else { 0.0 };
        let cur = s.hover_amt[i];
        if (cur - target).abs() > 0.002 {
            let next = theme::approach(cur, target, dt_ms, 46.0);
            s.hover_amt[i] = if (next - target).abs() < 0.004 { target } else { next };
            changed = true;
        }
    }
    changed
}

fn auto_target_px_per_sec(s: &ScrollSession) -> f64 {
    (s.region.h as f64 * AUTO_TARGET_VIEWPORT_PER_SEC).max(60.0)
}

/// Resolve the window under the region centre that should receive wheel
/// messages: walk top-level windows in z-order (skipping our own process,
/// hidden/disabled and click-through windows), then descend to the deepest
/// child at the screen point.
unsafe fn scroll_target_at(sx: i32, sy: i32) -> HWND {
    let self_pid = GetCurrentProcessId();
    let mut target: HWND = null_mut();
    let mut w = GetTopWindow(null_mut());
    let pass_through = (WS_EX_LAYERED | WS_EX_TRANSPARENT) as isize;
    while !w.is_null() {
        let mut pid = 0u32;
        GetWindowThreadProcessId(w, &mut pid);
        let ex = GetWindowLongPtrW(w, GWL_EXSTYLE);
        if pid != self_pid
            && IsWindowVisible(w) != 0
            && IsWindowEnabled(w) != 0
            && (ex & pass_through) != pass_through
        {
            let mut rc: RECT = zeroed();
            if GetWindowRect(w, &mut rc) != 0
                && sx >= rc.left
                && sx < rc.right
                && sy >= rc.top
                && sy < rc.bottom
            {
                target = w;
                break;
            }
        }
        w = GetWindow(w, GW_HWNDNEXT);
    }
    let mut guard = 0;
    while !target.is_null() && guard < 16 {
        let mut pt = POINT { x: sx, y: sy };
        if ScreenToClient(target, &mut pt) == 0 {
            break;
        }
        let child = ChildWindowFromPointEx(
            target,
            pt,
            CWP_SKIPINVISIBLE | CWP_SKIPDISABLED | CWP_SKIPTRANSPARENT,
        );
        if child.is_null() || child == target {
            break;
        }
        target = child;
        guard += 1;
    }
    target
}

fn auto_scroll_target(s: &mut ScrollSession, now: Instant, cx: i32, cy: i32) -> HWND {
    if !s.auto_target.is_null()
        && now.duration_since(s.auto_target_ms).as_millis() < 500
        && unsafe { IsWindow(s.auto_target) } != 0
    {
        return s.auto_target;
    }
    let t = unsafe { scroll_target_at(cx, cy) };
    s.auto_target = t;
    s.auto_target_ms = now;
    t
}

/// Deliver one wheel pulse. First try a posted WM_MOUSEWHEEL (does not move
/// the cursor or steal focus); if that has no effect the caller flips
/// `auto_inject` and we send real wheel input instead.
fn auto_send_wheel(s: &mut ScrollSession, delta: i32) {
    let cx = s.region.x + s.region.w / 2;
    let cy = s.region.y + s.region.h / 2;
    if s.auto_inject {
        unsafe {
            let mut cur: POINT = zeroed();
            let mut moved = false;
            if GetCursorPos(&mut cur) != 0 {
                let inside = cur.x >= s.region.x
                    && cur.x < s.region.x + s.region.w
                    && cur.y >= s.region.y
                    && cur.y < s.region.y + s.region.h;
                if !inside {
                    moved = SetCursorPos(cx, cy) != 0;
                }
            }
            let mi = MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: delta as u32,
                dwFlags: MOUSEEVENTF_WHEEL,
                time: 0,
                dwExtraInfo: SYNTH_WHEEL_MARK,
            };
            let input = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 { mi },
            };
            SendInput(1, &input, std::mem::size_of::<INPUT>() as i32);
            if moved {
                let _ = SetCursorPos(cur.x, cur.y);
            }
        }
    } else {
        let now = Instant::now();
        let target = auto_scroll_target(s, now, cx, cy);
        if target.is_null() {
            return;
        }
        let wp = ((delta as i16 as u16 as usize) << 16) as WPARAM;
        let lp = ((((cy as i16 as u16) as usize) << 16) | ((cx as i16 as u16) as usize)) as isize;
        if unsafe { PostMessageW(target, WM_MOUSEWHEEL, wp, lp) } == 0 {
            s.auto_target = null_mut();
        }
    }
}

fn toggle_auto(s: &mut ScrollSession) {
    if s.auto_on {
        s.auto_on = false;
        s.auto_done = false;
        let _ = unsafe { KillTimer(s.bar, AUTO_TIMER_ID) };
        s.status = format!("自动滚动已暂停 · 已拼接 {} px", s.height);
        s.warn = false;
        redraw_bar(s);
        crate::log("scroll auto: stopped");
        return;
    }
    let now = Instant::now();
    s.auto_on = true;
    s.auto_done = false;
    s.auto_started = now;
    s.auto_last_motion = now;
    s.auto_last_change = now;
    s.auto_window_start = now;
    s.auto_quick_samples = 1;
    s.auto_moved_px = 0.0;
    s.auto_total_moved = 0.0;
    s.auto_accum_ms = 0.0;
    s.auto_last_tick = now;
    s.auto_inject = false;
    s.auto_stall_since = None;
    s.auto_target = null_mut();
    let assumed = (s.region.h as f64 * AUTO_ASSUMED_PX_PER_NOTCH).max(48.0);
    let target = auto_target_px_per_sec(s);
    s.auto_pulse_interval_ms =
        (1000.0 * assumed / target).clamp(AUTO_MIN_INTERVAL_MS, AUTO_MAX_INTERVAL_MS);
    s.status = format!("自动滚动中 · 已拼接 {} px", s.height);
    s.warn = false;
    redraw_bar(s);
    let _ = unsafe { SetTimer(s.bar, AUTO_TIMER_ID, AUTO_TICK_MS, None) };
    crate::log(&format!(
        "scroll auto: started target={:.0}px/s interval={:.0}ms",
        target, s.auto_pulse_interval_ms
    ));
}

fn auto_pulse_tick(s: &mut ScrollSession) {
    if !s.auto_on || s.auto_done {
        return;
    }
    let now = Instant::now();
    let dt_ms = (now.duration_since(s.auto_last_tick).as_secs_f64() * 1000.0).clamp(0.0, 50.0);
    s.auto_last_tick = now;
    s.auto_accum_ms += dt_ms;

    // Closed-loop speed control: compare measured canvas movement with the
    // target and nudge the wheel pulse interval.
    let win_ms = if s.auto_quick_samples > 0 {
        AUTO_QUICK_SAMPLE_MS
    } else {
        AUTO_SAMPLE_MS
    };
    let elapsed_ms = now.duration_since(s.auto_window_start).as_secs_f64() * 1000.0;
    if elapsed_ms >= win_ms {
        let moved = std::mem::take(&mut s.auto_moved_px);
        s.auto_window_start = now;
        let elapsed = (elapsed_ms / 1000.0).max(0.005);
        if s.auto_quick_samples > 0 {
            s.auto_quick_samples -= 1;
        }
        let target = auto_target_px_per_sec(s);
        let since_start = now.duration_since(s.auto_started).as_millis() as u64;
        if moved <= 0.0 {
            // Only blame the posted-wheel path when nothing has moved at all
            // since auto-scroll started; once the page has scrolled, a quiet
            // window just means we reached the bottom.
            if !s.auto_inject && s.auto_total_moved <= 0.0 && since_start > AUTO_START_GRACE_MS {
                s.auto_inject = true;
                s.auto_target = null_mut();
                s.auto_last_motion = now;
                s.auto_last_change = now;
                crate::log("scroll auto: posted wheel had no effect, switching to SendInput");
            }
        } else {
            let actual = moved / elapsed;
            if actual < target * 0.7 {
                s.auto_pulse_interval_ms = (s.auto_pulse_interval_ms * 0.8)
                    .clamp(AUTO_MIN_INTERVAL_MS, AUTO_MAX_INTERVAL_MS);
            } else if actual > target * 1.35 {
                s.auto_pulse_interval_ms = (s.auto_pulse_interval_ms * 1.25)
                    .clamp(AUTO_MIN_INTERVAL_MS, AUTO_MAX_INTERVAL_MS);
            }
        }
    }

    // Bottom detection: only after a short start grace period.
    let since_start = now.duration_since(s.auto_started).as_millis() as u64;
    if since_start > AUTO_START_GRACE_MS {
        let no_motion = now.duration_since(s.auto_last_motion).as_millis() as u64;
        let no_change = now.duration_since(s.auto_last_change).as_millis() as u64;
        if no_motion > AUTO_BOTTOM_MS {
            if no_change > AUTO_BOTTOM_MS {
                crate::log("scroll auto: no movement, reached bottom");
                s.auto_done = true;
                s.auto_on = false;
                s.status = format!("已滚动到底部 · 正在完成 · {} px", s.height);
                s.warn = false;
                redraw_bar(s);
                let _ = unsafe { KillTimer(s.bar, AUTO_TIMER_ID) };
                return;
            }
            let stall = *s.auto_stall_since.get_or_insert(now);
            if now.duration_since(stall).as_millis() as u64 > AUTO_CHANGE_HOLD_MS {
                crate::log("scroll auto: content changing but not scrolling, stopping auto");
                s.auto_on = false;
                s.auto_stall_since = None;
                s.warn = true;
                s.status =
                    format!("自动滚动已停止，请手动滚动或按 Enter 完成 · {} px", s.height);
                redraw_bar(s);
                let _ = unsafe { KillTimer(s.bar, AUTO_TIMER_ID) };
                return;
            }
        } else {
            s.auto_stall_since = None;
        }
    }

    if s.auto_accum_ms >= s.auto_pulse_interval_ms {
        s.auto_accum_ms -= s.auto_pulse_interval_ms;
        if s.auto_accum_ms > s.auto_pulse_interval_ms * 3.0 {
            s.auto_accum_ms = 0.0;
        }
        auto_send_wheel(s, -WHEEL_NOTCH);
    }
}

fn tick(s: &mut ScrollSession, decision: &mut Option<bool>) {
    // Advance UI motion (hover fades, auto-scroll pulse).
    let ui_now = Instant::now();
    let dt_ms = ui_now.duration_since(s.ui_last).as_secs_f32() * 1000.0;
    s.ui_last = ui_now;
    let mut need_redraw = ease_hover(s, dt_ms) || s.auto_on;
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
    if s.auto_done {
        *decision = Some(true);
        return;
    }
    // Drain every frame the capture worker produced since the last tick.
    let msgs = s.worker.drain();
    if !msgs.is_empty() {
        let now = Instant::now();
        for msg in msgs {
            match msg {
                WorkerMsg::Failed(e) => {
                    crate::log(&format!("scroll worker failed: {e}"));
                    *decision = Some(true);
                    return;
                }
                WorkerMsg::Frame(o) => {
                    s.height = o.height;
                    match o.res {
                        FrameResult::Unchanged | FrameResult::Blank | FrameResult::First => {}
                        _ => s.auto_last_change = now,
                    }
                    if o.moved > 0 {
                        s.auto_last_motion = now;
                        s.auto_moved_px += o.moved as f64;
                        s.auto_total_moved += o.moved as f64;
                    }
                    if matches!(o.res, FrameResult::Full) {
                        *decision = Some(true);
                        return;
                    }
                    let height = o.height;
                    let auto = s.auto_on;
                    let prefix = if auto { "自动滚动中" } else { "滚动截图中" };
                    let (status, warn) = match o.res {
                        FrameResult::First => (format!("{prefix} · 已拼接 {height} px"), false),
                        FrameResult::Unchanged => {
                            if auto {
                                (s.status.clone(), s.warn)
                            } else {
                                (format!("等待滚动 · 已拼接 {height} px"), false)
                            }
                        }
                        FrameResult::Down(n) | FrameResult::Up(n) => {
                            if n > 0 || auto {
                                (format!("{prefix} · 已拼接 {height} px"), false)
                            } else {
                                (format!("回看已截区域 · 已拼接 {height} px"), false)
                            }
                        }
                        FrameResult::TooFast => {
                            if auto {
                                s.auto_pulse_interval_ms = (s.auto_pulse_interval_ms * 1.25)
                                    .clamp(AUTO_MIN_INTERVAL_MS, AUTO_MAX_INTERVAL_MS);
                                (format!("自动滚动过快，正在减速 · {height} px"), true)
                            } else {
                                (format!("滚动过快，请放慢一点 · {height} px"), true)
                            }
                        }
                        FrameResult::Blank => {
                            (format!("画面缺少细节，无法对齐 · {height} px"), true)
                        }
                        FrameResult::Full => unreachable!("handled above"),
                    };
                    if status != s.status || warn != s.warn {
                        s.status = status;
                        s.warn = warn;
                        need_redraw = true;
                    }
                }
            }
        }
    }
    if need_redraw {
        redraw_bar(s);
    }
}

fn end_session(ok: bool) {
    let Some(mut s) = SCROLL.with(|c| c.borrow_mut().take()) else {
        return;
    };
    // Stop the capture worker first and collect the stitched canvas (joins
    // within one frame period).
    let stitcher = s.worker.shutdown();
    unsafe {
        KillTimer(s.bar, TIMER_ID);
        KillTimer(s.bar, AUTO_TIMER_ID);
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
            stitcher.width(),
            stitcher.height()
        ));
        crate::cli_finished(crate::cli::EXIT_CANCELLED);
        return;
    }
    let cfg = crate::CONFIG.get().cloned().unwrap_or_default();
    let (w, h) = (stitcher.width(), stitcher.height());
    let Some(pix) = render::pixmap_from_rgba(stitcher.canvas(), w as u32, h as u32) else {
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
            eprintln!("snowshot: {}", errors.join("; "));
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
                let (x, y) = s.logical_pt(x, y);
                let hover = if s.btn_auto.contains(x, y) {
                    Some(2)
                } else if s.btn_finish.contains(x, y) {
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
                let (x, y) = s.logical_pt(x, y);
                if s.btn_auto.contains(x, y) {
                    toggle_auto(s);
                } else if s.btn_finish.contains(x, y) {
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
                } else if wparam == AUTO_TIMER_ID {
                    auto_pulse_tick(s);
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
    let btn_auto = bar_auto_button();
    // Control bar follows the display DPI like the overlay toolbar.
    let scale = crate::render::default_ui_scale();
    let sc = |v: i32| (v as f32 * scale).round() as i32;
    let (bar_w, bar_h) = (sc(BAR_W).max(1), sc(BAR_H).max(1));
    let edge = sc(EDGE).max(2);

    // Place the bar outside the captured region whenever the screen allows it,
    // so it never ends up in the stitched frames.
    let mut bx = rx + (rw - bar_w) / 2;
    let by;
    if ry + rh + sc(12) + bar_h <= scr.y + scr.h {
        by = ry + rh + sc(12);
    } else if ry - sc(12) - bar_h >= scr.y {
        by = ry - sc(12) - bar_h;
    } else {
        by = (ry + sc(10)).clamp(scr.y, (scr.y + scr.h - bar_h).max(scr.y));
        bx = (rx + sc(10)).clamp(scr.x, (scr.x + scr.w - bar_w).max(scr.x));
    }
    bx = bx.clamp(scr.x, (scr.x + scr.w - bar_w).max(scr.x));
    let by = by.clamp(scr.y, (scr.y + scr.h - bar_h).max(scr.y));

    let Some(frame) = Pixmap::new(bar_w as u32, bar_h as u32) else {
        return;
    };
    let budget = (MAX_CANVAS_BYTES / (rw as usize * 4).max(1)).max(rh as usize * 2);
    let max_h = MAX_CANVAS_H.min(budget).max(rh as usize);
    let stitcher = Stitcher::new(rw as usize, rh as usize, max_h);

    unsafe {
        let hinstance = GetModuleHandleW(null_mut());
        let rects = [
            IRect::new(rx - edge, ry - edge, rw + edge * 2, edge),
            IRect::new(rx - edge, ry + rh, rw + edge * 2, edge),
            IRect::new(rx - edge, ry, edge, rh),
            IRect::new(rx + rw, ry, edge, rh),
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
        let title = wide("SnowShot Scroll");
        let bar = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            bar_class().as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            bx,
            by,
            bar_w,
            bar_h,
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
        let Some(worker) =
            ScrollWorker::spawn(region, stitcher, rw as usize, rh as usize, max_h)
        else {
            crate::log("scroll: failed to start capture worker");
            for e in edges {
                if !e.is_null() {
                    DestroyWindow(e);
                }
            }
            DestroyWindow(bar);
            return;
        };
        let now = Instant::now();
        let session = ScrollSession {
            bar,
            edges,
            region,
            worker,
            height: 0,
            frame,
            present: Vec::new(),
            scale,
            status: "滚动截图中 · 开始滚动页面".to_string(),
            warn: false,
            hover: None,
            hover_amt: [0.0; 3],
            ui_last: now,
            btn_auto,
            btn_finish,
            btn_cancel,
            auto_on: false,
            auto_done: false,
            auto_started: now,
            auto_last_motion: now,
            auto_last_change: now,
            auto_window_start: now,
            auto_moved_px: 0.0,
            auto_total_moved: 0.0,
            auto_quick_samples: 0,
            auto_accum_ms: 0.0,
            auto_last_tick: now,
            auto_pulse_interval_ms: 180.0,
            auto_inject: false,
            auto_stall_since: None,
            auto_target: null_mut(),
            auto_target_ms: now,
        };
        SCROLL.with(|c| *c.borrow_mut() = Some(session));
        SetWindowPos(
            bar,
            HWND_TOPMOST,
            bx,
            by,
            bar_w,
            bar_h,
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

    /// Synthetic "document": pseudo-random per-pixel colours so every row is
    /// unique and strongly textured; scrolling copies rows verbatim.
    fn doc(w: usize, h: usize) -> Vec<u8> {
        let mut out = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let yu = y as u32;
                let xu = x as u32;
                let seed = yu.wrapping_mul(7919) ^ xu.wrapping_mul(104729) ^ yu.wrapping_mul(31).wrapping_add(xu.wrapping_mul(17)) ^ (yu * xu).wrapping_mul(2654435761);
                let r = 40 + (seed % 200) as u8;
                let g = 30 + ((seed / 251 + yu * 13) % 210) as u8;
                let b = 25 + ((seed / 7 + xu * 29) % 220) as u8;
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

    /// View with a textured, static sticky header of `bar` rows on top.
    fn bar_view(document: &[u8], w: usize, h: usize, top: usize, bar: usize) -> Vec<u8> {
        let rb = w * 4;
        let mut out = vec![0u8; w * h * 4];
        for y in 0..bar {
            for x in 0..w {
                let i = (y * w + x) * 4;
                let v: u8 = if (x / 3 + y) % 2 == 0 { 40 } else { 200 };
                out[i] = v;
                out[i + 1] = v;
                out[i + 2] = v;
                out[i + 3] = 255;
            }
        }
        let content_h = h - bar;
        out[bar * rb..].copy_from_slice(&document[top * rb..(top + content_h) * rb]);
        out
    }

    /// Scroll view with a tiny blinking block at a fixed frame position.
    fn anim_view(document: &[u8], w: usize, h: usize, top: usize, tick: usize) -> Vec<u8> {
        let mut out = view(document, w, h, top);
        let v: u8 = if tick % 2 == 0 { 0 } else { 255 };
        for y in 60..63 {
            for x in 4..9 {
                let i = (y * w + x) * 4;
                out[i] = v;
                out[i + 1] = v;
                out[i + 2] = v;
            }
        }
        out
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
    fn stitcher_moves_to_another_thread() {
        fn assert_send<T: Send>() {}
        assert_send::<Stitcher>();
        let (w, h) = (48, 120);
        let document = doc(w, 400);
        let mut st = Stitcher::new(w, h, 2000);
        assert_eq!(st.push_frame(&view(&document, w, h, 0)), FrameResult::First);
        // The capture worker owns the stitcher on its own thread.
        let handle = std::thread::spawn(move || {
            let r = st.push_frame(&view(&document, w, h, 60));
            (r, st.height(), st.last_moved_px())
        });
        let (r, height, moved) = handle.join().unwrap();
        assert_eq!(r, FrameResult::Down(60));
        assert_eq!((height, moved), (180, 60));
    }

    #[test]
    #[ignore]
    fn bench_scroll_capture() {
        // Old per-frame capture (allocating CreateDIBSection + GetDIBits) vs
        // the worker's reusable CaptureSurface + vectorised BGRA->RGBA.
        for (w, h) in [(500usize, 320usize), (1000, 800), (1600, 1000), (1920, 1080)] {
            let (x, y) = (100, 100);
            let n = 10;
            let mut cap = capture::CaptureSurface::new(w as i32, h as i32).unwrap();
            let mut frame = vec![0u8; w * h * 4];
            let _ = cap.grab(x, y);
            render::swap_rb(cap.bytes(), &mut frame);
            let _ = capture::capture_screen(x, y, w as i32, h as i32).unwrap();
            let t0 = Instant::now();
            for _ in 0..n {
                let _ = capture::capture_screen(x, y, w as i32, h as i32).unwrap();
            }
            let old_ms = t0.elapsed().as_secs_f64() * 1000.0 / n as f64;
            let t0 = Instant::now();
            for _ in 0..n {
                cap.grab(x, y).unwrap();
                render::swap_rb(cap.bytes(), &mut frame);
            }
            let new_ms = t0.elapsed().as_secs_f64() * 1000.0 / n as f64;
            let t0 = Instant::now();
            for _ in 0..n {
                render::swap_rb(cap.bytes(), &mut frame);
            }
            let swap_ms = t0.elapsed().as_secs_f64() * 1000.0 / n as f64;
            println!("scroll {w}x{h}: old_capture={old_ms:.2}ms new_capture+swap={new_ms:.2}ms (swap={swap_ms:.2}ms)");
        }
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
        // A 150px jump leaves no overlap with the 120px viewport.
        assert_eq!(st.push_frame(&view(&document, w, h, 150)), FrameResult::TooFast);
        assert_eq!(st.height(), 120);
        // Canvas anchoring still finds the next frame at its true position.
        assert_eq!(st.push_frame(&view(&document, w, h, 30)), FrameResult::Down(30));
        assert_eq!(st.height(), 150);
        assert_eq!(st.canvas(), &document[..150 * w * 4]);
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
    fn sticky_header_is_not_duplicated_into_the_stitched_canvas() {
        let (w, h, bar) = (48, 120, 20);
        let document = doc(w, 400);
        let content_h = h - bar;
        let mut st = Stitcher::new(w, h, 2000);
        assert_eq!(st.push_frame(&bar_view(&document, w, h, 0, bar)), FrameResult::First);
        for top in [30usize, 60, 90, 120] {
            assert_eq!(
                st.push_frame(&bar_view(&document, w, h, top, bar)),
                FrameResult::Down(30),
                "top={top}"
            );
        }
        // 1 viewport + 4 scroll steps of content; the bar only appears once at the top.
        assert_eq!(st.height(), h + 120);
        let rb = w * 4;
        let doc_rows = 220;
        assert_eq!(
            &st.canvas()[bar * rb..(bar + doc_rows) * rb],
            &document[..doc_rows * rb]
        );
        let _ = content_h;
    }

    #[test]
    fn blinking_small_element_does_not_break_alignment() {
        let (w, h) = (48, 120);
        let document = doc(w, 400);
        let mut st = Stitcher::new(w, h, 2000);
        assert_eq!(st.push_frame(&anim_view(&document, w, h, 0, 0)), FrameResult::First);
        for (i, top) in [30usize, 60, 90, 120, 150].iter().enumerate() {
            assert_eq!(
                st.push_frame(&anim_view(&document, w, h, *top, i + 1)),
                FrameResult::Down(30),
                "top={top}"
            );
        }
        assert_eq!(st.height(), h + 150);
    }

    #[test]
    fn bar_buttons_stay_inside_the_bar() {
        let (finish, cancel) = bar_buttons();
        let auto = bar_auto_button();
        assert!(auto.x >= 0 && auto.right() < finish.x);
        assert!(finish.x >= 0 && finish.right() < cancel.x);
        assert!(cancel.right() <= BAR_W - 6);
        assert_eq!(finish.y, cancel.y);
        assert_eq!(finish.w, 36);
        assert_eq!(auto.y, finish.y);
        assert_eq!(auto.w, 36);
    }
}
