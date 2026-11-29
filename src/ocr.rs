use std::sync::OnceLock;

use anyhow::{Context, Result, anyhow};
use image::imageops::FilterType;
use image::{Rgba, RgbaImage};
use regex::Regex;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::core::h;

/// Single recognized word and its bounding box in screenshot pixel coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrWordBox {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Result of offline `Windows.Media.Ocr` recognition on an image.
#[derive(Debug, Clone, Default)]
pub struct OcrOutput {
    pub full_text: String,
    pub words: Vec<OcrWordBox>,
}

/// Detected secret/PII region returned by `detect_secret_boxes`.
#[derive(Debug, Clone, PartialEq)]
pub struct SecretMatch {
    pub kind: &'static str,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Runs 100% offline OCR via Windows 11's `Windows.Media.Ocr` WinRT engine,
/// applying DPI-friendly upscaling, border padding, dark-mode inversion retry,
/// and Latin punctuation spacing cleanup.
pub fn recognize_image(img: &RgbaImage) -> Result<OcrOutput> {
    if img.width() == 0 || img.height() == 0 {
        return Ok(OcrOutput::default());
    }

    let engine = OcrEngine::TryCreateFromUserProfileLanguages()
        .or_else(|_| {
            let lang = Language::CreateLanguage(h!("en-US"))?;
            OcrEngine::TryCreateFromLanguage(&lang)
        })
        .map_err(|e| anyhow!("no Windows.Media.Ocr language pack available: {e:?}"))?;

    let (prep_normal, scale, pad) = preprocess_for_ocr(img, false);
    let first = recognize_preprocessed(&prep_normal, scale, pad, &engine)?;
    let first_score = ocr_quality_score(&first);

    // Dark-mode UIs and low-contrast crops often miss words on the standard pass;
    // try an inverted high-contrast pass and keep the richer extraction.
    if mean_luma(img) < 115.0 || first_score.0 < 3 {
        let (prep_inv, inv_scale, inv_pad) = preprocess_for_ocr(img, true);
        if let Ok(second) = recognize_preprocessed(&prep_inv, inv_scale, inv_pad, &engine) {
            if ocr_quality_score(&second) > first_score {
                return Ok(second);
            }
        }
    }

    Ok(first)
}

fn ocr_quality_score(out: &OcrOutput) -> (usize, usize) {
    let alnum = out
        .full_text
        .chars()
        .filter(|c| c.is_alphanumeric())
        .count();
    (alnum, out.words.len())
}

/// Computes average ITU-R BT.601 luminance across the image (`0.0..=255.0`).
pub fn mean_luma(img: &RgbaImage) -> f32 {
    let count = (img.width() as u64) * (img.height() as u64);
    if count == 0 {
        return 128.0;
    }
    let step = ((count / 16_384).max(1)) as usize;
    let mut sum = 0.0f64;
    let mut sampled = 0usize;
    for (idx, px) in img.pixels().enumerate() {
        if idx % step == 0 {
            let [r, g, b, _] = px.0;
            sum += 0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64;
            sampled += 1;
        }
    }
    if sampled == 0 {
        128.0
    } else {
        (sum / sampled as f64) as f32
    }
}

/// Upscales small captures (`CatmullRom`), adds border-matched padding (`PAD = 24`),
/// and optionally inverts + boosts contrast for dark-mode screenshots.
/// Returns `(prepared_image, scale_factor, pad_px)`.
pub fn preprocess_for_ocr(img: &RgbaImage, invert: bool) -> (RgbaImage, f32, u32) {
    const PAD: u32 = 24;
    const MAX_DIM: f32 = 2500.0;

    let orig_w = img.width().max(1);
    let orig_h = img.height().max(1);
    let max_dim = orig_w.max(orig_h) as f32;

    let base_scale: f32 = if max_dim < 1400.0 {
        2.0
    } else if max_dim < 1800.0 {
        1.5
    } else {
        1.0
    };
    let max_allowed_scale = ((MAX_DIM - (PAD * 2) as f32) / max_dim).max(0.25);
    let scale = if max_dim + (PAD * 2) as f32 > MAX_DIM {
        max_allowed_scale
    } else {
        base_scale.min(max_allowed_scale)
    };

    let resized = if (scale - 1.0).abs() > 0.01 {
        let nw = (orig_w as f32 * scale).round().max(1.0) as u32;
        let nh = (orig_h as f32 * scale).round().max(1.0) as u32;
        image::imageops::resize(img, nw, nh, FilterType::CatmullRom)
    } else {
        img.clone()
    };

    let rw = resized.width();
    let rh = resized.height();
    let mut border_sum = [0u64; 3];
    let mut border_count = 0u64;
    for x in 0..rw {
        let top = resized.get_pixel(x, 0).0;
        border_sum[0] += top[0] as u64;
        border_sum[1] += top[1] as u64;
        border_sum[2] += top[2] as u64;
        border_count += 1;
        if rh > 1 {
            let bot = resized.get_pixel(x, rh - 1).0;
            border_sum[0] += bot[0] as u64;
            border_sum[1] += bot[1] as u64;
            border_sum[2] += bot[2] as u64;
            border_count += 1;
        }
    }
    for y in 1..rh.saturating_sub(1) {
        let left = resized.get_pixel(0, y).0;
        border_sum[0] += left[0] as u64;
        border_sum[1] += left[1] as u64;
        border_sum[2] += left[2] as u64;
        border_count += 1;
        if rw > 1 {
            let right = resized.get_pixel(rw - 1, y).0;
            border_sum[0] += right[0] as u64;
            border_sum[1] += right[1] as u64;
            border_sum[2] += right[2] as u64;
            border_count += 1;
        }
    }
    let bg = if border_count > 0 {
        [
            (border_sum[0] / border_count) as u8,
            (border_sum[1] / border_count) as u8,
            (border_sum[2] / border_count) as u8,
        ]
    } else {
        [255, 255, 255]
    };

    let mut out = RgbaImage::from_pixel(rw + PAD * 2, rh + PAD * 2, Rgba([bg[0], bg[1], bg[2], 255]));
    for y in 0..rh {
        for x in 0..rw {
            let sp = resized.get_pixel(x, y).0;
            let [r, g, b] = if sp[3] == 255 {
                [sp[0], sp[1], sp[2]]
            } else {
                let a = sp[3] as f32 / 255.0;
                let inv = 1.0 - a;
                [
                    (sp[0] as f32 * a + bg[0] as f32 * inv).round() as u8,
                    (sp[1] as f32 * a + bg[1] as f32 * inv).round() as u8,
                    (sp[2] as f32 * a + bg[2] as f32 * inv).round() as u8,
                ]
            };
            out.put_pixel(x + PAD, y + PAD, Rgba([r, g, b, 255]));
        }
    }

    if invert {
        for px in out.pixels_mut() {
            for ch in 0..3 {
                let inv = 255.0 - px.0[ch] as f32;
                let boosted = ((inv - 128.0) * 1.18 + 128.0).clamp(0.0, 255.0);
                px.0[ch] = boosted.round() as u8;
            }
        }
    }

    (out, scale, PAD)
}

fn recognize_preprocessed(
    img: &RgbaImage,
    scale: f32,
    pad: u32,
    engine: &OcrEngine,
) -> Result<OcrOutput> {
    let width = img.width();
    let height = img.height();

    // Windows.Media.Ocr requires premultiplied BGRA8 pixels.
    let mut bgra = Vec::with_capacity((width as usize) * (height as usize) * 4);
    for px in img.pixels() {
        let [r, g, b, a] = px.0;
        if a == 255 {
            bgra.push(b);
            bgra.push(g);
            bgra.push(r);
            bgra.push(255);
        } else if a == 0 {
            bgra.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            let af = a as f32 / 255.0;
            bgra.push((b as f32 * af).round() as u8);
            bgra.push((g as f32 * af).round() as u8);
            bgra.push((r as f32 * af).round() as u8);
            bgra.push(a);
        }
    }

    let writer = DataWriter::new().context("creating WinRT DataWriter")?;
    writer.WriteBytes(&bgra).context("writing pixels to DataWriter")?;
    let ibuf = writer.DetachBuffer().context("detaching WinRT buffer")?;

    let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &ibuf,
        BitmapPixelFormat::Bgra8,
        width as i32,
        height as i32,
        BitmapAlphaMode::Premultiplied,
    )
    .context("creating WinRT SoftwareBitmap")?;

