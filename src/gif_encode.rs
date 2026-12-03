use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use image::RgbaImage;

const TRANSPARENT_IDX: u8 = 255;
const MAX_OPAQUE_COLORS: usize = 255;
const SAMPLE_TARGET: usize = 65_536;

struct PendingGifFrame {
    left: u16,
    top: u16,
    width: u16,
    height: u16,
    delay_cs: u16,
    transparent: bool,
    lzw_bytes: Vec<u8>,
}

/// Pure-Rust zero-dependency GIF89a animated image encoder with adaptive 255-color
/// median-cut palette quantization, Floyd-Steinberg dithering, and changed-region delta frames.
pub struct GifEncoder {
    path: PathBuf,
    width: u16,
    height: u16,
    delay_cs: u16,
    frames: Vec<RgbaImage>,
    finished: bool,
}

impl GifEncoder {
    /// Creates a new looping GIF89a encoder writing to `path` for frames of size `width x height`.
    pub fn new(path: &Path, width: u16, height: u16, delay_cs: u16) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("creating GIF output dir {}", parent.display()))?;
            }
        }
        // Validate path is writable upfront.
        let _ = File::create(path)
            .with_context(|| format!("creating GIF file {}", path.display()))?;

        Ok(Self {
            path: path.to_path_buf(),
            width: width.max(1),
            height: height.max(1),
            delay_cs: delay_cs.max(2),
            frames: Vec::new(),
            finished: false,
        })
    }

    /// Buffers one `RgbaImage` frame resized/clamped if needed to `width x height`.
    pub fn write_frame(&mut self, img: &RgbaImage) -> Result<()> {
        let normalized = if img.width() != self.width as u32 || img.height() != self.height as u32 {
            image::imageops::resize(
                img,
                self.width as u32,
                self.height as u32,
                image::imageops::FilterType::Triangle,
            )
        } else {
            img.clone()
        };
        self.frames.push(normalized);
        Ok(())
    }

    /// Quantizes all frames with a clip-wide adaptive palette, writes delta frames, and closes file.
    pub fn finish(mut self) -> Result<()> {
        self.encode_inner()
    }

    /// Consumes the encoder without encoding yet and returns `(path, width, height, delay_cs, frames)`.
    pub fn into_frames(mut self) -> (PathBuf, u16, u16, u16, Vec<RgbaImage>) {
        self.finished = true;
        let path = std::mem::take(&mut self.path);
        let frames = std::mem::take(&mut self.frames);
        (path, self.width, self.height, self.delay_cs, frames)
    }

    fn encode_inner(&mut self) -> Result<()> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;

        let file = File::create(&self.path)
            .with_context(|| format!("opening GIF output {}", self.path.display()))?;
        let mut writer = BufWriter::new(file);

        // GIF89a Header
        writer.write_all(b"GIF89a")?;
        writer.write_all(&self.width.to_le_bytes())?;
        writer.write_all(&self.height.to_le_bytes())?;
        // 256-color Global Color Table (GCT flag=1, color res=7, sort=0, size=7 -> 2^(7+1)=256)
        writer.write_all(&[0xF7, 0x00, 0x00])?;

        let (palette, num_opaque) = build_adaptive_palette(&self.frames);
        let mut gct_bytes = [0u8; 768];
        for (i, rgb) in palette.iter().enumerate() {
            gct_bytes[i * 3] = rgb[0];
            gct_bytes[i * 3 + 1] = rgb[1];
            gct_bytes[i * 3 + 2] = rgb[2];
        }
        writer.write_all(&gct_bytes)?;

        // Netscape 2.0 Application Extension for infinite looping.
        writer.write_all(&[
            0x21, 0xFF, 0x0B, b'N', b'E', b'T', b'S', b'C', b'A', b'P', b'E', b'2', b'.', b'0',
            0x03, 0x01, 0x00, 0x00, 0x00,
        ])?;

        if !self.frames.is_empty() {
            let lut = build_rgb555_lut(&palette, num_opaque);
            let w = self.width as usize;
            let h = self.height as usize;

            let mut prev_quantized: Option<Vec<u8>> = None;
            let mut pending: Option<PendingGifFrame> = None;

            for frame in &self.frames {
                let quantized = quantize_floyd_steinberg(frame, &palette, &lut);
                if let Some(ref prev) = prev_quantized {
                    if let Some((min_x, min_y, max_x, max_y)) =
                        find_diff_bounds(prev, &quantized, w, h)
                    {
                        if let Some(p) = pending.take() {
                            write_gif_frame(&mut writer, &p)?;
                        }
                        let bw = max_x - min_x + 1;
                        let bh = max_y - min_y + 1;
                        let mut delta = Vec::with_capacity(bw * bh);
                        for y in min_y..=max_y {
                            let row = y * w;
                            for x in min_x..=max_x {
                                let idx = row + x;
                                let q = quantized[idx];
                                delta.push(if q == prev[idx] { TRANSPARENT_IDX } else { q });
                            }
                        }
                        let compressed = lzw_compress_8bit(&delta);
                        pending = Some(PendingGifFrame {
                            left: min_x as u16,
                            top: min_y as u16,
                            width: bw as u16,
                            height: bh as u16,
                            delay_cs: self.delay_cs,
                            transparent: true,
                            lzw_bytes: compressed,
                        });
                        prev_quantized = Some(quantized);
                    } else if let Some(ref mut p) = pending {
                        p.delay_cs = p.delay_cs.saturating_add(self.delay_cs);
                    }
                } else {
                    let compressed = lzw_compress_8bit(&quantized);
                    pending = Some(PendingGifFrame {
                        left: 0,
                        top: 0,
                        width: self.width,
                        height: self.height,
                        delay_cs: self.delay_cs,
                        transparent: false,
                        lzw_bytes: compressed,
                    });
                    prev_quantized = Some(quantized);
                }
            }

            if let Some(p) = pending.take() {
                write_gif_frame(&mut writer, &p)?;
            }
        }

        // GIF trailer
        writer.write_all(&[0x3B])?;
        writer.flush()?;
        Ok(())
    }
}

