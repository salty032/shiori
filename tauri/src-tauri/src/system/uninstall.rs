//! Inventory before confirmation. Never recursively delete an installation or a capture root.
use super::{
    maintenance::plain,
    paths::{is_supported_media_ext, normalized_path_key},
};
use rusqlite::{Connection, OpenFlags};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

type Result<T> = std::result::Result<T, String>;
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[derive(Default)]
struct Plan {
    files: BTreeMap<PathBuf, (u64, Option<SystemTime>)>,
    kept: usize,
    cache: BTreeMap<PathBuf, u64>,
}

fn capture(path: &Path) -> bool {
    let Some(stem) = path
        .file_stem()
        .and_then(|x| x.to_str())
        .and_then(|x| x.strip_prefix("cap_"))
    else {
        return false;
    };
    let Some((time, id)) = stem.split_once('_') else {
        return false;
    };
    time.parse::<u64>().is_ok() && uuid::Uuid::parse_str(id).is_ok() && is_supported_media_ext(path)
}

// Both Electron and Tauri name daily copies Shiori-YYYYMMDD-HHMMSS[-serial].db.
fn daily_backup(stem: &str) -> bool {
    let Some(date) = stem.strip_prefix("Shiori-") else {
        return false;
    };
    let Some(stamp) = date.get(..15) else {
        return false;
    };
    let serial = &date[15..];
    chrono::NaiveDateTime::parse_from_str(stamp, "%Y%m%d-%H%M%S").is_ok()
        && (serial.is_empty()
            || serial.strip_prefix('-').is_some_and(|n| {
                n.bytes().all(|b| b.is_ascii_digit()) && n.parse::<u32>().is_ok_and(|v| v >= 2)
            }))
}

// Only remove the particular files generated for each type of backup.
fn backup_files(name: &str) -> &'static [&'static str] {
    let uuid = |s: &str| uuid::Uuid::parse_str(s).is_ok();
    if name == "pre-v2" || name.strip_prefix("pre-v2-").is_some_and(uuid) {
        &["Shiori.db", "settings.json"]
    } else if crate::db::live_backup::is_live_dir(Path::new(
        name.strip_prefix("kept-").unwrap_or(name),
    )) {
        &["Shiori.db", "changes.db"]
    } else if name.strip_prefix("kept-").is_some_and(|stem| {
        stem.strip_prefix("Shiori-").is_some_and(uuid)
            || stem
                .get(..stem.len().saturating_sub(37))
                .is_some_and(|base| {
                    daily_backup(base) && stem[base.len()..].strip_prefix('-').is_some_and(uuid)
                })
    }) {
        &["Shiori.db"]
    } else {
        &[]
    }
}

