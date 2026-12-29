//! Minimal dependency-free animated GIF89a encoder for screen recordings.
//!
//! Design goals: streaming (only the previous RGBA frame is kept), small files
//! for screen content and exact timing.
//! - Every encoded frame carries a local colour table built with median cut
//!   from the pixels that changed (up to 256 colours for the first frame, 255
//!   when the frame needs a transparent index).
//! - Frames are diffed against the previous RGBA frame; only the bounding box
//!   of changed pixels is encoded and unchanged pixels inside that box become
//!   transparent (disposal = 1, "do not dispose"), so a moving cursor only
//!   re-encodes its small changed area.
//! - Timing is tracked in centiseconds: an encoded frame is buffered until the
//!   next change (or `finish`) tells us how long it was displayed, so the sum
//!   of all GIF delays matches the recording duration exactly.
//! - LZW compression uses a fixed open-addressing hash table (8192 slots) and
//!   writes standard sub-blocks of at most 255 bytes.
//!
//! Pure logic, no Win32, unit-tested (including a small test-only GIF/LZW
//! decoder that checks round-trips and the final byte stream).

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

const MAX_COLORS_FULL: usize = 256;
const MAX_COLORS_DIFF: usize = 255;
const LZW_MAX_CODES: u16 = 4096;
const LZW_HASH_SIZE: usize = 8192;
/// Pixels sampled for the palette before quantization (reservoir sampling).
const SAMPLE_MAX: usize = 16384;
/// Number of 5-bit-per-channel histogram bins.
const HIST_BINS: usize = 32768;

struct Pending {
    start_cs: u32,
    transparent: Option<u8>,
    body: Vec<u8>,
}

/// Streaming animated-GIF writer. Feed RGBA frames with their slot timestamps
/// (`centiseconds` since the start), call `hold` for repeated slots when
/// capture falls behind, then `finish` with the end time.
pub struct GifWriter {
    out: BufWriter<File>,
    w: usize,
    h: usize,
    /// RGBA pixels of the previous submitted frame.
    prev: Vec<u8>,
    have_prev: bool,
    last_cs: u32,
    pending: Option<Pending>,
    // scratch buffers reused across frames
    body: Vec<u8>,
    indices: Vec<u8>,
    mask: Vec<u8>,
    lut: Vec<u16>,
    samples: Vec<[u8; 3]>,
}

/// Create a GIF file and write the header, logical screen descriptor and the
/// NETSCAPE2.0 extension requesting infinite looping.
pub fn create(path: &Path, w: usize, h: usize) -> Result<GifWriter, String> {
    if w == 0 || h == 0 || w > 65535 || h > 65535 {
        return Err("GIF 尺寸无效".into());
    }
    let file = File::create(path).map_err(|e| format!("无法创建 GIF 文件: {e}"))?;
    let mut out = BufWriter::new(file);
    let mut head = Vec::with_capacity(40);
    head.extend_from_slice(b"GIF89a");
    head.extend_from_slice(&(w as u16).to_le_bytes());
    head.extend_from_slice(&(h as u16).to_le_bytes());
    head.push(0x00); // no global colour table
    head.push(0); // background colour index
    head.push(0); // pixel aspect ratio
    // Application extension: NETSCAPE2.0, loop count 0 = forever.
    head.extend_from_slice(&[0x21, 0xFF, 0x0B]);
    head.extend_from_slice(b"NETSCAPE2.0");
    head.extend_from_slice(&[0x03, 0x01, 0x00, 0x00, 0x00]);
    out.write_all(&head).map_err(io_err)?;
    Ok(GifWriter {
        out,
        w,
        h,
        prev: vec![0u8; w * h * 4],
        have_prev: false,
        last_cs: 0,
        pending: None,
        body: Vec::new(),
        indices: Vec::new(),
        mask: Vec::new(),
        lut: vec![u16::MAX; HIST_BINS],
        samples: Vec::with_capacity(SAMPLE_MAX),
    })
}

