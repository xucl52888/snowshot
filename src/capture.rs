//! Screen capture (GDI BitBlt), clipboard (CF_DIB) and PNG export helpers.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::thread::sleep;
use std::time::Duration;

use tiny_skia::Pixmap;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::System::Ole::{CF_DIB, CF_UNICODETEXT};
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Screen {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Virtual screen bounds in physical pixels (the process must be DPI aware).
pub fn virtual_screen() -> Screen {
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        Screen { x, y, w, h }
    }
}

/// Primary monitor bounds in physical pixels.
pub fn primary_screen() -> Screen {
    unsafe {
        let w = GetSystemMetrics(SM_CXSCREEN).max(1);
        let h = GetSystemMetrics(SM_CYSCREEN).max(1);
        Screen { x: 0, y: 0, w, h }
    }
}

/// Capture a screen rectangle into an opaque RGBA buffer (top-down).
pub fn capture_screen(x: i32, y: i32, w: i32, h: i32) -> Result<Vec<u8>, String> {
    if w <= 0 || h <= 0 {
        return Err("invalid capture size".into());
    }
    unsafe {
        let screen_dc = GetDC(null_mut());
        if screen_dc.is_null() {
            return Err("GetDC failed".into());
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_null() {
            ReleaseDC(null_mut(), screen_dc);
            return Err("CreateCompatibleDC failed".into());
        }
        let bmp = CreateCompatibleBitmap(screen_dc, w, h);
        if bmp.is_null() {
            DeleteDC(mem_dc);
            ReleaseDC(null_mut(), screen_dc);
            return Err("CreateCompatibleBitmap failed".into());
        }
        let old = SelectObject(mem_dc, bmp as HGDIOBJ);

        let blt = BitBlt(mem_dc, 0, 0, w, h, screen_dc, x, y, SRCCOPY | CAPTUREBLT);
        // GetDIBits requires the bitmap to be deselected from any DC.
        SelectObject(mem_dc, old);
        DeleteDC(mem_dc);
        ReleaseDC(null_mut(), screen_dc);

        if blt == 0 {
            DeleteObject(bmp as HGDIOBJ);
            return Err("BitBlt failed".into());
        }

        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h; // top-down
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;

        let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
        let hdc_screen = GetDC(null_mut());
        let lines = GetDIBits(
            hdc_screen,
            bmp,
            0,
            h as u32,
            bgra.as_mut_ptr() as *mut c_void,
            &mut bmi,
            DIB_RGB_COLORS,
        );
        ReleaseDC(null_mut(), hdc_screen);
        DeleteObject(bmp as HGDIOBJ);

        if lines == 0 {
            return Err("GetDIBits failed".into());
        }

        // BGRA (GDI leaves alpha undefined) → opaque RGBA.
        let mut rgba = vec![0u8; bgra.len()];
        for (dst, src) in rgba.chunks_exact_mut(4).zip(bgra.chunks_exact(4)) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = 255;
        }
        Ok(rgba)
    }
}

/// Reusable GDI capture surface for the recorder and scrolling capture: one
/// memory DC with a 32bpp top-down DIB section selected, so each frame is just
/// a single `BitBlt` into the DIB (no CreateDIBSection/GetDIBits copies or
/// per-frame allocations). `bytes()` exposes BGRA data, stride = width * 4.
pub struct CaptureSurface {
    screen_dc: HDC,
    mem_dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut c_void,
    w: i32,
    h: i32,
}

// Only ever used from the single recorder worker thread; the raw pointers are
// GDI handles/bitmap memory owned by this struct.
unsafe impl Send for CaptureSurface {}