/// Encodes a pre-captured slice of RGBA frames into a looping GIF89a file at `path`.
pub fn encode_gif_frames(
    path: &Path,
    width: u16,
    height: u16,
    delay_cs: u16,
    frames: &[RgbaImage],
) -> Result<()> {
    let mut enc = GifEncoder::new(path, width, height, delay_cs)?;
    for frame in frames {
        enc.write_frame(frame)?;
    }
    enc.finish()
}

impl Drop for GifEncoder {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.encode_inner();
        }
    }
}

fn write_gif_frame(writer: &mut BufWriter<File>, frame: &PendingGifFrame) -> Result<()> {
    // Disposal method = 1 (leave in place). Packed = 0x05 with transparency flag, else 0x04.
    let packed = if frame.transparent { 0x05 } else { 0x04 };
    let trans_idx = if frame.transparent { TRANSPARENT_IDX } else { 0x00 };
    writer.write_all(&[0x21, 0xF9, 0x04, packed])?;
    writer.write_all(&frame.delay_cs.to_le_bytes())?;
    writer.write_all(&[trans_idx, 0x00])?;

    writer.write_all(&[0x2C])?;
    writer.write_all(&frame.left.to_le_bytes())?;
    writer.write_all(&frame.top.to_le_bytes())?;
    writer.write_all(&frame.width.to_le_bytes())?;
    writer.write_all(&frame.height.to_le_bytes())?;
    writer.write_all(&[0x00])?;

    // LZW minimum code size = 8 for 256-color table.
    writer.write_all(&[8])?;
    for chunk in frame.lzw_bytes.chunks(255) {
        writer.write_all(&[chunk.len() as u8])?;
        writer.write_all(chunk)?;
    }
    writer.write_all(&[0x00])?;
    Ok(())
}

