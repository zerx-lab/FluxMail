//! Single-file actions and the policy and disk operations shared with batches.

use std::path::{Path, PathBuf};

use fluxmail_host::quarantine;
use fluxmail_proto::{Attachment, AttachmentAction, AttachmentRef, MessageId, PartId};
use nsh_core::element::{blocking, open_path};
use nsh_core::prelude::{file_dialog, spawn, untracked};

use super::{AttachmentActions, AttachmentData, AttachmentSource, record_use};
use crate::attachment_security::{PolicyDecision, evaluate_action};
use crate::extensions::Extensions;
use crate::mail_security::sanitize_filename;
use crate::private_files::{self, Purpose};
use crate::store::{Message, write_file};
use crate::ui::{self, reader as styled};

impl AttachmentActions {
    /// `action` on one file, which shows as busy from now until it ends.
    /// Others go on beside it; `None` while one runs on this file. It may
    /// outlive the page.
    fn exclusive(
        self,
        message: MessageId,
        part: PartId,
        action: impl Future<Output = Result<(), Message>> + 'static,
    ) -> Option<impl Future<Output = ()> + 'static> {
        if untracked(|| self.busy(message, &part)) {
            return None;
        }
        let file = (message, part);
        self.busy.update(|busy| {
            busy.insert(file.clone());
        });
        Some(async move {
            if let Err(error) = action.await {
                self.store.report("notifications.attachment", error);
            }
            if self.owner.is_live() {
                self.busy.update(|busy| {
                    busy.remove(&file);
                });
            }
        })
    }

    async fn bind_source(
        self,
        message: MessageId,
        source: &AttachmentSource,
    ) -> Result<Self, Message> {
        match source {
            AttachmentSource::Part(_) => self.bind(message).await,
            // The entry is already extracted and does not name a MIME part.
            AttachmentSource::Entry(_) => Ok(self),
        }
    }

    async fn load(
        self,
        message: MessageId,
        source: AttachmentSource,
    ) -> Result<AttachmentData, Message> {
        match source {
            AttachmentSource::Entry(data) => Ok(data),
            AttachmentSource::Part(attachment) => {
                let bytes = self.full(message, attachment.part.clone()).await?;
                Ok(AttachmentData::from_part(
                    message,
                    self.generation,
                    attachment,
                    bytes,
                    self.original.is_some(),
                ))
            }
        }
    }

    pub(crate) fn save(self, message: MessageId, attachment: Attachment) {
        self.save_single(message, AttachmentSource::Part(attachment));
    }

    pub(super) fn save_single(self, message: MessageId, source: AttachmentSource) {
        if !styled::can_save_files() {
            return;
        }
        let part = source.attachment().part.clone();
        // The page's cache is out of reach once another message is shown.
        let held = self.cached(message, &part);
        let save = self.exclusive(message, part, async move {
            // Bind the original before the system dialog can outlive its source.
            let actions = self.bind_source(message, &source).await?;
            let source = match (source, held) {
                (AttachmentSource::Part(attachment), Some((stamp, bytes)))
                    if actions.generation == Some(stamp) =>
                {
                    AttachmentSource::Entry(AttachmentData::from_part(
                        message,
                        actions.generation,
                        attachment,
                        bytes,
                        actions.original.is_some(),
                    ))
                }
                (source, _) => source,
            };
            let name = attachment_filename(source.attachment());
            let Some(dest) = file_dialog()
                .file_name(automatic_name(&name, 0))
                .save_file()
                .await
                .map_err(Message::Unavailable)?
            else {
                return Ok(());
            };
            let data = actions.load(message, source).await?;
            match policy(self.extensions, message, &data, AttachmentAction::Save).await? {
                PolicyDecision::Deny => {
                    return Err(Message::Label(
                        "mail.reader.attachment_security_blocked_save",
                    ));
                }
                PolicyDecision::Confirm if !confirm_save(&name, 1).await? => return Ok(()),
                _ => {}
            }
            let saved_name = dest
                .file_name()
                .and_then(|n| n.to_str())
                .map_or(name, str::to_owned);
            data.validate(self.store).await?;
            // The system dialog already asked about replacing a file there.
            blocking(move || save_as(&dest, &data.bytes))
                .await
                .map_err(|e| Message::Internal(e.to_string()))??;
            if let Some(source) = &data.source {
                self.saved_individually(source);
            }
            record_use(self.store, data.source);
            self.store.notifications().done(nsh_core::t!(
                "mail.reader.attachment_saved",
                name = saved_name
            ));
            Ok(())
        });
        if let Some(save) = save {
            self.store.run_operation(save);
        }
    }

    pub(super) fn open_external(self, message: MessageId, source: AttachmentSource) {
        if !styled::can_open_files() {
            return;
        }
        let part = source.attachment().part.clone();
        let open = self.exclusive(message, part, async move {
            let actions = self.bind_source(message, &source).await?;
            let data = actions.load(message, source).await?;
            let confirmed = match policy(
                self.extensions,
                message,
                &data,
                AttachmentAction::OpenExternal,
            )
            .await?
            {
                PolicyDecision::Deny => {
                    return Err(Message::Label(
                        "mail.reader.attachment_security_blocked_open",
                    ));
                }
                PolicyDecision::Confirm => {
                    if !confirm_open().await? {
                        return Ok(());
                    }
                    true
                }
                PolicyDecision::Allow | PolicyDecision::Warn => false,
            };
            let file_name = automatic_name(&attachment_filename(&data.attachment), 0);
            data.validate(self.store).await?;
            let path =
                private_files::write(Purpose::Attachment, file_name, data.bytes.clone()).await?;
            let copy = path.clone();
            let marked = blocking(move || quarantine::mark(&copy))
                .await
                .map_err(|e| Message::Internal(e.to_string()))?;
            // The system runs an unmarked program without asking.
            if !marked && !confirmed {
                let decision = match confirm_open().await {
                    Ok(true) => data.validate(self.store).await.map(|()| true),
                    result => result,
                };
                if !matches!(decision, Ok(true)) {
                    private_files::discard(path).await;
                    return decision.map(|_| ());
                }
            }
            if let Err(error) = open_path(path.clone()).await {
                private_files::discard(path).await;
                return Err(Message::Unavailable(error));
            }
            record_use(self.store, data.source);
            Ok(())
        });
        if let Some(open) = open {
            self.owner.run(|| {
                spawn(open);
            });
        }
    }
}

