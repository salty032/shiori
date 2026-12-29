use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{AppHandle, Manager};

use crate::browser::ws_server::AppToExtensionMessage;
use crate::commands::AppState;
use crate::system::busy::show_confirm_dialog_default_no;
use crate::system::window::mark_quitting;
use crate::types::Lang;

static QUIT_CONFIRM_PENDING: AtomicBool = AtomicBool::new(false);
static TEARDOWN_DONE: AtomicBool = AtomicBool::new(false);

struct QuitConfirmGuard;
impl Drop for QuitConfirmGuard {
    fn drop(&mut self) {
        QUIT_CONFIRM_PENDING.store(false, Ordering::SeqCst);
    }
}

fn try_acquire_quit_confirm() -> Option<QuitConfirmGuard> {
    if QUIT_CONFIRM_PENDING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        Some(QuitConfirmGuard)
    } else {
        None
    }
}

fn cancel_active_tasks(state: &AppState) {
    state.export_task.cancel();
    state.share_export_task.cancel();
    state.share_import_task.cancel();
    state.capture_move_task.cancel();
    state.import_task.cancel();
    state.retag_task.cancel();
    state.tagger.cancel_model_download();
}

fn wait_for_busy_tasks(state: &AppState) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while state.busy.has_active() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Runs idempotent shutdown teardown: stops active recording (releasing browser UI), unregisters
/// all global shortcuts, stops the local WebSocket server, and removes drag temp files.
pub fn run_shutdown_teardown(app: &AppHandle) {
    if TEARDOWN_DONE
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    if let Some(state) = app.try_state::<AppState>() {
        // Signal all long-running M4/M5 tasks to cancel so file rollbacks complete cleanly
        cancel_active_tasks(&state);

        state.replay.stop_all(&state.bridge);
        if state.recorder.is_in_progress() {
            state.recorder.stop_if_active();
            state
                .bridge
                .hub()
                .broadcast(&AppToExtensionMessage::PostCapture {
                    immediate: Some(true),
                });
        }
        state.hotkeys.unregister_all(app);
        state.bridge.hub().stop();
    }
    crate::win32::drag::cleanup_drag_temp_dir();
}

fn finalize_quit_and_exit(app: &AppHandle, wait_for_tasks: bool) {
    if let Some(st) = app.try_state::<AppState>() {
        st.recorder.finish_for_exit();
    }
    mark_quitting();
    run_shutdown_teardown(app);
    if let Some(st) = app.try_state::<AppState>() {
        if wait_for_tasks {
            wait_for_busy_tasks(&st);
        }
        // Match Electron's `autoUpdater.autoInstallOnAppQuit = true`:
        // if an update finished downloading and was deferred ("Later"), install it silently on exit
        // without relaunching (`relaunch = false`).
        if let Some(downloaded) = st.updater.take_downloaded_update() {
            if let Err(err) =
                crate::system::updater::spawn_silent_installer(&downloaded.installer_path, false)
            {
                crate::system::diag_log::log_error(&format!(
                    "[updater] autoInstallOnAppQuit failed: {err}"
                ));
            }
        }
    }
    app.exit(0);
}

