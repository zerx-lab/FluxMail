//! Attachment directory metadata. File data is fetched separately, never in a result page.
use serde::{Deserialize, Serialize};

use crate::{AccountId, Attachment, AttachmentGroup, MessageId, MessageSummary, PartId};

/// Maximum payload of one sequential staging write (before JSON base64).
pub const ATTACHMENT_CHUNK_BYTES: usize = 256 * 1024;

/// A summary of the actual sealed copy, never a digest supplied by the client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedProbe {
    pub size: u64,
    /// The first 512 bytes, or the entire file when shorter.
    pub prefix: crate::Bytes,
    /// Lowercase hexadecimal SHA-256 of the entire file.
    pub sha256: String,
}

/// Only source changes require an index scan. All other changes invalidate
/// result pages, including pages outside the account which caused eviction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentChange {
    Catalog,
    Availability,
    Retention,
    RecentUsage,
    /// Older engines did not distinguish retention from recent use.
    Results,
}

/// A specific file in the MIME tree shown to the user. Part numbers alone
/// can be reused after a local message is replaced.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AttachmentRef {
    pub message: MessageId,
    pub generation: u64,
    pub part: PartId,
}

/// A comparison is a bounded, local operation. No file content or hashes
/// are returned. The first item of a group is first in the requested order.
pub const MAX_COMPARE_FILES: usize = 128;
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentComparison {
    /// Only groups containing at least two byte-for-byte identical files.
    pub identical: Vec<Vec<AttachmentRef>>,
    /// Remote, stale or over the local read budget. Never assume these match.
    pub unverified: Vec<AttachmentRef>,
}

/// One explicitly selected part for a local search. Never opens a server
/// connection, decrypts protected mail or adds a file to recent history.
/// No payload if stale, unavailable or over the read budget.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalAttachmentPreview {
    pub data: Option<crate::Bytes>,
    /// The first part read from a MIME source pays for it even if decoding
    /// fails. Later siblings sharing that read have zero additional cost.
    pub inspected: u64,
}

