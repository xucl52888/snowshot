//! Screen recording (video only, no audio): GDI region capture on a worker
//! thread → either BT.709 limited-range NV12 conversion → Media Foundation
//! SinkWriter (H.264 + MP4), or the built-in animated GIF encoder (`gif.rs`).
//! A floating control bar shows elapsed time and offers pause / finish /
//! cancel; a red 4px frame marks the captured region.
//!
//! Threading: the capture + encode loop runs on its own thread with COM MTA;
//! the UI thread only paints the bar, polls keys and receives the final result
//! over an mpsc channel.

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::{zeroed, ManuallyDrop};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use tiny_skia::Pixmap;
use windows::core::{GUID, HSTRING, Interface};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::{VARIANT, VARIANT_0_0, VARIANT_0_0_0, VT_UI4};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::{BeginPaint, CreateSolidBrush, EndPaint, HBRUSH, PAINTSTRUCT};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::Dialogs::{
    CommDlgExtendedError, GetSaveFileNameW, OFN_EXPLORER, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT,
    OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE, VK_RETURN};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::capture;
use crate::geom::IRect;
use crate::gif;
use crate::render;
use crate::theme;

pub const DEFAULT_FPS: u32 = 20;
pub const MIN_FPS: u32 = 5;
pub const MAX_FPS: u32 = 60;
/// Default frame rate for GIF recordings (GIF delays are 10ms quantised and
/// colour quantisation costs CPU per frame, so 10fps is a good default).
pub const DEFAULT_GIF_FPS: u32 = 10;
/// Upper bound for GIF frame rate (players clamp delays below 2cs anyway).
pub const MAX_GIF_FPS: u32 = 30;

/// Container written by the recorder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordFormat {
    /// H.264 + MP4 via Media Foundation.
    Mp4,
    /// Animated GIF via the built-in encoder (no audio, 256-colour palette).
    Gif,
}

impl RecordFormat {
    pub fn ext(self) -> &'static str {
        match self {
            RecordFormat::Mp4 => "mp4",
            RecordFormat::Gif => "gif",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            RecordFormat::Mp4 => "MP4",
            RecordFormat::Gif => "GIF",
        }
    }
}

/// Decide the recording container: an explicit request (tray "录制 GIF" or
/// `--gif` / `--format`) wins, otherwise the config default.
fn resolve_format(force: Option<RecordFormat>, run_gif: Option<bool>, cfg_format: &str) -> RecordFormat {
    if let Some(f) = force {
        return f;
    }
    if let Some(gif) = run_gif {
        return if gif { RecordFormat::Gif } else { RecordFormat::Mp4 };
    }
    if cfg_format.eq_ignore_ascii_case("gif") {
        RecordFormat::Gif
    } else {
        RecordFormat::Mp4
    }
}

/// Frame rate: explicit `--fps` first, then the format's configured default;
/// GIF recordings are capped at `MAX_GIF_FPS`.
fn resolve_fps(run_fps: Option<u32>, format: RecordFormat, cfg_gif_fps: u32) -> u32 {
    let default = match format {
        RecordFormat::Mp4 => DEFAULT_FPS,
        RecordFormat::Gif => {
            if (MIN_FPS..=MAX_GIF_FPS).contains(&cfg_gif_fps) {
                cfg_gif_fps
            } else {
                DEFAULT_GIF_FPS
            }
        }
    };
    let fps = run_fps.unwrap_or(default).clamp(MIN_FPS, MAX_FPS);
    match format {
        RecordFormat::Mp4 => fps,
        RecordFormat::Gif => fps.min(MAX_GIF_FPS),
    }
}

const BAR_W: i32 = 480;
const BAR_H: i32 = 44;
const EDGE: i32 = 4;
const TIMER_ID: usize = 1;
const TICK_MS: u32 = 50;

const BAR_CLASS: &str = "SnowShotRecordBar";
const EDGE_CLASS: &str = "SnowShotRecordEdge";

// ---------------------------------------------------------------------------
// Pure helpers (unit-tested, no Win32)
// ---------------------------------------------------------------------------

/// H.264 4:2:0 requires even dimensions; round the region down and bail out when
/// it becomes too small to be useful.
pub fn even_region(region: IRect) -> Option<IRect> {
    let w = region.w & !1;
    let h = region.h & !1;
    if w < 16 || h < 16 {
        return None;
    }
    Some(IRect::new(region.x, region.y, w, h))
}

/// Bitrate target for screen content: 0.30 bits per pixel per frame (text and
/// thin UI strokes need the headroom; 0.12 looked soft), clamped to
/// [2 Mbps, 50 Mbps].
pub fn default_bitrate(w: u32, h: u32, fps: u32) -> u32 {
    let raw = w as f64 * h as f64 * fps as f64 * 0.30;
    raw.clamp(2_000_000.0, 50_000_000.0) as u32
}

pub fn nv12_len(w: usize, h: usize) -> usize {
    w * h + (w / 2) * (h / 2) * 2
}

/// Convert an opaque RGBA frame to NV12 (Y plane followed by interleaved UV)
/// using BT.709 limited-range coefficients and 2x2 chroma averaging.
/// `w` and `h` must be even and `out.len() == nv12_len(w, h)`.
#[allow(dead_code)] // kept as the reference implementation for tests
pub fn rgba_to_nv12(rgba: &[u8], w: usize, h: usize, out: &mut [u8]) {
    let (cw, ch) = (w / 2, h / 2);
    debug_assert!(w % 2 == 0 && h % 2 == 0);
    debug_assert!(out.len() >= nv12_len(w, h));
    let (y_plane, uv_plane) = out.split_at_mut(w * h);

    for y in 0..h {
        let src = &rgba[y * w * 4..(y + 1) * w * 4];
        let dst = &mut y_plane[y * w..(y + 1) * w];
        for x in 0..w {
            let r = src[x * 4] as i32;
            let g = src[x * 4 + 1] as i32;
            let b = src[x * 4 + 2] as i32;
            // Y = 16 + (47R + 157G + 16B + 128) / 256
            let yy = ((47 * r + 157 * g + 16 * b + 128) >> 8) + 16;
            dst[x] = yy.clamp(0, 255) as u8;
        }
    }

    for cy in 0..ch {
        for cx in 0..cw {
            let mut su = 0i32;
            let mut sv = 0i32;
            for dy in 0..2 {
                let row = (cy * 2 + dy) * w * 4;
                for dx in 0..2 {
                    let i = row + (cx * 2 + dx) * 4;
                    let r = rgba[i] as i32;
                    let g = rgba[i + 1] as i32;
                    let b = rgba[i + 2] as i32;
                    su += -26 * r - 87 * g + 113 * b;
                    sv += 113 * r - 102 * g - 11 * b;
                }
            }
            // Average of 4 pixels then /256, rounded.
            let u = ((su + 512) >> 10) + 128;
            let v = ((sv + 512) >> 10) + 128;
            let i = (cy * cw + cx) * 2;
            uv_plane[i] = u.clamp(0, 255) as u8;
            uv_plane[i + 1] = v.clamp(0, 255) as u8;
        }
    }
}

