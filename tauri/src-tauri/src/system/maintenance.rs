//! NSIS runs its own temporary copy, never an executable taken from the old installation.
use super::{paths::normalized_path_key, updater::verify_file_sha256};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, String>;
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn legacy_files() -> BTreeMap<String, String> {
    let files: BTreeMap<String, String> =
        serde_json::from_str(include_str!("../../nsis/files-1.9.3.json"))
            .expect("packaged 1.9.3 file inventory");
    files
        .into_iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v))
        .collect()
}

// Consecutive differences, newest to oldest, starting at 1.9.3. The old uninstaller
// remains available through finalization even after Shiori.exe is replaced.
// Select exactly one inventory, never the union of all historical files.
// Version, digest of the complete lower-case path map, changes (null = removed).
type Deltas = Vec<(String, String, BTreeMap<String, Option<String>>)>;

fn inventory_for_digest(digest: &str) -> Result<BTreeMap<String, String>> {
    let mut files = legacy_files();
    if files["uninstall shiori.exe"] == digest {
        return Ok(files);
    }
    let deltas: Deltas =
        serde_json::from_str(include_str!("../../nsis/files-1.x.json")).map_err(err)?;
    for (_, _, delta) in deltas {
        for (name, value) in delta {
            if let Some(sha) = value {
                files.insert(name, sha);
            } else {
                files.remove(&name);
            }
        }
        if files["uninstall shiori.exe"] == digest {
            return Ok(files);
        }
    }
    Err("unsupported legacy version".into())
}

fn inventory(old: &Path) -> Result<BTreeMap<String, String>> {
    let path = old.join("Uninstall Shiori.exe");
    if !plain(&path)? {
        return Err("missing legacy uninstaller".into());
    }
    let digest = super::updater::file_sha256(&path).ok_or("cannot read legacy uninstaller")?;
    inventory_for_digest(&digest)
}

pub(super) fn plain(path: &Path) -> Result<bool> {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("invalid path".into());
    }
    for part in path.ancestors() {
        match fs::symlink_metadata(part) {
            Ok(meta) => {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if meta.file_attributes() & 0x400 != 0 {
                        return Err("reparse point".into());
                    }
                }
                if meta.is_symlink() {
                    return Err("symbolic link".into());
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(err(e)),
        }
    }
    path.try_exists().map_err(err)
}

fn payload_files(root: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for prefix in ["", "resources/extension/"] {
        for entry in fs::read_dir(root.join(prefix)).map_err(err)? {
            let entry = entry.map_err(err)?;
            let file = entry.file_type().map_err(err)?;
            if file.is_dir() && prefix.is_empty() && entry.file_name() == "resources" {
                continue;
            }
            if !file.is_file() {
                return Err("invalid payload".into());
            }
            names.push(format!("{prefix}{}", entry.file_name().to_string_lossy()));
        }
    }
    if !names.iter().any(|s| s.eq_ignore_ascii_case("shiori.exe")) {
        return Err("missing application".into());
    }
    if !names.iter().any(|s| s == "uninstall.exe") {
        return Err("missing new uninstaller".into());
    }
    Ok(names)
}

// A running image can be renamed on Windows. Probe write access without
// truncating it, plus delete sharing for every file that will be retired.
fn wait_for_access<T>(
    remaining: &mut Duration,
    executable: bool,
    mut probe: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    loop {
        match probe() {
            Err(e)
                if !remaining.is_zero()
                    && (matches!(e.raw_os_error(), Some(32 | 33))
                        || (executable && e.raw_os_error() == Some(5))) =>
            {
                let start = Instant::now();
                std::thread::sleep((*remaining).min(Duration::from_millis(200)));
                *remaining = remaining.saturating_sub(start.elapsed());
            }
            result => return result,
        }
    }
}

fn check_available(path: &Path, remaining: &mut Duration) -> Result<()> {
    let executable = path
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("shiori.exe"));
    wait_for_access(remaining, executable, || probe_access(path, executable))
        .map_err(|e| format!("in use: {}: {e}", path.display()))
}
fn probe_access(path: &Path, executable: bool) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let mut access = 0x0001_0000; // DELETE
        if executable {
            access |= 0x4000_0000; // GENERIC_WRITE
        }
        fs::OpenOptions::new()
            .access_mode(access)
            .share_mode(0)
            .open(path)?;
    }
    Ok(())
}

