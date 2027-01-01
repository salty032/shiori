use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::Local;
use image::imageops::FilterType;
use image::{ImageBuffer, Rgb, Rgba};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::browser::bridge::{BrowserWindowRect, ExtensionBridge};
use crate::browser::ws_server::{AppToExtensionMessage, VideoRect, VideoSize};
use crate::capture::tagger::spawn_auto_tag;
use crate::capture::thumb::{create_image_thumb_from_rgb, thumb_path_for};
use crate::capture::unscale::{unscale_bilinear, UNSCALE_MAX_RESIDUAL};
use crate::db::ShioriDb;
use crate::system::settings::SettingsStore;
use crate::types::{CaptureResize, Lang};
use crate::video::recorder::StillCapture;
use crate::win32::display::{
    capture_display_gdi, display_at_point, enumerate_displays, find_browser_window_at_video,
    video_coverage, DipRect, DisplayInfo, PhysicalRect, VideoCoverage,
};
use crate::win32::wgc::{capture_display_wgc, capture_window_wgc_cropped, WgcWindowTarget};

const CAPTURE_TIMECODE_TIMEOUT_MS: u64 = 900;
const CAPTURE_FALLBACK_MAX_AGE_MS: u64 = 1500;

fn can_use_cached_target(pressed: StillCapture, current: StillCapture, age: Option<Duration>) -> bool {
    // A short recording can leave a pre-recording timecode within the normal age limit.
    pressed == StillCapture::Normal && current == StillCapture::Normal
        && age.is_some_and(|a| a <= Duration::from_millis(CAPTURE_FALLBACK_MAX_AGE_MS))
}

const FULLSCREEN_TOLERANCE_CSS_PX: f64 = 3.0;
const UNSCALE_ASPECT_TOLERANCE: f64 = 0.01;
const BLACK_FRAME_SAMPLE_W: u32 = 32;
const BLACK_FRAME_SAMPLE_H: u32 = 18;
const BLACK_FRAME_MAX_CHANNEL: u8 = 6;
const BLACK_FRAME_RENOTIFY_SECS: u64 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub inset: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureDoneEvent {
    pub id: Option<i64>,
    pub image_path: String,
}

#[derive(Clone)]
pub struct CaptureCoordinator {
    is_capturing: Arc<AtomicBool>,
    last_black_notice: Arc<Mutex<Option<Instant>>>,
}

impl Default for CaptureCoordinator {
    fn default() -> Self {
        Self {
            is_capturing: Arc::new(AtomicBool::new(false)),
            last_black_notice: Arc::new(Mutex::new(None)),
        }
    }
}

impl CaptureCoordinator {
    pub fn is_capturing(&self) -> bool {
        self.is_capturing.load(Ordering::SeqCst)
    }

    pub(crate) fn trigger_still_capture(
        &self,
        pressed: StillCapture,
        app: AppHandle,
        db: ShioriDb,
        settings: SettingsStore,
        bridge: ExtensionBridge,
    ) {
        let coord = self.clone();
        tauri::async_runtime::spawn(async move {
            coord.run_still_capture(pressed, app, db, settings, bridge).await;
        });
    }

    async fn run_still_capture(
        &self,
        pressed: StillCapture,
        app: AppHandle,
        db: ShioriDb,
        settings_store: SettingsStore,
        bridge: ExtensionBridge,
    ) {
        // Do not capture when Shiori's own window is focused or a video recording is active
        if let Some(win) = app.get_webview_window("main") {
            if win.is_focused().unwrap_or(false) {
                return;
            }
        }
        if self
            .is_capturing
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }

        struct LockGuard {
            flag: Arc<AtomicBool>,
            released: bool,
        }
        impl LockGuard {
            fn release(&mut self) {
                if !self.released {
                    self.released = true;
                    self.flag.store(false, Ordering::SeqCst);
                }
            }
        }
        impl Drop for LockGuard {
            fn drop(&mut self) {
                self.release();
            }
        }

        struct PostCaptureGuard {
            bridge: ExtensionBridge,
            sent: bool,
        }
        impl PostCaptureGuard {
            fn fire(&mut self) {
                if !self.sent {
                    self.sent = true;
                    self.bridge.hub().broadcast(&AppToExtensionMessage::PostCapture {
                        immediate: None,
                    });
                }
            }
        }
        impl Drop for PostCaptureGuard {
            fn drop(&mut self) {
                self.fire();
            }
        }

        let mut lock = LockGuard {
            flag: self.is_capturing.clone(),
            released: false,
        };
        // The recording state may have changed since the shortcut was pressed.
        let Some(state) = app.try_state::<crate::commands::AppState>() else { return };
        let current = state.recorder.still_capture();
        if current == StillCapture::Blocked || pressed == StillCapture::Blocked {
            return;
        }
        let settings = settings_store.get();
        let lang = settings.language;

        let started_at = Instant::now();
        // 1. Hide player UI and request fresh timecode from browser extension
        let mut post_guard = PostCaptureGuard {
            bridge: bridge.clone(),
            sent: false,
        };
        let latest = bridge
            .request_preferred_timecode(CAPTURE_TIMECODE_TIMEOUT_MS, true)
            .await;
        tokio::time::sleep(Duration::from_millis(20)).await;

