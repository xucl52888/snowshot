//! Custom mouse cursors drawn with the same tiny-skia renderer as the UI.
//!
//! Currently only the eraser tool uses one: a small two-tone eraser tilted so
//! its rubber tip sits on the hotspot (lower-left), matching the eraser icon
//! in the toolbar. The bitmap is rendered at the system cursor size and handed
//! to Windows as a 32-bit alpha cursor via `CreateIconIndirect`.

use std::ffi::c_void;
use std::ptr::null_mut;

use tiny_skia::{
    FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, Rect, Shader, Stroke, Transform,
};
use windows_sys::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, GetSystemMetrics, HCURSOR, ICONINFO, SM_CXCURSOR,
};

/// Design grid: every coordinate below is expressed in this 32×32 space and
/// scaled to the real cursor size when rasterised.
const GRID: f32 = 32.0;
/// Hotspot in grid units: centre of the rubber tip (lower-left end).
const HOTSPOT: (f32, f32) = (8.5, 22.5);

const BODY: [u8; 4] = [247, 248, 250, 255]; // near-white rubber sleeve
const TIP: [u8; 4] = [255, 95, 87, 255]; // coral tip, echoes the red ✕ / palette red
const INK: [u8; 4] = [21, 22, 27, 255]; // dark outline for light backgrounds

fn solid(rgba: [u8; 4]) -> Paint<'static> {
    Paint {
        shader: Shader::SolidColor(tiny_skia::Color::from_rgba8(
            rgba[0], rgba[1], rgba[2], rgba[3],
        )),
        anti_alias: true,
        ..Paint::default()
    }
}

/// Rounded rectangle.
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

/// Tip band: rounded on the left (tip) end, flat at `cut` where the sleeve starts.
fn tip_path(x: f32, y: f32, h: f32, r: f32, cut: f32) -> Option<Path> {
    let r = r.max(0.0).min((cut - x).max(0.0)).min(h / 2.0);
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(cut, y);
    pb.line_to(cut, y + h);
    pb.line_to(x + r, y + h);
    pb.quad_to(x, y + h, x, y + h - r);
    pb.line_to(x, y + r);
    pb.quad_to(x, y, x + r, y);
    pb.close();
    pb.finish()
}

/// Sleeve: flat at `cut`, rounded on the right (back) end.
fn sleeve_path(cut: f32, y: f32, right: f32, h: f32, r: f32) -> Option<Path> {
    let r = r.max(0.0).min((right - cut).max(0.0)).min(h / 2.0);
    let mut pb = PathBuilder::new();
    pb.move_to(cut, y);
    pb.line_to(right - r, y);
    pb.quad_to(right, y, right, y + r);
    pb.line_to(right, y + h - r);
    pb.quad_to(right, y + h, right - r, y + h);
    pb.line_to(cut, y + h);
    pb.close();
    pb.finish()
}