impl CaptureSurface {
    pub fn new(w: i32, h: i32) -> Result<Self, String> {
        if w <= 0 || h <= 0 {
            return Err("invalid capture size".into());
        }
        unsafe {
            let screen_dc = GetDC(null_mut());
            if screen_dc.is_null() {
                return Err("GetDC failed".into());
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_null() {
                ReleaseDC(null_mut(), screen_dc);
                return Err("CreateCompatibleDC failed".into());
            }
            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = w;
            bmi.bmiHeader.biHeight = -h; // top-down
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB;
            let mut bits: *mut c_void = null_mut();
            let bmp = CreateDIBSection(screen_dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bmp.is_null() || bits.is_null() {
                DeleteDC(mem_dc);
                ReleaseDC(null_mut(), screen_dc);
                return Err("CreateDIBSection failed".into());
            }
            let old = SelectObject(mem_dc, bmp as HGDIOBJ);
            Ok(Self {
                screen_dc,
                mem_dc,
                bmp,
                old,
                bits,
                w,
                h,
            })
        }
    }

    /// Blit screen rect `(x, y)` of the configured size into the DIB.
    pub fn grab(&mut self, x: i32, y: i32) -> Result<(), String> {
        let blt = unsafe {
            BitBlt(
                self.mem_dc,
                0,
                0,
                self.w,
                self.h,
                self.screen_dc,
                x,
                y,
                SRCCOPY | CAPTUREBLT,
            )
        };
        if blt == 0 {
            return Err("BitBlt failed".into());
        }
        Ok(())
    }

    /// BGRA pixels of the last grabbed frame (top-down, alpha ignored).
    pub fn bytes(&self) -> &[u8] {
        let len = self.w as usize * self.h as usize * 4;
        unsafe { std::slice::from_raw_parts(self.bits as *const u8, len) }
    }
}

impl Drop for CaptureSurface {
    fn drop(&mut self) {
        unsafe {
            if !self.old.is_null() {
                SelectObject(self.mem_dc, self.old);
            }
            if !self.bmp.is_null() {
                DeleteObject(self.bmp as HGDIOBJ);
            }
            if !self.mem_dc.is_null() {
                DeleteDC(self.mem_dc);
            }
            if !self.screen_dc.is_null() {
                ReleaseDC(null_mut(), self.screen_dc);
            }
        }
    }
}

/// Put an opaque RGBA image on the Windows clipboard as CF_DIB (32bpp, bottom-up).
pub fn copy_rgba_to_clipboard(w: i32, h: i32, rgba: &[u8]) -> bool {
    if w <= 0 || h <= 0 || rgba.len() < (w as usize) * (h as usize) * 4 {
        return false;
    }
    unsafe {
        let mut opened = false;
        for _ in 0..15 {
            if OpenClipboard(null_mut()) != 0 {
                opened = true;
                break;
            }
            sleep(Duration::from_millis(10));
        }
        if !opened {
            return false;
        }
        let _ = EmptyClipboard();

        let pixel_bytes = (w as usize) * (h as usize) * 4;
        let total = std::mem::size_of::<BITMAPINFOHEADER>() + pixel_bytes;
        let hmem = GlobalAlloc(GMEM_MOVEABLE, total);
        if hmem.is_null() {
            CloseClipboard();
            return false;
        }
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            GlobalFree(hmem);
            CloseClipboard();
            return false;
        }

        let mut hdr: BITMAPINFOHEADER = std::mem::zeroed();
        hdr.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        hdr.biWidth = w;
        hdr.biHeight = h; // bottom-up, as most clipboard consumers expect
        hdr.biPlanes = 1;
        hdr.biBitCount = 32;
        hdr.biCompression = BI_RGB;
        hdr.biSizeImage = pixel_bytes as u32;
        std::ptr::write_unaligned(ptr as *mut BITMAPINFOHEADER, hdr);

        let dst = (ptr as *mut u8).add(std::mem::size_of::<BITMAPINFOHEADER>());
        let w_us = w as usize;
        for row in 0..(h as usize) {
            let src_row = &rgba[row * w_us * 4..(row + 1) * w_us * 4];
            // DIB rows are stored bottom-up.
            let dst_row = dst.add((h as usize - 1 - row) * w_us * 4);
            for col in 0..w_us {
                let s = &src_row[col * 4..col * 4 + 4];
                *dst_row.add(col * 4) = s[2];
                *dst_row.add(col * 4 + 1) = s[1];
                *dst_row.add(col * 4 + 2) = s[0];
                *dst_row.add(col * 4 + 3) = 255;
            }
        }

        GlobalUnlock(hmem);
        let ok = !SetClipboardData(CF_DIB as u32, hmem).is_null();
        if !ok {
            GlobalFree(hmem);
        }
        CloseClipboard();
        ok
    }
}

/// Put UTF-16 text on the clipboard as CF_UNICODETEXT (OCR results, etc.).
pub fn copy_text_to_clipboard(text: &str) -> bool {
    unsafe {
        let mut opened = false;
        for _ in 0..15 {
            if OpenClipboard(null_mut()) != 0 {
                opened = true;
                break;
            }
            sleep(Duration::from_millis(10));
        }
        if !opened {
            return false;
        }
        let _ = EmptyClipboard();
        let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = units.len() * 2;
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if hmem.is_null() {
            CloseClipboard();
            return false;
        }
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            GlobalFree(hmem);
            CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(units.as_ptr(), ptr as *mut u16, units.len());
        GlobalUnlock(hmem);
        let ok = !SetClipboardData(CF_UNICODETEXT as u32, hmem).is_null();
        if !ok {
            GlobalFree(hmem);
        }
        CloseClipboard();
        ok
    }
}

/// `Shot_20261221_215501.png` from local wall-clock time.
pub fn timestamp_name() -> String {
    unsafe {
        let mut st: SYSTEMTIME = std::mem::zeroed();
        GetLocalTime(&mut st);
        format!(
            "Shot_{:04}{:02}{:02}_{:02}{:02}{:02}",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
        )
    }
}

/// `12-21 22:31` from local wall-clock time (for history / menu labels).
pub fn short_clock() -> String {
    unsafe {
        let mut st: SYSTEMTIME = std::mem::zeroed();
        GetLocalTime(&mut st);
        format!(
            "{:02}-{:02} {:02}:{:02}",
            st.wMonth, st.wDay, st.wHour, st.wMinute
        )
    }
}

/// Write `pixmap` to an exact path, creating parent directories as needed.
pub fn save_png_to(pixmap: &Pixmap, path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {e}"))?;
        }
    }
    pixmap
        .save_png(path)
        .map_err(|e| format!("保存 PNG 失败: {e}"))
}

/// Write `pixmap` as PNG into `dir` with a timestamped, collision-free name.
pub fn save_png(pixmap: &Pixmap, dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("创建目录失败: {e}"))?;
    let stem = timestamp_name();
    let mut path = dir.join(format!("{stem}.png"));
    let mut n = 1;
    while path.exists() {
        path = dir.join(format!("{stem}_{n}.png"));
        n += 1;
    }
    pixmap
        .save_png(&path)
        .map_err(|e| format!("保存 PNG 失败: {e}"))?;
    Ok(path)
}