        let source_video_size: Option<VideoSize> = latest.as_ref().and_then(|m| m.video_size);
        if let Some(ref msg) = latest {
            bridge.apply_timecode_target(msg, true);
        }

        let (tc_opt, tc_age, browser_win_opt, video_rect_opt, browser_fs) =
            bridge.snapshot_target();
        let has_fresh_tc = latest.is_some() || can_use_cached_target(pressed, current, tc_age);
        let can_capture = browser_win_opt.is_some()
            && video_rect_opt
                .map(|r| r.width > 10.0 && r.height > 10.0)
                .unwrap_or(false);

        if tc_opt.is_none() || !has_fresh_tc || !can_capture {
            bridge.send_watching_notice(
                &app,
                "warning",
                match lang {
                    Lang::Ja => "キャプチャ対象を検出できませんでした。対応サイトの動画ページを開き、ブラウザ拡張が有効になっているか確認してください。",
                    Lang::En => "Nothing to capture. Open a video page on a supported site and check that the browser extension is enabled.",
                },
                true,
            );
            return;
        }
        let tc = tc_opt.unwrap();
        let browser_win = browser_win_opt.unwrap();
        let video_rect = video_rect_opt.unwrap();

        // 2. Display resolution & occlusion check
        let displays = enumerate_displays();
        let center_x = browser_win.left + browser_win.width / 2.0;
        let center_y = browser_win.top + browser_win.height / 2.0;
        let Some(display) = display_at_point(&displays, center_x, center_y).cloned() else {
            bridge.send_watching_notice(
                &app,
                "error",
                match lang {
                    Lang::Ja => "モニター情報を取得できませんでした",
                    Lang::En => "Could not resolve target display",
                },
                false,
            );
            return;
        };

        let mut partial_window_capture: Option<(WgcWindowTarget, CropRect)> = None;
        if let Some(dip_crop) = compute_video_crop(
            browser_win,
            video_rect,
            browser_fs,
            display.dip.width.round().max(1.0) as u32,
            display.dip.height.round().max(1.0) as u32,
            display.clone(),
        ) {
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
            match video_coverage(&displays, video_dip, browser_dip) {
                Some(VideoCoverage::Full) => {
                    bridge.send_watching_notice(
                        &app,
                        "warning",
                        match lang {
                            Lang::Ja => "動画の上に別のウィンドウが重なっているので撮りませんでした",
                            Lang::En => "Not captured because another window is covering the video",
                        },
                        true,
                    );
                    return;
                }
                Some(VideoCoverage::Partial) => {
                    // Notification toast or small window covers part of the video: rescue via
                    // direct WGC browser-window capture so the overlay never appears in the shot.
                    let rescue = compute_video_crop(
                        browser_win,
                        video_rect,
                        browser_fs,
                        display.physical.width as u32,
                        display.physical.height as u32,
                        display.clone(),
                    )
                    .and_then(|phys_crop| {
                        find_browser_window_at_video(&displays, video_dip, browser_dip).map(|w| {
                            (
                                WgcWindowTarget {
                                    hwnd: w.hwnd,
                                    video_screen_rect: PhysicalRect {
                                        x: display.physical.x + phys_crop.x as i32,
                                        y: display.physical.y + phys_crop.y as i32,
                                        width: phys_crop.w as i32,
                                        height: phys_crop.h as i32,
                                    },
                                    window_rect: w.window_rect,
                                    extended_bounds: w.extended_bounds,
                                },
                                phys_crop,
                            )
                        })
                    });
                    if rescue.is_none() {
                        bridge.send_watching_notice(
                            &app,
                            "warning",
                            match lang {
                                Lang::Ja => "動画の上に別のウィンドウが重なっているので撮りませんでした",
                                Lang::En => "Not captured because another window is covering the video",
                            },
                            true,
                        );
                        return;
                    }
                    partial_window_capture = rescue;
                }
                Some(VideoCoverage::Clear) | None => {}
            }
        }

        // 3. Check custom capture root reachability before capturing
        if let Some(ref custom_root) = settings.capture_root {
            if !PathBuf::from(custom_root).is_dir() {
                crate::system::window::emit_or_queue_notice(
                    &app,
                    "error",
                    match lang {
                        Lang::Ja => "保存先のフォルダに届きません。ドライブがつながっているか確認するか、設定 > データ で保存先を選び直してください。",
                        Lang::En => "Shiori cannot reach the folder it saves to. Check that the drive is connected, or choose another folder in Settings > Data.",
                    },
                    true,
                );
                return;
            }
        }

