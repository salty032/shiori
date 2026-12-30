//! NSIS runs its own temporary copy, never an executable taken from the old installation.
use super::{paths::normalized_path_key, updater::verify_file_sha256};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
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
    names.push("uninstall.exe".into());
    Ok(names)
}

fn preflight(
    old: &Path,
    dest: &Path,
    payload: &Path,
    known: &BTreeMap<String, String>,
) -> Result<()> {
    if !plain(old)? || !plain(dest)? || old.parent().is_none() || dest.parent().is_none() {
        return Err("invalid installation directory".into());
    }
    let same = normalized_path_key(old) == normalized_path_key(dest);
    for key in ["shiori.exe", "uninstall shiori.exe"] {
        let p = old.join(key);
        if !plain(&p)?
            || !known
                .get(key)
                .is_some_and(|sha| verify_file_sha256(&p, sha))
        {
            return Err(format!("unrecognized legacy file: {key}"));
        }
    }
    for name in payload_files(payload)? {
        let p = dest.join(&name);
        if plain(&p)?
            && !(same
                && known
                    .get(&name.to_ascii_lowercase())
                    .is_some_and(|sha| verify_file_sha256(&p, sha)))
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
    preflight(old, dest, payload, known)?;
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
    preflight(old, dest, payload, known)?;
    let apply = || -> Result<()> {
        for name in names.iter().filter(|n| *n != "uninstall.exe") {
            let path = dest.join(name);
            fs::create_dir_all(path.parent().unwrap()).map_err(err)?;
            if plain(&path)? {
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
        for path in placed.iter().rev() {
            if plain(path) == Ok(true)
                && path.strip_prefix(dest).is_ok_and(|rel| {
                    super::updater::file_sha256(&stage.join("new").join(rel))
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
    let known = legacy_files();
    let uninstaller = old.join("Uninstall Shiori.exe");
    if !plain(&uninstaller)? || !verify_file_sha256(&uninstaller, &known["uninstall shiori.exe"]) {
        return Err("legacy uninstaller changed".into());
    }
    let installed = dest.join("shiori.exe");
    if !plain(&installed)?
        || super::updater::file_sha256(&payload.join("shiori.exe"))
            .is_none_or(|sha| !verify_file_sha256(&installed, &sha))
    {
        return Err("installation incomplete".into());
    }
    for (name, sha) in known {
        if same && names.iter().any(|s| s.eq_ignore_ascii_case(&name)) {
            continue;
        }
        let path = old.join(name);
        if plain(&path)? && verify_file_sha256(&path, &sha) {
            fs::remove_file(path).map_err(err)?;
        }
    }
    #[cfg(windows)]
    if !same {
        super::startup::relocate_startup(&old.join("Shiori.exe"), &dest.join("shiori.exe"))?;
    }
    Ok(())
}

pub fn run() -> Result<()> {
    let a: Vec<_> = std::env::args_os().collect();
    let root = std::env::current_exe()
        .map_err(err)?
        .parent()
        .unwrap()
        .to_owned();
    if a.len() == 4 && a[1] == "uninstall" {
        return super::uninstall::run(a[2] == "1", a[3] == "1041");
    }
    if a.len() == 4 {
        let old = Path::new(&a[2]);
        let dest = Path::new(&a[3]);
        if a[1] == "prepare" {
            return install_legacy(old, dest, &root.join("payload"), &legacy_files());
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
        for name in ["shiori.exe", "resources/extension/icon16.png"] {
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
}