pub(super) async fn policy(
    extensions: Extensions,
    message: MessageId,
    data: &AttachmentData,
    action: AttachmentAction,
) -> Result<PolicyDecision, Message> {
    let report = data.inspect(extensions, message, action, false).await?;
    Ok(evaluate_action(&report, action))
}

async fn confirm_open() -> Result<bool, Message> {
    ui::confirm_destructive(
        nsh_core::t!("mail.reader.attachment_security_confirm_title"),
        "mail.reader.attachment_security_confirm_body",
        "mail.reader.attachment_security_confirm_action",
    )
    .await
}

/// Writes a file taken out of mail to the place the person chose.
fn save_as(dest: &Path, bytes: &[u8]) -> Result<(), Message> {
    write_file(dest, bytes)?;
    quarantine::mark(dest);
    Ok(())
}

pub(super) fn attachment_filename(attachment: &Attachment) -> String {
    sanitize_filename(
        attachment.name.as_deref(),
        &nsh_core::t!("mail.reader.attachment_unnamed"),
    )
    .name
}

pub(super) async fn confirm_save(name: &str, count: usize) -> Result<bool, Message> {
    let title = if count == 1 {
        nsh_core::t!("mail.reader.attachment_security_save_title", name = name)
    } else {
        nsh_core::t!("mail.reader.attachment_security_save_many", count = count)
    };
    ui::confirm_destructive(
        title,
        "mail.reader.attachment_security_save_body",
        "mail.reader.attachment_security_save_action",
    )
    .await
}

