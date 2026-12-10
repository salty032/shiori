#[derive(Debug, Clone, Copy)]
pub struct DipRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy)]
pub struct PhysicalRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Copy)]
pub struct DisplayInfo {
    pub physical: PhysicalRect,
    pub dip: DipRect,
    pub scale_factor: f64,
}

/// Captured display bitmap in 32-bit top-down BGRA format (alpha = 255).
pub struct CapturedBitmap {
    pub bgra: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

const MATCH_TOLERANCE_DIP: f64 = 32.0;
const CORNER_INSET_RATIO: f64 = 0.1;

pub fn sample_occlusion_points(video: DipRect) -> [(f64, f64); 5] {
    let ix = video.width * CORNER_INSET_RATIO;
    let iy = video.height * CORNER_INSET_RATIO;
    let l = video.x + ix;
    let r = video.x + video.width - ix;
    let t = video.y + iy;
    let b = video.y + video.height - iy;
    [
        (
            (video.x + video.width / 2.0).round(),
            (video.y + video.height / 2.0).round(),
        ),
        (l.round(), t.round()),
        (r.round(), t.round()),
        (l.round(), b.round()),
        (r.round(), b.round()),
    ]
}

pub fn same_rect(a: DipRect, b: DipRect, tolerance: f64) -> bool {
    (a.x - b.x).abs() <= tolerance
        && (a.y - b.y).abs() <= tolerance
        && (a.width - b.width).abs() <= tolerance
        && (a.height - b.height).abs() <= tolerance
}

pub fn display_at_point<'a>(displays: &'a [DisplayInfo], x_dip: f64, y_dip: f64) -> Option<&'a DisplayInfo> {
    if let Some(exact) = displays.iter().find(|d| {
        x_dip >= d.dip.x
            && x_dip < d.dip.x + d.dip.width
            && y_dip >= d.dip.y
            && y_dip < d.dip.y + d.dip.height
    }) {
        return Some(exact);
    }
    displays.iter().min_by(|a, b| {
        let dist = |d: &DisplayInfo| {
            let cx = d.dip.x + d.dip.width / 2.0;
            let cy = d.dip.y + d.dip.height / 2.0;
            (x_dip - cx).hypot(y_dip - cy)
        };
        dist(a)
            .partial_cmp(&dist(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    })
}

pub fn dip_to_physical_point(displays: &[DisplayInfo], x_dip: f64, y_dip: f64) -> (i32, i32) {
    if let Some(d) = display_at_point(displays, x_dip, y_dip) {
        let px = d.physical.x as f64 + (x_dip - d.dip.x) * d.scale_factor;
        let py = d.physical.y as f64 + (y_dip - d.dip.y) * d.scale_factor;
        return (px.round() as i32, py.round() as i32);
    }
    (x_dip.round() as i32, y_dip.round() as i32)
}

pub fn physical_to_dip_rect(displays: &[DisplayInfo], rect: PhysicalRect) -> DipRect {
    let cx = rect.x + rect.width / 2;
    let cy = rect.y + rect.height / 2;
    let matched = displays
        .iter()
        .find(|d| {
            cx >= d.physical.x
                && cx < d.physical.x + d.physical.width
                && cy >= d.physical.y
                && cy < d.physical.y + d.physical.height
        })
        .or_else(|| displays.first());
    if let Some(d) = matched {
        DipRect {
            x: d.dip.x + (rect.x - d.physical.x) as f64 / d.scale_factor,
            y: d.dip.y + (rect.y - d.physical.y) as f64 / d.scale_factor,
            width: rect.width as f64 / d.scale_factor,
            height: rect.height as f64 / d.scale_factor,
        }
    } else {
        DipRect {
            x: rect.x as f64,
            y: rect.y as f64,
            width: rect.width as f64,
            height: rect.height as f64,
        }
    }
}

#[cfg(windows)]
pub fn enumerate_displays() -> Vec<DisplayInfo> {
    use windows::Win32::Foundation::{LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
    };
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows_core::BOOL;

    unsafe extern "system" fn callback(
        hmon: HMONITOR,
        _hdc: HDC,
        _rc: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let out = &mut *(data.0 as *mut Vec<DisplayInfo>);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            let mut dpi_x: u32 = 96;
            let mut dpi_y: u32 = 96;
            let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
            let scale = (dpi_x.max(96) as f64) / 96.0;
            let phys = PhysicalRect {
                x: mi.rcMonitor.left,
                y: mi.rcMonitor.top,
                width: (mi.rcMonitor.right - mi.rcMonitor.left).max(1),
                height: (mi.rcMonitor.bottom - mi.rcMonitor.top).max(1),
            };
            // Primary monitor origin is (0,0); Windows Chromium/Electron reports virtual DIP
            // coordinates scaled relative to each monitor's DPI.
            let dip = DipRect {
                x: (phys.x as f64) / scale,
                y: (phys.y as f64) / scale,
                width: (phys.width as f64) / scale,
                height: (phys.height as f64) / scale,
            };
            out.push(DisplayInfo {
                physical: phys,
                dip,
                scale_factor: scale,
            });
        }
        BOOL(1)
    }

    let mut displays: Vec<DisplayInfo> = Vec::new();
    unsafe {
        let ptr = (&mut displays as *mut Vec<DisplayInfo>) as isize;
        let _ = EnumDisplayMonitors(None, None, Some(callback), LPARAM(ptr));
    }
    displays
}

