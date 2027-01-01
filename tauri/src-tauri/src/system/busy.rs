use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::types::Lang;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BusyTaskKind {
    ThumbRepair,
    Trim,
    ClipStill,
    Export,
    Import,
    LibraryImport,
    CaptureMove,
    Retag,
    ModelDownload,
    ClipSave,
    ReplaySave,
}

impl BusyTaskKind {
    pub fn label(self, lang: Lang) -> &'static str {
        match (self, lang) {
            (BusyTaskKind::ThumbRepair, Lang::Ja) => "サムネイルの修復",
            (BusyTaskKind::ThumbRepair, Lang::En) => "Thumbnail repair",
            (BusyTaskKind::ClipStill, Lang::Ja) => "動画からの静止画保存",
            (BusyTaskKind::ClipStill, Lang::En) => "Saving a still from video",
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
            (BusyTaskKind::ReplaySave, Lang::Ja) => "リプレイの保存",
            (BusyTaskKind::ReplaySave, Lang::En) => "Saving replay",
            (BusyTaskKind::ClipSave, Lang::Ja) => "録画",
            (BusyTaskKind::ClipSave, Lang::En) => "Recording",
        }
    }
}

/// Centralized active-task registry matching `app/src/main/system/busy.ts`.
/// Protects low-memory window close and quit confirmation from silently aborting live work.
#[derive(Clone, Default)]
pub struct BusyTasks {
    state: Arc<Mutex<Registry>>,
}

#[derive(Default)]
struct Registry {
    closing: bool,
    counts: HashMap<BusyTaskKind, usize>,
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
    pub fn closing(&self) -> bool {
        self.state.lock().map_or(true, |s| s.closing)
    }