        // 4. BitBlt capture (~15-20ms) with WGC fallback, or direct browser-window WGC when
        //    partially occluded by a notification or small window.
        let (captured, pre_cropped_inset) = if let Some((wt, phys_crop)) = partial_window_capture {
            match tauri::async_runtime::spawn_blocking(move || {
                capture_window_wgc_cropped(wt, phys_crop.w, phys_crop.h)
            })
            .await
            {
                Ok(Ok(bmp)) => (bmp, Some(phys_crop.inset)),
                Ok(Err(err)) => {
                    crate::system::diag_log::log_warn(&format!(
                        "[capture] partial-occlusion window WGC failed: {err}"
                    ));
                    bridge.send_watching_notice(
                        &app,
                        "warning",
                        match lang {
                            Lang::Ja => "動画の上に別のウィンドウが重なっているので撮りませんでした",
                            Lang::En => "Not captured because another window is covering the video",
                        },
                        true,
                    );
                    return;
                }
                Err(_) => {
                    bridge.send_watching_notice(
                        &app,
                        "warning",
                        match lang {
                            Lang::Ja => "動画の上に別のウィンドウが重なっているので撮りませんでした",
                            Lang::En => "Not captured because another window is covering the video",
                        },
                        true,
                    );
                    return;
                }
            }
        } else {
            let phys = display.physical;
            let dev_name = display.device_name.clone();
            let display_for_check = display.clone();
            match tauri::async_runtime::spawn_blocking(move || {
                let gdi = capture_display_gdi(phys).ok();
                let gdi_looks_black = gdi.as_ref().is_some_and(|bmp| {
                    compute_video_crop(
                        browser_win,
                        video_rect,
                        browser_fs,
                        bmp.width,
                        bmp.height,
                        display_for_check.clone(),
                    )
                    .is_some_and(|c| {
                        let sub = crop_bgra(&bmp.bgra, bmp.width, c);
                        is_likely_black_frame(&sub, c.w, c.h)
                    })
                });
                if let Some(bmp) = gdi {
                    if !gdi_looks_black {
                        return Ok(bmp);
                    }
                    crate::system::diag_log::log_warn(
                        "[capture] GDI looked black, falling back to WGC",
                    );
                    return match capture_display_wgc(&dev_name) {
                        Ok(wgc_bmp) => Ok(wgc_bmp),
                        Err(err) => {
                            crate::system::diag_log::log_warn(&format!(
                                "[capture] WGC fallback failed ({err}), keeping GDI bitmap"
                            ));
                            Ok(bmp)
                        }
                    };
                }
                capture_display_wgc(&dev_name)
            })
            .await
            {
                Ok(Ok(bmp)) => (bmp, None),
                _ => {
                    bridge.send_watching_notice(
                        &app,
                        "error",
                        match lang {
                            Lang::Ja => "画面のキャプチャに失敗しました",
                            Lang::En => "Failed to capture screen",
                        },
                        false,
                    );
                    return;
                }
            }
        };
        post_guard.fire();

        // 5. Crop video region
        let crop = if let Some(inset) = pre_cropped_inset {
            CropRect {
                x: 0,
                y: 0,
                w: captured.width,
                h: captured.height,
                inset,
            }
        } else {
            let Some(c) = compute_video_crop(
                browser_win,
                video_rect,
                browser_fs,
                captured.width,
                captured.height,
                display,
            ) else {
                bridge.send_watching_notice(
                    &app,
                    "error",
                    match lang {
                        Lang::Ja => "動画の切り出し領域が不正です",
                        Lang::En => "Invalid video crop region",
                    },
                    false,
                );
                return;
            };
            c
        };

        // Release capture lock now so rapid consecutive presses are accepted cleanly
        lock.release();

        // 6. Crop, black-frame check, unscale/resize, write PNG + thumbnail, insert DB
        let resize_mode = settings.capture_resize;
        let active_capture_dir = db.paths.active_capture_dir(&settings);
        let db_clone = db.clone();
        let coord_clone = self.clone();
        let bridge_clone = bridge.clone();
        let app_clone = app.clone();
        let notify_saved = settings.capture_notify;

        let save_res = tauri::async_runtime::spawn_blocking(
            move || -> Result<(i64, PathBuf, PathBuf, Vec<u8>, u32, u32), String> {
            let cropped_bgra = crop_bgra(&captured.bgra, captured.width, crop);
            if is_likely_black_frame(&cropped_bgra, crop.w, crop.h) {
                let should_warn = coord_clone
                    .last_black_notice
                    .lock()
                    .map(|mut g| {
                        let now = Instant::now();
                        let ok = g
                            .map(|prev| now.duration_since(prev) >= Duration::from_secs(BLACK_FRAME_RENOTIFY_SECS))
                            .unwrap_or(true);
                        if ok {
                            *g = Some(now);
                        }
                        ok
                    })
                    .unwrap_or(false);
                if should_warn {
                    bridge_clone.send_watching_notice(
                        &app_clone,
                        "warning",
                        match lang {
                            Lang::Ja => "画面が真っ黒に撮影されました。ブラウザのハードウェアアクセラレーションをオフにしてください。",
                            Lang::En => "Captured image appears black. Please disable hardware acceleration in your browser.",
                        },
                        false,
                    );
                }
            }

            let source_h = source_video_size.map(|s| s.height.round() as u32);
            let limit = resolve_capture_height_limit(resize_mode, source_h);
            let (final_bgra, final_w, final_h) = if crop.h > limit {
                shrink_capture_bgra(&cropped_bgra, crop.w, crop.h, limit, crop.inset, source_video_size)
            } else {
                (cropped_bgra, crop.w, crop.h)
            };

            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let ym = Local::now().format("%Y-%m").to_string();
            let sub_dir = active_capture_dir.join(ym);
            std::fs::create_dir_all(&sub_dir).map_err(|e| e.to_string())?;
            let filename = format!("cap_{now_ms}_{}.png", uuid::Uuid::new_v4());
            let filepath = sub_dir.join(filename);

            let img = bgra_to_rgb_image(&final_bgra, final_w, final_h);
            let t_png = Instant::now();
            save_rgb_as_png(&img, &filepath)?;
            let png_ms = t_png.elapsed().as_millis();

            let t_thumb = Instant::now();
            let thumb_path = thumb_path_for(&db_clone.paths, &filepath, ".jpg");
            let thumb_ok = create_image_thumb_from_rgb(&img, &thumb_path).is_ok();
            let thumb_ms = t_thumb.elapsed().as_millis();
            let thumb_str = if thumb_ok {
                Some(thumb_path.to_string_lossy().to_string())
            } else {
                None
            };

            let title_opt = if tc.title.trim().is_empty() {
                None
            } else {
                Some(tc.title.as_str())
            };

            match super::recovery::register(&app_clone, lang, &db_clone, &filepath, now_ms,
                title_opt, tc.current_time, tc.url.as_deref(), final_w as i32, final_h as i32,
                None, None, thumb_str.as_deref(), None) {
                Ok(id) => {
                    crate::system::diag_log::log_info(&format!(
                        "[capture] saved id={id} {}x{} total={}ms (png={}ms, thumb={}ms)",
                        final_w,
                        final_h,
                        started_at.elapsed().as_millis(),
                        png_ms,
                        thumb_ms
                    ));
                    let tag_target = if thumb_ok {
                        thumb_path
                    } else {
                        filepath.clone()
                    };
                    Ok((id, filepath, tag_target, final_bgra, final_w, final_h))
                }
                Err(err) => Err(err),
            }
        })
        .await;

