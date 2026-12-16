use std::io::Cursor;
use std::path::Path;

/// Reads an image from the Windows clipboard and encodes it as PNG bytes `(png_bytes, width, height)`.
/// Tries registered `"PNG"` clipboard format first (lossless + alpha), then falls back to `CF_DIB`
/// (32bpp BGRA / 24bpp BGR, bottom-up or top-down).
#[cfg(windows)]
pub fn read_clipboard_image_png() -> Option<(Vec<u8>, u32, u32)> {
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
                            return Some((bytes, img.width(), img.height()));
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
fn dib_to_png(dib: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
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

    let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
    match bpp {
        32 if compression == BI_RGB.0 || compression == BI_BITFIELDS.0 => {
            let stride = (w as usize) * 4;
            if pixels.len() < stride * (h as usize) {
                return None;
            }
            // Check whether any pixel has non-zero alpha; many Windows apps leave alpha=0 in CF_DIB.
            let has_alpha = pixels[..stride * (h as usize)]
                .chunks_exact(4)
                .any(|p| p[3] != 0);
            for y in 0..(h as usize) {
                let src_y = if top_down { y } else { (h as usize) - 1 - y };
                let src_row = &pixels[src_y * stride..(src_y + 1) * stride];
                let dst_row = &mut rgba[y * stride..(y + 1) * stride];
                for x in 0..(w as usize) {
                    let s = x * 4;
                    dst_row[s] = src_row[s + 2];
                    dst_row[s + 1] = src_row[s + 1];
                    dst_row[s + 2] = src_row[s];
                    dst_row[s + 3] = if has_alpha { src_row[s + 3] } else { 255 };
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
                let dst_row = &mut rgba[y * (w as usize) * 4..(y + 1) * (w as usize) * 4];
                for x in 0..(w as usize) {
                    let s = x * 3;
                    let d = x * 4;
                    dst_row[d] = src_row[s + 2];
                    dst_row[d + 1] = src_row[s + 1];
                    dst_row[d + 2] = src_row[s];
                    dst_row[d + 3] = 255;
                }
            }
        }
        _ => {
            // Fallback: wrap DIB with a 14-byte BITMAPFILEHEADER so the `image` crate can decode
            // indexed / RLE / 16bpp / DIBV5 formats cleanly.
            let total_size = (14 + dib.len()) as u32;
            let file_offset = (14 + pixel_offset) as u32;
            let mut bmp = Vec::with_capacity(14 + dib.len());
            bmp.extend_from_slice(b"BM");
            bmp.extend_from_slice(&total_size.to_le_bytes());
            bmp.extend_from_slice(&0u32.to_le_bytes());
            bmp.extend_from_slice(&file_offset.to_le_bytes());
            bmp.extend_from_slice(dib);
            let decoded = image::load_from_memory_with_format(&bmp, image::ImageFormat::Bmp).ok()?;
            let mut out = Cursor::new(Vec::new());
            decoded.write_to(&mut out, image::ImageFormat::Png).ok()?;
            return Some((out.into_inner(), decoded.width(), decoded.height()));
        }
    }

    let img = image::RgbaImage::from_raw(w, h, rgba)?;
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut out, image::ImageFormat::Png)
        .ok()?;
    Some((out.into_inner(), w, h))
}

/// Writes an image file to the Windows clipboard in BOTH `CF_DIB` (universal paste compatibility)
/// and registered `"PNG"` format (lossless + alpha).
#[cfg(windows)]
pub fn write_clipboard_image_from_path(path: &Path) -> bool {
    use windows::Win32::Foundation::{GlobalFree, HANDLE};
    use windows::Win32::Graphics::Gdi::{BITMAPINFOHEADER, BI_RGB};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows_core::w;

    const CF_DIB: u32 = 8;

    let Ok(img) = image::open(path) else {
        return false;
    };
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return false;
    }

    // Encode PNG bytes
    let mut png_cursor = Cursor::new(Vec::new());
    let png_bytes = if img.write_to(&mut png_cursor, image::ImageFormat::Png).is_ok() {
        Some(png_cursor.into_inner())
    } else {
        None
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
            if OpenClipboard(None).is_ok() {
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
pub fn read_clipboard_image_png() -> Option<(Vec<u8>, u32, u32)> {
    None
}

#[cfg(not(windows))]
pub fn write_clipboard_image_from_path(_path: &Path) -> bool {
    false
}
