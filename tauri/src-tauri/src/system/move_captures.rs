use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use tauri::{AppHandle, Emitter};

use crate::db::ShioriDb;
use crate::system::busy::{BusyTaskKind, BusyTasks};
use crate::system::paths::normalized_path_key;
use crate::system::settings::SettingsStore;
use crate::system::tasks::{is_child_path, relative_child_path, resolve_lexical, ExclusiveTask};
use crate::types::{ChooseCaptureRootResult, JsInt, Lang, ProgressEvent};
use crate::win32::dialog::pick_folder_dialog;

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct MoveTarget {
    pub id: i64,
    pub from: PathBuf,
    pub to: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveOutcome {
    Ok { moved: usize, missing: usize },
    Canceled,
    Conflict { failed_path: PathBuf },
    Failed { failed_path: Option<PathBuf> },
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

fn move_log(data_dir: &Path, root: &Path) -> PathBuf {
    let key = Sha256::digest(normalized_path_key(root).as_bytes());
    data_dir.join(format!("move-{key:x}.json"))
}

// The journal only authorizes reuse of verified copies. Paths for all actual
// operations always come from a fresh DB plan, never directly from disk JSON.
#[derive(serde::Serialize, serde::Deserialize)]
struct MoveLog {
    nonce: u128,
    targets: HashSet<MoveTarget>,
}

impl MoveLog {
    fn prepare(path: &Path, targets: &[MoveTarget]) -> io::Result<Self> {
        let mut log: Self = match std::fs::read(path) {
            Ok(data) => serde_json::from_slice(&data)?,
            Err(e) if e.kind() == ErrorKind::NotFound => Self {
                nonce: uuid::Uuid::new_v4().as_u128(),
                targets: HashSet::new(),
            },
            Err(e) => return Err(e),
        };
        let mut destinations = HashSet::new();
        for t in targets {
            if !destinations.insert(normalized_path_key(&t.to)) {
                return Err(io::Error::other("duplicate destination"));
            }
            if !t.to.try_exists()? {
                log.targets.insert(t.clone());
            }
        }
        let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
        serde_json::to_writer(&mut tmp, &log)?;
        tmp.as_file().sync_all()?;
        tmp.persist(path).map_err(|e| e.error)?;
        Ok(log)
    }
}

pub(super) fn same_contents(
    a: &Path,
    b: &Path,
    stop: &mut impl FnMut() -> bool,
) -> io::Result<bool> {
    let mut src = std::fs::File::open(a)?;
    let mut dst = std::fs::File::open(b)?;
    if src.metadata()?.len() != dst.metadata()?.len() {
        return Ok(false);
    }
    let (mut left, mut right) = (vec![0; 65536], vec![0; 65536]);
    loop {
        if stop() {
            return Err(ErrorKind::Interrupted.into());
        }
        let n = src.read(&mut left)?;
        if n == 0 {
            return Ok(dst.read(&mut right)? == 0);
        }
        dst.read_exact(&mut right[..n])?;
        if left[..n] != right[..n] {
            return Ok(false);
        }
    }
}

// Stage beside the destination so an interruption never publishes a partial file.
fn copy_file_exclusive(
    t: &MoveTarget,
    nonce: u128,
    stop: &mut impl FnMut() -> bool,
) -> io::Result<()> {
    let mut src = std::fs::File::open(&t.from)?;
    let partial =
        t.to.with_file_name(format!(".shiori-{nonce:x}-{}.part", t.id));
    if partial.try_exists()? {
        std::fs::remove_file(&partial)?;
    }
    let mut dst = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&partial)?;
    let staging = tempfile::TempPath::try_from_path(partial)?;
    let mut buf = vec![0; 512 * 1024];
    loop {
        if stop() {
            return Err(ErrorKind::Interrupted.into());
        }
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n])?;
    }
    dst.sync_all()?;
    if src.metadata()?.len() != dst.metadata()?.len() {
        return Err(io::Error::other("incomplete capture copy"));
    }
    drop(dst);
    staging.persist_noclobber(&t.to).map_err(|e| e.error)
}

