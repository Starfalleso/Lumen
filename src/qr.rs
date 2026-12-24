use anyhow::{Result, anyhow};
use image::{Rgba, RgbaImage};

/// Square boolean QR matrix (`true` = dark module).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrMatrix {
    pub size: usize,
    pub modules: Vec<bool>,
}

impl QrMatrix {
    pub fn get(&self, x: usize, y: usize) -> bool {
        self.modules[y * self.size + x]
    }
}

// Version 1..=10, Error Correction Level M specification:
// (total_codewords, ec_codewords_per_block, g1_blocks, g1_data_cw, g2_blocks, g2_data_cw, alignment_centers)
struct VersionSpec {
    total_cw: usize,
    ec_per_block: usize,
    g1_blocks: usize,
    g1_data: usize,
    g2_blocks: usize,
    g2_data: usize,
    align: &'static [usize],
}

const VERSIONS_M: [VersionSpec; 10] = [
    // V1 (21x21)
    VersionSpec { total_cw: 26, ec_per_block: 10, g1_blocks: 1, g1_data: 16, g2_blocks: 0, g2_data: 0, align: &[] },
    // V2 (25x25)
    VersionSpec { total_cw: 44, ec_per_block: 16, g1_blocks: 1, g1_data: 28, g2_blocks: 0, g2_data: 0, align: &[6, 18] },
    // V3 (29x29)
    VersionSpec { total_cw: 70, ec_per_block: 26, g1_blocks: 1, g1_data: 44, g2_blocks: 0, g2_data: 0, align: &[6, 22] },
    // V4 (33x33)
    VersionSpec { total_cw: 100, ec_per_block: 18, g1_blocks: 2, g1_data: 32, g2_blocks: 0, g2_data: 0, align: &[6, 26] },
    // V5 (37x37)
    VersionSpec { total_cw: 134, ec_per_block: 24, g1_blocks: 2, g1_data: 43, g2_blocks: 0, g2_data: 0, align: &[6, 30] },
    // V6 (41x41)
    VersionSpec { total_cw: 172, ec_per_block: 16, g1_blocks: 4, g1_data: 27, g2_blocks: 0, g2_data: 0, align: &[6, 34] },
    // V7 (45x45)
    VersionSpec { total_cw: 196, ec_per_block: 18, g1_blocks: 4, g1_data: 31, g2_blocks: 0, g2_data: 0, align: &[6, 22, 38] },
    // V8 (49x49)
    VersionSpec { total_cw: 242, ec_per_block: 22, g1_blocks: 2, g1_data: 38, g2_blocks: 2, g2_data: 39, align: &[6, 24, 42] },
    // V9 (53x53)
    VersionSpec { total_cw: 292, ec_per_block: 22, g1_blocks: 3, g1_data: 36, g2_blocks: 2, g2_data: 37, align: &[6, 26, 46] },
    // V10 (57x57)
    VersionSpec { total_cw: 346, ec_per_block: 26, g1_blocks: 4, g1_data: 43, g2_blocks: 1, g2_data: 44, align: &[6, 28, 50] },
];

// Precomputed 15-bit BCH format info for ECC Level M (00) and masks 0..=7, masked with 0x5412.
const FORMAT_INFO_M: [u16; 8] = [
    0x5412, 0x5125, 0x5E7C, 0x5B4B, 0x45F9, 0x40CE, 0x4F97, 0x4AA0,
];

// 18-bit BCH version info for Versions 7..=10.
const VERSION_INFO: [u32; 4] = [0x07C94, 0x085BC, 0x09A99, 0x0A4D3];

fn gf_tables() -> ([u8; 256], [u8; 256]) {
    let mut exp = [0u8; 256];
    let mut log = [0u8; 256];
    let mut x = 1u16;
    for i in 0..255 {
        exp[i] = x as u8;
        log[x as usize] = i as u8;
        x <<= 1;
        if x & 0x100 != 0 {
            x ^= 0x11D;
        }
    }
    exp[255] = exp[0];
    (exp, log)
}

fn gf_mul(a: u8, b: u8, exp: &[u8; 256], log: &[u8; 256]) -> u8 {
    if a == 0 || b == 0 {
        0
    } else {
        exp[(log[a as usize] as usize + log[b as usize] as usize) % 255]
    }
}

fn rs_generator(ec_len: usize, exp: &[u8; 256], log: &[u8; 256]) -> Vec<u8> {
    let mut poly = vec![1u8];
    for i in 0..ec_len {
        let root = exp[i];
        let mut next = vec![0u8; poly.len() + 1];
        for (j, &coef) in poly.iter().enumerate() {
            next[j] ^= coef;
            next[j + 1] ^= gf_mul(coef, root, exp, log);
        }
        poly = next;
    }
    poly
}

