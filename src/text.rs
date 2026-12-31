//! GDI text rasterisation → alpha mask. Using GDI keeps CJK shaping and font
//! fallback native and avoids shipping a font stack, while tiny-skia does the
//! compositing.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::rc::Rc;

use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Foundation::*;

pub struct TextMask {
    pub width: i32,
    pub height: i32,
    /// One byte coverage per pixel, row-major, `width * height`.
    pub alpha: Vec<u8>,
}

const DT_LEFT: DRAW_TEXT_FORMAT = 0x0000;
const DT_TOP: DRAW_TEXT_FORMAT = 0x0000;
const DT_SINGLELINE: DRAW_TEXT_FORMAT = 0x0020;
const DT_NOPREFIX: DRAW_TEXT_FORMAT = 0x0800;
const DT_CALCRECT: DRAW_TEXT_FORMAT = 0x0400;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct GdiGuard {
    dc: HDC,
    bmp: HBITMAP,
    old_bmp: HGDIOBJ,
    font: HFONT,
    old_font: HGDIOBJ,
}

impl Drop for GdiGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.old_font.is_null() {
                SelectObject(self.dc, self.old_font);
            }
            if !self.font.is_null() {
                DeleteObject(self.font as HGDIOBJ);
            }
            if !self.old_bmp.is_null() {
                SelectObject(self.dc, self.old_bmp);
            }
            if !self.bmp.is_null() {
                DeleteObject(self.bmp as HGDIOBJ);
            }
            if !self.dc.is_null() {
                DeleteDC(self.dc);
            }
        }
    }
}

fn make_font(px_height: f32, weight: u32) -> HFONT {
    let h = -(px_height.round().max(8.0) as i32);
    unsafe {
        // "Microsoft YaHei UI" first (best CJK rendering on Win10/11), GDI falls
        // back to the default GUI font if it is missing.
        for face in ["Microsoft YaHei UI", "Microsoft YaHei", "Segoe UI"] {
            let name = wide(face);
            let font = CreateFontW(
                h,
                0,
                0,
                0,
                weight as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                OUT_DEFAULT_PRECIS as u32,
                CLIP_DEFAULT_PRECIS as u32,
                ANTIALIASED_QUALITY as u32,
                (DEFAULT_PITCH | FF_DONTCARE) as u32,
                name.as_ptr(),
            );
            if !font.is_null() {
                return font;
            }
        }
        std::ptr::null_mut()
    }
}

/// Rasterise a single line of text. Returns a grayscale coverage mask.
/// `weight` follows the GDI convention (400 regular, 600 semibold, 700 bold).
pub fn rasterize(text: &str, px_height: f32, weight: u32) -> Option<TextMask> {
    let line: String = text.replace(['\r', '\n'], " ").trim().to_string();
    if line.is_empty() {
        return None;
    }
    let wtext = wide(&line);

    unsafe {
        let screen_dc = GetDC(std::ptr::null_mut());
        if screen_dc.is_null() {
            return None;
        }
        let dc = CreateCompatibleDC(screen_dc);
        ReleaseDC(std::ptr::null_mut(), screen_dc);
        if dc.is_null() {
            return None;
        }
        let font = make_font(px_height, weight);
        if font.is_null() {
            DeleteDC(dc);
            return None;
        }
        let old_font = SelectObject(dc, font as HGDIOBJ);

        // 1) Measure.
        let mut measure = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        DrawTextW(
            dc,
            wtext.as_ptr(),
            (wtext.len() - 1) as i32,
            &mut measure,
            DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX | DT_CALCRECT,
        );
        let tw = (measure.right - measure.left).max(1);
        let th = (measure.bottom - measure.top).max(1);
        let width = tw + 2;
        let height = th + 2;

        // 2) Offscreen 32bpp top-down DIB, black background, white glyphs.
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = width;
        bmi.bmiHeader.biHeight = -height;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;

        let mut bits: *mut c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if bmp.is_null() || bits.is_null() {
            SelectObject(dc, old_font);
            DeleteObject(font as HGDIOBJ);
            DeleteDC(dc);
            return None;
        }
        let old_bmp = SelectObject(dc, bmp as HGDIOBJ);
        let byte_len = (width * height * 4) as usize;
        std::ptr::write_bytes(bits as *mut u8, 0, byte_len);

        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, 0x00FF_FFFF);

        let mut rc = RECT {
            left: 1,
            top: 1,
            right: width - 1,
            bottom: height - 1,
        };
        DrawTextW(
            dc,
            wtext.as_ptr(),
            (wtext.len() - 1) as i32,
            &mut rc,
            DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX,
        );

        // 3) Extract coverage from the BGRA pixels (white text on black → max channel = alpha).
        let raw = std::slice::from_raw_parts(bits as *const u8, byte_len);
        let mut alpha = vec![0u8; (width * height) as usize];
        for i in 0..alpha.len() {
            let b = raw[i * 4];
            let g = raw[i * 4 + 1];
            let r = raw[i * 4 + 2];
            alpha[i] = r.max(g).max(b);
        }

        let _guard = GdiGuard {
            dc,
            bmp,
            old_bmp,
            font,
            old_font,
        };
        Some(TextMask {
            width,
            height,
            alpha,
        })
    }
}

thread_local! {
    // (rounded px height, weight) -> text -> coverage mask. Two levels so the
    // hot lookup borrows `&str` and performs zero allocations on a cache hit.
    static CACHE: RefCell<HashMap<(i32, u32), HashMap<String, Rc<TextMask>>>> =
        RefCell::new(HashMap::new());
}

/// Cached rasterisation keyed by (pixel height, weight, text). Masks are small,
/// so an unbounded map is fine for a short-lived screenshot session.
pub fn rasterize_cached_weight(text: &str, px_height: f32, weight: u32) -> Option<Rc<TextMask>> {
    let pk = (px_height.round() as i32, weight);
    if let Some(hit) = CACHE.with(|c| {
        c.borrow()
            .get(&pk)
            .and_then(|map| map.get(text))
            .cloned()
    }) {
        return Some(hit);
    }
    let mask = Rc::new(rasterize(text, px_height, weight)?);
    CACHE.with(|c| {
        let mut map = c.borrow_mut();
        let total: usize = map.values().map(|m| m.len()).sum();
        if total > 384 {
            map.clear();
        }
        map.entry(pk).or_default().insert(text.to_string(), mask.clone());
    });
    Some(mask)
}

/// Semibold cached text (headings, numbers, keycaps).
pub fn rasterize_semibold(text: &str, px_height: f32) -> Option<Rc<TextMask>> {
    rasterize_cached_weight(text, px_height, 600)
}

pub fn clear_cache() {
    CACHE.with(|c| c.borrow_mut().clear());
}
