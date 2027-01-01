use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{Local, TimeZone};

use crate::system::busy::{BusyGuard, BusyTaskKind, BusyTasks};
use crate::system::paths::strip_windows_verbatim;

/// Direct port of `app/src/main/system/exclusive-task.ts`.
/// Ensures only one run of a given long-running job executes at a time and carries a shared
/// cancellation flag + optional `BusyTasks` registration.
#[derive(Clone, Default)]
pub struct ExclusiveTask {
    running: Arc<AtomicBool>,
    canceled: Arc<AtomicBool>,
}

pub struct ExclusiveTaskRun {
    running: Arc<AtomicBool>,
    canceled: Arc<AtomicBool>,
    _busy: Option<BusyGuard>,
}

impl ExclusiveTaskRun {
    pub fn is_canceled(&self) -> bool {
        self.canceled.load(Ordering::Relaxed)
    }

    pub fn cancel_flag(&self) -> &AtomicBool {
        &self.canceled
    }

    // Reserve exclusivity during the picker, but never wait for user input on quit.
    pub fn start_work(&mut self, busy: &BusyTasks, kind: BusyTaskKind) -> bool {
        self._busy = busy.begin(kind);
        self._busy.is_some() && !self.is_canceled()
    }
}

impl Drop for ExclusiveTaskRun {
    fn drop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
    }
}

impl ExclusiveTask {
    pub fn try_pick(&self, busy: &BusyTasks) -> Option<ExclusiveTaskRun> {
        let run = self.try_begin(None)?;
        (!busy.closing()).then_some(run)
    }

    pub fn try_begin(
        &self,
        busy: Option<(&BusyTasks, BusyTaskKind)>,
    ) -> Option<ExclusiveTaskRun> {
        if self
            .running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return None;
        }
        self.canceled.store(false, Ordering::SeqCst);
        let mut run = ExclusiveTaskRun {
            running: self.running.clone(),
            canceled: self.canceled.clone(),
            _busy: None,
        };
        if let Some((tasks, kind)) = busy {
            if !run.start_work(tasks, kind) {
                return None;
            }
        }
        Some(run)
    }

    pub fn cancel(&self) {
        self.canceled.store(true, Ordering::SeqCst);
    }
}

/// Direct port of `app/src/main/system/progress-throttle.ts`.
pub struct ProgressThrottle {
    total: usize,
    interval: Duration,
    last_sent: Option<Instant>,
    last_percent: i32,
}

impl ProgressThrottle {
    pub fn new(total: usize) -> Self {
        Self {
            total,
            interval: Duration::from_millis(25),
            last_sent: None,
            last_percent: -1,
        }
    }

    pub fn should_send(&mut self, current: usize) -> bool {
        if current >= self.total {
            return true;
        }
        let now = Instant::now();
        let percent = if self.total > 0 {
            ((current as f64 / self.total as f64) * 100.0).floor() as i32
        } else {
            0
        };
        let elapsed_ok = self
            .last_sent
            .map(|t| now.duration_since(t) >= self.interval)
            .unwrap_or(true);
        if percent != self.last_percent || elapsed_ok {
            self.last_sent = Some(now);
            self.last_percent = percent;
            true
        } else {
            false
        }
    }
}

/// Normalizes a path lexically (resolving `.` and `..`, stripping Windows `\\?\` prefix).
pub fn resolve_lexical(path: &Path) -> PathBuf {
    let stripped = strip_windows_verbatim(path.to_path_buf());
    let mut out = PathBuf::new();
    for comp in stripped.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    out
}

/// Returns true iff `target` is strictly inside `base` (not equal to `base`).
/// Direct port of `app/src/main/system/child-path.ts` (`isChildPath`).
pub fn is_child_path(base: &Path, target: &Path) -> bool {
    let b = resolve_lexical(base);
    let t = resolve_lexical(target);
    let b_comps: Vec<String> = b
        .components()
        .map(|c| {
            let s = c.as_os_str().to_string_lossy().to_string();
            if cfg!(windows) {
                s.to_lowercase()
            } else {
                s
            }
        })
        .collect();
    let t_comps: Vec<String> = t
        .components()
        .map(|c| {
            let s = c.as_os_str().to_string_lossy().to_string();
            if cfg!(windows) {
                s.to_lowercase()
            } else {
                s
            }
        })
        .collect();
    t_comps.len() > b_comps.len() && t_comps[..b_comps.len()] == b_comps[..]
}

