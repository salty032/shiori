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
    sha256: String,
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

    pub fn take_downloaded_update(&self) -> Option<DownloadedUpdate> {
        self.downloaded.lock().ok().and_then(|mut g| g.take())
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
                        crate::system::diag_log::log_warn(&format!(
                            "[updater] checkForUpdates failed: {err}"
                        ));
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
        let cached_ok = if dest.is_file() {
            let file = dest.clone();
            let digest = candidate.sha256.clone();
            let verified = tokio::task::spawn_blocking(move || verify_file_sha256(&file, &digest))
                .await.unwrap_or(false);
            if !verified {
                std::fs::remove_file(&dest).map_err(|e| e.to_string())?;
            }
            verified
        } else {
            false
        };
        if !cached_ok {
            let (_tx, mut cancel_rx) = watch::channel(false);
            download_file_verified(
                &candidate.download_url,
                &dest,
                MAX_INSTALLER_BYTES,
                Some(&candidate.sha256),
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
                sha256: candidate.sha256,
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
    sha256: String,
}

fn is_numeric_version(v: &str) -> bool {
    !v.is_empty()
        && v.split('.')
            .all(|seg| !seg.is_empty() && seg.chars().all(|c| c.is_ascii_digit()))
}

pub fn verify_file_sha256(path: &Path, expected_hex: &str) -> bool {
    file_sha256(path).is_some_and(|s|s.eq_ignore_ascii_case(expected_hex.trim()))
}

pub(crate) fn file_sha256(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    let mut file = std::fs::File::open(path).ok()?;
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash).ok()?;
    Some(format!("{:x}", hash.finalize()))
}

/// Semver-aware comparison where a stable release (`2.0.0`) is strictly newer than a prerelease
/// of the same core version (`2.0.0-alpha.0`).
#[cfg(any(test, not(debug_assertions)))]
fn is_newer_release(candidate: &str, current: &str) -> bool {
    let (cand_core, cand_pre) = match candidate.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (candidate, None),
    };
    let (cur_core, cur_pre) = match current.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (current, None),
    };
    match compare_versions(cand_core, cur_core) {
        Ordering::Greater => true,
        Ordering::Less => false,
        Ordering::Equal => cand_pre.is_none() && cur_pre.is_some(),
    }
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
    if !is_newer_release(version, current_version) {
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
        .filter(|h| h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()))?;

    Some(ReleaseCandidate {
        version: version.to_string(),
        download_url: asset.browser_download_url.clone(),
        sha256,
    })
}

/// Parses `[temp-]<appName>-Setup-<version>.exe[.blockmap]` (exact port of `PENDING_FILE` in
/// `app/src/main/system/updater.ts`) as well as Tauri's `<appName>_<version>_x64-setup.exe`.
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

    let base_lower = base.to_ascii_lowercase();
    let prefix = format!("{}-setup-", app_name.to_ascii_lowercase());
    if base_lower.starts_with(&prefix) {
        return Some(&base[prefix.len()..]);
    }
    let tauri_prefix = format!("{}_", app_name.to_ascii_lowercase());
    let tauri_suffix = "_x64-setup";
    if base_lower.starts_with(&tauri_prefix) && base_lower.ends_with(tauri_suffix) {
        let start = tauri_prefix.len();
        let end = base.len() - tauri_suffix.len();
        if start < end {
            return Some(&base[start..end]);
        }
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

/// Builds the NSIS silent update flags:
/// - `/S`: silent install
/// - `/UPDATE`: preserves shortcuts and `HKCU\...\Run\Shiori` auto-start key
/// - `/NS`: avoids recreating a deleted Desktop shortcut on every update
/// - `/R`: relaunches Shiori after install (omitted for `autoInstallOnAppQuit`)
pub fn silent_installer_args(relaunch: bool) -> &'static str {
    if relaunch {
        "/S /R /UPDATE /NS"
    } else {
        "/S /UPDATE /NS"
    }
}

/// Launches the downloaded NSIS installer silently via `ShellExecuteW` (handles both per-user and
/// UAC-elevated installers without `ERROR_ELEVATION_REQUIRED` 740).
pub fn spawn_silent_installer(update: &DownloadedUpdate, relaunch: bool) -> Result<(), String> {
    let installer_path = &update.installer_path;
    if !verify_file_sha256(installer_path, &update.sha256) {
        return Err("Update file missing or failed verification".into());
    }
    if !installer_path.is_file() {
        return Err(format!(
            "Downloaded installer not found: {}",
            installer_path.display()
        ));
    }
    let args = silent_installer_args(relaunch);

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows_core::PCWSTR;

        let exe_wide: Vec<u16> = installer_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let args_wide: Vec<u16> = args.encode_utf16().chain(std::iter::once(0)).collect();
        let res = unsafe {
            ShellExecuteW(
                None,
                PCWSTR::null(),
                PCWSTR(exe_wide.as_ptr()),
                PCWSTR(args_wide.as_ptr()),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        let code = res.0 as isize;
        if code <= 32 {
            return Err(format!("Failed to launch updater installer (ShellExecuteW code {code})"));
        }
        return Ok(());
    }

    #[cfg(not(windows))]
    {
        let mut cmd = std::process::Command::new(installer_path);
        for arg in args.split_whitespace() {
            cmd.arg(arg);
        }
        cmd.spawn()
            .map_err(|e| format!("Failed to launch updater installer: {e}"))?;
        Ok(())
    }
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
        assert_eq!(picked.sha256, "a".repeat(64));

        // Same or older version -> None
        assert!(select_release_update(&rel, "2.0.1").is_none());
        assert!(select_release_update(&rel, "2.1.0").is_none());

        // Stable 2.0.0 is strictly newer than prerelease 2.0.0-alpha.0
        let mut stable_200 = GithubRelease {
            tag_name: "v2.0.0".to_string(),
            draft: false,
            prerelease: false,
            assets: vec![GithubAsset {
                name: "Shiori_2.0.0_x64-setup.exe".to_string(),
                browser_download_url: "https://example.com/setup200.exe".to_string(),
                digest: None,
            }],
        };
        for digest in [None, Some("sha256:00".into()), Some(format!("sha256:{}", "x".repeat(64)))] {
            stable_200.assets[0].digest = digest;
            assert!(select_release_update(&stable_200, "1.9.3").is_none());
        }
        stable_200.assets[0].digest = Some(format!("sha256:{}", "a".repeat(64)));
        assert_eq!(
            select_release_update(&stable_200, "2.0.0-alpha.0")
                .unwrap()
                .version,
            "2.0.0"
        );
        assert!(select_release_update(&stable_200, "2.0.0").is_none());

        // Prerelease -> None
        let pre = GithubRelease {
            prerelease: true,
            ..rel
        };
        assert!(select_release_update(&pre, "2.0.0").is_none());
    }

    #[test]
    fn verify_file_sha256_detects_match_and_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("installer.exe");
        std::fs::write(&p, b"shiori-test-payload").unwrap();
        // sha256("shiori-test-payload")
        use sha2::{Digest, Sha256};
        let expected: String = Sha256::digest(b"shiori-test-payload")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert!(verify_file_sha256(&p, &expected));
        assert!(!verify_file_sha256(&p, &"0".repeat(64)));
        assert_eq!(silent_installer_args(true), "/S /R /UPDATE /NS");
        assert_eq!(silent_installer_args(false), "/S /UPDATE /NS");
    }
}