fn matches_payload(payload: &Path, name: &str, file: &Path) -> bool {
    super::updater::file_sha256(&payload.join(name)).is_some_and(|h| verify_file_sha256(file, &h))
}

const JOURNAL: &str = ".shiori-migration.json";

fn migration_record(
    old: &Path,
    dest: &Path,
    payload: &Path,
    known: &BTreeMap<String, String>,
) -> Result<Vec<u8>> {
    let mut files = BTreeMap::new();
    for name in payload_files(payload)? {
        let hash =
            super::updater::file_sha256(&payload.join(&name)).ok_or("cannot read payload")?;
        files.insert(name, hash);
    }
    serde_json::to_vec(&(
        normalized_path_key(old),
        normalized_path_key(dest),
        &known["uninstall shiori.exe"],
        files,
    ))
    .map_err(err)
}

// Never take paths or deletion instructions from a file in the destination.
fn recorded(dest: &Path, expected: &[u8]) -> Result<bool> {
    let p = dest.join(JOURNAL);
    if !plain(&p)? {
        return Ok(false);
    }
    let meta = fs::metadata(&p).map_err(err)?;
    if !meta.is_file()
        || meta.len() != expected.len() as u64
        || fs::read(p).map_err(err)? != expected
    {
        return Err("destination already in use: migration record".into());
    }
    Ok(true)
}

fn preflight(
    old: &Path,
    dest: &Path,
    payload: &Path,
    known: &BTreeMap<String, String>,
    journal: bool,
    remaining: &mut Duration,
) -> Result<()> {
    if !plain(old)? || !plain(dest)? || old.parent().is_none() || dest.parent().is_none() {
        return Err("invalid installation directory".into());
    }
    let same = normalized_path_key(old) == normalized_path_key(dest);
    let uninstaller = old.join("uninstall shiori.exe");
    if !plain(&uninstaller)? || !verify_file_sha256(&uninstaller, &known["uninstall shiori.exe"]) {
        return Err("unsupported legacy version".into());
    }
    let exe = old.join("shiori.exe");
    let new_exe = dest.join("shiori.exe");
    // Only resume the exact same installer. Neither the existence of an exe
    // nor its filename is enough to trust other files at the destination.
    let exe_matches = plain(&new_exe)? && matches_payload(payload, "shiori.exe", &new_exe);
    let resuming = journal || exe_matches;
    if plain(&exe)? {
        check_available(&exe, remaining)?;
        if !(same && exe_matches) && !verify_file_sha256(&exe, &known["shiori.exe"]) {
            return Err("unsupported legacy version".into());
        }
    } else if !resuming {
        return Err("missing legacy executable".into());
    }
    for (name, sha) in known {
        let p = old.join(name);
        if plain(&p)? && p.is_file() {
            let hash = super::updater::file_sha256(&p)
                .or_else(|| {
                    drop(wait_for_access(remaining, false, || fs::File::open(&p)).ok()?);
                    super::updater::file_sha256(&p)
                })
                .ok_or_else(|| format!("in use: {}", p.display()))?;
            if hash == *sha {
                check_available(&p, remaining)?;
            }
        }
    }
    for name in payload_files(payload)? {
        let p = dest.join(&name);
        if !plain(&p)? {
            continue;
        }
        if resuming && matches_payload(payload, &name, &p) {
            check_available(&p, remaining)?;
            continue;
        }
        if !same
            || !known
                .get(&name.to_ascii_lowercase())
                .is_some_and(|sha| verify_file_sha256(&p, sha))
        {
            return Err(format!("destination already in use: {name}"));
        }
    }
    Ok(())
}

// Stage on the destination volume. Rename never replaces an existing user file:
// hard_link creates a new directory entry or fails, including after preflight.
fn install_legacy(
    old: &Path,
    dest: &Path,
    payload: &Path,
    known: &BTreeMap<String, String>,
) -> Result<()> {
    install_with_wait(old, dest, payload, known, Duration::from_secs(10))
}

