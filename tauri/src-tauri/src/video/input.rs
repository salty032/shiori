//! Input selection, capture settings and source reports shared by both clip modes.
use super::ffmpeg::RecordingEncoder;
use super::frames::{video_bitrate_for, SourceFrame};
use crate::browser::{
    bridge::BrowserWindowRect,
    ws_server::{ExtensionMessage, TabSource, VideoRect},
};
use crate::capture::pipeline::{compute_video_crop, CropRect};
use crate::win32::display::{
    display_at_point, enumerate_displays, find_browser_window_at_video, DipRect, DisplayInfo,
    PhysicalRect,
};
use crate::win32::wgc::{
    window_target_can_contain_video, WgcCrop, WgcRecordingConfig, WgcWindowTarget,
};

pub(super) struct Target {
    pub display: DisplayInfo,
    pub crop: CropRect,
    pub window: WgcWindowTarget,
    pub pid: u32,
}

pub(super) enum TargetError {
    Display,
    Crop,
    Window,
}

pub(super) fn locate(
    browser_win: BrowserWindowRect,
    video_rect: VideoRect,
    browser_fs: bool,
) -> Result<Target, TargetError> {
    let displays = enumerate_displays();
    let center_x = browser_win.left + browser_win.width / 2.0;
    let center_y = browser_win.top + browser_win.height / 2.0;
    let display = display_at_point(&displays, center_x, center_y)
        .cloned()
        .ok_or(TargetError::Display)?;
    let phys_crop = compute_video_crop(
        browser_win,
        video_rect,
        browser_fs,
        display.physical.width as u32,
        display.physical.height as u32,
        display.clone(),
    )
    .ok_or(TargetError::Crop)?;
    let w = compute_video_crop(
        browser_win,
        video_rect,
        browser_fs,
        display.dip.width.round().max(1.0) as u32,
        display.dip.height.round().max(1.0) as u32,
        display.clone(),
    )
    .and_then(|dip_crop| {
        let video_dip = DipRect {
            x: display.dip.x + f64::from(dip_crop.x),
            y: display.dip.y + f64::from(dip_crop.y),
            width: f64::from(dip_crop.w),
            height: f64::from(dip_crop.h),
        };
        let browser_dip = DipRect {
            x: browser_win.left,
            y: browser_win.top,
            width: browser_win.width,
            height: browser_win.height,
        };
        find_browser_window_at_video(&displays, video_dip, browser_dip)
    })
    .ok_or(TargetError::Window)?;
    let even_w = (phys_crop.w & !1).max(2);
    let even_h = (phys_crop.h & !1).max(2);
    let window = WgcWindowTarget {
        hwnd: w.hwnd,
        video_screen_rect: PhysicalRect {
            x: display.physical.x + phys_crop.x as i32,
            y: display.physical.y + phys_crop.y as i32,
            width: phys_crop.w as i32,
            height: phys_crop.h as i32,
        },
        window_rect: w.window_rect,
        extended_bounds: w.extended_bounds,
    };
    if !window_target_can_contain_video(window, even_w, even_h) {
        return Err(TargetError::Window);
    }

    Ok(Target {
        display,
        crop: phys_crop,
        window,
        pid: w.pid,
    })
}

pub(super) fn capture_settings(
    phys_crop: &CropRect,
    encoder: RecordingEncoder,
    resize: crate::types::CaptureResize,
    supply_fps: f64,
    tc: &crate::browser::bridge::CaptureTimecode,
) -> (WgcCrop, WgcRecordingConfig) {
    let output_size = super::recorder::resolve_video_output_size(
        phys_crop.w,
        phys_crop.h,
        phys_crop.inset,
        resize,
        tc.video_size,
    );
    let hint = fps_from_period(tc.frame_dur_ms);
    (
        WgcCrop {
            x: phys_crop.x,
            y: phys_crop.y,
            width: phys_crop.w,
            height: phys_crop.h,
        },
        WgcRecordingConfig {
            video_bitrate_bps: video_bitrate_for(supply_fps, hint),
            encoder,
            output_size,
        },
    )
}

pub(super) fn fps_from_period(ms: Option<f64>) -> Option<f64> {
    ms.map(|d| 1000.0 / d).filter(|f| (1.0..=240.0).contains(f))
}

pub(super) fn frame_report(msg: ExtensionMessage) -> Option<(TabSource, SourceFrame)> {
    let ExtensionMessage::Frame {
        source,
        media_time,
        display_at,
        presented_frames,
        seek_id,
        presented_at,
        called_at,
        thumb,
    } = msg
    else {
        return None;
    };
    Some((
        source,
        SourceFrame {
            media_time,
            display_at,
            presented_at,
            called_at,
            presented_frames: presented_frames.map(|v| v.round() as i64),
            seek_id,
            thumb,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::bridge::CaptureTimecode;
    use crate::types::CaptureResize;

    #[test]
    fn capture_uses_the_same_geometry_and_source_rate_with_either_supply_estimate() {
        let tc = CaptureTimecode {
            source: TabSource {
                client: 2,
                tab: Some(3),
            },
            title: String::new(),
            url: None,
            current_time: None,
            video_size: None,
            frame_dur_ms: Some(1000. / 24.),
        };
        let crop = CropRect {
            x: 11,
            y: 22,
            w: 1920,
            h: 1080,
            inset: 0,
        };
        for supply in [60., 90.] {
            let (region, config) = capture_settings(
                &crop,
                RecordingEncoder::Libvpx,
                CaptureResize::Hd,
                supply,
                &tc,
            );
            assert_eq!(
                (region.x, region.y, region.width, region.height),
                (11, 22, 1920, 1080)
            );
            assert_eq!(config.output_size, Some((1280, 720)));
            assert_eq!(
                config.video_bitrate_bps,
                video_bitrate_for(supply, Some(24.))
            );
        }
        for period in [0., -10., f64::NAN, f64::INFINITY] {
            assert_eq!(fps_from_period(Some(period)), None);
        }
    }
}