fn rs_remainder(data: &[u8], ec_len: usize, exp: &[u8; 256], log: &[u8; 256]) -> Vec<u8> {
    let gen = rs_generator(ec_len, exp, log);
    let mut rem = vec![0u8; ec_len];
    for &b in data {
        let factor = b ^ rem[0];
        rem.rotate_left(1);
        rem[ec_len - 1] = 0;
        if factor != 0 {
            for i in 0..ec_len {
                rem[i] ^= gf_mul(gen[i + 1], factor, exp, log);
            }
        }
    }
    rem
}

fn push_bits(bits: &mut Vec<bool>, val: u32, len: usize) {
    for i in (0..len).rev() {
        bits.push(((val >> i) & 1) != 0);
    }
}

fn encode_codewords(data: &[u8]) -> Result<(usize, Vec<u8>)> {
    if data.is_empty() {
        return Err(anyhow!("QR text cannot be empty"));
    }

    let mut chosen: Option<(usize, &VersionSpec)> = None;
    for (idx, spec) in VERSIONS_M.iter().enumerate() {
        let ver = idx + 1;
        let data_cw = spec.g1_blocks * spec.g1_data + spec.g2_blocks * spec.g2_data;
        let cc_bits = if ver <= 9 { 8 } else { 16 };
        let needed_bits = 4 + cc_bits + data.len() * 8;
        if needed_bits <= data_cw * 8 {
            chosen = Some((ver, spec));
            break;
        }
    }

    let (ver, spec) = chosen.ok_or_else(|| {
        anyhow!("QR payload too long ({} bytes; max 213 bytes)", data.len())
    })?;

    let data_cw_count = spec.g1_blocks * spec.g1_data + spec.g2_blocks * spec.g2_data;
    let cc_bits = if ver <= 9 { 8 } else { 16 };

    let mut bits = Vec::with_capacity(data_cw_count * 8);
    // Byte mode indicator (0100)
    push_bits(&mut bits, 0b0100, 4);
    push_bits(&mut bits, data.len() as u32, cc_bits);
    for &b in data {
        push_bits(&mut bits, b as u32, 8);
    }
    let term_len = (data_cw_count * 8).saturating_sub(bits.len()).min(4);
    push_bits(&mut bits, 0, term_len);
    while bits.len() % 8 != 0 {
        bits.push(false);
    }

    let mut data_cws = Vec::with_capacity(data_cw_count);
    for chunk in bits.chunks_exact(8) {
        let mut byte = 0u8;
        for &bit in chunk {
            byte = (byte << 1) | u8::from(bit);
        }
        data_cws.push(byte);
    }
    let mut pad_toggle = false;
    while data_cws.len() < data_cw_count {
        data_cws.push(if pad_toggle { 0x11 } else { 0xEC });
        pad_toggle = !pad_toggle;
    }

    // Split into blocks & compute Reed-Solomon EC codewords.
    let (exp, log) = gf_tables();
    let mut data_blocks = Vec::new();
    let mut ec_blocks = Vec::new();
    let mut offset = 0usize;
    for _ in 0..spec.g1_blocks {
        let blk = &data_cws[offset..offset + spec.g1_data];
        data_blocks.push(blk.to_vec());
        ec_blocks.push(rs_remainder(blk, spec.ec_per_block, &exp, &log));
        offset += spec.g1_data;
    }
    for _ in 0..spec.g2_blocks {
        let blk = &data_cws[offset..offset + spec.g2_data];
        data_blocks.push(blk.to_vec());
        ec_blocks.push(rs_remainder(blk, spec.ec_per_block, &exp, &log));
        offset += spec.g2_data;
    }

    let mut interleaved = Vec::with_capacity(spec.total_cw);
    let max_data_len = spec.g1_data.max(spec.g2_data);
    for i in 0..max_data_len {
        for blk in &data_blocks {
            if i < blk.len() {
                interleaved.push(blk[i]);
            }
        }
    }
    for i in 0..spec.ec_per_block {
        for blk in &ec_blocks {
            interleaved.push(blk[i]);
        }
    }

    Ok((ver, interleaved))
}

