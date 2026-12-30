#[derive(Debug, Clone, Copy)]
pub struct DipRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhysicalRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone)]
pub struct DisplayInfo {
    pub physical: PhysicalRect,
    pub work: PhysicalRect,
    pub dip: DipRect,
    pub scale_factor: f64,
    pub device_name: String,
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
    let rx = x_dip.round();
    let ry = y_dip.round();
    if let Some(exact) = displays.iter().find(|d| {
        rx >= d.dip.x
            && rx < d.dip.x + d.dip.width
            && ry >= d.dip.y
            && ry < d.dip.y + d.dip.height
    }) {
        return Some(exact);
    }
    // Distance to nearest point on each display rectangle (matching Electron getDisplayNearestPoint)
    displays.iter().min_by(|a, b| {
        let dist = |d: &DisplayInfo| {
            let nx = rx.clamp(d.dip.x, d.dip.x + d.dip.width);
            let ny = ry.clamp(d.dip.y, d.dip.y + d.dip.height);
            (rx - nx).hypot(ry - ny)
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
        .or_else(|| {
            displays.iter().min_by(|a, b| {
                let dist = |d: &DisplayInfo| {
                    let nx = cx.clamp(d.physical.x, d.physical.x + d.physical.width) as f64;
                    let ny = cy.clamp(d.physical.y, d.physical.y + d.physical.height) as f64;
                    ((cx as f64) - nx).hypot((cy as f64) - ny)
                };
                dist(a)
                    .partial_cmp(&dist(b))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
        });
    if let Some(d) = matched {
        d.to_dip(rect)
    } else {
        DipRect {
            x: rect.x as f64,
            y: rect.y as f64,
            width: rect.width as f64,
            height: rect.height as f64,
        }
    }
}

impl DisplayInfo {
    pub fn to_dip(&self, rect: PhysicalRect) -> DipRect {
        DipRect {
            x: self.dip.x + (rect.x - self.physical.x) as f64 / self.scale_factor,
            y: self.dip.y + (rect.y - self.physical.y) as f64 / self.scale_factor,
            width: rect.width as f64 / self.scale_factor,
            height: rect.height as f64 / self.scale_factor,
        }
    }
}

struct Monitor {
    bounds: PhysicalRect,
    work: PhysicalRect,
    scale: f64,
    name: String,
}

/// Computes DIP bounding boxes from raw physical monitor rects and DPI scale factors
/// matching Chromium's `ScreenWin` multi-monitor layout (primary monitor anchored at (0,0),
/// adjacent monitors placed along shared physical edges so mixed-DPI setups never overlap).
fn build_display_infos(raw: &[Monitor]) -> Vec<DisplayInfo> {
    if raw.is_empty() {
        return Vec::new();
    }
    let primary_idx = raw
        .iter()
        .position(|m| m.bounds.x == 0 && m.bounds.y == 0)
        .unwrap_or(0);
    let primary_scale = raw[primary_idx].scale.max(1.0);

    let mut placed: Vec<Option<DisplayInfo>> = vec![None; raw.len()];
    let Monitor { bounds: pr, scale: ps, ref name, work } = raw[primary_idx];
    placed[primary_idx] = Some(DisplayInfo {
        physical: pr,
        work,
        dip: DipRect {
            x: (pr.x as f64) / ps,
            y: (pr.y as f64) / ps,
            width: (pr.width as f64) / ps,
            height: (pr.height as f64) / ps,
        },
        scale_factor: ps,
        device_name: name.clone(),
    });

    for _ in 0..raw.len() {
        let mut progress = false;
        for i in 0..raw.len() {
            if placed[i].is_some() {
                continue;
            }
            let Monitor { bounds: phys, scale, ref name, work } = raw[i];
            let scale = scale.max(1.0);
            let dip_w = (phys.width as f64) / scale;
            let dip_h = (phys.height as f64) / scale;

            let mut found_origin: Option<(f64, f64)> = None;
            for neighbor in placed.iter().flatten() {
                let np = neighbor.physical;
                let nd = neighbor.dip;
                let ns = neighbor.scale_factor;
                let y_overlaps = phys.y < np.y + np.height && phys.y + phys.height > np.y;
                let x_overlaps = phys.x < np.x + np.width && phys.x + phys.width > np.x;
                if phys.x == np.x + np.width && y_overlaps {
                    found_origin = Some((nd.x + nd.width, nd.y + (phys.y - np.y) as f64 / ns));
                    break;
                }
                if phys.x + phys.width == np.x && y_overlaps {
                    found_origin = Some((nd.x - dip_w, nd.y + (phys.y - np.y) as f64 / ns));
                    break;
                }
                if phys.y == np.y + np.height && x_overlaps {
                    found_origin = Some((nd.x + (phys.x - np.x) as f64 / ns, nd.y + nd.height));
                    break;
                }
                if phys.y + phys.height == np.y && x_overlaps {
                    found_origin = Some((nd.x + (phys.x - np.x) as f64 / ns, nd.y - dip_h));
                    break;
                }
            }
            if let Some((dx, dy)) = found_origin {
                placed[i] = Some(DisplayInfo {
                    physical: phys,
                    work,
                    dip: DipRect {
                        x: dx,
                        y: dy,
                        width: dip_w,
                        height: dip_h,
                    },
                    scale_factor: scale,
                    device_name: name.clone(),
                });
                progress = true;
            }
        }
        if !progress {
            break;
        }
    }

    for i in 0..raw.len() {
        if placed[i].is_none() {
            let Monitor { bounds: phys, scale, ref name, work } = raw[i];
            let scale = scale.max(1.0);
            placed[i] = Some(DisplayInfo {
                physical: phys,
                work,
                dip: DipRect {
                    x: (phys.x as f64) / primary_scale,
                    y: (phys.y as f64) / primary_scale,
                    width: (phys.width as f64) / scale,
                    height: (phys.height as f64) / scale,
                },
                scale_factor: scale,
                device_name: name.clone(),
            });
        }
    }

    placed.into_iter().flatten().collect()
}

#[cfg(windows)]
pub fn enumerate_displays() -> Vec<DisplayInfo> {
    use windows::Win32::Foundation::{LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
    };
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows_core::BOOL;

    unsafe extern "system" fn callback(
        hmon: HMONITOR,
        _hdc: HDC,
        _rc: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let out = &mut *(data.0 as *mut Vec<Monitor>);
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmon, &mut mi.monitorInfo).as_bool() {
            let mut dpi_x: u32 = 96;
            let mut dpi_y: u32 = 96;
            let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
            let scale = (dpi_x.max(96) as f64) / 96.0;
            let rc = mi.monitorInfo.rcMonitor;
            let phys = PhysicalRect {
                x: rc.left,
                y: rc.top,
                width: (rc.right - rc.left).max(1),
                height: (rc.bottom - rc.top).max(1),
            };
            let end = mi
                .szDevice
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(mi.szDevice.len());
            let device_name = String::from_utf16_lossy(&mi.szDevice[..end]);
            let area = mi.monitorInfo.rcWork;
            let work = PhysicalRect {
                x: area.left,
                y: area.top,
                width: area.right - area.left,
                height: area.bottom - area.top,
            };
            out.push(Monitor { bounds: phys, work, scale, name: device_name });
        }
        BOOL(1)
    }

    let mut raw = Vec::<Monitor>::new();
    unsafe {
        let ptr = (&mut raw as *mut Vec<Monitor>) as isize;
        let _ = EnumDisplayMonitors(None, None, Some(callback), LPARAM(ptr));
    }
    build_display_infos(&raw)
}

#[cfg(not(windows))]
pub fn enumerate_displays() -> Vec<DisplayInfo> {
    Vec::new()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCoverage {
    Clear,
    Partial,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrowserWindowInfo {
    pub hwnd: usize,
    pub pid: u32,
    pub window_rect: PhysicalRect,
    pub extended_bounds: PhysicalRect,
}

/// Checks how much of the browser video area is covered by other windows across 5 sample points.
#[cfg(windows)]
pub fn video_coverage(
    displays: &[DisplayInfo],
    video: DipRect,
    browser: DipRect,
) -> Option<VideoCoverage> {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetWindowRect, WindowFromPoint, GA_ROOT,
    };

    let points = sample_occlusion_points(video);
    let mut covered_count = 0usize;
    for (dip_x, dip_y) in points {
        let (px, py) = dip_to_physical_point(displays, dip_x, dip_y);
        let hit = unsafe { WindowFromPoint(POINT { x: px, y: py }) };
        if hit.0.is_null() {
            covered_count += 1;
            continue;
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
        if !same_rect(root_dip, browser, MATCH_TOLERANCE_DIP) || browser_pid(root).is_none() {
            covered_count += 1;
        }
    }
    if covered_count == 0 {
        Some(VideoCoverage::Clear)
    } else if covered_count >= points.len() {
        Some(VideoCoverage::Full)
    } else {
        Some(VideoCoverage::Partial)
    }
}

#[cfg(not(windows))]
pub fn video_coverage(
    _displays: &[DisplayInfo],
    _video: DipRect,
    _browser: DipRect,
) -> Option<VideoCoverage> {
    None
}

/// Checks whether another window covers the browser video area at any of 5 sample points.
/// Matches `app/src/main/capture/occlusion.ts`.
pub fn is_video_covered(
    displays: &[DisplayInfo],
    video: DipRect,
    browser: DipRect,
) -> Option<bool> {
    video_coverage(displays, video, browser).map(|c| c != VideoCoverage::Clear)
}

fn browser_executable(name: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(),
        "chrome.exe" | "msedge.exe" | "firefox.exe" | "brave.exe" | "vivaldi.exe"
        | "opera.exe" | "chromium.exe" | "waterfox.exe" | "librewolf.exe" | "zen.exe")
}

#[cfg(windows)]
fn browser_pid(hwnd: windows::Win32::Foundation::HWND) -> Option<u32> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        let result = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32,
            windows_core::PWSTR(path.as_mut_ptr()), &mut len);
        let _ = CloseHandle(process);
        result.ok()?;
        let path = String::from_utf16_lossy(&path[..len as usize]);
        browser_executable(std::path::Path::new(&path).file_name()?.to_str()?).then_some(pid)
    }
}

#[cfg(windows)]
fn inspect_browser_hwnd(
    hwnd: windows::Win32::Foundation::HWND,
    displays: &[DisplayInfo],
    browser: DipRect,
    self_pid: u32,
) -> Option<BrowserWindowInfo> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, IsIconic, IsWindowVisible,
    };

