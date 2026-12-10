use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::types::Lang;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BusyTaskKind {
    ThumbRepair,
    Trim,
    Export,
    Import,
    LibraryImport,
    CaptureMove,
    Retag,
    ModelDownload,
    ClipSave,
}

impl BusyTaskKind {
    pub fn label(self, lang: Lang) -> &'static str {
        match (self, lang) {
            (BusyTaskKind::ThumbRepair, Lang::Ja) => "サムネイルの修復",
            (BusyTaskKind::ThumbRepair, Lang::En) => "Thumbnail repair",
            (BusyTaskKind::Trim, Lang::Ja) => "動画の編集",
            (BusyTaskKind::Trim, Lang::En) => "Video editing",
            (BusyTaskKind::Export, Lang::Ja) => "エクスポート",
            (BusyTaskKind::Export, Lang::En) => "Export",
            (BusyTaskKind::Import, Lang::Ja) => "取り込み",
            (BusyTaskKind::Import, Lang::En) => "Import",
            (BusyTaskKind::LibraryImport, Lang::Ja) => "インポート",
            (BusyTaskKind::LibraryImport, Lang::En) => "Library import",
            (BusyTaskKind::CaptureMove, Lang::Ja) => "保存先の移動",
            (BusyTaskKind::CaptureMove, Lang::En) => "Moving captures",
            (BusyTaskKind::Retag, Lang::Ja) => "AIタグ付け",
            (BusyTaskKind::Retag, Lang::En) => "AI tagging",
            (BusyTaskKind::ModelDownload, Lang::Ja) => "AIモデルのダウンロード",
            (BusyTaskKind::ModelDownload, Lang::En) => "AI model download",
            (BusyTaskKind::ClipSave, Lang::Ja) => "録画",
            (BusyTaskKind::ClipSave, Lang::En) => "Recording",
        }
    }
}

/// Centralized active-task registry matching `app/src/main/system/busy.ts`.
/// Protects low-memory window close and quit confirmation from silently aborting live work.
#[derive(Clone, Default)]
pub struct BusyTasks {
    counts: Arc<Mutex<HashMap<BusyTaskKind, usize>>>,
}

pub struct BusyGuard {
    tasks: BusyTasks,
    kind: BusyTaskKind,
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.tasks.end(self.kind);
    }
}

impl BusyTasks {
    pub fn begin(&self, kind: BusyTaskKind) -> BusyGuard {
        if let Ok(mut map) = self.counts.lock() {
            *map.entry(kind).or_insert(0) += 1;
        }
        BusyGuard {
            tasks: self.clone(),
            kind,
        }
    }

    fn end(&self, kind: BusyTaskKind) {
        if let Ok(mut map) = self.counts.lock() {
            if let Some(c) = map.get_mut(&kind) {
                if *c <= 1 {
                    map.remove(&kind);
                } else {
                    *c -= 1;
                }
            }
        }
    }

    pub fn has_active(&self) -> bool {
        self.counts
            .lock()
            .map(|m| !m.is_empty())
            .unwrap_or(false)
    }

    pub fn active_labels(&self, lang: Lang, recording_active: bool) -> Vec<&'static str> {
        let mut labels: Vec<&'static str> = Vec::new();
        if recording_active {
            labels.push(match lang {
                Lang::Ja => "録画",
                Lang::En => "Recording",
            });
        }
        if let Ok(map) = self.counts.lock() {
            for &kind in map.keys() {
                let lbl = kind.label(lang);
                if !labels.contains(&lbl) {
                    labels.push(lbl);
                }
            }
        }
        labels
    }
}

/// Deduplicates repeated failure notices until a subsequent success resets the latch.
/// Direct port of `app/src/main/system/notify-until-fixed.ts`.
#[derive(Clone, Default)]
pub struct NotifyUntilFixed {
    notified: Arc<Mutex<bool>>,
}

impl NotifyUntilFixed {
    pub fn on_failure(&self) -> bool {
        if let Ok(mut g) = self.notified.lock() {
            if !*g {
                *g = true;
                return true;
            }
        }
        false
    }

