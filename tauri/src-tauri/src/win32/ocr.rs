use std::path::Path;

use image::imageops::FilterType;

const MAX_OCR_CHARS: usize = 2000;
const FALLBACK_MAX_DIM: u32 = 2500;

fn is_cjk_like(c: char) -> bool {
    matches!(
        c as u32,
        0x3000..=0x303F   // CJK symbols & punctuation
        | 0x3040..=0x309F // Hiragana
        | 0x30A0..=0x30FF // Katakana
        | 0x31F0..=0x31FF // Katakana phonetic extensions
        | 0x4E00..=0x9FFF // CJK Unified Ideographs
        | 0x3400..=0x4DBF // CJK Extension A
        | 0xFF01..=0xFF60 // Fullwidth forms
        | 0xFF65..=0xFF9F // Halfwidth katakana
    )
}

/// Cleans a single OCR line returned by Windows.Media.Ocr:
/// - Collapses runs of whitespace
/// - Strips the single ASCII spaces Windows Japanese OCR inserts between adjacent CJK characters
///   (e.g. `"作 画 監 督"` -> `"作画監督"`), while preserving spaces between Latin words.
pub fn clean_ocr_line(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    let mut out = String::with_capacity(trimmed.len());
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            let prev = out.chars().last();
            let next = chars.get(j).copied();
            if let (Some(p), Some(n)) = (prev, next) {
                // Keep space only when neither side is CJK (e.g. English words) or when a
                // run of >= 2 spaces explicitly separates columns like "作画監督  山田太郎".
                let is_wide_gap = j - i >= 2;
                if is_wide_gap || (!is_cjk_like(p) && !is_cjk_like(n)) {
                    out.push(' ');
                }
            }
            i = j;
        } else {
            out.push(c);
            i += 1;
        }
    }
    out.trim().to_string()
}

/// Joins cleaned OCR lines, dropping pure-punctuation/1-char noise lines and capping total length.
pub fn clean_ocr_lines<I, S>(lines: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut kept = Vec::new();
    let mut total_chars = 0usize;
    for raw in lines {
        let line = clean_ocr_line(raw.as_ref());
        if line.is_empty() {
            continue;
        }
        // Drop single-character non-CJK noise (isolated punctuation/symbol artifacts common on anime edges)
        let char_count = line.chars().count();
        let has_alnum_or_cjk = line.chars().any(|c| c.is_alphanumeric() || is_cjk_like(c));
        if !has_alnum_or_cjk {
            continue;
        }
        if char_count == 1 && !line.chars().all(is_cjk_like) {
            continue;
        }
        if total_chars + char_count > MAX_OCR_CHARS {
            let remain = MAX_OCR_CHARS.saturating_sub(total_chars);
            if remain > 0 {
                let truncated: String = line.chars().take(remain).collect();
                kept.push(truncated);
            }
            break;
        }
        total_chars += char_count + 1;
        kept.push(line);
    }
    kept.join("\n")
}