fn build_adaptive_palette(frames: &[RgbaImage]) -> ([[u8; 3]; 256], usize) {
    let mut palette = [[0u8; 3]; 256];
    let total_pixels: usize = frames
        .iter()
        .map(|f| f.width() as usize * f.height() as usize)
        .sum();
    if total_pixels == 0 {
        for i in 0..MAX_OPAQUE_COLORS {
            let v = ((i * 255) / (MAX_OPAQUE_COLORS - 1)) as u8;
            palette[i] = [v, v, v];
        }
        return (palette, MAX_OPAQUE_COLORS);
    }

    let stride = (total_pixels / SAMPLE_TARGET).max(1);
    let mut samples: Vec<[u8; 3]> = Vec::with_capacity(total_pixels.min(SAMPLE_TARGET + 64));
    let mut global_idx = 0usize;
    for frame in frames {
        for px in frame.pixels() {
            if global_idx % stride == 0 {
                samples.push([px.0[0], px.0[1], px.0[2]]);
            }
            global_idx += 1;
        }
    }

    let mut boxes: Vec<(usize, usize)> = vec![(0, samples.len())];
    while boxes.len() < MAX_OPAQUE_COLORS {
        let mut best_idx = None;
        let mut best_score = 0u64;
        let mut best_axis = 0usize;

        for (bi, &(start, end)) in boxes.iter().enumerate() {
            if end.saturating_sub(start) <= 1 {
                continue;
            }
            let (axis, range) = longest_axis_and_range(&samples[start..end]);
            if range == 0 {
                continue;
            }
            let score = (range as u64) * ((end - start) as u64);
            if score > best_score {
                best_score = score;
                best_idx = Some(bi);
                best_axis = axis;
            }
        }

        let Some(bi) = best_idx else {
            break;
        };
        let (start, end) = boxes[bi];
        let slice = &mut samples[start..end];
        slice.sort_unstable_by_key(|c| c[best_axis]);
        let mid = start + slice.len() / 2;
        if mid == start || mid == end {
            break;
        }
        boxes[bi] = (start, mid);
        boxes.push((mid, end));
    }

    let count = boxes.len().min(MAX_OPAQUE_COLORS);
    for (i, &(start, end)) in boxes.iter().take(count).enumerate() {
        let mut sr = 0u64;
        let mut sg = 0u64;
        let mut sb = 0u64;
        let len = (end - start).max(1) as u64;
        for c in &samples[start..end] {
            sr += c[0] as u64;
            sg += c[1] as u64;
            sb += c[2] as u64;
        }
        palette[i] = [(sr / len) as u8, (sg / len) as u8, (sb / len) as u8];
    }

    (palette, count.max(1))
}

fn longest_axis_and_range(pixels: &[[u8; 3]]) -> (usize, u8) {
    let mut min_c = [255u8; 3];
    let mut max_c = [0u8; 3];
    for p in pixels {
        for ch in 0..3 {
            min_c[ch] = min_c[ch].min(p[ch]);
            max_c[ch] = max_c[ch].max(p[ch]);
        }
    }
    let ranges = [
        max_c[0].saturating_sub(min_c[0]),
        max_c[1].saturating_sub(min_c[1]),
        max_c[2].saturating_sub(min_c[2]),
    ];
    if ranges[1] >= ranges[0] && ranges[1] >= ranges[2] {
        (1, ranges[1])
    } else if ranges[0] >= ranges[2] {
        (0, ranges[0])
    } else {
        (2, ranges[2])
    }
}

fn build_rgb555_lut(palette: &[[u8; 3]; 256], count: usize) -> Vec<u8> {
    let mut lut = vec![0u8; 32 * 32 * 32];
    for r5 in 0..32u8 {
        let r = ((r5 << 3) | (r5 >> 2)) as i32;
        for g5 in 0..32u8 {
            let g = ((g5 << 3) | (g5 >> 2)) as i32;
            for b5 in 0..32u8 {
                let b = ((b5 << 3) | (b5 >> 2)) as i32;
                let mut best = 0usize;
                let mut best_dist = i32::MAX;
                for (i, c) in palette.iter().take(count).enumerate() {
                    let dr = r - c[0] as i32;
                    let dg = g - c[1] as i32;
                    let db = b - c[2] as i32;
                    let dist = dr * dr + dg * dg + db * db;
                    if dist < best_dist {
                        best_dist = dist;
                        best = i;
                        if dist == 0 {
                            break;
                        }
                    }
                }
                let key = ((r5 as usize) << 10) | ((g5 as usize) << 5) | (b5 as usize);
                lut[key] = best as u8;
            }
        }
    }
    lut
}