/// Same as `rgba_to_nv12`, but reads 32bpp BGRA (GDI DIB order, alpha ignored)
/// so the recorder can convert straight from the capture surface without an
/// intermediate RGBA copy.
pub fn bgra_to_nv12(bgra: &[u8], w: usize, h: usize, out: &mut [u8]) {
    let (cw, ch) = (w / 2, h / 2);
    debug_assert!(w % 2 == 0 && h % 2 == 0);
    debug_assert!(out.len() >= nv12_len(w, h));
    let (y_plane, uv_plane) = out.split_at_mut(w * h);

    for y in 0..h {
        let src = &bgra[y * w * 4..(y + 1) * w * 4];
        let dst = &mut y_plane[y * w..(y + 1) * w];
        for x in 0..w {
            let b = src[x * 4] as i32;
            let g = src[x * 4 + 1] as i32;
            let r = src[x * 4 + 2] as i32;
            let yy = ((47 * r + 157 * g + 16 * b + 128) >> 8) + 16;
            dst[x] = yy.clamp(0, 255) as u8;
        }
    }

    for cy in 0..ch {
        for cx in 0..cw {
            let mut su = 0i32;
            let mut sv = 0i32;
            for dy in 0..2 {
                let row = (cy * 2 + dy) * w * 4;
                for dx in 0..2 {
                    let i = row + (cx * 2 + dx) * 4;
                    let b = bgra[i] as i32;
                    let g = bgra[i + 1] as i32;
                    let r = bgra[i + 2] as i32;
                    su += -26 * r - 87 * g + 113 * b;
                    sv += 113 * r - 102 * g - 11 * b;
                }
            }
            let u = ((su + 512) >> 10) + 128;
            let v = ((sv + 512) >> 10) + 128;
            let i = (cy * cw + cx) * 2;
            uv_plane[i] = u.clamp(0, 255) as u8;
            uv_plane[i + 1] = v.clamp(0, 255) as u8;
        }
    }
}

/// `mm:ss` label for the recording bar.
pub fn fmt_elapsed(ms: u64) -> String {
    let total = ms / 1000;
    format!("{:02}:{:02}", total / 60, total % 60)
}

/// Pause / finish / cancel button rectangles in bar client coordinates.
pub fn bar_buttons() -> (IRect, IRect, IRect) {
    let y = (BAR_H - 36) / 2;
    let cancel = IRect::new(BAR_W - 6 - 36, y, 36, 36);
    let finish = IRect::new(cancel.x - 4 - 36, y, 36, 36);
    let pause = IRect::new(finish.x - 4 - 36, y, 36, 36);
    (pause, finish, cancel)
}

// ---------------------------------------------------------------------------
// Worker: capture + Media Foundation encode
// ---------------------------------------------------------------------------

#[derive(Default)]
struct WorkerControl {
    stop: AtomicBool,
    cancel: AtomicBool,
    paused: AtomicBool,
}

struct WorkerResult {
    cancelled: bool,
    frames: u32,
    duration_ms: u64,
    bytes: u64,
    error: Option<String>,
    path: PathBuf,
    format: RecordFormat,
}

struct RecordSpec {
    region: IRect,
    fps: u32,
    output: PathBuf,
    max_secs: u32,
    bitrate: u32,
    /// Allow hardware MFTs; false keeps the Microsoft software H.264 encoder
    /// which gives noticeably crisper text at the same bitrate.
    prefer_hardware: bool,
    /// Constant QP (1-51) for the encoder; 0 disables constant QP.
    qp: u32,
    /// Output container / encoder (MP4 H.264 or animated GIF).
    format: RecordFormat,
}

/// Build a `VT_UI4` VARIANT for ICodecAPI::SetValue.
fn variant_u32(value: u32) -> VARIANT {
    let mut var = VARIANT::default();
    var.Anonymous.Anonymous = ManuallyDrop::new(VARIANT_0_0 {
        vt: VT_UI4,
        wReserved1: 0,
        wReserved2: 0,
        wReserved3: 0,
        Anonymous: VARIANT_0_0_0 { ulVal: value },
    });
    var
}

/// Tune the encoder MFT behind `stream` through ICodecAPI. Constant QP
/// (MinQP == MaxQP) keeps text crisp and stops encoders from dropping
/// "erase old content" residuals when a window is dragged; encoders that do
/// not accept QP bounds fall back to quality/VBR hints. Media-type attributes
/// (SetInputMediaType's parameter bag) are not honored by every encoder — the
/// ICodecAPI service is the documented path.
unsafe fn configure_codec(writer: &IMFSinkWriter, stream: u32, spec: &RecordSpec) {
    if spec.qp == 0 {
        crate::log("record: constant QP disabled (bitrate mode)");
        return;
    }
    let mut raw: *mut c_void = null_mut();
    if writer
        .GetServiceForStream(stream, &GUID::from_u128(0), &ICodecAPI::IID, &mut raw)
        .is_err()
        || raw.is_null()
    {
        crate::log("record: ICodecAPI unavailable on encoder");
        return;
    }
    let codec: ICodecAPI = ICodecAPI::from_raw(raw);
    let set = |api: &GUID, value: u32| -> bool {
        let var = variant_u32(value);
        codec.SetValue(api, &var).is_ok()
    };
    let qp = spec.qp.clamp(1, 51);
    // Bitrate fuse: CQP lets the bitrate float with content, so cap pathological
    // scenes (screen flashes, big gradients) at 8x the nominal target.
    let max_bps = ((spec.bitrate as u64) * 8).min(120_000_000) as u32;
    let _ = set(&CODECAPI_AVEncCommonQualityVsSpeed, 100);
    let _ = set(&CODECAPI_AVEncCommonMaxBitRate, max_bps);

    // Do NOT switch to quality rate-control mode before setting QP: on the
    // AMD AMF encoder that makes MinQP/MaxQP silently ignored. Set the QP
    // bounds directly — MinQP == MaxQP is constant QP.
    let min_ok = set(&CODECAPI_AVEncVideoMinQP, qp);
    let max_ok = set(&CODECAPI_AVEncVideoMaxQP, qp);
    if min_ok && max_ok {
        crate::log(&format!("record: constant QP={qp}"));
        return;
    }

    // Encoder rejected QP bounds (e.g. some software/older MFTs): fall back to
    // unconstrained VBR with 3x mean bitrate and a 1s VBV buffer so residual
    // updates (erasing old content) are coded instead of ghosting.
    crate::log("record: encoder rejected QP bounds, using VBR fallback");
    let _ = set(
        &CODECAPI_AVEncCommonRateControlMode,
        eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32,
    );
    let triple = ((spec.bitrate as u64) * 3).min(120_000_000) as u32;
    let _ = set(&CODECAPI_AVEncCommonMeanBitRate, triple);
    let _ = set(&CODECAPI_AVEncCommonBufferSize, triple);
}

fn werr<E: std::fmt::Display>(e: E) -> String {
    format!("{e}")
}

