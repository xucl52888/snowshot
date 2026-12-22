//! Decode one frame of an MP4 with Media Foundation's SourceReader and save it
//! as PNG. Used to verify recorded videos are valid and contain the expected
//! picture.
//!   cargo run --example mp4_frame -- in.mp4 out.png [frame_index]

use std::ptr::null_mut;

use tiny_skia::Pixmap;
use windows::core::{HSTRING, Interface};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

fn werr<E: std::fmt::Display>(e: E) -> String {
    format!("{e}")
}

unsafe fn decode(path: &str, want: usize) -> Result<(u32, u32, i64, Vec<u8>), String> {
    let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path), None::<&IMFAttributes>)
        .map_err(|e| format!("open: {e}"))?;
    let rgb = MFCreateMediaType().map_err(werr)?;
    let a: IMFAttributes = rgb.cast().map_err(werr)?;
    a.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(werr)?;
    a.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(werr)?;
    reader
        .SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &rgb)
        .map_err(|e| format!("SetCurrentMediaType: {e}"))?;

    let cur = reader
        .GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32)
        .map_err(werr)?;
    let ca: IMFAttributes = cur.cast().map_err(werr)?;
    let fs = ca.GetUINT64(&MF_MT_FRAME_SIZE).map_err(werr)?;
    let (w, h) = ((fs >> 32) as u32, (fs & 0xFFFF_FFFF) as u32);
    let stride_attr = ca.GetUINT32(&MF_MT_DEFAULT_STRIDE).ok();

    let mut idx = 0usize;
    loop {
        let mut flags: u32 = 0;
        let mut ts: i64 = 0;
        let mut sample: Option<IMFSample> = None;
        reader
            .ReadSample(
                MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                0,
                None,
                Some(&mut flags),
                Some(&mut ts),
                Some(&mut sample),
            )
            .map_err(|e| format!("ReadSample: {e}"))?;
        if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
            return Err(format!("end of stream at frame {idx} (wanted {want})"));
        }
        let Some(sample) = sample else {
            continue;
        };
        if idx == want {
            let buf = sample.GetBufferByIndex(0).map_err(werr)?;
            let mut ptr: *mut u8 = null_mut();
            let mut len: u32 = 0;
            buf.Lock(&mut ptr, None, Some(&mut len)).map_err(werr)?;
            let raw = std::slice::from_raw_parts(ptr, len as usize);
            // NV12 (limited range): Y plane followed by interleaved UV.
            let (wf, hf) = (w as usize, h as usize);
            // The decoder may hand back an aligned NV12 surface (e.g. 512x304 for a
            // 500x300 frame) regardless of MF_MT_DEFAULT_STRIDE. Recover the real
            // stride / plane height from the buffer length: len = stride * plane_h * 3/2.
            let l12 = raw.len() * 2 / 3;
            let mut stride = wf;
            let mut plane_h = hf;
            let mut found = false;
            for align in [64usize, 32, 16, 8, 4, 2] {
                let cand = (wf + align - 1) / align * align;
                if l12 % cand == 0 {
                    let ph = l12 / cand;
                    if ph >= hf && ph - hf < 64 {
                        stride = cand;
                        plane_h = ph;
                        found = true;
                        break;
                    }
                }
            }
            if !found {
                let _ = stride_attr;
            }
            if std::env::var("MP4_FRAME_DEBUG").is_ok() {
                eprintln!("len={} stride={stride} plane_h={plane_h} found={found}", raw.len());
            }
            let uv_off = stride * plane_h;
            let uv_stride = stride;
            let mut rgba = vec![0u8; wf * hf * 4];
            for y in 0..hf {
                let yrow = &raw[y * stride..y * stride + wf];
                let uvrow = &raw[uv_off + (y / 2) * uv_stride..uv_off + (y / 2) * uv_stride + wf];
                for x in 0..wf {
                    let yv = (yrow[x] as f32 - 16.0) * (255.0 / 219.0);
                    let u = uvrow[(x / 2) * 2] as f32 - 128.0;
                    let v = uvrow[(x / 2) * 2 + 1] as f32 - 128.0;
                    let r = yv + 1.5748 * v;
                    let g = yv - 0.1873 * u - 0.4681 * v;
                    let b = yv + 1.8556 * u;
                    let i = (y * wf + x) * 4;
                    rgba[i] = r.clamp(0.0, 255.0) as u8;
                    rgba[i + 1] = g.clamp(0.0, 255.0) as u8;
                    rgba[i + 2] = b.clamp(0.0, 255.0) as u8;
                    rgba[i + 3] = 255;
                }
            }
            let _ = buf.Unlock();
            return Ok((w, h, ts, rgba));
        }
        idx += 1;
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("usage: mp4_frame in.mp4 out.png [frame_index]");
        std::process::exit(1);
    }
    let want: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(0);
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        // MF_VERSION = MF_SDK_VERSION(2) << 16 | MF_API_VERSION(0x70)
        if let Err(e) = MFStartup(0x0002_0070, MFSTARTUP_FULL) {
            eprintln!("MFStartup failed: {e}");
            std::process::exit(2);
        }
    }
    match unsafe { decode(&args[0], want) } {
        Ok((w, h, ts, rgba)) => {
            let pix = Pixmap::from_vec(rgba.clone(), tiny_skia::IntSize::from_wh(w, h).unwrap()).unwrap();
            pix.save_png(&args[1]).expect("save png");
            // quick fingerprint: average RGB
            let n = (w * h) as u64;
            let (mut r, mut g, mut b) = (0u64, 0u64, 0u64);
            for px in rgba.chunks_exact(4) {
                r += px[0] as u64;
                g += px[1] as u64;
                b += px[2] as u64;
            }
            println!(
                "decoded frame {want}: {w}x{h} pts={ts} avg=({},{},{})",
                r / n,
                g / n,
                b / n
            );
        }
        Err(e) => {
            eprintln!("decode failed: {e}");
            std::process::exit(3);
        }
    }
    unsafe {
        let _ = MFShutdown();
        CoUninitialize();
    }
}