        match save_res {
            Ok(Ok((id, filepath, tag_target, ocr_bgra, ocr_w, ocr_h))) => {
                let _ = app.emit(
                    "shiori://capture",
                    CaptureDoneEvent {
                        id: Some(id),
                        image_path: filepath.to_string_lossy().to_string(),
                    },
                );
                let ocr_db = db.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    match crate::win32::ocr::recognize_bgra(&ocr_bgra, ocr_w, ocr_h) {
                        Ok(text) => {
                            if let Err(err) = ocr_db.set_image_ocr(id, &text) {
                                crate::system::diag_log::log_warn(&format!(
                                    "[ocr] failed to store OCR for id={id}: {err}"
                                ));
                            } else if !text.is_empty() {
                                crate::system::diag_log::log_info(&format!(
                                    "[ocr] id={id} recognized {} chars",
                                    text.chars().count()
                                ));
                            }
                        }
                        Err(err) => {
                            crate::system::diag_log::log_warn(&format!(
                                "[ocr] background OCR skipped for id={id}: {err}"
                            ));
                        }
                    }
                });
                if let Some(state) = app.try_state::<crate::commands::AppState>() {
                    spawn_auto_tag(
                        app.clone(),
                        db.clone(),
                        state.tagger.clone(),
                        id,
                        tag_target,
                        true,
                    );
                }
                if notify_saved {
                    bridge.send_browser_notice(
                        "success",
                        match lang {
                            Lang::Ja => "キャプチャを保存しました",
                            Lang::En => "Capture saved",
                        },
                    );
                }
            }
            Ok(Err(err)) => {
                crate::system::diag_log::log_error(&format!("[capture] save failed: {err}"));
                bridge.send_watching_notice(
                    &app,
                    "error",
                    match lang {
                        Lang::Ja => "キャプチャの保存に失敗しました",
                        Lang::En => "Failed to save capture",
                    },
                    false,
                );
            }
            Err(err) => {
                crate::system::diag_log::log_error(&format!("[capture] worker panicked: {err}"));
                bridge.send_watching_notice(
                    &app,
                    "error",
                    match lang {
                        Lang::Ja => "キャプチャに失敗しました。もう一度お試しください。",
                        Lang::En => "Capture failed. Please try again.",
                    },
                    false,
                );
            }
        }
    }
}

pub fn resolve_capture_height_limit(mode: CaptureResize, source_height: Option<u32>) -> u32 {
    let cap = match mode {
        CaptureResize::Source => u32::MAX,
        CaptureResize::Fhd => 1080,
        CaptureResize::Hd => 720,
    };
    source_height.filter(|&h| h > 0).map_or(cap, |h| h.min(cap))
}