pub fn move_capture_files(
    targets: &[MoveTarget],
    commit: impl FnOnce(&[MoveTarget]) -> Result<(), String>,
    on_progress: impl FnMut(usize, usize),
    is_canceled: impl FnMut() -> bool,
    should_unlink_source: impl Fn(&Path) -> bool,
) -> MoveOutcome {
    move_with_log(
        None,
        targets,
        commit,
        on_progress,
        is_canceled,
        should_unlink_source,
    )
}

fn move_with_log(
    journal: Option<&Path>,
    targets: &[MoveTarget],
    commit: impl FnOnce(&[MoveTarget]) -> Result<(), String>,
    mut on_progress: impl FnMut(usize, usize),
    mut is_canceled: impl FnMut() -> bool,
    should_unlink_source: impl Fn(&Path) -> bool,
) -> MoveOutcome {
    if journal.is_some() {
        on_progress(0, targets.len());
    }
    let log = match journal
        .map(|path| MoveLog::prepare(path, targets))
        .transpose()
    {
        Ok(log) => log,
        Err(err) => {
            crate::system::diag_log::log_error(&format!("[move] journal: {err}"));
            return MoveOutcome::Failed { failed_path: None };
        }
    };
    let nonce = log
        .as_ref()
        .map_or_else(|| uuid::Uuid::new_v4().as_u128(), |l| l.nonce);
    let mut copied = Vec::new();
    let mut created = Vec::new();
    let mut missing = 0;
    let result = (|| {
        for (i, t) in targets.iter().enumerate() {
            if is_canceled() {
                return Err(MoveOutcome::Canceled);
            }
            let failed = || MoveOutcome::Failed {
                failed_path: Some(t.from.clone()),
            };
            if !t.from.try_exists().map_err(|_| failed())? {
                missing += 1;
            } else {
                if let Some(parent) = t.to.parent() {
                    std::fs::create_dir_all(parent).map_err(|_| failed())?;
                }
                if t.to.try_exists().map_err(|_| failed())? {
                    if !log.as_ref().is_some_and(|l| l.targets.contains(t))
                        || t.to.is_symlink()
                        || std::fs::canonicalize(&t.from).map_err(|_| failed())?
                            == std::fs::canonicalize(&t.to).map_err(|_| failed())?
                        || !same_contents(&t.from, &t.to, &mut is_canceled).unwrap_or(false)
                    {
                        if is_canceled() {
                            return Err(MoveOutcome::Canceled);
                        }
                        return Err(MoveOutcome::Conflict {
                            failed_path: t.to.clone(),
                        });
                    }
                } else {
                    if let Err(err) = copy_file_exclusive(t, nonce, &mut is_canceled) {
                        if is_canceled() {
                            return Err(MoveOutcome::Canceled);
                        }
                        if err.kind() == ErrorKind::AlreadyExists {
                            return Err(MoveOutcome::Conflict {
                                failed_path: t.to.clone(),
                            });
                        }
                        crate::system::diag_log::log_error(&format!("[move] copy: {err}"));
                        return Err(failed());
                    }
                    created.push(&t.to);
                }
                copied.push(t.clone());
            }
            on_progress(i + 1, targets.len());
        }
        if is_canceled() {
            return Err(MoveOutcome::Canceled);
        }
        commit(&copied).map_err(|err| {
            crate::system::diag_log::log_error(&format!("[move] commit: {err}"));
            MoveOutcome::Failed { failed_path: None }
        })
    })();
    if let Err(outcome) = result {
        // Never roll back files that existed when this attempt began.
        let mut clean = copied.len() == created.len();
        for path in created {
            clean &= std::fs::remove_file(path).is_ok();
        }
        if clean
            && log.as_ref().is_some_and(|l| {
                l.targets
                    .iter()
                    .all(|t| matches!(t.to.try_exists(), Ok(false)))
            })
        {
            if let Some(path) = journal {
                let _ = std::fs::remove_file(path);
            }
        }
        return outcome;
    }
    for done in &copied {
        if should_unlink_source(&done.from) {
            let _ = std::fs::remove_file(&done.from);
        }
    }
    if let Some(path) = journal {
        let _ = std::fs::remove_file(path);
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
    if db.paths.is_dev_isolated && !db.paths.is_owned_path(chosen) {
        return Some("invalid");
    }
    if std::fs::create_dir_all(chosen).is_err() || tempfile::NamedTempFile::new_in(chosen).is_err()
    {
        return Some("unwritable");
    }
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
) -> Result<(bool, Vec<MoveTarget>, Vec<String>), String> {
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
        if pk != chosen_key
            && !previous_roots
                .iter()
                .any(|x| normalized_path_key(Path::new(x)) == pk)
        {
            previous_roots.push(prev.clone());
        }
    }

    let mut search_roots = vec![db.paths.captures_dir.clone()];
    for pr in &previous_roots {
        search_roots.push(PathBuf::from(pr));
    }
    let rows = db.list_image_paths()?;
    let targets = plan_capture_move(&rows, &search_roots, chosen);
    // A crash between persisting settings and committing SQLite leaves the
    // selected root active but the DB rows still at their original paths.
    let pending = move_log(&db.paths.data_dir, chosen).exists();
    Ok((unchanged && !pending, targets, previous_roots))
}

