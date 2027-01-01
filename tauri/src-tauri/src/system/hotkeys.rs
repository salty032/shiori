use std::sync::{Arc, Mutex};

use tauri::{AppHandle, Manager};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

use crate::browser::hotkey::to_tauri_shortcut;
use crate::commands::AppState;
use crate::system::busy::NotifyUntilFixed;
use crate::system::window::emit_or_queue_notice;
use crate::types::{Lang, Settings};

#[derive(Clone, Default)]
pub struct HotkeyRegistry {
    /// Stores the normalized hotkey (e.g. `"Alt+S"`) ONLY while actively registered with the OS.
    capture_shortcut: Arc<Mutex<Option<String>>>,
    clip_shortcut: Arc<Mutex<Option<String>>>,
    replay_shortcut: Arc<Mutex<Option<String>>>,
    capture_notify: NotifyUntilFixed,
    clip_notify: NotifyUntilFixed,
    replay_notify: NotifyUntilFixed,
}

fn replay_register_err(lang: Lang, hotkey: &str) -> String {
    match lang {
        Lang::Ja => format!(
            "リプレイホットキー {hotkey} を登録できませんでした。他のアプリで使われている可能性があります。"
        ),
        Lang::En => format!(
            "Could not register the {hotkey} replay hotkey. Another app may already be using it."
        ),
    }
}

fn capture_register_err(lang: Lang, hotkey: &str) -> String {
    match lang {
        Lang::Ja => format!(
            "ホットキー {hotkey} を登録できませんでした。他のアプリで使われている可能性があります。"
        ),
        Lang::En => format!(
            "Could not register the {hotkey} hotkey. Another app may already be using it."
        ),
    }
}

