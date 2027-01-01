use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::types::{
    CaptureResize, Lang, Settings, SettingsLoadProblem, SettingsPatch, Theme, VideoExportFormat,
};

const DEFAULT_EXTENSION_ID: &str = "cgoodmpndbpjjlhpeimjjjjccioebdpn";
const MAX_SETTING_TEXT_LEN: usize = 200;
const MAX_PATH_LEN: usize = 400;
const MAX_EXTENSION_IDS: usize = 100;

#[derive(Clone)]
pub struct SettingsStore {
    path: PathBuf,
    inner: Arc<Mutex<SettingsState>>,
    /// Dedicated I/O lock so disk retries never stall in-memory `SettingsStore::get()` readers.
    io_lock: Arc<Mutex<()>>,
}

struct SettingsState {
    settings: Settings,
    write_blocked: bool,
    load_problem: Option<SettingsLoadProblem>,
    persist_failed_notified: bool,
}

impl SettingsStore {
    pub fn load(path: PathBuf) -> Self {
        let (settings, write_blocked, load_problem) = load_from_disk(&path);
        Self {
            path,
            inner: Arc::new(Mutex::new(SettingsState {
                settings,
                write_blocked,
                load_problem,
                persist_failed_notified: false,
            })),
            io_lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn get(&self) -> Settings {
        self.inner
            .lock()
            .map(|g| g.settings.clone())
            .unwrap_or_default()
    }

    /// One-shot consumer for startup settings load problems (so low-memory window reopen does not
    /// re-emit the same warning repeatedly).
    pub fn consume_load_problem(&self) -> Option<SettingsLoadProblem> {
        self.inner.lock().ok().and_then(|mut g| g.load_problem.take())
    }

    /// Persists the latest state under the I/O lock without holding `self.inner`, and applies the dedup latch matching
    /// Electron `settings.ts:287-302,358-363`: returns `true` ONLY on the first failure (or when
    /// `write_blocked` is active) until a subsequent write succeeds.
    fn persist_latest(&self, write_blocked: bool) -> bool {
        let failed = if write_blocked {
            true
        } else {
            let _io = self.io_lock.lock();
            persist_to_disk(&self.path, &self.get()).is_err()
        };
        if let Ok(mut guard) = self.inner.lock() {
            if failed {
                if !guard.persist_failed_notified {
                    guard.persist_failed_notified = true;
                    return true;
                }
                return false;
            }
            guard.persist_failed_notified = false;
        }
        false
    }

    /// Persists `last_run_version` during startup WITHOUT tripping `persist_failed_notified`,
    /// so subsequent user setting edits still surface real disk/write-blocked errors.
    pub fn record_last_run_version(&self, version: &str) {
        let (clone, write_blocked) = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            guard.settings.last_run_version = Some(version.to_string());
            (guard.settings.clone(), guard.write_blocked)
        };
        if !write_blocked {
            let _io = self.io_lock.lock();
            let _ = persist_to_disk(&self.path, &clone);
        }
    }

    /// Applies a typed non-dedicated patch and persists atomically to disk.
    /// Returns `(updated_settings, should_notify_persist_failed)`.
    pub fn apply_patch(&self, patch: SettingsPatch) -> Result<(Settings, bool), String> {
        let (clone, write_blocked) = {
            let mut guard = self.inner.lock().map_err(|e| e.to_string())?;
            let s = &mut guard.settings;
            if let Some(v) = patch.thumbnail_size {
                s.thumbnail_size = v.clamp(80, 360);
            }
            if let Some(v) = patch.clip_max_seconds {
                s.clip_max_seconds = v.clamp(5, 30);
            }
            if let Some(v) = patch.clip_notify {
                s.clip_notify = v;
            }
            if let Some(v) = patch.capture_notify {
                s.capture_notify = v;
            }
            if let Some(v) = patch.replay_enabled {
                s.replay_enabled = v;
            }
            if let Some(v) = patch.replay_seconds {
                s.replay_seconds = v.clamp(5, 30);
            }
            if let Some(v) = patch.low_memory_mode {
                s.low_memory_mode = v;
            }
            if let Some(v) = patch.show_ai_tags {
                s.show_ai_tags = v;
            }
            if let Some(v) = patch.theme {
                s.theme = v;
            }
            if let Some(v) = patch.language {
                s.language = v;
            }
            if let Some(v) = patch.video_export_format {
                s.video_export_format = v;
            }
            if let Some(v) = patch.capture_resize {
                s.capture_resize = v;
            }
            if let Some(v) = patch.video_resize {
                s.video_resize = v;
            }
            if let Some(v) = patch.last_run_version {
                s.last_run_version = v.and_then(|t| clean_nullable_text(&t));
            }
            (s.clone(), guard.write_blocked)
        };
        let should_notify = self.persist_latest(write_blocked);
        Ok((clone, should_notify))
    }

    pub fn set_capture_hotkey(&self, raw: &str) -> Result<(bool, bool), String> {
        let Some(clean) = normalize_hotkey(raw) else {
            return Ok((false, false));
        };
        let write_blocked = {
            let mut guard = self.inner.lock().map_err(|e| e.to_string())?;
            guard.settings.capture_hotkey = clean;
            guard.write_blocked
        };
        let should_notify = self.persist_latest(write_blocked);
        Ok((true, should_notify))
    }

    pub fn set_clip_hotkey(&self, raw: &str) -> Result<(bool, bool), String> {
        let Some(clean) = normalize_hotkey(raw) else {
            return Ok((false, false));
        };
        let write_blocked = {
            let mut guard = self.inner.lock().map_err(|e| e.to_string())?;
            guard.settings.clip_hotkey = clean;
            guard.write_blocked
        };
        let should_notify = self.persist_latest(write_blocked);
        Ok((true, should_notify))
    }

    pub fn set_replay_hotkey(&self, raw: &str) -> Result<(bool, bool), String> {
        let Some(clean) = normalize_hotkey(raw) else {
            return Ok((false, false));
        };
        let write_blocked = {
            let mut guard = self.inner.lock().map_err(|e| e.to_string())?;
            guard.settings.replay_hotkey = clean;
            guard.write_blocked
        };
        let should_notify = self.persist_latest(write_blocked);
        Ok((true, should_notify))
    }

    /// The persisted settings authorize both paths before SQLite switches to the new
    /// one. A crash on either side of commit leaves all referenced files readable.
    pub fn commit_capture_root(
        &self,
        new_root: String,
        previous_roots: Vec<String>,
        commit: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let _io = self.io_lock.lock().map_err(|e| e.to_string())?;
        let mut guard = self.inner.lock().map_err(|e| e.to_string())?;
        if guard.write_blocked || clean_absolute_path(&new_root).as_ref() != Some(&new_root) {
            return Err("Cannot persist capture root".into());
        }
        let mut next = guard.settings.clone();
        next.capture_root = Some(new_root);
        next.previous_capture_roots = previous_roots;
        persist_to_disk(&self.path, &next)?;
        if let Err(err) = commit() {
            if let Err(rollback) = persist_to_disk(&self.path, &guard.settings) {
                // Both locations remain authorized even if the settings rollback failed.
                guard.settings = next;
                return Err(format!("{err}; settings rollback: {rollback}"));
            }
            return Err(err);
        }
        guard.settings = next;
        guard.persist_failed_notified = false;
        Ok(())
    }
}

/// Returns true only for transient Windows/POSIX lock errors (`EPERM`, `EACCES`, `EBUSY`,
/// `ERROR_SHARING_VIOLATION` = 32, `ERROR_LOCK_VIOLATION` = 33). Non-transient errors like
/// `ENOSPC` / `EROFS` must NOT be retried or worked around by truncating the live file.
fn is_transient_io_err(err: &std::io::Error) -> bool {
    if matches!(err.kind(), ErrorKind::PermissionDenied | ErrorKind::WouldBlock) {
        return true;
    }
    matches!(err.raw_os_error(), Some(5 | 32 | 33))
}

fn load_from_disk(path: &Path) -> (Settings, bool, Option<SettingsLoadProblem>) {
    if !path.exists() {
        let mut defaults = default_with_extension_id();
        defaults.language = os_default_lang();
        return (defaults, false, None);
    }

    let bytes = match read_bytes_with_retry(path) {
        Ok(b) => b,
        Err(err) => {
            crate::system::diag_log::log_error(&format!("[settings] could not read settings.json, leaving untouched: {err}"));
            return (
                default_with_extension_id(),
                true,
                Some(SettingsLoadProblem::Unreadable),
            );
        }
    };

    // Match Node's readFileSync('utf-8') semantics: invalid UTF-8 bytes are corruption (quarantine),
    // NOT an unreadable/locked file.
    let parsed = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    match parsed {
        Some(val) => (normalize_settings_value(&val), false, None),
        None => {
            crate::system::diag_log::log_error("[settings] settings.json is corrupt, preserving backup");
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            let corrupt_dest = PathBuf::from(format!("{}.corrupt-{ts}", path.display()));
            let blocked = std::fs::rename(path, &corrupt_dest).is_err();
            (
                default_with_extension_id(),
                blocked,
                Some(SettingsLoadProblem::Corrupt),
            )
        }
    }
}

pub fn lang_from_locale(locale: &str) -> Lang {
    let lower = locale.trim().to_ascii_lowercase();
    if lower == "ja" || lower.starts_with("ja-") || lower.starts_with("ja_") {
        Lang::Ja
    } else {
        Lang::En
    }
}

#[cfg(windows)]
fn os_default_lang() -> Lang {
    use windows::Win32::Globalization::GetUserDefaultLocaleName;
    let mut buf = [0u16; 85];
    let len = unsafe { GetUserDefaultLocaleName(&mut buf) };
    if len <= 1 {
        return Lang::Ja;
    }
    let locale = String::from_utf16_lossy(&buf[..(len as usize - 1)]);
    lang_from_locale(&locale)
}

#[cfg(not(windows))]
fn os_default_lang() -> Lang {
    match std::env::var("LANG") {
        Ok(v) if !v.trim().is_empty() => lang_from_locale(&v),
        _ => Lang::Ja,
    }
}

pub(super) fn read_bytes_with_retry(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut last_err = None;
    for attempt in 1..=4u64 {
        match std::fs::read(path) {
            Ok(b) => return Ok(b),
            Err(e) => {
                let retryable = is_transient_io_err(&e);
                last_err = Some(e);
                if !retryable || attempt == 4 {
                    break;
                }
                thread::sleep(Duration::from_millis(80 * attempt));
            }
        }
    }
    Err(last_err.unwrap())
}

/// Atomic temp-file + rename persistence matching `app/src/main/system/settings.ts:328-347`.
/// Retries ONLY transient lock errors; NEVER truncates/overwrites `settings.json` directly on
/// non-transient errors (e.g. disk full `ENOSPC`), preserving the last intact settings file.
fn persist_to_disk(path: &Path, settings: &Settings) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let json = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));

    let mut last_err: Option<std::io::Error> = None;
    for attempt in 1..=5u64 {
        match std::fs::write(&tmp, &json)
            .and_then(|()| std::fs::OpenOptions::new().write(true).open(&tmp)?.sync_all())
            .and_then(|()| std::fs::rename(&tmp, path)) {
            Ok(()) => return Ok(()),
            Err(err) => {
                let _ = std::fs::remove_file(&tmp);
                let retryable = is_transient_io_err(&err);
                last_err = Some(err);
                if !retryable {
                    break;
                }
                if attempt < 5 {
                    thread::sleep(Duration::from_millis(80 * attempt));
                }
            }
        }
    }

    // A failed rename must never result in truncating the last good settings.
    Err(format!(
        "Failed to persist settings to {}: {}",
        path.display(),
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown error".to_string())
    ))
}