/// Rasterise the eraser cursor at `size`×`size` px.
///
/// Returns straight-alpha BGRA pixels (top-down, ready for a 32bpp DIB) plus
/// the hotspot in pixels. `None` only when tiny-skia cannot allocate.
pub fn eraser_bitmap(size: u32) -> Option<(Vec<u8>, i32, i32)> {
    let size = size.max(8);
    let mut pix = Pixmap::new(size, size)?;
    let s = size as f32 / GRID;

    // Tilted -40°: rubber tip points to the lower-left, the back end sits
    // upper-right, so the hotspot lands on the tip that does the erasing.
    let cx = 17.0_f32;
    let cy = 15.5_f32;
    let xf = Transform::from_scale(s, s).pre_concat(Transform::from_rotate_at(-40.0, cx, cy));

    let (bx, by, bw, bh, br) = (cx - 11.0, cy - 6.0, 22.0, 12.0, 2.8);
    let cut = cx - 1.4; // where the coral tip meets the white sleeve
    let body = rounded_rect_path(bx, by, bw, bh, br)?;

    // Soft contact shadow under the eraser so it reads on bright desktops.
    if let Some(shadow) = rounded_rect_path(bx, by + 1.3, bw, bh, br) {
        pix.fill_path(&shadow, &solid([0, 0, 0, 38]), FillRule::Winding, xf, None);
    }

    // Two-tone body: the sleeve overlaps the tip seam by a hair so no
    // background shows through between the two fills.
    if let Some(sleeve) = sleeve_path(cut - 0.4, by, bx + bw, bh, br) {
        pix.fill_path(&sleeve, &solid(BODY), FillRule::Winding, xf, None);
    }
    if let Some(tip) = tip_path(bx, by, bh, br, cut) {
        pix.fill_path(&tip, &solid(TIP), FillRule::Winding, xf, None);
    }
    // Thin seam between tip and sleeve.
    if let Some(seam) = Rect::from_xywh(cut - 0.2, by, 0.9, bh) {
        pix.fill_rect(seam, &solid([0, 0, 0, 30]), xf, None);
    }

    // Outline last so it stays crisp over both fills.
    let stroke = Stroke {
        width: 1.7,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    pix.stroke_path(&body, &solid(INK), &stroke, xf, None);

    // tiny-skia stores premultiplied RGBA; DIB cursors want straight BGRA.
    let src = pix.data();
    let mut out = Vec::with_capacity(src.len());
    for px in src.chunks_exact(4) {
        let a = px[3];
        let (r, g, b) = if a == 0 {
            (0, 0, 0)
        } else if a == 255 {
            (px[0], px[1], px[2])
        } else {
            let f = 255.0 / a as f32;
            (
                (px[0] as f32 * f).round().min(255.0) as u8,
                (px[1] as f32 * f).round().min(255.0) as u8,
                (px[2] as f32 * f).round().min(255.0) as u8,
            )
        };
        out.extend_from_slice(&[b, g, r, a]);
    }
    let hx = (HOTSPOT.0 * s).round() as i32;
    let hy = (HOTSPOT.1 * s).round() as i32;
    Some((out, hx.min(size as i32 - 1), hy.min(size as i32 - 1)))
}

/// Create the eraser cursor for the current system cursor size.
/// Returns null on failure; callers fall back to the system crosshair.
pub fn create_eraser_cursor() -> HCURSOR {
    unsafe {
        let size = GetSystemMetrics(SM_CXCURSOR).clamp(24, 96) as u32;
        let Some((bgra, hx, hy)) = eraser_bitmap(size) else {
            return null_mut();
        };
        if bgra.len() < (size * size * 4) as usize {
            return null_mut();
        }

        // 32bpp top-down colour bitmap with alpha.
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = size as i32;
        bmi.bmiHeader.biHeight = -(size as i32);
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;

        let screen = CreateCompatibleDC(null_mut());
        if screen.is_null() {
            return null_mut();
        }
        let mut bits: *mut c_void = null_mut();
        let color: HBITMAP =
            CreateDIBSection(screen, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        DeleteDC(screen);
        if color.is_null() || bits.is_null() {
            return null_mut();
        }
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, bgra.len());

        // 1bpp mask: 1 marks fully transparent pixels (word-aligned rows, MSB first).
        let stride = (((size as usize) + 15) / 16) * 2;
        let mut mask = vec![0u8; stride * size as usize];
        for y in 0..size as usize {
            for x in 0..size as usize {
                if bgra[(y * size as usize + x) * 4 + 3] == 0 {
                    mask[y * stride + x / 8] |= 0x80 >> (x % 8);
                }
            }
        }
        let mask_bmp: HBITMAP = CreateBitmap(
            size as i32,
            size as i32,
            1,
            1,
            mask.as_ptr() as *const c_void,
        );
        if mask_bmp.is_null() {
            DeleteObject(color);
            return null_mut();
        }

        let info = ICONINFO {
            fIcon: 0,
            xHotspot: hx.max(0) as u32,
            yHotspot: hy.max(0) as u32,
            hbmMask: mask_bmp,
            hbmColor: color,
        };
        let cursor = CreateIconIndirect(&info);
        // CreateIconIndirect copies the bitmaps before returning.
        DeleteObject(mask_bmp);
        DeleteObject(color);
        cursor
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dominant(pixels: &[u8], rgb: [u8; 3]) -> usize {
        pixels
            .chunks_exact(4)
            .filter(|p| p[3] > 200 && (p[2], p[1], p[0]) == (rgb[0], rgb[1], rgb[2]))
            .count()
    }

    #[test]
    fn eraser_bitmap_has_sleeve_tip_outline_and_hotspot() {
        for size in [24u32, 32, 48] {
            let (bgra, hx, hy) = eraser_bitmap(size).expect("eraser bitmap");
            assert_eq!(bgra.len(), (size * size * 4) as usize, "bgra size");
            assert!(hx >= 0 && hx < size as i32, "hotspot x {hx} out of {size}");
            assert!(hy >= 0 && hy < size as i32, "hotspot y {hy} out of {size}");
            let opaque = bgra.chunks_exact(4).filter(|p| p[3] > 128).count();
            let ratio = opaque as f32 / (size * size) as f32;
            assert!(
                (0.10..0.60).contains(&ratio),
                "eraser covers {ratio:.2} of the {size}px canvas"
            );
            assert!(
                dominant(&bgra, [BODY[0], BODY[1], BODY[2]]) > 10,
                "white sleeve at {size}px"
            );
            assert!(
                dominant(&bgra, [TIP[0], TIP[1], TIP[2]]) > 10,
                "coral tip at {size}px"
            );
            // The thin outline is anti-aliased at small sizes, so accept any
            // near-ink Pixel rather than only the exact ink colour.
            let dark = bgra
                .chunks_exact(4)
                .filter(|p| p[3] > 200 && p[2] < 60 && p[1] < 60 && p[0] < 60)
                .count();
            assert!(dark > 10, "dark outline at {size}px ({dark} px)");
            // Transparent corners: the cursor must not be a filled square.
            assert_eq!(bgra[3], 0, "top-left corner transparent at {size}px");
            assert_eq!(
                bgra[bgra.len() - 1],
                0,
                "bottom-right corner transparent at {size}px"
            );
        }
    }

    fn blit_scaled(canvas: &mut [u8], cw: u32, ch: u32, icon: &[u8], x0: u32, y0: u32, scale: u32) {
        for y in 0..(32 * scale) {
            for x in 0..(32 * scale) {
                let sx = (x / scale) as usize;
                let sy = (y / scale) as usize;
                let p = &icon[(sy * 32 + sx) * 4..][..4];
                let a = p[3] as f32 / 255.0;
                let (dx, dy) = (x0 + x, y0 + y);
                if dx >= cw || dy >= ch {
                    continue;
                }
                let i = ((dy * cw + dx) * 4) as usize;
                for c in 0..3 {
                    let src = p[2 - c] as f32;
                    let dst = canvas[i + c] as f32;
                    canvas[i + c] = (src * a + dst * (1.0 - a)).round() as u8;
                }
                canvas[i + 3] = 255;
            }
        }
    }

    #[test]
    fn eraser_cursor_is_created_and_previewed() {
        let cur = create_eraser_cursor();
        assert!(!cur.is_null(), "CreateIconIndirect failed for the eraser cursor");
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::DestroyCursor(cur);
        }

        // Preview sheet: light & dark panels with the cursor at 2× and 1×.
        let (icon, _, _) = eraser_bitmap(32).unwrap();
        let (w, h) = (360u32, 96u32);
        let mut sheet = Pixmap::new(w, h).unwrap();
        let data = sheet.data_mut();
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                let bg: [u8; 3] = if x < 180 { [243, 244, 246] } else { [30, 30, 32] };
                data[i..i + 3].copy_from_slice(&bg);
                data[i + 3] = 255;
            }
        }
        for panel in 0..2u32 {
            let x0 = panel * 184;
            blit_scaled(data, w, h, &icon, x0 + 52, 16, 2);
            blit_scaled(data, w, h, &icon, x0 + 14, 32, 1);
        }
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        let _ = sheet.save_png(dir.join("demo_eraser_cursor.png"));
    }
}