impl GifWriter {
    /// Submit one RGBA frame captured at `slot_cs` centiseconds. Returns
    /// `true` when a new image was encoded, `false` when the frame was
    /// identical to the previous one (only its display time was extended).
    pub fn add_frame(&mut self, rgba: &[u8], slot_cs: u32) -> Result<bool, String> {
        if rgba.len() != self.w * self.h * 4 {
            return Err("GIF 帧尺寸不匹配".into());
        }
        let slot_cs = slot_cs.max(self.last_cs);
        let bbox = if self.have_prev {
            diff_bbox(&self.prev, rgba, self.w, self.h)
        } else {
            Some((0, 0, self.w, self.h))
        };
        let Some((bx, by, bw, bh)) = bbox else {
            // Nothing changed: the open frame simply stays on screen longer.
            self.last_cs = slot_cs;
            return Ok(false);
        };

        self.flush_pending(slot_cs)?;
        self.last_cs = slot_cs;

        let transparent = self.have_prev;
        let max_colors = if transparent {
            MAX_COLORS_DIFF
        } else {
            MAX_COLORS_FULL
        };

        // ---- Pass 1: change mask (for diff frames) + palette samples ----
        self.samples.clear();
        let mut rng: u32 = 0x9E37_79B9;
        let mut seen: usize = 0;
        if transparent {
            self.mask.clear();
            self.mask.reserve(bw * bh);
            for y in by..by + bh {
                let row = &rgba[y * self.w * 4..(y + 1) * self.w * 4];
                let prow = &self.prev[y * self.w * 4..(y + 1) * self.w * 4];
                for x in bx..bx + bw {
                    let i = x * 4;
                    let changed = row[i] != prow[i] || row[i + 1] != prow[i + 1] || row[i + 2] != prow[i + 2];
                    self.mask.push(changed as u8);
                    if changed {
                        seen += 1;
                        let px = [row[i], row[i + 1], row[i + 2]];
                        if seen <= SAMPLE_MAX {
                            self.samples.push(px);
                        } else {
                            rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                            let j = ((rng >> 8) as usize) % seen;
                            if j < SAMPLE_MAX {
                                self.samples[j] = px;
                            }
                        }
                    }
                }
            }
        } else {
            for y in by..by + bh {
                let row = &rgba[y * self.w * 4..(y + 1) * self.w * 4];
                for x in bx..bx + bw {
                    let i = x * 4;
                    seen += 1;
                    let px = [row[i], row[i + 1], row[i + 2]];
                    if seen <= SAMPLE_MAX {
                        self.samples.push(px);
                    } else {
                        rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        let j = ((rng >> 8) as usize) % seen;
                        if j < SAMPLE_MAX {
                            self.samples[j] = px;
                        }
                    }
                }
            }
        }
        if self.samples.is_empty() {
            return Ok(false);
        }

        // ---- Palette + colour lookup table ----
        let palette = build_palette(&self.samples, max_colors);
        if palette.is_empty() {
            return Ok(false);
        }
        self.lut.fill(u16::MAX);
        let trans_idx = palette.len() as u8;

        // ---- Pass 2: quantize the changed region to palette indices ----
        self.indices.clear();
        self.indices.reserve(bw * bh);
        {
            let lut = &mut self.lut;
            let indices = &mut self.indices;
            let mask = &self.mask;
            for y in 0..bh {
                let row = &rgba[(by + y) * self.w * 4..];
                for x in 0..bw {
                    if transparent && mask[y * bw + x] == 0 {
                        indices.push(trans_idx);
                        continue;
                    }
                    let i = (bx + x) * 4;
                    let (r, g, b) = (row[i], row[i + 1], row[i + 2]);
                    let key = (((r as usize) >> 3) << 10)
                        | (((g as usize) >> 3) << 5)
                        | ((b as usize) >> 3);
                    let mut v = lut[key];
                    if v == u16::MAX {
                        v = nearest(&palette, [r, g, b]);
                        lut[key] = v;
                    }
                    indices.push(v as u8);
                }
            }
        }

        // ---- Assemble image descriptor + local colour table + LZW data ----
        self.body.clear();
        let required = palette.len() + usize::from(transparent);
        let table_size = required.next_power_of_two().max(2);
        let exp = table_size.trailing_zeros() as u8;
        let mut hdr = Vec::with_capacity(10 + table_size * 3);
        hdr.push(0x2C);
        hdr.extend_from_slice(&(bx as u16).to_le_bytes());
        hdr.extend_from_slice(&(by as u16).to_le_bytes());
        hdr.extend_from_slice(&(bw as u16).to_le_bytes());
        hdr.extend_from_slice(&(bh as u16).to_le_bytes());
        hdr.push(0x80 | (exp - 1)); // local colour table present
        for c in &palette {
            hdr.extend_from_slice(c);
        }
        for _ in palette.len()..table_size {
            hdr.extend_from_slice(&[0, 0, 0]);
        }
        self.body.extend_from_slice(&hdr);
        lzw_encode(&self.indices, exp.max(2), &mut self.body);

        // ---- Update the previous-frame snapshot (only the changed box) ----
        for y in by..by + bh {
            let row = y * self.w * 4;
            let a = row + bx * 4;
            let b = row + (bx + bw) * 4;
            self.prev[a..b].copy_from_slice(&rgba[a..b]);
        }
        self.have_prev = true;

        let body = std::mem::take(&mut self.body);
        self.pending = Some(Pending {
            start_cs: slot_cs,
            transparent: if transparent { Some(trans_idx) } else { None },
            body,
        });
        Ok(true)
    }