fn place_finder(modules: &mut [bool], is_func: &mut [bool], size: usize, ox: isize, oy: isize) {
    for dy in -1..=7 {
        for dx in -1..=7 {
            let x = ox + dx;
            let y = oy + dy;
            if x < 0 || y < 0 || x >= size as isize || y >= size as isize {
                continue;
            }
            let ux = x as usize;
            let uy = y as usize;
            let dark = if dx == -1 || dx == 7 || dy == -1 || dy == 7 {
                false
            } else {
                dx == 0 || dx == 6 || dy == 0 || dy == 6 || ((2..=4).contains(&dx) && (2..=4).contains(&dy))
            };
            modules[uy * size + ux] = dark;
            is_func[uy * size + ux] = true;
        }
    }
}

fn place_alignment(modules: &mut [bool], is_func: &mut [bool], size: usize, cx: usize, cy: usize) {
    for dy in -2isize..=2 {
        for dx in -2isize..=2 {
            let ux = (cx as isize + dx) as usize;
            let uy = (cy as isize + dy) as usize;
            let dark = dx.abs().max(dy.abs()) != 1;
            modules[uy * size + ux] = dark;
            is_func[uy * size + ux] = true;
        }
    }
}

fn apply_format_bits(modules: &mut [bool], size: usize, mask: usize) {
    let bits = FORMAT_INFO_M[mask];
    for i in 0..15 {
        // ISO/IEC 18004 places format bits MSB-first (bit 14 at i=0 .. bit 0 at i=14).
        let dark = ((bits >> (14 - i)) & 1) != 0;

        // Copy 1: around top-left finder (skipping timing patterns at x=6 and y=6).
        if i < 6 {
            modules[8 * size + i] = dark;
        } else if i == 6 {
            modules[8 * size + 7] = dark;
        } else if i == 7 {
            modules[8 * size + 8] = dark;
        } else if i == 8 {
            modules[7 * size + 8] = dark;
        } else {
            modules[(14 - i) * size + 8] = dark;
        }

        // Copy 2: bottom-left vertical (i=0..7) and top-right horizontal (i=7..15).
        if i < 7 {
            modules[(size - 1 - i) * size + 8] = dark;
        } else {
            modules[8 * size + (size - 15 + i)] = dark;
        }
    }
    // Always-dark module at (8, size - 8)
    modules[(size - 8) * size + 8] = true;
}

fn penalty_score(modules: &[bool], size: usize) -> usize {
    let mut score = 0usize;

    // Rule 1: 5+ consecutive same-color modules in rows/cols
    for y in 0..size {
        let mut run_len = 1usize;
        for x in 1..size {
            if modules[y * size + x] == modules[y * size + x - 1] {
                run_len += 1;
            } else {
                if run_len >= 5 {
                    score += 3 + (run_len - 5);
                }
                run_len = 1;
            }
        }
        if run_len >= 5 {
            score += 3 + (run_len - 5);
        }
    }
    for x in 0..size {
        let mut run_len = 1usize;
        for y in 1..size {
            if modules[y * size + x] == modules[(y - 1) * size + x] {
                run_len += 1;
            } else {
                if run_len >= 5 {
                    score += 3 + (run_len - 5);
                }
                run_len = 1;
            }
        }
        if run_len >= 5 {
            score += 3 + (run_len - 5);
        }
    }

    // Rule 2: 2x2 blocks of same color
    for y in 0..size - 1 {
        for x in 0..size - 1 {
            let c = modules[y * size + x];
            if c == modules[y * size + x + 1]
                && c == modules[(y + 1) * size + x]
                && c == modules[(y + 1) * size + x + 1]
            {
                score += 3;
            }
        }
    }

    // Rule 3: finder-like 1:1:3:1:1 patterns
    let pat1 = [true, false, true, true, true, false, true, false, false, false, false];
    let pat2 = [false, false, false, false, true, false, true, true, true, false, true];
    for y in 0..size {
        for x in 0..=size.saturating_sub(11) {
            let mut m1 = true;
            let mut m2 = true;
            for k in 0..11 {
                let v = modules[y * size + x + k];
                if v != pat1[k] {
                    m1 = false;
                }
                if v != pat2[k] {
                    m2 = false;
                }
            }
            if m1 || m2 {
                score += 40;
            }
        }
    }
    for x in 0..size {
        for y in 0..=size.saturating_sub(11) {
            let mut m1 = true;
            let mut m2 = true;
            for k in 0..11 {
                let v = modules[(y + k) * size + x];
                if v != pat1[k] {
                    m1 = false;
                }
                if v != pat2[k] {
                    m2 = false;
                }
            }
            if m1 || m2 {
                score += 40;
            }
        }
    }

    // Rule 4: dark/light balance
    let dark_count = modules.iter().filter(|&&b| b).count();
    let pct = (dark_count * 100) / (size * size);
    let prev_5 = (pct / 5) * 5;
    let next_5 = prev_5 + 5;
    let diff = prev_5.abs_diff(50).min(next_5.abs_diff(50)) / 5;
    score += diff * 10;

    score
}