fn should_send_move_progress(current: usize, total: usize) -> bool {
    current == 1 || current == total || current % (total / 100).max(1) == 0
}

/// Direct port of `CH.storageChooseRoot` in `app/src/main/ipc/ipc-shell.ts`.
pub fn run_choose_capture_root(
    busy: &BusyTasks,
    db: &ShioriDb,
    settings_store: &SettingsStore,
    task: &ExclusiveTask,
    owner_hwnd: Option<isize>,
) -> ChooseCaptureRootResult {
    let Some(mut run) = task.try_pick(busy) else {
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

    if !run.start_work(busy, BusyTaskKind::CaptureMove) {
        return make_err_result("canceled");
    }
    let chosen = resolve_lexical(&picked);
    if let Some(problem) = check_root_writable(db, &chosen) {
        return make_err_result(problem);
    }

    let chosen_str = chosen.to_string_lossy().to_string();
    let Ok((unchanged, targets, previous_roots)) = plan_root_change(db, settings_store, &chosen)
    else {
        return make_err_result("move-failed");
    };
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
    if run.is_canceled() {
        return make_err_result("canceled");
    }
    if targets.is_empty() {
        if let Err(err) =
            settings_store.commit_capture_root(chosen_str.clone(), previous_roots, || Ok(()))
        {
            crate::system::diag_log::log_error(&format!("[move] {err}"));
            return make_err_result("move-failed");
        }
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
    let Ok((unchanged, targets, previous_roots)) = plan_root_change(db, settings_store, &chosen)
    else {
        return make_err_result("move-failed");
    };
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
    if run.is_canceled() {
        return make_err_result("canceled");
    }
    if targets.is_empty() {
        if let Err(err) =
            settings_store.commit_capture_root(chosen_str.clone(), previous_roots, || Ok(()))
        {
            crate::system::diag_log::log_error(&format!("[move] {err}"));
            return make_err_result("move-failed");
        }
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

    let journal = move_log(&db.paths.data_dir, &chosen);
    let outcome = move_with_log(
        Some(&journal),
        &targets,
        |moved| {
            let updates: Vec<(i64, String)> = moved
                .iter()
                .map(|m| (m.id, m.to.to_string_lossy().to_string()))
                .collect();
            settings_store.commit_capture_root(chosen_str.clone(), previous_roots, || {
                db.set_image_paths(&updates)
            })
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
        MoveOutcome::Ok { moved, missing } => ChooseCaptureRootResult {
            ok: true,
            path: Some(chosen_str),
            moved: Some(moved as i32),
            missing: Some(missing as i32),
            reason: None,
            count: None,
            bytes: None,
            conflict_path: None,
        },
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
    fn cancel_after_last_copy_keeps_source_and_skips_commit() {
        let tmp = tempdir().unwrap();
        let t = MoveTarget {
            id: 1,
            from: tmp.path().join("a"),
            to: tmp.path().join("b"),
        };
        std::fs::write(&t.from, b"original").unwrap();
        let stopped = std::cell::Cell::new(false);
        let result = move_capture_files(
            std::slice::from_ref(&t),
            |_| panic!(),
            |_, _| stopped.set(true),
            || stopped.get(),
            |_| true,
        );
        assert_eq!(result, MoveOutcome::Canceled);
        assert!(t.from.exists() && !t.to.exists());
    }

    #[test]
    fn retry_after_process_exit_before_commit() {
        let temp = tempdir().unwrap();
        let child = std::env::var_os("SHIORI_MOVE_TEST_CHILD");
        let root = child.as_deref().map(Path::new).unwrap_or(temp.path());
        let log = root.join("journal.json");
        let rows: Vec<_> = (1..=2)
            .map(|id| MoveTarget {
                id,
                from: root.join(format!("old-{id}")),
                to: root.join(format!("new-{id}")),
            })
            .collect();
        if child.is_some() {
            move_with_log(
                Some(&log),
                &rows,
                |_| panic!(),
                |current, _| {
                    if current == 1 {
                        std::process::exit(42);
                    }
                },
                || false,
                |_| true,
            );
            panic!("move did not start");
        }
        for t in &rows {
            std::fs::write(&t.from, t.id.to_string()).unwrap();
        }
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "system::move_captures::tests::retry_after_process_exit_before_commit",
            ])
            .env("SHIORI_MOVE_TEST_CHILD", root)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(42));
        assert!(rows[0].to.exists() && !rows[1].to.exists());
        assert!(rows.iter().all(|t| t.from.exists()));
        let result = move_with_log(
            Some(&log),
            &rows,
            |moved| {
                assert_eq!(moved, rows);
                Ok(())
            },
            |_, _| {},
            || false,
            |_| true,
        );
        assert_eq!(
            result,
            MoveOutcome::Ok {
                moved: 2,
                missing: 0
            }
        );
        for t in rows {
            assert_eq!(std::fs::read_to_string(t.to).unwrap(), t.id.to_string());
            assert!(!t.from.exists());
        }
    }

    #[test]
    fn interrupted_move_reuses_only_verified_copies() {
        let dir = tempdir().unwrap();
        let journal = dir.path().join("move.json");
        let t = MoveTarget {
            id: 1,
            from: dir.path().join("src"),
            to: dir.path().join("dst"),
        };
        let rows = std::slice::from_ref(&t);
        std::fs::write(&t.from, b"original").unwrap();
        let run = || {
            move_with_log(
                Some(&journal),
                rows,
                |_| Ok(()),
                |_, _| {},
                || false,
                |_| true,
            )
        };
        std::fs::write(&t.to, b"original").unwrap();
        assert!(matches!(run(), MoveOutcome::Conflict { .. }));
        std::fs::remove_file(&t.to).unwrap();
        let log = MoveLog::prepare(&journal, rows).unwrap();
        let partial = dir.path().join(format!(".shiori-{:x}-1.part", log.nonce));
        std::fs::write(&partial, b"ori").unwrap();
        copy_file_exclusive(&t, log.nonce, &mut || false).unwrap();
        assert!(!partial.exists());
        std::fs::write(&t.to, b"modified").unwrap();
        assert!(matches!(run(), MoveOutcome::Conflict { .. }));
        assert_eq!(std::fs::read(&t.to).unwrap(), b"modified");
        std::fs::write(&t.to, b"original").unwrap();
        assert_eq!(
            run(),
            MoveOutcome::Ok {
                moved: 1,
                missing: 0
            }
        );
        assert!(!journal.exists() && !t.from.exists());
        assert_eq!(std::fs::read(&t.to).unwrap(), b"original");
    }

    #[test]
    fn settings_failure_preserves_source_and_blocks_db_commit() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("settings.json");
        let store = SettingsStore::load(path.clone());
        let old = tmp.path().join("old");
        let new = tmp.path().join("new");
        std::fs::create_dir_all(&old).unwrap();
        let target = MoveTarget {
            id: 1,
            from: old.join("file.png"),
            to: new.join("file.png"),
        };
        std::fs::write(&target.from, b"original").unwrap();
        let root = new.to_string_lossy().to_string();
        let prev = vec![old.to_string_lossy().to_string()];
        let blocked = tmp.path().join("settings.json.tmp");
        std::fs::create_dir(&blocked).unwrap();
        let outcome = move_capture_files(
            std::slice::from_ref(&target),
            |_| {
                store.commit_capture_root(root.clone(), prev.clone(), || {
                    panic!("DB must not change")
                })
            },
            |_, _| {},
            || false,
            |_| true,
        );
        assert!(matches!(outcome, MoveOutcome::Failed { .. }));
        assert_eq!(std::fs::read(&target.from).unwrap(), b"original");
        assert!(!target.to.exists());
        assert!(store.get().capture_root.is_none());
        std::fs::remove_dir(blocked).unwrap();
        assert!(store
            .commit_capture_root(root.clone(), prev.clone(), || {
                let durable = SettingsStore::load(path.clone()).get();
                assert_eq!(durable.capture_root.as_ref(), Some(&root));
                assert_eq!(durable.previous_capture_roots, prev);
                Err("simulated DB failure".into())
            })
            .is_err());
        assert!(SettingsStore::load(path).get().capture_root.is_none());
    }

    #[test]
    fn plan_capture_move_matches_move_captures_test_ts() {
        let old = PathBuf::from(r"C:\old\captures");
        let older = PathBuf::from(r"C:\older\captures");
        let new = PathBuf::from(r"C:\new\captures");

        let rows = vec![
            (
                1,
                old.join("2026-08")
                    .join("cap_1.png")
                    .to_string_lossy()
                    .to_string(),
            ),
            (2, old.join("cap_flat.png").to_string_lossy().to_string()),
            (
                3,
                new.join("2026-08")
                    .join("already.png")
                    .to_string_lossy()
                    .to_string(),
            ),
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
            &[MoveTarget {
                id: 1,
                from: src.clone(),
                to: dst.clone(),
            }],
            |m| {
                committed = m.iter().map(|x| x.id).collect();
                Ok(())
            },
            |_, _| {},
            || false,
            |_| true,
        );
        assert_eq!(
            out,
            MoveOutcome::Ok {
                moved: 1,
                missing: 0
            }
        );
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
                MoveTarget {
                    id: 1,
                    from: from2.path().join("a.png"),
                    to: to2.path().join("a.png"),
                },
                MoveTarget {
                    id: 2,
                    from: from2.path().join("b.png"),
                    to: to2.path().join("b.png"),
                },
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
            &[MoveTarget {
                id: 1,
                from: from3.path().join("a.png"),
                to: to3.path().join("a.png"),
            }],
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
                MoveTarget {
                    id: 1,
                    from: from4.path().join("gone.png"),
                    to: to4.path().join("gone.png"),
                },
                MoveTarget {
                    id: 2,
                    from: from4.path().join("b.png"),
                    to: to4.path().join("b.png"),
                },
            ],
            |m| {
                committed4 = m.iter().map(|x| x.id).collect();
                Ok(())
            },
            |_, _| {},
            || false,
            |_| true,
        );
        assert_eq!(
            out4,
            MoveOutcome::Ok {
                moved: 1,
                missing: 1
            }
        );
        assert_eq!(committed4, vec![2]);
    }
}
