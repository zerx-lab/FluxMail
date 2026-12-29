//! Files made of mail that another app opens: a page the browser prints, an
//! attachment. Each has a directory of its own that only this user can
//! enter, in the system's temporary folder or, on Android, the app's cache.
//! A page goes as the app quits. An attachment stays, since the other app may
//! still edit it, until a start that finds it a day old.

use std::{
    collections::BTreeMap,
    fs::{File, TryLockError},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, Once, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use nsh_core::{
    cache_dir,
    element::{blocking, desktop::on_app_quit},
    platform::Os,
    prelude::*,
};

use crate::store::{Message, Store};

/// How long the browser has to read a page.
pub(crate) const PRINT_LIFETIME: Duration = Duration::from_secs(120);

/// How long an attachment stays after it was opened or last changed.
const ATTACHMENT_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);

/// Lies beside each file, locked for as long as the run that made it lives.
const LOCK_NAME: &str = ".fluxmail-lock";

/// The locks of this run, by directory. The system lets go of them however
/// the run ends.
static LOCKS: Mutex<BTreeMap<PathBuf, File>> = Mutex::new(BTreeMap::new());

fn locks() -> MutexGuard<'static, BTreeMap<PathBuf, File>> {
    LOCKS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a file is for.
#[derive(Clone, Copy)]
pub(crate) enum Purpose {
    Print,
    Attachment,
}

impl Purpose {
    /// How the names of all directories made for it start, by any run.
    /// Earlier versions left opened files in `fluxmail-attachments`.
    fn prefix(self) -> &'static str {
        match self {
            Self::Print => "fluxmail-print",
            Self::Attachment => "fluxmail-attachment",
        }
    }

    /// How the names of the directories this run makes for it start.
    fn own_prefix(self) -> String {
        format!("{}-{}-", self.prefix(), std::process::id())
    }

    /// Match the entire name produced by `write_in`, never a prefix
    /// shared with somebody else's files in the temporary folder.
    fn of(name: &str) -> Option<Self> {
        [Self::Print, Self::Attachment].into_iter().find(|purpose| {
            name.strip_prefix(purpose.prefix())
                .and_then(|tail| tail.strip_prefix('-'))
                .and_then(|tail| tail.split_once('-'))
                .is_some_and(|(pid, number)| {
                    pid.parse::<u32>().is_ok_and(|id| id.to_string() == pid) && is_number(number)
                })
        })
    }

    fn lifetime(self) -> Duration {
        match self {
            Self::Print => PRINT_LIFETIME,
            Self::Attachment => ATTACHMENT_LIFETIME,
        }
    }
}

fn is_number(name: &str) -> bool {
    name.parse::<u64>().is_ok_and(|n| n.to_string() == name)
}

/// Whether `name` names a file in the directory it is joined to. Neither a
/// path nor a Windows alternate data stream does.
pub(crate) fn is_file_name(name: &str) -> bool {
    Path::new(name).file_name() == Some(std::ffi::OsStr::new(name))
        && !(cfg!(windows) && name.contains(':'))
}

/// Where the directories are made. Before Android 13 the system names a
/// temporary folder that apps cannot write to, so there it is NSH's cache
/// folder, whose files NSH can hand to other apps. For the engine's thread.
fn root() -> PathBuf {
    matches!(os(), Os::Android)
        .then(cache_dir)
        .flatten()
        .unwrap_or_else(std::env::temp_dir)
}

/// Writes a file where no other user can read it, off the UI thread.
pub(crate) async fn write(
    purpose: Purpose,
    name: String,
    bytes: Arc<Vec<u8>>,
) -> Result<PathBuf, Message> {
    let root = root();
    blocking(move || {
        // Nothing may have been cached yet.
        std::fs::create_dir_all(&root)?;
        write_in(&root, purpose, &name, &bytes)
    })
    .await
    .map_err(|error| Message::Internal(error.to_string()))?
    .map_err(|error| Message::Unavailable(error.to_string()))
}

/// A directory whose name is taken is never used, so nobody can prepare it.
fn write_in(root: &Path, purpose: Purpose, name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if !is_file_name(name) {
        return Err(ErrorKind::InvalidInput.into());
    }
    #[cfg_attr(not(unix), expect(unused_mut, reason = "only Unix sets a mode"))]
    let mut builder = std::fs::DirBuilder::new();
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        builder.mode(0o700);
        options.mode(0o600);
    }
    let dir = loop {
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = root.join(format!("{}{number}", purpose.own_prefix()));
        match builder.create(&dir) {
            Ok(()) => break dir,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    };
    let path = dir.join(name);
    let written = options
        .open(dir.join(LOCK_NAME))
        .map(|lock| {
            // The file opens all the same; only its age protects it then.
            if let Err(error) = lock.try_lock() {
                log::warn!("a file handed to another app could not be locked: {error}");
            }
            locks().insert(dir.clone(), lock);
        })
        .and_then(|()| options.open(&path))
        .and_then(|mut file| file.write_all(bytes));
    if let Err(error) = written {
        remove(&dir);
        return Err(error);
    }
    Ok(path)
}