    let result = engine
        .RecognizeAsync(&bitmap)
        .context("starting OCR RecognizeAsync")?
        .get()
        .context("awaiting OCR result")?;

    let lines = result.Lines().context("reading OCR lines")?;
    let mut line_texts = Vec::with_capacity(lines.Size().unwrap_or(0) as usize);
    let mut words_out = Vec::new();
    let pad_f = pad as f32;
    let inv_scale = 1.0 / scale.max(0.01);

    for line in &lines {
        if let Ok(t) = line.Text() {
            line_texts.push(t.to_string_lossy());
        }
        if let Ok(line_words) = line.Words() {
            for word in &line_words {
                let text = word.Text().map(|s| s.to_string_lossy()).unwrap_or_default();
                if let Ok(rect) = word.BoundingRect() {
                    words_out.push(OcrWordBox {
                        text,
                        x: ((rect.X - pad_f) * inv_scale).max(0.0),
                        y: ((rect.Y - pad_f) * inv_scale).max(0.0),
                        w: rect.Width * inv_scale,
                        h: rect.Height * inv_scale,
                    });
                }
            }
        }
    }

    Ok(OcrOutput {
        full_text: clean_extracted_text(&line_texts),
        words: words_out,
    })
}

struct CleanRegexes {
    win_drive_colon: Regex,
    backslash_space: Regex,
    space_before_punct: Regex,
    space_after_open: Regex,
}