/// Window bounds are in screen DIPs. The viewport and video use page CSS pixels.
pub fn compute_video_crop(
    browser: BrowserWindowRect,
    video: VideoRect,
    browser_fullscreen: bool,
    frame_w: u32,
    frame_h: u32,
    display: DisplayInfo,
) -> Option<CropRect> {
    if display.dip.width <= 0.0 || frame_w == 0 || frame_h == 0 {
        return None;
    }
    let screenshot_dpr = f64::from(frame_w) / display.dip.width;
    // Occlusion checks also call this with a DIP-sized frame. The page zoom
    // depends on the actual display scale, not the output frame's scale.
    let zoom = browser.device_pixel_ratio / display.scale_factor;
    if !zoom.is_finite() || zoom <= 0.0 {
        return None;
    }
    let browser = BrowserWindowRect {
        inner_width: browser.inner_width * zoom,
        inner_height: browser.inner_height * zoom,
        ..browser
    };
    let video = VideoRect {
        left: video.left * zoom,
        top: video.top * zoom,
        width: video.width * zoom,
        height: video.height * zoom,
    };

    // The browser reports the outer window including invisible resize borders.
    // A maximized window fills the Windows work area, which may start away
    // from the monitor origin (e.g. a taskbar along the top or left).
    let work = display.to_dip(display.work);
    // Only older extensions lack the window state. Do not classify a snapped
    // window as maximized just because its left edge crosses the monitor.
    let maximized = !browser_fullscreen && browser.maximized.unwrap_or(
        browser.left < work.x && browser.top < work.y
            && browser.width >= work.width && browser.height >= work.height,
    );
    let (origin_x, origin_y, outer_width, outer_height) = if maximized {
        (work.x, work.y, work.width, work.height)
    } else if browser_fullscreen {
        (display.dip.x, display.dip.y, browser.width, browser.height)
    } else {
        (browser.left, browser.top, browser.width, browser.height)
    };
    let raw_chrome_x = outer_width - browser.inner_width;
    let is_vertical_tabs = raw_chrome_x >= 40.0;
    let frame_border = if is_vertical_tabs {
        if maximized { 0.0 } else { 8.0 }
    } else {
        (raw_chrome_x / 2.0).round().max(0.0)
    };
    let chrome_x = if is_vertical_tabs {
        raw_chrome_x - frame_border
    } else {
        frame_border
    };
    let chrome_h = outer_height - browser.inner_height - frame_border;

    let fills_viewport = video.left <= FULLSCREEN_TOLERANCE_CSS_PX
        && video.top <= FULLSCREEN_TOLERANCE_CSS_PX
        && video.left + video.width >= browser.inner_width - FULLSCREEN_TOLERANCE_CSS_PX
        && video.top + video.height >= browser.inner_height - FULLSCREEN_TOLERANCE_CSS_PX;

    let adj_vt = if fills_viewport { 0.0 } else { video.top.max(0.0) };
    let adj_vl = if fills_viewport { 0.0 } else { video.left.max(0.0) };
    // The viewport is rounded in CSS pixels. In fullscreen the actual window
    // can be one pixel smaller than the display. Never expand past that window.
    let fullscreen_width = browser_fullscreen
        && (browser.width - browser.inner_width).abs() <= FULLSCREEN_TOLERANCE_CSS_PX;
    let fullscreen_height = browser_fullscreen
        && (browser.height - browser.inner_height).abs() <= FULLSCREEN_TOLERANCE_CSS_PX;
    let adj_vh = if fullscreen_height && fills_viewport {
        browser.height
    } else if fills_viewport {
        browser.inner_height
    } else {
        ((video.top + video.height).min(browser.inner_height) - adj_vt).max(1.0)
    };
    let adj_vw = if fullscreen_width && fills_viewport {
        browser.width
    } else if fills_viewport {
        browser.inner_width
    } else {
        ((video.left + video.width).min(browser.inner_width) - adj_vl).max(1.0)
    };

    let is_fullscreen =
        browser_fullscreen || (fills_viewport && chrome_h <= FULLSCREEN_TOLERANCE_CSS_PX);
    // A browser notification bar may remain above the fullscreen document.
    let effective_chrome_h = if fullscreen_width && !fullscreen_height {
        (browser.height - browser.inner_height).max(0.0)
    } else if is_fullscreen {
        0.0
    } else {
        chrome_h
    };
    let effective_chrome_x = if is_fullscreen { 0.0 } else { chrome_x };
    let inset_px = if is_fullscreen {
        0i32
    } else {
        (screenshot_dpr.ceil() as i32).max(1)
    };

    let crop_x = ((origin_x + effective_chrome_x + adj_vl - display.dip.x) * screenshot_dpr).round()
        as i32;
    let crop_y = ((origin_y + effective_chrome_h + adj_vt - display.dip.y) * screenshot_dpr).round()
        as i32;
    let crop_w = (adj_vw * screenshot_dpr).round() as i32;
    let crop_h = (adj_vh * screenshot_dpr).round() as i32;

    let x = (crop_x + inset_px).max(0);
    let y = (crop_y + inset_px).max(0);
    let w = (crop_x + crop_w - inset_px).min(frame_w as i32) - x;
    let h = (crop_y + crop_h - inset_px).min(frame_h as i32) - y;

    if w <= 10 || h <= 10 {
        return None;
    }

    Some(CropRect {
        x: x as u32,
        y: y as u32,
        w: w as u32,
        h: h as u32,
        inset: inset_px.max(0) as u32,
    })
}

fn crop_bgra(src: &[u8], src_w: u32, crop: CropRect) -> Vec<u8> {
    let mut out = vec![0u8; (crop.w as usize) * (crop.h as usize) * 4];
    let row_bytes = (crop.w as usize) * 4;
    for r in 0..crop.h {
        let src_off = (((crop.y + r) as usize) * (src_w as usize) + (crop.x as usize)) * 4;
        let dst_off = (r as usize) * row_bytes;
        out[dst_off..dst_off + row_bytes].copy_from_slice(&src[src_off..src_off + row_bytes]);
    }
    out
}