    if hwnd.0.is_null() {
        return None;
    }
    if !unsafe { IsWindowVisible(hwnd).as_bool() } || unsafe { IsIconic(hwnd).as_bool() } {
        return None;
    }
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
        return None;
    }
    let window_rect = PhysicalRect {
        x: rect.left,
        y: rect.top,
        width: rect.right - rect.left,
        height: rect.bottom - rect.top,
    };
    if window_rect.width <= 0 || window_rect.height <= 0 {
        return None;
    }
    let root_dip = physical_to_dip_rect(displays, window_rect);
    if !same_rect(root_dip, browser, MATCH_TOLERANCE_DIP) {
        return None;
    }
    let pid = browser_pid(hwnd).filter(|pid| *pid != self_pid)?;

    let mut ext = RECT::default();
    let extended_bounds = if unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut ext as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
    }
    .is_ok()
        && ext.right > ext.left
        && ext.bottom > ext.top
    {
        PhysicalRect {
            x: ext.left,
            y: ext.top,
            width: ext.right - ext.left,
            height: ext.bottom - ext.top,
        }
    } else {
        window_rect
    };

    Some(BrowserWindowInfo {
        hwnd: hwnd.0 as usize,
        pid,
        window_rect,
        extended_bounds,
    })
}

/// Resolves the top-level browser window (`HWND`, `PID`, and physical bounds) matching `browser`.
/// Tries direct `WindowFromPoint` hits first, then falls back to Z-order `EnumWindows` so the
/// browser is still found even when notifications or other windows temporarily cover the video.
#[cfg(windows)]
pub fn find_browser_window_at_video(
    displays: &[DisplayInfo],
    video: DipRect,
    browser: DipRect,
) -> Option<BrowserWindowInfo> {
    use windows::Win32::Foundation::{HWND, LPARAM, POINT};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetAncestor, WindowFromPoint, GA_ROOT,
    };
    use windows_core::BOOL;

    let self_pid = std::process::id();
    for (dip_x, dip_y) in sample_occlusion_points(video) {
        let (px, py) = dip_to_physical_point(displays, dip_x, dip_y);
        let hit = unsafe { WindowFromPoint(POINT { x: px, y: py }) };
        if hit.0.is_null() {
            continue;
        }
        let ancestor = unsafe { GetAncestor(hit, GA_ROOT) };
        let root = if ancestor.0.is_null() { hit } else { ancestor };
        if let Some(info) = inspect_browser_hwnd(root, displays, browser, self_pid) {
            return Some(info);
        }
    }

    struct SearchState<'a> {
        displays: &'a [DisplayInfo],
        browser: DipRect,
        self_pid: u32,
        found: Option<BrowserWindowInfo>,
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let state = &mut *(lparam.0 as *mut SearchState<'_>);
        if let Some(info) =
            inspect_browser_hwnd(hwnd, state.displays, state.browser, state.self_pid)
        {
            state.found = Some(info);
            return BOOL(0); // stop enumeration at top-most match
        }
        BOOL(1)
    }

    let mut state = SearchState {
        displays,
        browser,
        self_pid,
        found: None,
    };
    unsafe {
        let ptr = (&mut state as *mut SearchState<'_>) as isize;
        let _ = EnumWindows(Some(enum_cb), LPARAM(ptr));
    }
    state.found
}

