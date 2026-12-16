use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
#[cfg(not(debug_assertions))]
use std::time::Duration;

#[cfg(any(test, not(debug_assertions)))]
use serde::Deserialize;
#[cfg(not(debug_assertions))]
use tauri::Emitter;
use tauri::AppHandle;
#[cfg(not(debug_assertions))]
use tokio::sync::watch;

use crate::browser::extension_updater::compare_versions;
#[cfg(not(debug_assertions))]
use crate::capture::tagger::download_file_verified;

#[cfg(not(debug_assertions))]
const GITHUB_LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/salty032/shiori/releases/latest";
const APP_NAME: &str = "Shiori";
#[cfg(not(debug_assertions))]
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
#[cfg(not(debug_assertions))]
const MAX_INSTALLER_BYTES: u64 = 500 * 1024 * 1024;
#[cfg(not(debug_assertions))]
const DOWNLOAD_STALL_TIMEOUT: Duration = Duration::from_secs(5 * 60);

const LEGACY_ROOT_FILES: &[&str] = &["installer.exe", "temp-installer.exe"];

#[derive(Debug, Clone)]
pub struct DownloadedUpdate {
    pub version: String,
    pub installer_path: PathBuf,
}

#[derive(Clone, Default)]
pub struct AutoUpdater {
    downloaded: Arc<Mutex<Option<DownloadedUpdate>>>,
}

impl AutoUpdater {
    pub fn downloaded_version(&self) -> Option<String> {
        self.downloaded
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|d| d.version.clone()))
    }

    pub fn downloaded_update(&self) -> Option<DownloadedUpdate> {
        self.downloaded.lock().ok().and_then(|g| g.clone())
    }

    /// Starts background update checking in release builds only (matches `updater.ts:88-119`).
    /// Immediately cleans stale pending installers from `%LOCALAPPDATA%\Shiori-updater`,
    /// checks GitHub Releases on launch, and re-checks every 24 hours.
    pub fn start(&self, app: AppHandle, current_version: String) {
        #[cfg(debug_assertions)]
        {
            let _ = (app, current_version);
            return;
        }

        #[cfg(not(debug_assertions))]
        {
            clean_pending_cache(&current_version);
            let updater = self.clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    if let Err(err) = updater.check_once(&app, &current_version).await {
                        eprintln!("[updater] checkForUpdates failed: {err}");
                    }
                    tokio::time::sleep(CHECK_INTERVAL).await;
                }
            });
        }
    }

    #[cfg(not(debug_assertions))]
    async fn check_once(&self, app: &AppHandle, current_version: &str) -> Result<(), String> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| format!("HTTP client error: {e}"))?;

        let resp = client
            .get(GITHUB_LATEST_RELEASE_URL)
            .header("User-Agent", format!("Shiori/{current_version}"))
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|e| format!("GitHub release request failed: {e}"))?;

        if !resp.status().is_success() {
            return Err(format!("GitHub API HTTP {}", resp.status().as_u16()));
        }

        let body = resp
            .text()
            .await
            .map_err(|e| format!("Failed to read GitHub release body: {e}"))?;
        let release: GithubRelease = serde_json::from_str(&body)
            .map_err(|e| format!("Invalid GitHub release JSON: {e}"))?;

        let Some(candidate) = select_release_update(&release, current_version) else {
            return Ok(());
        };

        if self.downloaded_version().as_deref() == Some(candidate.version.as_str()) {
            return Ok(());
        }

        let Some(pending_dir) = updater_pending_dir() else {
            return Err("LOCALAPPDATA unavailable".to_string());
        };
        std::fs::create_dir_all(&pending_dir)
            .map_err(|e| format!("Failed to create updater pending dir: {e}"))?;

        let dest = pending_dir.join(format!("{APP_NAME}-Setup-{}.exe", candidate.version));
        if !dest.is_file() {
            let (_tx, mut cancel_rx) = watch::channel(false);
            download_file_verified(
                &candidate.download_url,
                &dest,
                MAX_INSTALLER_BYTES,
                candidate.sha256.as_deref(),
                DOWNLOAD_STALL_TIMEOUT,
                &mut cancel_rx,
                |_| {},
            )
            .await?;
        }

        let version = candidate.version;
        if let Ok(mut slot) = self.downloaded.lock() {
            *slot = Some(DownloadedUpdate {
                version: version.clone(),
                installer_path: dest,
            });
        }
        let _ = app.emit("shiori://updater-downloaded", version);
        Ok(())
    }
}