fn open_writer(
    spec: &RecordSpec,
    w: u32,
    h: u32,
) -> Result<(IMFSinkWriter, u32), String> {
    unsafe {
        // Allow hardware MFTs by default: on screen content the hardware
        // encoder produced ~2 dB better luma PSNR than the Microsoft software
        // encoder at the same bitrate. Config `record_encoder: "software"` or
        // `--encoder software` keeps the topology on software MFTs only.
        let mut attrs: Option<IMFAttributes> = None;
        if spec.prefer_hardware && MFCreateAttributes(&mut attrs, 1).is_ok() {
            if let Some(a) = attrs.as_ref() {
                let _ = a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
            }
        }
        let url = HSTRING::from(spec.output.to_string_lossy().as_ref());
        let writer = MFCreateSinkWriterFromURL(&url, None::<&IMFByteStream>, attrs.as_ref())
            .map_err(|e| format!("无法创建 MP4 写入器: {e}"))?;

        // Encoded output: H.264 video, fixed frame rate. High profile (8x8
        // transform, better in-loop filtering) and a 2 second GOP.
        let out_type = MFCreateMediaType().map_err(|e| format!("MFCreateMediaType: {e}"))?;
        let oa: IMFAttributes = out_type.cast().map_err(|e| format!("cast: {e}"))?;
        oa.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(werr)?;
        oa.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(werr)?;
        oa.SetUINT32(&MF_MT_AVG_BITRATE, spec.bitrate).map_err(werr)?;
        oa.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(werr)?;
        oa.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64).map_err(werr)?;
        oa.SetUINT64(&MF_MT_FRAME_RATE, ((spec.fps as u64) << 32) | 1).map_err(werr)?;
        oa.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1).map_err(werr)?;
        oa.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)
            .map_err(werr)?;
        // Keyframe every ~2 seconds keeps seeking responsive and limits drift.
        let _ = oa.SetUINT32(&MF_MT_MAX_KEYFRAME_SPACING, (spec.fps * 2).max(1));
        let stream = match writer.AddStream(&out_type) {
            Ok(s) => s,
            Err(_) => {
                // Some encoders only accept Main profile: retry before failing.
                oa.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32)
                    .map_err(werr)?;
                writer
                    .AddStream(&out_type)
                    .map_err(|e| format!("AddStream 失败: {e}"))?
            }
        };

        // Raw input: NV12 frames produced by `rgba_to_nv12`.
        let in_type = MFCreateMediaType().map_err(|e| format!("MFCreateMediaType: {e}"))?;
        let ia: IMFAttributes = in_type.cast().map_err(|e| format!("cast: {e}"))?;
        ia.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(werr)?;
        ia.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(werr)?;
        ia.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(werr)?;
        ia.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64).map_err(werr)?;
        ia.SetUINT64(&MF_MT_FRAME_RATE, ((spec.fps as u64) << 32) | 1).map_err(werr)?;
        ia.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1).map_err(werr)?;
        writer
            .SetInputMediaType(stream, &in_type, None::<&IMFAttributes>)
            .map_err(|e| format!("编码器不接受 NV12 输入: {e}"))?;
        configure_codec(&writer, stream, spec);
        writer
            .BeginWriting()
            .map_err(|e| format!("BeginWriting 失败: {e}"))?;
        Ok((writer, stream))
    }
}

unsafe fn write_nv12(
    writer: &IMFSinkWriter,
    stream: u32,
    nv12: &[u8],
    pts: i64,
    dur: i64,
) -> Result<(), String> {
    let buffer = MFCreateMemoryBuffer(nv12.len() as u32).map_err(|e| format!("MFCreateMemoryBuffer: {e}"))?;
    let mut ptr: *mut u8 = null_mut();
    buffer
        .Lock(&mut ptr, None, None)
        .map_err(|e| format!("buffer lock: {e}"))?;
    std::ptr::copy_nonoverlapping(nv12.as_ptr(), ptr, nv12.len());
    buffer.Unlock().map_err(|e| format!("buffer unlock: {e}"))?;
    buffer
        .SetCurrentLength(nv12.len() as u32)
        .map_err(|e| format!("SetCurrentLength: {e}"))?;
    let sample = MFCreateSample().map_err(|e| format!("MFCreateSample: {e}"))?;
    sample.AddBuffer(&buffer).map_err(|e| format!("AddBuffer: {e}"))?;
    sample.SetSampleTime(pts).map_err(|e| format!("SetSampleTime: {e}"))?;
    sample
        .SetSampleDuration(dur)
        .map_err(|e| format!("SetSampleDuration: {e}"))?;
    writer
        .WriteSample(stream, &sample)
        .map_err(|e| format!("WriteSample: {e}"))?;
    Ok(())
}

struct ComGuard(bool);
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Media Foundation needs an explicit MFStartup/MFShutdown pair per thread.
struct MfGuard;
impl Drop for MfGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

const MF_VERSION: u32 = 0x0002_0070; // MF_SDK_VERSION (2) << 16 | MF_API_VERSION (0x70)

fn worker_inner(spec: &RecordSpec, ctl: &WorkerControl) -> Result<u32, String> {
    if spec.format == RecordFormat::Gif {
        return gif_worker(spec, ctl);
    }
    let com = ComGuard(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() });
    let _ = &com;
    unsafe {
        MFStartup(MF_VERSION, MFSTARTUP_FULL).map_err(|e| format!("Media Foundation 初始化失败: {e}"))?;
    }
    let _mf = MfGuard;

    let w = spec.region.w as usize;
    let h = spec.region.h as usize;
    let (writer, stream) = open_writer(spec, w as u32, h as u32)?;

    let fps = spec.fps as i64;
    let frame_dur = (10_000_000i64 / fps).max(1); // 100ns units
    let pts_of = |slot: i64| -> i64 { ((slot as i128 * 10_000_000) / fps as i128) as i64 };

    let mut cap = capture::CaptureSurface::new(w as i32, h as i32)?;
    let mut nv12 = vec![0u8; nv12_len(w, h)];
    let mut prev_nv12 = vec![0u8; nv12_len(w, h)];
    let mut have_prev = false;
    let mut frames: u32 = 0;
    let mut next_slot: i64 = 0;
    let mut fails: u32 = 0;
    // Pacing diagnostics: repeated frames mean capture+encode fell behind.
    let mut dup_frames: u32 = 0;
    let mut max_late_slots: i64 = 0;
    let mut captures: u32 = 0;
    let mut us_cap: u128 = 0;
    let mut us_conv: u128 = 0;
    let mut us_write: u128 = 0;

    let start = Instant::now();
    let mut paused_total = Duration::ZERO;
    let mut pause_since: Option<Instant> = None;

    loop {
        if ctl.cancel.load(Ordering::Relaxed) || ctl.stop.load(Ordering::Relaxed) {
            break;
        }
        if ctl.paused.load(Ordering::Relaxed) {
            if pause_since.is_none() {
                pause_since = Some(Instant::now());
            }
            std::thread::sleep(Duration::from_millis(15));
            continue;
        }
        if let Some(ps) = pause_since.take() {
            paused_total += ps.elapsed();
        }
        let active = start.elapsed().saturating_sub(paused_total);
        if spec.max_secs > 0 && active.as_secs_f64() >= spec.max_secs as f64 {
            break;
        }

        let elapsed_ns = active.as_nanos() as i128;
        let due_slot = (elapsed_ns * fps as i128 / 1_000_000_000) as i64;
        if due_slot < next_slot {
            // Sleep until the next slot is due, waking regularly to poll flags.
            let due_ns = next_slot as i128 * 1_000_000_000 / fps as i128;
            let wait_ns = (due_ns - elapsed_ns).max(0) as u64;
            std::thread::sleep(Duration::from_nanos(wait_ns.min(40_000_000)));
            continue;
        }

        let r = spec.region;
        let t_cap = Instant::now();
        if let Err(e) = cap.grab(r.x, r.y) {
            fails += 1;
            if fails >= 8 {
                return Err(format!("抓屏失败: {e}"));
            }
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }
        fails = 0;
        captures += 1;
        us_cap += t_cap.elapsed().as_micros();

        // Convert straight from the DIB section (BGRA) before the pacing
        // logic so the borrow of `cap` ends here.
        let t_conv = Instant::now();
        bgra_to_nv12(cap.bytes(), w, h, &mut nv12);
        us_conv += t_conv.elapsed().as_micros();

        // Keep constant frame rate: if capture fell behind, repeat the previous
        // frame for the missed slots (capped to 2 seconds of catch-up per tick).
        // The very first frame always gets slot 0 so timestamps start at zero.
        let target_slot = if have_prev {
            due_slot.min(next_slot + fps * 2)
        } else {
            0
        };
        if due_slot - target_slot > max_late_slots {
            max_late_slots = due_slot - target_slot;
        }
        if have_prev {
            for s in next_slot..target_slot {
                unsafe {
                    write_nv12(&writer, stream, &prev_nv12, pts_of(s), frame_dur)?;
                }
                frames += 1;
                dup_frames += 1;
            }
        }

        let t_write = Instant::now();
        unsafe {
            write_nv12(&writer, stream, &nv12, pts_of(target_slot), frame_dur)?;
        }
        us_write += t_write.elapsed().as_micros();
        frames += 1;
        next_slot = target_slot + 1;
        std::mem::swap(&mut nv12, &mut prev_nv12);
        have_prev = true;
    }

    let c = captures.max(1) as u128;
    crate::log(&format!(
        "record pacing: frames={frames} captures={captures} dupes={dup_frames} max_late_slots={max_late_slots} avg_ms cap={:.1} conv={:.1} write={:.1}",
        us_cap as f64 / c as f64 / 1000.0,
        us_conv as f64 / c as f64 / 1000.0,
        us_write as f64 / c as f64 / 1000.0,
    ));
    if ctl.cancel.load(Ordering::Relaxed) {
        // Leave the partial file for the UI thread to delete after `writer` drops.
        drop(writer);
        return Ok(frames);
    }
    unsafe {
        writer
            .Finalize()
            .map_err(|e| format!("写入 MP4 收尾失败: {e}"))?;
    }
    drop(writer);
    Ok(frames)
}