/// Removes a file [`write`] made and its directory, off the UI thread.
pub(crate) async fn discard(path: PathBuf) {
    let removed = blocking(move || {
        if let Some(dir) = path.parent() {
            remove_own(dir);
        }
    })
    .await;
    if let Err(error) = removed {
        log::warn!("a file handed to another app could not be removed: {error}");
    }
}

fn remove_own(dir: &Path) {
    if !locks().contains_key(dir) {
        return;
    }
    if marked(dir) {
        remove(dir);
    } else {
        drop(locks().remove(dir));
    }
}

fn remove(dir: &Path) {
    drop(locks().remove(dir));
    if let Err(error) = std::fs::remove_dir_all(dir)
        && error.kind() != ErrorKind::NotFound
    {
        log::warn!("a file handed to another app could not be removed: {error}");
    }
}

/// Removes this run's printed pages as the app quits and, once per start,
/// what earlier runs left behind. A page left just before this start goes a
/// little later. For the app's root, whose life is the app's.
pub(crate) fn clean_up(store: Store) {
    static SWEPT: Once = Once::new();
    if cfg!(target_arch = "wasm32") {
        return;
    }
    let root = root();
    let pages = root.clone();
    on_app_quit(move || {
        let root = pages.clone();
        async move {
            if let Err(error) = blocking(move || remove_own_pages(&root)).await {
                log::warn!("printed pages could not be removed: {error}");
            }
        }
    });
    SWEPT.call_once(|| {
        store.run_operation(async move {
            for wait in [Duration::ZERO, PRINT_LIFETIME] {
                timer(wait).await;
                let root = root.clone();
                if let Err(error) = blocking(move || sweep(&root)).await {
                    log::warn!("files handed to other apps could not be swept: {error}");
                }
            }
        });
    });
}

fn remove_own_pages(root: &Path) {
    // A PID can be reused. Only the pages registered by this run are ours.
    let pages: Vec<_> = locks()
        .keys()
        .filter(|dir| {
            dir.parent() == Some(root)
                && matches!(
                    dir.file_name()
                        .and_then(|name| name.to_str())
                        .and_then(Purpose::of),
                    Some(Purpose::Print)
                )
        })
        .cloned()
        .collect();
    for page in pages {
        remove_own(&page);
    }
}

/// Removes what ended runs left in `root` once its lifetime is over.
fn sweep(root: &Path) {
    remove_dirs(root, |name, dir| {
        if name == "fluxmail-attachments" {
            // The legacy layout had no lock. Remove only old msg-N folders
            // of ordinary files, never the shared parent or unknown contents.
            remove_dirs(dir, |name, message| {
                name.strip_prefix("msg-").is_some_and(is_number)
                    && std::fs::read_dir(message).is_ok_and(|mut files| {
                        files.all(|entry| {
                            entry
                                .and_then(|entry| entry.file_type())
                                .is_ok_and(|ty| ty.is_file())
                        })
                    })
                    && unchanged_for(message, ATTACHMENT_LIFETIME)
            });
            return false;
        }
        Purpose::of(name).is_some_and(|purpose| {
            marked(dir) && !in_use(dir) && unchanged_for(dir, purpose.lifetime())
        })
    });
}

/// A missing or replaced lock file is not proof of ownership.
fn marked(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir())
        && std::fs::symlink_metadata(dir.join(LOCK_NAME))
            .is_ok_and(|meta| meta.is_file() && meta.len() == 0)
}

/// Whether nothing at `path` or below it changed within `age`. An app may
/// save into the file or put a new one in its place.
fn unchanged_for(path: &Path, age: Duration) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    meta.modified()
        .is_ok_and(|time| time.elapsed().is_ok_and(|elapsed| elapsed >= age))
        && (!meta.is_dir()
            || std::fs::read_dir(path).is_ok_and(|mut entries| {
                entries.all(|entry| entry.is_ok_and(|entry| unchanged_for(&entry.path(), age)))
            }))
}

/// Whether the run that made `dir` still lives. On systems without
/// support for locking, also consult this run's registry.
fn in_use(dir: &Path) -> bool {
    if locks().contains_key(dir) {
        return true;
    }
    let Ok(lock) = File::open(dir.join(LOCK_NAME)) else {
        return true;
    };
    match lock.try_lock() {
        Ok(()) => false,
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(error)) => error.kind() != ErrorKind::Unsupported,
    }
}