#[cfg(any(test, not(debug_assertions)))]
#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[cfg(any(test, not(debug_assertions)))]
#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

#[cfg(any(test, not(debug_assertions)))]
#[derive(Debug, PartialEq, Eq)]
struct ReleaseCandidate {
    version: String,
    download_url: String,
    sha256: Option<String>,
}

fn is_numeric_version(v: &str) -> bool {
    !v.is_empty()
        && v.split('.')
            .all(|seg| !seg.is_empty() && seg.chars().all(|c| c.is_ascii_digit()))
}

#[cfg(any(test, not(debug_assertions)))]
fn select_release_update(release: &GithubRelease, current_version: &str) -> Option<ReleaseCandidate> {
    if release.draft || release.prerelease {
        return None;
    }
    let version = release.tag_name.trim().trim_start_matches('v');
    if !is_numeric_version(version) {
        return None;
    }
    if compare_versions(version, current_version) != Ordering::Greater {
        return None;
    }
    let asset = release.assets.iter().find(|a| {
        let lower = a.name.to_ascii_lowercase();
        lower.ends_with(".exe")
            && !lower.ends_with(".blockmap")
            && (lower.starts_with("shiori-setup-") || lower.contains("x64-setup"))
    })?;
    let sha256 = asset
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()));

    Some(ReleaseCandidate {
        version: version.to_string(),
        download_url: asset.browser_download_url.clone(),
        sha256,
    })
}

/// Parses `[temp-]<appName>-Setup-<version>.exe[.blockmap]` (exact port of `PENDING_FILE` in
/// `app/src/main/system/updater.ts`).
fn parse_pending_installer_version<'a>(name: &'a str, app_name: &str) -> Option<&'a str> {
    let stripped_temp = name
        .strip_prefix("temp-")
        .or_else(|| name.strip_prefix("TEMP-"))
        .unwrap_or(name);
    let lower = stripped_temp.to_ascii_lowercase();
    let base = if lower.ends_with(".exe.blockmap") {
        &stripped_temp[..stripped_temp.len() - ".exe.blockmap".len()]
    } else if lower.ends_with(".exe") {
        &stripped_temp[..stripped_temp.len() - ".exe".len()]
    } else {
        return None;
    };

    let prefix = format!("{}-setup-", app_name.to_ascii_lowercase());
    if base.to_ascii_lowercase().starts_with(&prefix) {
        return Some(&base[prefix.len()..]);
    }
    None
}

/// Direct port of `stalePendingFiles` in `app/src/main/system/updater.ts`.
pub fn stale_pending_files(
    names: &[String],
    app_name: &str,
    current_version: &str,
) -> Vec<String> {
    names
        .iter()
        .filter(|name| {
            let Some(ver) = parse_pending_installer_version(name, app_name) else {
                return false;
            };
            if !is_numeric_version(ver) {
                return false;
            }
            compare_versions(ver, current_version) != Ordering::Greater
        })
        .cloned()
        .collect()
}

/// Direct port of `staleRootFiles` in `app/src/main/system/updater.ts`.
pub fn stale_root_files(names: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|name| {
            let lower = name.to_ascii_lowercase();
            LEGACY_ROOT_FILES.iter().any(|&f| f == lower)
        })
        .cloned()
        .collect()
}

fn updater_root_dir() -> Option<PathBuf> {
    let local = std::env::var("LOCALAPPDATA").ok()?;
    if local.trim().is_empty() {
        return None;
    }
    Some(PathBuf::from(local).join(format!("{APP_NAME}-updater")))
}

#[cfg(not(debug_assertions))]
fn updater_pending_dir() -> Option<PathBuf> {
    Some(updater_root_dir()?.join("pending"))
}

pub fn clean_pending_cache(current_version: &str) {
    let Some(root) = updater_root_dir() else {
        return;
    };
    let list_names = |dir: &Path| -> Option<Vec<String>> {
        let rd = std::fs::read_dir(dir).ok()?;
        Some(
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect(),
        )
    };
    if let Some(root_names) = list_names(&root) {
        for name in stale_root_files(&root_names) {
            let _ = std::fs::remove_file(root.join(name));
        }
    }
    let pending = root.join("pending");
    if let Some(pending_names) = list_names(&pending) {
        for name in stale_pending_files(&pending_names, APP_NAME, current_version) {
            let _ = std::fs::remove_file(pending.join(name));
        }
    }
}