/// GIF branch of the recorder: same capture pacing / pause / duration logic as
/// the MP4 worker, but frames go straight into the built-in GIF encoder
/// (BGRA DIB → RGBA via `render::swap_rb` → diff + palette + LZW). No COM or
/// Media Foundation is initialised on this path.
fn gif_worker(spec: &RecordSpec, ctl: &WorkerControl) -> Result<u32, String> {
    let w = spec.region.w as usize;
    let h = spec.region.h as usize;
    let fps = spec.fps.max(1) as i64;
    // Slot time in centiseconds (GIF delay unit), rounded to nearest.
    let cs_of = |slot: i64| -> u32 { ((slot as i128 * 100 + fps as i128 / 2) / fps as i128) as u32 };
    let mut writer = gif::create(&spec.output, w, h)?;
    let mut cap = capture::CaptureSurface::new(w as i32, h as i32)?;
    let mut frame = vec![0u8; w * h * 4];
    let mut have_prev = false;
    let mut frames: u32 = 0;
    let mut next_slot: i64 = 0;
    let mut fails: u32 = 0;
    let mut captures: u32 = 0;
    let mut images: u32 = 0;
    let mut us_cap: u128 = 0;
    let mut us_enc: u128 = 0;

    let start = Instant::now();
    let mut paused_total = Duration::ZERO;
    let mut pause_since: Option<Instant> = None;

    loop {
        if ctl.cancel.load(Ordering::Relaxed) || ctl.stop.load(Ordering::Relaxed) {
            break;
        }
        if ctl.paused.load(Ordering::Relaxed) {
            if pause_since.is_none() {
                pause_since = Some(Instant::now());
            }
            std::thread::sleep(Duration::from_millis(15));
            continue;
        }
        if let Some(ps) = pause_since.take() {
            paused_total += ps.elapsed();
        }
        let active = start.elapsed().saturating_sub(paused_total);
        if spec.max_secs > 0 && active.as_secs_f64() >= spec.max_secs as f64 {
            break;
        }

        let elapsed_ns = active.as_nanos() as i128;
        let due_slot = (elapsed_ns * fps as i128 / 1_000_000_000) as i64;
        if due_slot < next_slot {
            let due_ns = next_slot as i128 * 1_000_000_000 / fps as i128;
            let wait_ns = (due_ns - elapsed_ns).max(0) as u64;
            std::thread::sleep(Duration::from_nanos(wait_ns.min(40_000_000)));
            continue;
        }

        let r = spec.region;
        let t_cap = Instant::now();
        if let Err(e) = cap.grab(r.x, r.y) {
            fails += 1;
            if fails >= 8 {
                return Err(format!("抓屏失败: {e}"));
            }
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }
        fails = 0;
        captures += 1;
        us_cap += t_cap.elapsed().as_micros();

        // DIB is BGRA; swap R/B (AVX2/SSE2) into the RGBA frame the GIF
        // encoder diffs against its previous frame.
        render::swap_rb(cap.bytes(), &mut frame);

        // Same constant-rate policy as MP4: missed slots repeat the previous
        // picture (the open GIF frame simply lasts longer).
        let target_slot = if have_prev {
            due_slot.min(next_slot + fps * 2)
        } else {
            0
        };
        for s in next_slot..target_slot {
            writer.hold(cs_of(s));
            frames += 1;
        }
        let t_enc = Instant::now();
        if writer.add_frame(&frame, cs_of(target_slot))? {
            images += 1;
        }
        us_enc += t_enc.elapsed().as_micros();
        frames += 1;
        next_slot = target_slot + 1;
        have_prev = true;
    }

    let c = captures.max(1) as u128;
    crate::log(&format!(
        "gif pacing: frames={frames} captures={captures} images={images} avg_ms cap={:.1} enc={:.1}",
        us_cap as f64 / c as f64 / 1000.0,
        us_enc as f64 / c as f64 / 1000.0,
    ));
    if ctl.cancel.load(Ordering::Relaxed) {
        // Leave the partial file for the UI thread to delete.
        drop(writer);
        return Ok(frames);
    }
    let end_cs = cs_of(frames as i64);
    writer.finish(end_cs)?;
    Ok(frames)
}

fn worker_entry(spec: RecordSpec, ctl: Arc<WorkerControl>, tx: Sender<WorkerResult>) {
    let path = spec.output.clone();
    let fps = spec.fps.max(1);
    let format = spec.format;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| worker_inner(&spec, &ctl)));
    let cancelled = ctl.cancel.load(Ordering::Relaxed);
    let res = match result {
        Ok(Ok(frames)) => {
            let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let error = if frames == 0 && !cancelled {
                Some("没有捕获到任何帧".to_string())
            } else {
                None
            };
            let duration_ms = (frames as u64 * 1000 + fps as u64 / 2) / fps as u64;
            WorkerResult {
                cancelled,
                frames,
                duration_ms,
                bytes,
                error,
                path: path.clone(),
                format,
            }
        }
        Ok(Err(e)) => WorkerResult {
            cancelled,
            frames: 0,
            duration_ms: 0,
            bytes: 0,
            error: Some(e),
            path: path.clone(),
            format,
        },
        Err(_) => WorkerResult {
            cancelled,
            frames: 0,
            duration_ms: 0,
            bytes: 0,
            error: Some("录制线程异常退出".to_string()),
            path: path.clone(),
            format,
        },
    };
    let _ = tx.send(res);
}

// ---------------------------------------------------------------------------
// Control bar session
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
        // Recording frame: red brush, COLORREF 0x00RRGGBB -> RGB(235,70,60).
        let brush: HBRUSH = CreateSolidBrush(235 | (70 << 8) | (60 << 16));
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

struct RecordSession {
    bar: HWND,
    edges: [HWND; 4],
    output: PathBuf,
    format: RecordFormat,
    max_secs: u32,
    start: Instant,
    paused_total: Duration,
    pause_since: Option<Instant>,
    paused: bool,
    stopping: bool,
    tick: u64,
    hover: Option<usize>,
    hover_amt: [f32; 3],
    ui_last: Instant,
    frame: Pixmap,
    present: Vec<u8>,
    /// UI scale of the control bar (physical pixels per 96-DPI logical pixel).
    scale: f32,
    btn_pause: IRect,
    btn_finish: IRect,
    btn_cancel: IRect,
    ctl: Arc<WorkerControl>,
    rx: Receiver<WorkerResult>,
}