/// Removes the directories in `root` that `doomed` picks by name and path.
fn remove_dirs(root: &Path, doomed: impl Fn(&str, &Path) -> bool) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if entry.file_type().is_ok_and(|ty| ty.is_dir())
            && entry
                .file_name()
                .to_str()
                .is_some_and(|name| doomed(name, &dir))
        {
            remove(&dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Makes everything in `root` look changed `age` earlier than it was.
    fn make_older(root: &Path, age: Duration) {
        for entry in std::fs::read_dir(root).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                make_older(&path, age);
            }
            let file = File::open(&path).unwrap();
            let changed = file.metadata().unwrap().modified().unwrap();
            file.set_modified(changed - age).unwrap();
        }
    }

    #[test]
    fn quitting_removes_printed_pages_but_no_attachment_another_app_may_edit() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        let page = write_in(root, Purpose::Print, "message.html", b"page").unwrap();
        let attachment = write_in(root, Purpose::Attachment, "plan.docx", b"draft").unwrap();
        std::fs::write(&attachment, "edited").unwrap();

        remove_own_pages(root);
        assert!(!page.exists());
        assert_eq!(std::fs::read(&attachment).unwrap(), b"edited");
        remove(attachment.parent().unwrap());
    }

    #[test]
    fn a_start_removes_what_ended_runs_left_and_nobody_changed_since() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        let page = write_in(root, Purpose::Print, "message.html", b"page").unwrap();
        let edited = write_in(root, Purpose::Attachment, "report.pdf", b"secret").unwrap();
        for file in [&page, &edited] {
            drop(locks().remove(file.parent().unwrap()));
        }
        let [old, foreign] = ["fluxmail-attachments/msg-1", "someone-else"].map(|dir| {
            let dir = root.join(dir);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("report.pdf");
            std::fs::write(&path, "secret").unwrap();
            path
        });
        // The lock is held as another running copy would hold it.
        let held = write_in(root, Purpose::Attachment, "report.pdf", b"secret").unwrap();

        sweep(root);
        assert!(
            [&page, &edited, &old, &held]
                .iter()
                .all(|path| path.exists())
        );

        make_older(root, PRINT_LIFETIME * 2);
        sweep(root);
        assert!(!page.exists());
        assert!([&edited, &old, &held].iter().all(|path| path.exists()));

        make_older(root, ATTACHMENT_LIFETIME * 2);
        // Saving in place leaves the directory's own time as it was.
        std::fs::write(&edited, "edited").unwrap();
        sweep(root);
        assert!(!old.exists());
        assert!(edited.exists() && held.exists());

        make_older(root, ATTACHMENT_LIFETIME * 2);
        drop(locks().remove(held.parent().unwrap()));
        sweep(root);
        assert!(!edited.exists() && !held.exists());
        assert!(foreign.exists());
    }

    #[test]
    fn cleanup_leaves_unrelated_and_unmarked_folders_alone() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        let files = [
            "fluxmail-print-project",
            "fluxmail-attachment-1-2-backup",
            "fluxmail-attachments-backup",
            "fluxmail-attachment-01-2",
            "fluxmail-attachments/notes",
            "fluxmail-attachments/msg-7/other",
            "fluxmail-attachments/msg-abc",
        ]
        .map(|name| {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            File::create(dir.join(LOCK_NAME)).unwrap();
            let file = dir.join("notes.txt");
            std::fs::write(&file, "mine").unwrap();
            file
        });
        let unmarked = root.join("fluxmail-attachment-1-2");
        std::fs::create_dir(&unmarked).unwrap();
        let wrong_marker = root.join("fluxmail-print-3-4");
        std::fs::create_dir(&wrong_marker).unwrap();
        std::fs::write(wrong_marker.join(LOCK_NAME), "data").unwrap();
        let reused = write_in(root, Purpose::Print, "message.html", b"old").unwrap();
        drop(locks().remove(reused.parent().unwrap()));
        remove_own_pages(root);
        assert!(reused.exists());
        make_older(root, ATTACHMENT_LIFETIME * 2);
        sweep(root);
        assert!(!reused.exists());
        assert!(unmarked.exists() && wrong_marker.exists());
        for path in files {
            assert_eq!(std::fs::read(path).unwrap(), b"mine");
        }
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_does_not_follow_a_link_into_another_folder() {
        use std::os::unix::fs::symlink;
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("msg-1");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("document"), b"mine").unwrap();
        File::create(target.join(LOCK_NAME)).unwrap();
        make_older(outside.path(), ATTACHMENT_LIFETIME * 2);
        let legacy = root.join("fluxmail-attachments");
        let current = root.join("fluxmail-attachment-1-2");
        symlink(outside.path(), &legacy).unwrap();
        symlink(&target, &current).unwrap();
        sweep(root);
        assert!(legacy.is_symlink() && current.is_symlink());
        assert_eq!(std::fs::read(target.join("document")).unwrap(), b"mine");
    }

    #[cfg(unix)]
    #[test]
    fn nobody_else_can_read_a_file_handed_to_another_app() {
        use std::os::unix::fs::PermissionsExt;

        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let folder = tempfile::tempdir().unwrap();
        let paths = [Purpose::Attachment, Purpose::Attachment]
            .map(|purpose| write_in(folder.path(), purpose, "report.pdf", b"secret").unwrap());
        for path in &paths {
            let dir = path.parent().unwrap();
            assert_eq!((mode(dir), mode(path)), (0o700, 0o600));
            assert!(path.ends_with("report.pdf"));
        }
        assert_ne!(paths[0], paths[1]);
        for path in &paths {
            let dir = path.parent().unwrap();
            remove(dir);
            assert!(!dir.exists());
        }
        write_in(
            folder.path(),
            Purpose::Attachment,
            "../report.pdf",
            b"secret",
        )
        .unwrap_err();
    }
}