/// Encodes `data` into a QR Code matrix (Versions 1..=10, ECC Level M).
pub fn encode_qr_matrix(data: &[u8]) -> Result<QrMatrix> {
    let (ver, codewords) = encode_codewords(data)?;
    let spec = &VERSIONS_M[ver - 1];
    let size = ver * 4 + 17;
    let mut base = vec![false; size * size];
    let mut is_func = vec![false; size * size];

    place_finder(&mut base, &mut is_func, size, 0, 0);
    place_finder(&mut base, &mut is_func, size, (size - 7) as isize, 0);
    place_finder(&mut base, &mut is_func, size, 0, (size - 7) as isize);

    // Timing patterns
    for i in 8..size - 8 {
        let dark = i % 2 == 0;
        base[6 * size + i] = dark;
        is_func[6 * size + i] = true;
        base[i * size + 6] = dark;
        is_func[i * size + 6] = true;
    }

    // Alignment patterns
    for &cy in spec.align {
        for &cx in spec.align {
            if !is_func[cy * size + cx] {
                place_alignment(&mut base, &mut is_func, size, cx, cy);
            }
        }
    }

    // Reserve format info areas
    for i in 0..9 {
        if i != 6 {
            is_func[8 * size + i] = true;
            is_func[i * size + 8] = true;
        }
    }
    for i in 0..8 {
        is_func[8 * size + (size - 1 - i)] = true;
        is_func[(size - 1 - i) * size + 8] = true;
    }
    base[(size - 8) * size + 8] = true;
    is_func[(size - 8) * size + 8] = true;

    // Version info for v7..=10
    if ver >= 7 {
        let vbits = VERSION_INFO[ver - 7];
        for i in 0..18 {
            let dark = ((vbits >> i) & 1) != 0;
            let a = i / 3;
            let b = size - 11 + (i % 3);
            base[a * size + b] = dark;
            is_func[a * size + b] = true;
            base[b * size + a] = dark;
            is_func[b * size + a] = true;
        }
    }

    // Zig-zag data bit placement
    let mut bit_idx = 0usize;
    let total_bits = codewords.len() * 8;
    let mut right = size as isize - 1;
    let mut upward = true;
    while right >= 1 {
        if right == 6 {
            right -= 1;
        }
        for step in 0..size {
            let y = if upward { size - 1 - step } else { step };
            for dx in [0isize, -1isize] {
                let x = (right + dx) as usize;
                if !is_func[y * size + x] {
                    let bit = if bit_idx < total_bits {
                        let cw = codewords[bit_idx / 8];
                        ((cw >> (7 - (bit_idx % 8))) & 1) != 0
                    } else {
                        false
                    };
                    base[y * size + x] = bit;
                    bit_idx += 1;
                }
            }
        }
        right -= 2;
        upward = !upward;
    }

    let mut best_modules = Vec::new();
    let mut best_score = usize::MAX;
    for mask in 0..8 {
        let mut candidate = base.clone();
        for y in 0..size {
            for x in 0..size {
                if !is_func[y * size + x] {
                    let flip = match mask {
                        0 => (x + y) % 2 == 0,
                        1 => y % 2 == 0,
                        2 => x % 3 == 0,
                        3 => (x + y) % 3 == 0,
                        4 => ((y / 2) + (x / 3)) % 2 == 0,
                        5 => ((x * y) % 2) + ((x * y) % 3) == 0,
                        6 => (((x * y) % 2) + ((x * y) % 3)) % 2 == 0,
                        _ => (((x + y) % 2) + ((x * y) % 3)) % 2 == 0,
                    };
                    if flip {
                        candidate[y * size + x] = !candidate[y * size + x];
                    }
                }
            }
        }
        apply_format_bits(&mut candidate, size, mask);
        let score = penalty_score(&candidate, size);
        if score < best_score {
            best_score = score;
            best_modules = candidate;
        }
    }

    Ok(QrMatrix {
        size,
        modules: best_modules,
    })
}