impl LocalAttachmentPreview {
    pub const MAX_BYTES: u64 = 8 * 1024 * 1024;
    pub const BATCH_BYTES: u64 = 128 * 1024 * 1024;
    pub const MAX_FILES: usize = 128;
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentCategory {
    #[default]
    All,
    Document,
    Image,
    Archive,
    Other,
}

impl AttachmentCategory {
    /// Stable storage code, independent of the position of a variant.
    pub const fn code(self) -> i64 {
        match self {
            Self::All => 0,
            Self::Document => 1,
            Self::Image => 2,
            Self::Archive => 3,
            Self::Other => 4,
        }
    }
}

impl Attachment {
    pub fn category(&self) -> AttachmentCategory {
        match attachment_kind(self) {
            AttachmentKind::Pdf
            | AttachmentKind::Document
            | AttachmentKind::Text
            | AttachmentKind::Spreadsheet => AttachmentCategory::Document,
            AttachmentKind::Image => AttachmentCategory::Image,
            AttachmentKind::Archive => AttachmentCategory::Archive,
            _ => AttachmentCategory::Other,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentOrder {
    #[default]
    Newest,
    Oldest,
    Largest,
    Smallest,
}

#[derive(derive_more::Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AttachmentFilter {
    pub account: Option<AccountId>,
    /// Restrict the catalog to this stored message, applying all other
    /// predicates to its files. Archived stand-ins are not stored messages.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<MessageId>,
    /// Each term must occur in the message context or in the same filename.
    #[debug(skip)]
    pub query: String,
    pub kind: AttachmentCategory,
    pub sent: Option<bool>,
    /// Inclusive UTC seconds, converted by the client from its local calendar.
    pub dates: Option<(i64, i64)>,
    pub sort: AttachmentOrder,
    /// Case-insensitive filename suffix without the leading dot.
    #[debug(skip)]
    pub extension: Option<String>,
    /// Inclusive decoded-byte bounds on each matching file.
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    #[debug(skip)]
    pub from: Option<String>,
    /// Searches To and Cc, not the sender.
    #[debug(skip)]
    pub to: Option<String>,
    pub local_only: bool,
    /// Only successfully used files, newest use first, grouped by message.
    pub recent: bool,
}

impl AttachmentFilter {
    pub fn context(message: &MessageSummary) -> String {
        Self::context_of(
            &message.subject,
            message.from.iter().chain(&message.to).chain(&message.cc),
        )
    }

    /// The text every search term may occur in, folded.
    pub fn context_of<'a>(
        subject: &str,
        people: impl Iterator<Item = &'a crate::Correspondent>,
    ) -> String {
        let mut context = subject.to_lowercase();
        for contact in people {
            for value in contact.name.iter().chain(std::iter::once(&contact.address)) {
                context.push(' ');
                context.push_str(&value.to_lowercase());
            }
        }
        context
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentProgress {
    /// Last message scanned if there is more to scan, even if nothing was found.
    pub next: Option<MessageId>,
    /// Unresolved candidates in this batch; indexed partial groups are counted separately.
    pub unavailable: u32,
    /// Candidates of this batch whose files are known now, if they hold any.
    #[serde(default)]
    pub listed: u32,
    /// Accounts for which subsequent pages should use local metadata only.
    pub cached_only: Vec<AccountId>,
}

/// A message that is only on its server, as the archive of old files knows
/// it. It gets a [`MessageId`] when it is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ArchivedId(pub i64);

impl ArchivedId {
    /// The id its group has among [`AttachmentResults`]: negative, as no
    /// stored message's is. It names nothing else, and nothing can be read
    /// by it before [`Query::OpenArchived`](crate::Query::OpenArchived).
    pub const fn stand_in(self) -> MessageId {
        MessageId::new(self.0.saturating_neg())
    }

    /// The archived message `id` stands for, if it is no stored one's.
    pub const fn of(id: MessageId) -> Option<Self> {
        if id.get() < 0 {
            Some(Self(id.get().saturating_neg()))
        } else {
            None
        }
    }
}

/// Whether there is more old mail to look through for files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveState {
    /// The account's server cannot be looked through this way.
    #[default]
    Unsupported,
    /// Another batch finds more, or goes further back.
    Partial,
    /// Folders have to be synced before they can be looked through.
    Waiting,
    /// The account holds as much as is kept of old mail.
    Full,
    /// Every folder was looked through to its oldest message.
    Complete,
}

/// How far the mail of an account that is only on its server was looked
/// through for files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveProgress {
    pub state: ArchiveState,
    pub examined: u32,
    /// Of the folders a look has begun in.
    pub total: u32,
    /// Messages with files the server did not tell.
    pub missed: u32,
    /// Messages found to hold files.
    pub found: u32,
    /// The date of the oldest message examined, in UTC seconds.
    pub oldest: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentMatch {
    /// Identifies the MIME source, independently of cache writes and eviction.
    pub generation: u64,
    /// All siblings in MIME order, including those hidden by the filter. The
    /// message may be one that is only on its server: see [`ArchivedId::of`].
    pub group: AttachmentGroup,
    pub matched: Vec<PartId>,
    /// Includes retained siblings hidden by the current filter.
    #[serde(default)]
    pub retained: Vec<PartId>,
    pub sent: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentResults {
    pub groups: Vec<AttachmentMatch>,
    /// Number of matching files across all pages, not including hidden siblings.
    pub total: u32,
    /// Group offset valid only for this filter and revision.
    pub next: Option<u32>,
    pub incomplete: u32,
    pub revision: u64,
}

/// Coarse visual category for an attachment card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentKind {
    Pdf,
    Image,
    Video,
    Audio,
    Spreadsheet,
    Document,
    Archive,
    Email,
    Calendar,
    Text,
    Other,
}

/// Categorizes an attachment by MIME type and filename extension.
pub fn attachment_kind(attachment: &Attachment) -> AttachmentKind {
    if let Some(ext) = attachment
        .name
        .as_deref()
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, ext)| ext.to_ascii_lowercase())
    {
        let by_ext = match ext.as_str() {
            "pdf" => Some(AttachmentKind::Pdf),
            "ofd" | "doc" | "docx" | "docm" | "dot" | "odt" | "rtf" | "wps" | "pages" | "ppt"
            | "pptx" | "pptm" | "pps" | "dps" | "key" | "epub" => Some(AttachmentKind::Document),
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "heic" | "heif" | "avif"
            | "tif" | "tiff" | "ico" => Some(AttachmentKind::Image),
            "mp4" | "m4v" | "mov" | "webm" | "mkv" | "avi" => Some(AttachmentKind::Video),
            "mp3" | "m4a" | "aac" | "wav" | "ogg" | "flac" | "opus" => Some(AttachmentKind::Audio),
            "csv" | "tsv" | "xls" | "xlsx" | "xlsm" | "xlsb" | "xlt" | "ods" | "et" | "numbers" => {
                Some(AttachmentKind::Spreadsheet)
            }
            "zip" | "tar" | "gz" | "tgz" | "7z" | "rar" | "bz2" | "xz" => {
                Some(AttachmentKind::Archive)
            }
            "eml" => Some(AttachmentKind::Email),
            "ics" => Some(AttachmentKind::Calendar),
            "txt" | "md" | "markdown" | "json" | "xml" | "yaml" | "yml" | "toml" | "rs" | "py"
            | "js" | "ts" | "tsx" | "jsx" | "go" | "java" | "swift" | "c" | "cpp" | "diff"
            | "patch" | "log" | "html" | "htm" | "vcf" => Some(AttachmentKind::Text),
            _ => None,
        };
        if let Some(kind) = by_ext {
            return kind;
        }
    }
    let mime = attachment.mime_type.to_ascii_lowercase();
    if mime == "application/pdf" {
        return AttachmentKind::Pdf;
    }
    if mime == "application/ofd" {
        return AttachmentKind::Document;
    }
    if mime.starts_with("image/") {
        return AttachmentKind::Image;
    }
    if mime.starts_with("video/") {
        return AttachmentKind::Video;
    }
    if mime.starts_with("audio/") {
        return AttachmentKind::Audio;
    }
    if matches!(mime.as_str(), "message/rfc822" | "message/global") {
        return AttachmentKind::Email;
    }
    if matches!(mime.as_str(), "text/calendar" | "application/ics") {
        return AttachmentKind::Calendar;
    }
    if matches!(
        mime.as_str(),
        "text/csv"
            | "text/tab-separated-values"
            | "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
            | "application/vnd.ms-excel"
            | "application/vnd.ms-excel.sheet.macroenabled.12"
            | "application/vnd.ms-excel.sheet.binary.macroenabled.12"
            | "application/vnd.apple.numbers"
            | "application/x-iwork-numbers-sffnumbers"
            | "application/vnd.oasis.opendocument.spreadsheet"
    ) {
        return AttachmentKind::Spreadsheet;
    }
    if matches!(
        mime.as_str(),
        "application/msword"
            | "application/rtf"
            | "text/rtf"
            | "application/vnd.ms-powerpoint"
            | "application/vnd.apple.pages"
            | "application/vnd.apple.keynote"
            | "application/x-iwork-pages-sffpages"
            | "application/x-iwork-keynote-sffkey"
            | "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            | "application/vnd.ms-word.document.macroenabled.12"
            | "application/vnd.oasis.opendocument.text"
            | "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            | "application/epub+zip"
    ) {
        return AttachmentKind::Document;
    }
    if matches!(
        mime.as_str(),
        "application/zip"
            | "application/x-zip-compressed"
            | "application/gzip"
            | "application/x-tar"
            | "application/x-7z-compressed"
            | "application/vnd.rar"
            | "application/x-rar-compressed"
    ) {
        return AttachmentKind::Archive;
    }
    if mime.starts_with("text/")
        || matches!(
            mime.as_str(),
            "application/json" | "application/xml" | "application/javascript"
        )
    {
        return AttachmentKind::Text;
    }
    AttachmentKind::Other
}

#[cfg(test)]
mod tests {
    use super::{AttachmentKind, attachment_kind};
    use crate::{Attachment, AttachmentLocation, PartId};