/// Returns the relative suffix of `target` beneath `base` when `is_child_path(base, target)` holds.
pub fn relative_child_path(base: &Path, target: &Path) -> Option<PathBuf> {
    if !is_child_path(base, target) {
        return None;
    }
    let b = resolve_lexical(base);
    let t = resolve_lexical(target);
    let b_count = b.components().count();
    let mut rel = PathBuf::new();
    for comp in t.components().skip(b_count) {
        rel.push(comp.as_os_str());
    }
    Some(rel)
}

/// Direct port of `sanitizeFilename` in `app/src/main/ipc/ipc-validation.ts`.
pub fn sanitize_filename(value: &str) -> String {
    let replaced: String = value
        .chars()
        .map(|ch| {
            if matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
                || (ch as u32) <= 0x1F
            {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let collapsed = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_end_matches(['.', ' ']);
    let base = if trimmed.is_empty() {
        "capture"
    } else {
        trimmed
    };
    base.chars().take(120).collect()
}

/// Direct port of `formatDateForFilename` in `app/src/main/ipc/ipc-validation.ts`.
pub fn format_date_for_filename(epoch_ms: i64) -> String {
    let dt = Local
        .timestamp_millis_opt(epoch_ms)
        .single()
        .unwrap_or_else(Local::now);
    dt.format("%Y%m%d_%H%M%S").to_string()
}

/// Direct port of `formatTimecodeForFilename` in `app/src/main/ipc/ipc-validation.ts`.
pub fn format_timecode_for_filename(value: Option<f64>) -> String {
    let Some(v) = value else {
        return String::new();
    };
    if !v.is_finite() {
        return String::new();
    }
    let total = v.floor().max(0.0) as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}{m:02}{s:02}")
    } else {
        format!("{m:02}{s:02}")
    }
}

/// Direct port of `uniqueExportFilename` in `app/src/main/ipc/ipc-validation.ts`.
/// Used by library share export (`name`, `name_1.ext`, `name_2.ext`, ...).
pub fn unique_export_filename(dir: &Path, name: &str) -> String {
    let path = Path::new(name);
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|e| format!(".{e}"))
        .unwrap_or_default();
    let base = &name[..name.len() - ext.len()];
    let mut candidate = name.to_string();
    let mut n = 1usize;
    while dir.join(&candidate).exists() {
        candidate = format!("{base}_{n}{ext}");
        n += 1;
    }
    candidate
}

/// Direct port of `uniqueExportPath` in `app/src/main/ipc/ipc-validation.ts`.
/// Used by selected-items export (`name.ext`, `name (2).ext`, ...).
pub fn unique_export_path(
    dest_dir: &Path,
    preferred_name: &str,
    used: &mut HashSet<String>,
) -> PathBuf {
    let p = Path::new(preferred_name);
    let parsed_ext = p
        .extension()
        .and_then(|s| s.to_str())
        .map(|e| format!(".{e}"))
        .unwrap_or_else(|| ".png".to_string());
    let stem = if preferred_name.len() >= parsed_ext.len() {
        &preferred_name[..preferred_name.len() - parsed_ext.len()]
    } else {
        preferred_name
    };
    let base = sanitize_filename(stem);
    let ext = if parsed_ext.eq_ignore_ascii_case(".png") {
        ".png".to_string()
    } else {
        parsed_ext
    };
    for i in 1usize.. {
        let name = if i == 1 {
            format!("{base}{ext}")
        } else {
            format!("{base} ({i}){ext}")
        };
        let target = dest_dir.join(&name);
        let key = target.to_string_lossy().to_lowercase();
        if !used.contains(&key) && !target.exists() {
            used.insert(key);
            return target;
        }
    }
    unreachable!()
}