thread_local! {
    static RECORD: RefCell<Option<RecordSession>> = const { RefCell::new(None) };
}

pub fn is_active() -> bool {
    RECORD.with(|c| c.borrow().is_some())
}

fn cursor_pos(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam & 0xFFFF) as u16 as i16 as i32;
    let y = ((lparam >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x, y)
}

impl RecordSession {
    /// Physical mouse coordinates -> logical bar coordinates.
    fn logical_pt(&self, x: i32, y: i32) -> (i32, i32) {
        if (self.scale - 1.0).abs() < 0.001 {
            (x, y)
        } else {
            ((x as f32 / self.scale).round() as i32, (y as f32 / self.scale).round() as i32)
        }
    }
}

fn active_ms(s: &RecordSession) -> u64 {
    let now_pause = s.pause_since.map(|t| t.elapsed()).unwrap_or_default();
    s.start
        .elapsed()
        .saturating_sub(s.paused_total)
        .saturating_sub(now_pause)
        .as_millis() as u64
}

fn redraw_bar(s: &mut RecordSession) {
    // Everything below draws in 96-DPI logical coordinates; the draw guard maps
    // them onto the scaled frame (BAR_W x BAR_H logical, scaled physical).
    render::with_draw_scale(s.scale, || redraw_bar_scaled(s));
    crate::overlay::present_pixmap(s.bar, &s.frame, &mut s.present);
}