    pub fn on_success(&self) {
        if let Ok(mut g) = self.notified.lock() {
            *g = false;
        }
    }
}

/// Native Win32 modal error dialog (used for fatal startup errors before WebView2 is ready).
#[cfg(windows)]
pub fn show_error_dialog(title: &str, body: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK, MB_SETFOREGROUND};
    use windows_core::HSTRING;

    let title_w = HSTRING::from(title);
    let body_w = HSTRING::from(body);
    unsafe {
        let _ = MessageBoxW(None, &body_w, &title_w, MB_OK | MB_ICONERROR | MB_SETFOREGROUND);
    }
}

#[cfg(not(windows))]
pub fn show_error_dialog(title: &str, body: &str) {
    eprintln!("[dialog:error] {title}: {body}");
}

/// Native Win32 modal Yes/No confirmation dialog with **No/Cancel as the default button**
/// (`MB_DEFBUTTON2`) so pressing Enter accidentally never destroys active work.
#[cfg(windows)]
pub fn show_confirm_dialog_default_no(title: &str, body: &str) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_SETFOREGROUND, MB_YESNO,
    };
    use windows_core::HSTRING;

    let title_w = HSTRING::from(title);
    let body_w = HSTRING::from(body);
    let res = unsafe {
        MessageBoxW(
            None,
            &body_w,
            &title_w,
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SETFOREGROUND,
        )
    };
    res == IDYES
}

#[cfg(not(windows))]
pub fn show_confirm_dialog_default_no(_title: &str, _body: &str) -> bool {
    false
}

/// Process-lifetime single-instance guard backed by a Win32 Named Mutex.
/// Debug (`Shiori-Dev`) and release (`Shiori`) use distinct mutex names matching Electron's
/// `userData` separation before `requestSingleInstanceLock()`.
pub struct SingleInstanceGuard {
    #[cfg(windows)]
    handle: windows::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
unsafe impl Send for SingleInstanceGuard {}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        use windows::Win32::Foundation::CloseHandle;
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

#[cfg(windows)]
pub fn acquire_single_instance_lock(is_dev_isolated: bool) -> Option<SingleInstanceGuard> {
    use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows_core::HSTRING;

    let name = if is_dev_isolated {
        "Local\\Shiori-v2-SingleInstance-Dev"
    } else {
        "Local\\Shiori-v2-SingleInstance"
    };
    let name_w = HSTRING::from(name);
    let handle = unsafe { CreateMutexW(None, false, &name_w) }.ok()?;
    let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if already_exists {
        unsafe {
            let _ = CloseHandle(handle);
        }
        focus_existing_shiori_window();
        return None;
    }
    Some(SingleInstanceGuard { handle })
}

#[cfg(not(windows))]
pub fn acquire_single_instance_lock(_is_dev_isolated: bool) -> Option<SingleInstanceGuard> {
    Some(SingleInstanceGuard {})
}

#[cfg(windows)]
fn focus_existing_shiori_window() {
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE,
    };
    use windows_core::{w, PCWSTR};

    unsafe {
        if let Ok(hwnd) = FindWindowW(PCWSTR::null(), w!("Shiori")) {
            if !hwnd.0.is_null() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_tasks_counts_and_labels_work() {
        let busy = BusyTasks::default();
        assert!(!busy.has_active());
        {
            let _g1 = busy.begin(BusyTaskKind::ThumbRepair);
            assert!(busy.has_active());
            assert_eq!(busy.active_labels(Lang::Ja, false), vec!["サムネイルの修復"]);
            assert_eq!(
                busy.active_labels(Lang::Ja, true),
                vec!["録画", "サムネイルの修復"]
            );
        }
        assert!(!busy.has_active());
    }

    #[test]
    fn notify_until_fixed_suppresses_repeats_and_resets_on_success() {
        let latch = NotifyUntilFixed::default();
        assert!(latch.on_failure());
        assert!(!latch.on_failure());
        assert!(!latch.on_failure());
        latch.on_success();
        assert!(latch.on_failure());
        assert!(!latch.on_failure());
    }
}