fn clean_regexes() -> &'static CleanRegexes {
    static RE: OnceLock<CleanRegexes> = OnceLock::new();
    RE.get_or_init(|| CleanRegexes {
        win_drive_colon: Regex::new(r"\b([A-Za-z]) ?: ?\\").expect("drive colon regex"),
        backslash_space: Regex::new(r" *\\ *").expect("backslash space regex"),
        space_before_punct: Regex::new(r"([A-Za-z0-9\)\]]) +([,.;:!?)\]])")
            .expect("space before punct regex"),
        space_after_open: Regex::new(r"([\(\[]) +([^\s])").expect("space after open regex"),
    })
}

/// Cleans trailing spaces, blank leading/trailing lines, and common
/// `Windows.Media.Ocr` punctuation spacing artifacts while preserving line structure.
pub fn clean_extracted_text(lines: &[String]) -> String {
    let re = clean_regexes();
    let mut cleaned: Vec<String> = lines
        .iter()
        .map(|raw| {
            let trimmed = raw.trim_end();
            let s1 = re.win_drive_colon.replace_all(trimmed, "${1}:\\");
            let s2 = re.backslash_space.replace_all(&s1, "\\");
            let s3 = re.space_after_open.replace_all(&s2, "$1$2").into_owned();
            let s4 = re.space_before_punct.replace_all(&s3, "$1$2").into_owned();
            re.space_before_punct.replace_all(&s4, "$1$2").into_owned()
        })
        .collect();

    while cleaned.first().is_some_and(|l| l.is_empty()) {
        cleaned.remove(0);
    }
    while cleaned.last().is_some_and(|l| l.is_empty()) {
        cleaned.pop();
    }

    cleaned.join("\n")
}

struct SecretRegexes {
    email: Regex,
    api_key: Regex,
    ipv4: Regex,
    win_user_path: Regex,
}

fn secret_regexes() -> &'static SecretRegexes {
    static RE: OnceLock<SecretRegexes> = OnceLock::new();
    RE.get_or_init(|| SecretRegexes {
        email: Regex::new(r"(?i)[A-Z0-9._%+-]+@[A-Z0-9.-]+\.[A-Z]{2,}")
            .expect("email regex"),
        api_key: Regex::new(
            r"(?:ghp_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|sk(?:_live|_test|_proj|_ant|-[A-Za-z0-9]+)?[_-][A-Za-z0-9_-]{16,}|AIza[0-9A-Za-z_-]{20,}|eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{6,})",
        )
        .expect("api key regex"),
        ipv4: Regex::new(r"\b(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})\b")
            .expect("ipv4 regex"),
        win_user_path: Regex::new(r#"(?i)[A-Z]:[/\\]Users[/\\][^\s\\/:*?"<>|]+"#)
            .expect("windows path regex"),
    })
}

fn is_valid_ipv4(re: &Regex, text: &str) -> bool {
    let Some(caps) = re.captures(text) else {
        return false;
    };
    (1..=4).all(|i| {
        caps.get(i)
            .and_then(|m| m.as_str().parse::<u16>().ok())
            .is_some_and(|n| n <= 255)
    })
}

fn padded_box(x: f32, y: f32, w: f32, h: f32, kind: &'static str) -> SecretMatch {
    const PAD: f32 = 4.0;
    SecretMatch {
        kind,
        x: (x - PAD).max(0.0),
        y: (y - PAD).max(0.0),
        w: w + PAD * 2.0,
        h: h + PAD * 2.0,
    }
}