/// Renders `text` as a crisp QR Code `RgbaImage` with `module_px` pixels per module
/// and a `quiet_modules` border.
pub fn render_qr_rgba(
    text: &str,
    module_px: u32,
    quiet_modules: u32,
    fg: [u8; 4],
    bg: [u8; 4],
) -> Result<RgbaImage> {
    let matrix = encode_qr_matrix(text.as_bytes())?;
    let mpx = module_px.max(1);
    let total_mods = matrix.size as u32 + quiet_modules * 2;
    let img_size = total_mods * mpx;
    let mut img = RgbaImage::from_pixel(img_size, img_size, Rgba(bg));
    for my in 0..matrix.size {
        for mx in 0..matrix.size {
            if matrix.get(mx, my) {
                let x0 = (mx as u32 + quiet_modules) * mpx;
                let y0 = (my as u32 + quiet_modules) * mpx;
                for py in y0..y0 + mpx {
                    for px in x0..x0 + mpx {
                        img.put_pixel(px, py, Rgba(fg));
                    }
                }
            }
        }
    }
    Ok(img)
}

/// Decodes any QR codes visible in `img` using `rqrr`, returning their UTF-8 payloads.
pub fn decode_qr_rgba(img: &RgbaImage) -> Vec<String> {
    let w = img.width() as usize;
    let h = img.height() as usize;
    if w < 16 || h < 16 {
        return Vec::new();
    }
    let mut luma: Vec<u8> = Vec::with_capacity(w * h);
    for px in img.pixels() {
        let [r, g, b, _] = px.0;
        let y = (0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32)
            .round()
            .clamp(0.0, 255.0) as u8;
        luma.push(y);
    }

    let mut results = decode_luma_buffer(w, h, &luma);
    if results.is_empty() {
        // Retry inverted (for light-on-dark stylized QR codes).
        let inv: Vec<u8> = luma.into_iter().map(|v| 255u8.saturating_sub(v)).collect();
        results = decode_luma_buffer(w, h, &inv);
    }
    results
}

fn decode_luma_buffer(w: usize, h: usize, luma: &[u8]) -> Vec<String> {
    let mut prepared = rqrr::PreparedImage::prepare_from_greyscale(w, h, |x, y| luma[y * w + x]);
    let grids = prepared.detect_grids();
    let mut out = Vec::new();
    for grid in grids {
        if let Ok((_, content)) = grid.decode() {
            if !content.is_empty() && !out.contains(&content) {
                out.push(content);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_qr_matrix_generates_valid_finder_patterns_and_versions() {
        let m1 = encode_qr_matrix(b"https://example.com").expect("v2/v1 qr");
        assert!(m1.size >= 21);
        // Top-left 7x7 finder outer border is all dark
        for i in 0..7 {
            assert!(m1.get(i, 0));
            assert!(m1.get(0, i));
            assert!(m1.get(6, i));
            assert!(m1.get(i, 6));
        }
        // Center 3x3 of top-left finder is dark
        assert!(m1.get(3, 3));
        // Dark module at (8, size - 8)
        assert!(m1.get(8, m1.size - 8));

        let long_payload = "https://lumen.local/capture?".repeat(6);
        let m_long = encode_qr_matrix(long_payload.as_bytes()).expect("higher version qr");
        assert!(m_long.size > m1.size);

        // Verify timing patterns at row 6 and col 6 are never overwritten by format bits.
        assert!(m1.get(6, 8));
        assert!(m1.get(8, 6));
        assert!(m1.get(6, 10));
    }

    #[test]
    fn render_qr_rgba_outputs_expected_dimensions_and_colors() {
        let img = render_qr_rgba(
            "Lumen QR",
            6,
            2,
            [15, 23, 42, 255],
            [255, 255, 255, 255],
        )
        .expect("render qr");
        assert_eq!(img.width(), (21 + 4) * 6);
        assert_eq!(img.height(), img.width());
        // Quiet zone corner is background white
        assert_eq!(img.get_pixel(0, 0).0, [255, 255, 255, 255]);
        // Top-left finder corner inside quiet zone is foreground dark
        assert_eq!(img.get_pixel(2 * 6 + 1, 2 * 6 + 1).0, [15, 23, 42, 255]);
    }

    #[test]
    fn encode_and_decode_qr_roundtrip() {
        let payload = "https://lumen.local/capture?v=0.3.0 hello world";
        let qr_img = render_qr_rgba(
            payload,
            6,
            4,
            [15, 23, 42, 255],
            [255, 255, 255, 255],
        )
        .expect("render qr");
        let decoded = decode_qr_rgba(&qr_img);
        assert_eq!(decoded, vec![payload.to_owned()]);

        // Inverted light-on-dark QR should also decode cleanly.
        let inv_img = render_qr_rgba(
            "Lumen Inverted QR",
            6,
            4,
            [248, 250, 252, 255],
            [15, 23, 42, 255],
        )
        .expect("render inv qr");
        assert_eq!(decode_qr_rgba(&inv_img), vec!["Lumen Inverted QR".to_owned()]);
    }
}
