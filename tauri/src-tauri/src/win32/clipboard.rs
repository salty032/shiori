use std::path::Path;

/// Decoded clipboard image ready for fast persistence + in-memory thumbnail generation.
pub struct ClipboardImage {
    pub png_bytes: Vec<u8>,
    pub rgb: Option<image::RgbImage>,
    pub width: u32,
    pub height: u32,
}

fn encode_fast_png_rgba(w: u32, h: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    use image::ImageEncoder;
    let mut buf = Vec::with_capacity((w as usize) * (h as usize));
    let encoder = PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, FilterType::Sub);
    encoder
        .write_image(rgba, w, h, image::ExtendedColorType::Rgba8)
        .ok()?;
    Some(buf)
}

fn encode_fast_png_rgb(rgb: &image::RgbImage) -> Option<Vec<u8>> {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    use image::ImageEncoder;
    let mut buf = Vec::with_capacity((rgb.width() as usize) * (rgb.height() as usize));
    let encoder = PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, FilterType::Sub);
    encoder
        .write_image(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .ok()?;
    Some(buf)
}

fn extract_channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max_val = mask >> shift;
    let val = (pixel & mask) >> shift;
    if max_val == 255 {
        val as u8
    } else if max_val == 0 {
        0
    } else {
        ((val as u64 * 255 + (max_val as u64 / 2)) / max_val as u64) as u8
    }
}

/// Reads an image from the Windows clipboard and returns PNG bytes + in-memory RGB for thumbnailing.
/// Tries registered `"PNG"` clipboard format first (lossless + alpha), then falls back to `CF_DIB`
/// (32bpp `BI_RGB`/`BI_BITFIELDS`, 24bpp `BI_RGB`, and BMP-crate fallback for indexed/16bpp/RLE).
#[cfg(windows)]
pub fn read_clipboard_image_png() -> Option<ClipboardImage> {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::Graphics::Gdi::BITMAPINFOHEADER;
    use windows::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
        RegisterClipboardFormatW,
    };
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows_core::w;

    const CF_DIB: u32 = 8;

    unsafe {
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        if !opened {
            return None;
        }

        struct ClipGuard;
        impl Drop for ClipGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = CloseClipboard();
                }
            }
        }
        let _guard = ClipGuard;

        // 1. Prefer registered "PNG" format when available
        let png_fmt = RegisterClipboardFormatW(w!("PNG"));
        if png_fmt != 0 && IsClipboardFormatAvailable(png_fmt).is_ok() {
            if let Ok(handle) = GetClipboardData(png_fmt) {
                let hglobal = HGLOBAL(handle.0);
                let size = GlobalSize(hglobal);
                if size > 8 {
                    let ptr = GlobalLock(hglobal) as *const u8;
                    if !ptr.is_null() {
                        let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
                        let _ = GlobalUnlock(hglobal);
                        if let Ok(img) = image::load_from_memory(&bytes) {
                            let width = img.width();
                            let height = img.height();
                            let rgb = crate::capture::thumb::preview_rgb(img);
                            return Some(ClipboardImage {
                                png_bytes: bytes,
                                rgb: Some(rgb),
                                width,
                                height,
                            });
                        }
                    }
                }
            }
        }

        // 2. Fall back to CF_DIB (standard Windows screenshot / browser copy format)
        if IsClipboardFormatAvailable(CF_DIB).is_err() {
            return None;
        }
        let handle = GetClipboardData(CF_DIB).ok()?;
        let hglobal = HGLOBAL(handle.0);
        let size = GlobalSize(hglobal);
        if size < std::mem::size_of::<BITMAPINFOHEADER>() {
            return None;
        }
        let ptr = GlobalLock(hglobal) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let dib = std::slice::from_raw_parts(ptr, size).to_vec();
        let _ = GlobalUnlock(hglobal);

        dib_to_png(&dib)
    }
}