#[inline]
fn lut_lookup(lut: &[u8], r: i32, g: i32, b: i32) -> u8 {
    let r5 = (r.clamp(0, 255) as usize) >> 3;
    let g5 = (g.clamp(0, 255) as usize) >> 3;
    let b5 = (b.clamp(0, 255) as usize) >> 3;
    lut[(r5 << 10) | (g5 << 5) | b5]
}

fn quantize_floyd_steinberg(
    frame: &RgbaImage,
    palette: &[[u8; 3]; 256],
    lut: &[u8],
) -> Vec<u8> {
    let w = frame.width() as usize;
    let h = frame.height() as usize;
    let mut out = vec![0u8; w * h];
    let raw = frame.as_raw();

    let mut err_curr = vec![[0i32; 3]; w + 2];
    let mut err_next = vec![[0i32; 3]; w + 2];

    for y in 0..h {
        err_next.fill([0i32; 3]);
        for x in 0..w {
            let p_off = (y * w + x) * 4;
            let ec = err_curr[x + 1];
            let r = (raw[p_off] as i32 + (ec[0] / 16)).clamp(0, 255);
            let g = (raw[p_off + 1] as i32 + (ec[1] / 16)).clamp(0, 255);
            let b = (raw[p_off + 2] as i32 + (ec[2] / 16)).clamp(0, 255);

            let idx = lut_lookup(lut, r, g, b);
            out[y * w + x] = idx;
            let pal = palette[idx as usize];
            let er = r - pal[0] as i32;
            let eg = g - pal[1] as i32;
            let eb = b - pal[2] as i32;

            // Clamp propagated residual to prevent ringing in flat regions.
            let er = er.clamp(-48, 48);
            let eg = eg.clamp(-48, 48);
            let eb = eb.clamp(-48, 48);

            err_curr[x + 2][0] += er * 7;
            err_curr[x + 2][1] += eg * 7;
            err_curr[x + 2][2] += eb * 7;

            err_next[x][0] += er * 3;
            err_next[x][1] += eg * 3;
            err_next[x][2] += eb * 3;

            err_next[x + 1][0] += er * 5;
            err_next[x + 1][1] += eg * 5;
            err_next[x + 1][2] += eb * 5;

            err_next[x + 2][0] += er;
            err_next[x + 2][1] += eg;
            err_next[x + 2][2] += eb;
        }
        std::mem::swap(&mut err_curr, &mut err_next);
    }

    out
}

fn find_diff_bounds(
    prev: &[u8],
    curr: &[u8],
    w: usize,
    h: usize,
) -> Option<(usize, usize, usize, usize)> {
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    let mut changed = false;

    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            if curr[row + x] != prev[row + x] {
                changed = true;
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
    }

    if changed {
        Some((min_x, min_y, max_x, max_y))
    } else {
        None
    }
}

