//! All 2D painting on tiny-skia pixmaps: annotations, dim mask, selection
//! chrome, toolbar and its vector icons.

use std::cell::Cell;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};

use tiny_skia::{
    BlendMode, Color, FillRule, FilterQuality, GradientStop, IntRect, LineCap, LineJoin,
    LinearGradient, Paint, Path, PathBuilder, Pixmap, PixmapPaint, Point, Rect, SpreadMode, Stroke,
    StrokeDash, Transform,
};

use crate::geom::{handle_point, IRect, ALL_HANDLES};
use crate::model::{
    Rgba, Shape, ShapeKind, ShapeStyle, Tool, NUMBER_FONT_PX, NUMBER_RADIUS, STROKE_WIDTHS,
};
use crate::text::{self, TextMask};
use crate::theme;

// ---------------------------------------------------------------------------
// UI scale: logical (96-DPI) pixels -> physical pixels
// ---------------------------------------------------------------------------

thread_local! {
    /// Session UI scale read by self-contained physical-coordinate UI such as
    /// the selection chrome. 1.0 on standard-DPI displays.
    static UI_SCALE: Cell<f32> = const { Cell::new(1.0) };
    /// Logical-to-physical scale applied by the paint primitives while inside
    /// `with_draw_scale` (overlay toolbar / style bar / property bar). 1.0
    /// everywhere else so annotations and full-screen blits stay 1:1.
    static DRAW_SCALE: Cell<f32> = const { Cell::new(1.0) };
}

/// UI scale of the active overlay session (1.0 by default).
pub fn ui_scale() -> f32 {
    UI_SCALE.get()
}

pub fn set_ui_scale(s: f32) {
    UI_SCALE.set(s.clamp(0.5, 6.0));
}

/// Explicit `SNOWSHOT_UI_SCALE` override (0.75–4.0), if set to a valid value.
/// Useful for testing and for forcing a larger UI on very dense panels.
pub fn ui_scale_override() -> Option<f32> {
    let v = std::env::var("SNOWSHOT_UI_SCALE").ok()?;
    let f = v.trim().parse::<f32>().ok()?;
    (f.is_finite() && (0.75..=4.0).contains(&f)).then_some(f)
}

/// Preferred UI scale for auxiliary windows (scroll / record control bars):
/// the env override, else the system DPI / 96.
pub fn default_ui_scale() -> f32 {
    if let Some(f) = ui_scale_override() {
        return f;
    }
    unsafe {
        let dpi = windows_sys::Win32::UI::HiDpi::GetDpiForSystem();
        if dpi >= 48 {
            dpi as f32 / 96.0
        } else {
            1.0
        }
    }
}

/// Current logical-to-physical drawing scale (1.0 outside `with_draw_scale`).
pub fn draw_scale() -> f32 {
    DRAW_SCALE.get()
}

/// Run `f` with the paint primitives scaling every logical coordinate, width,
/// radius and dash by `k` about the origin. Lets the toolbar keep drawing in
/// 96-DPI logical pixels while landing crisply on high-DPI (4K) displays.
pub fn with_draw_scale<R>(k: f32, f: impl FnOnce() -> R) -> R {
    struct Restore(f32);
    impl Drop for Restore {
        fn drop(&mut self) {
            DRAW_SCALE.set(self.0);
        }
    }
    let prev = DRAW_SCALE.replace(k.clamp(0.5, 6.0));
    let _restore = Restore(prev);
    f()
}

#[inline]
fn sc(v: f32) -> f32 {
    v * DRAW_SCALE.get()
}

#[inline]
fn sc_xy(x: f32, y: f32) -> (f32, f32) {
    let k = DRAW_SCALE.get();
    (x * k, y * k)
}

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
    Rect::from_xywh(sc(x), sc(y), sc(w), sc(h))
}

pub fn fill_rect(pix: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, rgba: [u8; 4]) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    if let Some(r) = frect(x, y, w, h) {
        pix.fill_rect(r, &solid(rgba), Transform::identity(), None);
    }
}

/// Dim everything outside `sel` with a uniform black veil. The frame is an
/// opaque premultiplied RGBA pixmap, so blending black at alpha `a` reduces to
/// scaling R/G/B by `(255 - a) / 255`: exact integer approximation
/// `round(v * keep / 255) ≈ ((v * keep + 128) * 257) >> 16`, SSE2-vectorised.
pub fn dim_outside(pix: &mut Pixmap, sel: &IRect, alpha: u8) {
    let sw = pix.width() as i32;
    let sh = pix.height() as i32;
    if sw <= 0 || sh <= 0 {
        return;
    }
    let keep = (255u32).saturating_sub(alpha as u32) as u16;
    let stride = sw as usize * 4;
    let y0 = sel.y.clamp(0, sh) as usize;
    let y1 = sel.bottom().clamp(0, sh) as usize;
    let x0 = sel.x.clamp(0, sw) as usize * 4;
    let x1 = sel.right().clamp(0, sw) as usize * 4;
    let data = pix.data_mut();
    for y in 0..y0 {
        dim_row(&mut data[y * stride..(y + 1) * stride], keep);
    }
    for y in y1..sh as usize {
        dim_row(&mut data[y * stride..(y + 1) * stride], keep);
    }
    for y in y0..y1 {
        let row = &mut data[y * stride..(y + 1) * stride];
        if x0 > 0 {
            dim_row(&mut row[..x0], keep);
        }
        if x1 < stride {
            dim_row(&mut row[x1..], keep);
        }
    }
}

fn dim_row(row: &mut [u8], keep: u16) {
    let mut i = 0usize;
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use std::arch::x86_64::*;
        let vk = _mm_set1_epi16(keep as i16);
        let vround = _mm_set1_epi16(128);
        let v257 = _mm_set1_epi16(0x0101);
        let alpha_mask = _mm_setr_epi8(0, 0, 0, -1, 0, 0, 0, -1, 0, 0, 0, -1, 0, 0, 0, -1);
        let ptr = row.as_mut_ptr();
        while i + 16 <= row.len() {
            let p = ptr.add(i);
            let x = _mm_loadu_si128(p as *const __m128i);
            let lo = _mm_cvtepu8_epi16(x);
            let hi = _mm_cvtepu8_epi16(_mm_srli_si128(x, 8));
            let mlo = _mm_mulhi_epu16(_mm_add_epi16(_mm_mullo_epi16(lo, vk), vround), v257);
            let mhi = _mm_mulhi_epu16(_mm_add_epi16(_mm_mullo_epi16(hi, vk), vround), v257);
            let packed = _mm_packus_epi16(mlo, mhi);
            _mm_storeu_si128(p as *mut __m128i, _mm_or_si128(packed, alpha_mask));
            i += 16;
        }
    }
    let k = keep as u32;
    while i + 4 <= row.len() {
        let px = &mut row[i..i + 4];
        px[0] = ((px[0] as u32 * k + 128) * 257 >> 16).min(255) as u8;
        px[1] = ((px[1] as u32 * k + 128) * 257 >> 16).min(255) as u8;
        px[2] = ((px[2] as u32 * k + 128) * 257 >> 16).min(255) as u8;
        px[3] = 255;
        i += 4;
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
            width: sc(width),
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        pix.stroke_path(&path, &solid(rgba), &stroke, Transform::identity(), None);
    }
}

/// Vertical two-stop gradient inside a rounded rectangle (used by the OCR
/// window header and its primary button).
pub fn fill_round_rect_gradient(
    pix: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    top: [u8; 4],
    bottom: [u8; 4],
) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let Some(path) = rounded_rect_path(x, y, w, h, radius) else {
        return;
    };
    let Some(shader) = LinearGradient::new(
        Point::from_xy(sc(x), sc(y)),
        Point::from_xy(sc(x), sc(y + h)),
        vec![
            GradientStop::new(0.0, Color::from_rgba8(top[0], top[1], top[2], top[3])),
            GradientStop::new(1.0, Color::from_rgba8(bottom[0], bottom[1], bottom[2], bottom[3])),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    ) else {
        return;
    };
    let paint = Paint {
        shader,
        anti_alias: true,
        ..Paint::default()
    };
    pix.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
}