impl Plan {
    fn add(&mut self, path: PathBuf) -> Result<()> {
        if plain(&path)? && path.is_file() {
            self.files
                .insert(path.clone(), (fs::metadata(path).map_err(err)?.len(), None));
        }
        Ok(())
    }
    fn library(&mut self, root: &Path) -> Result<()> {
        let settings = root.join("settings.json");
        let mut roots = vec![root.join("captures")];
        if plain(&settings)? {
            let bytes = fs::read(&settings).map_err(err)?;
            let settings = super::settings::normalize_settings_value(
                &serde_json::from_slice(&bytes).map_err(err)?,
            );
            roots.extend(
                settings
                    .capture_root
                    .into_iter()
                    .chain(settings.previous_capture_roots)
                    .map(PathBuf::from),
            );
        }
        let db = root.join("Shiori.db");
        if plain(&db)? {
            for suffix in ["-wal", "-shm", "-journal"] {
                plain(&root.join(format!("Shiori.db{suffix}")))?;
            }
            let conn =
                Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(err)?;
            let mut stmt = conn
                .prepare("SELECT filepath,thumb_path FROM images")
                .map_err(err)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        PathBuf::from(row.get::<_, String>(0)?),
                        row.get::<_, Option<String>>(1)?,
                    ))
                })
                .map_err(err)?;
            for row in rows {
                let (path, thumb) = row.map_err(err)?;
                if let Some(p) = thumb.map(PathBuf::from) {
                    if p.parent() == Some(root.join("thumbnails").as_path())
                        && p.file_stem()
                            .is_some_and(|s| s.to_string_lossy().ends_with("_t"))
                        && super::paths::is_image_ext(&p)
                    {
                        self.add(p)?;
                    }
                }
                let owned = roots.iter().filter(|r| r.is_absolute()).any(|r| {
                    normalized_path_key(&path).starts_with(&(normalized_path_key(r) + "\\"))
                });
                if !owned || !capture(&path) || plain(&path) != Ok(true) || !path.is_file() {
                    self.kept += 1;
                    continue;
                }
                // No content scan: compare the size and last write time again at removal.
                let Ok(meta) = fs::File::open(&path).and_then(|f| f.metadata()) else {
                    self.kept += 1;
                    continue;
                };
                self.files
                    .insert(path, (meta.len(), Some(meta.modified().map_err(err)?)));
            }
        }
        for name in [
            "Shiori.db",
            "Shiori.db-wal",
            "Shiori.db-shm",
            "settings.json",
            "models/wd-vit-tagger-v3/model.onnx",
            "models/wd-vit-tagger-v3/selected_tags.csv",
        ] {
            self.add(root.join(name))?;
        }
        let backups = root.join("backups");
        if plain(&backups)? {
            for entry in fs::read_dir(backups).map_err(err)? {
                let p = entry.map_err(err)?.path();
                let name = p.file_name().unwrap().to_string_lossy();
                if name.strip_suffix(".db").is_some_and(daily_backup) {
                    self.add(p)?;
                    continue;
                }
                let files = backup_files(&name);
                if !files.is_empty() && plain(&p)? && p.join("Shiori.db").is_file() {
                    for file in files {
                        self.add(p.join(file))?;
                    }
                }
            }
        }
        Ok(())
    }
    fn collect(root: &Path, local: &Path, full: bool) -> Result<Self> {
        let mut plan = Self::default();
        for name in ["logs/main.log", "logs/main.old.log"] {
            plan.add(root.join(name))?;
        }
        if full {
            plan.library(root)?;
        }
        // Chromium's dedicated cache and local storage files only, not the whole profile.
        for profile in [
            root.to_owned(),
            local.join("com.shiori.app/EBWebView/Default"),
        ] {
            for dir in [
                "Cache/Cache_Data",
                "Code Cache/js",
                "Code Cache/wasm",
                "GPUCache",
                "Local Storage/leveldb",
            ] {
                let storage = dir.starts_with("Local Storage");
                if storage && !full {
                    continue;
                }
                let d = profile.join(dir);
                // Cache can be locked by a lingering WebView. Local Storage
                // contains user state and must still report failures.
                if !plain(&d).or_else(|e| if storage { Err(e) } else { Ok(false) })? {
                    continue;
                }
                let entries = match fs::read_dir(d) {
                    Ok(entries) => entries,
                    Err(_) if !storage => continue,
                    Err(e) => return Err(err(e)),
                };
                for entry in entries {
                    let p = match entry {
                        Ok(e) => e.path(),
                        Err(_) if !storage => continue,
                        Err(e) => return Err(err(e)),
                    };
                    let name = p.file_name().unwrap().to_string_lossy();
                    let numeric = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
                    let managed = if storage {
                        matches!(&*name, "CURRENT" | "LOCK" | "LOG" | "LOG.old")
                            || name.strip_prefix("MANIFEST-").is_some_and(numeric)
                            || name.rsplit_once('.').is_some_and(|(s, ext)| {
                                numeric(s) && matches!(ext, "ldb" | "log" | "sst")
                            })
                    } else {
                        name == "index"
                            || name.strip_prefix("data_").is_some_and(numeric)
                            || name.split_once('_').is_some_and(|(s, n)| {
                                s.len() == 16
                                    && s.bytes().all(|b| b.is_ascii_hexdigit())
                                    && numeric(n)
                            })
                    };
                    if managed && storage {
                        plan.add(p)?;
                    } else if managed && plain(&p) == Ok(true) {
                        if let Ok(meta) = fs::metadata(&p) {
                            if meta.is_file() && !plan.files.contains_key(&p) {
                                plan.cache.insert(p, meta.len());
                            }
                        }
                    }
                }
            }
        }
        Ok(plan)
    }
    fn apply(self, db: &Path) -> Result<()> {
        for (path, len) in self.cache {
            if plain(&path) == Ok(true) && fs::metadata(&path).is_ok_and(|m| m.len() == len) {
                let _ = fs::remove_file(path);
            }
        }
        let mut files: Vec<_> = self.files.into_iter().collect();
        files.sort_by_key(|(p, (_, modified))| (modified.is_none(), p == db));
        for (p, (len, modified)) in files {
            if !plain(&p)? {
                continue;
            }
            let meta = fs::metadata(&p).map_err(err)?;
            if meta.len() != len || modified.is_some_and(|t| meta.modified().ok() != Some(t)) {
                return Err("file changed".into());
            }
            fs::remove_file(p).map_err(err)?;
        }
        Ok(())
    }
}