fn lzw_compress_8bit(indices: &[u8]) -> Vec<u8> {
    const CLEAR_CODE: u16 = 256;
    const EOI_CODE: u16 = 257;
    const MAX_TABLE: usize = 4096;

    // Flat dictionary keyed by (prefix_code << 8) | suffix -> code; -1 = empty.
    let mut table = vec![-1i16; MAX_TABLE * 256];
    let mut next_code: u16 = 258;
    let mut code_bits: u8 = 9;

    let mut bytes = Vec::with_capacity(indices.len() / 2 + 16);
    let mut bit_buf: u32 = 0;
    let mut bit_count: u8 = 0;

    let emit = |code: u16, bits: u8, buf: &mut u32, cnt: &mut u8, out: &mut Vec<u8>| {
        *buf |= (code as u32) << *cnt;
        *cnt += bits;
        while *cnt >= 8 {
            out.push((*buf & 0xFF) as u8);
            *buf >>= 8;
            *cnt -= 8;
        }
    };

    emit(CLEAR_CODE, code_bits, &mut bit_buf, &mut bit_count, &mut bytes);

    if let Some(&first) = indices.first() {
        let mut prefix = first as u16;
        for &sym in &indices[1..] {
            let key = ((prefix as usize) << 8) | (sym as usize);
            let hit = table[key];
            if hit >= 0 {
                prefix = hit as u16;
            } else {
                emit(prefix, code_bits, &mut bit_buf, &mut bit_count, &mut bytes);
                if (next_code as usize) < MAX_TABLE {
                    table[key] = next_code as i16;
                    next_code += 1;
                    if next_code > (1u16 << code_bits) && code_bits < 12 {
                        code_bits += 1;
                    }
                } else {
                    emit(CLEAR_CODE, code_bits, &mut bit_buf, &mut bit_count, &mut bytes);
                    table.fill(-1);
                    next_code = 258;
                    code_bits = 9;
                }
                prefix = sym as u16;
            }
        }
        emit(prefix, code_bits, &mut bit_buf, &mut bit_count, &mut bytes);
    }

    emit(EOI_CODE, code_bits, &mut bit_buf, &mut bit_count, &mut bytes);
    if bit_count > 0 {
        bytes.push((bit_buf & 0xFF) as u8);
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn gif89a_encoder_produces_valid_animated_gif() {
        let path = std::env::temp_dir().join(format!("lumen_test_anim_{}.gif", std::process::id()));
        let _ = std::fs::remove_file(&path);

        let mut enc = GifEncoder::new(&path, 48, 36, 7).expect("gif encoder");
        let f1 = RgbaImage::from_pixel(48, 36, Rgba([248, 113, 113, 255]));
        let f2 = RgbaImage::from_pixel(48, 36, Rgba([96, 165, 250, 255]));
        let mut f3 = RgbaImage::from_pixel(48, 36, Rgba([30, 34, 44, 255]));
        for x in 8..40 {
            f3.put_pixel(x, 18, Rgba([250, 250, 250, 255]));
        }

        enc.write_frame(&f1).expect("frame 1");
        enc.write_frame(&f2).expect("frame 2");
        enc.write_frame(&f3).expect("frame 3");
        enc.finish().expect("finish");

        let bytes = std::fs::read(&path).expect("read gif");
        assert!(bytes.starts_with(b"GIF89a"));
        assert!(bytes.windows(11).any(|w| w == b"NETSCAPE2.0"));
        assert_eq!(*bytes.last().expect("trailer"), 0x3B);
        assert!(bytes.len() > 800);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn gif89a_delta_frames_compress_static_regions() {
        let path = std::env::temp_dir().join(format!("lumen_test_delta_{}.gif", std::process::id()));
        let _ = std::fs::remove_file(&path);

        let mut enc = GifEncoder::new(&path, 96, 64, 7).expect("gif encoder");
        let mut base = RgbaImage::from_pixel(96, 64, Rgba([18, 22, 34, 255]));
        for y in 0..64 {
            for x in 0..96 {
                base.put_pixel(x, y, Rgba([(x * 2) as u8, (y * 3) as u8, 80, 255]));
            }
        }
        enc.write_frame(&base).expect("base");

        // Duplicate frame should coalesce with 0 extra image descriptor bytes.
        enc.write_frame(&base).expect("dup");

        // Frame 3 only mutates a tiny 8x8 patch.
        let mut changed = base.clone();
        for y in 10..18 {
            for x in 12..20 {
                changed.put_pixel(x, y, Rgba([255, 220, 64, 255]));
            }
        }
        enc.write_frame(&changed).expect("delta");
        enc.finish().expect("finish");

        let bytes = std::fs::read(&path).expect("read gif");
        assert!(bytes.starts_with(b"GIF89a"));
        // Only 2 image descriptors (0x2C) should be emitted because frame 2 was identical.
        let gce_count = bytes.windows(3).filter(|w| *w == [0x21, 0xF9, 0x04]).count();
        assert_eq!(gce_count, 2, "expected duplicate frame coalescing");

        let _ = std::fs::remove_file(&path);
    }
}