/// Flat snowair-style panel: solid dark fill + crisp inner 1px border.
/// Deliberately no drop shadow: the bar stays clean over any screenshot.
pub fn draw_panel(pix: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, r: f32, t: f32) {
    let a = t.clamp(0.0, 1.0);
    if a <= 0.0 || w <= 0.0 || h <= 0.0 {
        return;
    }
    fill_round_rect(pix, x, y, w, h, r, theme::with_alpha(theme::SURFACE, a));
    stroke_round_rect(
        pix,
        x + 0.5,
        y + 0.5,
        w - 1.0,
        h - 1.0,
        (r - 0.5).max(0.0),
        1.0,
        theme::with_alpha(theme::EDGE_BORDER, a),
    );
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Path> {
    let (x, y, w, h, r) = (sc(x), sc(y), sc(w), sc(h), sc(r));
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
    let p0 = sc_xy(pts[0].0, pts[0].1);
    pb.move_to(p0.0, p0.1);
    for p in &pts[1..] {
        let q = sc_xy(p.0, p.1);
        pb.line_to(q.0, q.1);
    }
    if close {
        pb.close();
    }
    if let Some(path) = pb.finish() {
        let stroke = Stroke {
            width: sc(width),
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
    let p0 = sc_xy(pts[0].0, pts[0].1);
    pb.move_to(p0.0, p0.1);
    for p in &pts[1..] {
        let q = sc_xy(p.0, p.1);
        pb.line_to(q.0, q.1);
    }
    pb.close();
    if let Some(path) = pb.finish() {
        pix.fill_path(&path, &solid(rgba), FillRule::Winding, Transform::identity(), None);
    }
}

pub fn fill_circle(pix: &mut Pixmap, cx: f32, cy: f32, r: f32, rgba: [u8; 4]) {
    if r <= 0.0 {
        return;
    }
    let (cx, cy, r) = (sc(cx), sc(cy), sc(r));
    if let Some(path) = PathBuilder::from_circle(cx, cy, r) {
        pix.fill_path(&path, &solid(rgba), FillRule::Winding, Transform::identity(), None);
    }
}

/// Stroke a circle outline.
pub fn stroke_circle(pix: &mut Pixmap, cx: f32, cy: f32, r: f32, width: f32, rgba: [u8; 4]) {
    if r <= 0.0 {
        return;
    }
    let (cx, cy, r) = (sc(cx), sc(cy), sc(r));
    if let Some(path) = PathBuilder::from_circle(cx, cy, r) {
        let stroke = Stroke {
            width: sc(width).max(0.5),
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        pix.stroke_path(&path, &solid(rgba), &stroke, Transform::identity(), None);
    }
}

/// Copy `src` over `dst` (same size, both opaque).
pub fn copy_pixmap(dst: &mut Pixmap, src: &Pixmap) {
    let len = dst.data().len().min(src.data().len());
    dst.data_mut()[..len].copy_from_slice(&src.data()[..len]);
}

/// Copy a clipped rectangle `rect` from `src` into `dst` (same dimensions).
pub fn copy_rect(dst: &mut Pixmap, src: &Pixmap, rect: &IRect) {
    let w = dst.width() as i32;
    let h = dst.height() as i32;
    let x0 = rect.x.clamp(0, w) as usize;
    let x1 = rect.right().clamp(0, w) as usize;
    let y0 = rect.y.clamp(0, h) as usize;
    let y1 = rect.bottom().clamp(0, h) as usize;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let stride = w as usize * 4;
    let a = x0 * 4;
    let b = x1 * 4;
    let src_data = src.data();
    let dst_data = dst.data_mut();
    for y in y0..y1 {
        let off = y * stride;
        dst_data[off + a..off + b].copy_from_slice(&src_data[off + a..off + b]);
    }
}

/// Conservative axis-aligned bounds of a shape (for dirty-rect tracking).
pub fn shape_bounds(shape: &Shape) -> IRect {
    let pad = shape.width.max(1.0) * 0.5 + 2.0;
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    let mut add = |x: f32, y: f32, ex: f32, ey: f32| {
        x0 = x0.min(x - ex);
        y0 = y0.min(y - ey);
        x1 = x1.max(x + ex);
        y1 = y1.max(y + ey);
    };
    match &shape.kind {
        ShapeKind::Rect { x0: a, y0: b, x1: c, y1: d }
        | ShapeKind::Ellipse { x0: a, y0: b, x1: c, y1: d } => {
            let (l, t) = (a.min(*c), b.min(*d));
            let (r, btm) = (a.max(*c), b.max(*d));
            return IRect::new(
                (l - pad).floor() as i32,
                (t - pad).floor() as i32,
                (r - l + pad * 2.0).ceil() as i32,
                (btm - t + pad * 2.0).ceil() as i32,
            );
        }
        ShapeKind::Line { x0: a, y0: b, x1: c, y1: d }
        | ShapeKind::Arrow { x0: a, y0: b, x1: c, y1: d } => {
            add(*a, *b, pad + 6.0, pad + 6.0);
            add(*c, *d, pad + 6.0, pad + 6.0);
        }
        ShapeKind::Pen { points } => {
            let p = shape.width * 0.5 + 2.0;
            for &(x, y) in points {
                add(x, y, p, p);
            }
        }
        ShapeKind::Highlight { points } => {
            let p = highlight_width(shape.width) * 0.5 + 2.0;
            for &(x, y) in points {
                add(x, y, p, p);
            }
        }
        ShapeKind::Mosaic { points } => {
            let p = shape.width * 0.5 + shape.style.mosaic_block() as f32 + 2.0;
            for &(x, y) in points {
                add(x, y, p, p);
            }
        }
        ShapeKind::Text { x, y, text, px } => {
            let (w, h) = text::rasterize_cached_weight(text, *px, shape.style.text_weight())
                .map(|m| (m.width as f32, m.height as f32))
                .unwrap_or((80.0, *px + 6.0));
            return IRect::new(
                (*x - 2.0).floor() as i32,
                (*y - 2.0).floor() as i32,
                (w + 4.0).ceil() as i32,
                (h + 4.0).ceil() as i32,
            );
        }
        ShapeKind::Number { x, y, .. } => {
            let r = NUMBER_RADIUS * shape.style.number_scale() + 3.0;
            return IRect::new((x - r).floor() as i32, (y - r).floor() as i32, (r * 2.0).ceil() as i32, (r * 2.0).ceil() as i32);
        }
    }
    if x0 > x1 || y0 > y1 {
        return IRect::new(0, 0, 0, 0);
    }
    IRect::new(
        x0.floor() as i32,
        y0.floor() as i32,
        (x1 - x0).ceil() as i32,
        (y1 - y0).ceil() as i32,
    )
}

/// Bounding box of all visible shapes (committed + live + the one being drawn).
pub fn shapes_bounds(shapes: &[Shape], active: Option<&Shape>) -> Option<IRect> {
    let mut acc: Option<IRect> = None;
    for sh in shapes.iter().chain(active) {
        let b = shape_bounds(sh);
        if b.w <= 0 || b.h <= 0 {
            continue;
        }
        acc = Some(match acc {
            None => b,
            Some(a) => {
                let x0 = a.x.min(b.x);
                let y0 = a.y.min(b.y);
                let x1 = a.right().max(b.right());
                let y1 = a.bottom().max(b.bottom());
                IRect::new(x0, y0, x1 - x0, y1 - y0)
            }
        });
    }
    acc
}

fn hash_f32<H: Hasher>(h: &mut H, v: f32) {
    v.to_bits().hash(h);
}

fn hash_shape<H: Hasher>(h: &mut H, s: &Shape) {
    s.color.hash(h);
    hash_f32(h, s.width);
    let st = &s.style;
    (
        st.fill,
        st.round,
        st.dashed,
        st.arrow_head,
        st.cap,
        st.opacity,
        st.strength,
        st.number_size,
        st.text_size,
        st.bold,
    )
        .hash(h);
    match &s.kind {
        ShapeKind::Rect { x0, y0, x1, y1 } => {
            0u8.hash(h);
            for v in [x0, y0, x1, y1] {
                hash_f32(h, *v);
            }
        }
        ShapeKind::Ellipse { x0, y0, x1, y1 } => {
            1u8.hash(h);
            for v in [x0, y0, x1, y1] {
                hash_f32(h, *v);
            }
        }
        ShapeKind::Line { x0, y0, x1, y1 } => {
            2u8.hash(h);
            for v in [x0, y0, x1, y1] {
                hash_f32(h, *v);
            }
        }
        ShapeKind::Arrow { x0, y0, x1, y1 } => {
            3u8.hash(h);
            for v in [x0, y0, x1, y1] {
                hash_f32(h, *v);
            }
        }
        ShapeKind::Pen { points } => {
            4u8.hash(h);
            points.len().hash(h);
            for p in points {
                hash_f32(h, p.0);
                hash_f32(h, p.1);
            }
        }
        ShapeKind::Highlight { points } => {
            5u8.hash(h);
            points.len().hash(h);
            for p in points {
                hash_f32(h, p.0);
                hash_f32(h, p.1);
            }
        }
        ShapeKind::Mosaic { points } => {
            6u8.hash(h);
            points.len().hash(h);
            for p in points {
                hash_f32(h, p.0);
                hash_f32(h, p.1);
            }
        }
        ShapeKind::Text { x, y, text, px } => {
            7u8.hash(h);
            hash_f32(h, *x);
            hash_f32(h, *y);
            hash_f32(h, *px);
            text.hash(h);
        }
        ShapeKind::Number { x, y, n } => {
            8u8.hash(h);
            hash_f32(h, *x);
            hash_f32(h, *y);
            n.hash(h);
        }
    }
}

/// Hash visible shapes for the overlay's stage cache key.
pub fn hash_shapes<H: Hasher>(h: &mut H, shapes: &[Shape], active: Option<&Shape>) {
    shapes.len().hash(h);
    for sh in shapes {
        hash_shape(h, sh);
    }
    match active {
        Some(sh) => {
            1u8.hash(h);
            hash_shape(h, sh);
        }
        None => 0u8.hash(h),
    }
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

/// Draw one line of text clipped to `max_w`, vertically centred on `cy`.
/// Returns the drawn width in pixels (0 when nothing could be rasterised).
#[allow(clippy::too_many_arguments)]
pub fn draw_text_clipped(
    pix: &mut Pixmap,
    text: &str,
    px: f32,
    weight: u32,
    x: i32,
    cy: i32,
    max_w: i32,
    color: [u8; 4],
) -> i32 {
    // Scale-aware: font size, clip width, position and the returned width are
    // given in logical pixels; the mask is rasterised at the physical size.
    let k = DRAW_SCALE.get();
    let Some(mask) = text::rasterize_cached_weight(text, px * k, weight) else {
        return 0;
    };
    let logical_max_w = (max_w as f32 * k).round() as i32;
    let w = mask.width.min(logical_max_w.max(0));
    let h = mask.height;
    if w <= 0 || h <= 0 {
        return 0;
    }
    let m = if w == mask.width {
        TextMask {
            width: mask.width,
            height: h,
            alpha: mask.alpha.clone(),
        }
    } else {
        let mut alpha = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            alpha.extend_from_slice(
                &mask.alpha[(y * mask.width) as usize..(y * mask.width + w) as usize],
            );
        }
        TextMask {
            width: w,
            height: h,
            alpha,
        }
    };
    let px_x = (x as f32 * k).round() as i32;
    let px_cy = (cy as f32 * k).round() as i32;
    blend_mask(pix, &m, px_x, px_cy - h / 2, color);
    ((w as f32) / k).round() as i32
}

/// Rasterise a UI label at the current draw scale and centre it on a logical
/// point `(cx, cy)`. `blend_mask` works in physical pixels, so the scaled
/// top-left is computed here. Returns the logical width.
fn draw_ui_text_centered(
    pix: &mut Pixmap,
    text: &str,
    px: f32,
    weight: u32,
    cx: f32,
    cy: f32,
    color: [u8; 4],
) -> f32 {
    let k = DRAW_SCALE.get();
    let Some(m) = text::rasterize_cached_weight(text, px * k, weight) else {
        return 0.0;
    };
    let lw = m.width as f32 / k;
    let lh = m.height as f32 / k;
    let tx = ((cx - lw / 2.0) * k).round() as i32;
    let ty = ((cy - lh / 2.0) * k).round() as i32;
    blend_mask(pix, &m, tx, ty, color);
    lw
}

// ---------------------------------------------------------------------------
// Annotations
// ---------------------------------------------------------------------------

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
    let style = shape.style;
    match &shape.kind {
        ShapeKind::Rect { x0, y0, x1, y1 } => {
            let Some(r) = norm_rect(*x0 + tx, *y0 + ty, *x1 + tx, *y1 + ty) else {
                return;
            };
            let rad = if style.round {
                (r.width().min(r.height()) * 0.20).clamp(6.0, 36.0)
            } else {
                0.0
            };
            let Some(path) = rounded_rect_at(r, rad) else {
                return;
            };
            let fa = style.fill_alpha();
            if fa > 0 {
                fill_path(
                    pix,
                    &path,
                    [shape.color[0], shape.color[1], shape.color[2], fa],
                );
            }
            stroke_styled(pix, &path, shape.width, shape.color, style.dashed, false);
        }
        ShapeKind::Ellipse { x0, y0, x1, y1 } => {
            let Some(r) = norm_rect(*x0 + tx, *y0 + ty, *x1 + tx, *y1 + ty) else {
                return;
            };
            let Some(path) = PathBuilder::from_oval(r) else {
                return;
            };
            let fa = style.fill_alpha();
            if fa > 0 {
                fill_path(
                    pix,
                    &path,
                    [shape.color[0], shape.color[1], shape.color[2], fa],
                );
            }
            stroke_styled(pix, &path, shape.width, shape.color, style.dashed, false);
        }
        ShapeKind::Line { x0, y0, x1, y1 } => {
            let mut pb = PathBuilder::new();
            pb.move_to(*x0 + tx, *y0 + ty);
            pb.line_to(*x1 + tx, *y1 + ty);
            if let Some(path) = pb.finish() {
                stroke_styled(pix, &path, shape.width, shape.color, style.dashed, false);
            }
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
            let big = style.arrow_head == 1;
            let head_len = if big {
                (shape.width * 6.0).max(20.0).min(len)
            } else {
                (shape.width * 4.2).max(12.0).min(len)
            };
            let head_half = if big {
                head_len * 0.48
            } else {
                head_len * 0.52
            };
            let shaft_w = if big {
                (shape.width * 1.15).max(shape.width + 0.5)
            } else {
                shape.width
            };
            let bx = x1 - ux * head_len;
            let by = y1 - uy * head_len;

            // shaft
            let mut pb = PathBuilder::new();
            pb.move_to(x0, y0);
            pb.line_to(bx, by);
            if let Some(path) = pb.finish() {
                stroke_styled(pix, &path, shaft_w, shape.color, style.dashed, false);
            }
            // head(s)
            let mut head = |tip: (f32, f32), dir: (f32, f32)| {
                let (tx_, ty_) = tip;
                let (dx_, dy_) = dir;
                let b = (tx_ - dx_ * head_len, ty_ - dy_ * head_len);
                fill_poly(
                    pix,
                    &[
                        (tx_, ty_),
                        (b.0 - dy_ * head_half, b.1 + dx_ * head_half),
                        (b.0 + dy_ * head_half, b.1 - dx_ * head_half),
                    ],
                    shape.color,
                );
            };
            head((x1, y1), (ux, uy));
            if style.arrow_head == 2 {
                head((x0, y0), (-ux, -uy));
            }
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
                stroke_styled(
                    pix,
                    &path,
                    shape.width,
                    shape.color,
                    style.dashed,
                    style.cap == 1,
                );
            }
        }
        ShapeKind::Highlight { points } => {
            draw_highlight(pix, points, shape.width, shape.color, tx, ty, style.highlight_alpha())
        }
        ShapeKind::Mosaic { points } => {
            draw_mosaic(pix, points, shape.width, tx, ty, base, style.mosaic_block())
        }
        ShapeKind::Text { x, y, text, px } => {
            if let Some(mask) = text::rasterize_cached_weight(text, *px, style.text_weight()) {
                blend_mask(pix, &mask, (*x + tx) as i32, (*y + ty) as i32, shape.color);
            }
        }
        ShapeKind::Number { x, y, n } => {
            draw_number(pix, *x + tx, *y + ty, *n, shape.color, style.number_scale())
        }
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
    alpha: u8,
) {
    if points.is_empty() {
        return;
    }
    let c = [color[0], color[1], color[2], alpha];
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

fn draw_number(pix: &mut Pixmap, cx: f32, cy: f32, n: u32, color: Rgba, scale: f32) {
    let radius = NUMBER_RADIUS * scale;
    let font_px = NUMBER_FONT_PX * scale;
    // White halo keeps the badge readable on any background.
    fill_circle(pix, cx, cy, radius + 1.5, [255, 255, 255, 235]);
    fill_circle(pix, cx, cy, radius, [color[0], color[1], color[2], 255]);
    let label = n.to_string();
    if let Some(mask) = text::rasterize_semibold(&label, font_px) {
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
        ShapeKind::Text { x, y, text, px: size } => {
            match text::rasterize_cached_weight(text, *size, shape.style.text_weight()) {
            Some(mask) => {
                px >= *x - tol
                    && px <= *x + mask.width as f32 + tol
                    && py >= *y - tol
                    && py <= *y + mask.height as f32 + tol
            }
                None => false,
            }
        }
        ShapeKind::Number { x, y, .. } => {
            let dx = px - *x;
            let dy = py - *y;
            let r = NUMBER_RADIUS * shape.style.number_scale() + tol;
            dx * dx + dy * dy <= r * r
        }
    }
}

fn fill_path(pix: &mut Pixmap, path: &Path, rgba: Rgba) {
    pix.fill_path(path, &solid(rgba), FillRule::Winding, Transform::identity(), None);
}

/// Stroke a path with optional dash pattern and square caps.
fn stroke_styled(
    pix: &mut Pixmap,
    path: &Path,
    width: f32,
    rgba: Rgba,
    dashed: bool,
    square_cap: bool,
) {
    let w = width.max(1.0);
    let stroke = Stroke {
        width: w,
        line_cap: if square_cap { LineCap::Butt } else { LineCap::Round },
        line_join: LineJoin::Round,
        dash: if dashed {
            StrokeDash::new(vec![(w * 2.8).max(7.0), (w * 2.1).max(6.0)], 0.0)
        } else {
            None
        },
        ..Stroke::default()
    };
    pix.stroke_path(path, &solid(rgba), &stroke, Transform::identity(), None);
}

/// Rounded rect path, or a plain rect path when radius is ~0.
fn rounded_rect_at(r: Rect, rad: f32) -> Option<Path> {
    if rad > 0.5 {
        rounded_rect_path(r.x(), r.y(), r.width(), r.height(), rad)
    } else {
        Some(PathBuilder::from_rect(r))
    }
}

fn stroke_round_poly(pix: &mut Pixmap, path: &Path, width: f32, rgba: Rgba) {
    let stroke = Stroke {
        width: sc(width).max(1.0),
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

#[allow(clippy::too_many_arguments)]
fn draw_mosaic(
    pix: &mut Pixmap,
    points: &[(f32, f32)],
    width: f32,
    tx: f32,
    ty: f32,
    base: &Pixmap,
    block: i32,
) {
    if points.is_empty() {
        return;
    }
    let radius = (width * 0.5).max(4.0);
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

const DIM: [u8; 4] = [0, 0, 0, 126];
pub const ACCENT: [u8; 4] = theme::ACCENT;
const HANDLE_SIZE: f32 = 9.0;

/// Dim everything outside `sel`, draw the accent frame, rounded handles and a
/// live `W × H` chip.
pub fn draw_selection_chrome(pix: &mut Pixmap, sel: &IRect, show_handles: bool) {
    let sw = pix.width() as i32;
    let sh = pix.height() as i32;
    // The selection lives in physical pixels, so scale the chrome geometry by
    // the session UI scale (handles, frame stroke, W × H badge).
    let k = ui_scale();
    dim_outside(pix, sel, DIM[3]);

    let (fx, fy, fw, fh) = (sel.x as f32, sel.y as f32, sel.w as f32, sel.h as f32);
    // Frame: dark contact line outside, crisp accent stroke on top.
    stroke_round_rect(
        pix,
        fx - k,
        fy - k,
        fw + 2.0 * k,
        fh + 2.0 * k,
        k,
        2.0 * k,
        [0, 0, 0, 64],
    );
    stroke_round_rect(
        pix,
        fx + 0.75 * k,
        fy + 0.75 * k,
        fw - 1.5 * k,
        fh - 1.5 * k,
        0.0,
        1.5 * k,
        ACCENT,
    );

    if show_handles {
        let size = HANDLE_SIZE * k;
        let half = size * 0.5;
        for h in ALL_HANDLES {
            let (hx, hy) = handle_point(sel, h);
            let x = hx as f32 - half;
            let y = hy as f32 - half;
            fill_round_rect(
                pix,
                x - 0.5 * k,
                y + 0.5 * k,
                size + k,
                size + k,
                3.4 * k,
                [0, 0, 0, 84],
            );
            fill_round_rect(pix, x, y, size, size, 2.6 * k, [255, 255, 255, 255]);
            stroke_round_rect(
                pix,
                x + 0.5 * k,
                y + 0.5 * k,
                size - k,
                size - k,
                2.2 * k,
                1.2 * k,
                ACCENT,
            );
        }
    }

    // Live dimension chip: inside the top-left corner, or just above it when
    // the selection is too small to hold it.
    if sel.w as f32 >= 16.0 * k && sel.h as f32 >= 16.0 * k {
        if let Some(mask) =
            text::rasterize_semibold(&format!("{} × {}", sel.w, sel.h), 12.0 * k)
        {
            let pad_x = 8.0 * k;
            let pad_y = 4.0 * k;
            let cw = mask.width as f32 + pad_x * 2.0;
            let ch = mask.height as f32 + pad_y * 2.0;
            let (mut cx, mut cy) = (fx + 8.0 * k, fy + 8.0 * k);
            if (sel.w as f32) < cw + 16.0 * k || (sel.h as f32) < ch + 16.0 * k {
                cx = fx;
                cy = fy - ch - 6.0 * k;
                if cy < 4.0 * k {
                    cy = fy + 4.0 * k;
                }
            }
            let m = 4.0 * k;
            cx = cx.clamp(m, (sw as f32 - cw - m).max(m));
            cy = cy.clamp(m, (sh as f32 - ch - m).max(m));
            fill_round_rect(pix, cx, cy + k, cw, ch, 7.0 * k, [0, 0, 0, 84]);
            fill_round_rect(pix, cx, cy, cw, ch, 7.0 * k, [20, 21, 27, 244]);
            stroke_round_rect(
                pix,
                cx + 0.5 * k,
                cy + 0.5 * k,
                cw - k,
                ch - k,
                6.5 * k,
                k,
                [255, 255, 255, 46],
            );
            blend_mask(
                pix,
                &mask,
                (cx + pad_x) as i32,
                (cy + pad_y) as i32,
                theme::TEXT_PRIMARY,
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Guides + magnifier / colour picker (hold Alt while capturing)
// ---------------------------------------------------------------------------

/// Colour readout formats cycled with Shift while the magnifier is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorFormat {
    Rgb,
    Hex,
    Hsl,
    Hsv,
}

impl ColorFormat {
    pub fn next(self) -> Self {
        match self {
            ColorFormat::Rgb => ColorFormat::Hex,
            ColorFormat::Hex => ColorFormat::Hsl,
            ColorFormat::Hsl => ColorFormat::Hsv,
            ColorFormat::Hsv => ColorFormat::Rgb,
        }
    }

    /// Human-readable value, e.g. `#2F7BFF`, `rgb(47, 123, 255)`.
    pub fn format(self, rgb: [u8; 3]) -> String {
        match self {
            ColorFormat::Hex => format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2]),
            ColorFormat::Rgb => format!("rgb({}, {}, {})", rgb[0], rgb[1], rgb[2]),
            ColorFormat::Hsl => {
                let (h, s, l) = rgb_to_hsl(rgb);
                format!("hsl({h}, {s}%, {l}%)")
            }
            ColorFormat::Hsv => {
                let (h, s, v) = rgb_to_hsv(rgb);
                format!("hsv({h}, {s}%, {v}%)")
            }
        }
    }
}

fn rgb_to_hsl(rgb: [u8; 3]) -> (i32, i32, i32) {
    let (r, g, b) = (rgb[0] as f32 / 255.0, rgb[1] as f32 / 255.0, rgb[2] as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let d = max - min;
    if d <= f32::EPSILON {
        return (0, 0, (l * 100.0).round() as i32);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if max == r {
        60.0 * (((g - b) / d) % 6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    let h = if h < 0.0 { h + 360.0 } else { h };
    (h.round() as i32 % 360, (s * 100.0).round() as i32, (l * 100.0).round() as i32)
}

fn rgb_to_hsv(rgb: [u8; 3]) -> (i32, i32, i32) {
    let (r, g, b) = (rgb[0] as f32 / 255.0, rgb[1] as f32 / 255.0, rgb[2] as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let s = if max <= f32::EPSILON { 0.0 } else { d / max };
    let h = if d <= f32::EPSILON {
        0.0
    } else if max == r {
        60.0 * (((g - b) / d) % 6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    let h = if h < 0.0 { h + 360.0 } else { h };
    (h.round() as i32 % 360, (s * 100.0).round() as i32, (max * 100.0).round() as i32)
}

/// Whether guides + magnifier are visible for the configured `mode`
/// ("alt" / "always" / "off") given the current Alt key state.
pub fn guides_active(mode: &str, alt_down: bool) -> bool {
    match mode.trim().to_ascii_lowercase().as_str() {
        "always" => true,
        "off" | "none" | "never" => false,
        _ => alt_down,
    }
}

/// Alignment guides drawn over the frozen frame: cursor crosshair, selection
/// centre lines, edge extension lines and an optional rule-of-thirds grid.
/// All coordinates are physical pixels; `k` scales line thickness.
pub fn draw_guides(pix: &mut Pixmap, cursor: (i32, i32), sel: Option<IRect>, thirds: bool, k: f32) {
    let sw = pix.width() as f32;
    let sh = pix.height() as f32;
    if sw <= 0.0 || sh <= 0.0 {
        return;
    }
    let t = k.round().max(1.0);
    let cx = cursor.0.clamp(0, sw as i32 - 1) as f32;
    let cy = cursor.1.clamp(0, sh as i32 - 1) as f32;
    // Snap lines to physical pixels so 1px guides stay crisp (no half-pixel AA).
    let vline = |pix: &mut Pixmap, x: f32, y0: f32, len: f32, rgba: [u8; 4]| {
        fill_rect(pix, (x - t / 2.0).round(), y0, t, len, rgba);
    };
    let hline = |pix: &mut Pixmap, y: f32, x0: f32, len: f32, rgba: [u8; 4]| {
        fill_rect(pix, x0, (y - t / 2.0).round(), len, t, rgba);
    };

    // Cursor crosshair.
    let cursor_col = theme::with_alpha(theme::ACCENT, 0.46);
    vline(pix, cx, 0.0, sh, cursor_col);
    hline(pix, cy, 0.0, sw, cursor_col);

    if let Some(s) = sel {
        let sx = s.x as f32;
        let sy = s.y as f32;
        let sr = s.right() as f32;
        let sb = s.bottom() as f32;
        // Selection edges extended to the screen borders.
        let ext = theme::with_alpha(theme::ACCENT, 0.30);
        hline(pix, sy, 0.0, sw, ext);
        hline(pix, sb, 0.0, sw, ext);
        vline(pix, sx, 0.0, sh, ext);
        vline(pix, sr, 0.0, sh, ext);
        // Centre lines inside the selection.
        let centre = theme::with_alpha(theme::WARNING, 0.60);
        vline(pix, sx + s.w as f32 / 2.0, sy, s.h as f32, centre);
        hline(pix, sy + s.h as f32 / 2.0, sx, s.w as f32, centre);
        // Optional rule-of-thirds grid.
        if thirds {
            let col = [255, 255, 255, 86];
            for i in 1..=2 {
                vline(pix, sx + s.w as f32 * i as f32 / 3.0, sy, s.h as f32, col);
                hline(pix, sy + s.h as f32 * i as f32 / 3.0, sx, s.w as f32, col);
            }
        }
    }
}

/// Screen magnifier + colour readout beside the cursor, sampled from the
/// frozen desktop (`base`). `zoom` = screen pixels per sampled pixel (4-20).
/// The panel is placed to the right/below the cursor and flips near edges.
pub fn draw_magnifier(
    pix: &mut Pixmap,
    base: &Pixmap,
    cursor: (i32, i32),
    origin: (i32, i32),
    zoom: u32,
    fmt: ColorFormat,
    k: f32,
) {
    const SAMPLE: i32 = 13;
    let zoom = zoom.clamp(4, 20) as f32;
    let cell = zoom * k;
    let grid = cell * SAMPLE as f32;
    let pad = 8.0 * k;
    let sw = pix.width() as f32;
    let sh = pix.height() as f32;
    let bw = base.width() as i32;
    let bh = base.height() as i32;
    if bw <= 0 || bh <= 0 {
        return;
    }
    let sx = cursor.0.clamp(0, bw - 1);
    let sy = cursor.1.clamp(0, bh - 1);
    let bd = base.data();
    let read = |x: i32, y: i32| -> [u8; 3] {
        if x < 0 || y < 0 || x >= bw || y >= bh {
            return [26, 27, 31];
        }
        let i = ((y * bw + x) * 4) as usize;
        [bd[i], bd[i + 1], bd[i + 2]]
    };
    let color = read(sx, sy);
    let color_text = fmt.format(color);
    let coord_text = format!("X {}  Y {}", origin.0 + cursor.0, origin.1 + cursor.1);
    let hint_text = "C 复制色值 · Shift 切换格式 · Alt+C 复制坐标";

    let m_color = text::rasterize(&color_text, 13.0 * k, 600);
    let m_coord = text::rasterize(&coord_text, 11.0 * k, 400);
    let m_hint = text::rasterize(hint_text, 10.5 * k, 400);

    let chip = 15.0 * k;
    let gap = 6.0 * k;
    let row1_h = m_color
        .as_ref()
        .map(|m| m.height as f32)
        .unwrap_or(16.0 * k)
        .max(chip);
    let row2_h = m_coord.as_ref().map(|m| m.height as f32).unwrap_or(14.0 * k);
    let row3_h = m_hint.as_ref().map(|m| m.height as f32).unwrap_or(13.0 * k);
    let info_w = [
        chip + gap + m_color.as_ref().map(|m| m.width as f32).unwrap_or(60.0 * k),
        m_coord.as_ref().map(|m| m.width as f32).unwrap_or(0.0),
        m_hint.as_ref().map(|m| m.width as f32).unwrap_or(0.0),
    ]
    .into_iter()
    .fold(0.0_f32, f32::max);

    let content_w = grid.max(info_w);
    let w = content_w + pad * 2.0;
    let h = pad + grid + 9.0 * k + row1_h + 5.0 * k + row2_h + 5.0 * k + row3_h + pad;

    // Place beside the cursor, flipping left/up when the panel would overflow.
    let off = 18.0 * k;
    let mut x = cursor.0 as f32 + off;
    let mut y = cursor.1 as f32 + off;
    if x + w > sw - 6.0 * k {
        x = cursor.0 as f32 - off - w;
    }
    if y + h > sh - 6.0 * k {
        y = cursor.1 as f32 - off - h;
    }
    x = x.clamp(6.0 * k, (sw - w - 6.0 * k).max(6.0 * k));
    y = y.clamp(6.0 * k, (sh - h - 6.0 * k).max(6.0 * k));

    draw_panel(pix, x, y, w, h, theme::RADIUS_PANEL * k, 1.0);

    let gx = x + (w - grid) / 2.0;
    let gy = y + pad;
    // Sampled pixels.
    for row in 0..SAMPLE {
        for col in 0..SAMPLE {
            let c = read(sx + col - SAMPLE / 2, sy + row - SAMPLE / 2);
            fill_rect(
                pix,
                gx + col as f32 * cell,
                gy + row as f32 * cell,
                cell + 0.3,
                cell + 0.3,
                [c[0], c[1], c[2], 255],
            );
        }
    }
    // Pixel grid lines (skipped when cells are tiny).
    if cell >= 5.0 * k {
        let line = [255, 255, 255, 26];
        let lt = k.max(1.0);
        for i in 0..=SAMPLE {
            let px = gx + i as f32 * cell - lt / 2.0;
            fill_rect(pix, px, gy, lt, grid, line);
            let py = gy + i as f32 * cell - lt / 2.0;
            fill_rect(pix, gx, py, grid, lt, line);
        }
    }
    // Centre pixel marker.
    let ccx = gx + (SAMPLE / 2) as f32 * cell;
    let ccy = gy + (SAMPLE / 2) as f32 * cell;
    stroke_round_rect(
        pix,
        ccx - 1.0 * k,
        ccy - 1.0 * k,
        cell + 2.0 * k,
        cell + 2.0 * k,
        2.0 * k,
        2.6 * k,
        [0, 0, 0, 160],
    );
    stroke_round_rect(
        pix,
        ccx - 0.5 * k,
        ccy - 0.5 * k,
        cell + k,
        cell + k,
        1.6 * k,
        1.6 * k,
        theme::ACCENT_BRIGHT,
    );
    stroke_round_rect(
        pix,
        gx - 0.5 * k,
        gy - 0.5 * k,
        grid + k,
        grid + k,
        3.0 * k,
        k.max(1.0),
        theme::EDGE_BORDER,
    );

    // Info block, aligned with the grid block.
    let ix = x + (w - content_w) / 2.0;
    let mut iy = gy + grid + 9.0 * k;
    // Colour chip + value.
    let chip_y = iy + (row1_h - chip) / 2.0;
    fill_round_rect(pix, ix, chip_y, chip, chip, 3.5 * k, [0, 0, 0, 120]);
    fill_round_rect(
        pix,
        ix + k,
        chip_y + k,
        chip - 2.0 * k,
        chip - 2.0 * k,
        2.8 * k,
        [color[0], color[1], color[2], 255],
    );
    stroke_round_rect(
        pix,
        ix + k * 0.75,
        chip_y + k * 0.75,
        chip - 1.5 * k,
        chip - 1.5 * k,
        3.0 * k,
        1.0 * k,
        [255, 255, 255, 70],
    );
    if let Some(m) = &m_color {
        blend_mask(
            pix,
            m,
            (ix + chip + gap).round() as i32,
            (iy + (row1_h - m.height as f32) / 2.0).round() as i32,
            theme::TEXT_PRIMARY,
        );
    }
    iy += row1_h + 5.0 * k;
    if let Some(m) = &m_coord {
        blend_mask(pix, m, ix.round() as i32, iy.round() as i32, theme::TEXT_SECONDARY);
    }
    iy += row2_h + 5.0 * k;
    if let Some(m) = &m_hint {
        blend_mask(pix, m, ix.round() as i32, iy.round() as i32, theme::TEXT_MUTED);
    }
}

// ---------------------------------------------------------------------------
// Toolbar
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BtnAction {
    Tool(Tool),
    Undo,
    Redo,
    Scroll,
    Ocr,
    Record,
    RecordGif,
    Pin,
    Cancel,
    Finish,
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
    /// X centres of the full-height 1px dividers between button groups.
    pub separators: Vec<f32>,
}

const TB_BTN: i32 = 36;
/// Spacing between button groups; a full-height 1px divider sits in the middle.
const TB_GAP: i32 = 14;
const TB_H: i32 = 48;
const TB_PAD: i32 = 8;

/// Persistent style bar under the toolbar: stroke widths + palette.
pub const STYLE_H: i32 = 40;
const STYLE_PAD: i32 = 10;
const STYLE_W_SLOT: i32 = 28;
const STYLE_C_SLOT: i32 = 30;
const STYLE_SWATCH: f32 = 20.0;
const STYLE_DIV_GAP: i32 = 8;

/// Hit target inside the style bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StyleHit {
    Width(usize),
    Color(usize),
}

#[derive(Clone, Debug)]
pub struct StyleBar {
    pub bar: IRect,
    pub widths: Vec<IRect>,
    pub colors: Vec<IRect>,
    pub divider_x: f32,
}

pub fn layout_toolbar(sel: &IRect, screen_w: i32, screen_h: i32) -> Toolbar {
    let n_tools = Tool::ALL.len() as i32;
    let n_util = 4; // scroll, ocr, record, gif
    let n_actions = 5; // undo, redo, pin, cancel, finish
    let content_w = n_tools * TB_BTN + TB_GAP + n_util * TB_BTN + TB_GAP + n_actions * TB_BTN;
    let pill_w = content_w + TB_PAD * 2;

    // Prefer below the selection; flip above when there is no room.
    let mut py = sel.bottom() + 12;
    if py + TB_H > screen_h - 6 {
        py = sel.y - 12 - TB_H;
    }
    if py < 6 {
        py = 6;
    }
    // Right-aligned with the selection: the toolbar's right edge tracks the
    // selection's right edge, clamped to the screen when the selection is
    // narrower than the toolbar or hugs the right side of the screen.
    let mut px = sel.x + sel.w - pill_w;
    if px + pill_w > screen_w - 6 {
        px = screen_w - 6 - pill_w;
    }
    if px < 6 {
        px = 6;
    }
    let pill = IRect::new(px, py, pill_w, TB_H);

    let mut buttons = Vec::new();
    let mut separators = Vec::new();
    let mut x = pill.x + TB_PAD;
    let y = pill.y + (TB_H - TB_BTN) / 2;

    let push = |buttons: &mut Vec<Btn>, w: i32, action: BtnAction, x: &mut i32| {
        buttons.push(Btn {
            rect: IRect::new(*x, y, w, TB_BTN),
            action,
        });
        *x += w;
    };
    let group_gap = |x: &mut i32, seps: &mut Vec<f32>| {
        seps.push(*x as f32 + TB_GAP as f32 / 2.0);
        *x += TB_GAP;
    };

    // Group 1: drawing tools.
    for t in Tool::ALL {
        push(&mut buttons, TB_BTN, BtnAction::Tool(t), &mut x);
    }
    group_gap(&mut x, &mut separators);
    // Group 2: capture utilities.
    push(&mut buttons, TB_BTN, BtnAction::Scroll, &mut x);
    push(&mut buttons, TB_BTN, BtnAction::Ocr, &mut x);
    push(&mut buttons, TB_BTN, BtnAction::Record, &mut x);
    push(&mut buttons, TB_BTN, BtnAction::RecordGif, &mut x);
    group_gap(&mut x, &mut separators);
    // Group 3: history + output actions.
    push(&mut buttons, TB_BTN, BtnAction::Undo, &mut x);
    push(&mut buttons, TB_BTN, BtnAction::Redo, &mut x);
    push(&mut buttons, TB_BTN, BtnAction::Pin, &mut x);
    push(&mut buttons, TB_BTN, BtnAction::Cancel, &mut x);
    push(&mut buttons, TB_BTN, BtnAction::Finish, &mut x);

    Toolbar {
        pill,
        buttons,
        separators,
    }
}

pub fn hit_toolbar(tb: &Toolbar, px: i32, py: i32) -> Option<usize> {
    tb.buttons.iter().position(|b| b.rect.contains(px, py))
}

/// Which sections of the persistent style bar a tool actually uses. Tools
/// that use neither (Select / Mosaic / Eraser) hide the bar completely.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StyleSpec {
    pub widths: bool,
    pub colors: bool,
}

impl StyleSpec {
    pub const NONE: StyleSpec = StyleSpec {
        widths: false,
        colors: false,
    };

    pub fn any(self) -> bool {
        self.widths || self.colors
    }
}

/// Style-bar sections for `tool`: stroke-width dots and colour swatches.
/// Mosaic picks its block size in the property bar and needs neither; text
/// and number only pick a colour (their size lives in the property bar).
pub fn style_spec(tool: Tool) -> StyleSpec {
    match tool {
        Tool::Rect | Tool::Ellipse | Tool::Line | Tool::Arrow | Tool::Pen | Tool::Highlight => {
            StyleSpec {
                widths: true,
                colors: true,
            }
        }
        Tool::Text | Tool::Number => StyleSpec {
            widths: false,
            colors: true,
        },
        Tool::Select | Tool::Mosaic | Tool::Eraser => StyleSpec::NONE,
    }
}

/// Style bar sits right under the toolbar (left-aligned with it), flipping
/// above the toolbar when the bottom of the screen is too tight. Returns
/// `None` when the tool needs neither widths nor colours.
pub fn layout_style_bar(
    tb: &Toolbar,
    screen_w: i32,
    screen_h: i32,
    spec: StyleSpec,
) -> Option<StyleBar> {
    if !spec.any() {
        return None;
    }
    let widths_n = if spec.widths { STROKE_WIDTHS.len() as i32 } else { 0 };
    let colors_n = if spec.colors { crate::model::PALETTE.len() as i32 } else { 0 };
    let mut w = STYLE_PAD * 2 + widths_n * STYLE_W_SLOT + colors_n * STYLE_C_SLOT;
    if spec.widths && spec.colors {
        w += STYLE_DIV_GAP * 2 + 1;
    }
    let mut y = tb.pill.bottom() + 8;
    if y + STYLE_H > screen_h - 6 {
        y = tb.pill.y - 8 - STYLE_H;
    }
    if y < 6 {
        y = 6;
    }
    let mut x = tb.pill.x;
    if x + w > screen_w - 6 {
        x = screen_w - 6 - w;
    }
    if x < 6 {
        x = 6;
    }
    let bar = IRect::new(x, y, w, STYLE_H);
    let sy = y + (STYLE_H - 32) / 2;
    let mut widths = Vec::new();
    let mut colors = Vec::new();
    let mut cx = x + STYLE_PAD;
    for _ in 0..widths_n {
        widths.push(IRect::new(cx, sy, STYLE_W_SLOT, 32));
        cx += STYLE_W_SLOT;
    }
    let mut divider_x = 0.0;
    if spec.widths && spec.colors {
        divider_x = cx as f32 + STYLE_DIV_GAP as f32 + 0.5;
        cx += STYLE_DIV_GAP * 2 + 1;
    }
    for _ in 0..colors_n {
        colors.push(IRect::new(cx, sy, STYLE_C_SLOT, 32));
        cx += STYLE_C_SLOT;
    }
    Some(StyleBar {
        bar,
        widths,
        colors,
        divider_x,
    })
}

pub fn hit_style_bar(sb: &StyleBar, px: i32, py: i32) -> Option<StyleHit> {
    if !sb.bar.contains(px, py) {
        return None;
    }
    if let Some(i) = sb.widths.iter().position(|r| r.contains(px, py)) {
        return Some(StyleHit::Width(i));
    }
    if let Some(i) = sb.colors.iter().position(|r| r.contains(px, py)) {
        return Some(StyleHit::Color(i));
    }
    None
}

// ---------------------------------------------------------------------------
// Contextual property bar: second-level options for the active drawing tool
// ---------------------------------------------------------------------------

/// Menu specification for one tool's property bar.
pub struct PropSpec {
    pub title: &'static str,
    /// Groups of `(label, value)` chips, separated by thin dividers.
    pub groups: Vec<Vec<(&'static str, u8)>>,
}

/// Secondary option groups for `tool` (`None` for Select / Eraser).
pub fn prop_spec(tool: Tool) -> Option<PropSpec> {
    let spec = |title, groups| Some(PropSpec { title, groups });
    match tool {
        Tool::Rect => spec(
            "矩形",
            vec![
                vec![("描边", 0), ("半透明", 1), ("实心", 2)],
                vec![("直角", 0), ("圆角", 1)],
                vec![("实线", 0), ("虚线", 1)],
            ],
        ),
        Tool::Ellipse => spec(
            "椭圆",
            vec![
                vec![("描边", 0), ("半透明", 1), ("实心", 2)],
                vec![("实线", 0), ("虚线", 1)],
            ],
        ),
        Tool::Line => spec("直线", vec![vec![("实线", 0), ("虚线", 1)]]),
        Tool::Arrow => spec(
            "箭头",
            vec![
                vec![("常规", 0), ("大箭头", 1), ("双头", 2)],
                vec![("实线", 0), ("虚线", 1)],
            ],
        ),
        Tool::Pen => spec(
            "画笔",
            vec![
                vec![("圆头", 0), ("方头", 1)],
                vec![("实线", 0), ("虚线", 1)],
            ],
        ),
        Tool::Highlight => spec("荧光笔", vec![vec![("淡", 0), ("中", 1), ("浓", 2)]]),
        Tool::Mosaic => spec("马赛克", vec![vec![("细", 0), ("中", 1), ("粗", 2)]]),
        Tool::Number => spec("序号尺寸", vec![vec![("小", 0), ("中", 1), ("大", 2)]]),
        Tool::Text => spec(
            "文字",
            vec![
                vec![("小号", 0), ("中号", 1), ("大号", 2)],
                vec![("常规", 0), ("加粗", 1)],
            ],
        ),
        _ => None,
    }
}

/// Currently selected value for `group` of `tool`.
pub fn prop_value(tool: Tool, style: &ShapeStyle, group: usize) -> u8 {
    match tool {
        Tool::Rect => [style.fill, style.round as u8, style.dashed as u8][group.min(2)],
        Tool::Ellipse => [style.fill, style.dashed as u8][group.min(1)],
        Tool::Line => style.dashed as u8,
        Tool::Arrow => [style.arrow_head, style.dashed as u8][group.min(1)],
        Tool::Pen => [style.cap, style.dashed as u8][group.min(1)],
        Tool::Highlight => style.opacity,
        Tool::Mosaic => style.strength,
        Tool::Number => style.number_size,
        Tool::Text => [style.text_size, style.bold as u8][group.min(1)],
        _ => 0,
    }
}

#[derive(Clone, Debug)]
pub struct PropBtn {
    pub rect: IRect,
    pub group: u8,
    pub value: u8,
    pub label: &'static str,
    pub selected: bool,
}

#[derive(Clone, Debug)]
pub struct PropBar {
    pub bar: IRect,
    pub caret_x: f32,
    pub tip_down: bool,
    pub tip_y: f32,
    pub title: &'static str,
    pub title_x: i32,
    pub separators: Vec<f32>,
    pub buttons: Vec<PropBtn>,
}

pub const PROP_H: i32 = 44;
const PROP_CHIP_H: i32 = 30;
const PROP_CHIP_GAP: i32 = 4;
const PROP_CHIP_PAD: i32 = 9;
const PROP_DIV_GAP: i32 = 9;

/// Lay out the property bubble above the toolbar (below it when there is no
/// room), with a small caret pointing at the active tool button.
pub fn layout_prop_bar(
    tb: &Toolbar,
    tool: Tool,
    style: &ShapeStyle,
    screen_w: i32,
    screen_h: i32,
    anchor_x: i32,
) -> Option<PropBar> {
    let spec = prop_spec(tool)?;
    let pad = 12_i32;
    let title_w = text::rasterize_cached_weight(spec.title, 12.0, 600)
        .map(|m| m.width)
        .unwrap_or(24);
    let mut total = pad * 2 + title_w;
    for group in &spec.groups {
        total += PROP_DIV_GAP * 2 + 1;
        for (i, (label, _)) in group.iter().enumerate() {
            if i > 0 {
                total += PROP_CHIP_GAP;
            }
            let tw = text::rasterize_cached_weight(label, 12.0, 400)
                .map(|m| m.width)
                .unwrap_or(24);
            total += tw + PROP_CHIP_PAD * 2;
        }
    }
    let w = total.max(120);
    let above_y = tb.pill.y - 6 - PROP_H;
    let (y, tip_down, tip_y) = if above_y >= 6 {
        (above_y, true, (above_y + PROP_H) as f32 + 5.0)
    } else {
        // Skip past the persistent style bar when this tool shows one.
        let style_drop = if style_spec(tool).any() { 8 + STYLE_H } else { 0 };
        let below = (tb.pill.bottom() + style_drop + 6).min((screen_h - 6 - PROP_H).max(6));
        (below, false, below as f32 - 5.0)
    };
    let mut x = anchor_x - w / 2;
    if screen_w >= w + 12 {
        x = x.clamp(6, screen_w - 6 - w);
    } else {
        x = 6;
    }
    let bar = IRect::new(x, y, w, PROP_H);
    let caret_x = (anchor_x - x).clamp(22, (w - 22).max(22)) as f32;

    let cy = y + (PROP_H - PROP_CHIP_H) / 2;
    let mut cx = x + pad + title_w;
    let mut separators = Vec::new();
    let mut buttons = Vec::new();
    for (gi, group) in spec.groups.iter().enumerate() {
        cx += PROP_DIV_GAP;
        separators.push(cx as f32 + 0.5);
        cx += 1 + PROP_DIV_GAP;
        let current = prop_value(tool, style, gi);
        for (ci, (label, value)) in group.iter().enumerate() {
            if ci > 0 {
                cx += PROP_CHIP_GAP;
            }
            let tw = text::rasterize_cached_weight(label, 12.0, 400)
                .map(|m| m.width)
                .unwrap_or(24);
            let cw = tw + PROP_CHIP_PAD * 2;
            buttons.push(PropBtn {
                rect: IRect::new(cx, cy, cw, PROP_CHIP_H),
                group: gi as u8,
                value: *value,
                label,
                selected: *value == current,
            });
            cx += cw;
        }
    }
    Some(PropBar {
        bar,
        caret_x,
        tip_down,
        tip_y,
        title: spec.title,
        title_x: x + pad,
        separators,
        buttons,
    })
}

pub fn hit_prop_bar(pb: &PropBar, px: i32, py: i32) -> Option<usize> {
    if !pb.bar.contains(px, py) {
        return None;
    }
    pb.buttons.iter().position(|b| b.rect.contains(px, py))
}

/// Draw the flat property bubble with its caret, title, dividers and chips.
pub fn draw_prop_bar(
    pix: &mut Pixmap,
    pb: &PropBar,
    hover: &[f32],
    pressed: Option<usize>,
    appear: f32,
    lift: f32,
) {
    let a = appear.clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let dy = lift;
    let (x, y, w, h) = (
        pb.bar.x as f32,
        pb.bar.y as f32 + dy,
        pb.bar.w as f32,
        pb.bar.h as f32,
    );
    let fill = theme::with_alpha(theme::SURFACE, a);
    let border = theme::with_alpha(theme::EDGE_BORDER, a);
    fill_round_rect(pix, x, y, w, h, 10.0, fill);
    stroke_round_rect(pix, x + 0.5, y + 0.5, w - 1.0, h - 1.0, 9.5, 1.0, border);

    // Caret: filled tab over the border, then two hairline sides.
    let cx = x + pb.caret_x;
    let half = 6.0_f32;
    let tip_y = pb.tip_y + dy;
    if pb.tip_down {
        let base = y + h - 0.5;
        fill_poly(pix, &[(cx - half, base), (cx + half, base), (cx, tip_y)], fill);
        stroke_poly(pix, &[(cx - half, base), (cx, tip_y)], false, 1.0, border);
        stroke_poly(pix, &[(cx + half, base), (cx, tip_y)], false, 1.0, border);
    } else {
        let base = y + 0.5;
        fill_poly(pix, &[(cx - half, base), (cx + half, base), (cx, tip_y)], fill);
        stroke_poly(pix, &[(cx - half, base), (cx, tip_y)], false, 1.0, border);
        stroke_poly(pix, &[(cx + half, base), (cx, tip_y)], false, 1.0, border);
    }

    // Title
    draw_text_clipped(
        pix,
        pb.title,
        12.0,
        600,
        pb.title_x,
        (y + h / 2.0).round() as i32,
        64,
        theme::with_alpha(theme::TEXT_MUTED, a),
    );
    for sx in &pb.separators {
        fill_round_rect(
            pix,
            *sx - 0.5,
            y + (h - 18.0) / 2.0,
            1.0,
            18.0,
            0.5,
            theme::with_alpha(theme::DIVIDER, a),
        );
    }

    for (i, btn) in pb.buttons.iter().enumerate() {
        let r = &btn.rect;
        let rx = r.x as f32;
        let ry = r.y as f32 + dy;
        let hot = hover.get(i).copied().unwrap_or(0.0).clamp(0.0, 1.0);
        let down = pressed == Some(i);
        if btn.selected {
            fill_round_rect(
                pix,
                rx,
                ry,
                r.w as f32,
                r.h as f32,
                8.0,
                theme::with_alpha(theme::ACCENT_SOFT, a),
            );
            stroke_round_rect(
                pix,
                rx + 0.5,
                ry + 0.5,
                r.w as f32 - 1.0,
                r.h as f32 - 1.0,
                7.5,
                1.0,
                theme::with_alpha(theme::ACCENT_RING, a),
            );
        } else if hot > 0.01 || down {
            let alpha = ((22.0 * hot + if down { 18.0 } else { 0.0 }) * a)
                .round()
                .min(56.0) as u8;
            fill_round_rect(pix, rx, ry, r.w as f32, r.h as f32, 8.0, [255, 255, 255, alpha]);
        }
        let color = if btn.selected {
            theme::ACCENT_BRIGHT
        } else if hot > 0.45 {
            theme::TEXT_PRIMARY
        } else {
            theme::TEXT_SECONDARY
        };
        let weight = if btn.selected { 600 } else { 400 };
        draw_ui_text_centered(
            pix,
            btn.label,
            12.0,
            weight,
            r.x as f32 + r.w as f32 / 2.0,
            ry + r.h as f32 / 2.0,
            theme::with_alpha(color, a),
        );
    }
}

/// Per-frame animation inputs for the toolbar, produced by the overlay's
/// motion state. Keeping them in one value keeps `draw_toolbar` stateless.
#[derive(Clone, Copy, Debug)]
pub struct ToolbarFx<'a> {
    /// Per-button hover intensity in 0..=1, already eased.
    pub hover: &'a [f32],
    pub pressed: Option<usize>,
    /// Sliding accent pill behind the active tool: `(x, width)`.
    pub selected_pill: Option<(f32, f32)>,
    /// 0..=1 enter opacity.
    pub appear: f32,
    /// Settling offset in px (positive while still sliding into place).
    pub lift: f32,
}

/// Draw the persistent style bar: stroke-width dots | divider | colour tiles.
#[allow(clippy::too_many_arguments)]
pub fn draw_style_bar(
    pix: &mut Pixmap,
    sb: &StyleBar,
    stroke_width: f32,
    color_idx: usize,
    hover_amt: &[f32],
    appear: f32,
    lift: f32,
) {
    let a = appear.clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let dy = lift;
    let p = &sb.bar;
    draw_panel(
        pix,
        p.x as f32,
        p.y as f32 + dy,
        p.w as f32,
        p.h as f32,
        theme::RADIUS_PANEL,
        a,
    );
    if !sb.widths.is_empty() && !sb.colors.is_empty() {
        fill_round_rect(
            pix,
            sb.divider_x - 0.5,
            p.y as f32 + (p.h as f32 - 18.0) / 2.0 + dy,
            1.0,
            18.0,
            0.5,
            theme::with_alpha(theme::DIVIDER, a),
        );
    }
    let hot_at = |i: usize| hover_amt.get(i).copied().unwrap_or(0.0).clamp(0.0, 1.0);

    // Stroke width dots: growing size, selected one tinted with the accent.
    for (i, r) in sb.widths.iter().enumerate() {
        let cx = r.x as f32 + r.w as f32 / 2.0;
        let cy = r.y as f32 + r.h as f32 / 2.0 + dy;
        let w = STROKE_WIDTHS[i.min(STROKE_WIDTHS.len() - 1)];
        let selected = (w - stroke_width).abs() < 0.25;
        let hot = hot_at(i);
        if hot > 0.01 && !selected {
            fill_round_rect(
                pix,
                r.x as f32 + 2.0,
                r.y as f32 + 1.0 + dy,
                r.w as f32 - 4.0,
                r.h as f32 - 2.0,
                8.0,
                [255, 255, 255, (22.0 * hot * a).round() as u8],
            );
        }
        let radius = (1.8 + w * 0.62).clamp(2.8, 6.8);
        if selected {
            fill_circle(
                pix,
                cx,
                cy,
                radius + 3.6,
                theme::with_alpha(theme::ACCENT, 0.22 * a),
            );
        }
        let base = if selected {
            theme::mix(theme::ACCENT, theme::ACCENT_BRIGHT, hot)
        } else {
            theme::mix([136, 140, 152, 255], [255, 255, 255, 255], hot)
        };
        fill_circle(pix, cx, cy, radius, theme::with_alpha(base, a));
    }

    // Colour swatches: rounded squares; the current colour sits in a tile.
    // Hover slots are indexed globally (width dots first), so the base stays
    // at the full width-slot count even when the dots are hidden.
    let base_idx = STROKE_WIDTHS.len();
    for (i, r) in sb.colors.iter().enumerate() {
        let cx = r.x as f32 + r.w as f32 / 2.0;
        let cy = r.y as f32 + r.h as f32 / 2.0 + dy;
        let selected = i == color_idx;
        let hot = hot_at(base_idx + i);
        let c = crate::model::PALETTE[i.min(crate::model::PALETTE.len() - 1)];
        if selected {
            fill_round_rect(
                pix,
                cx - 13.0,
                cy - 13.0,
                26.0,
                26.0,
                6.0,
                theme::with_alpha([255, 255, 255, 28], a),
            );
            stroke_round_rect(
                pix,
                cx - 12.5,
                cy - 12.5,
                25.0,
                25.0,
                5.5,
                1.0,
                theme::with_alpha([255, 255, 255, 44], a),
            );
        } else if hot > 0.01 {
            fill_round_rect(
                pix,
                cx - 12.0,
                cy - 12.0,
                24.0,
                24.0,
                6.0,
                [255, 255, 255, (24.0 * hot * a).round() as u8],
            );
        }
        let half = STYLE_SWATCH / 2.0 + 0.6 * hot;
        fill_round_rect(
            pix,
            cx - half,
            cy - half,
            half * 2.0,
            half * 2.0,
            4.4,
            [0, 0, 0, (72.0 * a) as u8],
        );
        let inner = half - 1.0;
        fill_round_rect(
            pix,
            cx - inner,
            cy - inner,
            inner * 2.0,
            inner * 2.0,
            3.6,
            theme::with_alpha(c, a),
        );
    }
}

pub fn draw_toolbar(
    pix: &mut Pixmap,
    tb: &Toolbar,
    active_tool: Tool,
    can_undo: bool,
    can_redo: bool,
    fx: &ToolbarFx,
) {
    let a = fx.appear.clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let dy = fx.lift;
    let p = &tb.pill;
    draw_panel(
        pix,
        p.x as f32,
        p.y as f32 + dy,
        p.w as f32,
        p.h as f32,
        theme::RADIUS_PILL,
        a,
    );

    // Full-height group dividers.
    for sx in &tb.separators {
        fill_round_rect(
            pix,
            *sx - 0.5,
            p.y as f32 + 0.5 + dy,
            1.0,
            p.h as f32 - 1.0,
            0.5,
            theme::with_alpha(theme::DIVIDER, a),
        );
    }

    // Sliding accent pill behind the active drawing tool.
    if let Some((x, w)) = fx.selected_pill {
        fill_round_rect(
            pix,
            x + 1.0,
            p.y as f32 + 7.0 + dy,
            w - 2.0,
            TB_BTN as f32 - 2.0,
            8.0,
            theme::with_alpha(theme::ACCENT_SOFT, a),
        );
        stroke_round_rect(
            pix,
            x + 1.5,
            p.y as f32 + 7.5 + dy,
            w - 3.0,
            TB_BTN as f32 - 3.0,
            7.5,
            1.0,
            theme::with_alpha(theme::ACCENT_RING, a),
        );
    }

    for (i, btn) in tb.buttons.iter().enumerate() {
        let r = &btn.rect;
        let cx = r.x as f32 + r.w as f32 / 2.0;
        let cy = r.y as f32 + r.h as f32 / 2.0 + dy;
        let disabled = match btn.action {
            BtnAction::Undo => !can_undo,
            BtnAction::Redo => !can_redo,
            _ => false,
        };
        let is_tool = matches!(btn.action, BtnAction::Tool(_));
        let selected = match btn.action {
            BtnAction::Tool(t) => t == active_tool,
            _ => false,
        };
        let hot = if disabled {
            0.0
        } else {
            fx.hover.get(i).copied().unwrap_or(0.0).clamp(0.0, 1.0)
        };
        let pressed = fx.pressed == Some(i) && !disabled;
        if hot > 0.01 || pressed {
            let alpha = ((26.0 * hot + if pressed { 20.0 } else { 0.0 }) * a).round().min(72.0) as u8;
            fill_round_rect(
                pix,
                r.x as f32 + 2.0,
                r.y as f32 + 2.0 + dy,
                r.w as f32 - 4.0,
                r.h as f32 - 4.0,
                8.0,
                [255, 255, 255, alpha],
            );
        }
        let fg_base = match btn.action {
            BtnAction::Finish if pressed => theme::SUCCESS_BRIGHT,
            BtnAction::Finish => theme::mix(theme::SUCCESS, theme::SUCCESS_BRIGHT, hot),
            BtnAction::Cancel if pressed => theme::DANGER_BRIGHT,
            BtnAction::Cancel => theme::mix(theme::DANGER, theme::DANGER_BRIGHT, hot),
            _ if selected && is_tool => theme::mix(theme::ACCENT, theme::ACCENT_BRIGHT, 0.35 + 0.65 * hot),
            _ => theme::mix(theme::TEXT_SECONDARY, [255, 255, 255, 255], hot),
        };
        let mut fg = fg_base;
        if disabled {
            fg = theme::with_alpha(fg, 0.34);
        }
        fg = theme::with_alpha(fg, a);
        let press_hot = if pressed { (hot + 0.35).min(1.0) } else { hot };
        draw_icon(pix, btn.action, cx, cy, fg, press_hot);
    }
}

fn draw_icon(pix: &mut Pixmap, action: BtnAction, cx: f32, cy: f32, fg: [u8; 4], hot: f32) {
    let fa = fg[3] as f32 / 255.0;
    match action {
        BtnAction::Tool(Tool::Select) => {
            let pts = [
                (cx - 5.4, cy - 7.4),
                (cx - 5.4, cy + 6.4),
                (cx - 1.8, cy + 2.9),
                (cx + 0.8, cy + 8.0),
                (cx + 3.0, cy + 7.0),
                (cx + 0.4, cy + 1.9),
                (cx + 4.9, cy + 1.5),
            ];
            fill_poly(pix, &pts, fg);
        }
        BtnAction::Tool(Tool::Rect) => {
            if let Some(path) = rounded_rect_path(cx - 7.6, cy - 6.4, 15.2, 12.8, 1.8) {
                stroke_round_poly(pix, &path, 1.7, fg);
            }
        }
        BtnAction::Tool(Tool::Ellipse) => {
            if let Some(r) = frect(cx - 7.4, cy - 7.4, 14.8, 14.8) {
                if let Some(path) = PathBuilder::from_oval(r) {
                    stroke_round_poly(pix, &path, 1.7, fg);
                }
            }
        }
        BtnAction::Tool(Tool::Line) => {
            stroke_poly(pix, &[(cx - 6.4, cy + 6.4), (cx + 6.4, cy - 6.4)], false, 1.7, fg);
        }
        BtnAction::Tool(Tool::Arrow) => {
            // diagonal shaft with an open chevron head (thin line style)
            stroke_poly(pix, &[(cx - 6.4, cy + 6.4), (cx + 6.2, cy - 6.2)], false, 1.7, fg);
            stroke_poly(
                pix,
                &[(cx + 0.4, cy - 6.2), (cx + 6.2, cy - 6.2), (cx + 6.2, cy - 0.4)],
                false,
                1.7,
                fg,
            );
        }
        BtnAction::Tool(Tool::Pen) => {
            // outlined diagonal pencil with ferrule line
            let pts = [
                (cx - 7.0, cy + 7.0),
                (cx - 5.6, cy + 2.8),
                (cx + 4.2, cy - 7.2),
                (cx + 7.2, cy - 4.2),
                (cx - 2.6, cy + 5.6),
            ];
            stroke_poly(pix, &pts, true, 1.6, fg);
            stroke_poly(pix, &[(cx - 5.6, cy + 2.8), (cx - 2.6, cy + 5.6)], false, 1.5, fg);
        }
        BtnAction::Tool(Tool::Highlight) => {
            // outlined chisel marker + swash line underneath
            let pts = [
                (cx - 5.8, cy + 1.4),
                (cx - 1.6, cy + 5.6),
                (cx + 6.4, cy - 2.4),
                (cx + 2.2, cy - 6.6),
            ];
            stroke_poly(pix, &pts, true, 1.6, fg);
            stroke_poly(
                pix,
                &[(cx - 6.8, cy + 7.4), (cx - 1.2, cy + 7.4)],
                false,
                2.2,
                [fg[0], fg[1], fg[2], (fg[3] as f32 * 0.75) as u8],
            );
        }
        BtnAction::Tool(Tool::Mosaic) => {
            let (cell, step) = (4.4_f32, 5.3_f32);
            let x0 = cx - step - cell * 0.5;
            let y0 = cy - step - cell * 0.5;
            for gy in 0..3 {
                for gx in 0..3 {
                    if (gx + gy) % 2 == 0 {
                        fill_round_rect(
                            pix,
                            x0 + gx as f32 * step,
                            y0 + gy as f32 * step,
                            cell,
                            cell,
                            1.2,
                            fg,
                        );
                    }
                }
            }
        }
        BtnAction::Tool(Tool::Text) => {
            // boxed T, matching the reference icon set
            if let Some(path) = rounded_rect_path(cx - 7.8, cy - 7.8, 15.6, 15.6, 3.2) {
                stroke_round_poly(pix, &path, 1.6, fg);
            }
            stroke_poly(pix, &[(cx - 4.0, cy - 3.4), (cx + 4.0, cy - 3.4)], false, 1.7, fg);
            stroke_poly(pix, &[(cx, cy - 3.4), (cx, cy + 4.2)], false, 1.7, fg);
        }
        BtnAction::Tool(Tool::Number) => {
            let k = draw_scale();
            if let Some(path) = PathBuilder::from_circle(cx * k, cy * k, 7.8 * k) {
                stroke_round_poly(pix, &path, 1.6, fg);
            }
            stroke_poly(pix, &[(cx, cy - 4.4), (cx, cy + 4.4)], false, 1.7, fg);
            stroke_poly(pix, &[(cx - 2.6, cy - 2.4), (cx, cy - 4.4)], false, 1.6, fg);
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
        BtnAction::Scroll => {
            // dashed frame with a vertical double-headed arrow
            if let Some(path) = rounded_rect_path(cx - 7.0, cy - 9.2, 14.0, 18.4, 4.2) {
                stroke_dashed(pix, &path, 1.5, fg, &[2.6, 2.2]);
            }
            stroke_poly(pix, &[(cx, cy - 4.0), (cx, cy + 4.0)], false, 1.5, fg);
            stroke_poly(
                pix,
                &[(cx - 2.3, cy - 1.7), (cx, cy - 4.3), (cx + 2.3, cy - 1.7)],
                false,
                1.5,
                fg,
            );
            stroke_poly(
                pix,
                &[(cx - 2.3, cy + 1.7), (cx, cy + 4.3), (cx + 2.3, cy + 1.7)],
                false,
                1.5,
                fg,
            );
        }
        BtnAction::Ocr => {
            // scan corner brackets around the character 文
            let c = 7.7_f32;
            let l = 3.3_f32;
            for (sx, sy) in [(-1.0_f32, -1.0_f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                let px = cx + sx * c;
                let py = cy + sy * c;
                stroke_poly(
                    pix,
                    &[(px - sx * l, py), (px, py), (px, py - sy * l)],
                    false,
                    1.5,
                    fg,
                );
            }
            draw_ui_text_centered(pix, "文", 9.6, 600, cx, cy, fg);
        }
        BtnAction::Record => {
            // outlined video camera body + lens wedge
            if let Some(path) = rounded_rect_path(cx - 8.6, cy - 5.2, 12.0, 10.4, 2.6) {
                stroke_round_poly(pix, &path, 1.6, fg);
            }
            stroke_poly(
                pix,
                &[
                    (cx + 3.5, cy - 2.0),
                    (cx + 7.8, cy - 4.6),
                    (cx + 7.8, cy + 4.6),
                    (cx + 3.5, cy + 2.0),
                ],
                false,
                1.6,
                fg,
            );
        }
        BtnAction::RecordGif => {
            if let Some(path) = rounded_rect_path(cx - 11.5, cy - 7.5, 23.0, 15.0, 4.0) {
                stroke_round_poly(pix, &path, 1.5, fg);
            }
            let k = draw_scale();
            let mut mask = text::rasterize_cached_weight("GIF", 9.2 * k, 600);
            if mask
                .as_ref()
                .map(|m| m.width as f32 > 19.0 * k)
                .unwrap_or(false)
            {
                mask = text::rasterize_cached_weight("GIF", 8.4 * k, 600);
            }
            if let Some(m) = mask {
                let tx = (cx * k - m.width as f32 / 2.0).round() as i32;
                let ty = (cy * k - m.height as f32 / 2.0).round() as i32;
                blend_mask(pix, &m, tx, ty, fg);
            }
        }
        BtnAction::Pin => {
            // Classic upright thumbtack: domed head, narrow neck, wide flange,
            // needle pointing straight down. Reads as a pushpin at toolbar size
            // (the old funnel-like silhouette was easily mistaken for a filter).
            let k = 0.93_f32 * draw_scale();
            let pt = |x: f32, y: f32| -> (f32, f32) { (cx + x * k, cy + y * k) };
            let mv = |pb: &mut PathBuilder, x: f32, y: f32| {
                let (a, b) = pt(x, y);
                pb.move_to(a, b);
            };
            let ln = |pb: &mut PathBuilder, x: f32, y: f32| {
                let (a, b) = pt(x, y);
                pb.line_to(a, b);
            };
            let qd = |pb: &mut PathBuilder, x1: f32, y1: f32, x: f32, y: f32| {
                let (a1, b1) = pt(x1, y1);
                let (a, b) = pt(x, y);
                pb.quad_to(a1, b1, a, b);
            };
            let cb = |pb: &mut PathBuilder, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32| {
                let (a1, b1) = pt(x1, y1);
                let (a2, b2) = pt(x2, y2);
                let (a, b) = pt(x, y);
                pb.cubic_to(a1, b1, a2, b2, a, b);
            };

            let mut pb = PathBuilder::new();
            // Rounded head (pill): straight top, semicircular ends.
            mv(&mut pb, -3.2, -8.2);
            ln(&mut pb, 3.2, -8.2);
            qd(&mut pb, 5.6, -8.2, 5.6, -5.8);
            qd(&mut pb, 5.6, -3.4, 3.2, -3.4);
            // Narrow neck down to the flare.
            ln(&mut pb, 3.2, 0.1);
            cb(&mut pb, 3.2, 1.5, 4.3, 2.1, 6.0, 2.1);
            // Wide flange with rounded ends.
            ln(&mut pb, 6.4, 2.1);
            qd(&mut pb, 7.4, 2.1, 7.4, 3.15);
            qd(&mut pb, 7.4, 4.2, 6.4, 4.2);
            ln(&mut pb, -6.4, 4.2);
            qd(&mut pb, -7.4, 4.2, -7.4, 3.15);
            qd(&mut pb, -7.4, 2.1, -6.4, 2.1);
            ln(&mut pb, -6.0, 2.1);
            // Mirror flare + neck up to the left side of the head.
            cb(&mut pb, -4.3, 2.1, -3.2, 1.5, -3.2, 0.1);
            ln(&mut pb, -3.2, -3.4);
            qd(&mut pb, -5.6, -3.4, -5.6, -5.8);
            qd(&mut pb, -5.6, -8.2, -3.2, -8.2);
            pb.close();
            if let Some(path) = pb.finish() {
                stroke_round_poly(pix, &path, 1.6, fg);
            }
            // Needle from the flange down to the tip.
            stroke_poly(pix, &[pt(0.0, 4.2), pt(0.0, 9.8)], false, 1.7, fg);
        }
        BtnAction::Undo => draw_history_icon(pix, cx, cy, fg, false),
        BtnAction::Redo => draw_history_icon(pix, cx, cy, fg, true),
        BtnAction::Finish => {
            if hot > 0.01 {
                fill_circle(
                    pix,
                    cx,
                    cy,
                    14.0,
                    [fg[0], fg[1], fg[2], (36.0 * hot * fa) as u8],
                );
            }
            draw_check_icon(pix, cx, cy, fg, 1.02);
        }
        BtnAction::Cancel => {
            if hot > 0.01 {
                fill_circle(
                    pix,
                    cx,
                    cy,
                    14.0,
                    [fg[0], fg[1], fg[2], (36.0 * hot * fa) as u8],
                );
            }
            draw_cross_icon(pix, cx, cy, fg, 0.95);
        }
    }
}

fn stroke_dashed(pix: &mut Pixmap, path: &Path, width: f32, rgba: Rgba, dash: &[f32]) {
    let stroke = Stroke {
        width: sc(width),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        dash: StrokeDash::new(dash.iter().map(|d| sc(*d)).collect(), 0.0),
        ..Stroke::default()
    };
    pix.stroke_path(path, &solid(rgba), &stroke, Transform::identity(), None);
}

fn draw_history_icon(pix: &mut Pixmap, cx: f32, cy: f32, fg: [u8; 4], mirror: bool) {
    let sx = if mirror { -1.0 } else { 1.0 };
    let k = draw_scale();
    let p = |x: f32, y: f32| (cx + x * sx * k, cy + y * k);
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
/// Swaps R/B bytes and forces alpha to 255 (vectorised with AVX2 / SSE2).
pub fn to_bgra(pix: &Pixmap, buf: &mut Vec<u8>) {
    let data = pix.data();
    let len = data.len();
    if buf.len() < len {
        buf.resize(len, 0);
    }
    swap_rb(&data[..len], &mut buf[..len]);
}

/// Convert only `rect` of `pix` into a tightly packed BGRA buffer
/// (`rect.w * rect.h * 4` bytes, top-down) for dirty-rectangle presents.
/// Returns the clipped `(x, y, w, h)` actually converted.
pub fn to_bgra_rect_packed(pix: &Pixmap, buf: &mut Vec<u8>, rect: &IRect) -> (i32, i32, i32, i32) {
    let w = pix.width() as i32;
    let h = pix.height() as i32;
    let x0 = rect.x.clamp(0, w);
    let x1 = rect.right().clamp(0, w);
    let y0 = rect.y.clamp(0, h);
    let y1 = rect.bottom().clamp(0, h);
    if x0 >= x1 || y0 >= y1 {
        return (0, 0, 0, 0);
    }
    let rw = (x1 - x0) as usize;
    let rh = (y1 - y0) as usize;
    let need = rw * rh * 4;
    buf.resize(need, 0);
    let src_stride = w as usize * 4;
    let a = x0 as usize * 4;
    let b = x1 as usize * 4;
    let dst_stride = rw * 4;
    let src = pix.data();
    for row in 0..rh {
        let sy = y0 as usize + row;
        swap_rb(
            &src[sy * src_stride + a..sy * src_stride + b],
            &mut buf[row * dst_stride..(row + 1) * dst_stride],
        );
    }
    (x0, y0, rw as i32, rh as i32)
}

/// R/B swap + opaque alpha for a byte span whose length is a multiple of 4
/// (AVX2 / SSE2 fast paths). Also used by the scrolling-capture worker to turn
/// a GDI DIB (BGRA) frame into the RGBA buffer the stitcher works with.
pub fn swap_rb(src: &[u8], dst: &mut [u8]) {
    debug_assert_eq!(src.len(), dst.len());
    debug_assert_eq!(src.len() % 4, 0);
    let n = src.len();
    let mut i = 0usize;

    #[cfg(target_arch = "x86_64")]
    {
        if n >= 32 && is_x86_feature_detected!("avx2") {
            unsafe {
                swap_rb_avx2(src, dst);
            }
            i = n & !31;
        }
    }
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use std::arch::x86_64::*;
        if i + 16 <= n {
            let g_mask = _mm_set1_epi32(0x0000_FF00u32 as i32);
            let low = _mm_set1_epi32(0x0000_00FFu32 as i32);
            let alpha = _mm_set1_epi32(0xFF00_0000u32 as i32);
            let sp = src.as_ptr();
            let dp = dst.as_mut_ptr();
            while i + 16 <= n {
                let v = _mm_loadu_si128(sp.add(i) as *const __m128i);
                let g = _mm_and_si128(v, g_mask);
                let r = _mm_slli_epi32(_mm_and_si128(v, low), 16);
                let b = _mm_and_si128(_mm_srli_epi32(v, 16), low);
                let out = _mm_or_si128(_mm_or_si128(g, r), _mm_or_si128(b, alpha));
                _mm_storeu_si128(dp.add(i) as *mut __m128i, out);
                i += 16;
            }
        }
    }
    while i + 4 <= n {
        dst[i] = src[i + 2];
        dst[i + 1] = src[i + 1];
        dst[i + 2] = src[i];
        dst[i + 3] = 255;
        i += 4;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn swap_rb_avx2(src: &[u8], dst: &mut [u8]) {
    use std::arch::x86_64::*;
    let n = src.len();
    let shuffle = _mm256_setr_epi8(
        2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15, 2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8,
        11, 14, 13, 12, 15,
    );
    let alpha = _mm256_set1_epi32(0xFF00_0000u32 as i32);
    let sp = src.as_ptr();
    let dp = dst.as_mut_ptr();
    let mut i = 0usize;
    while i + 32 <= n {
        let v = _mm256_loadu_si256(sp.add(i) as *const __m256i);
        let swapped = _mm256_shuffle_epi8(v, shuffle);
        _mm256_storeu_si256(dp.add(i) as *mut __m256i, _mm256_or_si256(swapped, alpha));
        i += 32;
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
            Shape::rect(90.0, 90.0, 250.0, 180.0, PALETTE[0], 3.0).styled(ShapeStyle {
                fill: 1,
                round: true,
                ..ShapeStyle::default()
            }),
            Shape::ellipse(270.0, 80.0, 420.0, 180.0, PALETTE[2], 3.0),
            Shape::line(450.0, 80.0, 560.0, 180.0, PALETTE[5], 4.0),
            Shape::arrow(440.0, 200.0, 540.0, 110.0, PALETTE[3], 3.0).styled(ShapeStyle {
                arrow_head: 1,
                ..ShapeStyle::default()
            }),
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
            Shape::text(100.0, 300.0, "截图测试 SnowShot 123".into(), 22.0, PALETTE[4]),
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
        let mut hover = vec![0.0_f32; tb.buttons.len()];
        hover[1] = 1.0;
        let pill = tb
            .buttons
            .iter()
            .find(|b| b.action == BtnAction::Tool(Tool::Rect))
            .map(|b| (b.rect.x as f32, b.rect.w as f32));
        let fx = ToolbarFx {
            hover: &hover,
            pressed: None,
            selected_pill: pill,
            appear: 1.0,
            lift: 0.0,
        };
        draw_toolbar(&mut frame, &tb, Tool::Rect, true, false, &fx);
        let sb = layout_style_bar(&tb, sw, sh, style_spec(Tool::Rect)).expect("style bar");
        let mut shover = vec![0.0_f32; STROKE_WIDTHS.len() + PALETTE.len()];
        shover[5] = 1.0;
        draw_style_bar(&mut frame, &sb, 4.0, 5, &shover, 1.0, 0.0);
        frame.save_png(dir.join("render_overlay_demo.png")).expect("save overlay demo");

        // Contextual property bar for the active Rect tool.
        let rect_style = ShapeStyle {
            fill: 1,
            round: true,
            ..ShapeStyle::default()
        };
        let anchor = tb.buttons[1].rect.x + tb.buttons[1].rect.w / 2;
        let prop = layout_prop_bar(&tb, Tool::Rect, &rect_style, sw, sh, anchor).expect("prop bar");
        let phover = vec![0.0_f32; prop.buttons.len()];
        draw_prop_bar(&mut frame, &prop, &phover, None, 1.0, 0.0);

        // Toolbar: tools | capture utilities | history + actions.
        let kinds: Vec<BtnAction> = tb.buttons.iter().map(|b| b.action).collect();
        assert_eq!(kinds.len(), Tool::ALL.len() + 4 + 5);
        assert!(kinds.contains(&BtnAction::Finish));
        assert!(kinds.contains(&BtnAction::Cancel));
        assert!(kinds.contains(&BtnAction::Pin));
        assert!(kinds.contains(&BtnAction::Scroll));
        assert!(kinds.contains(&BtnAction::Ocr));
        assert!(kinds.contains(&BtnAction::Record));
        assert!(kinds.contains(&BtnAction::RecordGif));
        assert!(kinds.contains(&BtnAction::Undo));
        assert!(kinds.contains(&BtnAction::Redo));
        // Cancel precedes Finish (X then check, like the reference toolbar).
        let idx = |a: BtnAction| kinds.iter().position(|k| *k == a).unwrap();
        assert!(idx(BtnAction::Cancel) < idx(BtnAction::Finish));
        assert_eq!(idx(BtnAction::Tool(Tool::Eraser)) + 1, idx(BtnAction::Scroll));
        assert_eq!(idx(BtnAction::RecordGif) + 1, idx(BtnAction::Undo));
        // Three groups separated by full-height dividers.
        assert_eq!(tb.separators.len(), 2);
        for t in Tool::ALL {
            assert!(kinds.contains(&BtnAction::Tool(t)), "missing {t:?}");
        }
        assert_eq!(hit_toolbar(&tb, tb.buttons[0].rect.x + 2, tb.buttons[0].rect.y + 2), Some(0));
        assert_eq!(hit_toolbar(&tb, 0, 0), None);
        assert!(tb.pill.w < 800, "toolbar width {} too wide", tb.pill.w);

        // Style bar: width dots + palette swatches, hit-testable, on screen,
        // sitting under the toolbar and never overlapping it.
        assert_eq!(sb.widths.len(), STROKE_WIDTHS.len());
        assert_eq!(sb.colors.len(), PALETTE.len());
        assert_eq!(
            hit_style_bar(&sb, sb.widths[2].x + 2, sb.widths[2].y + 2),
            Some(StyleHit::Width(2))
        );
        assert_eq!(
            hit_style_bar(&sb, sb.colors[4].x + 2, sb.colors[4].y + 2),
            Some(StyleHit::Color(4))
        );
        assert_eq!(hit_style_bar(&sb, sb.bar.x - 1, sb.bar.y), None);
        assert!(sb.bar.x >= 6 && sb.bar.x + sb.bar.w <= sw - 6);
        assert!(sb.bar.y >= 6 && sb.bar.y + sb.bar.h <= sh - 6);
        assert!(sb.bar.y >= tb.pill.bottom() + 4, "style bar sits under the toolbar");
        // With no room below, the style bar flips above the toolbar.
        let tb_low = layout_toolbar(&IRect::new(300, sh - 280, 300, 200), sw, sh);
        let sb_low = layout_style_bar(&tb_low, sw, sh, style_spec(Tool::Rect)).expect("style bar");
        assert!(sb_low.bar.bottom() <= tb_low.pill.y, "style bar flips above");

        // Toolbar and style bar stay on screen for a selection near every corner.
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
            let b = layout_style_bar(&t, sw, sh, style_spec(Tool::Rect)).expect("style bar");
            assert!(b.bar.x >= 6 && b.bar.x + b.bar.w <= sw - 6, "style x for {:?}", s);
            assert!(b.bar.y >= 6 && b.bar.y + b.bar.h <= sh - 6, "style y for {:?}", s);
        }
    }

    #[test]
    fn to_bgra_and_rect_match_scalar() {
        let (w, h) = (13u32, 7u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for (i, px) in rgba.chunks_exact_mut(4).enumerate() {
            px[0] = (i * 3 % 256) as u8;
            px[1] = (i * 5 % 256) as u8;
            px[2] = (i * 7 % 256) as u8;
            px[3] = 200; // opaque frame ignored -> forced 255
        }
        let pix = pixmap_from_rgba(&rgba, w, h).unwrap();
        let mut buf = Vec::new();
        to_bgra(&pix, &mut buf);
        for (i, px) in buf.chunks_exact(4).enumerate() {
            let s = &rgba[i * 4..i * 4 + 4];
            assert_eq!(&px[..3], &[s[2], s[1], s[0]], "px {i}");
            assert_eq!(px[3], 255);
        }
        // Rect conversion packs only the requested region, matching the scalar layout.
        let mut buf2 = vec![0xAAu8; (w * h * 4) as usize];
        let rect = IRect::new(3, 2, 5, 3);
        let (rx, ry, rw, rh) = to_bgra_rect_packed(&pix, &mut buf2, &rect);
        assert_eq!((rx, ry, rw, rh), (3, 2, 5, 3));
        assert_eq!(buf2.len(), (rw * rh * 4) as usize);
        for y in 0..rh {
            for x in 0..rw {
                let si = (((ry + y) * w as i32 + rx + x) * 4) as usize;
                let di = ((y * rw + x) * 4) as usize;
                assert_eq!(&buf2[di..di + 4], &buf[si..si + 4], "inside {x},{y}");
            }
        }
    }

    #[test]
    fn property_bar_layouts_and_hits() {
        let (sw, sh) = (1024, 600);
        let sel = IRect::new(60, 50, 760, 420);
        let tb = layout_toolbar(&sel, sw, sh);
        let style = ShapeStyle::default();
        for t in [
            Tool::Rect,
            Tool::Ellipse,
            Tool::Line,
            Tool::Arrow,
            Tool::Pen,
            Tool::Highlight,
            Tool::Mosaic,
            Tool::Number,
            Tool::Text,
        ] {
            let anchor = tb.pill.x + 40;
            let pb = layout_prop_bar(&tb, t, &style, sw, sh, anchor).expect("prop bar");
            assert!(pb.bar.x >= 6 && pb.bar.x + pb.bar.w <= sw - 6, "{t:?} x off screen");
            assert!(pb.bar.y >= 6 && pb.bar.y + pb.bar.h <= sh - 6, "{t:?} y off screen");
            assert!(pb.tip_down, "{t:?} should prefer above");
            assert!(pb.tip_y > pb.bar.bottom() as f32);
            assert!(pb.buttons.iter().any(|b| b.selected), "{t:?} has a selected chip");
            for (i, b) in pb.buttons.iter().enumerate() {
                assert_eq!(hit_prop_bar(&pb, b.rect.x + 2, b.rect.y + 2), Some(i));
            }
            assert_eq!(hit_prop_bar(&pb, pb.bar.x - 1, pb.bar.y), None);
        }
        assert!(prop_spec(Tool::Select).is_none());
        assert!(prop_spec(Tool::Eraser).is_none());
        // Flip below the toolbar when there is no room above it (tall selection
        // near the top puts the toolbar itself above the selection).
        let tb_top = layout_toolbar(&IRect::new(300, 100, 300, 480), sw, sh);
        let pb = layout_prop_bar(&tb_top, Tool::Rect, &style, sw, sh, tb_top.pill.x + 40).unwrap();
        assert!(!pb.tip_down);
        assert!(pb.bar.y >= tb_top.pill.bottom() + 6);
        // Flipped below, the property bar also clears the persistent style bar.
        let sb_top = layout_style_bar(&tb_top, sw, sh, style_spec(Tool::Rect)).expect("style bar");
        assert!(pb.bar.y >= sb_top.bar.bottom() + 4, "prop bar clears the style bar");
    }

    #[test]
    fn style_bar_follows_tool_needs() {
        let (sw, sh) = (1024, 600);
        let sel = IRect::new(60, 50, 760, 420);
        let tb = layout_toolbar(&sel, sw, sh);
        let both = StyleSpec {
            widths: true,
            colors: true,
        };
        let colors_only = StyleSpec {
            widths: false,
            colors: true,
        };

        for t in [
            Tool::Rect,
            Tool::Ellipse,
            Tool::Line,
            Tool::Arrow,
            Tool::Pen,
            Tool::Highlight,
        ] {
            assert_eq!(style_spec(t), both, "{t:?} needs widths and colours");
        }
        for t in [Tool::Text, Tool::Number] {
            assert_eq!(style_spec(t), colors_only, "{t:?} only picks a colour");
        }
        for t in [Tool::Select, Tool::Mosaic, Tool::Eraser] {
            assert!(!style_spec(t).any(), "{t:?} should hide the style bar");
            assert!(layout_style_bar(&tb, sw, sh, style_spec(t)).is_none(), "{t:?}");
        }

        let full = layout_style_bar(&tb, sw, sh, style_spec(Tool::Rect)).unwrap();
        assert_eq!(full.widths.len(), STROKE_WIDTHS.len());
        assert_eq!(full.colors.len(), PALETTE.len());
        assert!(full.divider_x > full.widths.last().unwrap().x as f32);
        assert!(full.divider_x < full.colors[0].x as f32);

        // Colour-only bar: no width dots, no divider, colours slide left and
        // the bar is narrower than the full one.
        let cols = layout_style_bar(&tb, sw, sh, style_spec(Tool::Text)).unwrap();
        assert!(cols.widths.is_empty());
        assert_eq!(cols.colors.len(), PALETTE.len());
        assert_eq!(cols.colors[0].x, cols.bar.x + STYLE_PAD);
        assert!(cols.bar.w < full.bar.w, "colour-only bar is narrower");
        assert_eq!(cols.divider_x, 0.0);
        assert_eq!(
            hit_style_bar(&cols, cols.colors[2].x + 2, cols.colors[2].y + 2),
            Some(StyleHit::Color(2))
        );
        assert_eq!(
            hit_style_bar(&cols, cols.bar.x + 4, cols.bar.y + 4),
            None,
            "no width dots left of the colours"
        );

        // Flipped below the toolbar: the property bar drops straight under the
        // toolbar when the style bar is hidden, and clears it otherwise.
        let tb_top = layout_toolbar(&IRect::new(300, 100, 300, 480), sw, sh);
        let style = ShapeStyle::default();
        let pb_mosaic =
            layout_prop_bar(&tb_top, Tool::Mosaic, &style, sw, sh, tb_top.pill.x + 40).unwrap();
        assert!(!pb_mosaic.tip_down, "mosaic prop bar flips below");
        assert_eq!(pb_mosaic.bar.y, tb_top.pill.bottom() + 6);
        let pb_rect =
            layout_prop_bar(&tb_top, Tool::Rect, &style, sw, sh, tb_top.pill.x + 40).unwrap();
        let sb_rect = layout_style_bar(&tb_top, sw, sh, style_spec(Tool::Rect)).unwrap();
        assert!(pb_rect.bar.y >= sb_rect.bar.bottom() + 4);
    }

    #[test]
    fn draw_scale_maps_logical_ui_to_physical_pixels() {
        assert_eq!(draw_scale(), 1.0);
        let mut pix = Pixmap::new(64, 64).unwrap();
        pix.fill(tiny_skia::Color::from_rgba8(0, 0, 0, 255));
        with_draw_scale(2.0, || {
            assert_eq!(draw_scale(), 2.0);
            fill_rect(&mut pix, 10.0, 10.0, 6.0, 4.0, [255, 255, 255, 255]);
        });
        assert_eq!(draw_scale(), 1.0, "scale restored after the guard");
        let at = |x: usize, y: usize| pix.data()[(y * 64 + x) * 4] > 128;
        // Logical (10,10)-(16,14) lands at physical (20,20)-(32,28).
        assert!(at(20, 20) && at(31, 27), "inside the scaled rect");
        assert!(!at(18, 20) && !at(20, 18), "outside left / top");
        assert!(!at(32, 27) && !at(20, 28), "outside right / bottom");
        assert!(!at(12, 12), "logical coordinates must not paint at 1x");

        // Stroke width and radius scale too: a 1px logical frame becomes 2px.
        let mut frame = Pixmap::new(64, 64).unwrap();
        frame.fill(tiny_skia::Color::from_rgba8(0, 0, 0, 255));
        with_draw_scale(2.0, || {
            stroke_round_rect(&mut frame, 10.0, 10.0, 20.0, 20.0, 0.0, 1.0, [255, 255, 255, 255]);
        });
        let at2 = |x: usize, y: usize| frame.data()[(y * 64 + x) * 4] > 100;
        // Left frame edge: logical x=10 -> physical x=20, stroke 2px wide,
        // so exactly two physical columns light up on this row (not one).
        let cols = (16..28).filter(|&x| at2(x, 40)).count();
        assert_eq!(cols, 2, "1px logical stroke must become 2px physical");
        assert!(at2(19, 40) && at2(20, 40), "frame edge sits at physical x=19..20");
        assert!(!at2(16, 40) && !at2(24, 40), "no 1x-sized stroke bleed");
    }

    #[test]
    fn color_formats_cycle_and_match_reference_values() {
        let c = [47, 123, 255];
        assert_eq!(ColorFormat::Hex.format(c), "#2F7BFF");
        assert_eq!(ColorFormat::Rgb.format(c), "rgb(47, 123, 255)");
        assert_eq!(ColorFormat::Hsl.format(c), "hsl(218, 100%, 59%)");
        assert_eq!(ColorFormat::Hsv.format(c), "hsv(218, 82%, 100%)");
        // Black / white / grey degenerate cases must not divide by zero.
        assert_eq!(ColorFormat::Hsl.format([0, 0, 0]), "hsl(0, 0%, 0%)");
        assert_eq!(ColorFormat::Hsv.format([255, 255, 255]), "hsv(0, 0%, 100%)");
        assert_eq!(ColorFormat::Hsl.format([128, 128, 128]), "hsl(0, 0%, 50%)");
        // Red and green hues.
        assert_eq!(ColorFormat::Hsl.format([255, 0, 0]), "hsl(0, 100%, 50%)");
        assert_eq!(ColorFormat::Hsv.format([0, 255, 0]), "hsv(120, 100%, 100%)");
        let mut f = ColorFormat::Rgb;
        f = f.next();
        assert_eq!(f, ColorFormat::Hex);
        assert_eq!(f.next().next().next(), ColorFormat::Rgb);
    }

    #[test]
    fn guides_mode_follows_alt_or_override() {
        assert!(!guides_active("alt", false));
        assert!(guides_active("alt", true));
        assert!(guides_active("always", false));
        assert!(guides_active("ALWAYS", false));
        assert!(!guides_active("off", true));
        assert!(!guides_active("none", true));
    }

    #[test]
    fn guides_and_magnifier_render_cleanly() {
        // 96x96 base gradient with a bright centre pixel.
        let mut rgr = Vec::new();
        let (bw, bh) = (96u32, 96u32);
        for y in 0..bh {
            for x in 0..bw {
                if x == 40 && y == 40 {
                    rgr.extend_from_slice(&[10, 132, 255, 255]);
                } else {
                    rgr.extend_from_slice(&[(x * 2) as u8, (y * 2) as u8, 80, 255]);
                }
            }
        }
        let base = pixmap_from_rgba(&rgr, bw, bh).unwrap();
        let mut pix = base.clone();
        draw_guides(&mut pix, (40, 40), Some(IRect::new(20, 20, 60, 50)), true, 1.0);
        // Cursor crosshair paints the accent over the pixel in its column.
        let i = ((5 * 96 + 40) * 4) as usize;
        assert!(pix.data()[i + 2] > 140, "cursor vertical line drawn in accent");
        // Selection edge extension line at y = 20 outside the selection.
        let j = ((20 * 96 + 4) * 4) as usize;
        assert!(pix.data()[j + 2] as i32 > 90, "selection extension guide drawn");

        let mut pix2 = Pixmap::new(520, 360).unwrap();
        pix2.fill(tiny_skia::Color::from_rgba8(0, 0, 0, 255));
        draw_magnifier(
            &mut pix2,
            &base,
            (40, 40),
            (100, 50),
            8,
            ColorFormat::Hex,
            1.0,
        );
        // The panel is painted beside the cursor; the centre sample colour
        // (accent blue) shows up inside the loupe grid as exact blue pixels.
        let mut blue_hits = 0;
        for px in pix2.data().chunks_exact(4) {
            if px[0] == 10 && px[1] == 132 && px[2] == 255 {
                blue_hits += 1;
            }
        }
        assert!(blue_hits >= 4, "magnifier shows the sampled blue pixel ({blue_hits})");
        // Never panics when the cursor sits in the corner (panel flips).
        let mut pix3 = Pixmap::new(900, 700).unwrap();
        pix3.fill(tiny_skia::Color::from_rgba8(0, 0, 0, 255));
        draw_magnifier(&mut pix3, &base, (95, 95), (0, 0), 20, ColorFormat::Rgb, 2.0);
    }

    #[test]
    fn toolbar_is_right_aligned_with_selection() {
        let (sw, sh) = (1024, 600);
        let tb0 = layout_toolbar(&IRect::new(200, 100, 400, 300), sw, sh);
        let pill_w = tb0.pill.w;

        // Wide-enough selection away from the edges: right edges line up.
        for sel in [
            IRect::new(60, 50, 760, 420),
            IRect::new(200, 100, 600, 300),
            IRect::new(300, 100, 700, 200),
        ] {
            let tb = layout_toolbar(&sel, sw, sh);
            assert_eq!(tb.pill.x + tb.pill.w, sel.x + sel.w, "right edge for {sel:?}");
            assert_ne!(
                tb.pill.x,
                sel.x + sel.w / 2 - pill_w / 2,
                "toolbar should not be centred for {sel:?}"
            );
        }

        // Hugging the right screen edge: clamped six pixels inside the screen.
        let edge = IRect::new(700, 50, 320, 300);
        let tb = layout_toolbar(&edge, sw, sh);
        assert_eq!(tb.pill.x + tb.pill.w, sw - 6);
        assert_eq!(tb.pill.x, sw - 6 - pill_w);

        // Selection narrower than the toolbar: starts at the left margin.
        let narrow = IRect::new(10, 10, 100, 100);
        let tb = layout_toolbar(&narrow, sw, sh);
        assert_eq!(tb.pill.x, 6);
        assert!(tb.pill.x + tb.pill.w <= sw - 6);
    }

    #[test]
    fn pin_icon_is_a_thumbtack() {
        // Draw the pin glyph on a dark tile and check its silhouette: a wide
        // flange row, a narrower domed head, a slim neck between them and a
        // thin needle below the flange.
        let mut pix = Pixmap::new(48, 48).unwrap();
        pix.fill(tiny_skia::Color::from_rgba8(20, 20, 22, 255));
        draw_icon(&mut pix, BtnAction::Pin, 24.0, 24.0, [235, 236, 240, 255], 0.0);
        let ink_span = |py: i32| -> usize {
            let mut lo = i32::MAX;
            let mut hi = i32::MIN;
            for x in 0..48 {
                let i = ((py * 48 + x) * 4) as usize;
                if pix.data()[i] > 90 {
                    lo = lo.min(x);
                    hi = hi.max(x);
                }
            }
            if hi < lo {
                0
            } else {
                (hi - lo + 1) as usize
            }
        };
        // Local design rows scaled by k = 0.93 around (24, 24).
        let row = |y: f32| (24.0 + y * 0.93).round() as i32;
        let head = ink_span(row(-5.8)); // dome cheeks
        let neck = ink_span(row(-1.2)); // narrow neck
        let flange = ink_span(row(3.15)); // wide flange ends
        let needle = ink_span(row(7.4)); // thin needle
        assert!(
            flange >= head + 2,
            "flange {flange} should be wider than head {head}"
        );
        assert!(head >= neck + 2, "head {head} should be wider than neck {neck}");
        assert!(neck >= 4, "neck {neck} too thin");
        assert!((1..=4).contains(&needle), "needle span {needle}");
        assert_eq!(ink_span(row(12.0)), 0, "nothing below the needle tip");
    }

    #[test]
    fn style_variants_render() {
        let base = gradient_base(320, 200);
        let mut frame = base.clone();
        let shapes = vec![
            Shape::rect(10.0, 10.0, 70.0, 60.0, PALETTE[0], 3.0).styled(ShapeStyle {
                fill: 2,
                round: true,
                ..ShapeStyle::default()
            }),
            Shape::rect(80.0, 10.0, 140.0, 60.0, PALETTE[3], 3.0).styled(ShapeStyle {
                fill: 1,
                ..ShapeStyle::default()
            }),
            Shape::line(150.0, 10.0, 210.0, 60.0, PALETTE[5], 3.0).styled(ShapeStyle {
                dashed: true,
                ..ShapeStyle::default()
            }),
            Shape::arrow(10.0, 80.0, 90.0, 80.0, PALETTE[2], 3.0).styled(ShapeStyle {
                arrow_head: 2,
                ..ShapeStyle::default()
            }),
            Shape::text(100.0, 90.0, "Bold".into(), 22.0, PALETTE[4]).styled(ShapeStyle {
                bold: true,
                ..ShapeStyle::default()
            }),
            Shape::mosaic(vec![(200.0, 150.0)]).styled(ShapeStyle {
                strength: 0,
                ..ShapeStyle::default()
            }),
            Shape::number(240.0, 150.0, 9, PALETTE[1]).styled(ShapeStyle {
                number_size: 2,
                ..ShapeStyle::default()
            }),
        ];
        draw_shapes(&mut frame, &shapes, None, 0.0, 0.0, &base);
        let changed = |x0: i32, y0: i32, x1: i32, y1: i32| {
            let mut n = 0;
            for y in y0..y1 {
                for x in x0..x1 {
                    if frame.pixel(x as u32, y as u32) != base.pixel(x as u32, y as u32) {
                        n += 1;
                    }
                }
            }
            n
        };
        assert!(changed(20, 20, 60, 50) > 300, "solid fill interior");
        assert!(changed(90, 20, 130, 50) > 200, "soft fill interior");
        assert!(changed(150, 5, 215, 65) > 20, "dashed line");
        assert!(changed(8, 70, 32, 92) > 15, "double arrow start head");
        assert!(changed(100, 88, 150, 122) > 20, "bold text");
        assert!(changed(180, 130, 220, 170) > 30, "fine mosaic");
        assert!(changed(220, 120, 265, 180) > 400, "large number badge");
    }

    #[test]
    #[ignore]
    fn bench_overlay_redraw() {
        use std::time::Instant;
        for (sw, sh) in [(2560_i32, 1440_i32), (3840, 2160)] {
            let base = gradient_base(sw as u32, sh as u32);
            let mut frame = base.clone();
            let sel = IRect::new(400, 300, 1000, 700);
            let shapes = vec![
                Shape::rect(450.0, 350.0, 800.0, 600.0, PALETTE[0], 3.0),
                Shape::arrow(900.0, 500.0, 1100.0, 380.0, PALETTE[3], 3.0),
                Shape::pen(vec![(500.0, 700.0), (700.0, 680.0), (900.0, 740.0)], PALETTE[1], 4.0),
                Shape::mosaic(vec![(1000.0, 700.0), (1200.0, 720.0)]),
                Shape::text(520.0, 820.0, "标注性能测试 Benchmark 123".into(), 22.0, PALETTE[4]),
            ];
            let tb = layout_toolbar(&sel, sw, sh);
            let hover = vec![0.0_f32; tb.buttons.len()];
            let pill = tb.buttons.iter().find(|b| b.action == BtnAction::Tool(Tool::Rect)).map(|b| (b.rect.x as f32, b.rect.w as f32));
            let fx = ToolbarFx { hover: &hover, pressed: None, selected_pill: pill, appear: 1.0, lift: 0.0 };
            let n = 10;
            copy_pixmap(&mut frame, &base);
            draw_shapes(&mut frame, &shapes, None, 0.0, 0.0, &base);
            draw_selection_chrome(&mut frame, &sel, true);
            draw_toolbar(&mut frame, &tb, Tool::Rect, true, false, &fx);
            let mut buf = Vec::new();
            to_bgra(&frame, &mut buf);
            let t0 = Instant::now();
            for _ in 0..n { copy_pixmap(&mut frame, &base); }
            let copy_ms = t0.elapsed().as_secs_f64() * 1000.0 / n as f64;
            let t0 = Instant::now();
            for _ in 0..n {
                copy_pixmap(&mut frame, &base);
                draw_shapes(&mut frame, &shapes, None, 0.0, 0.0, &base);
                draw_selection_chrome(&mut frame, &sel, true);
                draw_toolbar(&mut frame, &tb, Tool::Rect, true, false, &fx);
            }
            let full_ms = t0.elapsed().as_secs_f64() * 1000.0 / n as f64;
            let t0 = Instant::now();
            for _ in 0..n { to_bgra(&frame, &mut buf); }
            let bgra_ms = t0.elapsed().as_secs_f64() * 1000.0 / n as f64;
            let t0 = Instant::now();
            for _ in 0..n { draw_selection_chrome(&mut frame, &sel, false); }
            let chrome_ms = t0.elapsed().as_secs_f64() * 1000.0 / n as f64;
            println!("{sw}x{sh}: copy={copy_ms:.2}ms full_draw={full_ms:.2}ms to_bgra={bgra_ms:.2}ms chrome={chrome_ms:.2}ms");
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

        let txt = Shape::text(30.0, 30.0, "SnowShot 截图".into(), 20.0, PALETTE[0]);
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