    /// Advance the timeline for a slot without submitting pixels (used when
    /// capture fell behind and the previous frame is repeated).
    pub fn hold(&mut self, slot_cs: u32) {
        self.last_cs = self.last_cs.max(slot_cs);
    }

    /// Finish the stream: the last buffered frame lasts until `end_cs`.
    pub fn finish(mut self, end_cs: u32) -> Result<(), String> {
        let end = end_cs.max(self.last_cs);
        self.flush_pending(end)?;
        self.out.write_all(&[0x3B]).map_err(io_err)?;
        self.out.flush().map_err(io_err)?;
        Ok(())
    }

    fn flush_pending(&mut self, next_cs: u32) -> Result<(), String> {
        let Some(p) = self.pending.take() else {
            return Ok(());
        };
        let delay = next_cs.saturating_sub(p.start_cs).clamp(1, 0xFFFF) as u16;
        let packed = (1u8 << 2) | u8::from(p.transparent.is_some()); // disposal = 1
        let hdr = [
            0x21,
            0xF9,
            0x04,
            packed,
            (delay & 0xFF) as u8,
            (delay >> 8) as u8,
            p.transparent.unwrap_or(0),
            0x00,
        ];
        self.out.write_all(&hdr).map_err(io_err)?;
        self.out.write_all(&p.body).map_err(io_err)?;
        Ok(())
    }
}

fn io_err(e: std::io::Error) -> String {
    format!("写入 GIF 失败: {e}")
}

/// Bounding box `(x, y, w, h)` of pixels that differ between two RGBA frames,
/// or `None` when they are identical. Rows compare with a fast byte-equality
/// check before scanning pixel by pixel.
fn diff_bbox(prev: &[u8], cur: &[u8], w: usize, h: usize) -> Option<(usize, usize, usize, usize)> {
    let stride = w * 4;
    let (mut min_x, mut min_y, mut max_x, mut max_y) =
        (usize::MAX, usize::MAX, 0usize, 0usize);
    for y in 0..h {
        let a = &prev[y * stride..(y + 1) * stride];
        let b = &cur[y * stride..(y + 1) * stride];
        if a == b {
            continue;
        }
        let mut x0 = 0usize;
        while x0 + 4 <= stride && a[x0..x0 + 4] == b[x0..x0 + 4] {
            x0 += 4;
        }
        let mut x1 = stride;
        while x1 >= x0 + 4 && a[x1 - 4..x1] == b[x1 - 4..x1] {
            x1 -= 4;
        }
        let fx = x0 / 4;
        let lx = x1 / 4;
        min_x = min_x.min(fx);
        max_x = max_x.max(lx);
        min_y = min_y.min(y);
        max_y = max_y.max(y + 1);
    }
    if min_y == usize::MAX {
        None
    } else {
        Some((min_x, min_y, max_x - min_x, max_y - min_y))
    }
}