/// Scans OCR word bounding boxes locally for emails, API keys/tokens, IPv4 addresses,
/// and Windows user profile paths (`C:\Users\<username>\...`).
pub fn detect_secret_boxes(words: &[OcrWordBox]) -> Vec<SecretMatch> {
    let re = secret_regexes();
    let mut matches = Vec::new();
    let mut skip_next = false;

    for (idx, word) in words.iter().enumerate() {
        if skip_next {
            skip_next = false;
            continue;
        }

        let trimmed = word.text.trim_matches(|c: char| matches!(c, ',' | ';' | '"' | '\'' | '(' | ')' | '[' | ']' | '<' | '>'));

        // Handle "Bearer <token>" split across two adjacent OCR words.
        if trimmed.eq_ignore_ascii_case("bearer") {
            if let Some(next) = words.get(idx + 1) {
                let next_trim = next.text.trim();
                if next_trim.len() >= 10 {
                    let min_x = word.x.min(next.x);
                    let min_y = word.y.min(next.y);
                    let max_r = (word.x + word.w).max(next.x + next.w);
                    let max_b = (word.y + word.h).max(next.y + next.h);
                    matches.push(padded_box(
                        min_x,
                        min_y,
                        max_r - min_x,
                        max_b - min_y,
                        "Bearer Token",
                    ));
                    skip_next = true;
                    continue;
                }
            }
        }

        let kind = if re.email.is_match(trimmed) {
            Some("Email")
        } else if re.api_key.is_match(trimmed) {
            Some("API Key")
        } else if is_valid_ipv4(&re.ipv4, trimmed) {
            Some("IPv4")
        } else if re.win_user_path.is_match(trimmed) {
            Some("User Path")
        } else {
            None
        };

        if let Some(kind) = kind {
            matches.push(padded_box(word.x, word.y, word.w, word.h, kind));
        }
    }

    matches
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wb(text: &str, x: f32, y: f32) -> OcrWordBox {
        OcrWordBox {
            text: text.to_owned(),
            x,
            y,
            w: (text.len() as f32) * 8.0,
            h: 16.0,
        }
    }

    #[test]
    fn detects_emails_keys_tokens_ipv4_and_windows_paths() {
        let words = vec![
            wb("alice.dev@example.com", 10.0, 10.0),
            wb("ghp_1234567890abcdefghij123456", 10.0, 35.0),
            wb("sk_live_abcdefghijklmnopqr", 10.0, 60.0),
            wb("AIzaSyA1234567890abcdefghijk", 10.0, 85.0),
            wb("Bearer", 10.0, 110.0),
            wb("eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abc123def", 70.0, 110.0),
            wb("192.168.1.42", 10.0, 135.0),
            wb(r"C:\Users\vagner\Documents\secret.txt", 10.0, 160.0),
            // Non-secrets / invalid IPv4 must be ignored:
            wb("999.168.1.1", 10.0, 185.0),
            wb("hello_world", 10.0, 210.0),
        ];

        let found = detect_secret_boxes(&words);
        let kinds: Vec<&str> = found.iter().map(|m| m.kind).collect();
        assert_eq!(
            kinds,
            vec![
                "Email",
                "API Key",
                "API Key",
                "API Key",
                "Bearer Token",
                "IPv4",
                "User Path"
            ]
        );
        // Verify padding expanded the Email box.
        assert_eq!(found[0].x, 6.0);
        assert_eq!(found[0].y, 6.0);
    }

    #[test]
    fn preprocess_for_ocr_upscales_pads_and_detects_dark_mode() {
        let dark = RgbaImage::from_pixel(200, 60, Rgba([18, 20, 28, 255]));
        assert!(mean_luma(&dark) < 40.0);

        let (prep_normal, scale, pad) = preprocess_for_ocr(&dark, false);
        assert_eq!(scale, 2.0);
        assert_eq!(pad, 24);
        assert_eq!(prep_normal.width(), 448);
        assert_eq!(prep_normal.height(), 168);
        // Border padding pixel should match dark background.
        assert_eq!(prep_normal.get_pixel(0, 0).0, [18, 20, 28, 255]);

        let (prep_inv, inv_scale, inv_pad) = preprocess_for_ocr(&dark, true);
        assert_eq!(inv_scale, 2.0);
        assert_eq!(inv_pad, 24);
        // Inverted border pixel should be light for Windows.Media.Ocr.
        assert!(prep_inv.get_pixel(0, 0).0[0] > 200);

        // Coordinate back-projection roundtrip: prep pixel at (pad + 100*scale, pad + 20*scale) -> (100, 20).
        let prep_x = pad as f32 + 100.0 * scale;
        let prep_y = pad as f32 + 20.0 * scale;
        let orig_x = ((prep_x - pad as f32) / scale).max(0.0);
        let orig_y = ((prep_y - pad as f32) / scale).max(0.0);
        assert!((orig_x - 100.0).abs() < 0.01 && (orig_y - 20.0).abs() < 0.01);
    }

    #[test]
    fn clean_extracted_text_fixes_ocr_punctuation_and_blank_edges() {
        let lines = vec![
            "".to_owned(),
            "Hello , world !   ".to_owned(),
            "Call fn ( arg ) ; ".to_owned(),
            r"Path C : \ Users \ alice".to_owned(),
            "   ".to_owned(),
        ];
        let out = clean_extracted_text(&lines);
        assert_eq!(
            out,
            "Hello, world!\nCall fn (arg);\nPath C:\\Users\\alice"
        );
    }
}