fn redraw_bar_scaled(s: &mut RecordSession) {
    let (bw, bh) = (BAR_W as f32, BAR_H as f32);
    // Flat SnowAir-style bar: solid dark fill + hairline border, no shadow.
    render::fill_rect(&mut s.frame, 0.0, 0.0, bw, bh, theme::SURFACE);
    // Recording underline: red while capturing, amber while paused.
    let underline = if s.stopping {
        [255, 255, 255, 0]
    } else if s.paused {
        theme::alpha_over(theme::WARNING, 0.55)
    } else {
        theme::alpha_over(theme::DANGER, 0.62)
    };
    if underline[3] > 0 {
        render::fill_round_rect(&mut s.frame, 14.0, bh - 2.8, bw - 28.0, 1.6, 0.8, underline);
    }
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

    let elapsed = active_ms(s);
    // Status dot: smoothly breathing red while recording, amber when paused,
    // muted while saving.
    if s.stopping {
        render::fill_circle(&mut s.frame, 18.0, 22.0, 4.0, theme::TEXT_MUTED);
    } else if s.paused {
        render::fill_circle(&mut s.frame, 18.0, 22.0, 4.0, theme::WARNING);
    } else {
        let g = theme::pulse(elapsed as f32, 1200.0);
        render::fill_circle(
            &mut s.frame,
            18.0,
            22.0,
            5.4 + 3.6 * g,
            theme::alpha_over(theme::DANGER, 0.24 * (1.0 - 0.55 * g)),
        );
        render::fill_circle(
            &mut s.frame,
            18.0,
            22.0,
            4.0,
            theme::mix(theme::DANGER, theme::DANGER_BRIGHT, g * 0.8),
        );
    }

    // Typography: quiet label + semibold value.
    let (label, value, value_color) = if s.stopping {
        (
            "正在保存…".to_string(),
            fmt_elapsed(elapsed),
            theme::TEXT_MUTED,
        )
    } else if s.paused {
        (
            "已暂停 · 按 ▶ 继续".to_string(),
            fmt_elapsed(elapsed),
            theme::WARNING,
        )
    } else if s.max_secs > 0 {
        (
            s.format.label().to_string() + " 录制中",
            format!(
                "{} / {}",
                fmt_elapsed(elapsed),
                fmt_elapsed(s.max_secs as u64 * 1000)
            ),
            theme::TEXT_PRIMARY,
        )
    } else {
        (
            s.format.label().to_string() + " 录制中",
            fmt_elapsed(elapsed),
            theme::TEXT_PRIMARY,
        )
    };
    let limit = (s.btn_pause.x - 32 - 10).max(20);
    let lw = render::draw_text_clipped(
        &mut s.frame,
        &label,
        13.0,
        400,
        32,
        22,
        limit,
        theme::TEXT_SECONDARY,
    );
    if lw > 0 {
        render::draw_text_clipped(
            &mut s.frame,
            &value,
            13.5,
            600,
            32 + lw + 8,
            22,
            (limit - lw - 8).max(0),
            value_color,
        );
    }

    // Buttons: pause/resume (0), finish (1), cancel (2).
    for idx in 0..3usize {
        let rect = match idx {
            0 => s.btn_pause,
            1 => s.btn_finish,
            _ => s.btn_cancel,
        };
        let hot = s.hover_amt[idx].clamp(0.0, 1.0);
        let cx = rect.x as f32 + rect.w as f32 / 2.0;
        let cy = rect.y as f32 + rect.h as f32 / 2.0;
        match idx {
            0 => {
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
                if s.paused {
                    render::draw_play_icon(
                        &mut s.frame,
                        cx + 1.0,
                        cy,
                        theme::mix(theme::ACCENT, theme::ACCENT_BRIGHT, hot),
                        0.86,
                    );
                } else {
                    render::draw_pause_icon(
                        &mut s.frame,
                        cx,
                        cy,
                        theme::mix(theme::TEXT_PRIMARY, [255, 255, 255, 255], hot),
                        0.86,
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
fn ease_hover(s: &mut RecordSession, dt_ms: f32) -> bool {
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

fn request_finish(s: &mut RecordSession) {
    if s.stopping {
        return;
    }
    s.stopping = true;
    s.ctl.stop.store(true, Ordering::SeqCst);
    redraw_bar(s);
}

fn request_cancel(s: &mut RecordSession) {
    if s.stopping {
        return;
    }
    s.stopping = true;
    s.ctl.cancel.store(true, Ordering::SeqCst);
    redraw_bar(s);
}

fn toggle_pause(s: &mut RecordSession) {
    if s.stopping {
        return;
    }
    s.paused = !s.paused;
    s.ctl.paused.store(s.paused, Ordering::SeqCst);
    if s.paused {
        s.pause_since = Some(Instant::now());
    } else if let Some(ps) = s.pause_since.take() {
        s.paused_total += ps.elapsed();
    }
    redraw_bar(s);
}

fn on_tick(s: &mut RecordSession, done: &mut Option<WorkerResult>) -> bool {
    s.tick += 1;
    let ui_now = Instant::now();
    let dt_ms = ui_now.duration_since(s.ui_last).as_secs_f32() * 1000.0;
    s.ui_last = ui_now;
    ease_hover(s, dt_ms);
    if !s.stopping {
        unsafe {
            if (GetAsyncKeyState(VK_ESCAPE as i32) as u16 & 0x8001) != 0 {
                request_cancel(s);
            } else if (GetAsyncKeyState(VK_RETURN as i32) as u16 & 0x8001) != 0 {
                request_finish(s);
            }
        }
    }
    match s.rx.try_recv() {
        Ok(res) => {
            *done = Some(res);
            return true;
        }
        Err(mpsc::TryRecvError::Disconnected) => {
            *done = Some(WorkerResult {
                cancelled: false,
                frames: 0,
                duration_ms: 0,
                bytes: 0,
                error: Some("录制线程意外退出".to_string()),
                path: s.output.clone(),
                format: s.format,
            });
            return true;
        }
        Err(mpsc::TryRecvError::Empty) => {}
    }
    redraw_bar(s);
    false
}

fn end_session(res: WorkerResult) {
    let Some(s) = RECORD.with(|c| c.borrow_mut().take()) else {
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
    if res.cancelled {
        let _ = std::fs::remove_file(&res.path);
        crate::log(&format!("record cancelled ({})", res.path.display()));
        crate::cli_finished(crate::cli::EXIT_CANCELLED);
        return;
    }
    if let Some(err) = res.error {
        let _ = std::fs::remove_file(&res.path);
        crate::log(&format!("record failed: {err}"));
        if run.cli {
            eprintln!("snowshot: {err}");
        } else {
            crate::show_error(&format!("录屏失败：{err}"));
        }
        crate::cli_finished(crate::cli::EXIT_FAILED);
        return;
    }
    let secs = res.duration_ms as f64 / 1000.0;
    // Tray / GUI recordings: ask the user where to keep the finished file.
    let prompt_save = !run.cli && run.output.is_none();
    let final_path = if prompt_save {
        let cfg = crate::CONFIG.get().cloned().unwrap_or_default();
        let dir = cfg.resolve_save_dir();
        let _ = std::fs::create_dir_all(&dir);
        let name = res
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| {
                format!(
                    "Record_{}.{}",
                    capture::timestamp_name(),
                    res.format.ext()
                )
            });
        let picked = ask_save_path(crate::controller_hwnd(), &dir, &name, res.format);
        let cancelled = picked.is_none();
        let dest = picked.unwrap_or_else(|| unique_destination(&dir, &name));
        crate::log(&format!(
            "record: saving to {} ({})",
            dest.display(),
            if cancelled { "dialog cancelled, default folder" } else { "chosen by user" }
        ));
        match move_recording(&res.path, &dest) {
            Ok(()) => dest,
            Err(e) => {
                crate::log(&format!("record: move failed: {e}"));
                if !run.cli {
                    crate::show_error(&format!(
                        "保存录屏失败：{e}\n文件仍保留在：{}",
                        res.path.display()
                    ));
                }
                res.path.clone()
            }
        }
    } else {
        res.path.clone()
    };
    crate::log(&format!(
        "record done {} frames {} ms {:.1} KB format={} path={}",
        res.frames,
        res.duration_ms,
        res.bytes as f64 / 1024.0,
        res.format.label(),
        final_path.display()
    ));
    if !run.cli {
        let title = if res.format == RecordFormat::Gif {
            "SnowShot GIF 录制完成"
        } else {
            "SnowShot 录屏完成"
        };
        crate::tray_notify(
            title,
            &format!(
                "{}（{:.1} 秒，{:.1} MB）",
                final_path.display(),
                secs,
                res.bytes as f64 / 1048576.0
            ),
        );
    }
    crate::cli_finished(crate::cli::EXIT_OK);
}

/// Modal "save recording as" dialog with the configured screenshot folder as
/// the starting directory. Returns `None` when the user cancels.
fn ask_save_path(
    owner: HWND,
    default_dir: &Path,
    file_name: &str,
    format: RecordFormat,
) -> Option<PathBuf> {
    // Hand the dialog a full initial path: with only a bare file name the
    // Vista-style dialog may ignore lpstrInitialDir and fall back to Desktop.
    let full_s = default_dir
        .join(file_name)
        .to_string_lossy()
        .replace('/', "\\");
    let mut file: Vec<u16> = full_s.encode_utf16().collect();
    file.resize(1024, 0);
    let filter_s = match format {
        RecordFormat::Gif => "GIF 图片\0*.gif\0所有文件\0*.*\0\0",
        RecordFormat::Mp4 => "MP4 视频\0*.mp4\0所有文件\0*.*\0\0",
    };
    let filter: Vec<u16> = filter_s.encode_utf16().collect();
    let title = wide("保存录屏");
    let dir_s = default_dir.to_string_lossy().replace('/', "\\");
    let dir_w = wide(&dir_s);
    let ext = wide(format.ext());
    let mut ofn: OPENFILENAMEW = unsafe { zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = owner;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.nFilterIndex = 1;
    ofn.lpstrFile = file.as_mut_ptr();
    ofn.nMaxFile = file.len() as u32;
    ofn.lpstrInitialDir = dir_w.as_ptr();
    ofn.lpstrTitle = title.as_ptr();
    ofn.lpstrDefExt = ext.as_ptr();
    ofn.Flags = OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_EXPLORER | OFN_NOCHANGEDIR;
    if unsafe { GetSaveFileNameW(&mut ofn) } == 0 {
        let err = unsafe { CommDlgExtendedError() };
        if err != 0 {
            crate::log(&format!("record: save dialog failed, CommDlgExtendedError=0x{err:08X}"));
        }
        return None;
    }
    let end = file.iter().position(|&u| u == 0).unwrap_or(0);
    let mut path = PathBuf::from(String::from_utf16_lossy(&file[..end]));
    if path.extension().is_none() {
        path.set_extension(format.ext());
    }
    Some(path)
}

/// Move the finished recording to `dst`, creating parents and falling back to
/// copy + delete when `rename` fails (cross-volume or existing target).
fn move_recording(src: &Path, dst: &Path) -> std::io::Result<()> {
    if src == dst {
        return Ok(());
    }
    if let Some(parent) = dst.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    if std::fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    std::fs::copy(src, dst)?;
    let _ = std::fs::remove_file(src);
    Ok(())
}

/// First non-existing path for `name` inside `dir` (`name`, `stem_2`, …).
fn unique_destination(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let base = Path::new(name);
    let stem = base.file_stem().and_then(|s| s.to_str()).unwrap_or("Record");
    let ext = base.extension().and_then(|s| s.to_str()).unwrap_or("mp4");
    for n in 2..=9999 {
        let cand = dir.join(format!("{stem}_{n}.{ext}"));
        if !cand.exists() {
            return cand;
        }
    }
    first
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
    let mut done: Option<WorkerResult> = None;
    RECORD.with(|cell| {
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
                let hover = if s.btn_pause.contains(x, y) {
                    Some(0)
                } else if s.btn_finish.contains(x, y) {
                    Some(1)
                } else if s.btn_cancel.contains(x, y) {
                    Some(2)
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
                if s.btn_pause.contains(x, y) {
                    toggle_pause(s);
                } else if s.btn_finish.contains(x, y) {
                    request_finish(s);
                } else if s.btn_cancel.contains(x, y) {
                    request_cancel(s);
                }
            }
            WM_RBUTTONUP | WM_CLOSE => {
                request_cancel(s);
            }
            WM_TIMER => {
                if wparam == TIMER_ID {
                    on_tick(s, &mut done);
                }
            }
            _ => {}
        }
    });
    if let Some(res) = done {
        end_session(res);
        return 0;
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Start recording the given screen region (virtual-screen pixels).
/// `force_format` overrides the CLI/config choice (tray "录制 GIF" entry).
pub fn start(region: IRect, force_format: Option<RecordFormat>) {
    if is_active() {
        crate::log("record: already active");
        return;
    }
    let Some(region) = even_region(region) else {
        crate::log("record: region too small");
        crate::cli_finished(crate::cli::EXIT_FAILED);
        return;
    };
    let run = crate::run_opts();
    let cfg = crate::CONFIG.get().cloned().unwrap_or_default();
    let format = resolve_format(force_format, run.gif, &cfg.record_format);
    let fps = resolve_fps(run.fps, format, cfg.record_gif_fps);
    let auto_name = format!(
        "Record_{}.{}",
        capture::timestamp_name().replacen("Shot_", "", 1),
        format.ext()
    );
    // Tray / GUI recordings are written to a temporary working file first and
    // moved to the location the user picks in the save dialog after stopping.
    // CLI invocations (and an explicit --output) keep their deterministic path.
    let prompt_save = !run.cli && run.output.is_none();
    let output = match run.output.clone() {
        Some(p) => p,
        None if prompt_save => std::env::temp_dir().join("SnowShot").join(&auto_name),
        None => cfg.resolve_save_dir().join(&auto_name),
    };
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                let msg = format!("创建输出目录失败: {e}");
                crate::log(&format!("record: {msg}"));
                if run.cli {
                    eprintln!("snowshot: {msg}");
                } else {
                    crate::show_error(&msg);
                }
                crate::cli_finished(crate::cli::EXIT_FAILED);
                return;
            }
        }
    }
    // Overwrite semantics: remove any previous file at the target path first.
    if output.is_file() {
        let _ = std::fs::remove_file(&output);
    }

    register_classes();
    let (btn_pause, btn_finish, btn_cancel) = bar_buttons();
    // Control bar follows the display DPI like the overlay toolbar.
    let scale = crate::render::default_ui_scale();
    let sc = |v: i32| (v as f32 * scale).round() as i32;
    let (bar_w, bar_h) = (sc(BAR_W).max(1), sc(BAR_H).max(1));
    let edge = sc(EDGE).max(2);

    // Place the bar outside the recorded region whenever possible.
    let scr = capture::virtual_screen();
    let mut bx = region.x + (region.w - bar_w) / 2;
    let by;
    if region.bottom() + sc(12) + bar_h <= scr.y + scr.h {
        by = region.bottom() + sc(12);
    } else if region.y - sc(12) - bar_h >= scr.y {
        by = region.y - sc(12) - bar_h;
    } else {
        by = (region.y + sc(10)).clamp(scr.y, (scr.y + scr.h - bar_h).max(scr.y));
        bx = (region.x + sc(10)).clamp(scr.x, (scr.x + scr.w - bar_w).max(scr.x));
    }
    bx = bx.clamp(scr.x, (scr.x + scr.w - bar_w).max(scr.x));
    let by = by.clamp(scr.y, (scr.y + scr.h - bar_h).max(scr.y));

    let Some(frame) = Pixmap::new(bar_w as u32, bar_h as u32) else {
        crate::cli_finished(crate::cli::EXIT_FAILED);
        return;
    };

    let prefer_hardware = match run.encoder.as_deref() {
        Some(e) => e == "auto",
        None => cfg.record_encoder == "auto",
    };
    let spec_bitrate = default_bitrate(region.w as u32, region.h as u32, fps);
    let qp = run.qp.unwrap_or(cfg.record_qp).min(51);
    let ctl = Arc::new(WorkerControl::default());
    let (tx, rx) = mpsc::channel::<WorkerResult>();
    let spec = RecordSpec {
        region,
        fps,
        output: output.clone(),
        max_secs: run.record_secs,
        bitrate: spec_bitrate,
        prefer_hardware,
        qp,
        format,
    };
    let ctl_worker = Arc::clone(&ctl);
    std::thread::spawn(move || worker_entry(spec, ctl_worker, tx));

    unsafe {
        let hinstance = GetModuleHandleW(null_mut());
        let rects = [
            IRect::new(region.x - edge, region.y - edge, region.w + edge * 2, edge),
            IRect::new(region.x - edge, region.bottom(), region.w + edge * 2, edge),
            IRect::new(region.x - edge, region.y, edge, region.h),
            IRect::new(region.right(), region.y, edge, region.h),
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
        let title = wide("SnowShot Record");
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
            ctl.cancel.store(true, Ordering::SeqCst);
            crate::log("record: failed to create control bar");
            crate::cli_finished(crate::cli::EXIT_FAILED);
            return;
        }
        let session = RecordSession {
            bar,
            edges,
            output: output.clone(),
            format,
            max_secs: run.record_secs,
            start: Instant::now(),
            paused_total: Duration::ZERO,
            pause_since: None,
            paused: false,
            stopping: false,
            tick: 0,
            hover: None,
            hover_amt: [0.0; 3],
            ui_last: Instant::now(),
            frame,
            present: Vec::new(),
            scale,
            btn_pause,
            btn_finish,
            btn_cancel,
            ctl,
            rx,
        };
        RECORD.with(|c| *c.borrow_mut() = Some(session));
        SetWindowPos(bar, HWND_TOPMOST, bx, by, bar_w, bar_h, SWP_SHOWWINDOW | SWP_NOACTIVATE);
        // Clear stale key taps from the selection step, then start the UI timer.
        let _ = GetAsyncKeyState(VK_RETURN as i32);
        let _ = GetAsyncKeyState(VK_ESCAPE as i32);
        SetTimer(bar, TIMER_ID, TICK_MS, None);
    }
    RECORD.with(|c| {
        if let Some(s) = c.borrow_mut().as_mut() {
            redraw_bar(s);
        }
    });
    crate::log(&format!(
        "record start region {}x{} at ({},{}) format={} fps={} max_secs={} bitrate={} qp={} encoder={} out={}",
        region.w,
        region.h,
        region.x,
        region.y,
        format.label(),
        fps,
        run.record_secs,
        spec_bitrate,
        qp,
        if prefer_hardware { "auto" } else { "software" },
        output.display()
    ));
}

/// Cancel an active recording and wait (pumping messages) until the worker has
/// stopped, so the tray process can exit cleanly without leaving a partial file.
pub fn shutdown() {
    if !is_active() {
        return;
    }
    if let Some(ctl) = RECORD.with(|c| c.borrow().as_ref().map(|s| Arc::clone(&s.ctl))) {
        ctl.cancel.store(true, Ordering::SeqCst);
    }
    let deadline = Instant::now() + Duration::from_secs(4);
    unsafe {
        let mut msg: MSG = zeroed();
        while Instant::now() < deadline && is_active() {
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }
    if let Some(s) = RECORD.with(|c| c.borrow_mut().take()) {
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
        let _ = std::fs::remove_file(&s.output);
        crate::log("record: forced shutdown, partial file removed");
    }
}

/// Window handle of the active control bar (used by e2e drivers via FindWindow).
#[allow(dead_code)]
pub fn bar_window() -> HWND {
    RECORD.with(|c| c.borrow().as_ref().map(|s| s.bar).unwrap_or(null_mut()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn even_region_rounds_down_and_rejects_tiny() {
        let r = IRect::new(10, 20, 501, 301);
        assert_eq!(even_region(r), Some(IRect::new(10, 20, 500, 300)));
        assert_eq!(even_region(IRect::new(0, 0, 500, 300)), Some(IRect::new(0, 0, 500, 300)));
        assert_eq!(even_region(IRect::new(0, 0, 15, 300)), None);
        assert_eq!(even_region(IRect::new(0, 0, 300, 15)), None);
        // 17 rounds down to 16, which is still acceptable
        assert_eq!(even_region(IRect::new(0, 0, 300, 17)), Some(IRect::new(0, 0, 300, 16)));
        assert_eq!(even_region(IRect::new(0, 0, 500, 450)), Some(IRect::new(0, 0, 500, 450)));
    }

    #[test]
    fn bitrate_is_clamped_and_scales_with_area_and_fps() {
        assert_eq!(default_bitrate(100, 100, 10), 2_000_000);
        let hd = default_bitrate(1920, 1080, 30);
        assert!((15_000_000..22_000_000).contains(&hd), "hd={hd}");
        assert_eq!(default_bitrate(8000, 4000, 60), 50_000_000);
        assert!(default_bitrate(800, 600, 30) > default_bitrate(800, 600, 15));
    }

    #[test]
    fn bgra_to_nv12_matches_rgba_to_nv12() {
        let (w, h) = (8usize, 6usize);
        let mut rgba = vec![0u8; w * h * 4];
        for (i, px) in rgba.chunks_exact_mut(4).enumerate() {
            px[0] = (i * 7 % 256) as u8;
            px[1] = (i * 13 % 256) as u8;
            px[2] = (i * 29 % 256) as u8;
            px[3] = 255;
        }
        let mut out_rgba = vec![0u8; nv12_len(w, h)];
        rgba_to_nv12(&rgba, w, h, &mut out_rgba);
        let mut bgra = rgba.clone();
        for px in bgra.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        let mut out_bgra = vec![0u8; nv12_len(w, h)];
        bgra_to_nv12(&bgra, w, h, &mut out_bgra);
        assert_eq!(out_rgba, out_bgra);
    }

    #[test]
    fn nv12_layout_and_known_colors() {
        let (w, h) = (4usize, 2usize);
        assert_eq!(nv12_len(w, h), w * h + (w / 2) * (h / 2) * 2);
        let mut out = vec![0u8; nv12_len(w, h)];
        let mut img = vec![0u8; w * h * 4];

        // white -> Y 235, U/V 128
        for px in img.chunks_exact_mut(4) {
            px.copy_from_slice(&[255, 255, 255, 255]);
        }
        rgba_to_nv12(&img, w, h, &mut out);
        for &y in &out[..w * h] {
            assert_eq!(y, 235);
        }
        for &uv in &out[w * h..] {
            assert_eq!(uv, 128);
        }

        // black -> Y 16, U/V 128
        for px in img.chunks_exact_mut(4) {
            px.copy_from_slice(&[0, 0, 0, 255]);
        }
        rgba_to_nv12(&img, w, h, &mut out);
        for &y in &out[..w * h] {
            assert_eq!(y, 16);
        }
        for &uv in &out[w * h..] {
            assert_eq!(uv, 128);
        }

        // pure red -> Y 63, U 102, V ~241 (BT.709 limited)
        for px in img.chunks_exact_mut(4) {
            px.copy_from_slice(&[255, 0, 0, 255]);
        }
        rgba_to_nv12(&img, w, h, &mut out);
        assert_eq!(out[0], 63);
        assert_eq!(out[w * h], 102);
        assert_eq!(out[w * h + 1], 241);

        // pure blue -> Y 32, U 241, V 117 (integer approximations of 240 / 117.7)
        for px in img.chunks_exact_mut(4) {
            px.copy_from_slice(&[0, 0, 255, 255]);
        }
        rgba_to_nv12(&img, w, h, &mut out);
        assert_eq!(out[0], 32);
        assert_eq!(out[w * h], 241);
        assert_eq!(out[w * h + 1], 117);
    }

    #[test]
    fn chroma_is_averaged_over_2x2_blocks() {
        // 2x2 block: two red / two blue pixels.
        let (w, h) = (2usize, 2usize);
        let img = vec![
            255, 0, 0, 255, 0, 0, 255, 255, // row 0: red, blue
            0, 0, 255, 255, 255, 0, 0, 255, // row 1: blue, red
        ];
        let mut out = vec![0u8; nv12_len(w, h)];
        rgba_to_nv12(&img, w, h, &mut out);
        // Per-pixel U: red 102, blue 241 -> average 171; V: red 241, blue 117 -> average 179
        assert_eq!(out[4], 171);
        assert_eq!(out[5], 179);
    }

    #[test]
    fn elapsed_formatting() {
        assert_eq!(fmt_elapsed(0), "00:00");
        assert_eq!(fmt_elapsed(999), "00:00");
        assert_eq!(fmt_elapsed(7_000), "00:07");
        assert_eq!(fmt_elapsed(65_000), "01:05");
        assert_eq!(fmt_elapsed(3_600_000), "60:00");
        assert_eq!(fmt_elapsed(59_999), "00:59");
    }

    #[test]
    fn recording_move_and_unique_destination() {
        let dir = std::env::temp_dir().join(format!("snowshot_rec_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src.mp4");
        std::fs::write(&src, b"video-bytes").unwrap();
        let dst = dir.join("sub").join("out.mp4");
        move_recording(&src, &dst).unwrap();
        assert!(!src.exists());
        assert_eq!(std::fs::read(&dst).unwrap(), b"video-bytes");
        // Moving onto an existing file replaces it (the save dialog already
        // confirmed the overwrite).
        let src2 = dir.join("src2.mp4");
        std::fs::write(&src2, b"new").unwrap();
        move_recording(&src2, &dst).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"new");
        // Cancel fallback never clobbers an existing recording.
        assert_eq!(unique_destination(&dir, "out.mp4"), dir.join("out.mp4"));
        std::fs::write(dir.join("out.mp4"), b"x").unwrap();
        assert_eq!(unique_destination(&dir, "out.mp4"), dir.join("out_2.mp4"));
        std::fs::write(dir.join("out_2.mp4"), b"x").unwrap();
        assert_eq!(unique_destination(&dir, "out.mp4"), dir.join("out_3.mp4"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_resolution_precedence() {
        // Tray "录制 GIF" overrides everything.
        assert_eq!(resolve_format(Some(RecordFormat::Gif), Some(false), "mp4"), RecordFormat::Gif);
        assert_eq!(resolve_format(Some(RecordFormat::Mp4), Some(true), "gif"), RecordFormat::Mp4);
        // CLI flag overrides config.
        assert_eq!(resolve_format(None, Some(true), "mp4"), RecordFormat::Gif);
        assert_eq!(resolve_format(None, Some(false), "gif"), RecordFormat::Mp4);
        // Config decides when nothing is forced; unknown values mean MP4.
        assert_eq!(resolve_format(None, None, "gif"), RecordFormat::Gif);
        assert_eq!(resolve_format(None, None, "GIF"), RecordFormat::Gif);
        assert_eq!(resolve_format(None, None, "mp4"), RecordFormat::Mp4);
        assert_eq!(resolve_format(None, None, "bogus"), RecordFormat::Mp4);
        assert_eq!(RecordFormat::Gif.ext(), "gif");
        assert_eq!(RecordFormat::Mp4.ext(), "mp4");
    }

    #[test]
    fn fps_defaults_and_gif_cap() {
        assert_eq!(resolve_fps(None, RecordFormat::Mp4, 10), DEFAULT_FPS);
        assert_eq!(resolve_fps(None, RecordFormat::Gif, 10), DEFAULT_GIF_FPS);
        assert_eq!(resolve_fps(None, RecordFormat::Gif, 15), 15);
        assert_eq!(resolve_fps(Some(24), RecordFormat::Gif, 10), 24);
        // GIF is capped at 30fps, explicit higher values included.
        assert_eq!(resolve_fps(Some(60), RecordFormat::Gif, 10), MAX_GIF_FPS);
        assert_eq!(resolve_fps(None, RecordFormat::Gif, 99), DEFAULT_GIF_FPS);
        assert_eq!(resolve_fps(Some(60), RecordFormat::Mp4, 10), 60);
        // Config out-of-range values fall back to the default.
        assert_eq!(resolve_fps(None, RecordFormat::Gif, 1), DEFAULT_GIF_FPS);
    }

    #[test]
    fn bar_buttons_layout() {
        let (pause, finish, cancel) = bar_buttons();
        assert!(pause.x >= 0);
        assert!(pause.right() < finish.x);
        assert!(finish.right() < cancel.x);
        assert_eq!(cancel.right(), BAR_W - 6);
        assert_eq!(pause.y, finish.y);
        assert_eq!(finish.w, 36);
        // The status text area must remain usable.
        assert!(pause.x >= 200, "pause button leaves {}px for text", pause.x);
    }
}