/// Build a palette of at most `max_colors` colours with median cut over a 5-bit
/// RGB histogram of the sampled pixels. Weighted averages recover the true
/// colour inside each histogram bin.
fn build_palette(samples: &[[u8; 3]], max_colors: usize) -> Vec<[u8; 3]> {
    let mut hist = vec![[0u32; 4]; HIST_BINS];
    for p in samples {
        let bin = (((p[0] as usize) >> 3) << 10) | (((p[1] as usize) >> 3) << 5) | ((p[2] as usize) >> 3);
        let h = &mut hist[bin];
        h[0] += p[0] as u32;
        h[1] += p[1] as u32;
        h[2] += p[2] as u32;
        h[3] += 1;
    }
    let mut entries: Vec<Entry> = Vec::new();
    for h in &hist {
        if h[3] == 0 {
            continue;
        }
        let c = h[3] as u64;
        entries.push(Entry {
            rgb: [
                ((h[0] as u64 + c / 2) / c) as u8,
                ((h[1] as u64 + c / 2) / c) as u8,
                ((h[2] as u64 + c / 2) / c) as u8,
            ],
            weight: h[3],
        });
    }
    median_cut(&mut entries, max_colors)
}

#[derive(Clone, Copy)]
struct Entry {
    rgb: [u8; 3],
    weight: u32,
}

/// Classic median cut: repeatedly split the box with the largest weighted
/// colour range at its weighted median.
fn median_cut(entries: &mut [Entry], max_colors: usize) -> Vec<[u8; 3]> {
    if entries.is_empty() || max_colors == 0 {
        return Vec::new();
    }
    let mut boxes: Vec<(usize, usize)> = vec![(0, entries.len())];
    while boxes.len() < max_colors {
        let mut best: Option<(usize, u64, usize)> = None;
        for (bi, &(lo, hi)) in boxes.iter().enumerate() {
            if hi - lo < 2 {
                continue;
            }
            let (mut mn, mut mx) = ([255u8; 3], [0u8; 3]);
            let mut weight = 0u64;
            for e in &entries[lo..hi] {
                for k in 0..3 {
                    mn[k] = mn[k].min(e.rgb[k]);
                    mx[k] = mx[k].max(e.rgb[k]);
                }
                weight += e.weight as u64;
            }
            let mut ch = 0usize;
            let mut range = 0u8;
            for k in 0..3 {
                let d = mx[k] - mn[k];
                if d > range {
                    range = d;
                    ch = k;
                }
            }
            if range == 0 {
                continue;
            }
            let score = range as u64 * weight;
            if best.map(|(_, s, _)| score > s).unwrap_or(true) {
                best = Some((bi, score, ch));
            }
        }
        let Some((bi, _, ch)) = best else {
            break; // every box is a single colour
        };
        let (lo, hi) = boxes[bi];
        entries[lo..hi].sort_unstable_by_key(|e| e.rgb[ch]);
        let total: u64 = entries[lo..hi].iter().map(|e| e.weight as u64).sum();
        let mut acc = 0u64;
        let mut cut = lo + (hi - lo) / 2;
        for i in lo..hi - 1 {
            acc += entries[i].weight as u64;
            if acc * 2 >= total {
                cut = i + 1;
                break;
            }
        }
        let cut = cut.clamp(lo + 1, hi - 1);
        boxes[bi] = (lo, cut);
        boxes.push((cut, hi));
    }
    let mut palette = Vec::with_capacity(boxes.len());
    for (lo, hi) in boxes {
        let (mut r, mut g, mut b, mut w) = (0u64, 0u64, 0u64, 0u64);
        for e in &entries[lo..hi] {
            let ew = e.weight as u64;
            r += e.rgb[0] as u64 * ew;
            g += e.rgb[1] as u64 * ew;
            b += e.rgb[2] as u64 * ew;
            w += ew;
        }
        if w > 0 {
            palette.push([
                ((r + w / 2) / w) as u8,
                ((g + w / 2) / w) as u8,
                ((b + w / 2) / w) as u8,
            ]);
        }
    }
    palette
}

