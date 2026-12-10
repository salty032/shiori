use std::collections::HashSet;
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
const MAX_PREVIOUS_ROOTS: usize = 10;
const MAX_EXTENSION_IDS: usize = 100;

#[derive(Clone)]
pub struct SettingsStore {
    path: PathBuf,
    inner: Arc<Mutex<SettingsState>>,
}

struct SettingsState {
    settings: Settings,
    write_blocked: bool,
    load_problem: Option<SettingsLoadProblem>,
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
            })),
        }
    }

    pub fn get(&self) -> Settings {
        self.inner
            .lock()
            .map(|g| g.settings.clone())
            .unwrap_or_default()
    }

    pub fn load_problem(&self) -> Option<SettingsLoadProblem> {
        self.inner.lock().ok().and_then(|g| g.load_problem)
    }

    /// Applies a typed non-dedicated patch and persists atomically to disk.
    /// Returns `(updated_settings, persist_failed)` so callers can surface a non-fatal warning
    /// if the disk write failed (matching Electron's `notice.settingsPersistFailed`).
    pub fn apply_patch(&self, patch: SettingsPatch) -> Result<(Settings, bool), String> {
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
        if let Some(v) = patch.last_run_version {
            s.last_run_version = v.and_then(|t| clean_nullable_text(&t));
        }
        let clone = s.clone();
        let persist_failed = if guard.write_blocked {
            false
        } else {
            persist_to_disk(&self.path, &clone).is_err()
        };
        Ok((clone, persist_failed))
    }

    pub fn set_capture_hotkey(&self, raw: &str) -> Result<(bool, bool), String> {
        let Some(clean) = normalize_hotkey(raw) else {
            return Ok((false, false));
        };
        let mut guard = self.inner.lock().map_err(|e| e.to_string())?;
        guard.settings.capture_hotkey = clean;
        let persist_failed = if guard.write_blocked {
            false
        } else {
            persist_to_disk(&self.path, &guard.settings).is_err()
        };
        Ok((true, persist_failed))
    }

    pub fn set_clip_hotkey(&self, raw: &str) -> Result<(bool, bool), String> {
        let Some(clean) = normalize_hotkey(raw) else {
            return Ok((false, false));
        };
        let mut guard = self.inner.lock().map_err(|e| e.to_string())?;
        guard.settings.clip_hotkey = clean;
        let persist_failed = if guard.write_blocked {
            false
        } else {
            persist_to_disk(&self.path, &guard.settings).is_err()
        };
        Ok((true, persist_failed))
    }
}

fn load_from_disk(path: &Path) -> (Settings, bool, Option<SettingsLoadProblem>) {
    if !path.exists() {
        let mut defaults = default_with_extension_id();
        defaults.language = os_default_lang();
        return (defaults, false, None);
    }

    let text = match read_with_retry(path) {
        Ok(t) => t,
        Err(err) => {
            eprintln!("[settings] could not read settings.json, leaving untouched: {err}");
            return (
                default_with_extension_id(),
                true,
                Some(SettingsLoadProblem::Unreadable),
            );
        }
    };

    match serde_json::from_str::<Value>(&text) {
        Ok(val) => (normalize_settings_value(&val), false, None),
        Err(err) => {
            eprintln!("[settings] settings.json is corrupt, preserving backup: {err}");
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

fn read_with_retry(path: &Path) -> std::io::Result<String> {
    let mut last_err = None;
    for attempt in 1..=4u64 {
        match std::fs::read_to_string(path) {
            Ok(s) => return Ok(s),
            Err(e) => {
                last_err = Some(e);
                if attempt < 4 {
                    thread::sleep(Duration::from_millis(80 * attempt));
                }
            }
        }
    }
    Err(last_err.unwrap())
}

fn persist_to_disk(path: &Path, settings: &Settings) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let json = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));

    for attempt in 1..=5u64 {
        let res = std::fs::write(&tmp, &json).and_then(|()| std::fs::rename(&tmp, path));
        if res.is_ok() {
            return Ok(());
        }
        let _ = std::fs::remove_file(&tmp);
        if attempt == 5 {
            if std::fs::write(path, &json).is_ok() {
                return Ok(());
            }
            return Err(format!("Failed to persist settings to {}", path.display()));
        }
        thread::sleep(Duration::from_millis(80 * attempt));
    }
    Ok(())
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
        return defaults;
    };

    let thumb_raw = obj.get("thumbnailSize").and_then(Value::as_f64);
    let thumbnail_size = match thumb_raw.filter(|v| v.is_finite()).map(|v| v.trunc() as i32) {
        Some(120 | 180) => 150,
        Some(160 | 260) => 230,
        Some(220 | 360) => 320,
        Some(n) => n.clamp(80, 360),
        None => defaults.thumbnail_size,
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
    let low_memory_mode = obj.get("lowMemoryMode").and_then(Value::as_bool) == Some(true);
    let show_ai_tags = obj.get("showAiTags").and_then(Value::as_bool) == Some(true);

    let theme = match obj.get("theme").and_then(Value::as_str) {
        Some("dark") => Theme::Dark,
        Some("light") => Theme::Light,
        Some("system") => Theme::System,
        _ => Theme::Dark,
    };

    let language = match obj.get("language").and_then(Value::as_str) {
        Some("en") => Lang::En,
        _ => Lang::Ja,
    };

    let video_export_format = match obj.get("videoExportFormat").and_then(Value::as_str) {
        Some("h264") => VideoExportFormat::H264,
        _ => VideoExportFormat::Original,
    };

    let capture_resize = match obj.get("captureResize").and_then(Value::as_str) {
        Some("fhd") => CaptureResize::Fhd,
        Some("hd") => CaptureResize::Hd,
        Some("screen") => CaptureResize::Screen,
        _ => CaptureResize::Source,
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
        low_memory_mode,
        allowed_extension_ids,
        show_ai_tags,
        theme,
        language,
        video_export_format,
        capture_resize,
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
    if trimmed.is_empty() || trimmed.len() > MAX_PATH_LEN {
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
                if out.len() >= MAX_PREVIOUS_ROOTS {
                    break;
                }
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
    }

    #[test]
    fn maps_os_locales_to_ja_or_en() {
        assert_eq!(lang_from_locale("ja-JP"), Lang::Ja);
        assert_eq!(lang_from_locale("ja"), Lang::Ja);
        assert_eq!(lang_from_locale("en-US"), Lang::En);
        assert_eq!(lang_from_locale("fr-FR"), Lang::En);
    }

    #[test]
    fn preserves_corrupt_settings_and_reports_load_problem() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("settings.json");
        std::fs::write(&path, "{not valid json").unwrap();

        let store = SettingsStore::load(path.clone());
        assert_eq!(store.load_problem(), Some(SettingsLoadProblem::Corrupt));
        assert!(!path.exists());
    }

    #[test]
    fn persists_patch_atomically_and_reloads() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("settings.json");
        let store = SettingsStore::load(path.clone());

        let (updated, persist_failed) = store
            .apply_patch(SettingsPatch {
                thumbnail_size: Some(320),
                show_ai_tags: Some(true),
                theme: Some(Theme::Dark),
                ..Default::default()
            })
            .unwrap();
        assert!(!persist_failed);
        assert_eq!(updated.thumbnail_size, 320);
        assert!(updated.show_ai_tags);

        let reloaded = SettingsStore::load(path).get();
        assert_eq!(reloaded.thumbnail_size, 320);
        assert!(reloaded.show_ai_tags);
        assert_eq!(reloaded.theme, Theme::Dark);
    }
}