    fn kind(name: Option<&str>, mime_type: &str) -> AttachmentKind {
        attachment_kind(&Attachment {
            part: PartId("1".to_owned()),
            name: name.map(str::to_owned),
            mime_type: mime_type.to_owned(),
            size: 1,
            content_id: None,
            inline: false,
            location: AttachmentLocation::Remote,
        })
    }

    #[test]
    fn older_office_and_iwork_files_have_a_kind_by_name_and_by_type() {
        let documents = [
            "doc", "dot", "rtf", "wps", "ppt", "pps", "dps", "key", "pages",
        ];
        let sheets = ["xls", "xlsb", "xlt", "et", "numbers"];
        for (extensions, expected) in [
            (documents.as_slice(), AttachmentKind::Document),
            (sheets.as_slice(), AttachmentKind::Spreadsheet),
        ] {
            for extension in extensions {
                let name = format!("Report.{}", extension.to_uppercase());
                let found = kind(Some(&name), "application/octet-stream");
                assert_eq!(found, expected, "{name}");
            }
        }
        for (mime_type, expected) in [
            ("application/msword", AttachmentKind::Document),
            ("application/rtf", AttachmentKind::Document),
            ("text/rtf", AttachmentKind::Document),
            ("application/vnd.ms-powerpoint", AttachmentKind::Document),
            ("application/vnd.apple.pages", AttachmentKind::Document),
            ("application/vnd.apple.keynote", AttachmentKind::Document),
            ("application/vnd.ms-excel", AttachmentKind::Spreadsheet),
            ("application/vnd.apple.numbers", AttachmentKind::Spreadsheet),
            ("message/rfc822", AttachmentKind::Email),
            ("message/global", AttachmentKind::Email),
        ] {
            assert_eq!(kind(None, mime_type), expected, "{mime_type}");
        }
    }
}