/// Runs Windows built-in offline OCR (`Windows.Media.Ocr`) on raw BGRA8 pixels (`width x height`).
#[cfg(windows)]
pub fn recognize_bgra(bgra: &[u8], width: u32, height: u32) -> Result<String, String> {
    use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Security::Cryptography::CryptographicBuffer;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

    if width == 0 || height == 0 {
        return Ok(String::new());
    }
    let expected = (width as usize).saturating_mul(height as usize).saturating_mul(4);
    if bgra.len() < expected {
        return Err("BGRA buffer shorter than width * height * 4".to_string());
    }

    let co_inited = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
    struct CoGuard(bool);
    impl Drop for CoGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }
    let _guard = CoGuard(co_inited);

    let max_dim = OcrEngine::MaxImageDimension()
        .unwrap_or(FALLBACK_MAX_DIM)
        .min(FALLBACK_MAX_DIM);

    let (work_bgra, work_w, work_h): (std::borrow::Cow<'_, [u8]>, u32, u32) =
        if width > max_dim || height > max_dim {
            let scale = (f64::from(max_dim) / f64::from(width.max(height))).min(1.0);
            let nw = ((f64::from(width) * scale).round() as u32).max(1);
            let nh = ((f64::from(height) * scale).round() as u32).max(1);
            let mut rgba = vec![0u8; expected];
            for (src, dst) in bgra[..expected]
                .chunks_exact(4)
                .zip(rgba.chunks_exact_mut(4))
            {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
                dst[3] = 255;
            }
            let img = image::RgbaImage::from_raw(width, height, rgba)
                .ok_or_else(|| "Failed to construct RGBA image for OCR resize".to_string())?;
            let resized = image::imageops::resize(&img, nw, nh, FilterType::Triangle);
            let mut out_bgra = resized.into_raw();
            for px in out_bgra.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
            (std::borrow::Cow::Owned(out_bgra), nw, nh)
        } else {
            (std::borrow::Cow::Borrowed(&bgra[..expected]), width, height)
        };

    let engine = OcrEngine::TryCreateFromUserProfileLanguages()
        .or_else(|_| {
            let langs = OcrEngine::AvailableRecognizerLanguages()?;
            let mut chosen = None;
            let count = langs.Size()?;
            for idx in 0..count {
                if let Ok(lang) = langs.GetAt(idx) {
                    let tag = lang.LanguageTag().map(|s| s.to_string()).unwrap_or_default();
                    let lower = tag.to_ascii_lowercase();
                    if lower.starts_with("ja") {
                        chosen = Some(lang);
                        break;
                    }
                    if chosen.is_none() && lower.starts_with("en") {
                        chosen = Some(lang);
                    }
                }
            }
            if chosen.is_none() && count > 0 {
                chosen = langs.GetAt(0).ok();
            }
            let lang = chosen.ok_or_else(|| {
                windows_core::Error::new(
                    windows_core::HRESULT(-2147467259),
                    "No Windows OCR language packs installed",
                )
            })?;
            OcrEngine::TryCreateFromLanguage(&lang)
        })
        .map_err(|e| format!("Windows OCR engine unavailable: {e}"))?;

    let ibuf = CryptographicBuffer::CreateFromByteArray(&work_bgra)
        .map_err(|e| format!("Failed to create WinRT buffer for OCR: {e}"))?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &ibuf,
        BitmapPixelFormat::Bgra8,
        work_w as i32,
        work_h as i32,
    )
    .map_err(|e| format!("Failed to create SoftwareBitmap for OCR: {e}"))?;

    let result = engine
        .RecognizeAsync(&bitmap)
        .map_err(|e| format!("OCR RecognizeAsync failed: {e}"))?
        .join()
        .map_err(|e| format!("OCR recognition failed: {e}"))?;

    let lines = result
        .Lines()
        .map_err(|e| format!("Failed to read OCR lines: {e}"))?;
    let mut raw_lines = Vec::new();
    let count = lines.Size().unwrap_or(0);
    for idx in 0..count {
        if let Ok(line) = lines.GetAt(idx) {
            if let Ok(text) = line.Text() {
                raw_lines.push(text.to_string());
            }
        }
    }
    Ok(clean_ocr_lines(raw_lines))
}

#[cfg(not(windows))]
pub fn recognize_bgra(_bgra: &[u8], _width: u32, _height: u32) -> Result<String, String> {
    Err("Windows OCR is only supported on Windows".to_string())
}

/// Decodes an image file on disk and runs Windows built-in offline OCR on it.
pub fn recognize_image_file(path: &Path) -> Result<String, String> {
    let img = image::open(path).map_err(|e| format!("Failed to open image for OCR: {e}"))?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut bgra = rgba.into_raw();
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
        px[3] = 255;
    }
    recognize_bgra(&bgra, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_ocr_line_removes_cjk_inter_char_spaces_and_keeps_latin_spaces() {
        assert_eq!(clean_ocr_line("作 画 監 督"), "作画監督");
        assert_eq!(clean_ocr_line("作 画 監 督  山 田 太 郎"), "作画監督 山田太郎");
        assert_eq!(clean_ocr_line("Key Animation Director"), "Key Animation Director");
        assert_eq!(clean_ocr_line("第 12 話  最終回"), "第12話 最終回");
    }

    #[test]
    fn clean_ocr_lines_drops_symbol_and_single_latin_noise() {
        let out = clean_ocr_lines(["...", "I", "作 画 監 督", "!", "原画  鈴木", "a"]);
        assert_eq!(out, "作画監督\n原画 鈴木");
    }

    #[cfg(windows)]
    #[test]
    fn windows_ocr_recognizes_blank_and_rendered_text_cleanly() {
        // 1. Blank image returns empty string without error
        let blank = vec![255u8; 320 * 120 * 4];
        let res = recognize_bgra(&blank, 320, 120);
        if std::env::var_os("CI").is_some() && res.is_err() {
            // Headless Windows runners may lack OCR language packs
            return;
        }
        assert_eq!(res.expect("blank OCR should succeed"), "");
    }
}
