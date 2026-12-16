use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use tauri::{AppHandle, Emitter};

use crate::db::ShioriDb;
use crate::system::busy::{BusyTaskKind, BusyTasks};
use crate::system::paths::normalized_path_key;
use crate::system::settings::SettingsStore;
use crate::system::tasks::{
    is_child_path, relative_child_path, resolve_lexical, ExclusiveTask,
};
use crate::system::window::emit_or_queue_notice;
use crate::types::{ChooseCaptureRootResult, JsInt, Lang, ProgressEvent};
use crate::win32::dialog::pick_folder_dialog;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveTarget {
    pub id: i64,
    pub from: PathBuf,
    pub to: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveOutcome {
    Ok {
        moved: usize,
        missing: usize,
    },
    Canceled,
    Conflict {
        failed_path: PathBuf,
    },
    Failed {
        failed_path: Option<PathBuf>,
    },
}

/// Plans which DB media files should be moved from `roots` into `new_root`, preserving relative
/// subpaths (`YYYY-MM/cap_...` or legacy flat files). Direct port of `planCaptureMove` in
/// `app/src/main/system/move-captures.ts`.
pub fn plan_capture_move(
    rows: &[(i64, String)],
    roots: &[PathBuf],
    new_root: &Path,
) -> Vec<MoveTarget> {
    let dest = resolve_lexical(new_root);
    let dest_key = normalized_path_key(&dest);
    let bases: Vec<PathBuf> = roots
        .iter()
        .map(|r| resolve_lexical(r))
        .filter(|r| normalized_path_key(r) != dest_key)
        .collect();

    let mut targets = Vec::new();
    for (id, filepath) in rows {
        if filepath.is_empty() {
            continue;
        }
        let from = resolve_lexical(Path::new(filepath));
        if is_child_path(&dest, &from) {
            continue;
        }
        if let Some(rel) = bases.iter().find_map(|b| relative_child_path(b, &from)) {
            let to = resolve_lexical(&dest.join(rel));
            targets.push(MoveTarget { id: *id, from, to });
        }
    }
    targets
}

/// Atomically copies `from` to `to` failing with `AlreadyExists` if `to` already exists
/// (exact Rust equivalent of Node's `copyFile(from, to, COPYFILE_EXCL)`).
fn copy_file_exclusive(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut src = std::fs::File::open(from)?;
    let mut dst = OpenOptions::new().write(true).create_new(true).open(to)?;
    if let Err(err) = std::io::copy(&mut src, &mut dst) {
        drop(dst);
        let _ = std::fs::remove_file(to);
        return Err(err);
    }
    Ok(())
}

/// All-or-nothing 3-stage move matching `app/src/main/system/move-captures.ts` (`moveCaptureFiles`):
/// 1. Copy every existing file exclusively (`create_new`); on cancel, conflict, or error, delete
///    all newly copied destination files and leave DB/settings/sources untouched.
/// 2. Call `commit(&copied)` once in a single SQLite transaction; on error, roll back all copied
///    destination files.
/// 3. Best-effort unlink sources (`should_unlink_source` protects production media in dev builds!).
pub fn move_capture_files<Commit, OnProgress, IsCanceled, ShouldUnlink>(
    targets: &[MoveTarget],
    mut commit: Commit,
    mut on_progress: OnProgress,
    mut is_canceled: IsCanceled,
    should_unlink_source: ShouldUnlink,
) -> MoveOutcome
where
    Commit: FnMut(&[MoveTarget]) -> Result<(), String>,
    OnProgress: FnMut(usize, usize),
    IsCanceled: FnMut() -> bool,
    ShouldUnlink: Fn(&Path) -> bool,
{
    let mut copied: Vec<MoveTarget> = Vec::new();
    let mut missing = 0usize;
    let total = targets.len();

    // Stage 1: Copy all files exclusively
    for (i, target) in targets.iter().enumerate() {
        if is_canceled() {
            for done in &copied {
                let _ = std::fs::remove_file(&done.to);
            }
            return MoveOutcome::Canceled;
        }
        if !target.from.exists() {
            missing += 1;
            on_progress(i + 1, total);
            continue;
        }
        if let Some(parent) = target.to.parent() {
            if std::fs::create_dir_all(parent).is_err() {
                for done in &copied {
                    let _ = std::fs::remove_file(&done.to);
                }
                return MoveOutcome::Failed {
                    failed_path: Some(target.from.clone()),
                };
            }
        }
        match copy_file_exclusive(&target.from, &target.to) {
            Ok(()) => copied.push(target.clone()),
            Err(err) => {
                let conflict = err.kind() == ErrorKind::AlreadyExists;
                crate::system::diag_log::log_error(&format!(
                    "[move] copy failed, rolling back ({}): {err}",
                    target.from.display()
                ));
                for done in &copied {
                    let _ = std::fs::remove_file(&done.to);
                }
                return if conflict {
                    MoveOutcome::Conflict {
                        failed_path: target.to.clone(),
                    }
                } else {
                    MoveOutcome::Failed {
                        failed_path: Some(target.from.clone()),
                    }
                };
            }
        }
        on_progress(i + 1, total);
    }

    // Stage 2: Commit DB path updates in 1 transaction
    if let Err(err) = commit(&copied) {
        crate::system::diag_log::log_error(&format!("[move] DB commit failed, rolling back: {err}"));
        for done in &copied {
            let _ = std::fs::remove_file(&done.to);
        }
        return MoveOutcome::Failed { failed_path: None };
    }

    // Stage 3: Best-effort delete original files (respecting dev-isolation ownership!)
    for done in &copied {
        if should_unlink_source(&done.from) {
            let _ = std::fs::remove_file(&done.from);
        }
    }

    MoveOutcome::Ok {
        moved: copied.len(),
        missing,
    }
}

fn check_root_writable(db: &ShioriDb, chosen: &Path) -> Option<&'static str> {
    if db
        .paths
        .capture_root_problem(&chosen.to_string_lossy())
        .is_some()
    {
        return Some("invalid");
    }
    if std::fs::create_dir_all(chosen).is_err() {
        return Some("unwritable");
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let probe = chosen.join(format!(".shiori-write-test-{ts}"));
    if std::fs::write(&probe, b"").is_err() {
        return Some("unwritable");
    }
    let _ = std::fs::remove_file(&probe);
    None
}

fn make_err_result(reason: &str) -> ChooseCaptureRootResult {
    ChooseCaptureRootResult {
        ok: false,
        path: None,
        moved: None,
        missing: None,
        reason: Some(reason.to_string()),
        count: None,
        bytes: None,
        conflict_path: None,
    }
}

fn plan_root_change(
    db: &ShioriDb,
    settings_store: &SettingsStore,
    chosen: &Path,
) -> (bool, Vec<MoveTarget>, Vec<String>) {
    let current = settings_store.get();
    let chosen_key = normalized_path_key(chosen);
    let unchanged = current
        .capture_root
        .as_deref()
        .map(|r| normalized_path_key(Path::new(r)) == chosen_key)
        .unwrap_or(false);

    let mut previous_roots: Vec<String> = Vec::new();
    if let Some(ref cur) = current.capture_root {
        if normalized_path_key(Path::new(cur)) != chosen_key {
            previous_roots.push(cur.clone());
        }
    }
    for prev in &current.previous_capture_roots {
        let pk = normalized_path_key(Path::new(prev));
        if pk != chosen_key && !previous_roots.iter().any(|x| normalized_path_key(Path::new(x)) == pk)
        {
            previous_roots.push(prev.clone());
        }
    }

    let mut search_roots = vec![db.paths.captures_dir.clone()];
    for pr in &previous_roots {
        search_roots.push(PathBuf::from(pr));
    }
    let rows = db.list_image_paths().unwrap_or_default();
    let targets = plan_capture_move(&rows, &search_roots, chosen);
    (unchanged, targets, previous_roots)
}

fn should_send_move_progress(current: usize, total: usize) -> bool {
    current == 1 || current == total || current % (total / 100).max(1) == 0
}

fn apply_capture_root_with_notice(
    app: &AppHandle,
    settings_store: &SettingsStore,
    new_root: String,
    previous_roots: Vec<String>,
) {
    let lang = settings_store.get().language;
    if settings_store
        .set_capture_root(new_root, previous_roots)
        .unwrap_or(false)
    {
        let msg = match lang {
            Lang::Ja => "設定をファイルに保存できませんでした。この変更は Shiori を終了すると失われます。ウイルス対策ソフトやディスクの空き容量を確認してください。",
            Lang::En => "Shiori could not write your settings to disk. This change will be lost when you quit. Check your antivirus software and free disk space.",
        };
        emit_or_queue_notice(app, "error", msg, true);
    }
}

/// Direct port of `CH.storageChooseRoot` in `app/src/main/ipc/ipc-shell.ts`.
pub fn run_choose_capture_root(
    app: &AppHandle,
    db: &ShioriDb,
    settings_store: &SettingsStore,
    task: &ExclusiveTask,
    owner_hwnd: Option<isize>,
) -> ChooseCaptureRootResult {
    let Some(_run) = task.try_begin(None) else {
        return make_err_result("canceled");
    };

    let settings = settings_store.get();
    let title = match settings.language {
        Lang::Ja => "保存先フォルダを選択",
        Lang::En => "Choose capture save folder",
    };
    let default_dir = db.paths.active_capture_dir(&settings);
    let Some(picked) = pick_folder_dialog(title, Some(&default_dir), owner_hwnd) else {
        return make_err_result("canceled");
    };

    let chosen = resolve_lexical(&picked);
    if let Some(problem) = check_root_writable(db, &chosen) {
        return make_err_result(problem);
    }

    let chosen_str = chosen.to_string_lossy().to_string();
    let (unchanged, targets, previous_roots) = plan_root_change(db, settings_store, &chosen);
    if unchanged {
        return ChooseCaptureRootResult {
            ok: true,
            path: Some(chosen_str),
            moved: Some(0),
            missing: Some(0),
            reason: None,
            count: None,
            bytes: None,
            conflict_path: None,
        };
    }
    if targets.is_empty() {
        apply_capture_root_with_notice(app, settings_store, chosen_str.clone(), previous_roots);
        return ChooseCaptureRootResult {
            ok: true,
            path: Some(chosen_str),
            moved: Some(0),
            missing: Some(0),
            reason: None,
            count: None,
            bytes: None,
            conflict_path: None,
        };
    }

    let mut total_bytes: u64 = 0;
    for t in &targets {
        if let Ok(meta) = std::fs::metadata(&t.from) {
            total_bytes = total_bytes.saturating_add(meta.len());
        }
    }

    ChooseCaptureRootResult {
        ok: false,
        path: Some(chosen_str),
        moved: None,
        missing: None,
        reason: Some("needs-confirm".to_string()),
        count: Some(targets.len() as i32),
        bytes: Some(JsInt(total_bytes.min(i64::MAX as u64) as i64)),
        conflict_path: None,
    }
}

/// Direct port of `CH.storageMoveToRoot` in `app/src/main/ipc/ipc-shell.ts`.
pub fn run_move_capture_root(
    app: &AppHandle,
    db: &ShioriDb,
    settings_store: &SettingsStore,
    busy: &BusyTasks,
    task: &ExclusiveTask,
    raw_path: String,
) -> ChooseCaptureRootResult {
    let Some(run) = task.try_begin(Some((busy, BusyTaskKind::CaptureMove))) else {
        return make_err_result("canceled");
    };

    if raw_path.trim().is_empty() {
        return make_err_result("invalid");
    }
    let chosen = resolve_lexical(Path::new(&raw_path));
    if let Some(problem) = check_root_writable(db, &chosen) {
        return make_err_result(problem);
    }

    let chosen_str = chosen.to_string_lossy().to_string();
    let (unchanged, targets, previous_roots) = plan_root_change(db, settings_store, &chosen);
    if unchanged {
        return ChooseCaptureRootResult {
            ok: true,
            path: Some(chosen_str),
            moved: Some(0),
            missing: Some(0),
            reason: None,
            count: None,
            bytes: None,
            conflict_path: None,
        };
    }
    if targets.is_empty() {
        apply_capture_root_with_notice(app, settings_store, chosen_str.clone(), previous_roots);
        return ChooseCaptureRootResult {
            ok: true,
            path: Some(chosen_str),
            moved: Some(0),
            missing: Some(0),
            reason: None,
            count: None,
            bytes: None,
            conflict_path: None,
        };
    }

    run.clear_cancel();
    let outcome = move_capture_files(
        &targets,
        |moved| {
            let updates: Vec<(i64, String)> = moved
                .iter()
                .map(|m| (m.id, m.to.to_string_lossy().to_string()))
                .collect();
            db.set_image_paths(&updates)
        },
        |current, total| {
            if should_send_move_progress(current, total) {
                let _ = app.emit(
                    "shiori://capture-move-progress",
                    ProgressEvent {
                        current: current as i32,
                        total: total as i32,
                    },
                );
            }
        },
        || run.is_canceled(),
        |src| !db.paths.is_dev_isolated || db.paths.is_owned_path(src),
    );

    let _ = app.emit(
        "shiori://capture-move-progress",
        ProgressEvent {
            current: 0,
            total: 0,
        },
    );

    match outcome {
        MoveOutcome::Ok { moved, missing } => {
            apply_capture_root_with_notice(app, settings_store, chosen_str.clone(), previous_roots);
            ChooseCaptureRootResult {
                ok: true,
                path: Some(chosen_str),
                moved: Some(moved as i32),
                missing: Some(missing as i32),
                reason: None,
                count: None,
                bytes: None,
                conflict_path: None,
            }
        }
        MoveOutcome::Canceled => make_err_result("move-canceled"),
        MoveOutcome::Conflict { failed_path } => ChooseCaptureRootResult {
            ok: false,
            path: None,
            moved: None,
            missing: None,
            reason: Some("move-conflict".to_string()),
            count: None,
            bytes: None,
            conflict_path: Some(failed_path.to_string_lossy().to_string()),
        },
        MoveOutcome::Failed { .. } => make_err_result("move-failed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn plan_capture_move_matches_move_captures_test_ts() {
        let old = PathBuf::from(r"C:\old\captures");
        let older = PathBuf::from(r"C:\older\captures");
        let new = PathBuf::from(r"C:\new\captures");

        let rows = vec![
            (1, old.join("2026-08").join("cap_1.png").to_string_lossy().to_string()),
            (2, old.join("cap_flat.png").to_string_lossy().to_string()),
            (3, new.join("2026-08").join("already.png").to_string_lossy().to_string()),
            (4, r"C:\elsewhere\outside.png".to_string()),
            (5, older.join("cap_old.png").to_string_lossy().to_string()),
        ];

        let plan = plan_capture_move(&rows, &[old.clone(), older.clone(), new.clone()], &new);
        let ids: Vec<i64> = plan.iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![1, 2, 5]);
        assert_eq!(plan[0].to, new.join("2026-08").join("cap_1.png"));
        assert_eq!(plan[1].to, new.join("cap_flat.png"));
        assert_eq!(plan[2].to, new.join("cap_old.png"));
    }

    #[test]
    fn move_capture_files_all_or_nothing_and_conflict_rollback_match_electron() {
        // 1. Success: copy -> commit -> unlink source
        let from = tempdir().unwrap();
        let to = tempdir().unwrap();
        std::fs::create_dir_all(from.path().join("2026-08")).unwrap();
        let src = from.path().join("2026-08").join("cap_1.png");
        let dst = to.path().join("2026-08").join("cap_1.png");
        std::fs::write(&src, b"x").unwrap();

        let mut committed = Vec::new();
        let out = move_capture_files(
            &[MoveTarget { id: 1, from: src.clone(), to: dst.clone() }],
            |m| {
                committed = m.iter().map(|x| x.id).collect();
                Ok(())
            },
            |_, _| {},
            || false,
            |_| true,
        );
        assert_eq!(out, MoveOutcome::Ok { moved: 1, missing: 0 });
        assert_eq!(committed, vec![1]);
        assert_eq!(std::fs::read(&dst).unwrap(), b"x");
        assert!(!src.exists());

        // 2. Conflict: preserves existing destination file AND rolls back earlier copies
        let from2 = tempdir().unwrap();
        let to2 = tempdir().unwrap();
        std::fs::write(from2.path().join("a.png"), b"new").unwrap();
        std::fs::write(from2.path().join("b.png"), b"b").unwrap();
        std::fs::write(to2.path().join("b.png"), b"mine").unwrap();

        let mut commit_called = false;
        let out2 = move_capture_files(
            &[
                MoveTarget { id: 1, from: from2.path().join("a.png"), to: to2.path().join("a.png") },
                MoveTarget { id: 2, from: from2.path().join("b.png"), to: to2.path().join("b.png") },
            ],
            |_| {
                commit_called = true;
                Ok(())
            },
            |_, _| {},
            || false,
            |_| true,
        );
        assert_eq!(
            out2,
            MoveOutcome::Conflict {
                failed_path: to2.path().join("b.png")
            }
        );
        assert!(!commit_called);
        assert_eq!(std::fs::read(to2.path().join("b.png")).unwrap(), b"mine");
        assert!(!to2.path().join("a.png").exists());
        assert!(from2.path().join("a.png").exists());

        // 3. DB commit error rolls back copied destination files
        let from3 = tempdir().unwrap();
        let to3 = tempdir().unwrap();
        std::fs::write(from3.path().join("a.png"), b"a").unwrap();
        let out3 = move_capture_files(
            &[MoveTarget { id: 1, from: from3.path().join("a.png"), to: to3.path().join("a.png") }],
            |_| Err("UNIQUE constraint failed".to_string()),
            |_, _| {},
            || false,
            |_| true,
        );
        assert_eq!(out3, MoveOutcome::Failed { failed_path: None });
        assert!(!to3.path().join("a.png").exists());
        assert!(from3.path().join("a.png").exists());

        // 4. Missing source is skipped without aborting remaining files
        let from4 = tempdir().unwrap();
        let to4 = tempdir().unwrap();
        std::fs::write(from4.path().join("b.png"), b"b").unwrap();
        let mut committed4 = Vec::new();
        let out4 = move_capture_files(
            &[
                MoveTarget { id: 1, from: from4.path().join("gone.png"), to: to4.path().join("gone.png") },
                MoveTarget { id: 2, from: from4.path().join("b.png"), to: to4.path().join("b.png") },
            ],
            |m| {
                committed4 = m.iter().map(|x| x.id).collect();
                Ok(())
            },
            |_, _| {},
            || false,
            |_| true,
        );
        assert_eq!(out4, MoveOutcome::Ok { moved: 1, missing: 1 });
        assert_eq!(committed4, vec![2]);
    }
}
