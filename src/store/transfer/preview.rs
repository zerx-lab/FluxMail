//! Browse only local headers. Keep the file picker's lease, offsets and
//! digest of each original, not a second copy of a large archive. Re-read
//! only the selected bytes and verify the entire selection before importing.
use std::{
    collections::HashSet,
    fs,
    io::{Read, Seek, SeekFrom},
    ops::Range,
    sync::Arc,
};

use fluxmail_proto::{
    Bytes, ImportDestination, MailImportSource, MailboxId, MessageFormat, ReviewedMail,
    ServerSettings, TransferMailbox,
};
use mail_parser::MessageParser;
use nsh_core::{platform::Os, prelude::*};
use sha2::{Digest, Sha256};

use super::{
    ImportFailure, Message, PickedFile, Store, TransferJob, TransferOutcome, files, message,
};
use crate::mail_security::clean_invisible_text;

const INVALID: Message = Message::Label("data.import.not_mbox");
const LARGE: Message = Message::Label("data.preview.limit");
const SELECTION: Message = Message::Label("data.preview.selection_limit");
const STALE: Message = Message::Label("data.preview.changed");
const RETIRED: Message = Message::Label("data.mail.selection.changed");
const MOBILE_BYTES: usize = 64 * 1024 * 1024;
const HEADER_BYTES: usize = 512 * 1024;

pub(crate) struct Row {
    pub subject: String,
    pub date: Option<i64>,
    pub participants: String,
    pub file: usize,
    format: MessageFormat,
    range: Range<usize>,
    digest: [u8; 32],
}

impl Row {
    pub fn size(&self) -> usize {
        self.range.len()
    }
}

/// A row digest protects its selected bytes, but not the end of the
/// original file. An unfinished EML or the last message in a growing mbox
/// can have exactly the same prefix when the user confirms the selection.
struct SourceFile {
    pick: PickedFile,
    len: u64,
    modified: Option<std::time::SystemTime>,
}

impl SourceFile {
    fn verify(&self, metadata: std::io::Result<fs::Metadata>) -> Result<(), Message> {
        let metadata = metadata.map_err(|_| STALE)?;
        if !metadata.is_file()
            || metadata.len() != self.len
            || metadata.modified().ok() != self.modified
        {
            return Err(STALE);
        }
        Ok(())
    }

    fn current(&self) -> Result<(), Message> {
        self.verify(fs::symlink_metadata(self.pick.path()))
    }

    fn open(&self) -> Result<fs::File, Message> {
        self.current()?;
        let handle = fs::File::open(self.pick.path()).map_err(|_| STALE)?;
        self.verify(handle.metadata())?;
        Ok(handle)
    }
}

