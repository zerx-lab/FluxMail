//! In-app self-update: checks the signed manifest on CNB Releases, downloads
//! and verifies the archive, replaces the installed app and restarts it.
//!
//! The manifest URL and its Ed25519 key come from `nsh.json` `"updater"`.
//! A packaged app ships `nsh-updater.json` in its resources; that exact file
//! is what `nsh-updater` matches the installed app against, so it is read
//! back from disk rather than rebuilt here. A development run has none and
//! offers no update.

use std::path::{Path, PathBuf};

use nsh_core::prelude::fetch;
use nsh_updater::{Available, Config, Download, install::Installation};

/// A manifest is a few kilobytes; anything larger is not one.
const MANIFEST_LIMIT: usize = 1 << 20;

/// Why an update could not go on. The UI names the step and shows `detail`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Failure {
    /// No packaged app to replace (a development run, or a read-only install).
    Unavailable,
    Config(String),
    Network(String),
    Manifest(String),
    Download(String),
    Install(String),
    Storage(String),
}

impl Failure {
    pub(crate) fn detail(&self) -> Option<&str> {
        match self {
            Self::Unavailable => None,
            Self::Config(message)
            | Self::Network(message)
            | Self::Manifest(message)
            | Self::Download(message)
            | Self::Install(message)
            | Self::Storage(message) => Some(message.as_str()),
        }
    }
}

fn from_updater(error: nsh_updater::Error) -> Failure {
    match error {
        nsh_updater::Error::Config(message) => Failure::Config(message),
        nsh_updater::Error::Manifest(message) => Failure::Manifest(message),
        nsh_updater::Error::Download(message) => Failure::Download(message),
        nsh_updater::Error::Install(message) => Failure::Install(message),
        nsh_updater::Error::Io(error) => Failure::Storage(error.to_string()),
    }
}

/// The installed app as `nsh-updater` sees it.
struct App {
    config: Config,
    installation: Installation,
}

impl App {
    fn install(&self, archive: &Path) -> Result<(), Failure> {
        self.installation
            .install(archive)
            .map(drop)
            .map_err(from_updater)?;
        if let Err(error) = std::fs::remove_file(archive) {
            log::debug!("updates: could not remove {}: {error}", archive.display());
        }
        Ok(())
    }
}

/// Whether this run can install an update: a packaged app in a writable
/// location. A development run has no shipped update configuration.
pub(crate) fn supported() -> bool {
    installed().is_some()
}

/// Whether the user can replace the installed app (not a system package).
pub(crate) fn installable() -> bool {
    installed().is_some_and(|app| app.installation.can_install())
}

/// The running app when it is a packaged install of this app.
fn installed() -> Option<App> {
    let bytes = shipped_config()?;
    let config = Config::parse(&bytes).ok()?;
    let installation = Installation::current(&config.id, &bytes)?;
    Some(App {
        config,
        installation,
    })
}

/// The `nsh-updater.json` `nsh package` shipped in this app's resources.
fn shipped_config() -> Option<Vec<u8>> {
    let exe = std::env::current_exe().ok()?;
    let exe = strip_deleted(&exe);
    let root = if cfg!(target_os = "macos") {
        let root = exe.parent()?.parent()?.parent()?;
        (root.extension()? == "app").then_some(root)?
    } else {
        exe.parent()?
    };
    let resources = if cfg!(target_os = "macos") {
        root.join("Contents/Resources/nsh")
    } else {
        root.join("nsh")
    };
    std::fs::read(resources.join("assets").join(nsh_updater::CONFIG_ASSET)).ok()
}

/// Linux reports a replaced executable as `<path> (deleted)`.
fn strip_deleted(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_suffix(" (deleted)") {
        Some(clean) => PathBuf::from(clean),
        None => path.to_owned(),
    }
}

/// Reads the manifest and its signature over the app's network stack and
/// returns the newer version for this machine, if there is one.
pub(crate) async fn check() -> Result<Option<Available>, Failure> {
    let Some(app) = installed() else {
        return Err(Failure::Unavailable);
    };
    app.installation.remove_leftovers();
    let manifest = get(&app.config.manifest_url(), Some(MANIFEST_LIMIT)).await?;
    let signature = match app.config.signature_url() {
        Some(url) => Some(get(&url, Some(MANIFEST_LIMIT)).await?),
        None => None,
    };
    app.config
        .check(&manifest, signature.as_deref(), &nsh_updater::platform())
        .map_err(from_updater)
}

async fn get(url: &str, limit: Option<usize>) -> Result<Vec<u8>, Failure> {
    let response = fetch(url)
        .await
        .map_err(|error| Failure::Network(format!("{url}: {error}")))?;
    if !response.ok() {
        return Err(Failure::Network(format!(
            "{url}: HTTP {}",
            response.status()
        )));
    }
    if limit.is_some_and(|limit| response.body.len() > limit) {
        return Err(Failure::Manifest(format!("{url}: response is too large")));
    }
    Ok(response.body)
}

/// Downloads the archive over the app's network stack, checks it against the
/// manifest and leaves it in the updates directory for [`install`].
pub(crate) async fn download(available: &Available) -> Result<PathBuf, Failure> {
    let sha256 = available.sha256.as_deref().ok_or_else(|| {
        Failure::Download("the manifest offers a page, not an archive".to_owned())
    })?;
    let body = get(&available.url, None).await?;
    let mut download = Download::new(sha256, available.size);
    download.update(&body).map_err(from_updater)?;
    download.finish().map_err(from_updater)?;

    let dir = nsh_core::data_dir()
        .ok_or_else(|| Failure::Storage("no app data directory".to_owned()))?
        .join("updates");
    std::fs::create_dir_all(&dir).map_err(|error| Failure::Storage(error.to_string()))?;
    let file = format!("FluxMail-{}.archive", version_file_name(&available.version));
    let path = dir.join(&file);
    let part = dir.join(format!(".{file}.{}.part", std::process::id()));
    if let Err(error) = std::fs::write(&part, body) {
        remove_part(&part);
        return Err(Failure::Storage(error.to_string()));
    }
    if let Err(error) = std::fs::rename(&part, &path) {
        remove_part(&part);
        return Err(Failure::Storage(error.to_string()));
    }
    Ok(path)
}

fn remove_part(path: &Path) {
    if let Err(error) = std::fs::remove_file(path) {
        log::debug!("updates: could not remove {}: {error}", path.display());
    }
}

/// Replaces the installed app with the verified archive. The caller
/// restarts the app (`nsh_core::element::desktop::restart`) on success.
pub(crate) fn install(archive: &Path) -> Result<(), Failure> {
    let Some(app) = installed() else {
        return Err(Failure::Unavailable);
    };
    app.install(archive)
}

fn version_file_name(version: &str) -> String {
    version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+') {
                c
            } else {
                '_'
            }
        })
        .collect()
}