fn default_with_extension_id() -> Settings {
    Settings {
        allowed_extension_ids: vec![DEFAULT_EXTENSION_ID.to_string()],
        ..Settings::default()
    }
}

/// Sanitizes an arbitrary `settings.json` object field-by-field with 100% parity to
/// `app/src/main/system/settings.ts` (`normalizeSettings`), including legacy thumbnail size migration.
pub fn normalize_settings_value(value: &Value) -> Settings {
    let defaults = default_with_extension_id();
    let Some(obj) = value.as_object() else {
        return Settings {
            theme: Theme::Dark,
            ..defaults
        };
    };

    // Match Electron settings.ts: check LEGACY_THUMB_SIZES BEFORE Math.trunc (so 180.9 -> 180).
    let thumbnail_size = match obj.get("thumbnailSize").and_then(Value::as_f64) {
        Some(v) if v.is_finite() => {
            if v == 120.0 || v == 180.0 {
                150
            } else if v == 160.0 || v == 260.0 {
                230
            } else if v == 220.0 || v == 360.0 {
                320
            } else {
                (v.trunc() as i32).clamp(80, 360)
            }
        }
        _ => defaults.thumbnail_size,
    };

    let clip_max_seconds = obj
        .get("clipMaxSeconds")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .map(|v| (v.trunc() as i32).clamp(5, 30))
        .unwrap_or(defaults.clip_max_seconds);

    let capture_hotkey = obj
        .get("captureHotkey")
        .and_then(Value::as_str)
        .and_then(normalize_hotkey)
        .unwrap_or(defaults.capture_hotkey);

    let clip_hotkey = obj
        .get("clipHotkey")
        .and_then(Value::as_str)
        .and_then(normalize_hotkey)
        .unwrap_or(defaults.clip_hotkey);

    let clip_notify = obj.get("clipNotify").and_then(Value::as_bool) != Some(false);
    let capture_notify = obj.get("captureNotify").and_then(Value::as_bool) != Some(false);
    let replay_enabled = obj.get("replayEnabled").and_then(Value::as_bool) == Some(true);
    let replay_seconds = obj
        .get("replaySeconds")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .map(|v| (v.trunc() as i32).clamp(5, 30))
        .unwrap_or(defaults.replay_seconds);
    let replay_hotkey = obj
        .get("replayHotkey")
        .and_then(Value::as_str)
        .and_then(normalize_hotkey)
        .unwrap_or(defaults.replay_hotkey);
    let low_memory_mode = obj.get("lowMemoryMode").and_then(Value::as_bool) == Some(true);
    let show_ai_tags = obj.get("showAiTags").and_then(Value::as_bool) == Some(true);

    // Match loadSettings spreading DEFAULTS (theme: 'system') before normalizeSettings (invalid -> 'dark')
    let theme = match obj.get("theme") {
        None => defaults.theme,
        Some(v) => match v.as_str() {
            Some("dark") => Theme::Dark,
            Some("light") => Theme::Light,
            Some("system") => Theme::System,
            _ => Theme::Dark,
        },
    };

    let language = match obj.get("language").and_then(Value::as_str) {
        Some("en") => Lang::En,
        _ => Lang::Ja,
    };

    let video_export_format = match obj.get("videoExportFormat").and_then(Value::as_str) {
        Some("h264") => VideoExportFormat::H264,
        _ => VideoExportFormat::Original,
    };

    // 1.9.3 の captureResize は静止画専用。旧 screen も自動へ移す。
    let capture_resize = match obj.get("captureResize").and_then(Value::as_str) {
        Some("fhd") => CaptureResize::Fhd,
        Some("hd") => CaptureResize::Hd,
        _ => CaptureResize::Source,
    };
    let video_resize = match obj.get("videoResize").and_then(Value::as_str) {
        Some("source") => CaptureResize::Source,
        Some("hd") => CaptureResize::Hd,
        // 旧版の720p上限は、動画専用の設定がまだない場合だけ引き継ぐ。
        None if !obj.contains_key("videoResize") && capture_resize == CaptureResize::Hd => CaptureResize::Hd,
        _ => CaptureResize::Fhd,
    };

    let allowed_extension_ids = parse_extension_ids(obj.get("allowedExtensionIds"));
    let allowed_extension_ids = if allowed_extension_ids.is_empty() {
        vec![DEFAULT_EXTENSION_ID.to_string()]
    } else {
        allowed_extension_ids
    };

    let capture_root = obj
        .get("captureRoot")
        .and_then(Value::as_str)
        .and_then(clean_absolute_path);

    let previous_capture_roots = parse_previous_roots(obj.get("previousCaptureRoots"));

    let last_run_version = obj
        .get("lastRunVersion")
        .and_then(Value::as_str)
        .and_then(clean_nullable_text);

    Settings {
        thumbnail_size,
        capture_hotkey,
        clip_hotkey,
        clip_max_seconds,
        clip_notify,
        capture_notify,
        replay_enabled,
        replay_seconds,
        replay_hotkey,
        low_memory_mode,
        allowed_extension_ids,
        show_ai_tags,
        theme,
        language,
        video_export_format,
        capture_resize,
        video_resize,
        capture_root,
        previous_capture_roots,
        last_run_version,
    }
}

