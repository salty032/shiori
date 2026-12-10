use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use crate::system::paths::AppPaths;

pub fn bundled_ext_path() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("extension"));
            candidates.push(dir.join("resources").join("extension"));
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
    candidates.into_iter().find(|p| p.join("manifest.json").is_file())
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

fn copy_dir_recursive(src: &Path, dst: &Path, defer_manifest: bool) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') {
            continue;
        }
        if defer_manifest && name_str == "manifest.json" {
            continue;
        }
        let s = entry.path();
        let d = dst.join(&name);
        if entry.file_type()?.is_dir() {
            copy_dir_recursive(&s, &d, false)?;
        } else {
            std::fs::copy(&s, &d)?;
        }
    }
    Ok(())
}

fn prune_extras(src: &Path, dst: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dst)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy() == "manifest.json" {
            continue;
        }
        let s = src.join(&name);
        let d = entry.path();
        if !s.exists() {
            if d.is_dir() {
                let _ = std::fs::remove_dir_all(&d);
            } else {
                let _ = std::fs::remove_file(&d);
            }
            continue;
        }
        if d.is_dir() {
            prune_extras(&s, &d)?;
        }
    }
    Ok(())
}

/// Copies bundled extension files into `dst`, placing `manifest.json` last as commit marker.
pub fn copy_extension_update(src: &Path, dst: &Path) -> std::io::Result<()> {
    copy_dir_recursive(src, dst, true)?;
    prune_extras(src, dst)?;
    std::fs::copy(src.join("manifest.json"), dst.join("manifest.json"))?;
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct ExtensionUpdateOutcome {
    pub bundled_version: Option<String>,
    /// Populated only when upgrading an already-installed extension (`(from_version, to_version)`).
    pub upgraded_from_to: Option<(String, String)>,
}

/// Best-effort sync of the bundled browser extension on startup.
pub fn check_extension_update(paths: &AppPaths) -> ExtensionUpdateOutcome {
    let Some(bundled) = bundled_ext_path() else {
        return ExtensionUpdateOutcome::default();
    };
    let Some(bundled_ver) = read_version(&bundled) else {
        return ExtensionUpdateOutcome::default();
    };
    let installed = installed_extension_path(paths);
    let installed_ver = read_version(&installed);

    let needs_copy = match installed_ver.as_deref() {
        None => true,
        Some(iv) => compare_versions(&bundled_ver, iv) == Ordering::Greater,
    };
    let mut upgraded_from_to = None;
    if needs_copy {
        match copy_extension_update(&bundled, &installed) {
            Ok(()) => {
                if let Some(prev) = installed_ver {
                    upgraded_from_to = Some((prev, bundled_ver.clone()));
                }
            }
            Err(err) => {
                eprintln!("[ext-update] sync failed (non-fatal): {err}");
            }
        }
    }
    ExtensionUpdateOutcome {
        bundled_version: Some(bundled_ver),
        upgraded_from_to,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn compares_semver_versions() {
        assert_eq!(compare_versions("1.10.0", "1.9.3"), Ordering::Greater);
        assert_eq!(compare_versions("1.2.0", "1.2"), Ordering::Equal);
        assert_eq!(compare_versions("1.1.0", "1.2.0"), Ordering::Less);
    }

    #[test]
    fn copies_extension_and_prunes_obsolete_files() {
        let tmp = tempdir().unwrap();
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("manifest.json"), r#"{"version":"2.0.0"}"#).unwrap();
        std::fs::write(src.join("background.js"), "console.log('new')").unwrap();
        std::fs::write(dst.join("obsolete.js"), "old").unwrap();

        copy_extension_update(&src, &dst).unwrap();
        assert_eq!(read_version(&dst).as_deref(), Some("2.0.0"));
        assert!(dst.join("background.js").is_file());
        assert!(!dst.join("obsolete.js").exists());
    }
}