pub const MAX_IMPORT_VIDEO_SECONDS: f64 = 30.0;
pub const IMPORT_VIDEO_SECONDS_EPS: f64 = 0.5;

/// Direct port of `importDurationError` in `app/src/main/ipc/ipc-import.ts`.
pub fn import_duration_error(duration: Option<f64>, name: &str) -> Option<String> {
    let Some(dur) = duration else {
        return Some(format!("duration unknown: {name}"));
    };
    if !dur.is_finite() {
        return Some(format!("duration unknown: {name}"));
    }
    if dur > MAX_IMPORT_VIDEO_SECONDS + IMPORT_VIDEO_SECONDS_EPS {
        return Some(format!(
            "too long ({}s > {}s): {name}",
            dur.round() as i64,
            MAX_IMPORT_VIDEO_SECONDS as i64
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn child_path_and_filename_helpers_match_electron() {
        assert!(is_child_path(Path::new(r"C:\Shiori\captures"), Path::new(r"C:\Shiori\captures\2026-08\a.png")));
        assert!(!is_child_path(Path::new(r"C:\Shiori\captures"), Path::new(r"C:\Shiori\captures")));
        assert!(!is_child_path(Path::new(r"C:\Shiori\captures"), Path::new(r"C:\Shiori\captures-evil\a.png")));
        assert_eq!(
            relative_child_path(Path::new(r"C:\Shiori\captures"), Path::new(r"C:\Shiori\captures\2026-08\a.png")),
            Some(PathBuf::from(r"2026-08\a.png"))
        );

        assert_eq!(sanitize_filename("a<b>c:d/e... "), "a_b_c_d_e");
        assert_eq!(sanitize_filename("   "), "capture");
        assert_eq!(format_timecode_for_filename(None), "");
        assert_eq!(format_timecode_for_filename(Some(65.9)), "0105");
        assert_eq!(format_timecode_for_filename(Some(3665.0)), "10105");

        let tmp = tempdir().unwrap();
        let mut used = HashSet::new();
        let p1 = unique_export_path(tmp.path(), "test.png", &mut used);
        let p2 = unique_export_path(tmp.path(), "test.png", &mut used);
        assert_eq!(p1.file_name().unwrap(), "test.png");
        assert_eq!(p2.file_name().unwrap(), "test (2).png");

        assert!(import_duration_error(Some(30.4), "a.webm").is_none());
        assert!(import_duration_error(Some(31.0), "a.webm").unwrap().contains("too long"));
        assert!(import_duration_error(None, "a.webm").unwrap().contains("duration unknown"));
    }

    #[test]
    fn closing_rejects_new_work_and_does_not_wait_for_folder_pickers() {
        let task = ExclusiveTask::default();
        let busy = BusyTasks::default();
        let mut picker = task.try_pick(&busy).unwrap();
        assert!(!busy.has_active());
        busy.set_closing(true);
        task.cancel();
        assert!(!picker.start_work(&busy, BusyTaskKind::Export));
        drop(picker);
        assert!(task.try_pick(&busy).is_none());
        assert!(task.try_begin(Some((&busy, BusyTaskKind::Import))).is_none());
        busy.set_closing(false);
        assert!(task.try_begin(Some((&busy, BusyTaskKind::Import))).is_some());
    }

    #[test]
    fn cancel_during_folder_selection_is_not_cleared() {
        let task = ExclusiveTask::default();
        let busy = BusyTasks::default();
        let mut picker = task.try_pick(&busy).unwrap();
        task.cancel();
        assert!(!picker.start_work(&busy, BusyTaskKind::LibraryImport));
    }

    #[test]
    fn exclusive_task_blocks_concurrent_runs_and_resets_cancel() {
        let task = ExclusiveTask::default();
        let busy = BusyTasks::default();
        {
            let run = task.try_begin(Some((&busy, BusyTaskKind::Export))).unwrap();
            assert!(busy.has_active());
            assert!(task.try_begin(None).is_none());
            assert!(!run.is_canceled());
            task.cancel();
            assert!(run.is_canceled());
        }
        assert!(!busy.has_active());
        let run2 = task.try_begin(None).unwrap();
        assert!(!run2.is_canceled());
    }
}