fn clean_nullable_text(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.chars().take(MAX_SETTING_TEXT_LEN).collect())
    }
}

fn clean_absolute_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_PATH_LEN {
        return None;
    }
    if Path::new(trimmed).is_absolute() {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn parse_previous_roots(val: Option<&Value>) -> Vec<String> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in arr {
        if let Some(p) = item.as_str().and_then(clean_absolute_path) {
            if seen.insert(p.clone()) {
                out.push(p);
            }
        }
    }
    out
}

fn is_chrome_extension_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| (b'a'..=b'p').contains(&b))
}

fn parse_extension_ids(val: Option<&Value>) -> Vec<String> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| is_chrome_extension_id(s))
        .take(MAX_EXTENSION_IDS)
        .collect()
}

fn normalize_hotkey(raw: &str) -> Option<String> {
    crate::browser::hotkey::normalize_capture_hotkey(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn legacy_720p_applies_to_recordings_until_video_limit_is_set() {
        use CaptureResize::{Fhd, Hd, Source};
        for (value, still, video) in [
            ("source", Source, Fhd), ("screen", Source, Fhd), ("fhd", Fhd, Fhd),
            ("hd", Hd, Hd), ("unknown", Source, Fhd),
        ] {
            let settings = normalize_settings_value(&serde_json::json!({"captureResize": value}));
            assert_eq!(settings.capture_resize, still);
            assert_eq!(settings.video_resize, video);
        }
        assert_eq!(Settings::default().capture_resize, Source);
        assert_eq!(Settings::default().video_resize, Fhd);
        for video in [Source, Hd, Fhd] {
            let settings = normalize_settings_value(&serde_json::json!({"captureResize": "hd", "videoResize": video}));
            assert_eq!(settings.capture_resize, Hd);
            assert_eq!(settings.video_resize, video);
        }
    }

    #[test]
    fn migrates_legacy_thumbnail_sizes_and_clamps_clip_seconds() {
        let val = serde_json::json!({
            "thumbnailSize": 160,
            "clipMaxSeconds": 999,
            "theme": "light",
            "language": "en",
            "videoExportFormat": "h264",
            "captureResize": "fhd"
        });
        let s = normalize_settings_value(&val);
        assert_eq!(s.thumbnail_size, 230);
        assert_eq!(s.clip_max_seconds, 30);
        assert_eq!(s.theme, Theme::Light);
        assert_eq!(s.language, Lang::En);
        assert_eq!(s.video_export_format, VideoExportFormat::H264);
        assert_eq!(s.capture_resize, CaptureResize::Fhd);

        // Float 180.9 must NOT map to legacy 180 -> 150
        let f = normalize_settings_value(&serde_json::json!({ "thumbnailSize": 180.9 }));
        assert_eq!(f.thumbnail_size, 180);
        assert_eq!(f.theme, Theme::System);

        // Japanese captureRoot > 400 UTF-8 bytes but <= 400 chars must be accepted
        let jp_path = format!("C:\\{}", "あ".repeat(150));
        let jp = normalize_settings_value(&serde_json::json!({ "captureRoot": jp_path }));
        assert_eq!(jp.capture_root.as_deref(), Some(jp_path.as_str()));
    }

    #[test]
    fn maps_os_locales_to_ja_or_en() {
        assert_eq!(lang_from_locale("ja-JP"), Lang::Ja);
        assert_eq!(lang_from_locale("ja"), Lang::Ja);
        assert_eq!(lang_from_locale("en-US"), Lang::En);
        assert_eq!(lang_from_locale("fr-FR"), Lang::En);
    }

    #[test]
    fn preserves_corrupt_and_invalid_utf8_settings_and_consumes_problem_once() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("settings.json");
        std::fs::write(&path, [0xFFu8, 0xFE, 0x00, 0x80]).unwrap();

        let store = SettingsStore::load(path.clone());
        assert_eq!(store.consume_load_problem(), Some(SettingsLoadProblem::Corrupt));
        assert_eq!(store.consume_load_problem(), None);
        assert!(!path.exists());

        // Still writable after quarantining corrupt file
        let (_, failed) = store
            .apply_patch(SettingsPatch {
                thumbnail_size: Some(320),
                ..Default::default()
            })
            .unwrap();
        assert!(!failed);
        assert!(path.is_file());
    }

    #[test]
    fn persists_patch_atomically_and_reloads() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("settings.json");
        std::fs::write(&path, r#"{"captureResize":"hd"}"#).unwrap();
        let store = SettingsStore::load(path.clone());
        assert_eq!(store.get().video_resize, CaptureResize::Hd);

        let (updated, persist_failed) = store
            .apply_patch(SettingsPatch {
                thumbnail_size: Some(320),
                show_ai_tags: Some(true),
                theme: Some(Theme::Dark),
                video_resize: Some(CaptureResize::Source),
                ..Default::default()
            })
            .unwrap();
        assert!(!persist_failed);
        assert_eq!(updated.thumbnail_size, 320);
        assert!(updated.show_ai_tags);

        let reloaded = SettingsStore::load(path).get();
        assert_eq!(reloaded.capture_resize, CaptureResize::Hd);
        assert_eq!(reloaded.video_resize, CaptureResize::Source);
        assert_eq!(reloaded.thumbnail_size, 320);
        assert!(reloaded.show_ai_tags);
        assert_eq!(reloaded.theme, Theme::Dark);
    }
}