fn bgra_to_rgb_image(bgra: &[u8], w: u32, h: u32) -> ImageBuffer<Rgb<u8>, Vec<u8>> {
    let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
    for src in bgra.chunks_exact(4) {
        rgb.push(src[2]);
        rgb.push(src[1]);
        rgb.push(src[0]);
    }
    ImageBuffer::from_raw(w, h, rgb).expect("buffer matches dimensions")
}

fn bgra_to_rgba_image(bgra: &[u8], w: u32, h: u32) -> ImageBuffer<Rgba<u8>, Vec<u8>> {
    let mut rgba = vec![0u8; bgra.len()];
    for (dst, src) in rgba.chunks_exact_mut(4).zip(bgra.chunks_exact(4)) {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = 255;
    }
    ImageBuffer::from_raw(w, h, rgba).expect("buffer matches dimensions")
}

fn is_likely_black_frame(bgra: &[u8], w: u32, h: u32) -> bool {
    if w == 0 || h == 0 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return false;
    }
    // Sample a 32x18 grid directly in BGRA without allocating or resizing the full 1080p/4K buffer
    let cols = BLACK_FRAME_SAMPLE_W.min(w);
    let rows = BLACK_FRAME_SAMPLE_H.min(h);
    for r in 0..rows {
        let y = ((u64::from(r) * 2 + 1) * u64::from(h)) / (u64::from(rows) * 2);
        let row_base = (y as usize) * (w as usize);
        for c in 0..cols {
            let x = ((u64::from(c) * 2 + 1) * u64::from(w)) / (u64::from(cols) * 2);
            let off = (row_base + x as usize) * 4;
            if bgra[off] > BLACK_FRAME_MAX_CHANNEL
                || bgra[off + 1] > BLACK_FRAME_MAX_CHANNEL
                || bgra[off + 2] > BLACK_FRAME_MAX_CHANNEL
            {
                return false;
            }
        }
    }
    true
}

fn shrink_capture_bgra(
    bgra: &[u8],
    cw: u32,
    ch: u32,
    limit_h: u32,
    inset: u32,
    source_size: Option<VideoSize>,
) -> (Vec<u8>, u32, u32) {
    if let Some(src) = source_size {
        let sw = src.width.round() as u32;
        let sh = src.height.round() as u32;
        if sh == limit_h && sw >= 2 && sh >= 2 {
            let shown_aspect = f64::from(cw + 2 * inset) / f64::from(ch + 2 * inset);
            let src_aspect = f64::from(sw) / f64::from(sh);
            if (shown_aspect / src_aspect - 1.0).abs() <= UNSCALE_ASPECT_TOLERANCE {
                if let Some(res) = unscale_bilinear(
                    bgra,
                    cw as usize,
                    ch as usize,
                    sw as usize,
                    sh as usize,
                    inset as usize,
                ) {
                    if res.residual <= UNSCALE_MAX_RESIDUAL {
                        return (res.bgra, sw, sh);
                    }
                }
            }
        }
    }

    let target_w = ((u64::from(cw) * u64::from(limit_h)) as f64 / f64::from(ch))
        .round()
        .max(1.0) as u32;
    let img = bgra_to_rgba_image(bgra, cw, ch);
    let resized = image::imageops::resize(&img, target_w, limit_h, FilterType::Lanczos3);
    let mut out_bgra = vec![0u8; (target_w as usize) * (limit_h as usize) * 4];
    for (dst, src) in out_bgra.chunks_exact_mut(4).zip(resized.as_raw().chunks_exact(4)) {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = 255;
    }
    (out_bgra, target_w, limit_h)
}