pub(crate) struct Archive {
    files: Vec<SourceFile>,
    pub rows: Vec<Row>,
    pub cap: usize,
}
impl PartialEq for Archive {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

fn single_line(value: &str) -> String {
    clean_invisible_text(value)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn row(
    file: usize,
    format: MessageFormat,
    source: &[u8],
    range: Range<usize>,
) -> Result<Row, Message> {
    let raw = source.get(range.clone()).ok_or(INVALID)?;
    let data = match format {
        MessageFormat::Mbox => {
            let i = raw.iter().position(|b| *b == b'\n').ok_or(INVALID)?;
            raw.get(i + 1..).ok_or(INVALID)?
        }
        MessageFormat::Eml => files::mail_bytes(raw),
    };
    // parse_headers does not decode bodies. A pathological unbounded header
    // must not look like a successful, empty filter.
    let block = data.get(..HEADER_BYTES).unwrap_or(data);
    if block.len() < data.len()
        && !block.windows(2).any(|w| w == b"\n\n")
        && !block.windows(4).any(|w| w == b"\r\n\r\n")
    {
        return Err(LARGE);
    }
    let headers = MessageParser::default()
        .parse_headers(block)
        .ok_or(INVALID)?;
    let date = headers
        .date()
        .filter(|date| date.is_valid())
        .map(|date| date.to_timestamp());
    let subject = single_line(headers.subject().unwrap_or_default());
    let mut people = Vec::new();
    for list in headers
        .from()
        .into_iter()
        .chain(headers.all_to())
        .chain(headers.all_cc())
    {
        for person in list.mailboxes() {
            let address = single_line(person.address().unwrap_or_default());
            let name = single_line(person.name().unwrap_or_default());
            if name.is_empty() {
                people.push(address);
            } else {
                people.push(format!("{name} <{address}>"));
            }
        }
    }
    let participants = people.join(" · ");
    Ok(Row {
        subject,
        date,
        participants,
        file,
        format,
        range,
        digest: Sha256::digest(raw).into(),
    })
}

fn read(files: Vec<PickedFile>, mobile: bool) -> Result<Arc<Archive>, Message> {
    let mut rows = Vec::new();
    let cap = if mobile {
        MOBILE_BYTES
    } else {
        ReviewedMail::MAX_TOTAL_BYTES
    };
    let mut labels = 0_usize;
    let mut reviewed = Vec::with_capacity(files.len());
    for (file, pick) in files.into_iter().enumerate() {
        let metadata = fs::symlink_metadata(pick.path()).map_err(files::failed)?;
        if mobile && metadata.len() > u64::try_from(cap).map_err(|_| LARGE)? {
            return Err(LARGE);
        }
        let source = files::read_mail(pick.path())?;
        let data = &source.data.0;
        let original = SourceFile {
            pick,
            len: metadata.len(),
            modified: metadata.modified().ok(),
        };
        if u64::try_from(data.len()).ok() != Some(original.len) {
            return Err(STALE);
        }
        original.current()?;
        reviewed.push(original);
        let mut add = |range| {
            if rows.len() >= ReviewedMail::MAX_MESSAGES {
                return Err(LARGE);
            }
            let entry = row(file, source.format, data, range)?;
            labels = labels
                .saturating_add(entry.subject.len())
                .saturating_add(entry.participants.len());
            if labels > cap / 2 {
                return Err(LARGE);
            }
            rows.push(entry);
            Ok(())
        };
        match source.format {
            MessageFormat::Eml => add(0..data.len())?,
            MessageFormat::Mbox => {
                let bytes = files::mail_bytes(data);
                let offset = data.len() - bytes.len();
                let mut start = None;
                files::walk_mbox(bytes, |at| {
                    if let Some(first) = start.replace(at + offset) {
                        add(first..at + offset)?;
                    }
                    Ok(())
                })?;
                add(start.ok_or(INVALID)?..data.len())?;
            }
        }
    }
    if rows.is_empty() {
        return Err(INVALID);
    }
    Ok(Arc::new(Archive {
        files: reviewed,
        rows,
        cap,
    }))
}

pub(crate) async fn scan(files: Vec<PickedFile>) -> Result<Arc<Archive>, Message> {
    let mobile = matches!(os(), Os::Ios | Os::Android);
    blocking(move || read(files, mobile))
        .await
        .map_err(|e| Message::Internal(e.to_string()))?
}

impl Archive {
    pub fn size(&self, ids: &HashSet<usize>) -> usize {
        ids.iter()
            .filter_map(|id| self.rows.get(*id))
            .fold(0_usize, |size, row| size.saturating_add(row.size()))
    }

    fn collect(&self, ids: &HashSet<usize>) -> Result<Vec<ReviewedMail>, Message> {
        if ids.is_empty() || self.size(ids) > self.cap {
            return Err(SELECTION);
        }
        let mut loaded: Option<(usize, fs::File)> = None;
        let mut sources = Vec::new();
        let mut messages = Vec::with_capacity(ids.len());
        for (i, row) in self.rows.iter().enumerate() {
            if !ids.contains(&i) {
                continue;
            }
            if loaded.as_ref().is_none_or(|(n, _)| row.file != *n) {
                let source = self.files.get(row.file).ok_or(STALE)?;
                loaded = Some((row.file, source.open()?));
                sources.push(source);
            }
            let (_, handle) = loaded.as_mut().ok_or(STALE)?;
            handle
                .seek(SeekFrom::Start(
                    u64::try_from(row.range.start).map_err(|_| STALE)?,
                ))
                .map_err(|_| STALE)?;
            let mut bytes = vec![0; row.size()];
            handle.read_exact(&mut bytes).map_err(|_| STALE)?;
            let digest: [u8; 32] = Sha256::digest(&bytes).into();
            if row.digest != digest {
                return Err(STALE);
            }
            messages.push(ReviewedMail {
                format: row.format,
                data: Bytes(bytes),
            });
        }
        if messages.len() != ids.len() {
            return Err(STALE);
        }
        // Earlier files might have changed while a later file was read.
        // Check only the files the user chose, before importing any of them.
        for source in sources {
            source.current()?;
        }
        Ok(messages)
    }
}

impl Store {
    pub(crate) fn review_destination(
        self,
        id: MailboxId,
        target: &TransferMailbox,
    ) -> Option<ImportDestination> {
        let mailbox = self.managed_folder(id).filter(|m| m.selectable)?;
        let accounts = self.accounts();
        let account = accounts.iter().find(|a| a.id == mailbox.account)?;
        let uploads = !matches!(account.settings.as_ref()?, ServerSettings::Pop3(_));
        Some(ImportDestination {
            account: account.id,
            target: target.clone(),
            mailbox: id,
            path: mailbox.path,
            role: mailbox.role,
            fingerprint: account.mailbox_fingerprint(),
            uploads,
        })
    }

    pub(crate) fn import_review(
        self,
        archive: Arc<Archive>,
        ids: HashSet<usize>,
        destination: ImportDestination,
        epoch: u64,
        name: SharedString,
    ) {
        let count = u32::try_from(ids.len()).unwrap_or(u32::MAX);
        self.run_transfer(TransferJob::Import, name.clone(), move |id| async move {
            self.update_transfer(id, |p| p.messages = Some(count));
            let messages = blocking(move || archive.collect(&ids))
                .await
                .map_err(|e| Message::Internal(e.to_string()))??;
            if self.sender_epoch(destination.account) != epoch
                || self
                    .review_destination(destination.mailbox, &destination.target)
                    .as_ref()
                    != Some(&destination)
            {
                return Err(RETIRED);
            }
            let uploads = destination.uploads;
            let report = self
                .import(
                    MailImportSource::Reviewed {
                        destination,
                        messages,
                    },
                    Vec::new(),
                )
                .await?;
            let failed = report
                .failure
                .as_ref()
                .map(|reason| ImportFailure {
                    name,
                    stored: report.stored,
                    reason: message::failure(reason),
                })
                .into_iter()
                .collect();
            // Never point retry at the original full file: that would
            // authorize importing mail the user deliberately omitted.
            Ok(Some(TransferOutcome::Imported {
                messages: report.stored,
                skipped: report.skipped,
                left_out: report.left_out,
                unconfirmed: report.unconfirmed,
                local_inbox: None,
                uploads,
                failed,
                retry: None,
            }))
        })
    }
}
