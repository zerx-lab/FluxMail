//! The disk side of transfers. Everything here blocks: the store runs it off
//! the engine thread.

use std::{
    collections::HashSet,
    fs::{self, OpenOptions, Permissions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use fluxmail_proto::{Bytes, EmailAddress, MailImportSource, MessageFormat};
use serde::{Deserialize, de::IgnoredAny};

use super::Message;

/// The newest backup layout this app reads, as the engine's own.
const BACKUP_FORMAT: u32 = 1;

/// A settings backup is small; a larger file is not one.
const MAX_BACKUP: u64 = 256 * 1024 * 1024;

/// A mail file is read whole before the engine takes it.
const MAX_MAIL_FILE: u64 = 1024 * 1024 * 1024;

/// A backup file the person chose, with what it holds.
#[derive(Clone, PartialEq)]
pub(crate) struct BackupFile {
    pub(super) data: Bytes,
    pub(crate) name: String,
    pub(crate) accounts: Vec<EmailAddress>,
    pub(crate) contacts: usize,
    pub(crate) saved_searches: usize,
    pub(crate) rules: usize,
    pub(crate) keys: usize,
    /// Whether some key needs the backup's passphrase.
    pub(crate) secret_keys: bool,
}

/// One file of mail, read and checked.
pub(super) struct MailFile {
    pub(super) format: MessageFormat,
    pub(super) data: Bytes,
    pub(super) messages: u32,
}

pub(super) fn failed(error: io::Error) -> Message {
    Message::Unavailable(error.to_string())
}

/// Choose a fresh, short name beside the target. No existing partial file
/// belongs to this export. The writer must still use `create_new` and only
/// clean up a file it successfully created.
pub(super) fn stage(target: &Path) -> Result<PathBuf, Message> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    if target.file_name().is_none() {
        return Err(Message::Label("data.path_unsupported"));
    }
    loop {
        let staged = target.with_file_name(format!(
            ".fluxmail-{}-{}.partial",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        if staged == target {
            continue;
        }
        match fs::symlink_metadata(&staged) {
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(staged),
            Err(error) => return Err(failed(error)),
        }
    }
}

/// Puts a filled `staged` file at `target`.
pub(super) fn commit(staged: &Path, target: &Path) -> Result<(), Message> {
    fs::rename(staged, target).map_err(|error| {
        discard(staged);
        failed(error)
    })
}

/// A partial export can never replace a previous backup. Even if another
/// export picked the same unused name, one of them gets the next suffix.
pub(super) fn commit_archive(
    staged: &Path,
    target: &Path,
    partial: bool,
) -> Result<PathBuf, Message> {
    if !partial {
        commit(staged, target)?;
        return Ok(target.to_owned());
    }
    let published = publish_new(staged, target);
    discard(staged);
    published.map_err(failed)
}

fn publish_new(staged: &Path, target: &Path) -> io::Result<PathBuf> {
    let stem = target.file_stem().ok_or(io::ErrorKind::InvalidInput)?;
    let mut candidate = target.to_owned();
    for index in 2_u32.. {
        // Linking the completed file makes it visible in one step, only
        // when no file (including a broken link) occupies the destination.
        let result = match fs::hard_link(staged, &candidate) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => {
                // Some removable drives do not support hard links.
                copy_new(staged, &candidate)
            }
            result => result,
        };
        match result {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        let mut name = stem.to_os_string();
        name.push(format!(" {index}"));
        if let Some(extension) = target.extension() {
            name.push(".");
            name.push(extension);
        }
        candidate = target.with_file_name(name);
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

fn copy_new(staged: &Path, target: &Path) -> io::Result<()> {
    let mut input = fs::File::open(staged)?;
    let mut output = private_options().create_new(true).open(target)?;
    let result = io::copy(&mut input, &mut output).and_then(|_| output.sync_all());
    drop(output);
    if result.is_err() {
        discard(target);
    }
    result
}

/// Removes what an unfinished export left.
pub(super) fn discard(path: &Path) {
    let removed = if path.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    if let Err(error) = removed
        && error.kind() != io::ErrorKind::NotFound
    {
        log::warn!("cannot remove an unfinished export: {error}");
    }
}

/// Writes `data` to `target`, readable by its owner only: a backup or an
/// exported key may hold secrets.
pub(crate) fn write_private(target: &Path, data: &[u8]) -> Result<(), Message> {
    write_staged(&stage(target)?, target, data, &private_options(), None)
}

fn private_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

/// Never save a settings backup that this app cannot open again.
pub(super) fn write_backup(target: &Path, data: &[u8], partial: bool) -> Result<PathBuf, Message> {
    check_backup_size(u64::try_from(data.len()).unwrap_or(u64::MAX))?;
    let staged = stage(target)?;
    fill_staged(&staged, data, &private_options(), None)?;
    commit_archive(&staged, target, partial)
}

fn check_backup_size(size: u64) -> Result<(), Message> {
    if size > MAX_BACKUP {
        return Err(Message::Label("data.backup.safety.too_large"));
    }
    Ok(())
}

/// Where writing to `path` ends up: links are followed, also one to a file
/// that is not there yet.
fn resolve(path: &Path) -> io::Result<PathBuf> {
    match fs::canonicalize(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => match fs::read_link(path) {
            Ok(link) => resolve(&path.parent().unwrap_or(path).join(link)),
            Err(_) => Ok(path.to_owned()),
        },
        resolved => resolved,
    }
}

/// Writes `data` to exactly `target`. A file already there, which the person
/// agreed to replace, stays whole until the new one is complete, and hands
/// its permission bits on, though not its group or access lists. One the
/// person may not write to stays as it is.
pub(crate) fn write_file(target: &Path, data: &[u8]) -> Result<(), Message> {
    let target = &resolve(target).map_err(failed)?;
    // Opening a pipe would wait for a reader.
    if fs::metadata(target).is_ok_and(|meta| !meta.is_file()) {
        return Err(Message::Label("data.not_a_file"));
    }
    // The rename asks only the folder for permission. Opening the file asks
    // the file, and changes nothing in it.
    let permissions = match OpenOptions::new().write(true).open(target) {
        Ok(file) => Some(file.metadata().map_err(failed)?.permissions()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(failed(error)),
    };
    let mut options = OpenOptions::new();
    // The copy of a file that others may not read is never open to them.
    #[cfg(unix)]
    if permissions.is_some() {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    write_staged(&stage(target)?, target, data, &options, permissions)
}

fn write_staged(
    staged: &Path,
    target: &Path,
    data: &[u8],
    options: &OpenOptions,
    permissions: Option<Permissions>,
) -> Result<(), Message> {
    fill_staged(staged, data, options, permissions)?;
    commit(staged, target)
}

fn fill_staged(
    staged: &Path,
    data: &[u8],
    options: &OpenOptions,
    permissions: Option<Permissions>,
) -> Result<(), Message> {
    // A file that is already there is not this call's to remove.
    let mut file = options
        .clone()
        .write(true)
        .create_new(true)
        .open(staged)
        .map_err(failed)?;
    let written = (|| {
        if let Some(permissions) = permissions {
            file.set_permissions(permissions)?;
        }
        file.write_all(data)?;
        file.sync_all()
    })();
    // An open file cannot be renamed or removed everywhere.
    drop(file);
    if let Err(error) = written {
        discard(staged);
        return Err(failed(error));
    }
    Ok(())
}

/// Makes a folder of its own for an export below `parent`: `name`, or the
/// first free `name 2`, `name 3`.
pub(super) fn new_folder(parent: &Path, name: &str) -> Result<PathBuf, Message> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    let mut path = parent.join(name);
    for index in 2_u32.. {
        match builder.create(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                path = parent.join(format!("{name} {index}"));
            }
            Err(error) => return Err(failed(error)),
        }
    }
    Err(failed(io::ErrorKind::AlreadyExists.into()))
}

/// The bytes `path` takes, everything below a folder included.
pub(super) fn size(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if !meta.is_dir() {
        return meta.len();
    }
    fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| size(&entry.path()))
        .fold(0, u64::saturating_add)
}

/// Reads a regular file of at most `limit` bytes.
fn read(path: &Path, limit: u64, too_large: &'static str) -> Result<Vec<u8>, Message> {
    let meta = fs::metadata(path).map_err(failed)?;
    // Opening a pipe would wait for a writer.
    if !meta.is_file() {
        Err(Message::Label("data.not_a_file"))
    } else if meta.len() > limit {
        Err(Message::Label(too_large))
    } else {
        let mut data = Vec::new();
        fs::File::open(path)
            .map_err(failed)?
            .take(limit.saturating_add(1))
            .read_to_end(&mut data)
            .map_err(failed)?;
        if u64::try_from(data.len()).unwrap_or(u64::MAX) > limit {
            return Err(Message::Label(too_large));
        }
        Ok(data)
    }
}

pub(super) fn read_views(path: &Path) -> Result<Vec<u8>, Message> {
    if !fs::symlink_metadata(path).map_err(failed)?.is_file() {
        return Err(Message::Label("data.not_a_file"));
    }
    let limit = u64::try_from(crate::store::view_transfer::MAX_BYTES).unwrap_or(u64::MAX);
    read(path, limit, "data.views.invalid")
}

pub(super) fn read_records(path: &Path) -> Result<Bytes, Message> {
    read(
        path,
        u64::from(fluxmail_proto::RECORD_ARCHIVE_LIMIT),
        "data.records.too_large",
    )
    .map(Bytes)
}

pub(super) fn read_mail(path: &Path) -> Result<MailFile, Message> {
    let meta = fs::symlink_metadata(path).map_err(failed)?;
    if !meta.is_file() {
        return Err(Message::Label("data.import.check.regular"));
    }
    if meta.len() > MAX_MAIL_FILE {
        return Err(Message::Label("data.import.too_large"));
    }
    // Detect the format from the contents. Mail programs use arbitrary
    // filenames, including no extension at all for large mbox archives.
    let mut file = fs::File::open(path).map_err(failed)?;
    let mut data = Vec::new();
    (&mut file)
        .take(8192)
        .read_to_end(&mut data)
        .map_err(failed)?;
    let mbox = mail_bytes(&data).trim_ascii_start().starts_with(b"From ");
    let (limit, too_large) = if mbox {
        (MAX_MAIL_FILE, "data.import.too_large")
    } else {
        (
            MessageFormat::MAX_IMPORT_BYTES,
            "data.import.check.too_large",
        )
    };
    if meta.len() > limit {
        return Err(Message::Label(too_large));
    }
    let remaining = limit
        .saturating_add(1)
        .saturating_sub(u64::try_from(data.len()).unwrap_or(u64::MAX));
    file.take(remaining)
        .read_to_end(&mut data)
        .map_err(failed)?;
    if u64::try_from(data.len()).unwrap_or(u64::MAX) > limit {
        return Err(Message::Label(too_large));
    }
    let mail = mail_bytes(&data);
    if mail.trim_ascii().is_empty() {
        return Err(Message::Label("data.import.empty"));
    }
    let (format, messages) = if mbox {
        (MessageFormat::Mbox, count_mbox(mail)?)
    } else if MessageFormat::has_mail_headers(mail) {
        (MessageFormat::Eml, 1)
    } else {
        return Err(Message::Label("data.import.not_mbox"));
    };
    Ok(MailFile {
        format,
        data: Bytes(data),
        messages,
    })
}

pub(super) fn mail_bytes(data: &[u8]) -> &[u8] {
    data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data)
}

/// Check every boundary before handing the file over to the engine.
fn count_mbox(data: &[u8]) -> Result<u32, Message> {
    walk_mbox(data, |_| Ok(()))
}

/// Byte offsets of real envelope lines, using exactly the same boundary
/// rules for the ordinary import and selective review.
pub(super) fn walk_mbox(
    data: &[u8],
    mut start: impl FnMut(usize) -> Result<(), Message>,
) -> Result<u32, Message> {
    let mut messages = 0_u32;
    let mut after_blank = true;
    let mut rest = data;
    for line in data.split_inclusive(|byte| *byte == b'\n') {
        let offset = data.len() - rest.len();
        rest = rest.get(line.len()..).unwrap_or_default();
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        // As the engine reads it: a `From ` line no message follows belongs
        // to a body.
        if after_blank
            && MessageFormat::is_mbox_separator(line)
            && MessageFormat::starts_mbox_message(rest)
        {
            start(offset)?;
            messages = messages.saturating_add(1);
        } else if messages == 0 && !line.is_empty() {
            return Err(Message::Label("data.import.not_mbox"));
        }
        after_blank = line.is_empty();
    }
    Ok(messages)
}

/// How many messages the Maildir at `path` holds; `None` when it has
/// neither `cur` nor `new`.
fn maildir_messages(path: &Path) -> Result<Option<u32>, Message> {
    if !fs::symlink_metadata(path).map_err(failed)?.is_dir() {
        return Err(Message::Label("data.import.check.regular"));
    }
    let mut messages = None;
    for part in ["cur", "new"] {
        let directory = path.join(part);
        match fs::symlink_metadata(&directory) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(Message::Label("data.import.check.regular")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(failed(error)),
        }
        let mut count = messages.unwrap_or(0_u32);
        for entry in fs::read_dir(directory).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            let meta = entry.metadata().map_err(failed)?;
            if !meta.is_file() && !meta.is_dir() {
                return Err(Message::Label("data.import.check.regular"));
            }
            let hidden = entry.file_name().to_string_lossy().starts_with('.');
            if !hidden && meta.is_file() {
                if meta.len() > MessageFormat::MAX_IMPORT_BYTES {
                    return Err(Message::Label("data.import.check.too_large"));
                }
                count = count.saturating_add(1);
            }
        }
        messages = Some(count);
    }
    Ok(messages)
}

/// The messages an import of one Maildir brings; a folder that is none, or
/// an empty one, is refused.
pub(super) fn count_maildir(path: &Path) -> Result<u32, Message> {
    match maildir_messages(path)? {
        None => Err(Message::Label("data.import.not_maildir")),
        Some(0) => Err(Message::Label("data.import.empty")),
        Some(messages) => Ok(messages),
    }
}

/// Names already in the backup cannot also hold a POP3 inbox, including
/// the parents of nested folders.
pub(super) struct MaildirTree {
    pub(super) total: u32,
    pub(super) root: u32,
    pub(super) occupied: HashSet<String>,
}

pub(super) fn inspect_maildir_tree(path: &Path) -> Result<MaildirTree, Message> {
    let mut total = maildir_messages(path)?;
    let root = total.unwrap_or(0);
    let mut folders = HashSet::new();
    let mut occupied = HashSet::new();
    for entry in fs::read_dir(path).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let kind = entry.file_type().map_err(failed)?;
        if !kind.is_dir() && !kind.is_file() {
            return Err(Message::Label("data.import.check.regular"));
        }
        let name = entry.file_name();
        if !kind.is_dir() || matches!(name.to_str(), Some("cur" | "new" | "tmp")) {
            continue;
        }
        let Some(messages) = maildir_messages(&entry.path())? else {
            continue;
        };
        let folder = name.to_str().and_then(MailImportSource::maildir_folder);
        if let Some(parent) = folder.as_ref().and_then(|path| path.first()) {
            occupied.insert(parent.trim().to_lowercase());
        }
        if messages > 0 && !folder.is_some_and(|folder| folders.insert(folder)) {
            // Only the local notice gets the basename. Avoid passing a path
            // or control characters on to the engine or the screen reader.
            return Err(Message::InvalidMaildirFolder(
                name.to_string_lossy().replace(char::is_control, "�"),
            ));
        }
        total = Some(total.unwrap_or(0).saturating_add(messages));
    }
    match total {
        None => Err(Message::Label("data.import.not_maildir")),
        Some(0) => Err(Message::Label("data.import.empty")),
        Some(total) => Ok(MaildirTree {
            total,
            root,
            occupied,
        }),
    }
}

/// Only the version, read first: a newer layout is told apart from a file
/// that is no backup.
#[derive(Deserialize)]
struct Version {
    format: u32,
}

#[derive(Deserialize)]
struct Contents {
    #[serde(default)]
    accounts: Vec<AccountEntry>,
    #[serde(default)]
    contacts: Vec<IgnoredAny>,
    #[serde(default)]
    saved_searches: Vec<IgnoredAny>,
    #[serde(default)]
    keys: Vec<KeyEntry>,
}

#[derive(Deserialize)]
struct AccountEntry {
    address: EmailAddress,
    #[serde(default)]
    rules: Option<Vec<IgnoredAny>>,
}

#[derive(Deserialize)]
struct KeyEntry {
    #[serde(default)]
    secret: bool,
}

pub(super) fn read_backup(path: &Path) -> Result<BackupFile, Message> {
    let data = read(path, MAX_BACKUP, "data.restore.safety.too_large")?;
    let not_backup = |_| Message::Label("data.restore.not_backup");
    let version: Version = serde_json::from_slice(&data).map_err(not_backup)?;
    if version.format > BACKUP_FORMAT {
        return Err(Message::Label("data.restore.too_new"));
    }
    let contents: Contents = serde_json::from_slice(&data).map_err(not_backup)?;
    Ok(BackupFile {
        data: Bytes(data),
        name: path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        contacts: contents.contacts.len(),
        saved_searches: contents.saved_searches.len(),
        rules: contents
            .accounts
            .iter()
            .filter_map(|account| account.rules.as_ref())
            .map(Vec::len)
            .sum(),
        keys: contents.keys.len(),
        secret_keys: contents.keys.iter().any(|key| key.secret),
        accounts: contents
            .accounts
            .into_iter()
            .map(|account| account.address)
            .collect(),
    })
}

#[cfg(test)]
mod archive_tests {
    use super::*;

    #[test]
    fn an_mbox_counts_its_messages_as_the_engine_reads_them() {
        let file = b"From - Mon Dec  1 00:00:00 2025\nSubject: One\nlost its indent\n\nbody\n\nFrom - Mon Dec  1 00:01:00 2025\nunquoted, so still the first body\n\nFrom - Mon Dec  1 00:02:00 2025\nSubject: Two\n\nbody\n";
        assert!(matches!(count_mbox(file), Ok(2)));
        // The status headers of an export are evidence enough.
        let exported = b"From - Mon Dec  1 00:00:00 2025\nStatus: O\nX-Note: 1\n\nbody\n";
        assert!(matches!(count_mbox(exported), Ok(1)));
        assert!(matches!(
            count_mbox(b"From - Mon Dec  1 00:00:00 2025\nplain notes\n"),
            Err(Message::Label("data.import.not_mbox"))
        ));
    }

    #[test]
    fn interrupted_backups_and_concurrent_saves_keep_the_previous_files() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("settings.json");
        let other = dir.path().join("settings 2.json");
        fs::write(&target, b"previous").unwrap();
        fs::write(&other, b"another backup").unwrap();
        let start = std::sync::Barrier::new(2);
        let save = |data: &[u8]| {
            start.wait();
            write_backup(&target, data, true).unwrap()
        };
        let (first, second) = std::thread::scope(|scope| {
            let a = scope.spawn(|| save(b"a"));
            let b = save(b"b");
            (a.join().unwrap(), b)
        });
        assert_ne!(first, second);
        assert_eq!(fs::read(first).unwrap(), b"a");
        assert_eq!(fs::read(second).unwrap(), b"b");
        assert_eq!(fs::read(&target).unwrap(), b"previous");
        assert_eq!(fs::read(&other).unwrap(), b"another backup");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 4);
        assert_eq!(write_backup(&target, b"complete", false).unwrap(), target);
        assert_eq!(fs::read(&target).unwrap(), b"complete");
    }

    #[test]
    fn saving_to_a_drive_without_hard_links_uses_a_private_exclusive_copy() {
        let dir = tempfile::tempdir().unwrap();
        let staged = dir.path().join("source");
        let target = dir.path().join("result");
        fs::write(&staged, b"first").unwrap();
        copy_new(&staged, &target).unwrap();
        fs::write(&staged, b"second").unwrap();
        assert_eq!(
            copy_new(&staged, &target).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&target).unwrap(), b"first");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&target).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn the_settings_backup_size_limit_applies_in_both_directions() {
        check_backup_size(MAX_BACKUP).unwrap();
        assert_eq!(
            check_backup_size(MAX_BACKUP + 1),
            Err(Message::Label("data.backup.safety.too_large"))
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.json");
        fs::File::create(&path)
            .unwrap()
            .set_len(MAX_BACKUP + 1)
            .unwrap();
        assert!(matches!(
            read_backup(&path),
            Err(Message::Label("data.restore.safety.too_large"))
        ));
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn a_staging_collision_never_deletes_a_file_written_by_someone_else() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("inbox.mbox");
        let previous = dir.path().join(".inbox.mbox.partial");
        fs::write(&target, "old").unwrap();
        fs::write(&previous, "interrupted").unwrap();
        let staged = stage(&target).unwrap();
        assert_ne!(stage(&target).unwrap(), staged);
        fs::write(&staged, "other").unwrap();
        assert!(write_staged(&staged, &target, b"new", &OpenOptions::new(), None).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"old");
        assert_eq!(fs::read(&staged).unwrap(), b"other");
        assert_eq!(fs::read(&previous).unwrap(), b"interrupted");
    }

    #[test]
    fn a_private_file_replaces_a_shared_one_and_is_the_owners_alone() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("secret-key.asc");
        fs::write(&target, "old").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();

        write_private(&target, b"new").unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"new");
        let mode = fs::metadata(&target).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
