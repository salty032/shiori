use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{AppHandle, Manager};

use crate::browser::ws_server::AppToExtensionMessage;
use crate::commands::AppState;
use crate::system::busy::show_confirm_dialog_default_no;
use crate::system::window::mark_quitting;
use crate::types::Lang;

static QUIT_CONFIRM_PENDING: AtomicBool = AtomicBool::new(false);
static TEARDOWN_DONE: AtomicBool = AtomicBool::new(false);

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
        state.export_task.cancel();
        state.share_export_task.cancel();
        state.share_import_task.cancel();
        state.capture_move_task.cancel();
        state.import_task.cancel();
        state.retag_task.cancel();
        state.tagger.cancel_model_download();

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

/// Centralized quit flow matching `app/src/main/system/shutdown.ts`:
/// - If any task or recording is active, asks for confirmation (default: Cancel).
/// - Prevents concurrent confirmation dialogs.
/// - On confirmation (or when idle), runs idempotent teardown, gives active tasks up to 3s to
///   roll back cleanly, and exits.
pub fn request_quit(app: &AppHandle) {
    let Some(state) = app.try_state::<AppState>() else {
        mark_quitting();
        app.exit(0);
        return;
    };

    let lang = state.settings.get().language;
    let recording = state.recorder.is_in_progress();
    let labels = state.busy.active_labels(lang, recording);

    if labels.is_empty() {
        mark_quitting();
        run_shutdown_teardown(app);
        app.exit(0);
        return;
    }

    if QUIT_CONFIRM_PENDING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }

    let sep = match lang {
        Lang::Ja => "・",
        Lang::En => ", ",
    };
    let joined = labels.join(sep);
    let (title, body) = match lang {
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
        let proceed = show_confirm_dialog_default_no(title, &body);
        QUIT_CONFIRM_PENDING.store(false, Ordering::SeqCst);
        if proceed {
            mark_quitting();
            run_shutdown_teardown(&app_clone);
            // Allow active tasks (e.g. move_captures rollback) a short window to finish cleanly
            if let Some(st) = app_clone.try_state::<AppState>() {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
                while st.busy.has_active() && std::time::Instant::now() < deadline {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
            app_clone.exit(0);
        }
    });
}

/// Centralized update-install flow matching `app/src/main/system/shutdown.ts` (`runUpdate`):
/// confirms if busy/recording (default: Cancel), tears down cleanly, launches the downloaded
/// NSIS installer silently (`/S`), and exits.
pub fn request_update_install(app: &AppHandle) -> Result<(), String> {
    let Some(state) = app.try_state::<AppState>() else {
        return Ok(());
    };
    let Some(downloaded) = state.updater.downloaded_update() else {
        return Ok(());
    };

    let lang = state.settings.get().language;
    let recording = state.recorder.is_in_progress();
    let labels = state.busy.active_labels(lang, recording);

    if !labels.is_empty() {
        let sep = match lang {
            Lang::Ja => "・",
            Lang::En => ", ",
        };
        let joined = labels.join(sep);
        let (title, body) = match lang {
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
    }

    mark_quitting();
    run_shutdown_teardown(app);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while state.busy.has_active() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    crate::system::updater::spawn_silent_installer(&downloaded.installer_path)?;
    app.exit(0);
    Ok(())
}