    pub fn set_closing(&self, closing: bool) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).closing = closing;
    }

    pub fn begin(&self, kind: BusyTaskKind) -> Option<BusyGuard> {
        let mut state = self.state.lock().ok()?;
        if state.closing {
            return None;
        }
        *state.counts.entry(kind).or_insert(0) += 1;
        Some(BusyGuard {
            tasks: self.clone(),
            kind,
        })
    }

    fn end(&self, kind: BusyTaskKind) {
        if let Ok(mut state) = self.state.lock() {
            let map = &mut state.counts;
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
        self.state
            .lock()
            .map(|m| !m.counts.is_empty())
            .unwrap_or(false)
    }

    pub fn shutdown_tasks(&self, lang: Lang) -> (Vec<&'static str>, Vec<&'static str>) {
        let mut cancel = Vec::new();
        let mut wait = Vec::new();
        if let Ok(state) = self.state.lock() {
            for &kind in state.counts.keys() {
                match kind {
                    BusyTaskKind::ClipSave | BusyTaskKind::ReplaySave => continue,
                    BusyTaskKind::Trim | BusyTaskKind::ClipStill | BusyTaskKind::ThumbRepair => wait.push(kind.label(lang)),
                    _ => cancel.push(kind.label(lang)),
                }
            }
        }
        cancel.sort_unstable();
        wait.sort_unstable();
        (cancel, wait)
    }

    #[cfg(test)]
    pub fn active_labels(&self, lang: Lang, recording_active: bool) -> Vec<&'static str> {
        let mut labels: Vec<&'static str> = Vec::new();
        if recording_active {
            labels.push(match lang {
                Lang::Ja => "録画",
                Lang::En => "Recording",
            });
        }
        if let Ok(state) = self.state.lock() {
            for &kind in state.counts.keys() {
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
    crate::system::diag_log::log_error(&format!("[dialog:error] {title}: {body}"));
}

/// Native Win32 modal Yes/No confirmation dialog with **No/Cancel as the default button**
/// (`MB_DEFBUTTON2`) so pressing Enter accidentally never destroys active work.
#[cfg(windows)]
pub fn show_confirm_dialog_default_no(title: &str, body: &str) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::MB_DEFBUTTON2;
    confirm_dialog(title, body, MB_DEFBUTTON2)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LibraryChoice { Restore, Create, Exit }

// The library is missing before the webview exists. Use native command links
// so creating a new library always requires an explicit choice.
#[cfg(windows)]
pub(crate) fn choose_library(lang: Lang, body: &str) -> LibraryChoice {
    use windows::Win32::UI::Controls::{
        TaskDialogIndirect, TASKDIALOGCONFIG, TASKDIALOG_BUTTON,
        TDF_ALLOW_DIALOG_CANCELLATION, TDF_USE_COMMAND_LINKS,
    };
    use windows_core::{HSTRING, PCWSTR};
    let (heading, labels) = match lang {
        Lang::Ja => ("ライブラリが見つかりません", ["バックアップから復元する", "新しいライブラリを作成する", "終了する"]),
        Lang::En => ("Library not found", ["Restore from backup", "Create a new library", "Exit"]),
    };
    let title = HSTRING::from("Shiori");
    let heading = HSTRING::from(heading);
    let body = HSTRING::from(body);
    let labels = labels.map(HSTRING::from);
    const RESTORE: i32 = 101;
    const CREATE: i32 = 102;
    const EXIT: i32 = 103;
    let buttons = [RESTORE, CREATE, EXIT].map(|id| TASKDIALOG_BUTTON {
        nButtonID: id,
        pszButtonText: PCWSTR(labels[(id - RESTORE) as usize].as_ptr()),
    });
    let config = TASKDIALOGCONFIG {
        cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
        dwFlags: TDF_USE_COMMAND_LINKS | TDF_ALLOW_DIALOG_CANCELLATION,
        pszWindowTitle: PCWSTR(title.as_ptr()),
        pszMainInstruction: PCWSTR(heading.as_ptr()),
        pszContent: PCWSTR(body.as_ptr()),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: RESTORE,
        ..Default::default()
    };
    let mut selected = EXIT;
    // The strings and buttons outlive this synchronous call.
    if unsafe { TaskDialogIndirect(&config, Some(&mut selected), None, None) }.is_err() {
        show_error_dialog("Shiori", match lang {
            Lang::Ja => "復元画面を開けませんでした。ライブラリを変更せずに終了します。",
            Lang::En => "Could not open the recovery dialog. Shiori will exit without changing the library.",
        });
        return LibraryChoice::Exit;
    }
    match selected {
        RESTORE => LibraryChoice::Restore,
        CREATE => LibraryChoice::Create,
        _ => LibraryChoice::Exit,
    }
}

#[cfg(windows)]
fn confirm_dialog(
    title: &str,
    body: &str,
    default_button: windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_STYLE,
) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_ICONWARNING, MB_SETFOREGROUND, MB_YESNO,
    };
    use windows_core::HSTRING;

    let title_w = HSTRING::from(title);
    let body_w = HSTRING::from(body);
    let res = unsafe {
        MessageBoxW(
            None,
            &body_w,
            &title_w,
            MB_YESNO | MB_ICONWARNING | MB_SETFOREGROUND | default_button,
        )
    };
    res == IDYES
}

#[cfg(not(windows))]
pub(crate) fn choose_library(_lang: Lang, _body: &str) -> LibraryChoice {
    LibraryChoice::Exit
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
    mutex_handle: windows::Win32::Foundation::HANDLE,
    #[cfg(windows)]
    wakeup_event: Option<windows::Win32::Foundation::HANDLE>,
}

#[cfg(windows)]
unsafe impl Send for SingleInstanceGuard {}
#[cfg(windows)]
unsafe impl Sync for SingleInstanceGuard {}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        use windows::Win32::Foundation::CloseHandle;
        unsafe {
            if let Some(ev) = self.wakeup_event.take() {
                let _ = CloseHandle(ev);
            }
            let _ = CloseHandle(self.mutex_handle);
        }
    }
}

#[cfg(windows)]
fn single_instance_names(is_dev_isolated: bool) -> (&'static str, &'static str) {
    if is_dev_isolated {
        (
            "Local\\Shiori-v2-SingleInstance-Dev",
            "Local\\Shiori-v2-Wakeup-Dev",
        )
    } else {
        ("Local\\Shiori-v2-SingleInstance", "Local\\Shiori-v2-Wakeup")
    }
}