fn install_with_wait(
    old: &Path,
    dest: &Path,
    payload: &Path,
    known: &BTreeMap<String, String>,
    mut remaining: Duration,
) -> Result<()> {
    let record = migration_record(old, dest, payload, known)?;
    let resume = recorded(dest, &record)?;
    preflight(old, dest, payload, known, resume, &mut remaining)?;
    let names = payload_files(payload)?;
    let staging = tempfile::Builder::new()
        .prefix(".shiori-install-")
        .tempdir_in(dest)
        .map_err(err)?;
    let stage = staging.path();
    let mut placed = Vec::<PathBuf>::new();
    let mut saved = Vec::new();
    for name in names.iter().filter(|n| *n != "uninstall.exe") {
        let path = stage.join("new").join(name);
        fs::create_dir_all(path.parent().unwrap()).map_err(err)?;
        fs::copy(payload.join(name), path).map_err(err)?;
    }
    preflight(old, dest, payload, known, resume, &mut remaining)?;
    if !resume {
        use std::io::Write;
        let mut marker = tempfile::NamedTempFile::new_in(stage).map_err(err)?;
        marker.write_all(&record).map_err(err)?;
        marker.as_file().sync_all().map_err(err)?;
        marker.persist_noclobber(dest.join(JOURNAL)).map_err(err)?;
    } else if !recorded(dest, &record)? {
        return Err("missing migration record".into());
    }
    let apply = || -> Result<()> {
        for name in names.iter().filter(|n| *n != "uninstall.exe") {
            let path = dest.join(name);
            fs::create_dir_all(path.parent().unwrap()).map_err(err)?;
            if plain(&path)? {
                if matches_payload(payload, name, &path) {
                    continue;
                }
                let Some(hash) = known.get(&name.to_ascii_lowercase()) else {
                    return Err("collision".into());
                };
                if normalized_path_key(old) != normalized_path_key(dest) {
                    return Err("collision".into());
                }
                let copy = stage.join(format!("backup-{}", saved.len()));
                fs::rename(&path, &copy).map_err(err)?;
                saved.push((copy.clone(), path.clone()));
                if !verify_file_sha256(&copy, hash) {
                    return Err("changed file".into());
                }
            }
            fs::hard_link(stage.join("new").join(name), &path).map_err(err)?;
            placed.push(path);
        }
        Ok(())
    };
    let mut apply = apply;
    if let Err(e) = apply() {
        // Staging and destination are hard links to the same bytes. Check
        // against the independent installer payload before rolling back.
        for path in placed.iter().rev() {
            if plain(path) == Ok(true)
                && path.strip_prefix(dest).is_ok_and(|rel| {
                    super::updater::file_sha256(&payload.join(rel))
                        .is_some_and(|sha| verify_file_sha256(path, &sha))
                })
            {
                let _ = fs::remove_file(path);
            }
        }
        let mut failed = false;
        for (backup, path) in saved.iter().rev() {
            if fs::hard_link(backup, path).is_err() {
                failed = true
            }
        }
        if failed {
            let _ = staging.keep();
        }
        return Err(e);
    }
    Ok(())
}

fn cleanup_legacy(old: &Path, dest: &Path, payload: &Path) -> Result<()> {
    let same = normalized_path_key(old) == normalized_path_key(dest);
    let names = payload_files(payload)?;
    let known = inventory(old)?;
    let uninstaller = old.join("Uninstall Shiori.exe");
    if !plain(&uninstaller)? || !verify_file_sha256(&uninstaller, &known["uninstall shiori.exe"]) {
        return Err("legacy uninstaller changed".into());
    }
    for name in &names {
        let path = dest.join(name);
        if !plain(&path)? || !matches_payload(payload, name, &path) {
            return Err(format!("installation incomplete: {name}"));
        }
    }
    let record = migration_record(old, dest, payload, &known)?;
    retire_legacy(
        old,
        &known,
        |name| same && names.iter().any(|n| n.eq_ignore_ascii_case(name)),
        || {
            #[cfg(windows)]
            if !same {
                super::startup::relocate_startup(
                    &old.join("Shiori.exe"),
                    &dest.join("shiori.exe"),
                )?;
            }
            Ok(())
        },
    )?;
    if recorded(dest, &record) == Ok(true) {
        let _ = fs::remove_file(dest.join(JOURNAL));
    }
    Ok(())
}

