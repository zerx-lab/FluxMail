//! Single-file actions and the policy and disk operations shared with batches.

use std::path::{Path, PathBuf};

use fluxmail_proto::{Attachment, AttachmentAction, AttachmentRef, MessageId, PartId};
use nsh_core::element::{blocking, open_path, pick_save_path};
use nsh_core::file_dialog::SaveDialog;
use nsh_core::prelude::{spawn, untracked};

use super::{AttachmentActions, AttachmentData, AttachmentSource, history_source, record_use};
use crate::attachment_security::{PolicyDecision, evaluate_action};
use crate::extensions::Extensions;
use crate::mail_security::sanitize_filename;
use crate::store::{Message, write_file};
use crate::ui::{self, reader as styled};

impl AttachmentActions {
    /// Runs `action` on one file. Others go on beside it.
    fn run(
        self,
        message: MessageId,
        part: PartId,
        action: impl Future<Output = Result<(), Message>> + 'static,
    ) {
        if untracked(|| self.busy(message, &part)) {
            return;
        }
        let file = (message, part);
        self.busy.update(|busy| {
            busy.insert(file.clone());
        });
        self.owner.run(|| {
            spawn(async move {
                if let Err(error) = action.await {
                    self.store.report("notifications.attachment", error);
                }
                self.busy.update(|busy| {
                    busy.remove(&file);
                });
            });
        });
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
                Ok(AttachmentData {
                    source: history_source(message, self.generation, &attachment),
                    attachment,
                    bytes,
                })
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
        self.run(message, part, async move {
            // Bind the original before the system dialog can outlive its source.
            let actions = self.bind_source(message, &source).await?;
            let name = attachment_filename(source.attachment());
            let Some(dest) = pick_save_path(SaveDialog::new().file_name(&name))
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
            // The system dialog already asked about replacing a file there.
            blocking(move || write_file(&dest, &data.bytes))
                .await
                .map_err(|e| Message::Internal(e.to_string()))??;
            record_use(self.store, data.source);
            self.store.notifications().done(nsh_core::t!(
                "mail.reader.attachment_saved",
                name = saved_name
            ));
            Ok(())
        });
    }

    pub(super) fn open_external(self, message: MessageId, source: AttachmentSource) {
        if !styled::can_open_files() {
            return;
        }
        let part = source.attachment().part.clone();
        self.run(message, part, async move {
            let actions = self.bind_source(message, &source).await?;
            let data = actions.load(message, source).await?;
            match policy(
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
                    if !ui::confirm_destructive(
                        nsh_core::t!("mail.reader.attachment_security_confirm_title"),
                        "mail.reader.attachment_security_confirm_body",
                        "mail.reader.attachment_security_confirm_action",
                    )
                    .await?
                    {
                        return Ok(());
                    }
                }
                PolicyDecision::Allow | PolicyDecision::Warn => {}
            }
            let file_name = attachment_filename(&data.attachment);
            let path = blocking(move || {
                let dir = std::env::temp_dir()
                    .join("fluxmail-attachments")
                    .join(format!("msg-{}", message.get()));
                std::fs::create_dir_all(&dir)?;
                write_unique(&dir, &file_name, &data.bytes)
            })
            .await
            .map_err(|e| Message::Internal(e.to_string()))?
            .map_err(|e| Message::Unavailable(e.to_string()))?;
            open_path(path).await.map_err(Message::Unavailable)
        });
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

/// Reserve the name atomically. A collision must never replace another file
/// (including one already counted as saved).
fn write_unique(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::Write;

    // Neither a path prefix nor a Windows alternate data stream is a file
    // in the chosen directory. Validate here as well as sanitizing MIME names.
    if Path::new(name).file_name() != Some(std::ffi::OsStr::new(name))
        || (cfg!(windows) && name.contains(':'))
    {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }

    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() => (s, Some(e)),
        _ => (name, None),
    };
    let mut path = dir.join(name);
    for index in 1_u32..=u32::MAX {
        match std::fs::File::create_new(&path) {
            Ok(mut file) => {
                if let Err(error) = file.write_all(bytes) {
                    drop(file);
                    if let Err(cleanup) = std::fs::remove_file(&path) {
                        log::warn!("Failed to remove incomplete attachment: {cleanup}");
                    }
                    return Err(error);
                }
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                path.set_file_name(match ext {
                    Some(ext) => format!("{stem} ({index}).{ext}"),
                    None => format!("{stem} ({index})"),
                });
            }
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
            AttachmentData {
                source: history_source(MessageId::new(1), Some(42), &attachment),
                attachment,
                bytes: Arc::new(vec![1]),
            }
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