/// Launches the downloaded NSIS installer silently (`/S`) so it upgrades and restarts Shiori.
pub fn spawn_silent_installer(installer_path: &Path) -> Result<(), String> {
    if !installer_path.is_file() {
        return Err(format!(
            "Downloaded installer not found: {}",
            installer_path.display()
        ));
    }
    let mut cmd = std::process::Command::new(installer_path);
    cmd.arg("/S");
    cmd.spawn()
        .map_err(|e| format!("Failed to launch updater installer: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn stale_pending_files_matches_all_electron_updater_test_cases() {
        let stale = |items: &[&str]| stale_pending_files(&to_strings(items), "Shiori", "1.1.4");

        assert_eq!(stale(&["Shiori-Setup-1.1.4.exe"]), vec!["Shiori-Setup-1.1.4.exe"]);
        assert_eq!(stale(&["Shiori-Setup-1.1.2.exe"]), vec!["Shiori-Setup-1.1.2.exe"]);
        assert!(stale(&["Shiori-Setup-1.1.5.exe"]).is_empty());
        assert_eq!(
            stale(&["Shiori-Setup-1.1.3.exe.blockmap"]),
            vec!["Shiori-Setup-1.1.3.exe.blockmap"]
        );
        assert_eq!(
            stale(&["temp-Shiori-Setup-1.1.1.exe"]),
            vec!["temp-Shiori-Setup-1.1.1.exe"]
        );
        assert!(stale(&["temp-Shiori-Setup-2.0.0.exe"]).is_empty());
        assert!(stale(&["update-info.json", "installer.log"]).is_empty());
        assert!(stale(&["Other-Setup-1.0.0.exe"]).is_empty());
        assert!(stale(&["Shiori-Setup-1.1.3-beta.1.exe"]).is_empty());
        assert!(stale_pending_files(&to_strings(&["Shiori-Setup-1.2.exe"]), "Shiori", "1.1.4").is_empty());
    }

    #[test]
    fn stale_root_files_matches_all_electron_updater_test_cases() {
        assert_eq!(
            stale_root_files(&to_strings(&["installer.exe"])),
            vec!["installer.exe"]
        );
        assert_eq!(
            stale_root_files(&to_strings(&["temp-installer.exe"])),
            vec!["temp-installer.exe"]
        );
        assert!(stale_root_files(&to_strings(&["current.blockmap"])).is_empty());
        assert!(stale_root_files(&to_strings(&["pending"])).is_empty());
        assert!(stale_root_files(&to_strings(&["Shiori-Setup-1.1.3.exe"])).is_empty());
    }

    #[test]
    fn select_release_update_filters_prereleases_older_versions_and_picks_nsis_exe() {
        let rel = GithubRelease {
            tag_name: "v2.0.1".to_string(),
            draft: false,
            prerelease: false,
            assets: vec![
                GithubAsset {
                    name: "Shiori-Setup-2.0.1.exe.blockmap".to_string(),
                    browser_download_url: "https://example.com/bm".to_string(),
                    digest: None,
                },
                GithubAsset {
                    name: "Shiori-Setup-2.0.1.exe".to_string(),
                    browser_download_url: "https://example.com/setup.exe".to_string(),
                    digest: Some(format!("sha256:{}", "a".repeat(64))),
                },
            ],
        };
        let picked = select_release_update(&rel, "2.0.0").unwrap();
        assert_eq!(picked.version, "2.0.1");
        assert_eq!(picked.download_url, "https://example.com/setup.exe");
        assert_eq!(picked.sha256.as_deref(), Some("a".repeat(64).as_str()));

        // Same or older version -> None
        assert!(select_release_update(&rel, "2.0.1").is_none());
        assert!(select_release_update(&rel, "2.1.0").is_none());

        // Prerelease -> None
        let pre = GithubRelease {
            prerelease: true,
            ..rel
        };
        assert!(select_release_update(&pre, "2.0.0").is_none());
    }
}
