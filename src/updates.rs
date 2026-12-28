//! Where a packaged app's updates come from: the signed manifest on CNB
//! Releases, whose archive is downloaded, verified and unpacked beside the
//! app until [`Updates`](crate::store::Updates) swaps it in.
//!
//! The manifest URL and its Ed25519 key come from `nsh.json` `"updater"`.
//! A packaged app ships `nsh-updater.json` in its resources; that exact file
//! is what `nsh-updater` matches the installed app against, so it is read
//! back from disk rather than rebuilt here. A development run has none and
//! offers no update.

use std::{
    fs::File,
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
};

use nsh_core::{
    platform::HttpRequest,
    prelude::{blocking, fetch},
    restart::remember_program,
};
use nsh_updater::{Config, Download, install::Installation};

use crate::{
    backend::BoxFuture,
    store::{Release, Support, Swap, UpdateFailure, UpdateSource},
};

/// A manifest is a few kilobytes; anything larger is not one.
const MANIFEST_LIMIT: usize = 1 << 20;

/// How much of an archive one request asks for. NSH hands over whole
/// bodies, so the progress of a download is told between requests.
const CHUNK: u64 = 2 << 20;

/// The running app as `nsh package` made it.
pub(crate) struct Packaged;

impl UpdateSource for Packaged {
    fn support(&self) -> BoxFuture<Support> {
        Box::pin(async {
            off_thread(|| {
                Ok(match installed() {
                    None => Support::None,
                    Some((_, installation)) if installation.can_install() => Support::Full,
                    Some(_) => Support::ReadOnly,
                })
            })
            .await
            .unwrap_or(Support::None)
        })
    }

    fn check(&self) -> BoxFuture<Result<Option<Release>, UpdateFailure>> {
        Box::pin(async {
            let config = off_thread(|| {
                let (config, installation) = installed().ok_or(UpdateFailure::Unavailable)?;
                installation.remove_leftovers();
                Ok(config)
            })
            .await?;
            let manifest = small(&config.manifest_url()).await?;
            let signature = match config.signature_url() {
                Some(url) => Some(small(&url).await?),
                None => None,
            };
            let found = config
                .check(&manifest, signature.as_deref(), &nsh_updater::platform())
                .map_err(from_updater)?;
            Ok(found.map(|available| Release {
                version: available.version,
                notes: available.notes,
                url: available.url,
                sha256: available.sha256,
                size: available.size,
            }))
        })
    }

    fn download(
        &self,
        release: Release,
        progress: Box<dyn Fn(u64)>,
    ) -> BoxFuture<Result<PathBuf, UpdateFailure>> {
        Box::pin(async move {
            let sha256 = release.sha256.ok_or_else(|| {
                UpdateFailure::Download("the manifest offers a page, not an archive".to_owned())
            })?;
            let dir = nsh_core::data_dir()
                .ok_or_else(|| UpdateFailure::Storage("no app data directory".to_owned()))?
                .join("updates");
            let path = dir.join(archive_name(&release.version));
            let size = release.size;
            let (kept, expected) = (path.clone(), sha256.clone());
            if off_thread(move || Ok(is_verified(&kept, &expected, size))).await? {
                return Ok(path);
            }
            let mut part = off_thread(move || Part::create(&dir, path, &sha256, size)).await?;
            loop {
                let (bytes, whole) = archive_bytes(&release.url, part.received, size).await?;
                part = off_thread(move || part.write(&bytes)).await?;
                progress(part.received);
                if whole || size.is_some_and(|size| part.received >= size) {
                    return off_thread(move || part.keep()).await;
                }
            }
        })
    }

    fn stage(&self, archive: PathBuf) -> BoxFuture<Result<Swap, UpdateFailure>> {
        Box::pin(async move {
            let unpack = archive.clone();
            let staged = off_thread(move || {
                let (_, installation) = installed().ok_or(UpdateFailure::Unavailable)?;
                installation.stage(&unpack).map_err(from_updater)
            })
            .await?;
            let swap: Swap = Box::new(move || {
                // Afterwards the running program is the one moved aside.
                remember_program();
                staged.finish().map_err(from_updater)?;
                remove(&archive);
                Ok(())
            });
            Ok(swap)
        })
    }
}

async fn off_thread<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, UpdateFailure> + Send + 'static,
) -> Result<T, UpdateFailure> {
    blocking(work)
        .await
        .unwrap_or_else(|error| Err(UpdateFailure::Storage(error.to_string())))
}

fn from_updater(error: nsh_updater::Error) -> UpdateFailure {
    match error {
        nsh_updater::Error::Config(message) => UpdateFailure::Config(message),
        nsh_updater::Error::Manifest(message) => UpdateFailure::Manifest(message),
        nsh_updater::Error::Download(message) => UpdateFailure::Download(message),
        nsh_updater::Error::Install(message) => UpdateFailure::Install(message),
        nsh_updater::Error::Io(error) => storage(error),
    }
}

fn storage(error: std::io::Error) -> UpdateFailure {
    UpdateFailure::Storage(error.to_string())
}

/// The running app when it is a packaged install of this app.
fn installed() -> Option<(Config, Installation)> {
    let bytes = shipped_config()?;
    let config = Config::parse(&bytes).ok()?;
    let installation = Installation::current(&config.id, &bytes)?;
    Some((config, installation))
}