#[cfg(not(windows))]
pub fn find_browser_window_at_video(
    _displays: &[DisplayInfo],
    _video: DipRect,
    _browser: DipRect,
) -> Option<BrowserWindowInfo> {
    None
}

/// Returns true if `hwnd` still refers to a live, visible, non-minimized window.
#[cfg(windows)]
pub fn is_window_usable(hwnd: usize) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindow, IsWindowVisible};

    if hwnd == 0 {
        return false;
    }
    let h = HWND(hwnd as *mut std::ffi::c_void);
    unsafe {
        IsWindow(Some(h)).as_bool()
            && IsWindowVisible(h).as_bool()
            && !IsIconic(h).as_bool()
    }
}

#[cfg(not(windows))]
pub fn is_window_usable(_hwnd: usize) -> bool {
    false
}

/// Resolves the owner PID of the top-level browser window matching `browser`.
pub fn find_browser_pid_at_video(
    displays: &[DisplayInfo],
    video: DipRect,
    browser: DipRect,
) -> Option<u32> {
    find_browser_window_at_video(displays, video, browser).map(|info| info.pid)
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
    fn same_size_desktop_apps_are_not_browser_targets() {
        for name in ["chrome.exe", "msedge.exe", "Firefox.EXE", "brave.exe", "vivaldi.exe"] {
            assert!(browser_executable(name));
        }
        for name in ["CLIPStudioPaint.exe", "msedgewebview2.exe", "Discord.exe", "notchrome.exe"] {
            assert!(!browser_executable(name));
        }
    }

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

    #[test]
    fn mixed_dpi_dual_monitor_places_secondary_without_overlap() {
        let primary = PhysicalRect { x: 0, y: 0, width: 1920, height: 1080 };
        let secondary = PhysicalRect { x: 1920, y: 0, width: 3840, height: 2160 };
        let work = PhysicalRect { y: 80, height: 2080, ..secondary };
        let displays = build_display_infos(&[
            Monitor { bounds: primary, work: primary, scale: 1.0, name: "primary".into() },
            Monitor { bounds: secondary, work, scale: 2.0, name: "secondary".into() },
        ]);
        assert_eq!(displays[1].work, work);
        assert_eq!(displays.len(), 2);
        assert_eq!(displays[0].dip.x, 0.0);
        assert_eq!(displays[0].dip.width, 1920.0);
        assert_eq!(displays[1].dip.x, 1920.0);
        assert_eq!(displays[1].dip.width, 1920.0);
        assert_eq!(displays[1].dip.height, 1080.0);
    }
}