/// Nearest palette entry by squared RGB distance (exact match short-circuits).
fn nearest(palette: &[[u8; 3]], p: [u8; 3]) -> u16 {
    let mut best = 0u16;
    let mut best_d = u32::MAX;
    for (i, c) in palette.iter().enumerate() {
        let dr = p[0] as i32 - c[0] as i32;
        let dg = p[1] as i32 - c[1] as i32;
        let db = p[2] as i32 - c[2] as i32;
        let d = (dr * dr + dg * dg + db * db) as u32;
        if d < best_d {
            best_d = d;
            best = i as u16;
            if d == 0 {
                break;
            }
        }
    }
    best
}

/// GIF LZW encoder: appends the minimum code size byte followed by sub-blocks
/// (each ≤ 255 bytes) and the zero block terminator.
fn lzw_encode(indices: &[u8], min_code_size: u8, out: &mut Vec<u8>) {
    out.push(min_code_size);
    let clear = 1u16 << min_code_size;
    let end = clear + 1;
    let mut code_size = min_code_size + 1;
    let mut next = end + 1;
    let mut keys = vec![0u32; LZW_HASH_SIZE];
    let mut vals = vec![0u16; LZW_HASH_SIZE];
    let mut bw = BlockBits::new(out);
    bw.write(clear, code_size);
    if indices.is_empty() {
        bw.write(end, code_size);
        bw.finish();
        return;
    }
    let mut prefix = indices[0] as u16;
    for &b in &indices[1..] {
        let key = ((prefix as u32) << 8) | b as u32;
        let mut slot = (key.wrapping_mul(2_654_435_761) >> 19) as usize & (LZW_HASH_SIZE - 1);
        loop {
            let k = keys[slot];
            if k == 0 {
                bw.write(prefix, code_size);
                if next < LZW_MAX_CODES {
                    keys[slot] = key + 1;
                    vals[slot] = next;
                    next += 1;
                    // The decoder's table lags one code behind, so it widens
                    // when its next free code reaches 2^bits; mirror that here
                    // by widening after the free code passes 2^bits.
                    if next > (1u16 << code_size) && code_size < 12 {
                        code_size += 1;
                    }
                } else {
                    // Dictionary full: reset and keep going.
                    bw.write(clear, code_size);
                    keys.fill(0);
                    next = end + 1;
                    code_size = min_code_size + 1;
                }
                prefix = b as u16;
                break;
            }
            if k == key + 1 {
                prefix = vals[slot];
                break;
            }
            slot = (slot + 1) & (LZW_HASH_SIZE - 1);
        }
    }
    bw.write(prefix, code_size);
    bw.write(end, code_size);
    bw.finish();
}

/// LSB-first variable-width bit packer that emits GIF sub-blocks.
struct BlockBits<'a> {
    out: &'a mut Vec<u8>,
    block: [u8; 255],
    blen: usize,
    bitbuf: u32,
    bitcnt: u32,
}

impl<'a> BlockBits<'a> {
    fn new(out: &'a mut Vec<u8>) -> Self {
        Self {
            out,
            block: [0; 255],
            blen: 0,
            bitbuf: 0,
            bitcnt: 0,
        }
    }

    fn write(&mut self, code: u16, bits: u8) {
        self.bitbuf |= (code as u32) << self.bitcnt;
        self.bitcnt += bits as u32;
        while self.bitcnt >= 8 {
            let byte = (self.bitbuf & 0xFF) as u8;
            self.bitbuf >>= 8;
            self.bitcnt -= 8;
            self.push_byte(byte);
        }
    }

    fn push_byte(&mut self, b: u8) {
        self.block[self.blen] = b;
        self.blen += 1;
        if self.blen == 255 {
            self.out.push(255);
            self.out.extend_from_slice(&self.block);
            self.blen = 0;
        }
    }

