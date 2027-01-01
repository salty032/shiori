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
    while state.busy.has_active() {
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

fn confirm_tasks(state: &AppState, update: bool) -> bool {
    let lang = state.settings.get().language;
    let (cancel, wait) = state.busy.shutdown_tasks(lang);
    let recording = state.recorder.has_unstopped_recording();
    if cancel.is_empty() && wait.is_empty() && !(update && recording) {
        return true;
    }
    let mut lines = Vec::new();
    let title = match lang {
        Lang::Ja => {
            if !cancel.is_empty() {
                lines.push(format!(
                    "{}を中止し、後片付けを待ちます。",
                    cancel.join("、")
                ));
            }
            if !wait.is_empty() {
                lines.push(format!("{}が終わるまで待ちます。", wait.join("、")));
            }
            if recording && !update {
                lines.push("停止していない録画は破棄します。".into());
            }
            if (update && recording) || state.recorder.has_clip_jobs() {
                lines.push(
                    if update && recording {
                        "録画中なら停止して保存し、保存とコマの照合が終わるまで待ちます。"
                    } else {
                        "依頼済みの保存とコマの照合が終わるまで待ちます。"
                    }
                    .into(),
                );
            }
            lines.push(
                if update {
                    "更新しますか？"
                } else {
                    "終了しますか？"
                }
                .into(),
            );
            if update {
                "更新の確認"
            } else {
                "終了の確認"
            }
        }
        Lang::En => {
            if !cancel.is_empty() {
                lines.push(format!(
                    "Cancel and wait for cleanup: {}.",
                    cancel.join(", ")
                ));
            }
            if !wait.is_empty() {
                lines.push(format!("Wait for completion: {}.", wait.join(", ")));
            }
            if recording && !update {
                lines.push("Any recording still in progress will be discarded.".into());
            }
            if (update && recording) || state.recorder.has_clip_jobs() {
                lines.push(if update && recording { "Active recording will stop and be saved. Shiori will wait for saving and frame checks." } else { "Shiori will wait for requested saves and frame checks." }.into());
            }
            lines.push(if update { "Update now?" } else { "Quit now?" }.into());
            if update {
                "Confirm update"
            } else {
                "Confirm quit"
            }
        }
    };
    show_confirm_dialog_default_no(title, &lines.join("\n\n"))
}

fn drain_for_exit(state: &AppState, discard_active: bool) {
    // Stop admission before sending cancellations. A picker returning later
    // must not start a new job after the last wait.
    state.busy.set_closing(true);
    state.tagger.set_closing(true);
    cancel_active_tasks(state);
    state.recorder.finish_on_shutdown(discard_active);
    wait_for_busy_tasks(state);
}

fn finalize_quit_and_exit(app: &AppHandle) {
    if let Some(st) = app.try_state::<AppState>() {
        if !confirm_tasks(&st, false) {
            return;
        }
        drain_for_exit(&st, true);
    }
    mark_quitting();
    run_shutdown_teardown(app);
    if let Some(st) = app.try_state::<AppState>() {
        // Match Electron's `autoUpdater.autoInstallOnAppQuit = true`:
        // if an update finished downloading and was deferred ("Later"), install it silently on exit
        // without relaunching (`relaunch = false`).
        if let Some(downloaded) = st.updater.take_downloaded_update() {
            if let Err(err) = crate::system::updater::spawn_silent_installer(&downloaded, false) {
                crate::system::diag_log::log_error(&format!(
                    "[updater] autoInstallOnAppQuit failed: {err}"
                ));
            }
        }
    }
    app.exit(0);
}

/// Keep the UI thread free while workers finish or roll back.
pub fn request_quit(app: &AppHandle) {
    let Some(guard) = try_acquire_quit_confirm() else {
        return;
    };
    let app = app.clone();
    std::thread::spawn(move || {
        let _guard = guard;
        finalize_quit_and_exit(&app);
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

    if !confirm_tasks(&state, true) {
        return Ok(());
    }
    drain_for_exit(&state, false);

    // Launch installer BEFORE marking quitting / tearing down hotkeys & WS so any launch error
    // leaves Shiori fully functional instead of a zombie process.
    if let Err(err) = crate::system::updater::spawn_silent_installer(&downloaded, true) {
        state.recorder.cancel_exit();
        state.replay.resume_after_recording();
        state.tagger.set_closing(false);
        state.busy.set_closing(false);
        return Err(err);
    }
    let _ = state.updater.take_downloaded_update();

    mark_quitting();
    run_shutdown_teardown(app);
    app.exit(0);
    Ok(())
}