/// Centralized quit flow matching `app/src/main/system/shutdown.ts`:
/// - If any task or recording is active, asks for confirmation (default: Cancel).
/// - Prevents concurrent confirmation dialogs.
/// - Finish accepted clips (including verification) before teardown. Give other tasks up to 3s to roll back.
pub fn request_quit(app: &AppHandle) {
    let Some(state) = app.try_state::<AppState>() else {
        mark_quitting();
        app.exit(0);
        return;
    };

    let lang = state.settings.get().language;
    let recording = state.recorder.is_in_progress();
    let labels = state.busy.active_labels(lang, recording);
    let saving = recording || state.recorder.has_clip_jobs();

    let Some(guard) = try_acquire_quit_confirm() else {
        return;
    };
    if labels.is_empty() {
        let app = app.clone();
        std::thread::spawn(move || {
            let _guard = guard;
            finalize_quit_and_exit(&app, false);
        });
        return;
    }

    let sep = match lang {
        Lang::Ja => "・",
        Lang::En => ", ",
    };
    let joined = labels.join(sep);
    let (title, body) = match lang {
        Lang::Ja if saving => (
                "終了の確認",
                format!("{joined}が進行中です。\n\n録画中なら停止し、動画の保存とコマの確認が終わるまで待ちます。ほかの処理は中断されます。\n終了しますか？"),
            ),
            Lang::En if saving => (
                "Confirm quit",
                format!("Still running: {joined}\n\nShiori will stop any active recording and wait for video saving and frame checks to finish. Other tasks will be canceled.\nContinue?"),
            ),
            Lang::Ja => (
                "終了の確認",
            format!(
                "{joined}が進行中です。\n\n終了すると、進行中の処理は中断されます。\n処理を中止して終了しますか？"
            ),
        ),
        Lang::En => (
            "Confirm quit",
            format!(
                "Still running: {joined}\n\nQuitting cancels anything in progress.\nStop and quit?"
            ),
        ),
    };

    let app_clone = app.clone();
    std::thread::spawn(move || {
        let _guard = guard;
        let proceed = show_confirm_dialog_default_no(title, &body);
        if proceed {
            finalize_quit_and_exit(&app_clone, true);
        }
    });
}

/// Centralized update-install flow matching `app/src/main/system/shutdown.ts` (`runUpdate`):
/// confirms if busy/recording (default: Cancel), spawns the downloaded NSIS installer silently
/// (`/S /R /UPDATE /NS`) BEFORE irreversible teardown so spawn errors never brick the app,
/// then tears down cleanly and exits.
pub fn request_update_install(app: &AppHandle) -> Result<(), String> {
    let Some(_guard) = try_acquire_quit_confirm() else {
        return Ok(());
    };
    let Some(state) = app.try_state::<AppState>() else {
        return Ok(());
    };
    let Some(downloaded) = state.updater.downloaded_update() else {
        return Ok(());
    };

    if !downloaded.installer_path.is_file() {
        return Err(format!(
            "Downloaded installer not found: {}",
            downloaded.installer_path.display()
        ));
    }

    let lang = state.settings.get().language;
    let recording = state.recorder.is_in_progress();
    let labels = state.busy.active_labels(lang, recording);
    let saving = recording || state.recorder.has_clip_jobs();

    if !labels.is_empty() {
        let sep = match lang {
            Lang::Ja => "・",
            Lang::En => ", ",
        };
        let joined = labels.join(sep);
        let (title, body) = match lang {
            Lang::Ja if saving => (
                "更新の確認",
                format!("{joined}が進行中です。\n\n録画中なら停止し、動画の保存とコマの確認が終わるまで待ちます。ほかの処理は中断されます。\n更新しますか？"),
            ),
            Lang::En if saving => (
                "Confirm update",
                format!("Still running: {joined}\n\nShiori will stop any active recording and wait for video saving and frame checks to finish. Other tasks will be canceled.\nContinue?"),
            ),
            Lang::Ja => (
                "更新の確認",
                format!(
                    "{joined}が進行中です。\n\n今すぐ更新すると、進行中の処理は中断されます。\n処理を中止して更新しますか？"
                ),
            ),
            Lang::En => (
                "Confirm update",
                format!(
                    "Still running: {joined}\n\nUpdating now cancels anything in progress.\nStop and update now?"
                ),
            ),
        };
        if !show_confirm_dialog_default_no(title, &body) {
            return Ok(());
        }
        cancel_active_tasks(&state);
    }

    // Launch installer BEFORE marking quitting / tearing down hotkeys & WS so any launch error
    // leaves Shiori fully functional instead of a zombie process.
    state.recorder.finish_for_exit();
    wait_for_busy_tasks(&state);
    if let Err(err) =
        crate::system::updater::spawn_silent_installer(&downloaded.installer_path, true)
    {
        state.recorder.cancel_exit();
        return Err(err);
    }
    let _ = state.updater.take_downloaded_update();

    mark_quitting();
    run_shutdown_teardown(app);
    wait_for_busy_tasks(&state);
    app.exit(0);
    Ok(())
}
