//! All 2D painting on tiny-skia pixmaps: annotations, dim mask, selection
//! chrome, toolbar and its vector icons.

use std::collections::HashSet;

use tiny_skia::{
    BlendMode, FillRule, FilterQuality, IntRect, LineCap, LineJoin, Paint, Path, PathBuilder,
    Pixmap, PixmapPaint, Rect, Stroke, Transform,
};

use crate::geom::{handle_point, IRect, ALL_HANDLES};
use crate::model::{
    Rgba, Shape, ShapeKind, Tool, HIGHLIGHT_ALPHA, MOSAIC_BLOCK, NUMBER_FONT_PX, NUMBER_RADIUS,
    STROKE_WIDTHS,
};
use crate::text::{self, TextMask};

// ---------------------------------------------------------------------------
// Small paint helpers
// ---------------------------------------------------------------------------

fn solid(rgba: [u8; 4]) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]);
    p.anti_alias = true;
    p
}

fn frect(x: f32, y: f32, w: f32, h: f32) -> Option<Rect> {
    Rect::from_xywh(x, y, w, h)
}

pub fn fill_rect(pix: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, rgba: [u8; 4]) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    if let Some(r) = frect(x, y, w, h) {
        pix.fill_rect(r, &solid(rgba), Transform::identity(), None);
    }
}

pub fn fill_round_rect(pix: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, radius: f32, rgba: [u8; 4]) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    if let Some(path) = rounded_rect_path(x, y, w, h, radius) {
        pix.fill_path(&path, &solid(rgba), FillRule::Winding, Transform::identity(), None);
    }
}