/// Decodes an in-memory Windows DIB (`BITMAPINFOHEADER` + optional masks/palette + pixels) to PNG.
#[cfg(windows)]
fn dib_to_png(dib: &[u8]) -> Option<ClipboardImage> {
    use windows::Win32::Graphics::Gdi::{BITMAPINFOHEADER, BI_BITFIELDS, BI_RGB};

    if dib.len() < std::mem::size_of::<BITMAPINFOHEADER>() {
        return None;
    }
    let header: BITMAPINFOHEADER =
        unsafe { std::ptr::read_unaligned(dib.as_ptr() as *const BITMAPINFOHEADER) };
    let header_size = header.biSize as usize;
    if header_size < std::mem::size_of::<BITMAPINFOHEADER>() || header_size > dib.len() {
        return None;
    }
    let width = header.biWidth;
    let height_signed = header.biHeight;
    if width <= 0 || height_signed == 0 {
        return None;
    }
    let w = width as u32;
    let h = height_signed.unsigned_abs();
    if w > 16_384 || h > 16_384 {
        return None;
    }
    let top_down = height_signed < 0;
    let bpp = header.biBitCount;
    let compression = header.biCompression;

    // Parse optional bitfield masks (BI_BITFIELDS with 40-byte header stores 3 DWORDs right after
    // BITMAPINFOHEADER; BITMAPV4HEADER/V5HEADER >= 56 bytes store R/G/B/A masks at offsets 40..56).
    let read_u32_le = |offset: usize| -> Option<u32> {
        let slice = dib.get(offset..offset + 4)?;
        Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    };
    let bitfield_masks: Option<(u32, u32, u32, u32)> = if compression == BI_BITFIELDS.0 {
        let r = read_u32_le(40)?;
        let g = read_u32_le(44)?;
        let b = read_u32_le(48)?;
        let a = if header_size >= 56 {
            read_u32_le(52).unwrap_or(0)
        } else {
            0
        };
        Some((r, g, b, a))
    } else {
        None
    };

    // Pixel offset after header + optional bitfield masks + optional color table
    let mut pixel_offset = header_size;
    if compression == BI_BITFIELDS.0 && header_size == std::mem::size_of::<BITMAPINFOHEADER>() {
        pixel_offset += 12;
    } else if bpp <= 8 {
        let colors = if header.biClrUsed > 0 {
            header.biClrUsed as usize
        } else {
            1usize << bpp
        };
        pixel_offset += colors * 4;
    }
    if pixel_offset >= dib.len() {
        return None;
    }
    let pixels = &dib[pixel_offset..];

    let pixel_count = (w as usize).checked_mul(h as usize)?;
    let mut rgba = vec![0u8; pixel_count.checked_mul(4)?];
    let mut rgb_raw = vec![0u8; pixel_count.checked_mul(3)?];
    let mut has_alpha = false;

    match bpp {
        32 if compression == BI_RGB.0 || compression == BI_BITFIELDS.0 => {
            let stride = (w as usize) * 4;
            if pixels.len() < stride * (h as usize) {
                return None;
            }
            let (r_mask, g_mask, b_mask, a_mask) =
                bitfield_masks.unwrap_or((0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000));
            let is_standard_bgra = r_mask == 0x00FF_0000
                && g_mask == 0x0000_FF00
                && b_mask == 0x0000_00FF
                && (a_mask == 0 || a_mask == 0xFF00_0000);

            if is_standard_bgra {
                has_alpha = pixels[..stride * (h as usize)]
                    .chunks_exact(4)
                    .any(|p| p[3] != 0);
                for y in 0..(h as usize) {
                    let src_y = if top_down { y } else { (h as usize) - 1 - y };
                    let src_row = &pixels[src_y * stride..(src_y + 1) * stride];
                    let dst_rgba = &mut rgba[y * stride..(y + 1) * stride];
                    let dst_rgb = &mut rgb_raw[y * (w as usize) * 3..(y + 1) * (w as usize) * 3];
                    for x in 0..(w as usize) {
                        let s = x * 4;
                        let r = src_row[s + 2];
                        let g = src_row[s + 1];
                        let b = src_row[s];
                        let a = if has_alpha { src_row[s + 3] } else { 255 };
                        dst_rgba[s] = r;
                        dst_rgba[s + 1] = g;
                        dst_rgba[s + 2] = b;
                        dst_rgba[s + 3] = a;
                        let d3 = x * 3;
                        dst_rgb[d3] = r;
                        dst_rgb[d3 + 1] = g;
                        dst_rgb[d3 + 2] = b;
                    }
                }
            } else {
                let effective_a_mask = if a_mask != 0 {
                    a_mask
                } else {
                    !(r_mask | g_mask | b_mask)
                };
                if effective_a_mask != 0 {
                    has_alpha = pixels[..stride * (h as usize)]
                        .chunks_exact(4)
                        .any(|p| {
                            let px = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
                            (px & effective_a_mask) != 0
                        });
                }
                for y in 0..(h as usize) {
                    let src_y = if top_down { y } else { (h as usize) - 1 - y };
                    let src_row = &pixels[src_y * stride..(src_y + 1) * stride];
                    let dst_rgba = &mut rgba[y * stride..(y + 1) * stride];
                    let dst_rgb = &mut rgb_raw[y * (w as usize) * 3..(y + 1) * (w as usize) * 3];
                    for x in 0..(w as usize) {
                        let s = x * 4;
                        let px = u32::from_le_bytes([
                            src_row[s],
                            src_row[s + 1],
                            src_row[s + 2],
                            src_row[s + 3],
                        ]);
                        let r = extract_channel(px, r_mask);
                        let g = extract_channel(px, g_mask);
                        let b = extract_channel(px, b_mask);
                        let a = if has_alpha {
                            extract_channel(px, effective_a_mask)
                        } else {
                            255
                        };
                        dst_rgba[s] = r;
                        dst_rgba[s + 1] = g;
                        dst_rgba[s + 2] = b;
                        dst_rgba[s + 3] = a;
                        let d3 = x * 3;
                        dst_rgb[d3] = r;
                        dst_rgb[d3 + 1] = g;
                        dst_rgb[d3 + 2] = b;
                    }
                }
            }
        }
        24 if compression == BI_RGB.0 => {
            let stride = ((w as usize) * 3 + 3) & !3;
            if pixels.len() < stride * (h as usize) {
                return None;
            }
            for y in 0..(h as usize) {
                let src_y = if top_down { y } else { (h as usize) - 1 - y };
                let src_row = &pixels[src_y * stride..(src_y + 1) * stride];
                let dst_rgb = &mut rgb_raw[y * (w as usize) * 3..(y + 1) * (w as usize) * 3];
                for x in 0..(w as usize) {
                    let s = x * 3;
                    dst_rgb[s] = src_row[s + 2];
                    dst_rgb[s + 1] = src_row[s + 1];
                    dst_rgb[s + 2] = src_row[s];
                }
            }
        }
        _ => {
            // Fallback: wrap DIB with a 14-byte BITMAPFILEHEADER so the `image` crate (`bmp`
            // feature) can decode indexed / RLE / 16bpp / DIBV5 formats cleanly.
            let total_size = (14 + dib.len()) as u32;
            let file_offset = (14 + pixel_offset) as u32;
            let mut bmp = Vec::with_capacity(14 + dib.len());
            bmp.extend_from_slice(b"BM");
            bmp.extend_from_slice(&total_size.to_le_bytes());
            bmp.extend_from_slice(&0u32.to_le_bytes());
            bmp.extend_from_slice(&file_offset.to_le_bytes());
            bmp.extend_from_slice(dib);
            let decoded =
                image::load_from_memory_with_format(&bmp, image::ImageFormat::Bmp).ok()?;
            let dw = decoded.width();
            let dh = decoded.height();
            let rgb = crate::capture::thumb::preview_rgb(decoded.clone());
            let png_bytes = if decoded.color().has_alpha() {
                let rgba_img = decoded.to_rgba8();
                encode_fast_png_rgba(dw, dh, rgba_img.as_raw())?
            } else {
                encode_fast_png_rgb(&rgb)?
            };
            return Some(ClipboardImage {
                png_bytes,
                rgb: Some(rgb),
                width: dw,
                height: dh,
            });
        }
    }

    let (rgb, png_bytes) = if has_alpha {
        drop(rgb_raw);
        let png = encode_fast_png_rgba(w, h, &rgba)?;
        let image = image::RgbaImage::from_raw(w, h, rgba)?;
        (crate::capture::thumb::preview_rgb(image.into()), png)
    } else {
        let rgb = image::RgbImage::from_raw(w, h, rgb_raw)?;
        let png = encode_fast_png_rgb(&rgb)?;
        (rgb, png)
    };
    Some(ClipboardImage {
        png_bytes,
        rgb: Some(rgb),
        width: w,
        height: h,
    })
}