fn clip_register_err(lang: Lang, hotkey: &str) -> String {
    match lang {
        Lang::Ja => format!(
            "録画ホットキー {hotkey} を登録できませんでした。他のアプリで使われている可能性があります。"
        ),
        Lang::En => format!(
            "Could not register the {hotkey} recording hotkey. Another app may already be using it."
        ),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Capture,
    Clip,
    Replay,
}

impl HotkeyRegistry {
    // Only active shortcuts own a key. In particular, disabled replay reserves nothing.
    fn check_conflict(&self, target: Action, key: &str, lang: Lang) -> Result<(), String> {
        let requested = to_tauri_shortcut(key).parse::<Shortcut>().ok();
        for (action, slot, ja, en) in [
            (Action::Capture, &self.capture_shortcut, "静止画の撮影", "taking screenshots"),
            (Action::Clip, &self.clip_shortcut, "録画", "recording"),
            (Action::Replay, &self.replay_shortcut, "リプレイの保存", "saving replays"),
        ] {
            if action == target {
                continue;
            }
            let Some(owner_key) = slot.lock().ok().and_then(|s| s.clone()) else {
                continue;
            };
            if owner_key.eq_ignore_ascii_case(key)
                || requested.is_some_and(|k| to_tauri_shortcut(&owner_key).parse::<Shortcut>().ok() == Some(k))
            {
                return Err(match lang {
                    Lang::Ja => format!("{key} は{ja}に使用されています。別のキーを指定してください。"),
                    Lang::En => format!("{key} is already used for {en}. Choose a different shortcut."),
                });
            }
        }
        Ok(())
    }

    pub fn is_capture_registered(&self) -> bool {
        self.capture_shortcut
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false)
    }

    pub fn is_clip_registered(&self) -> bool {
        self.clip_shortcut
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false)
    }

    pub fn is_replay_registered(&self) -> bool {
        self.replay_shortcut
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false)
    }

    pub fn unregister_all(&self, app: &AppHandle) {
        let gs = app.global_shortcut();
        if let Ok(mut g) = self.capture_shortcut.lock() {
            if let Some(prev) = g.take() {
                let _ = gs.unregister(to_tauri_shortcut(&prev).as_str());
            }
        }
        if let Ok(mut g) = self.clip_shortcut.lock() {
            if let Some(prev) = g.take() {
                let _ = gs.unregister(to_tauri_shortcut(&prev).as_str());
            }
        }
        if let Ok(mut g) = self.replay_shortcut.lock() {
            if let Some(prev) = g.take() {
                let _ = gs.unregister(to_tauri_shortcut(&prev).as_str());
            }
        }
    }

    pub fn unregister_replay(&self, app: &AppHandle) {
        let gs = app.global_shortcut();
        if let Ok(mut g) = self.replay_shortcut.lock() {
            if let Some(prev) = g.take() {
                let _ = gs.unregister(to_tauri_shortcut(&prev).as_str());
            }
        }
        self.replay_notify.on_success();
    }

    /// Registers or unregisters the replay save shortcut to match `settings.replay_enabled`.
    pub fn sync_replay_enabled(&self, app: &AppHandle, settings: &Settings) {
        if settings.replay_enabled {
            if !self.is_replay_registered() {
                self.register_replay_startup(app, &settings.replay_hotkey, settings.language);
            }
        } else {
            self.unregister_replay(app);
        }
    }

    /// Reclaims unregistered hotkeys on window focus using `NotifyUntilFixed` so repeated focus
    /// never spams the user while still surfacing persistent failure once.
    pub fn reclaim_on_focus(&self, app: &AppHandle, settings: &Settings) {
        if !self.is_capture_registered() {
            match self.register_capture(app, &settings.capture_hotkey, settings.language) {
                Ok(()) => self.capture_notify.on_success(),
                Err(err) => {
                    if self.capture_notify.on_failure() {
                        emit_or_queue_notice(app, "error", &err, true);
                    }
                }
            }
        }
        if !self.is_clip_registered() {
            match self.register_clip(app, &settings.clip_hotkey, settings.language) {
                Ok(()) => self.clip_notify.on_success(),
                Err(err) => {
                    if self.clip_notify.on_failure() {
                        emit_or_queue_notice(app, "error", &err, true);
                    }
                }
            }
        }
        if settings.replay_enabled && !self.is_replay_registered() {
            match self.register_replay(app, &settings.replay_hotkey, settings.language) {
                Ok(()) => self.replay_notify.on_success(),
                Err(err) => {
                    if self.replay_notify.on_failure() {
                        emit_or_queue_notice(app, "error", &err, true);
                    }
                }
            }
        }
    }

    pub fn register_capture_startup(&self, app: &AppHandle, hotkey: &str, lang: Lang) {
        match self.register_capture(app, hotkey, lang) {
            Ok(()) => self.capture_notify.on_success(),
            Err(err) => {
                crate::system::diag_log::log_warn(&format!("[hotkey] {err}"));
                if self.capture_notify.on_failure() {
                    emit_or_queue_notice(app, "error", &err, true);
                }
            }
        }
    }

    pub fn register_clip_startup(&self, app: &AppHandle, hotkey: &str, lang: Lang) {
        match self.register_clip(app, hotkey, lang) {
            Ok(()) => self.clip_notify.on_success(),
            Err(err) => {
                crate::system::diag_log::log_warn(&format!("[hotkey] {err}"));
                if self.clip_notify.on_failure() {
                    emit_or_queue_notice(app, "error", &err, true);
                }
            }
        }
    }

    pub fn register_capture(
        &self,
        app: &AppHandle,
        normalized_hotkey: &str,
        lang: Lang,
    ) -> Result<(), String> {
        self.check_conflict(Action::Capture, normalized_hotkey, lang)?;
        let tauri_str = to_tauri_shortcut(normalized_hotkey);
        let gs = app.global_shortcut();

        let previous = self.capture_shortcut.lock().ok().and_then(|mut g| g.take());
        if let Some(ref prev) = previous {
            let prev_tauri = to_tauri_shortcut(prev);
            let _ = gs.unregister(prev_tauri.as_str());
        }

        let app_clone = app.clone();
        if let Err(err) = gs.on_shortcut(tauri_str.as_str(), move |_app, _shortcut, event| {
            if event.state == ShortcutState::Pressed {
                if let Some(state) = app_clone.try_state::<AppState>() {
                    let mode = state.recorder.still_capture();
                    if mode == crate::video::recorder::StillCapture::Blocked {
                        return;
                    }
                    state.capture.trigger_still_capture(
                        mode,
                        app_clone.clone(),
                        state.db.clone(),
                        state.settings.clone(),
                        state.bridge.clone(),
                    );
                }
            }
        }) {
            crate::system::diag_log::log_warn(&format!("[hotkey] capture register failed ({normalized_hotkey}): {err}"));
            return Err(capture_register_err(lang, normalized_hotkey));
        }

        if let Ok(mut g) = self.capture_shortcut.lock() {
            *g = Some(normalized_hotkey.to_string());
        }
        self.capture_notify.on_success();
        Ok(())
    }

    /// Changes the capture hotkey. On failure, attempts to restore the previous hotkey; if
    /// restoring the previous hotkey ALSO fails, emits an error notice for the lost previous key
    /// too (matching `app/src/main/system/hotkey-slot.ts:36-42`).
    pub fn change_capture(
        &self,
        app: &AppHandle,
        new_normalized: &str,
        lang: Lang,
    ) -> Result<(), String> {
        let current = self.capture_shortcut.lock().ok().and_then(|g| g.clone());
        if current.as_deref() == Some(new_normalized) {
            return Ok(());
        }
        self.check_conflict(Action::Capture, new_normalized, lang)?;

        match self.register_capture(app, new_normalized, lang) {
            Ok(()) => Ok(()),
            Err(err) => {
                if let Some(prev) = current {
                    if let Err(rollback_err) = self.register_capture(app, &prev, lang) {
                        emit_or_queue_notice(app, "error", &rollback_err, true);
                    }
                }
                Err(err)
            }
        }
    }

    pub fn register_clip(
        &self,
        app: &AppHandle,
        normalized_hotkey: &str,
        lang: Lang,
    ) -> Result<(), String> {
        self.check_conflict(Action::Clip, normalized_hotkey, lang)?;
        let tauri_str = to_tauri_shortcut(normalized_hotkey);
        let gs = app.global_shortcut();

        let previous = self.clip_shortcut.lock().ok().and_then(|mut g| g.take());
        if let Some(ref prev) = previous {
            let prev_tauri = to_tauri_shortcut(prev);
            let _ = gs.unregister(prev_tauri.as_str());
        }

        let app_clone = app.clone();
        if let Err(err) = gs.on_shortcut(tauri_str.as_str(), move |_app, _shortcut, event| {
            if event.state == ShortcutState::Pressed {
                if let Some(state) = app_clone.try_state::<AppState>() {
                    if state.capture.is_capturing() {
                        return;
                    }
                    state.recorder.toggle_recording(
                        app_clone.clone(),
                        state.db.clone(),
                        state.settings.clone(),
                        state.bridge.clone(),
                        state.ffmpeg_path.clone(),
                    );
                }
            }
        }) {
            crate::system::diag_log::log_warn(&format!("[hotkey] clip register failed ({normalized_hotkey}): {err}"));
            return Err(clip_register_err(lang, normalized_hotkey));
        }

        if let Ok(mut g) = self.clip_shortcut.lock() {
            *g = Some(normalized_hotkey.to_string());
        }
        self.clip_notify.on_success();
        Ok(())
    }

    pub fn change_clip(
        &self,
        app: &AppHandle,
        new_normalized: &str,
        lang: Lang,
    ) -> Result<(), String> {
        let current = self.clip_shortcut.lock().ok().and_then(|g| g.clone());
        if current.as_deref() == Some(new_normalized) {
            return Ok(());
        }
        self.check_conflict(Action::Clip, new_normalized, lang)?;

        match self.register_clip(app, new_normalized, lang) {
            Ok(()) => Ok(()),
            Err(err) => {
                if let Some(prev) = current {
                    if let Err(rollback_err) = self.register_clip(app, &prev, lang) {
                        emit_or_queue_notice(app, "error", &rollback_err, true);
                    }
                }
                Err(err)
            }
        }
    }

    pub fn register_replay_startup(&self, app: &AppHandle, hotkey: &str, lang: Lang) {
        match self.register_replay(app, hotkey, lang) {
            Ok(()) => self.replay_notify.on_success(),
            Err(err) => {
                crate::system::diag_log::log_warn(&format!("[hotkey] {err}"));
                if self.replay_notify.on_failure() {
                    emit_or_queue_notice(app, "error", &err, true);
                }
            }
        }
    }

    pub fn register_replay(
        &self,
        app: &AppHandle,
        normalized_hotkey: &str,
        lang: Lang,
    ) -> Result<(), String> {
        self.check_conflict(Action::Replay, normalized_hotkey, lang)?;
        let tauri_str = to_tauri_shortcut(normalized_hotkey);
        let gs = app.global_shortcut();

        let previous = self.replay_shortcut.lock().ok().and_then(|mut g| g.take());
        if let Some(ref prev) = previous {
            let prev_tauri = to_tauri_shortcut(prev);
            let _ = gs.unregister(prev_tauri.as_str());
        }

        let app_clone = app.clone();
        if let Err(err) = gs.on_shortcut(tauri_str.as_str(), move |_app, _shortcut, event| {
            if event.state == ShortcutState::Pressed {
                if let Some(state) = app_clone.try_state::<AppState>() {
                    if state.capture.is_capturing() || state.recorder.is_in_progress() {
                        return;
                    }
                    state.replay.trigger_save_replay(
                        app_clone.clone(),
                        state.db.clone(),
                        state.settings.clone(),
                        state.bridge.clone(),
                        state.ffmpeg_path.clone(),
                    );
                }
            }
        }) {
            crate::system::diag_log::log_warn(&format!(
                "[hotkey] replay register failed ({normalized_hotkey}): {err}"
            ));
            return Err(replay_register_err(lang, normalized_hotkey));
        }

        if let Ok(mut g) = self.replay_shortcut.lock() {
            *g = Some(normalized_hotkey.to_string());
        }
        self.replay_notify.on_success();
        Ok(())
    }

    pub fn change_replay(
        &self,
        app: &AppHandle,
        new_normalized: &str,
        lang: Lang,
        replay_enabled: bool,
    ) -> Result<(), String> {
        self.check_conflict(Action::Replay, new_normalized, lang)?;
        if !replay_enabled {
            return Ok(());
        }

        let current = self.replay_shortcut.lock().ok().and_then(|g| g.clone());
        if current.as_deref() == Some(new_normalized) {
            return Ok(());
        }

        match self.register_replay(app, new_normalized, lang) {
            Ok(()) => Ok(()),
            Err(err) => {
                if let Some(prev) = current {
                    if let Err(rollback_err) = self.register_replay(app, &prev, lang) {
                        emit_or_queue_notice(app, "error", &rollback_err, true);
                    }
                }
                Err(err)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabling_replay_reports_an_existing_capture_binding_without_changing_it() {
        let keys = HotkeyRegistry::default();
        keys.check_conflict(Action::Capture, "Alt+R", Lang::Ja).unwrap();
        *keys.capture_shortcut.lock().unwrap() = Some("Alt+R".into());
        assert_eq!(
            keys.check_conflict(Action::Replay, "Alt+R", Lang::Ja).unwrap_err(),
            "Alt+R は静止画の撮影に使用されています。別のキーを指定してください。"
        );
        assert!(keys.is_capture_registered());
        assert!(!keys.is_replay_registered());
        keys.check_conflict(Action::Replay, "Alt+A", Lang::Ja).unwrap();
    }

    #[test]
    fn changes_identify_the_other_action_even_with_reordered_modifiers() {
        let keys = HotkeyRegistry::default();
        *keys.clip_shortcut.lock().unwrap() = Some("Ctrl+Alt+D".into());
        *keys.replay_shortcut.lock().unwrap() = Some("Alt+R".into());
        assert!(keys.check_conflict(Action::Capture, "Alt+Ctrl+D", Lang::En)
            .unwrap_err().contains("recording"));
        assert!(keys.check_conflict(Action::Clip, "Alt+R", Lang::Ja)
            .unwrap_err().contains("リプレイの保存"));
        keys.check_conflict(Action::Clip, "Ctrl+Alt+D", Lang::En).unwrap();
        keys.check_conflict(Action::Replay, "Alt+R", Lang::Ja).unwrap();
    }
}