// A late lock after preflight must not leave a half-deleted installation.
fn retire_legacy(
    old: &Path,
    known: &BTreeMap<String, String>,
    skip: impl Fn(&str) -> bool,
    finish: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let staging = tempfile::Builder::new()
        .prefix(".shiori-old-")
        .tempdir_in(old)
        .map_err(err)?;
    let mut saved = Vec::new();
    let mut files: Vec<_> = known.iter().filter(|(name, _)| !skip(name)).collect();
    files.sort_by_key(|(name, _)| name.as_str() == "uninstall shiori.exe");
    let result = (|| {
        for (name, sha) in files {
            let path = old.join(name);
            if !plain(&path)? || path.is_dir() {
                continue;
            }
            if super::updater::file_sha256(&path).ok_or("cannot read legacy file")? != *sha {
                continue;
            }
            let copy = staging.path().join(saved.len().to_string());
            fs::rename(&path, &copy).map_err(err)?;
            saved.push((copy.clone(), path));
            if !verify_file_sha256(&copy, sha) {
                return Err("changed file".into());
            }
        }
        finish()
    })();
    if result.is_err() {
        let mut failed = false;
        for (copy, path) in saved.iter().rev() {
            if fs::hard_link(copy, path).is_err() {
                failed = true
            }
        }
        if failed {
            let _ = staging.keep();
        }
    }
    result
}