/// The `nsh-updater.json` `nsh package` shipped in this app's resources.
fn shipped_config() -> Option<Vec<u8>> {
    let exe = std::env::current_exe().ok()?;
    let exe = strip_deleted(&exe);
    let resources = if cfg!(target_os = "macos") {
        let root = exe.parent()?.parent()?.parent()?;
        (root.extension()? == "app").then(|| root.join("Contents/Resources/nsh"))?
    } else {
        exe.parent()?.join("nsh")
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

fn refused(url: &str, status: u16) -> UpdateFailure {
    UpdateFailure::Network(format!("{url}: HTTP {status}"))
}

fn unreachable_host(url: &str, error: &str) -> UpdateFailure {
    UpdateFailure::Network(format!("{url}: {error}"))
}

/// The manifest or its signature.
async fn small(url: &str) -> Result<Vec<u8>, UpdateFailure> {
    let response = fetch(url)
        .await
        .map_err(|error| unreachable_host(url, &error))?;
    if !response.ok() {
        return Err(refused(url, response.status()));
    }
    if response.body.len() > MANIFEST_LIMIT {
        return Err(UpdateFailure::Manifest(format!(
            "{url}: response is too large"
        )));
    }
    Ok(response.body)
}

/// The archive's next bytes after the first `from`, and whether they are all
/// of it: a server that knows no ranges answers with the whole archive.
async fn archive_bytes(
    url: &str,
    from: u64,
    size: Option<u64>,
) -> Result<(Vec<u8>, bool), UpdateFailure> {
    let request = HttpRequest::from(url);
    let request = match size {
        Some(size) => request.header("Range", range(from, size)),
        None => request,
    };
    let response = fetch(request)
        .await
        .map_err(|error| unreachable_host(url, &error))?;
    match response.status() {
        206 if !response.body.is_empty() => Ok((response.body, false)),
        200 if from == 0 => Ok((response.body, true)),
        status => Err(refused(url, status)),
    }
}

/// The `Range` of the chunk after the first `from` of `size` bytes.
fn range(from: u64, size: u64) -> String {
    let end = from.saturating_add(CHUNK).min(size);
    format!("bytes={from}-{}", end.saturating_sub(1))
}

/// An archive being written; what is not kept is removed.
struct Part {
    file: File,
    at: PathBuf,
    path: PathBuf,
    check: Option<Download>,
    received: u64,
}

impl Part {
    /// Starts the archive that will be `path` in `dir`, where archives of
    /// other versions make room for it.
    fn create(
        dir: &Path,
        path: PathBuf,
        sha256: &str,
        size: Option<u64>,
    ) -> Result<Self, UpdateFailure> {
        std::fs::create_dir_all(dir).map_err(storage)?;
        for entry in std::fs::read_dir(dir).map_err(storage)?.flatten() {
            remove(&entry.path());
        }
        let at = path.with_extension("part");
        Ok(Self {
            file: File::create(&at).map_err(storage)?,
            at,
            path,
            check: Some(Download::new(sha256, size)),
            received: 0,
        })
    }

    fn write(mut self, bytes: &[u8]) -> Result<Self, UpdateFailure> {
        if let Some(check) = &mut self.check {
            self.received = check.update(bytes).map_err(from_updater)?;
        }
        self.file.write_all(bytes).map_err(storage)?;
        Ok(self)
    }

    /// The archive in its place, once it is what the manifest says.
    fn keep(mut self) -> Result<PathBuf, UpdateFailure> {
        if let Some(check) = self.check.take() {
            check.finish().map_err(from_updater)?;
        }
        self.file.sync_all().map_err(storage)?;
        std::fs::rename(&self.at, &self.path).map_err(storage)?;
        Ok(self.path.clone())
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        if self.at.exists() {
            remove(&self.at);
        }
    }
}

/// Whether `path` holds the archive already: one that was downloaded but not
/// installed before the app quit.
fn is_verified(path: &Path, sha256: &str, size: Option<u64>) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut check = Download::new(sha256, size);
    let mut buffer = vec![0; 1 << 16];
    loop {
        match file.read(&mut buffer) {
            Ok(0) => return check.finish().is_ok(),
            Ok(read) => {
                let Some(bytes) = buffer.get(..read) else {
                    return false;
                };
                if check.update(bytes).is_err() {
                    return false;
                }
            }
            Err(_) => return false,
        }
    }
}

fn remove(path: &Path) {
    if let Err(error) = std::fs::remove_file(path) {
        log::debug!("updates: could not remove {}: {error}", path.display());
    }
}

fn archive_name(version: &str) -> String {
    let version: String = version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+') {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("FluxMail-{version}.archive")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SHA-256 of `hello world`.
    const HELLO: &str = "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9";

    #[test]
    fn ranges_cover_an_archive_without_gap_or_overlap() {
        assert_eq!(range(0, 10), "bytes=0-9");
        assert_eq!(range(0, CHUNK + 1), format!("bytes=0-{}", CHUNK - 1));
        assert_eq!(range(CHUNK, CHUNK + 1), format!("bytes={CHUNK}-{CHUNK}"));
    }

    #[test]
    fn an_archive_is_kept_only_when_it_is_the_one_promised() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(archive_name("1.2.0"));
        std::fs::write(dir.path().join(archive_name("1.1.0")), "old").unwrap();
        let start = || Part::create(dir.path(), path.clone(), HELLO, Some(11)).unwrap();
        let files = || std::fs::read_dir(dir.path()).unwrap().count();

        let part = start().write(b"hello ").unwrap();
        assert_eq!(part.received, 6);
        assert_eq!(part.write(b"world").unwrap().keep().unwrap(), path);
        assert!(is_verified(&path, HELLO, Some(11)));
        assert_eq!(files(), 1);

        assert!(start().write(b"hello").unwrap().keep().is_err());
        assert!(start().write(b"jello world").unwrap().keep().is_err());
        assert!(start().write(b"hello world!").is_err());
        assert_eq!(files(), 0);
        assert!(!is_verified(&path, HELLO, Some(11)));
    }
}