#[cfg(not(windows))]
pub fn enumerate_displays() -> Vec<DisplayInfo> {
    Vec::new()
}

/// Checks whether another window covers the browser video area at any of 5 sample points.
/// Matches `app/src/main/capture/occlusion.ts`.
#[cfg(windows)]
pub fn is_video_covered(
    displays: &[DisplayInfo],
    video: DipRect,
    browser: DipRect,
) -> Option<bool> {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetWindowRect, WindowFromPoint, GA_ROOT,
    };

    for (dip_x, dip_y) in sample_occlusion_points(video) {
        let (px, py) = dip_to_physical_point(displays, dip_x, dip_y);
        let hit = unsafe { WindowFromPoint(POINT { x: px, y: py }) };
        if hit.0.is_null() {
            return Some(true);
        }
        let ancestor = unsafe { GetAncestor(hit, GA_ROOT) };
        let root = if ancestor.0.is_null() { hit } else { ancestor };
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(root, &mut rect) }.is_err() {
            return None;
        }
        let root_dip = physical_to_dip_rect(
            displays,
            PhysicalRect {
                x: rect.left,
                y: rect.top,
                width: rect.right - rect.left,
                height: rect.bottom - rect.top,
            },
        );
        if !same_rect(root_dip, browser, MATCH_TOLERANCE_DIP) {
            return Some(true);
        }
    }
    Some(false)
}

#[cfg(not(windows))]
pub fn is_video_covered(
    _displays: &[DisplayInfo],
    _video: DipRect,
    _browser: DipRect,
) -> Option<bool> {
    None
}

/// Captures a single monitor's physical pixels using Win32 GDI `BitBlt(SRCCOPY | CAPTUREBLT)`.
/// Matches `app/src/main/capture/gdi-capture.ts` (~15-20ms per capture).
#[cfg(windows)]
pub fn capture_display_gdi(rect: PhysicalRect) -> Result<CapturedBitmap, String> {
    use windows::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
        GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT,
        DIB_RGB_COLORS, SRCCOPY,
    };

    if rect.width <= 0 || rect.height <= 0 {
        return Err("Invalid display capture dimensions".to_string());
    }

    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return Err("GetDC(NULL) failed".to_string());
        }

        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.is_invalid() {
            let _ = ReleaseDC(None, screen_dc);
            return Err("CreateCompatibleDC failed".to_string());
        }

        let bitmap = CreateCompatibleBitmap(screen_dc, rect.width, rect.height);
        if bitmap.is_invalid() {
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            return Err("CreateCompatibleBitmap failed".to_string());
        }

        let prev = SelectObject(mem_dc, bitmap.into());
        let blt_res = BitBlt(
            mem_dc,
            0,
            0,
            rect.width,
            rect.height,
            Some(screen_dc),
            rect.x,
            rect.y,
            SRCCOPY | CAPTUREBLT,
        );

        let result = if blt_res.is_ok() {
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: rect.width,
                    biHeight: -rect.height, // top-down BGRA
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let byte_len = (rect.width as usize) * (rect.height as usize) * 4;
            let mut pixels = vec![0u8; byte_len];
            let lines = GetDIBits(
                mem_dc,
                bitmap,
                0,
                rect.height as u32,
                Some(pixels.as_mut_ptr() as *mut std::ffi::c_void),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            if lines == rect.height {
                for chunk in pixels.chunks_exact_mut(4) {
                    chunk[3] = 255;
                }
                Ok(CapturedBitmap {
                    bgra: pixels,
                    width: rect.width as u32,
                    height: rect.height as u32,
                })
            } else {
                Err(format!("GetDIBits returned {lines} (expected {})", rect.height))
            }
        } else {
            Err("BitBlt failed".to_string())
        };

        let _ = SelectObject(mem_dc, prev);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
        result
    }
}

#[cfg(not(windows))]
pub fn capture_display_gdi(_rect: PhysicalRect) -> Result<CapturedBitmap, String> {
    Err("GDI capture is only supported on Windows".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn occlusion_points_cover_center_and_inset_corners() {
        let pts = sample_occlusion_points(DipRect {
            x: 100.0,
            y: 50.0,
            width: 1000.0,
            height: 500.0,
        });
        assert_eq!(pts[0], (600.0, 300.0));
        assert_eq!(pts[1], (200.0, 100.0));
        assert_eq!(pts[4], (1000.0, 500.0));
    }
}