pub fn run() -> Result<()> {
    let a: Vec<_> = std::env::args_os().collect();
    let root = std::env::current_exe()
        .map_err(err)?
        .parent()
        .unwrap()
        .to_owned();
    if a.len() == 4 {
        use super::uninstall::Phase;
        let receipt = root.join("profile-removal.sha256");
        let phase = match a[1].to_str() {
            Some("uninstall") => Some(Phase::Local),
            Some("uninstall-prepare") => Some(Phase::Prepare(&receipt)),
            Some("uninstall-apply") => Some(Phase::Apply(&receipt)),
            _ => None,
        };
        if let Some(phase) = phase {
            return super::uninstall::run(a[2] == "1", a[3] == "1041", phase);
        }
    }
    if a.len() == 4 {
        let old = Path::new(&a[2]);
        let dest = Path::new(&a[3]);
        if a[1] == "prepare" {
            return install_legacy(old, dest, &root.join("payload"), &inventory(old)?);
        }
        if a[1] == "finish" {
            return cleanup_legacy(old, dest, &root.join("payload"));
        }
    }
    Err("Unknown maintenance operation".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    #[test]
    fn inventories_are_unique_and_limited_to_relative_files() {
        let deltas: Deltas =
            serde_json::from_str(include_str!("../../nsis/files-1.x.json")).unwrap();
        assert_eq!(deltas.len(), 23);
        let mut seen = std::collections::HashSet::new();
        seen.insert(legacy_files()["uninstall shiori.exe"].clone());
        for (version, expected, delta) in &deltas {
            let digest = delta["uninstall shiori.exe"].as_ref().unwrap();
            assert!(seen.insert(digest.clone()));
            let files = inventory_for_digest(digest).unwrap();
            assert!(files.contains_key("shiori.exe"));
            let full = serde_json::to_vec(&files).unwrap();
            assert_eq!(
                &format!("{:x}", Sha256::digest(full)),
                expected,
                "{version}"
            );
            for (name, sha) in files {
                assert!(Path::new(&name)
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_))));
                assert_eq!(sha.len(), 64);
                assert!(sha.bytes().all(|b| b.is_ascii_hexdigit()));
            }
        }
        assert!(inventory_for_digest(&"0".repeat(64)).is_err());
    }

    #[test]
    fn migrate_only_matching_files_and_refuse_collisions() {
        let tmp = tempfile::tempdir().unwrap();
        let old = tmp.path().join("old");
        let payload = tmp.path().join("payload");
        for d in [&old, &payload] {
            fs::create_dir_all(d.join("resources/extension")).unwrap();
        }
        let mut known = BTreeMap::new();
        for name in [
            "shiori.exe",
            "uninstall shiori.exe",
            "resources/extension/icon16.png",
        ] {
            fs::write(old.join(name), b"old").unwrap();
            known.insert(name.into(), format!("{:x}", Sha256::digest(b"old")));
        }
        for name in [
            "shiori.exe",
            "uninstall.exe",
            "resources/extension/icon16.png",
        ] {
            fs::write(payload.join(name), b"new").unwrap();
        }
        let custom = old.join("resources/extension/icon16.png");
        fs::write(&custom, b"mine").unwrap();
        assert!(install_legacy(&old, &old, &payload, &known).is_err());
        assert_eq!(fs::read(old.join("shiori.exe")).unwrap(), b"old");
        assert_eq!(fs::read(&custom).unwrap(), b"mine");
        fs::write(&custom, b"old").unwrap();
        fs::write(old.join("work.psd"), b"mine").unwrap();
        install_legacy(&old, &old, &payload, &known).unwrap();
        assert_eq!(fs::read(old.join("shiori.exe")).unwrap(), b"new");
        assert_eq!(fs::read(old.join("work.psd")).unwrap(), b"mine");
        assert_eq!(legacy_files().len(), 86);
    }

    #[test]
    #[cfg(windows)]
    fn running_image_is_not_replaceable() {
        // Exercise the real Windows image mapping, not just an open data handle.
        let current = std::env::current_exe().unwrap();
        assert!(matches!(
            probe_access(&current, true).unwrap_err().raw_os_error(),
            Some(32 | 33 | 5)
        ));
    }

    #[test]
    #[cfg(windows)]
    fn locked_legacy_file_blocks_before_install_and_late_failure_is_retryable() {
        use std::os::windows::fs::OpenOptionsExt;
        for moved in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let old = tmp.path().join("old");
            let dest = if moved {
                tmp.path().join("dest")
            } else {
                old.clone()
            };
            let payload = tmp.path().join("payload");
            for d in [&old, &dest, &payload] {
                fs::create_dir_all(d.join("resources/extension")).unwrap();
            }
            let mut known = BTreeMap::new();
            for name in ["a.pak", "ffmpeg.dll", "shiori.exe", "uninstall shiori.exe"] {
                fs::write(old.join(name), b"old").unwrap();
                known.insert(name.into(), format!("{:x}", Sha256::digest(b"old")));
            }
            for name in ["shiori.exe", "uninstall.exe", "ffmpeg.exe"] {
                fs::write(payload.join(name), b"new").unwrap();
            }
            let lock = || {
                fs::OpenOptions::new()
                    .read(true)
                    .share_mode(1)
                    .open(old.join("ffmpeg.dll"))
                    .unwrap()
            };
            let held = lock();
            assert!(
                install_with_wait(&old, &dest, &payload, &known, Duration::from_millis(40))
                    .is_err()
            );
            assert!(!dest.join(JOURNAL).exists());
            assert_eq!(fs::read(old.join("shiori.exe")).unwrap(), b"old");
            assert!(!dest.join("ffmpeg.exe").exists());
            let release = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(350));
                drop(held);
            });
            install_legacy(&old, &dest, &payload, &known).unwrap();
            release.join().unwrap();
            // Recreate an interruption after ffmpeg.exe but before the main exe.
            fs::remove_file(dest.join("shiori.exe")).unwrap();
            if !moved {
                fs::write(old.join("shiori.exe"), b"old").unwrap();
            }
            let record = fs::read(dest.join(JOURNAL)).unwrap();
            fs::write(dest.join(JOURNAL), b"mine").unwrap();
            assert!(install_legacy(&old, &dest, &payload, &known).is_err());
            assert_eq!(fs::read(dest.join(JOURNAL)).unwrap(), b"mine");
            fs::remove_file(dest.join(JOURNAL)).unwrap();
            assert!(install_legacy(&old, &dest, &payload, &known).is_err());
            fs::write(dest.join(JOURNAL), record).unwrap();
            fs::write(payload.join("uninstall.exe"), b"other").unwrap();
            assert!(install_legacy(&old, &dest, &payload, &known).is_err());
            fs::write(payload.join("uninstall.exe"), b"new").unwrap();
            install_legacy(&old, &dest, &payload, &known).unwrap();
            fs::copy(payload.join("uninstall.exe"), dest.join("uninstall.exe")).unwrap();
            let retire = || retire_legacy(&old, &known, |n| !moved && n == "shiori.exe", || Ok(()));
            let held = lock();
            assert!(retire().is_err());
            assert_eq!(fs::read(old.join("a.pak")).unwrap(), b"old");
            assert!(old.join("uninstall shiori.exe").exists());
            drop(held);
            fs::write(dest.join("ffmpeg.exe"), b"changed").unwrap();
            assert!(install_legacy(&old, &dest, &payload, &known).is_err());
            assert_eq!(fs::read(dest.join("ffmpeg.exe")).unwrap(), b"changed");
            fs::write(dest.join("ffmpeg.exe"), b"new").unwrap();
            install_legacy(&old, &dest, &payload, &known).unwrap();
            retire().unwrap();
            assert_eq!(fs::read(dest.join("shiori.exe")).unwrap(), b"new");
            assert!(!old.join("uninstall shiori.exe").exists());
        }
    }
}