/// Writes an image file to the Windows clipboard in BOTH `CF_DIB` (universal paste compatibility)
/// and registered `"PNG"` format (lossless + alpha).
#[cfg(windows)]
pub fn write_clipboard_image_from_path(path: &Path, owner: Option<isize>) -> bool {
    use windows::Win32::Foundation::{GlobalFree, HANDLE};
    use windows::Win32::Graphics::Gdi::{BITMAPINFOHEADER, BI_RGB};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows_core::w;

    const CF_DIB: u32 = 8;

    let Some(owner) = owner.filter(|h| *h != 0) else {
        return false;
    };
    let hwnd = windows::Win32::Foundation::HWND(owner as *mut _);
    // Read raw file bytes once: if already PNG, reuse directly for the "PNG" clipboard format
    // instead of decoding and re-encoding 4K PNGs with slow default compression.
    let Ok(file_bytes) = std::fs::read(path) else {
        return false;
    };
    let is_png = file_bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    let Ok(img) = image::load_from_memory(&file_bytes) else {
        return false;
    };
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return false;
    }

    let png_bytes = if is_png {
        Some(file_bytes)
    } else {
        encode_fast_png_rgba(w, h, rgba.as_raw())
    };

    // Build bottom-up 32bpp BGRA CF_DIB buffer
    let header_size = std::mem::size_of::<BITMAPINFOHEADER>();
    let pixel_bytes = (w as usize) * (h as usize) * 4;
    let mut dib = vec![0u8; header_size + pixel_bytes];
    let header = BITMAPINFOHEADER {
        biSize: header_size as u32,
        biWidth: w as i32,
        biHeight: h as i32, // bottom-up (maximum app compatibility)
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: pixel_bytes as u32,
        biXPelsPerMeter: 0,
        biYPelsPerMeter: 0,
        biClrUsed: 0,
        biClrImportant: 0,
    };
    unsafe {
        std::ptr::write_unaligned(dib.as_mut_ptr() as *mut BITMAPINFOHEADER, header);
    }
    let dst_pixels = &mut dib[header_size..];
    let raw = rgba.as_raw();
    let stride = (w as usize) * 4;
    for y in 0..(h as usize) {
        let src_row = &raw[y * stride..(y + 1) * stride];
        let dst_y = (h as usize) - 1 - y;
        let dst_row = &mut dst_pixels[dst_y * stride..(dst_y + 1) * stride];
        for x in 0..(w as usize) {
            let i = x * 4;
            dst_row[i] = src_row[i + 2];
            dst_row[i + 1] = src_row[i + 1];
            dst_row[i + 2] = src_row[i];
            dst_row[i + 3] = src_row[i + 3];
        }
    }

    unsafe {
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(Some(hwnd)).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        if !opened {
            return false;
        }

        struct ClipGuard;
        impl Drop for ClipGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = CloseClipboard();
                }
            }
        }
        let _guard = ClipGuard;

        if EmptyClipboard().is_err() {
            return false;
        }

        let put_format = |fmt: u32, data: &[u8]| -> bool {
            let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, data.len()) else {
                return false;
            };
            let ptr = GlobalLock(hmem) as *mut u8;
            if ptr.is_null() {
                let _ = GlobalFree(Some(hmem));
                return false;
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
            let _ = GlobalUnlock(hmem);
            if SetClipboardData(fmt, Some(HANDLE(hmem.0))).is_err() {
                let _ = GlobalFree(Some(hmem));
                return false;
            }
            true
        };

        let dib_ok = put_format(CF_DIB, &dib);
        if let Some(ref png) = png_bytes {
            let png_fmt = RegisterClipboardFormatW(w!("PNG"));
            if png_fmt != 0 {
                let _ = put_format(png_fmt, png);
            }
        }
        dib_ok
    }
}