    fn finish(mut self) {
        if self.bitcnt > 0 {
            let byte = (self.bitbuf & 0xFF) as u8;
            self.push_byte(byte);
        }
        if self.blen > 0 {
            self.out.push(self.blen as u8);
            self.out.extend_from_slice(&self.block[..self.blen]);
        }
        self.out.push(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test-only LZW decoder mirroring the GIF spec's decoder.
    fn lzw_decode(min_code_size: u8, data: &[u8]) -> Vec<u8> {
        // data starts at the first sub-block length byte.
        let mut bytes = Vec::new();
        let mut i = 0usize;
        while i < data.len() {
            let n = data[i] as usize;
            i += 1;
            if n == 0 {
                break;
            }
            bytes.extend_from_slice(&data[i..i + n]);
            i += n;
        }
        let mut bitpos = 0usize;
        let mut read = |bits: u8| -> u16 {
            let mut v = 0u32;
            for b in 0..bits as usize {
                let byte = bytes[(bitpos + b) / 8];
                let bit = (byte >> ((bitpos + b) % 8)) & 1;
                v |= (bit as u32) << b;
            }
            bitpos += bits as usize;
            v as u16
        };
        let clear = 1u16 << min_code_size;
        let end = clear + 1;
        let mut size = min_code_size + 1;
        let mut dict: Vec<Vec<u8>> = Vec::new();
        let reset = |dict: &mut Vec<Vec<u8>>| {
            dict.clear();
            for v in 0..clear {
                dict.push(vec![v as u8]);
            }
            dict.push(Vec::new()); // clear placeholder
            dict.push(Vec::new()); // end placeholder
        };
        reset(&mut dict);
        let mut out = Vec::new();
        let mut prev: Option<Vec<u8>> = None;
        loop {
            let code = read(size);
            if code == clear {
                reset(&mut dict);
                size = min_code_size + 1;
                prev = None;
                continue;
            }
            if code == end {
                break;
            }
            let entry: Vec<u8> = if (code as usize) < dict.len() && !dict[code as usize].is_empty() {
                dict[code as usize].clone()
            } else if let Some(p) = &prev {
                let mut e = p.clone();
                e.push(p[0]);
                e
            } else {
                panic!("bad LZW code {code}");
            };
            out.extend_from_slice(&entry);
            if let Some(p) = prev.take() {
                let mut ne = p;
                ne.push(entry[0]);
                dict.push(ne);
                if dict.len() == (1usize << size) && size < 12 {
                    size += 1;
                }
            }
            prev = Some(entry);
        }
        out
    }

    #[test]
    fn lzw_roundtrip_runs_and_dictionary_reset() {
        // Long pseudo-random stream over 256 values: exercises code-size growth,
        // repeated runs and at least one dictionary reset (> 4096 codes).
        let mut data = Vec::with_capacity(60_000);
        let mut x: u32 = 12345;
        for _ in 0..60_000 {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
            data.push((x >> 16) as u8);
        }
        let mut out = Vec::new();
        lzw_encode(&data, 8, &mut out);
        assert_eq!(out[0], 8);
        assert_eq!(lzw_decode(8, &out[1..]), data);

        // Small alphabet (min code size 2, 4 colours) with long runs.
        let mut small = Vec::new();
        for i in 0..5000u32 {
            small.push(((i / 37) % 4) as u8);
        }
        let mut out2 = Vec::new();
        lzw_encode(&small, 2, &mut out2);
        assert_eq!(out2[0], 2);
        assert_eq!(lzw_decode(2, &out2[1..]), small);
    }

    #[test]
    fn palette_stays_within_limit_and_quantizes_well() {
        // Rich gradient: palette size is capped, average error stays small.
        let samples: Vec<[u8; 3]> = (0..4096)
            .map(|i| {
                let t = i as u8;
                [t, t.wrapping_mul(3), t.wrapping_mul(7).wrapping_add(40)]
            })
            .collect();
        let pal = build_palette(&samples, 256);
        assert!(!pal.is_empty() && pal.len() <= 256);
        let mut total_err = 0u64;
        let mut max_err = 0u64;
        for p in &samples {
            let idx = nearest(&pal, *p);
            let c = pal[idx as usize];
            let err: u64 = (0..3)
                .map(|k| {
                    let d = p[k] as i64 - c[k] as i64;
                    (d * d) as u64
                })
                .sum();
            total_err += err;
            max_err = max_err.max(err);
        }
        let avg = (total_err as f64 / samples.len() as f64).sqrt();
        assert!(avg < 12.0, "avg rgb error {avg:.2} too high");
        assert!(max_err < 40 * 40 * 3, "max rgb error too high");

        // Few colours: palette maps every exact colour with zero error.
        let few: Vec<[u8; 3]> = (0..6).map(|i| [i * 40, 255 - i * 30, i * 10]).collect();
        let pal2 = build_palette(&few, 255);
        assert!(pal2.len() <= 6);
        for p in &few {
            let idx = nearest(&pal2, *p);
            let c = pal2[idx as usize];
            // Averaging within single-colour boxes must reproduce the colour.
            assert_eq!(c, *p, "solid colour {p:?} not exact");
        }
    }

    #[test]
    fn diff_bbox_finds_changed_region() {
        let (w, h) = (8usize, 6usize);
        let a = vec![10u8; w * h * 4];
        let mut b = a.clone();
        assert_eq!(diff_bbox(&a, &b, w, h), None);
        // Change a single pixel at (5, 2).
        b[(2 * w + 5) * 4] = 200;
        assert_eq!(diff_bbox(&a, &b, w, h), Some((5, 2, 1, 1)));
        // Change another pixel at (1, 4).
        b[(4 * w + 1) * 4 + 1] = 99;
        assert_eq!(diff_bbox(&a, &b, w, h), Some((1, 2, 5, 3)));
        // Alpha-only change still counts as changed (RGBA input is opaque anyway).
        b[(0 * w + 0) * 4 + 3] = 1;
        assert_eq!(diff_bbox(&a, &b, w, h), Some((0, 0, 6, 5)));
    }

    /// Parse the GIF byte stream written by `create`/`add_frame`/`finish`.
    struct Decoded {
        w: u16,
        h: u16,
        loop_ext: bool,
        delays: Vec<u16>,
        images: Vec<(u16, u16, u16, u16, bool)>, // left, top, w, h, has transparency
        snapshots: Vec<Vec<[u8; 3]>>,
    }

    fn decode_gif(data: &[u8]) -> Decoded {
        assert_eq!(&data[..6], b"GIF89a");
        let w = u16::from_le_bytes([data[6], data[7]]);
        let h = u16::from_le_bytes([data[8], data[9]]);
        assert_eq!(data[10] & 0x80, 0, "no global colour table expected");
        let mut p = 13usize;
        let mut out = Decoded {
            w,
            h,
            loop_ext: false,
            delays: Vec::new(),
            images: Vec::new(),
            snapshots: Vec::new(),
        };
        let mut canvas = vec![[0u8; 3]; w as usize * h as usize];
        let mut gce: Option<(u16, Option<u8>)> = None;
        let skip_blocks = |d: &[u8], mut p: usize| -> usize {
            loop {
                let n = d[p] as usize;
                p += 1;
                if n == 0 {
                    return p;
                }
                p += n;
            }
        };
        loop {
            match data[p] {
                0x3B => break,
                0x21 => {
                    let label = data[p + 1];
                    p += 2;
                    if label == 0xF9 {
                        let n = data[p] as usize;
                        assert_eq!(n, 4);
                        let packed = data[p + 1];
                        let delay = u16::from_le_bytes([data[p + 2], data[p + 3]]);
                        let trans = if packed & 1 != 0 {
                            Some(data[p + 4])
                        } else {
                            None
                        };
                        gce = Some((delay, trans));
                        p += 1 + n + 1;
                    } else if label == 0xFF {
                        let n = data[p] as usize;
                        if &data[p + 1..p + 1 + n] == b"NETSCAPE2.0" {
                            out.loop_ext = true;
                        }
                        p = skip_blocks(data, p + 1 + n);
                    } else {
                        p = skip_blocks(data, p);
                    }
                }
                0x2C => {
                    let left = u16::from_le_bytes([data[p + 1], data[p + 2]]);
                    let top = u16::from_le_bytes([data[p + 3], data[p + 4]]);
                    let iw = u16::from_le_bytes([data[p + 5], data[p + 6]]);
                    let ih = u16::from_le_bytes([data[p + 7], data[p + 8]]);
                    let packed = data[p + 9];
                    p += 10;
                    assert!(packed & 0x80 != 0, "local colour table expected");
                    let table_size = 1usize << ((packed & 7) + 1);
                    let mut pal = vec![[0u8; 3]; table_size];
                    for c in pal.iter_mut() {
                        *c = [data[p], data[p + 1], data[p + 2]];
                        p += 3;
                    }
                    let min_code = data[p];
                    p += 1;
                    let start = p;
                    p = skip_blocks(data, p);
                    let indices = lzw_decode(min_code, &data[start..p]);
                    assert_eq!(indices.len(), iw as usize * ih as usize);
                    let (delay, trans) = gce.take().expect("GCE before image");
                    out.delays.push(delay);
                    out.images.push((left, top, iw, ih, trans.is_some()));
                    for y in 0..ih as usize {
                        for x in 0..iw as usize {
                            let idx = indices[y * iw as usize + x];
                            if trans == Some(idx) {
                                continue;
                            }
                            let cx = left as usize + x;
                            let cy = top as usize + y;
                            canvas[cy * w as usize + cx] = pal[idx as usize];
                        }
                    }
                    out.snapshots.push(canvas.clone());
                }
                other => panic!("unexpected GIF block 0x{other:02X} at {p}"),
            }
        }
        out
    }

    #[test]
    fn writer_encodes_diffed_frames_with_exact_timing() {
        let (w, h) = (10usize, 8usize);
        let dir = std::env::temp_dir().join(format!("rustshot_gif_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.gif");

        let fill = |base: [u8; 4]| -> Vec<u8> {
            let mut v = Vec::with_capacity(w * h * 4);
            for _ in 0..w * h {
                v.extend_from_slice(&base);
            }
            v
        };
        let f0 = fill([20, 40, 200, 255]);
        // Paint a 2x2 red block at (3, 2) for frame 2.
        let mut f1 = f0.clone();
        for y in 2..4 {
            for x in 3..5 {
                let i = (y * w + x) * 4;
                f1[i] = 240;
                f1[i + 1] = 20;
                f1[i + 2] = 20;
            }
        }
        // Third frame changes one pixel in the bottom-right corner.
        let mut f2 = f1.clone();
        let i = (7 * w + 9) * 4;
        f2[i] = 10;
        f2[i + 1] = 220;
        f2[i + 2] = 60;

        let mut gw = create(&path, w, h).unwrap();
        assert!(gw.add_frame(&f0, 0).unwrap());
        // Same pixels again: no image encoded, only time passes.
        assert!(!gw.add_frame(&f0, 10).unwrap());
        gw.hold(20);
        assert!(gw.add_frame(&f1, 30).unwrap());
        assert!(gw.add_frame(&f2, 40).unwrap());
        // Static tail: the last frame lasts until finish(100).
        gw.finish(100).unwrap();

        let data = std::fs::read(&path).unwrap();
        let dec = decode_gif(&data);
        assert!(dec.loop_ext);
        assert_eq!((dec.w, dec.h), (10, 8));
        assert_eq!(dec.delays, vec![30, 10, 60]);
        assert_eq!(dec.delays.iter().map(|&d| d as u32).sum::<u32>(), 100);
        assert_eq!(dec.images.len(), 3);
        // Full first frame, then tight diff boxes around the changes.
        assert_eq!(dec.images[0], (0, 0, 10, 8, false));
        assert_eq!(dec.images[1], (3, 2, 2, 2, true));
        assert_eq!(dec.images[2], (9, 7, 1, 1, true));

        let to_rgb = |rgba: &[u8]| -> Vec<[u8; 3]> {
            rgba.chunks_exact(4).map(|p| [p[0], p[1], p[2]]).collect()
        };
        assert_eq!(dec.snapshots[0], to_rgb(&f0));
        assert_eq!(dec.snapshots[1], to_rgb(&f1));
        assert_eq!(dec.snapshots[2], to_rgb(&f2));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn writer_rejects_bad_input() {
        let dir = std::env::temp_dir().join(format!("rustshot_gif_test2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.gif");
        assert!(create(&path, 0, 4).is_err());
        let mut gw = create(&path, 4, 4).unwrap();
        assert!(gw.add_frame(&[0u8; 8], 0).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