fn save_rgb_as_png(
    img: &ImageBuffer<Rgb<u8>, Vec<u8>>,
    path: &PathBuf,
) -> Result<(), String> {
    use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
    use image::ImageEncoder;
    use std::io::{BufWriter, Write};

    let file = std::fs::File::create_new(path)
        .map_err(|e| format!("Failed to create PNG {}: {e}", path.display()))?;
    let mut writer = BufWriter::with_capacity(256 * 1024, file);
    // Paeth also uses the previous row to reduce the size of lossless captures.
    let enc = PngEncoder::new_with_quality(&mut writer, CompressionType::Fast, PngFilter::Paeth);
    enc.write_image(img.as_raw(), img.width(), img.height(), image::ExtendedColorType::Rgb8)
        .map_err(|e| format!("Failed to encode PNG {}: {e}", path.display()))?;
    writer.flush().and_then(|_| writer.get_ref().sync_all()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_capture_preserves_every_rgb_pixel() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("still.png");
        let img = ImageBuffer::from_fn(257, 33, |x, y| {
            Rgb([x as u8, (y * 7) as u8, (x ^ y) as u8])
        });
        save_rgb_as_png(&img, &path).unwrap();
        assert_eq!(image::open(path).unwrap().as_rgb8(), Some(&img));
    }

    #[test]
    fn a_short_recording_cannot_lend_its_cached_title_to_a_new_still() {
        use StillCapture::{FreshReplyOnly, Normal};
        let recent = Some(Duration::from_millis(100));
        assert!(can_use_cached_target(Normal, Normal, recent));
        assert!(!can_use_cached_target(Normal, Normal, Some(Duration::from_secs(2))));
        assert!(!can_use_cached_target(FreshReplyOnly, Normal, recent));
        assert!(!can_use_cached_target(Normal, FreshReplyOnly, recent));
        assert!(!can_use_cached_target(FreshReplyOnly, FreshReplyOnly, recent));
    }
    use crate::win32::display::PhysicalRect;

    #[test]
    fn resolves_capture_height_limits_identically() {
        assert_eq!(resolve_capture_height_limit(CaptureResize::Source, Some(2160)), 2160);
        assert_eq!(resolve_capture_height_limit(CaptureResize::Source, None), u32::MAX);
        assert_eq!(resolve_capture_height_limit(CaptureResize::Fhd, Some(2160)), 1080);
        assert_eq!(resolve_capture_height_limit(CaptureResize::Fhd, None), 1080);
        assert_eq!(resolve_capture_height_limit(CaptureResize::Fhd, Some(720)), 720);
        assert_eq!(resolve_capture_height_limit(CaptureResize::Hd, Some(1080)), 720);
        assert_eq!(resolve_capture_height_limit(CaptureResize::Hd, Some(360)), 360);
    }

    #[test]
    fn page_zoom_keeps_video_and_coverage_in_the_same_place() {
        let disp = DisplayInfo {
            physical: PhysicalRect { x: 1920, y: 0, width: 1920, height: 1080 },
            work: PhysicalRect { x: 1920, y: 0, width: 1920, height: 1032 },
            dip: DipRect { x: 1920.0, y: 0.0, width: 1920.0, height: 1080.0 },
            scale_factor: 1.0,
            device_name: String::new(),
        };
        // Chrome on the secondary monitor. Firefox's windows.get also reports
        // the outer dimensions in DIPs, even though its DOM outerWidth changes.
        let mut win = BrowserWindowRect {
            left: 2300.0, top: 36.0, width: 1100.0, height: 925.0,
            inner_width: 867.0, inner_height: 619.0, device_pixel_ratio: 1.25, maximized: Some(false),
        };
        let vr = VideoRect { left: 40.0, top: 32.0, width: 512.0, height: 384.0 };
        let crop = |win, disp, w, h| compute_video_crop(win, vr, false, w, h, disp).unwrap();
        let expected = CropRect { x: 439, y: 220, w: 638, h: 478, inset: 1 };
        assert_eq!(crop(win, disp.clone(), 1920, 1080), expected);
        win.inner_width = 1355.0;
        win.inner_height = 967.0;
        win.device_pixel_ratio = 0.800000011920929;
        assert_eq!(crop(win, disp.clone(), 1920, 1080),
            CropRect { x: 421, y: 206, w: 408, h: 305, inset: 1 });

        // 150% Windows scale and 125% page zoom. A DIP-sized coverage
        // check must not interpret the monitor scale as additional zoom.
        let mut scaled = disp;
        scaled.physical.width = 2880;
        scaled.physical.height = 1620;
        scaled.scale_factor = 1.5;
        win.inner_width = 867.0;
        win.inner_height = 619.0;
        win.device_pixel_ratio = 1.875;
        assert_eq!(crop(win, scaled.clone(), 1920, 1080), expected);
        assert_eq!(crop(win, scaled, 2880, 1620),
            CropRect { x: 659, y: 331, w: 956, h: 716, inset: 2 });
    }

    #[test]
    fn left_overhang_keeps_the_bottom_border_and_does_not_shift_the_video() {
        let disp = DisplayInfo {
            physical: PhysicalRect { x: 1920, y: 0, width: 1920, height: 1080 },
            work: PhysicalRect { x: 1920, y: 0, width: 1920, height: 1032 },
            dip: DipRect { x: 1920.0, y: 0.0, width: 1920.0, height: 1080.0 },
            scale_factor: 1.0,
            device_name: String::new(),
        };
        let vr = VideoRect { left: 40.0, top: 32.0, width: 512.0, height: 384.0 };
        for (inner_width, inner_height, x, y) in [(960.0, 889.0, 41, 176), (952.0, 948.0, 45, 113)] {
            for dx in [0, 960] {
                let win = BrowserWindowRect {
                    left: 1912.0 + f64::from(dx), top: 0.0, width: 976.0, height: 1040.0,
                    inner_width, inner_height, device_pixel_ratio: 1.0, maximized: Some(false),
                };
                assert_eq!(compute_video_crop(win, vr, false, 1920, 1080, disp.clone()),
                    Some(CropRect { x: x + dx, y, w: 510, h: 382, inset: 1 }));
            }
        }
    }

    #[test]
    fn maximized_window_excludes_hidden_frame_but_keeps_edge_inner_border() {
        let disp = DisplayInfo {
            physical: PhysicalRect { x: 1920, y: 0, width: 1920, height: 1080 },
            work: PhysicalRect { x: 1920, y: 0, width: 1920, height: 1032 },
            dip: DipRect { x: 1920.0, y: 0.0, width: 1920.0, height: 1080.0 },
            scale_factor: 1.0,
            device_name: String::new(),
        };
        let vr = VideoRect { left: 180.0, top: 105.0, width: 448.0, height: 336.0 };
        // Measured viewport and video origins on Chrome, Edge and Firefox.
        for (iw, ih, x, y) in [(1920., 889., 181, 249), (1912., 948., 185, 186), (1920., 947., 181, 191)] {
            let win = BrowserWindowRect {
                left: 1912., top: -8., width: 1936., height: 1048.,
                inner_width: iw, inner_height: ih, device_pixel_ratio: 1., maximized: Some(true),
            };
            assert_eq!(compute_video_crop(win, vr, false, 1920, 1080, disp.clone()),
                Some(CropRect { x, y, w: 446, h: 334, inset: 1 }));
            let legacy = BrowserWindowRect { maximized: None, ..win };
            assert_eq!(compute_video_crop(legacy, vr, false, 1920, 1080, disp.clone()),
                Some(CropRect { x, y, w: 446, h: 334, inset: 1 }));
            for scale in [1.25, 1.5] {
                let mut scaled = disp.clone();
                scaled.scale_factor = scale;
                scaled.physical.width = (1920.0 * scale) as i32;
                scaled.physical.height = (1080.0 * scale) as i32;
                scaled.work.width = scaled.physical.width;
                scaled.work.height = (1032. * scale) as i32;
                let target = BrowserWindowRect { device_pixel_ratio: scale, ..win };
                let crop = compute_video_crop(target, vr, false, scaled.physical.width as u32,
                    scaled.physical.height as u32, scaled).unwrap();
                assert_eq!(crop.x, (f64::from(x - 1) * scale).round() as u32 + 2);
                assert_eq!(crop.y, (f64::from(y - 1) * scale).round() as u32 + 2);
            }
        }
    }

    #[test]
    fn maximization_uses_the_work_area_even_when_it_starts_inside_the_screen() {
        let disp = DisplayInfo {
            physical: PhysicalRect { x: 0, y: 0, width: 2560, height: 1440 },
            work: PhysicalRect { x: 80, y: 0, width: 2480, height: 1440 },
            dip: DipRect { x: 0., y: 0., width: 2048., height: 1152. },
            scale_factor: 1.25,
            device_name: String::new(),
        };
        let video = VideoRect { left: 40., top: 24., width: 640., height: 360. };
        let win = BrowserWindowRect {
            left: 56., top: -8., width: 2000., height: 1168.,
            inner_width: 1984., inner_height: 1052., device_pixel_ratio: 1.25,
            maximized: Some(true),
        };
        // 80 physical pixels reserved on the left, 100 DIPs of browser chrome.
        assert_eq!(compute_video_crop(win, video, false, 2560, 1440, disp.clone()),
            Some(CropRect { x: 132, y: 157, w: 796, h: 446, inset: 2 }));
        let normal = BrowserWindowRect { maximized: Some(false), top: 20., ..win };
        assert_eq!(compute_video_crop(normal, video, false, 2560, 1440, disp),
            Some(CropRect { x: 132, y: 192, w: 796, h: 446, inset: 2 }));
    }

    #[test]
    fn computes_fullscreen_crop_without_inset() {
        let disp = DisplayInfo {
            physical: PhysicalRect { x: 0, y: 0, width: 3840, height: 2160 },
            work: PhysicalRect { x: 0, y: 0, width: 3840, height: 2160 },
            dip: DipRect { x: 0.0, y: 0.0, width: 1920.0, height: 1080.0 },
            scale_factor: 2.0,
            device_name: "\\\\.\\DISPLAY1".to_string(),
        };
        let win = BrowserWindowRect {
            left: 0.0, top: 0.0, width: 1920.0, height: 1080.0,
            inner_width: 1920.0, inner_height: 1080.0,
            device_pixel_ratio: 2.0, maximized: Some(false),
        };
        let vr = VideoRect { left: 0.0, top: 0.0, width: 1920.0, height: 1080.0 };
        let crop = compute_video_crop(win, vr, true, 3840, 2160, disp.clone()).unwrap();
        assert_eq!(crop, CropRect { x: 0, y: 0, w: 3840, h: 2160, inset: 0 });
        let zoomed = BrowserWindowRect {
            inner_width: 1536.0, inner_height: 864.0, device_pixel_ratio: 2.5, ..win
        };
        let video = VideoRect { width: 1536.0, height: 864.0, ..vr };
        assert_eq!(compute_video_crop(zoomed, video, true, 3840, 2160, disp.clone()), Some(crop));
        let rounded = BrowserWindowRect {
            inner_width: 1745., inner_height: 981., device_pixel_ratio: 2.2, ..win
        };
        let full = VideoRect { width: 1745., height: 981., ..vr };
        assert_eq!(compute_video_crop(rounded, full, true, 3840, 2160, disp.clone()), Some(crop));
        let pillarboxed = VideoRect { left: 218., width: 1309., ..full };
        let narrow = compute_video_crop(rounded, pillarboxed, true, 3840, 2160, disp.clone()).unwrap();
        assert_eq!((narrow.x, narrow.w), (480, 2880));
        let short = BrowserWindowRect { height: 1079., ..rounded };
        assert_eq!(compute_video_crop(short, full, true, 3840, 2160, disp.clone()).unwrap().h, 2158);
        let bar = BrowserWindowRect { inner_height: 1024., ..win };
        let video = VideoRect { left: 277.333, width: 1365.333, height: 1024., ..vr };
        let crop = compute_video_crop(bar, video, true, 3840, 2160, disp).unwrap();
        assert_eq!((crop.y, crop.h), (112, 2048));
    }
}