#[cfg(not(windows))]
pub fn read_clipboard_image_png() -> Option<ClipboardImage> {
    None
}

#[cfg(not(windows))]
pub fn write_clipboard_image_from_path(_path: &Path, _owner: Option<isize>) -> bool {
    false
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{BITMAPINFOHEADER, BI_BITFIELDS, BI_RGB};

    #[test]
    fn missing_owner_refuses_copy_before_opening_clipboard() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.png");
        image::RgbImage::new(2, 2).save(&path).unwrap();
        assert!(!write_clipboard_image_from_path(&path, None));
        assert!(!write_clipboard_image_from_path(&path, Some(0)));
    }

    #[test]
    fn dib_to_png_handles_bi_bitfields_rgba_masks_and_8bpp_fallback() {
        // 1. 1x1 32bpp BI_BITFIELDS with RGBA masks (R=0x000000FF, G=0x0000FF00, B=0x00FF0000)
        let header_size = std::mem::size_of::<BITMAPINFOHEADER>();
        let mut dib = vec![0u8; header_size + 12 + 4];
        let hdr = BITMAPINFOHEADER {
            biSize: header_size as u32,
            biWidth: 1,
            biHeight: -1, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_BITFIELDS.0,
            biSizeImage: 4,
            ..Default::default()
        };
        unsafe {
            std::ptr::write_unaligned(dib.as_mut_ptr() as *mut BITMAPINFOHEADER, hdr);
        }
        dib[40..44].copy_from_slice(&0x0000_00FFu32.to_le_bytes()); // R
        dib[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes()); // G
        dib[48..52].copy_from_slice(&0x00FF_0000u32.to_le_bytes()); // B
        dib[52..56].copy_from_slice(&[10, 20, 30, 0]); // R=10, G=20, B=30
        let decoded = dib_to_png(&dib).expect("BI_BITFIELDS decode");
        assert_eq!((decoded.width, decoded.height), (1, 1));
        let px = decoded.rgb.unwrap().get_pixel(0, 0).0;
        assert_eq!(px, [10, 20, 30]);

        // 2. 1x1 8bpp indexed DIB -> exercises `image` BMP fallback (requires `"bmp"` feature)
        let mut dib8 = vec![0u8; header_size + 4 + 4]; // 1 palette color + 4-byte padded row
        let hdr8 = BITMAPINFOHEADER {
            biSize: header_size as u32,
            biWidth: 1,
            biHeight: 1,
            biPlanes: 1,
            biBitCount: 8,
            biCompression: BI_RGB.0,
            biSizeImage: 4,
            biClrUsed: 1,
            ..Default::default()
        };
        unsafe {
            std::ptr::write_unaligned(dib8.as_mut_ptr() as *mut BITMAPINFOHEADER, hdr8);
        }
        // Palette entry 0: BGRA = (40, 50, 60, 0) -> RGB = (60, 50, 40)
        dib8[40..44].copy_from_slice(&[40, 50, 60, 0]);
        dib8[44] = 0; // pixel index 0
        let decoded8 = dib_to_png(&dib8).expect("8bpp BMP fallback decode");
        assert_eq!((decoded8.width, decoded8.height), (1, 1));
        let px8 = decoded8.rgb.unwrap().get_pixel(0, 0).0;
        assert_eq!(px8, [60, 50, 40]);
    }
}
