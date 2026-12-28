use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use crate::system::paths::AppPaths;

pub fn bundled_ext_path() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            // Shipped here. An older dev build may have left a stale copy in the other one.
            candidates.push(dir.join("resources").join("extension"));
            candidates.push(dir.join("extension"));
            // Dev workspace: tauri/src-tauri/target/debug -> ../../../../extension
            if let Some(root) = dir
                .parent()
                .and_then(Path::parent)
                .and_then(Path::parent)
                .and_then(Path::parent)
            {
                candidates.push(root.join("extension"));
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("extension"));
        if let Some(parent) = cwd.parent() {
            candidates.push(parent.join("extension"));
        }
    }
    candidates
        .into_iter()
        .find(|p| p.join("manifest.json").is_file())
}

pub fn installed_extension_path(paths: &AppPaths) -> PathBuf {
    paths.data_dir.join("extension")
}

pub fn read_version(dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(dir.join("manifest.json")).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    val.get("version")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let parse = |s: &str| -> Vec<u64> {
        s.split('.')
            .map(|p| {
                p.chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse::<u64>()
                    .unwrap_or(0)
            })
            .collect()
    };
    let va = parse(a);
    let vb = parse(b);
    let max_len = va.len().max(vb.len());
    for i in 0..max_len {
        let x = *va.get(i).unwrap_or(&0);
        let y = *vb.get(i).unwrap_or(&0);
        match x.cmp(&y) {
            Ordering::Equal => continue,
            ord => return ord,
        }
    }
    Ordering::Equal
}

// The unpacked extension can share a directory with old captures. Never walk or
// prune the destination. Only replace files explicitly shipped in the flat bundle.
fn sync_bundle(src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::fs;
    use std::io::Write;
    fs::create_dir_all(dst)?;
    let mut files = Vec::new();
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == "manifest.json" || !entry.file_type()?.is_file() {
            continue;
        }
        if matches!(
            entry.path().extension().and_then(|e| e.to_str()),
            Some("js" | "json" | "png")
        ) {
            files.push(name);
        }
    }
    files.push("manifest.json".into());
    for name in files {
        let target = dst.join(&name);
        let bytes = fs::read(src.join(&name))?;
        if fs::metadata(&target).is_ok_and(|m| m.len() == bytes.len() as u64)
            && fs::read(&target).is_ok_and(|old| old == bytes)
        {
            continue;
        }
        let tmp = dst.join(format!(".update-{}", uuid::Uuid::new_v4()));
        let mut file = fs::File::create_new(&tmp)?;
        let written = file.write_all(&bytes);
        drop(file);
        if let Err(err) = written.and_then(|_| fs::rename(&tmp, &target)) {
            let _ = fs::remove_file(tmp);
            return Err(err);
        }
    }
    Ok(())
}

fn sync_extension_dir(bundled: &Path, installed: &Path) -> Option<String> {
    let bundled_ver = read_version(bundled)?;
    let installed_ver = read_version(installed);

    let needs_copy = match installed_ver.as_deref() {
        None => true,
        Some(iv) => compare_versions(&bundled_ver, iv) != Ordering::Less,
    };
    if needs_copy {
        if let Err(err) = sync_bundle(bundled, installed) {
            crate::system::diag_log::log_warn(&format!(
                "[ext-update] sync failed (non-fatal): {err}"
            ));
            // Do not report `bundled_ver` as installed when disk sync failed; otherwise the
            // bridge would loop `reload-extension` against an outdated directory.
            return read_version(installed);
        }
    }
    Some(bundled_ver)
}

/// Best-effort sync of the bundled browser extension on startup.
/// Does NOT notify on copy — the bridge asks the running extension to auto-reload first and
/// only notifies if it still reports an older version after 15s (matching Electron `extension-updater.ts`).
pub fn check_extension_update(paths: &AppPaths) -> Option<String> {
    let bundled = bundled_ext_path()?;
    let installed = installed_extension_path(paths);
    sync_extension_dir(&bundled, &installed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    // An automatic update puts 2.0 in v1.9.3's default folder. The v1.9.3 installer refuses to
    // run when it finds an image there, except under resources\\extension.
    #[test]
    fn v1_9_3_can_be_installed_over_the_bundled_files() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
        let resources = conf["bundle"]["resources"].as_object().unwrap();
        let mut icons = 0;
        for (src, dst) in resources {
            let src = src.to_ascii_lowercase();
            if ["png", "jpg", "jpeg", "gif", "webp", "mp4", "webm"].iter().any(|e| src.ends_with(e)) {
                assert_eq!(dst, "resources/extension/", "{src}");
                icons += 1;
            }
        }
        assert_eq!(icons, 1);
        for ext in ["js", "json"] {
            assert_eq!(resources[&format!("../../extension/*.{ext}")], "resources/extension/");
        }
    }

    #[test]
    fn compares_semver_versions() {
        assert_eq!(compare_versions("1.10.0", "1.9.3"), Ordering::Greater);
        assert_eq!(compare_versions("1.2.0", "1.2"), Ordering::Equal);
        assert_eq!(compare_versions("1.1.0", "1.2.0"), Ordering::Less);
    }

    #[test]
    fn upgrades_preserve_unknown_files_and_refresh_same_version() {
        let tmp = tempdir().unwrap();
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("manifest.json"), r#"{"version":"2.0.0"}"#).unwrap();
        std::fs::write(src.join("background.js"), "console.log('new')").unwrap();
        std::fs::write(dst.join("obsolete.js"), "old").unwrap();

        let media = dst.join("画像").join("2026-12");
        std::fs::create_dir_all(&media).unwrap();
        let original = media.join("cap_test.png");
        std::fs::write(&original, b"original").unwrap();
        std::fs::write(dst.join("manifest.json"), r#"{"version":"1.9.3"}"#).unwrap();
        sync_bundle(&src, &dst).unwrap();
        std::fs::write(src.join("background.js"), b"stable").unwrap();
        sync_bundle(&src, &dst).unwrap();
        assert_eq!(std::fs::read(dst.join("background.js")).unwrap(), b"stable");
        assert_eq!(std::fs::read(original).unwrap(), b"original");
        assert_eq!(read_version(&dst).as_deref(), Some("2.0.0"));
        assert!(dst.join("background.js").is_file());
        assert!(dst.join("obsolete.js").exists());
    }

    #[test]
    fn failed_sync_reports_on_disk_version_instead_of_unwritten_bundle_version() {
        let tmp = tempdir().unwrap();
        let src = tmp.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("manifest.json"), r#"{"version":"2.0.0"}"#).unwrap();

        // Point destination at an existing regular file so `create_dir_all` fails reliably.
        let blocked_dst = tmp.path().join("blocked");
        std::fs::write(&blocked_dst, b"not a directory").unwrap();
        assert_eq!(sync_extension_dir(&src, &blocked_dst), None);
    }
}