pub fn stroke_round_rect(
    pix: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    width: f32,
    rgba: [u8; 4],
) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    if let Some(path) = rounded_rect_path(x, y, w, h, radius) {
        let stroke = Stroke {
            width,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        pix.stroke_path(&path, &solid(rgba), &stroke, Transform::identity(), None);
    }
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let r = r.max(0.0).min(w / 2.0).min(h / 2.0);
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.quad_to(x + w, y, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.quad_to(x + w, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.quad_to(x, y + h, x, y + h - r);
    pb.line_to(x, y + r);
    pb.quad_to(x, y, x + r, y);
    pb.close();
    pb.finish()
}

fn stroke_poly(pix: &mut Pixmap, pts: &[(f32, f32)], close: bool, width: f32, rgba: [u8; 4]) {
    if pts.len() < 2 {
        return;
    }
    let mut pb = PathBuilder::new();
    pb.move_to(pts[0].0, pts[0].1);
    for p in &pts[1..] {
        pb.line_to(p.0, p.1);
    }
    if close {
        pb.close();
    }
    if let Some(path) = pb.finish() {
        let stroke = Stroke {
            width,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        pix.stroke_path(&path, &solid(rgba), &stroke, Transform::identity(), None);
    }
}

fn fill_poly(pix: &mut Pixmap, pts: &[(f32, f32)], rgba: [u8; 4]) {
    if pts.len() < 3 {
        return;
    }
    let mut pb = PathBuilder::new();
    pb.move_to(pts[0].0, pts[0].1);
    for p in &pts[1..] {
        pb.line_to(p.0, p.1);
    }
    pb.close();
    if let Some(path) = pb.finish() {
        pix.fill_path(&path, &solid(rgba), FillRule::Winding, Transform::identity(), None);
    }
}

fn fill_circle(pix: &mut Pixmap, cx: f32, cy: f32, r: f32, rgba: [u8; 4]) {
    if let Some(path) = PathBuilder::from_circle(cx, cy, r) {
        pix.fill_path(&path, &solid(rgba), FillRule::Winding, Transform::identity(), None);
    }
}

/// Copy `src` over `dst` (same size, both opaque).
pub fn copy_pixmap(dst: &mut Pixmap, src: &Pixmap) {
    let len = dst.data().len().min(src.data().len());
    dst.data_mut()[..len].copy_from_slice(&src.data()[..len]);
}

// ---------------------------------------------------------------------------
// Text mask blending
// ---------------------------------------------------------------------------

/// Composite a coverage mask (from GDI) onto an opaque pixmap with `rgba`.
pub fn blend_mask(pix: &mut Pixmap, mask: &TextMask, x: i32, y: i32, rgba: Rgba) {
    let pw = pix.width() as i32;
    let ph = pix.height() as i32;
    let data = pix.data_mut();
    let sr = rgba[0] as f32;
    let sg = rgba[1] as f32;
    let sb = rgba[2] as f32;
    let sa_color = rgba[3] as f32 / 255.0;
    for my in 0..mask.height {
        let py = y + my;
        if py < 0 || py >= ph {
            continue;
        }
        for mx in 0..mask.width {
            let px = x + mx;
            if px < 0 || px >= pw {
                continue;
            }
            let m = mask.alpha[(my * mask.width + mx) as usize];
            if m == 0 {
                continue;
            }
            let a = (m as f32 / 255.0) * sa_color;
            let inv = 1.0 - a;
            let idx = ((py * pw + px) * 4) as usize;
            data[idx] = (sr * a + data[idx] as f32 * inv).round().min(255.0) as u8;
            data[idx + 1] = (sg * a + data[idx + 1] as f32 * inv).round().min(255.0) as u8;
            data[idx + 2] = (sb * a + data[idx + 2] as f32 * inv).round().min(255.0) as u8;
            data[idx + 3] = 255;
        }
    }
}

// ---------------------------------------------------------------------------
// Annotations
// ---------------------------------------------------------------------------

const HANDLE_SIZE: f32 = 11.0;

pub fn draw_shapes(
    pix: &mut Pixmap,
    shapes: &[Shape],
    active: Option<&Shape>,
    tx: f32,
    ty: f32,
    base: &Pixmap,
) {
    for s in shapes.iter().chain(active) {
        draw_shape(pix, s, tx, ty, base);
    }
}

fn draw_shape(pix: &mut Pixmap, shape: &Shape, tx: f32, ty: f32, base: &Pixmap) {
    match &shape.kind {
        ShapeKind::Rect { x0, y0, x1, y1 } => {
            let r = norm_rect(*x0 + tx, *y0 + ty, *x1 + tx, *y1 + ty);
            if let Some(r) = r {
                let path = PathBuilder::from_rect(r);
                stroke_round_poly(pix, &path, shape.width, shape.color);
            }
        }
        ShapeKind::Ellipse { x0, y0, x1, y1 } => {
            if let Some(r) = norm_rect(*x0 + tx, *y0 + ty, *x1 + tx, *y1 + ty) {
                if let Some(path) = PathBuilder::from_oval(r) {
                    stroke_round_poly(pix, &path, shape.width, shape.color);
                }
            }
        }
        ShapeKind::Line { x0, y0, x1, y1 } => {
            let (x0, y0) = (*x0 + tx, *y0 + ty);
            let (x1, y1) = (*x1 + tx, *y1 + ty);
            stroke_poly(pix, &[(x0, y0), (x1, y1)], false, shape.width, shape.color);
        }
        ShapeKind::Arrow { x0, y0, x1, y1 } => {
            let (x0, y0) = (*x0 + tx, *y0 + ty);
            let (x1, y1) = (*x1 + tx, *y1 + ty);
            let dx = x1 - x0;
            let dy = y1 - y0;
            let len = (dx * dx + dy * dy).sqrt();
            if len < 1.0 {
                return;
            }
            let ux = dx / len;
            let uy = dy / len;
            let head_len = (shape.width * 4.2).max(12.0).min(len);
            let head_half = head_len * 0.52;
            let bx = x1 - ux * head_len;
            let by = y1 - uy * head_len;

            // shaft
            let mut pb = PathBuilder::new();
            pb.move_to(x0, y0);
            pb.line_to(bx, by);
            if let Some(path) = pb.finish() {
                stroke_round_poly(pix, &path, shape.width, shape.color);
            }
            // head
            fill_poly(
                pix,
                &[
                    (x1, y1),
                    (bx - uy * head_half, by + ux * head_half),
                    (bx + uy * head_half, by - ux * head_half),
                ],
                shape.color,
            );
        }
        ShapeKind::Pen { points } => {
            if points.is_empty() {
                return;
            }
            if points.len() == 1 {
                fill_circle(
                    pix,
                    points[0].0 + tx,
                    points[0].1 + ty,
                    shape.width * 0.5,
                    shape.color,
                );
                return;
            }
            let mut pb = PathBuilder::new();
            pb.move_to(points[0].0 + tx, points[0].1 + ty);
            for p in &points[1..] {
                pb.line_to(p.0 + tx, p.1 + ty);
            }
            if let Some(path) = pb.finish() {
                stroke_round_poly(pix, &path, shape.width, shape.color);
            }
        }
        ShapeKind::Highlight { points } => draw_highlight(pix, points, shape.width, shape.color, tx, ty),
        ShapeKind::Mosaic { points } => draw_mosaic(pix, points, shape.width, tx, ty, base),
        ShapeKind::Text { x, y, text, px } => {
            if let Some(mask) = text::rasterize_cached(text, *px) {
                blend_mask(pix, &mask, (*x + tx) as i32, (*y + ty) as i32, shape.color);
            }
        }
        ShapeKind::Number { x, y, n } => draw_number(pix, *x + tx, *y + ty, *n, shape.color),
    }
}

/// Stroke thickness of the highlighter for a given base stroke width.
pub fn highlight_width(stroke: f32) -> f32 {
    stroke * 3.2 + 5.0
}

fn draw_highlight(
    pix: &mut Pixmap,
    points: &[(f32, f32)],
    stroke: f32,
    color: Rgba,
    tx: f32,
    ty: f32,
) {
    if points.is_empty() {
        return;
    }
    let c = [color[0], color[1], color[2], HIGHLIGHT_ALPHA];
    let w = highlight_width(stroke);
    if points.len() == 1 {
        fill_circle(pix, points[0].0 + tx, points[0].1 + ty, w * 0.5, c);
        return;
    }
    let mut pb = PathBuilder::new();
    pb.move_to(points[0].0 + tx, points[0].1 + ty);
    for p in &points[1..] {
        pb.line_to(p.0 + tx, p.1 + ty);
    }
    if let Some(path) = pb.finish() {
        stroke_round_poly(pix, &path, w, c);
    }
}

fn luminance(c: Rgba) -> f32 {
    0.299 * c[0] as f32 + 0.587 * c[1] as f32 + 0.114 * c[2] as f32
}

fn draw_number(pix: &mut Pixmap, cx: f32, cy: f32, n: u32, color: Rgba) {
    // White halo keeps the badge readable on any background.
    fill_circle(pix, cx, cy, NUMBER_RADIUS + 1.5, [255, 255, 255, 235]);
    fill_circle(pix, cx, cy, NUMBER_RADIUS, [color[0], color[1], color[2], 255]);
    let label = n.to_string();
    if let Some(mask) = text::rasterize_cached(&label, NUMBER_FONT_PX) {
        let fg = if luminance(color) > 150.0 {
            [17, 17, 17, 255]
        } else {
            [255, 255, 255, 255]
        };
        let x = (cx - mask.width as f32 / 2.0).round() as i32;
        let y = (cy - mask.height as f32 / 2.0).round() as i32;
        blend_mask(pix, &mask, x, y, fg);
    }
}

// ---------------------------------------------------------------------------
// Eraser hit testing
// ---------------------------------------------------------------------------

fn seg_dist(px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32) -> f32 {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len2 = dx * dx + dy * dy;
    let t = if len2 <= 1e-6 {
        0.0
    } else {
        (((px - x0) * dx + (py - y0) * dy) / len2).clamp(0.0, 1.0)
    };
    let cx = x0 + dx * t;
    let cy = y0 + dy * t;
    ((px - cx) * (px - cx) + (py - cy) * (py - cy)).sqrt()
}

fn polyline_hit(points: &[(f32, f32)], radius: f32, px: f32, py: f32) -> bool {
    if points.is_empty() {
        return false;
    }
    if points.len() == 1 {
        let dx = px - points[0].0;
        let dy = py - points[0].1;
        return dx * dx + dy * dy <= radius * radius;
    }
    points
        .windows(2)
        .any(|w| seg_dist(px, py, w[0].0, w[0].1, w[1].0, w[1].1) <= radius)
}

/// True when the point touches the shape (within `tol` px). Used by the eraser.
pub fn hit_shape(shape: &Shape, px: f32, py: f32, tol: f32) -> bool {
    match &shape.kind {
        ShapeKind::Rect { x0, y0, x1, y1 } | ShapeKind::Ellipse { x0, y0, x1, y1 } => {
            let l = x0.min(*x1) - tol;
            let t = y0.min(*y1) - tol;
            let r = x0.max(*x1) + tol;
            let b = y0.max(*y1) + tol;
            px >= l && px <= r && py >= t && py <= b
        }
        ShapeKind::Line { x0, y0, x1, y1 } | ShapeKind::Arrow { x0, y0, x1, y1 } => {
            seg_dist(px, py, *x0, *y0, *x1, *y1) <= shape.width * 0.5 + tol
        }
        ShapeKind::Pen { points } => polyline_hit(points, shape.width * 0.5 + tol, px, py),
        ShapeKind::Highlight { points } => {
            polyline_hit(points, highlight_width(shape.width) * 0.5 + tol, px, py)
        }
        ShapeKind::Mosaic { points } => polyline_hit(points, shape.width * 0.5 + tol, px, py),
        ShapeKind::Text { x, y, text, px: size } => match text::rasterize_cached(text, *size) {
            Some(mask) => {
                px >= *x - tol
                    && px <= *x + mask.width as f32 + tol
                    && py >= *y - tol
                    && py <= *y + mask.height as f32 + tol
            }
            None => false,
        },
        ShapeKind::Number { x, y, .. } => {
            let dx = px - *x;
            let dy = py - *y;
            dx * dx + dy * dy <= (NUMBER_RADIUS + tol) * (NUMBER_RADIUS + tol)
        }
    }
}

fn stroke_round_poly(pix: &mut Pixmap, path: &Path, width: f32, rgba: Rgba) {
    let stroke = Stroke {
        width: width.max(1.0),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    pix.stroke_path(path, &solid(rgba), &stroke, Transform::identity(), None);
}

fn norm_rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Option<Rect> {
    let l = x0.min(x1);
    let t = y0.min(y1);
    let r = x0.max(x1);
    let b = y0.max(y1);
    let w = (r - l).max(1.0);
    let h = (b - t).max(1.0);
    Rect::from_ltrb(l, t, l + w, t + h)
}

fn draw_mosaic(
    pix: &mut Pixmap,
    points: &[(f32, f32)],
    width: f32,
    tx: f32,
    ty: f32,
    base: &Pixmap,
) {
    if points.is_empty() {
        return;
    }
    let radius = (width * 0.5).max(4.0);
    let block = MOSAIC_BLOCK;
    let block_f = block as f32;
    let mut blocks: HashSet<(i32, i32)> = HashSet::new();

    let sample_count = if points.len() == 1 { 1 } else { points.len() - 1 };
    for i in 0..sample_count {
        let (ax, ay) = points[i];
        let (bx, by) = if points.len() == 1 { points[0] } else { points[i + 1] };
        let dx = bx - ax;
        let dy = by - ay;
        let len = (dx * dx + dy * dy).sqrt();
        let steps = ((len / (radius * 0.45).max(3.0)).ceil() as i32).max(1);
        for step in 0..=steps {
            let t = step as f32 / steps as f32;
            let cx = ax + dx * t;
            let cy = ay + dy * t;
            let bx0 = ((cx - radius) / block_f).floor() as i32;
            let bx1 = ((cx + radius) / block_f).floor() as i32;
            let by0 = ((cy - radius) / block_f).floor() as i32;
            let by1 = ((cy + radius) / block_f).floor() as i32;
            for gy in by0..=by1 {
                for gx in bx0..=bx1 {
                    let ccx = (gx as f32 + 0.5) * block_f;
                    let ccy = (gy as f32 + 0.5) * block_f;
                    let ddx = ccx - cx;
                    let ddy = ccy - cy;
                    if ddx * ddx + ddy * ddy <= (radius + block_f * 0.45) * (radius + block_f * 0.45) {
                        blocks.insert((gx, gy));
                    }
                }
            }
        }
    }

    let bw = base.width() as i32;
    let bh = base.height() as i32;
    let bdata = base.data();
    for (gx, gy) in blocks {
        let px0 = (gx * block).max(0);
        let py0 = (gy * block).max(0);
        let px1 = ((gx + 1) * block).min(bw);
        let py1 = ((gy + 1) * block).min(bh);
        if px1 <= px0 || py1 <= py0 {
            continue;
        }
        let mut sum = [0u64; 3];
        let mut count = 0u64;
        for y in py0..py1 {
            for x in px0..px1 {
                let idx = ((y * bw + x) * 4) as usize;
                sum[0] += bdata[idx] as u64;
                sum[1] += bdata[idx + 1] as u64;
                sum[2] += bdata[idx + 2] as u64;
                count += 1;
            }
        }
        if count == 0 {
            continue;
        }
        let rgba = [
            (sum[0] / count) as u8,
            (sum[1] / count) as u8,
            (sum[2] / count) as u8,
            255,
        ];
        fill_rect(
            pix,
            gx as f32 * block_f + tx,
            gy as f32 * block_f + ty,
            block_f,
            block_f,
            rgba,
        );
    }
}

// ---------------------------------------------------------------------------
// Selection chrome
// ---------------------------------------------------------------------------

const DIM: [u8; 4] = [0, 0, 0, 110];
pub const ACCENT: [u8; 4] = [47, 155, 255, 255];

/// Dim everything outside `sel`, draw the accent border and the 8 handles.
pub fn draw_selection_chrome(pix: &mut Pixmap, sel: &IRect, show_handles: bool) {
    let sw = pix.width() as i32;
    let sh = pix.height() as i32;
    if sel.y > 0 {
        fill_rect(pix, 0.0, 0.0, sw as f32, sel.y as f32, DIM);
    }
    if sel.bottom() < sh {
        fill_rect(pix, 0.0, sel.bottom() as f32, sw as f32, (sh - sel.bottom()) as f32, DIM);
    }
    if sel.x > 0 {
        fill_rect(pix, 0.0, sel.y as f32, sel.x as f32, sel.h as f32, DIM);
    }
    if sel.right() < sw {
        fill_rect(
            pix,
            sel.right() as f32,
            sel.y as f32,
            (sw - sel.right()) as f32,
            sel.h as f32,
            DIM,
        );
    }

    // border
    stroke_round_rect(
        pix,
        sel.x as f32 + 0.75,
        sel.y as f32 + 0.75,
        sel.w as f32 - 1.5,
        sel.h as f32 - 1.5,
        0.0,
        1.5,
        ACCENT,
    );

    if show_handles {
        let half = HANDLE_SIZE * 0.5;
        for h in ALL_HANDLES {
            let (hx, hy) = handle_point(sel, h);
            let x = hx as f32 - half;
            let y = hy as f32 - half;
            fill_rect(pix, x, y, HANDLE_SIZE, HANDLE_SIZE, [255, 255, 255, 255]);
            stroke_round_rect(pix, x + 0.5, y + 0.5, HANDLE_SIZE - 1.0, HANDLE_SIZE - 1.0, 0.0, 1.0, ACCENT);
        }
    }
}

// ---------------------------------------------------------------------------
// Toolbar
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BtnAction {
    Tool(Tool),
    Color(usize),
    WidthOpen,
    Width(usize),
    Undo,
    Redo,
    Scroll,
    Ocr,
    Record,
    Pin,
    Finish,
    Cancel,
}

#[derive(Clone, Copy, Debug)]
pub struct Btn {
    pub rect: IRect,
    pub action: BtnAction,
}

#[derive(Clone, Debug)]
pub struct Toolbar {
    pub pill: IRect,
    pub buttons: Vec<Btn>,
}

/// Popup row of stroke-width choices anchored to the toolbar.
#[derive(Clone, Debug)]
pub struct Panel {
    pub rect: IRect,
    pub buttons: Vec<Btn>,
}

const TB_BTN: i32 = 36;
const TB_COLOR_W: i32 = 28;
const TB_GAP: i32 = 9;
const TB_H: i32 = 44;
const TB_PAD: i32 = 6;
const PANEL_BTN: i32 = 42;
const PANEL_H: i32 = 40;

pub fn layout_toolbar(sel: &IRect, screen_w: i32, screen_h: i32) -> Toolbar {
    let n_tools = Tool::ALL.len() as i32;
    let n_colors = crate::model::PALETTE.len() as i32;
    let content_w = n_tools * TB_BTN
        + TB_GAP
        + n_colors * TB_COLOR_W
        + TB_GAP
        + 3 * TB_BTN // width, undo, redo
        + TB_GAP
        + 6 * TB_BTN; // scroll, ocr, record, pin, finish, cancel
    let pill_w = content_w + TB_PAD * 2;

    // Prefer below the selection; flip above when there is no room.
    let mut py = sel.bottom() + 10;
    if py + TB_H > screen_h - 6 {
        py = sel.y - 10 - TB_H;
    }
    if py < 6 {
        py = 6;
    }
    let mut px = sel.center_x() - pill_w / 2;
    if px + pill_w > screen_w - 6 {
        px = screen_w - 6 - pill_w;
    }
    if px < 6 {
        px = 6;
    }
    let pill = IRect::new(px, py, pill_w, TB_H);

    let mut buttons = Vec::new();
    let mut x = pill.x + TB_PAD;
    let y = pill.y + (TB_H - TB_BTN) / 2;

    let push = |buttons: &mut Vec<Btn>, w: i32, action: BtnAction, x: &mut i32| {
        buttons.push(Btn {
            rect: IRect::new(*x, y, w, TB_BTN),
            action,
        });
        *x += w;
    };

    for t in Tool::ALL {
        push(&mut buttons, TB_BTN, BtnAction::Tool(t), &mut x);
    }
    x += TB_GAP;
    for i in 0..crate::model::PALETTE.len() {
        let r = IRect::new(x + 2, y + 4, TB_COLOR_W - 4, TB_BTN - 8);
        buttons.push(Btn {
            rect: r,
            action: BtnAction::Color(i),
        });
        x += TB_COLOR_W;
    }
    x += TB_GAP;
    push(&mut buttons, TB_BTN, BtnAction::WidthOpen, &mut x);
    push(&mut buttons, TB_BTN, BtnAction::Undo, &mut x);
    push(&mut buttons, TB_BTN, BtnAction::Redo, &mut x);
    x += TB_GAP;
    push(&mut buttons, TB_BTN, BtnAction::Scroll, &mut x);
    push(&mut buttons, TB_BTN, BtnAction::Ocr, &mut x);
    push(&mut buttons, TB_BTN, BtnAction::Record, &mut x);
    push(&mut buttons, TB_BTN, BtnAction::Pin, &mut x);
    push(&mut buttons, TB_BTN, BtnAction::Finish, &mut x);
    push(&mut buttons, TB_BTN, BtnAction::Cancel, &mut x);

    Toolbar { pill, buttons }
}

pub fn hit_toolbar(tb: &Toolbar, px: i32, py: i32) -> Option<usize> {
    tb.buttons.iter().position(|b| b.rect.contains(px, py))
}

pub fn layout_width_panel(tb: &Toolbar, screen_w: i32, screen_h: i32) -> Panel {
    let n = STROKE_WIDTHS.len() as i32;
    let w = n * PANEL_BTN + 10;
    // Above the toolbar by default, below it when the top is too tight.
    let mut y = tb.pill.y - 8 - PANEL_H;
    if y < 6 {
        y = tb.pill.y + tb.pill.h + 8;
    }
    if y + PANEL_H > screen_h - 6 {
        y = (screen_h - 6 - PANEL_H).max(6);
    }
    // Right-aligned under the width button, kept on screen.
    let mut x = tb.pill.x + tb.pill.w - w - 4;
    if x + w > screen_w - 6 {
        x = screen_w - 6 - w;
    }
    if x < 6 {
        x = 6;
    }
    let rect = IRect::new(x, y, w, PANEL_H);
    let mut buttons = Vec::new();
    let by = y + (PANEL_H - 32) / 2;
    for i in 0..STROKE_WIDTHS.len() {
        buttons.push(Btn {
            rect: IRect::new(x + 6 + i as i32 * PANEL_BTN, by, PANEL_BTN - 2, 32),
            action: BtnAction::Width(i),
        });
    }
    Panel { rect, buttons }
}

pub fn hit_panel(panel: &Panel, px: i32, py: i32) -> Option<usize> {
    panel.buttons.iter().position(|b| b.rect.contains(px, py))
}

pub fn draw_width_panel(
    pix: &mut Pixmap,
    panel: &Panel,
    current_width: f32,
    hover: Option<usize>,
) {
    let p = &panel.rect;
    fill_round_rect(pix, p.x as f32, p.y as f32 + 1.0, p.w as f32, p.h as f32, 10.0, [0, 0, 0, 70]);
    fill_round_rect(pix, p.x as f32, p.y as f32, p.w as f32, p.h as f32, 10.0, [23, 24, 28, 248]);
    stroke_round_rect(
        pix,
        p.x as f32 + 0.5,
        p.y as f32 + 0.5,
        p.w as f32 - 1.0,
        p.h as f32 - 1.0,
        10.0,
        1.0,
        [255, 255, 255, 34],
    );
    for (i, btn) in panel.buttons.iter().enumerate() {
        let r = &btn.rect;
        let cx = r.x as f32 + r.w as f32 / 2.0;
        let cy = r.y as f32 + r.h as f32 / 2.0;
        let w = STROKE_WIDTHS[i.min(STROKE_WIDTHS.len() - 1)];
        let selected = (w - current_width).abs() < 0.25;
        if hover == Some(i) {
            fill_round_rect(pix, r.x as f32 + 1.0, r.y as f32 + 1.0, r.w as f32 - 2.0, r.h as f32 - 2.0, 7.0, [255, 255, 255, 26]);
        }
        if selected {
            fill_round_rect(pix, r.x as f32 + 1.0, r.y as f32 + 1.0, r.w as f32 - 2.0, r.h as f32 - 2.0, 7.0, [47, 155, 255, 70]);
        }
        let bar_w = (r.w as f32 * 0.62).max(12.0);
        let h = w.min(r.h as f32 - 8.0);
        fill_round_rect(pix, cx - bar_w / 2.0, cy - h / 2.0, bar_w, h, h / 2.0, [240, 240, 244, 255]);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn draw_toolbar(
    pix: &mut Pixmap,
    tb: &Toolbar,
    active_tool: Tool,
    color_idx: usize,
    stroke_width: f32,
    can_undo: bool,
    can_redo: bool,
    size_open: bool,
    hover: Option<usize>,
) {
    let p = &tb.pill;
    fill_round_rect(pix, p.x as f32, p.y as f32 + 1.0, p.w as f32, p.h as f32, 12.0, [0, 0, 0, 70]);
    fill_round_rect(pix, p.x as f32, p.y as f32, p.w as f32, p.h as f32, 12.0, [23, 24, 28, 245]);
    stroke_round_rect(
        pix,
        p.x as f32 + 0.5,
        p.y as f32 + 0.5,
        p.w as f32 - 1.0,
        p.h as f32 - 1.0,
        12.0,
        1.0,
        [255, 255, 255, 34],
    );

    for (i, btn) in tb.buttons.iter().enumerate() {
        let r = &btn.rect;
        let cx = r.x as f32 + r.w as f32 / 2.0;
        let cy = r.y as f32 + r.h as f32 / 2.0;
        let disabled = match btn.action {
            BtnAction::Undo => !can_undo,
            BtnAction::Redo => !can_redo,
            _ => false,
        };
        let selected = match btn.action {
            BtnAction::Tool(t) => t == active_tool,
            BtnAction::WidthOpen => size_open,
            _ => false,
        };
        if hover == Some(i) && !disabled {
            fill_round_rect(pix, r.x as f32 + 1.0, r.y as f32 + 2.0, r.w as f32 - 2.0, r.h as f32 - 4.0, 7.0, [255, 255, 255, 26]);
        }
        if selected {
            fill_round_rect(pix, r.x as f32 + 1.0, r.y as f32 + 2.0, r.w as f32 - 2.0, r.h as f32 - 4.0, 7.0, [47, 155, 255, 70]);
        }
        let mut fg: [u8; 4] = [240, 240, 244, 255];
        if disabled {
            fg[3] = 64;
        }
        draw_icon(pix, btn.action, cx, cy, fg, selected, color_idx, stroke_width);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_icon(
    pix: &mut Pixmap,
    action: BtnAction,
    cx: f32,
    cy: f32,
    fg: [u8; 4],
    selected: bool,
    color_idx: usize,
    stroke_width: f32,
) {
    match action {
        BtnAction::Tool(Tool::Select) => {
            // pointer arrow
            let pts = [
                (cx - 5.5, cy - 7.5),
                (cx - 5.5, cy + 6.0),
                (cx - 1.8, cy + 2.6),
                (cx + 0.8, cy + 8.0),
                (cx + 3.1, cy + 6.9),
                (cx + 0.4, cy + 1.6),
                (cx + 4.6, cy + 1.2),
            ];
            fill_poly(pix, &pts, fg);
        }
        BtnAction::Tool(Tool::Rect) => {
            if let Some(r) = frect(cx - 7.5, cy - 6.0, 15.0, 12.0) {
                let path = PathBuilder::from_rect(r);
                let mut p = solid(fg);
                p.anti_alias = true;
                let stroke = Stroke {
                    width: 1.7,
                    line_join: LineJoin::Round,
                    ..Stroke::default()
                };
                pix.stroke_path(&path, &p, &stroke, Transform::identity(), None);
            }
        }
        BtnAction::Tool(Tool::Ellipse) => {
            if let Some(r) = frect(cx - 7.5, cy - 6.2, 15.0, 12.4) {
                if let Some(path) = PathBuilder::from_oval(r) {
                    let stroke = Stroke {
                        width: 1.7,
                        ..Stroke::default()
                    };
                    pix.stroke_path(&path, &solid(fg), &stroke, Transform::identity(), None);
                }
            }
        }
        BtnAction::Tool(Tool::Line) => {
            stroke_poly(pix, &[(cx - 7.0, cy + 7.0), (cx + 7.0, cy - 7.0)], false, 1.9, fg);
            fill_circle(pix, cx - 7.0, cy + 7.0, 1.9, fg);
            fill_circle(pix, cx + 7.0, cy - 7.0, 1.9, fg);
        }
        BtnAction::Tool(Tool::Arrow) => {
            let (x0, y0) = (cx - 7.0, cy + 7.0);
            let (x1, y1) = (cx + 7.5, cy - 7.5);
            let dx = x1 - x0;
            let dy = y1 - y0;
            let len = (dx * dx + dy * dy).sqrt();
            let ux = dx / len;
            let uy = dy / len;
            let head_len = 7.5;
            let head_half = 3.6;
            let bx = x1 - ux * head_len;
            let by = y1 - uy * head_len;
            stroke_poly(pix, &[(x0, y0), (bx + ux * 1.0, by + uy * 1.0)], false, 1.8, fg);
            fill_poly(
                pix,
                &[
                    (x1, y1),
                    (bx - uy * head_half, by + ux * head_half),
                    (bx + uy * head_half, by - ux * head_half),
                ],
                fg,
            );
        }
        BtnAction::Tool(Tool::Pen) => {
            // S-shaped squiggle
            let mut pb = PathBuilder::new();
            pb.move_to(cx - 7.5, cy + 4.0);
            pb.cubic_to(cx - 3.0, cy - 8.0, cx + 0.5, cy + 7.0, cx + 7.5, cy - 4.0);
            if let Some(path) = pb.finish() {
                stroke_round_poly(pix, &path, 1.9, fg);
            }
        }
        BtnAction::Tool(Tool::Highlight) => {
            // thick marker swash with a small nib
            stroke_poly(
                pix,
                &[(cx - 6.5, cy + 5.0), (cx + 4.0, cy - 5.5)],
                false,
                5.6,
                [255, 214, 60, 215],
            );
            fill_poly(
                pix,
                &[(cx + 7.8, cy - 7.8), (cx + 3.0, cy - 6.0), (cx + 6.0, cy - 3.2)],
                fg,
            );
        }
        BtnAction::Tool(Tool::Mosaic) => {
            // checkerboard 3x3
            let cell = 5.0;
            let x0 = cx - cell * 1.5;
            let y0 = cy - cell * 1.5;
            for gy in 0..3 {
                for gx in 0..3 {
                    if (gx + gy) % 2 == 0 {
                        fill_rect(pix, x0 + gx as f32 * cell, y0 + gy as f32 * cell, cell - 0.6, cell - 0.6, fg);
                    }
                }
            }
        }
        BtnAction::Tool(Tool::Text) => {
            fill_rect(pix, cx - 7.0, cy - 7.0, 14.0, 2.6, fg);
            fill_rect(pix, cx - 1.3, cy - 7.0, 2.6, 14.0, fg);
        }
        BtnAction::Tool(Tool::Number) => {
            if let Some(path) = PathBuilder::from_circle(cx, cy, 8.0) {
                let stroke = Stroke {
                    width: 1.7,
                    ..Stroke::default()
                };
                pix.stroke_path(&path, &solid(fg), &stroke, Transform::identity(), None);
            }
            let (ix, iy) = (cx.round(), cy.round());
            fill_rect(pix, ix - 1.0, iy - 4.5, 2.0, 9.0, fg);
            fill_rect(pix, ix - 3.0, iy - 3.5, 2.0, 2.0, fg);
        }
        BtnAction::Tool(Tool::Eraser) => {
            let pts = [
                (cx - 7.0, cy + 1.2),
                (cx - 1.2, cy - 6.2),
                (cx + 7.0, cy - 1.0),
                (cx + 1.2, cy + 6.4),
            ];
            stroke_poly(pix, &pts, true, 1.6, fg);
            stroke_poly(pix, &[(cx - 4.2, cy - 2.4), (cx + 4.0, cy + 2.6)], false, 1.6, fg);
        }
        BtnAction::WidthOpen => {
            let r = (1.5 + stroke_width * 0.55).clamp(2.0, 7.0);
            fill_circle(pix, cx, cy, r, fg);
            if let Some(path) = PathBuilder::from_circle(cx, cy, 9.0) {
                let stroke = Stroke {
                    width: 1.4,
                    ..Stroke::default()
                };
                pix.stroke_path(&path, &solid([fg[0], fg[1], fg[2], fg[3].min(150)]), &stroke, Transform::identity(), None);
            }
        }
        BtnAction::Width(_) => {}
        BtnAction::Scroll => {
            // tall page with a down arrow: scrolling / long screenshot
            if let Some(r) = frect(cx - 6.5, cy - 8.0, 13.0, 16.0) {
                let path = PathBuilder::from_rect(r);
                let stroke = Stroke {
                    width: 1.6,
                    line_join: LineJoin::Round,
                    ..Stroke::default()
                };
                pix.stroke_path(&path, &solid(fg), &stroke, Transform::identity(), None);
            }
            stroke_poly(pix, &[(cx, cy - 3.2), (cx, cy + 3.4)], false, 1.7, fg);
            fill_poly(
                pix,
                &[(cx, cy + 5.6), (cx - 3.2, cy + 1.8), (cx + 3.2, cy + 1.8)],
                fg,
            );
        }
        BtnAction::Ocr => {
            // scan corner brackets around the letter A
            let c = 7.4_f32;
            let l = 3.4_f32;
            for (sx, sy) in [(-1.0_f32, -1.0_f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                let px = cx + sx * c;
                let py = cy + sy * c;
                stroke_poly(
                    pix,
                    &[(px - sx * l, py), (px, py), (px, py - sy * l)],
                    false,
                    1.4,
                    fg,
                );
            }
            stroke_poly(
                pix,
                &[(cx - 3.6, cy + 3.8), (cx, cy - 3.8), (cx + 3.6, cy + 3.8)],
                false,
                1.5,
                fg,
            );
            stroke_poly(pix, &[(cx - 1.9, cy + 1.1), (cx + 1.9, cy + 1.1)], false, 1.4, fg);
        }
        BtnAction::Record => {
            // video camera: rounded body + lens wedge
            fill_round_rect(pix, cx - 8.5, cy - 5.0, 12.5, 10.0, 2.2, fg);
            fill_poly(
                pix,
                &[
                    (cx + 4.8, cy - 1.8),
                    (cx + 8.8, cy - 4.4),
                    (cx + 8.8, cy + 4.4),
                    (cx + 4.8, cy + 1.8),
                ],
                fg,
            );
        }
        BtnAction::Pin => {
            // pushpin: head bar, tapered body, needle
            fill_round_rect(pix, cx - 6.0, cy - 7.0, 12.0, 2.4, 1.0, fg);
            fill_poly(
                pix,
                &[
                    (cx - 3.6, cy - 5.0),
                    (cx + 3.6, cy - 5.0),
                    (cx + 1.6, cy + 1.2),
                    (cx - 1.6, cy + 1.2),
                ],
                fg,
            );
            let (ix, iy) = (cx.round(), cy.round());
            fill_rect(pix, ix - 1.0, iy + 1.0, 2.0, 7.0, fg);
        }
        BtnAction::Color(i) => {
            let c = crate::model::PALETTE[i.min(crate::model::PALETTE.len() - 1)];
            let r = 7.0;
            fill_circle(pix, cx, cy, r + 0.8, [0, 0, 0, 110]);
            fill_circle(pix, cx, cy, r, c);
            if i == color_idx {
                // outer ring
                if let Some(path) = PathBuilder::from_circle(cx, cy, r + 3.2) {
                    let stroke = Stroke {
                        width: 1.6,
                        ..Stroke::default()
                    };
                    pix.stroke_path(&path, &solid([255, 255, 255, 235]), &stroke, Transform::identity(), None);
                }
            }
            let _ = selected;
        }
        BtnAction::Undo => draw_history_icon(pix, cx, cy, fg, false),
        BtnAction::Redo => draw_history_icon(pix, cx, cy, fg, true),
        BtnAction::Finish => {
            let green = [52, 199, 89, fg[3]];
            stroke_poly(
                pix,
                &[(cx - 7.0, cy + 0.2), (cx - 2.0, cy + 5.2), (cx + 7.0, cy - 5.6)],
                false,
                2.3,
                green,
            );
        }
        BtnAction::Cancel => {
            let red = [255, 110, 100, fg[3]];
            stroke_poly(pix, &[(cx - 5.8, cy - 5.8), (cx + 5.8, cy + 5.8)], false, 2.1, red);
            stroke_poly(pix, &[(cx + 5.8, cy - 5.8), (cx - 5.8, cy + 5.8)], false, 2.1, red);
        }
    }
}

fn draw_history_icon(pix: &mut Pixmap, cx: f32, cy: f32, fg: [u8; 4], mirror: bool) {
    let sx = if mirror { -1.0 } else { 1.0 };
    let p = |x: f32, y: f32| (cx + x * sx, cy + y);
    // arc
    let mut pb = PathBuilder::new();
    let a = p(5.5, 4.5);
    pb.move_to(a.0, a.1);
    let c1 = p(5.5, -3.5);
    let c2 = p(0.5, -5.5);
    let e = p(-5.0, -1.5);
    pb.cubic_to(c1.0, c1.1, c2.0, c2.1, e.0, e.1);
    if let Some(path) = pb.finish() {
        stroke_round_poly(pix, &path, 1.8, fg);
    }
    // arrow head pointing left (towards the arc end)
    stroke_poly(pix, &[p(-1.0, -6.0), p(-5.6, -1.6), p(-0.4, 1.2)], false, 1.8, fg);
}

/// Reusable pause glyph (two bars) for recording controls.
pub fn draw_pause_icon(pix: &mut Pixmap, cx: f32, cy: f32, color: [u8; 4], scale: f32) {
    let s = scale;
    fill_round_rect(pix, cx - 5.4 * s, cy - 5.0 * s, 3.8 * s, 10.0 * s, 1.2 * s, color);
    fill_round_rect(pix, cx + 1.6 * s, cy - 5.0 * s, 3.8 * s, 10.0 * s, 1.2 * s, color);
}

/// Reusable play glyph (triangle) for recording controls.
pub fn draw_play_icon(pix: &mut Pixmap, cx: f32, cy: f32, color: [u8; 4], scale: f32) {
    let s = scale;
    fill_poly(
        pix,
        &[
            (cx - 3.6 * s, cy - 5.6 * s),
            (cx + 5.6 * s, cy),
            (cx - 3.6 * s, cy + 5.6 * s),
        ],
        color,
    );
}

/// Reusable ✓ glyph (finish buttons, scroll bar).
pub fn draw_check_icon(pix: &mut Pixmap, cx: f32, cy: f32, color: [u8; 4], scale: f32) {
    let s = scale;
    stroke_poly(
        pix,
        &[
            (cx - 6.0 * s, cy + 0.2 * s),
            (cx - 1.8 * s, cy + 4.6 * s),
            (cx + 6.2 * s, cy - 5.0 * s),
        ],
        false,
        2.2 * s,
        color,
    );
}

/// Reusable ✕ glyph (cancel buttons, scroll bar).
pub fn draw_cross_icon(pix: &mut Pixmap, cx: f32, cy: f32, color: [u8; 4], scale: f32) {
    let s = scale;
    stroke_poly(pix, &[(cx - 5.0 * s, cy - 5.0 * s), (cx + 5.0 * s, cy + 5.0 * s)], false, 2.0 * s, color);
    stroke_poly(pix, &[(cx + 5.0 * s, cy - 5.0 * s), (cx - 5.0 * s, cy + 5.0 * s)], false, 2.0 * s, color);
}

// ---------------------------------------------------------------------------
// Export
// ---------------------------------------------------------------------------

/// Crop `base` to `sel` and bake all annotations into it.
pub fn export_pixmap(base: &Pixmap, sel: &IRect, shapes: &[Shape]) -> Option<Pixmap> {
    let ir = IntRect::from_ltrb(sel.x, sel.y, sel.right(), sel.bottom())?;
    let mut out = base.clone_rect(ir)?;
    draw_shapes(&mut out, shapes, None, -(sel.x as f32), -(sel.y as f32), base);
    Some(out)
}

/// Resample `src` to `(w, h)` with bilinear filtering (used by pin windows).
pub fn scale_pixmap(src: &Pixmap, w: u32, h: u32) -> Option<Pixmap> {
    if w == 0 || h == 0 || src.width() == 0 || src.height() == 0 {
        return None;
    }
    let mut out = Pixmap::new(w, h)?;
    let sx = w as f32 / src.width() as f32;
    let sy = h as f32 / src.height() as f32;
    let paint = PixmapPaint {
        opacity: 1.0,
        blend_mode: BlendMode::Source,
        quality: FilterQuality::Bilinear,
    };
    out.draw_pixmap(
        0,
        0,
        src.as_ref(),
        &paint,
        Transform::from_scale(sx, sy),
        None,
    );
    Some(out)
}

/// Convert a pixmap to a top-down BGRA byte buffer for GDI presentation.
pub fn to_bgra(pix: &Pixmap, buf: &mut Vec<u8>) {
    let data = pix.data();
    buf.resize(data.len(), 0);
    for (dst, src) in buf.chunks_exact_mut(4).zip(data.chunks_exact(4)) {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = 255;
    }
}

/// Small helper so `Pixmap` construction from an opaque RGBA capture is readable.
pub fn pixmap_from_rgba(rgba: &[u8], w: u32, h: u32) -> Option<Pixmap> {
    let len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    if rgba.len() < len {
        return None;
    }
    let mut data = rgba[..len].to_vec();
    for px in data.chunks_exact_mut(4) {
        px[3] = 255;
    }
    Pixmap::from_vec(data, tiny_skia::IntSize::from_wh(w, h)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::IRect;
    use crate::model::{Shape, Tool, PALETTE, STROKE_WIDTHS};

    fn gradient_base(w: u32, h: u32) -> Pixmap {
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let r = (x * 255 / w.max(1)) as u8;
                let g = (y * 255 / h.max(1)) as u8;
                let b = (((x + y) % 256) as u8).wrapping_add(90);
                rgba.extend_from_slice(&[r, g, b, 255]);
            }
        }
        pixmap_from_rgba(&rgba, w, h).unwrap()
    }

    #[test]
    fn export_and_overlay_demo_sheet() {
        let (sw, sh) = (1024_i32, 600_i32);
        let base = gradient_base(sw as u32, sh as u32);
        let sel = IRect::new(60, 50, 760, 420);
        let shapes = vec![
            Shape::rect(90.0, 90.0, 250.0, 180.0, PALETTE[0], 3.0),
            Shape::ellipse(270.0, 80.0, 420.0, 180.0, PALETTE[2], 3.0),
            Shape::line(450.0, 80.0, 560.0, 180.0, PALETTE[5], 4.0),
            Shape::arrow(440.0, 200.0, 540.0, 110.0, PALETTE[3], 3.0),
            Shape::pen(
                vec![(100.0, 220.0), (140.0, 205.0), (180.0, 245.0), (230.0, 215.0)],
                PALETTE[1],
                4.0,
            ),
            Shape::highlight(
                vec![(250.0, 240.0), (330.0, 232.0), (400.0, 245.0)],
                PALETTE[1],
                4.0,
            ),
            Shape::mosaic(vec![(450.0, 240.0), (530.0, 240.0), (530.0, 265.0)]),
            Shape::text(100.0, 300.0, "截图测试 RustShot 123".into(), 22.0, PALETTE[4]),
            Shape::number(300.0, 320.0, 1, PALETTE[0]),
            Shape::number(340.0, 320.0, 12, PALETTE[3]),
            Shape::number(390.0, 320.0, 7, PALETTE[1]),
        ];

        let out = export_pixmap(&base, &sel, &shapes).expect("export");
        assert_eq!(out.width(), 760);
        assert_eq!(out.height(), 420);

        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target");
        out.save_png(dir.join("render_export_demo.png")).expect("save export demo");

        // Compose the full overlay view (as the user sees it during selection).
        let mut frame = base.clone();
        draw_shapes(&mut frame, &shapes, None, 0.0, 0.0, &base);
        draw_selection_chrome(&mut frame, &sel, true);
        let tb = layout_toolbar(&sel, sw, sh);
        draw_toolbar(&mut frame, &tb, Tool::Rect, 3, 7.0, true, false, true, Some(1));
        let panel = layout_width_panel(&tb, sw, sh);
        draw_width_panel(&mut frame, &panel, 7.0, Some(2));
        frame.save_png(dir.join("render_overlay_demo.png")).expect("save overlay demo");

        // Toolbar buttons cover every tool, colour, width, undo/redo, pin, finish, cancel.
        let kinds: Vec<BtnAction> = tb.buttons.iter().map(|b| b.action).collect();
        assert_eq!(kinds.len(), Tool::ALL.len() + PALETTE.len() + 6 + 3);
        assert!(kinds.contains(&BtnAction::Finish));
        assert!(kinds.contains(&BtnAction::Cancel));
        assert!(kinds.contains(&BtnAction::Pin));
        assert!(kinds.contains(&BtnAction::Scroll));
        assert!(kinds.contains(&BtnAction::Ocr));
        assert!(kinds.contains(&BtnAction::Record));
        assert!(kinds.contains(&BtnAction::WidthOpen));
        for t in Tool::ALL {
            assert!(kinds.contains(&BtnAction::Tool(t)), "missing {t:?}");
        }
        assert_eq!(hit_toolbar(&tb, tb.buttons[0].rect.x + 2, tb.buttons[0].rect.y + 2), Some(0));
        assert_eq!(hit_toolbar(&tb, 0, 0), None);

        // Width panel: 4 buttons, hit-testable, on screen, never overlapping the pill.
        assert_eq!(panel.buttons.len(), STROKE_WIDTHS.len());
        for (i, b) in panel.buttons.iter().enumerate() {
            assert_eq!(hit_panel(&panel, b.rect.x + 1, b.rect.y + 1), Some(i));
            assert_eq!(b.action, BtnAction::Width(i));
        }
        assert!(panel.rect.x >= 6 && panel.rect.x + panel.rect.w <= sw - 6);
        assert!(panel.rect.y >= 6 && panel.rect.y + panel.rect.h <= sh - 6);
        assert!(panel.rect.bottom() <= tb.pill.y || panel.rect.y >= tb.pill.bottom());

        // Toolbar stays on screen for a selection near every corner.
        for s in [
            IRect::new(0, 0, 50, 40),
            IRect::new(970, 20, 40, 40),
            IRect::new(0, 540, 60, 40),
            IRect::new(940, 520, 60, 60),
        ] {
            let t = layout_toolbar(&s, sw, sh);
            assert!(t.pill.x >= 6, "pill x {} for {:?}", t.pill.x, s);
            assert!(t.pill.y >= 6 && t.pill.y + t.pill.h <= sh - 6, "pill y {} for {:?}", t.pill.y, s);
            assert!(t.pill.x + t.pill.w <= sw - 6, "pill right for {:?}", t.pill.w);
            let p = layout_width_panel(&t, sw, sh);
            assert!(p.rect.x >= 6 && p.rect.x + p.rect.w <= sw - 6, "panel x for {:?}", s);
            assert!(p.rect.y >= 6 && p.rect.y + p.rect.h <= sh - 6, "panel y for {:?}", s);
        }
    }

    #[test]
    fn mosaic_and_shapes_change_pixels() {
        let base = gradient_base(200, 120);
        let before = base.data().to_vec();
        let shapes = vec![
            Shape::mosaic(vec![(40.0, 40.0), (120.0, 40.0)]),
            Shape::rect(10.0, 10.0, 60.0, 60.0, PALETTE[0], 3.0),
        ];
        let mut frame = base.clone();
        draw_shapes(&mut frame, &shapes, None, 0.0, 0.0, &base);
        let changed = frame.data().iter().zip(before.iter()).filter(|(a, b)| a != b).count();
        assert!(changed > 500, "expected many changed pixels, got {changed}");
        // far corner untouched
        assert_eq!(frame.pixel(195, 115), base.pixel(195, 115));
    }

    #[test]
    fn line_highlight_and_number_render() {
        let base = gradient_base(240, 120);
        let mut frame = base.clone();
        let shapes = vec![
            Shape::line(20.0, 20.0, 100.0, 20.0, PALETTE[0], 4.0),
            Shape::highlight(vec![(20.0, 60.0), (120.0, 60.0)], [255, 214, 10, 255], 4.0),
            Shape::number(180.0, 80.0, 3, PALETTE[3]),
        ];
        draw_shapes(&mut frame, &shapes, None, 0.0, 0.0, &base);
        // Line pixel differs from background along its path.
        assert_ne!(frame.pixel(60, 20), base.pixel(60, 20));
        // Highlight blends (semi-transparent) rather than replacing with solid yellow.
        let hl = frame.pixel(70, 60).unwrap();
        let bp = base.pixel(70, 60).unwrap();
        assert_ne!(Some(hl), base.pixel(70, 60));
        assert!(
            hl.red() > bp.red() && hl.green() > bp.green(),
            "highlight should brighten, got {:?} over {:?}",
            hl,
            bp
        );
        // Number badge disc is white halo + blue core, and the glyph darkens/lightens pixels.
        assert_eq!(frame.pixel(180, 68).unwrap().alpha(), 255);
        let badge_changed = (0..18)
            .flat_map(|x| (0..18).map(move |y| (180 + x - 9, 80 + y - 9)))
            .filter(|&(x, y)| frame.pixel(x as u32, y as u32) != base.pixel(x as u32, y as u32))
            .count();
        assert!(badge_changed > 150, "number badge should cover pixels, got {badge_changed}");
    }

    #[test]
    fn eraser_hit_shape_covers_each_kind() {
        let rect = Shape::rect(50.0, 50.0, 150.0, 120.0, PALETTE[0], 3.0);
        assert!(hit_shape(&rect, 100.0, 85.0, 2.0));
        assert!(hit_shape(&rect, 47.0, 85.0, 4.0));
        assert!(!hit_shape(&rect, 20.0, 20.0, 2.0));

        let line = Shape::line(0.0, 0.0, 100.0, 0.0, PALETTE[0], 4.0);
        assert!(hit_shape(&line, 50.0, 2.0, 1.0));
        assert!(!hit_shape(&line, 50.0, 10.0, 1.0));

        let pen = Shape::pen(vec![(0.0, 0.0), (100.0, 100.0)], PALETTE[0], 4.0);
        assert!(hit_shape(&pen, 50.0, 51.0, 1.0));
        assert!(!hit_shape(&pen, 10.0, 90.0, 1.0));

        let hl = Shape::highlight(vec![(0.0, 0.0), (100.0, 0.0)], PALETTE[0], 2.0);
        // highlight is widened: ~11.4px thick here
        assert!(hit_shape(&hl, 50.0, 5.0, 0.5));
        assert!(!hit_shape(&hl, 50.0, 12.0, 0.5));

        let mosaic = Shape::mosaic(vec![(40.0, 40.0)]);
        assert!(hit_shape(&mosaic, 40.0, 52.0, 0.0));
        assert!(!hit_shape(&mosaic, 40.0, 70.0, 0.0));

        let num = Shape::number(100.0, 100.0, 1, PALETTE[0]);
        assert!(hit_shape(&num, 100.0, 110.0, 0.0));
        assert!(!hit_shape(&num, 100.0, 130.0, 0.0));

        let txt = Shape::text(30.0, 30.0, "RustShot 截图".into(), 20.0, PALETTE[0]);
        assert!(hit_shape(&txt, 35.0, 38.0, 2.0));
        assert!(!hit_shape(&txt, 300.0, 300.0, 2.0));
    }

    #[test]
    fn scale_pixmap_resamples() {
        let base = gradient_base(100, 50);
        let up = scale_pixmap(&base, 200, 100).expect("upscale");
        assert_eq!((up.width(), up.height()), (200, 100));
        let down = scale_pixmap(&base, 25, 12).expect("downscale");
        assert_eq!((down.width(), down.height()), (25, 12));
        assert!(scale_pixmap(&base, 0, 10).is_none());
    }
}