/// Budget for a single disk component, including the collision suffix.
/// Only generated names come here. A path chosen in Save As is used as is.
fn automatic_name(name: &str, index: u32) -> String {
    const LIMIT: usize = 255;
    if index == 0 && name.len() <= LIMIT {
        return name.to_owned();
    }
    let suffix = if index == 0 {
        String::new()
    } else {
        format!(" ({index})")
    };
    let (stem, extension) = name
        .rfind('.')
        .filter(|&at| at > 0 && at + 1 < name.len())
        .map_or((name, ""), |at| name.split_at(at));
    // Never shorten a pathological extension into a different file type.
    let extension = if extension.len() + suffix.len() < LIMIT {
        extension
    } else {
        ".bin"
    };
    let room = LIMIT - suffix.len() - extension.len();
    if stem.len() <= room {
        return format!("{stem}{suffix}{extension}");
    }
    // The marker also keeps a truncated stem from ending in a dot/space
    // or turning into a reserved device name on Windows.
    let (head, _) = stem.split_at(stem.floor_char_boundary(room - 1));
    format!("{head}~{suffix}{extension}")
}

/// Reserve the name atomically. A collision must never replace another file
/// (including one already counted as saved).
fn write_unique(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::Write;

    // Validate here as well as sanitizing MIME names.
    if !private_files::is_file_name(name) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }

    for index in 0_u32..=u32::MAX {
        let path = dir.join(automatic_name(name, index));
        match std::fs::File::create_new(&path) {
            Ok(mut file) => {
                if let Err(error) = file.write_all(bytes) {
                    drop(file);
                    if let Err(cleanup) = std::fs::remove_file(&path) {
                        log::warn!("Failed to remove incomplete attachment: {cleanup}");
                    }
                    return Err(error);
                }
                quarantine::mark(&path);
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(std::io::ErrorKind::AlreadyExists.into())
}

impl AttachmentData {
    pub(super) fn save(
        self,
        dir: &Path,
        name: &str,
    ) -> std::io::Result<(PathBuf, Option<AttachmentRef>)> {
        let path = write_unique(dir, name, &self.bytes)?;
        Ok((path, self.source))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use fluxmail_proto::AttachmentLocation;

    use super::*;

    #[test]
    fn exporting_duplicate_names_never_replaces_an_existing_file() {
        let folder = tempfile::tempdir().unwrap();
        let dir = folder.path();
        std::fs::write(dir.join("report.csv"), b"existing").unwrap();
        let first = write_unique(dir, "report.csv", b"first").unwrap();
        let second = write_unique(dir, "report.csv", b"second").unwrap();
        assert_eq!(std::fs::read(dir.join("report.csv")).unwrap(), b"existing");
        assert_eq!(std::fs::read(first).unwrap(), b"first");
        assert_eq!(std::fs::read(second).unwrap(), b"second");
        assert!(write_unique(dir, "../report.csv", b"escape").is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn what_is_saved_out_of_mail_is_quarantined() {
        let folder = tempfile::tempdir().unwrap();
        let chosen = folder.path().join("chosen.command");
        save_as(&chosen, b"#!/bin/sh\n").unwrap();
        let beside = write_unique(folder.path(), "beside.command", b"#!/bin/sh\n").unwrap();
        for path in [chosen, beside] {
            let mark = xattr::get(&path, "com.apple.quarantine").unwrap();
            assert!(mark.is_some(), "{}", path.display());
        }
    }

    #[test]
    fn automatic_names_leave_room_for_unicode_and_collision_numbers() {
        let folder = tempfile::tempdir().unwrap();
        for name in [
            format!("{}.pdf", "a".repeat(251)),
            format!("{}.pdf", "发票".repeat(70)),
        ] {
            let first = write_unique(folder.path(), &name, b"original").unwrap();
            let second = write_unique(folder.path(), &name, b"second").unwrap();
            assert_eq!(std::fs::read(&first).unwrap(), b"original");
            assert_eq!(std::fs::read(&second).unwrap(), b"second");
            assert!(
                second
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .ends_with(" (1).pdf")
            );
            assert_eq!(
                first.file_name().unwrap(),
                automatic_name(&name, 0).as_str()
            );
            for index in [0, 1, 10, u32::MAX] {
                let candidate = automatic_name(&name, index);
                assert!(candidate.len() <= 255);
                assert!(candidate.ends_with(".pdf"));
                assert!(private_files::is_file_name(&candidate));
            }
        }
        let extension = format!("note.{}", "x".repeat(300));
        assert_eq!(automatic_name(&extension, 1), "note (1).bin");
        assert_eq!(automatic_name("note.tar.gz", 2), "note.tar (2).gz");
        assert_eq!(automatic_name("invoice", 2), "invoice (2)");
    }

    #[test]
    fn save_as_replaces_the_file_it_names_and_leaves_nothing_beside_it() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("report.csv");
        std::fs::write(&path, b"a much longer old report").unwrap();
        write_file(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        // A folder of that name cannot be replaced by a file.
        let taken = folder.path().join("taken");
        std::fs::create_dir(&taken).unwrap();
        std::fs::write(taken.join("inside"), b"kept").unwrap();
        assert!(write_file(&taken, b"new").is_err());
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn save_as_keeps_the_permissions_and_links_of_the_file_it_replaces() {
        use std::{
            fs::Permissions,
            os::unix::fs::{PermissionsExt, symlink},
        };

        let folder = tempfile::tempdir().unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let real = folder.path().join("real.csv");
        std::fs::write(&real, b"old").unwrap();
        std::fs::set_permissions(&real, Permissions::from_mode(0o600)).unwrap();
        let link = folder.path().join("link.csv");
        symlink("real.csv", &link).unwrap();
        write_file(&link, b"new").unwrap();
        assert!(link.is_symlink());
        assert_eq!(std::fs::read(&real).unwrap(), b"new");
        assert_eq!(mode(&real), 0o600);

        // A link may name a file that is still to come.
        let ahead = folder.path().join("ahead.csv");
        symlink("later.csv", &ahead).unwrap();
        write_file(&ahead, b"first").unwrap();
        assert!(ahead.is_symlink());
        assert_eq!(
            std::fs::read(folder.path().join("later.csv")).unwrap(),
            b"first"
        );

        std::fs::set_permissions(&real, Permissions::from_mode(0o400)).unwrap();
        assert!(write_file(&real, b"newer").is_err());
        assert_eq!(std::fs::read(&real).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 4);
    }

    #[cfg(unix)]
    #[test]
    fn save_as_refuses_a_pipe_instead_of_waiting_for_its_reader() {
        use std::os::unix::fs::FileTypeExt;

        let folder = tempfile::tempdir().unwrap();
        let pipe = folder.path().join("pipe");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        assert!(write_file(&pipe, b"new").is_err());
        let kind = std::fs::symlink_metadata(&pipe).unwrap().file_type();
        assert!(kind.is_fifo());
    }

    #[test]
    fn save_as_leaves_the_unfinished_file_of_another_save_alone() {
        let folder = tempfile::tempdir().unwrap();
        let left: Vec<_> = (0..64)
            .map(|n| {
                let name = format!(".fluxmail-{}-{n}.partial", std::process::id());
                folder.path().join(name)
            })
            .collect();
        for path in &left {
            std::fs::write(path, b"other").unwrap();
        }
        let path = folder.path().join("report.csv");
        write_file(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        for path in &left {
            assert_eq!(std::fs::read(path).unwrap(), b"other");
        }
    }

    #[test]
    fn only_successful_exports_return_history_sources() {
        let dir = tempfile::tempdir().unwrap();
        let export = |id: &str| {
            let attachment = Attachment {
                part: PartId(id.into()),
                name: None,
                mime_type: "text/plain".into(),
                size: 1,
                content_id: None,
                inline: false,
                location: AttachmentLocation::Cached,
            };
            AttachmentData::from_part(
                MessageId::new(1),
                Some(42),
                attachment,
                Arc::new(vec![1]),
                false,
            )
        };
        let used: Vec<_> = [("1", "a.txt"), ("2", "../b.txt"), ("secure:3", "c.txt")]
            .into_iter()
            .filter_map(|(id, name)| export(id).save(dir.path(), name).ok()?.1)
            .collect();
        assert_eq!(
            used,
            [AttachmentRef {
                message: MessageId::new(1),
                generation: 42,
                part: PartId("1".into()),
            }]
        );
        assert_eq!(std::fs::read(dir.path().join("c.txt")).unwrap(), [1]);
    }
}
