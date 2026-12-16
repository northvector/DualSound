//! Auto update from the GitHub releases of northvector/DualSound.
//!
//! A background thread asks the GitHub API for the latest release. When its tag is newer
//! than this build and it carries a `.exe` asset, the asset is downloaded next to the
//! running program and swapped in: the running exe is renamed to `*.old` (Windows allows
//! renaming a running exe, not overwriting it) and the download takes its name. The new
//! version starts on the next launch, or right away when the user presses `U`.

use crate::shared::Shared;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const REPO: &str = "northvector/DualSound";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const FIRST_CHECK_AFTER: Duration = Duration::from_secs(3);
const MAX_DOWNLOAD: u64 = 100 * 1024 * 1024;

/// Set by the UI: start the updated exe once this instance has shut down.
pub static RESTART: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Downloading(String),
    /// The new version is in place and starts on the next launch.
    Ready(String),
    Failed(String),
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// Removes the previous exe left behind by an update.
pub fn cleanup_old() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(old_path(&exe));
    }
}

pub fn spawn(shared: Arc<Shared>) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("updater".into())
        .spawn(move || run(&shared))
        .expect("failed to spawn updater thread")
}

fn run(shared: &Shared) {
    let mut next_auto = Instant::now() + FIRST_CHECK_AFTER;
    while !shared.quitting() {
        let manual = shared.update_requested.swap(false, Ordering::AcqRel);
        let auto = shared.settings().auto_update && Instant::now() >= next_auto;
        let ready = matches!(*shared.update.lock(), UpdateState::Ready(_));
        if (manual || auto) && !ready {
            next_auto = Instant::now() + CHECK_EVERY;
            *shared.update.lock() = UpdateState::Checking;
            let state = match check_and_install(shared) {
                Ok(state) => state,
                Err(err) => {
                    shared.log(format!("Update check failed: {err:#}"));
                    UpdateState::Failed(short_error(&err))
                }
            };
            *shared.update.lock() = state;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(120)))
        .user_agent(concat!("dualsound/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

fn check_and_install(shared: &Shared) -> anyhow::Result<UpdateState> {
    let agent = agent();
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let release: Release = agent
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .call()?
        .body_mut()
        .read_json()?;
    if release.draft || release.prerelease || !is_newer(&release.tag_name, VERSION) {
        return Ok(UpdateState::UpToDate);
    }
    let latest = release.tag_name.trim_start_matches(['v', 'V']).to_string();
    let Some(asset) = release
        .assets
        .iter()
        .find(|a| a.name.to_ascii_lowercase().ends_with(".exe"))
    else {
        anyhow::bail!("release {} has no .exe", release.tag_name);
    };
    if asset.size > MAX_DOWNLOAD {
        anyhow::bail!("release download is too large");
    }

    shared.log(format!(
        "Downloading update {latest} from {}",
        asset.browser_download_url
    ));
    *shared.update.lock() = UpdateState::Downloading(latest.clone());
    let bytes = agent
        .get(&asset.browser_download_url)
        .call()?
        .body_mut()
        .with_config()
        .limit(MAX_DOWNLOAD)
        .read_to_vec()?;
    if bytes.len() < 64 * 1024 || &bytes[..2] != b"MZ" {
        anyhow::bail!("downloaded file is not a Windows program");
    }
    install(&bytes)?;
    shared.log(format!(
        "Update {latest} installed; it starts on the next launch"
    ));
    Ok(UpdateState::Ready(latest))
}

fn old_path(exe: &Path) -> PathBuf {
    let mut name = exe.file_name().unwrap_or_default().to_os_string();
    name.push(".old");
    exe.with_file_name(name)
}

fn install(bytes: &[u8]) -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let mut new_name = exe.file_name().unwrap_or_default().to_os_string();
    new_name.push(".new");
    let new = exe.with_file_name(new_name);
    let old = old_path(&exe);

    std::fs::write(&new, bytes)?;
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&exe, &old)?;
    if let Err(err) = std::fs::rename(&new, &exe) {
        // Put the running version back so the app still starts next time.
        let _ = std::fs::rename(&old, &exe);
        let _ = std::fs::remove_file(&new);
        return Err(err.into());
    }
    Ok(())
}

/// Starts the updated exe. It waits for this instance to exit (`--after-update`).
pub fn restart() -> anyhow::Result<()> {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    let exe = std::env::current_exe()?;
    let args: Vec<_> = std::env::args_os()
        .skip(1)
        .filter(|a| a != "--after-update")
        .collect();
    std::process::Command::new(exe)
        .args(args)
        .arg("--after-update")
        .creation_flags(DETACHED_PROCESS)
        .spawn()?;
    Ok(())
}

fn short_error(err: &anyhow::Error) -> String {
    let text = err.to_string();
    if text.contains("404") {
        "no release published yet".into()
    } else if text.len() > 60 {
        format!(
            "{}…",
            &text[..text.char_indices().nth(59).map_or(text.len(), |(i, _)| i)]
        )
    } else {
        text
    }
}

fn parse_version(text: &str) -> Vec<u64> {
    text.trim()
        .trim_start_matches(['v', 'V'])
        .split(['-', '+'])
        .next()
        .unwrap_or("")
        .split('.')
        .map(|p| p.parse().unwrap_or(0))
        .collect()
}

pub fn is_newer(candidate: &str, current: &str) -> bool {
    let mut a = parse_version(candidate);
    let mut b = parse_version(current);
    let len = a.len().max(b.len());
    a.resize(len, 0);
    b.resize(len, 0);
    a > b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(is_newer("v0.2.0", "0.1.0"));
        assert!(is_newer("0.1.1", "0.1.0"));
        assert!(is_newer("1.0", "0.9.9"));
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
        assert!(!is_newer("garbage", "0.1.0"));
    }

    #[test]
    fn old_path_appends_suffix() {
        assert_eq!(
            old_path(Path::new("C:\\a\\dualsound.exe")),
            PathBuf::from("C:\\a\\dualsound.exe.old")
        );
    }
}