impl SingleInstanceGuard {
    /// Spawns a zero-CPU waiter thread that listens for second-instance launch signals and
    /// opens/focuses the Shiori main window (including recreating WebView2 in low-memory mode
    /// and restoring taskbar visibility after `--hidden` login startup).
    #[cfg(windows)]
    pub fn start_wakeup_listener(&mut self, app: tauri::AppHandle) {
        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::{WaitForSingleObject, INFINITE};

        let Some(ev) = self.wakeup_event.take() else {
            return;
        };
        let raw_ev = ev.0 as isize;
        let _ = std::thread::Builder::new()
            .name("shiori-instance-wakeup".to_string())
            .spawn(move || {
                let handle = windows::Win32::Foundation::HANDLE(raw_ev as *mut core::ffi::c_void);
                loop {
                    let wait = unsafe { WaitForSingleObject(handle, INFINITE) };
                    if wait != WAIT_OBJECT_0 {
                        break;
                    }
                    if crate::system::window::is_quitting() {
                        break;
                    }
                    let app_clone = app.clone();
                    let _ = app.run_on_main_thread(move || {
                        crate::system::window::show_or_create_main_window(&app_clone, false);
                    });
                }
                unsafe {
                    let _ = CloseHandle(handle);
                }
            });
    }

    #[cfg(not(windows))]
    pub fn start_wakeup_listener(&mut self, _app: tauri::AppHandle) {}
}

#[cfg(windows)]
pub fn acquire_single_instance_lock(is_dev_isolated: bool) -> Option<SingleInstanceGuard> {
    use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::{CreateEventW, CreateMutexW};
    use windows_core::HSTRING;

    let (mutex_name, event_name) = single_instance_names(is_dev_isolated);
    let mutex_w = HSTRING::from(mutex_name);
    let handle = unsafe { CreateMutexW(None, false, &mutex_w) }.ok()?;
    let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if already_exists {
        unsafe {
            let _ = CloseHandle(handle);
        }
        signal_existing_instance(event_name);
        return None;
    }

    let event_w = HSTRING::from(event_name);
    let wakeup_event = unsafe { CreateEventW(None, false, false, &event_w) }.ok();
    Some(SingleInstanceGuard {
        mutex_handle: handle,
        wakeup_event,
    })
}

#[cfg(not(windows))]
pub fn acquire_single_instance_lock(_is_dev_isolated: bool) -> Option<SingleInstanceGuard> {
    Some(SingleInstanceGuard {})
}

#[cfg(windows)]
fn signal_existing_instance(event_name: &str) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenEventW, SetEvent, EVENT_MODIFY_STATE};
    use windows_core::HSTRING;

    let event_w = HSTRING::from(event_name);
    unsafe {
        if let Ok(ev) = OpenEventW(EVENT_MODIFY_STATE, false, &event_w) {
            let _ = SetEvent(ev);
            let _ = CloseHandle(ev);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_waits_for_started_work_and_blocks_new_work_until_update_failure() {
        let busy = BusyTasks::default();
        let still = busy.begin(BusyTaskKind::ClipStill).unwrap();
        busy.set_closing(true);
        assert_eq!(busy.shutdown_tasks(Lang::Ja), (vec![], vec!["動画からの静止画保存"]));
        assert!(busy.begin(BusyTaskKind::ModelDownload).is_none());
        assert!(busy.has_active());
        drop(still);
        assert!(!busy.has_active());
        busy.set_closing(false);
        assert!(busy.begin(BusyTaskKind::ModelDownload).is_some());
    }

    #[test]
    fn replay_save_blocks_silent_quit_until_guard_drops() {
        let busy = BusyTasks::default();
        let guard = busy.begin(BusyTaskKind::ReplaySave);
        assert_eq!(busy.shutdown_tasks(Lang::Ja), (vec![],vec![]));
        {
            let _trim = busy.begin(BusyTaskKind::Trim);
            let _export = busy.begin(BusyTaskKind::Export);
            assert_eq!(busy.shutdown_tasks(Lang::Ja), (vec![BusyTaskKind::Export.label(Lang::Ja)],vec![BusyTaskKind::Trim.label(Lang::Ja)]));
        }
        assert_eq!(busy.active_labels(Lang::Ja, false), vec!["リプレイの保存"]);
        assert_eq!(busy.active_labels(Lang::En, false), vec!["Saving replay"]);
        drop(guard);
        assert!(busy.active_labels(Lang::Ja, false).is_empty());
    }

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