pub(super) enum Phase<'a> {
    Local,
    Prepare(&'a Path),
    Apply(&'a Path),
}

// Both phases run as the original user. Nothing in the temporary receipt
// can supply paths to delete. Rebuild the inventory after elevation.
fn remove_profile(
    plan: Plan,
    root: &Path,
    full: bool,
    phase: Phase<'_>,
    confirm: impl FnOnce(&Plan) -> bool,
) -> Result<()> {
    use sha2::{Digest, Sha256};
    use std::io::Write;
    let fingerprint = || {
        let bytes = serde_json::to_vec(&(root, full, plan.kept, &plan.files)).map_err(err)?;
        Ok::<_, String>(Sha256::digest(bytes))
    };
    if let Phase::Apply(path) = phase {
        let approved = fs::read(path).map_err(err)?;
        fs::remove_file(path).map_err(err)?;
        if approved != fingerprint()?[..] {
            return Err("profile changed during uninstall".into());
        }
    } else {
        if full && !confirm(&plan) {
            return Err("cancelled".into());
        }
        if let Phase::Prepare(path) = phase {
            return fs::File::create_new(path)
                .map_err(err)?
                .write_all(&fingerprint()?)
                .map_err(err);
        }
    }
    plan.apply(&root.join("Shiori.db"))
}

fn removal_message(plan: &Plan, ja: bool) -> String {
    let media = plan
        .files
        .values()
        .filter(|(_, modified)| modified.is_some())
        .count();
    let bytes: u64 = plan
        .files
        .values()
        .map(|v| v.0)
        .chain(plan.cache.values().copied())
        .sum();
    let size = bytes as f64 / 1048576.;
    let kept = plan.kept;
    if ja {
        format!("画像・動画 {media} 件と、メモ、設定、バックアップなどを完全に削除します（合計約 {size:.1} MiB）。\n旧版で撮影したものや、同じ場所に上書き保存したものも含みます。\n確認できない素材 {kept} 件は削除対象外です。\n\n元に戻せません。削除しますか？")
    } else {
        format!("Permanently delete {media} images and videos, plus notes, settings and backups (about {size:.1} MiB total)?\nThis includes captures from earlier versions and files overwritten in place.\nUnverified media excluded: {kept}.\n\nThis cannot be undone.")
    }
}

pub(super) fn run(full: bool, ja: bool, phase: Phase<'_>) -> Result<()> {
    let folder = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .ok_or("missing path")
    };
    let root = folder("APPDATA")?.join("Shiori");
    let plan = Plan::collect(&root, &folder("LOCALAPPDATA")?, full)?;
    remove_profile(plan, &root, full, phase, |plan| {
        let body = removal_message(plan, ja);
        super::busy::show_confirm_dialog_default_no("Shiori", &body)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[cfg(windows)]
    fn locked_cache_does_not_block_uninstall() {
        use std::os::windows::fs::OpenOptionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cache = root.join("GPUCache");
        fs::create_dir(&cache).unwrap();
        let locked = cache.join("data_0");
        let free = cache.join("data_1");
        fs::write(&locked, b"open").unwrap();
        fs::write(&free, b"free").unwrap();
        let _lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&locked)
            .unwrap();
        Plan::collect(root, root, false)
            .unwrap()
            .apply(&root.join("Shiori.db"))
            .unwrap();
        assert!(locked.exists());
        assert!(!free.exists());
    }

    #[test]
    fn shared_removal_waits_for_machine_success_and_checks_approved_inventory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let receipt = root.join("approval");
        let db = root.join("Shiori.db");
        let image = root.join("capture.png");
        fs::write(&db, b"notes").unwrap();
        fs::write(&image, b"image").unwrap();
        let plan = || {
            let mut p = Plan::default();
            p.add(db.clone()).unwrap();
            p.add(image.clone()).unwrap();
            p
        };
        let prepare = |yes| remove_profile(plan(), root, true, Phase::Prepare(&receipt), |_| yes);
        let apply = |p| remove_profile(p, root, true, Phase::Apply(&receipt), |_| panic!());
        assert_eq!(prepare(false).unwrap_err(), "cancelled");
        assert!(!receipt.exists());
        assert!(apply(plan()).is_err());
        prepare(true).unwrap();
        // Cancelling UAC ends the uninstaller without applying the plan.
        assert_eq!(fs::read(&db).unwrap(), b"notes");
        assert_eq!(fs::read(&image).unwrap(), b"image");
        let mut changed = plan();
        changed.files.remove(&image);
        assert!(apply(changed).is_err());
        assert!(apply(plan()).is_err());
        assert!(db.exists() && image.exists());
        prepare(true).unwrap();
        apply(plan()).unwrap();
        assert!(!db.exists() && !image.exists() && !receipt.exists());
    }

    #[test]
    fn full_removal_includes_edited_and_migrated_media_but_only_at_registered_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Shiori");
        let previous = tmp.path().join("old");
        let current = root.join("captures");
        for dir in [&previous, &current, &root.join("logs")] {
            fs::create_dir_all(dir).unwrap();
        }
        let log = root.join("logs/main.log");
        fs::write(&log, b"log").unwrap();
        fs::write(
            root.join("settings.json"),
            serde_json::json!({"previousCaptureRoots":[previous]}).to_string(),
        )
        .unwrap();
        let db = root.join("Shiori.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE images(filepath TEXT,thumb_path TEXT,managed_sha256 TEXT)",
        )
        .unwrap();
        let mut paths = vec![];
        for (i, dir) in [&previous, &current, &current, &current, tmp.path()]
            .into_iter()
            .enumerate()
        {
            let p = dir.join(super::super::paths::capture_file_name(1234, ".png"));
            fs::write(&p, b"copy").unwrap();
            let hash = if i == 3 {
                None
            } else {
                super::super::updater::file_sha256(&p)
            };
            conn.execute(
                "INSERT INTO images VALUES (?,NULL,?)",
                rusqlite::params![p.to_str().unwrap(), hash],
            )
            .unwrap();
            paths.push(p);
        }
        drop(conn);
        fs::write(&paths[2], b"mine").unwrap();
        let original = current.join("original.png");
        fs::write(&original, b"copy").unwrap();
        Plan::collect(&root, tmp.path(), false)
            .unwrap()
            .apply(&db)
            .unwrap();
        assert!(!log.exists() && db.exists() && paths.iter().all(|p| p.exists()));
        let plan = Plan::collect(&root, tmp.path(), true).unwrap();
        assert_eq!(plan.kept, 1);
        assert!(removal_message(&plan, true).contains("画像・動画 4 件"));
        assert!(removal_message(&plan, false).contains("4 images and videos"));
        plan.apply(&db).unwrap();
        assert!(!db.exists() && paths[..4].iter().all(|p| !p.exists()));
        assert!(original.exists() && paths[4].exists());
    }
    #[test]
    fn legacy_library_removes_only_managed_media_and_respects_cancellation() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let db = root.join("Shiori.db");
        let current = root.join("動画");
        let other = root.join("動画-copy");
        fs::create_dir(&current).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(
            root.join("settings.json"),
            serde_json::json!({"captureRoot": current}).to_string(),
        )
        .unwrap();
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE images(filepath TEXT, thumb_path TEXT)")
            .unwrap();
        let clip = current.join(super::super::paths::capture_file_name(1234, ".mp4"));
        let moved = current.join(super::super::paths::capture_file_name(1235, ".png"));
        let unrelated = current.join("original.png");
        let outside = other.join(super::super::paths::capture_file_name(1236, ".png"));
        for p in [&clip, &moved, &unrelated, &outside] {
            fs::write(p, b"test").unwrap();
            conn.execute("INSERT INTO images VALUES (?,NULL)", [p.to_str().unwrap()])
                .unwrap();
        }
        drop(conn);
        let copy = other.join(clip.file_name().unwrap());
        let destination = other.join(moved.file_name().unwrap());
        fs::copy(&clip, &copy).unwrap();
        fs::rename(&moved, &destination).unwrap();
        let unregistered = current.join(super::super::paths::capture_file_name(1237, ".png"));
        fs::copy(&clip, &unregistered).unwrap();
        let collect = || Plan::collect(root, root, true).unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let _lock = fs::File::options()
                .read(true)
                .share_mode(0)
                .open(&clip)
                .unwrap();
            let locked = collect();
            assert_eq!(locked.kept, 4);
            assert!(!locked.files.contains_key(&clip));
        }
        let plan = collect();
        assert_eq!(plan.kept, 3);
        assert!(removal_message(&plan, true).contains("画像・動画 1 件"));
        assert_eq!(
            remove_profile(plan, root, true, Phase::Local, |_| false).unwrap_err(),
            "cancelled"
        );
        assert!(clip.exists() && db.exists());
        let receipt = root.join("approval");
        remove_profile(collect(), root, true, Phase::Prepare(&receipt), |_| true).unwrap();
        fs::write(&clip, b"edit").unwrap();
        fs::File::options()
            .write(true)
            .open(&clip)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH)
            .unwrap();
        assert!(
            remove_profile(collect(), root, true, Phase::Apply(&receipt), |_| panic!()).is_err()
        );
        assert!(clip.exists() && db.exists());
        remove_profile(collect(), root, true, Phase::Local, |_| true).unwrap();
        assert!(!clip.exists() && !db.exists());
        for p in [&copy, &destination, &unrelated, &outside, &unregistered] {
            assert_eq!(fs::read(p).unwrap(), b"test");
        }
    }

    #[test]
    fn backup_cleanup_matches_only_generated_names_and_members() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let backups = root.join("backups");
        let id = uuid::Uuid::new_v4();
        let daily = "Shiori-20261231-235959-2";
        for (name, expected) in [
            ("latest-personal".to_string(), vec![]),
            ("kept-manual".to_string(), vec![]),
            ("pre-v2-mine".to_string(), vec![]),
            (format!("latest-{id}"), vec!["Shiori.db", "changes.db"]),
            (format!("kept-latest-{id}"), vec!["Shiori.db", "changes.db"]),
            (format!("kept-{daily}-{id}"), vec!["Shiori.db"]),
            (format!("kept-Shiori-{id}"), vec!["Shiori.db"]),
            (format!("pre-v2-{id}"), vec!["Shiori.db", "settings.json"]),
            ("pre-v2".into(), vec!["Shiori.db", "settings.json"]),
        ] {
            let dir = backups.join(name);
            fs::create_dir_all(&dir).unwrap();
            for file in ["Shiori.db", "settings.json", "changes.db"] {
                fs::write(dir.join(file), b"fixture").unwrap();
            }
            let plan = Plan::collect(root, root, true).unwrap();
            for file in ["Shiori.db", "settings.json", "changes.db"] {
                assert_eq!(
                    plan.files.contains_key(&dir.join(file)),
                    expected.contains(&file)
                );
            }
        }
        assert!(daily_backup(daily));
        assert!(daily_backup("Shiori-20261231-235959"));
        assert!(!daily_backup("Shiori-20261231-235959-mine"));
        assert!(!daily_backup("Shiori-20261332-250000"));
    }

    #[test]
    fn changed_after_confirmation_keeps_library() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("Shiori.db");
        let p = tmp.path().join("clip.mp4");
        fs::write(&db, b"library").unwrap();
        fs::write(&p, b"old").unwrap();
        let mut plan = Plan::default();
        plan.add(db.clone()).unwrap();
        plan.files
            .insert(p.clone(), (3, Some(SystemTime::UNIX_EPOCH)));
        fs::write(&p, b"new").unwrap();
        assert!(plan.apply(&db).is_err());
        assert!(db.exists() && p.exists());
    }
}
