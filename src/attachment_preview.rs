//! Multi-format attachment preview parser, on-demand fetch planner, charset
//! decoder, image dimension guard, and `${cacheDir}/preview` LRU cache.

mod archives;
mod images;
mod office;
pub(crate) mod paragraphs;

use std::{
    borrow::Cow,
    collections::HashMap,
    fs,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use fluxmail_proto::{Attachment, AttachmentLocation, AttachmentThreatKind};

pub(crate) use self::archives::Codec;
use crate::{
    attachment_security::{
        MAX_ARCHIVE_ENTRIES, MAX_ARCHIVE_ENTRY_BYTES, MAX_TAR_BYTES, inspect_attachment_metadata,
        is_traversal_path, sanitize_svg, sha256_hex, sniff_magic_mime,
    },
    mail_security::{clean_invisible_text, format_file_size, sanitize_filename},
};

/// Default prefix byte budget for streaming text/code/CSV/Markdown previews.
pub(crate) const TEXT_PREFIX_BYTES: u64 = 256 * 1024;
/// Tail window requested from remote ZIP archives to read the Central Directory
/// without downloading the full archive.
pub(crate) const ZIP_TAIL_WINDOW_BYTES: u64 = 65_536;
/// Maximum disk budget for `${cacheDir}/preview` before LRU pruning (128 MiB).
const PREVIEW_CACHE_MAX_BYTES: u64 = 128 * 1024 * 1024;
/// Pixel-flood safety limits for decoded raster images.
const MAX_IMAGE_DIM: u32 = 16_384;
const MAX_IMAGE_PIXELS: u64 = 64_000_000;
/// Tabular preview caps (CSV / XLSX / ODS).
const MAX_TABLE_ROWS: usize = 1_500;
const MAX_TABLE_COLS: usize = 64;
const MAX_SHEETS: usize = 16;
/// What one cell of a table holds, as much as a spreadsheet's does.
const MAX_CELL_CHARS: usize = 32_767;
/// The text of one sheet: a workbook may name one long string in every cell.
const MAX_SHEET_TEXT_BYTES: usize = 4 * 1024 * 1024;
/// The template XML drawn for all pages of an OFD: a page may name one large
/// template any number of times.
const MAX_OFD_TEMPLATE_BYTES: usize = 16 * 1024 * 1024;
const MAX_DOC_TEXT_BYTES: usize = 512 * 1024;
const MAX_TREE_NODES: usize = 1_500;

/// High-level format bucket driving both fetch strategy and viewer selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AttachmentFormat {
    Image {
        mime: String,
    },
    Svg,
    Markdown,
    Code {
        language: String,
    },
    Json,
    Xml,
    Diff,
    Csv {
        delimiter: u8,
    },
    Spreadsheet,
    Document,
    Presentation,
    /// The binary formats Office wrote until 2007.
    LegacySpreadsheet,
    LegacyDocument,
    LegacyPresentation,
    Rtf,
    Iwork,
    OutlookMessage,
    Epub,
    Ofd,
    Archive {
        kind: ArchiveFormat,
    },
    Pdf,
    Html,
    Video {
        mime: String,
    },
    Audio {
        mime: String,
    },
    Email,
    Calendar,
    Contact,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArchiveFormat {
    Zip,
    Tar(Option<Codec>),
    /// One compressed file.
    Packed(Codec),
    SevenZip,
    Rar,
}

/// The words the parser adds to a file's own content. It runs off the UI
/// thread, where no translation can be read, so they come along.
#[derive(Debug, Clone)]
pub(crate) struct PreviewLabels {
    slides_note: String,
    slide: String,
    page: String,
    column: String,
    sheet: String,
    truncated: String,
    no_text: String,
}

impl PreviewLabels {
    /// Omit interface copy from the text searched in a local file. Generated
    /// column numbers and slide headings are not part of the document.
    pub(crate) fn for_search() -> Self {
        Self::read(|_| String::new())
    }

    /// In the language shown now.
    pub(crate) fn current() -> Self {
        Self::read(|key| nsh_core::t!(key))
    }

    fn read(text: impl Fn(&'static str) -> String) -> Self {
        Self {
            slides_note: text("mail.reader.preview.slides_note"),
            slide: text("mail.reader.preview.slide"),
            page: text("mail.reader.preview.page"),
            column: text("mail.reader.preview.column"),
            sheet: text("mail.reader.preview.sheet"),
            truncated: text("mail.reader.preview.truncated"),
            no_text: text("mail.reader.preview.no_text"),
        }
    }
}

/// `label` with its number in place.
fn numbered(label: &str, number: usize) -> String {
    label.replace("%{number}", &number.to_string())
}

/// How many bytes the reader should fetch when the user clicks an attachment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FetchStrategy {
    /// Do not fetch bytes on preview click (unsupported remote format).
    MetadataOnly,
    /// Fetch only the leading N bytes first; user can request the full file.
    PrefixRange(u64),
    /// For remote large ZIP files, try reading the trailing Central Directory
    /// first to render the file tree without downloading the entire archive.
    ZipTailRange(u64),
    /// Fetch the full part bytes.
    Full,
}

/// Decoded structured preview payload rendered by the UI dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ParsedPreview {
    ImageFile {
        uri: String,
        mime: String,
        dimensions: Option<(u32, u32)>,
    },
    ImageInline {
        bytes: Vec<u8>,
        mime: String,
        dimensions: Option<(u32, u32)>,
    },
    Svg {
        sanitized_markup: String,
    },
    Markdown {
        source: String,
        charset: String,
        truncated: Option<String>,
    },
    Code {
        source: String,
        language: String,
        charset: String,
        truncated: Option<String>,
    },
    Diff {
        patch: String,
        truncated: Option<String>,
    },
    StructuredTree {
        pretty_source: String,
        language: String,
        nodes: Vec<TreeNodeData>,
        truncated: Option<String>,
    },
    Table {
        sheets: Vec<SheetData>,
        truncated: Option<String>,
    },
    RichDocument {
        title: Option<String>,
        markdown: String,
        note: Option<String>,
    },
    Ofd {
        title: Option<String>,
        pages: Vec<OfdPagePreview>,
        summary_markdown: String,
    },
    Archive {
        entries: Vec<ArchiveEntry>,
        remote_listing_only: bool,
        truncated: bool,
    },
    Pdf {
        bytes: Vec<u8>,
        summary: PdfSummary,
    },
    Html {
        sanitized_html: String,
    },
    Video {
        uri: String,
        mime: String,
    },
    Audio {
        uri: String,
        mime: String,
    },
    Email {
        subject: String,
        from: String,
        to: String,
        date: Option<String>,
        text_body: Option<String>,
        sanitized_html: Option<String>,
        inner_attachments: Vec<String>,
    },
    Calendar {
        events: Vec<CalendarEventPreview>,
        raw_fallback: String,
    },
    Contact {
        cards: Vec<ContactCardPreview>,
        raw_fallback: String,
    },
    Unsupported {
        mime: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TreeNodeData {
    pub id: String,
    pub label: String,
    pub children: Vec<TreeNodeData>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SheetData {
    pub name: String,
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ArchiveEntry {
    pub path: String,
    pub size: u64,
    pub compressed_size: u64,
    pub is_dir: bool,
    pub encrypted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PdfSummary {
    pub version: Option<String>,
    pub page_estimate: Option<usize>,
    pub title: Option<String>,
    pub author: Option<String>,
    pub extracted_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OfdPagePreview {
    pub svg_markup: String,
    pub width_mm: u32,
    pub height_mm: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CalendarEventPreview {
    pub summary: String,
    pub start: Option<String>,
    pub end: Option<String>,
    pub location: Option<String>,
    pub organizer: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContactCardPreview {
    pub full_name: String,
    pub emails: Vec<String>,
    pub phones: Vec<String>,
    pub org: Option<String>,
    pub title: Option<String>,
}

/// Classifies an attachment using its declared MIME, filename extension, and
/// optional sniffed magic bytes.
pub(crate) fn classify_format(
    attachment: &Attachment,
    sniffed_mime: Option<&str>,
) -> AttachmentFormat {
    let declared = attachment.mime_type.to_ascii_lowercase();
    let safe = sanitize_filename(attachment.name.as_deref(), "");
    let ext = extension_of(&safe.name);

    // Never trust a spoofed extension if magic bytes reveal an executable.
    if let Some(magic) = sniffed_mime
        && matches!(
            magic,
            "application/x-dosexec" | "application/x-elf" | "application/x-mach-binary"
        )
    {
        return AttachmentFormat::Unsupported;
    }

    let sniffed_is_binary =
        sniffed_mime.is_some_and(|m| !m.starts_with("text/") && m != "image/svg+xml");
    let effective_mime = if declared.is_empty()
        || declared == "application/octet-stream"
        || (declared.starts_with("text/") && sniffed_is_binary)
    {
        sniffed_mime.unwrap_or(declared.as_str())
    } else {
        declared.as_str()
    };

    if ext.as_deref() == Some("ofd") || effective_mime == "application/ofd" {
        return AttachmentFormat::Ofd;
    }
    if effective_mime == "image/svg+xml" || matches!(ext.as_deref(), Some("svg" | "svgz")) {
        return AttachmentFormat::Svg;
    }
    if effective_mime == "application/pdf" || ext.as_deref() == Some("pdf") {
        return AttachmentFormat::Pdf;
    }
    // A saved web page is a MIME message as well.
    if matches!(
        effective_mime,
        "message/rfc822" | "multipart/related" | "application/x-mimearchive"
    ) || matches!(ext.as_deref(), Some("eml" | "mht" | "mhtml"))
    {
        return AttachmentFormat::Email;
    }
    if effective_mime == "application/vnd.ms-outlook"
        || matches!(ext.as_deref(), Some("msg" | "oft"))
    {
        return AttachmentFormat::OutlookMessage;
    }
    if matches!(effective_mime, "text/calendar" | "application/ics")
        || ext.as_deref() == Some("ics")
    {
        return AttachmentFormat::Calendar;
    }
    if matches!(effective_mime, "text/vcard" | "text/x-vcard") || ext.as_deref() == Some("vcf") {
        return AttachmentFormat::Contact;
    }
    if effective_mime == "text/html" || matches!(ext.as_deref(), Some("html" | "htm" | "xhtml")) {
        return AttachmentFormat::Html;
    }
    if matches!(ext.as_deref(), Some("md" | "markdown" | "mdx"))
        || matches!(effective_mime, "text/markdown" | "text/x-markdown")
    {
        return AttachmentFormat::Markdown;
    }
    if matches!(ext.as_deref(), Some("diff" | "patch"))
        || matches!(effective_mime, "text/x-diff" | "text/x-patch")
    {
        return AttachmentFormat::Diff;
    }
    if matches!(ext.as_deref(), Some("csv")) || effective_mime == "text/csv" {
        return AttachmentFormat::Csv { delimiter: b',' };
    }
    if matches!(ext.as_deref(), Some("tsv")) || effective_mime == "text/tab-separated-values" {
        return AttachmentFormat::Csv { delimiter: b'\t' };
    }
    if matches!(
        ext.as_deref(),
        Some("xlsx" | "xlsm" | "xltx" | "xltm" | "xlsb" | "ods" | "ots")
    ) || matches!(
        effective_mime,
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
            | "application/vnd.ms-excel.sheet.macroenabled.12"
            | "application/vnd.ms-excel.sheet.binary.macroenabled.12"
            | "application/vnd.oasis.opendocument.spreadsheet"
    ) {
        return AttachmentFormat::Spreadsheet;
    }
    if matches!(
        ext.as_deref(),
        Some("docx" | "docm" | "dotx" | "dotm" | "odt" | "ott")
    ) || matches!(
        effective_mime,
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            | "application/vnd.ms-word.document.macroenabled.12"
            | "application/vnd.oasis.opendocument.text"
    ) {
        return AttachmentFormat::Document;
    }
    if matches!(
        ext.as_deref(),
        Some("pptx" | "pptm" | "ppsx" | "ppsm" | "potx" | "potm" | "odp" | "otp")
    ) || matches!(
        effective_mime,
        "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            | "application/vnd.openxmlformats-officedocument.presentationml.slideshow"
            | "application/vnd.ms-powerpoint.presentation.macroenabled.12"
            | "application/vnd.oasis.opendocument.presentation"
    ) {
        return AttachmentFormat::Presentation;
    }
    if ext.as_deref() == Some("rtf") || matches!(effective_mime, "application/rtf" | "text/rtf") {
        return AttachmentFormat::Rtf;
    }
    if matches!(ext.as_deref(), Some("pages" | "numbers" | "key"))
        || matches!(
            effective_mime,
            "application/vnd.apple.pages"
                | "application/vnd.apple.numbers"
                | "application/vnd.apple.keynote"
        )
    {
        return AttachmentFormat::Iwork;
    }
    // `wps`, `et` and `dps` are WPS Office's names for the same formats.
    if matches!(ext.as_deref(), Some("doc" | "dot" | "wps")) {
        return AttachmentFormat::LegacyDocument;
    }
    if matches!(ext.as_deref(), Some("xls" | "xlt" | "et")) {
        return AttachmentFormat::LegacySpreadsheet;
    }
    if matches!(ext.as_deref(), Some("ppt" | "pps" | "pot" | "dps")) {
        return AttachmentFormat::LegacyPresentation;
    }
    if ext.as_deref() == Some("epub") || effective_mime == "application/epub+zip" {
        return AttachmentFormat::Epub;
    }
    if let Some(kind) = archive_format(&safe.name, ext.as_deref(), effective_mime) {
        return AttachmentFormat::Archive { kind };
    }
    if is_raster_image(effective_mime, ext.as_deref()) {
        // Any other type is the sender's own text, which would become part
        // of a `data:` URL.
        let mime = if is_raster_image(effective_mime, None) {
            effective_mime.to_owned()
        } else {
            raster_mime_from_ext(ext.as_deref()).to_owned()
        };
        return AttachmentFormat::Image { mime };
    }
    if is_video(effective_mime, ext.as_deref()) {
        let mime = if effective_mime.starts_with("video/") {
            effective_mime.to_owned()
        } else {
            video_mime_from_ext(ext.as_deref()).to_owned()
        };
        return AttachmentFormat::Video { mime };
    }
    if is_audio(effective_mime, ext.as_deref()) {
        let mime = if effective_mime.starts_with("audio/") {
            effective_mime.to_owned()
        } else {
            audio_mime_from_ext(ext.as_deref()).to_owned()
        };
        return AttachmentFormat::Audio { mime };
    }
    if matches!(
        ext.as_deref(),
        Some("json" | "geojson" | "ipynb" | "webmanifest" | "har")
    ) || matches!(
        effective_mime,
        "application/json" | "text/json" | "application/ld+json"
    ) {
        return AttachmentFormat::Json;
    }
    if matches!(
        ext.as_deref(),
        Some(
            "xml"
                | "xsd"
                | "xsl"
                | "xslt"
                | "rss"
                | "atom"
                | "kml"
                | "gpx"
                | "plist"
                | "xaml"
                | "wsdl"
        )
    ) || matches!(
        effective_mime,
        "application/xml" | "text/xml" | "application/rss+xml" | "application/atom+xml"
    ) {
        return AttachmentFormat::Xml;
    }
    if let Some(lang) = code_language_for(ext.as_deref(), effective_mime) {
        return AttachmentFormat::Code {
            language: lang.to_owned(),
        };
    }
    if effective_mime.starts_with("text/") {
        return AttachmentFormat::Code {
            language: "plaintext".to_owned(),
        };
    }
    match effective_mime {
        "application/msword" => return AttachmentFormat::LegacyDocument,
        "application/vnd.ms-excel" => return AttachmentFormat::LegacySpreadsheet,
        "application/vnd.ms-powerpoint" => return AttachmentFormat::LegacyPresentation,
        _ => {}
    }
    // Neither the name nor the declared type is known: go by the content.
    match sniffed_mime {
        Some(magic) if magic != effective_mime => classify_format(
            &Attachment {
                name: None,
                mime_type: magic.to_owned(),
                ..attachment.clone()
            },
            Some(magic),
        ),
        _ => AttachmentFormat::Unsupported,
    }
}

fn archive_format(name: &str, ext: Option<&str>, mime: &str) -> Option<ArchiveFormat> {
    let name = name.to_ascii_lowercase();
    let codec = match ext {
        Some("gz") => Some(Codec::Gzip),
        Some("bz2") => Some(Codec::Bzip2),
        Some("xz") => Some(Codec::Xz),
        Some("zst") => Some(Codec::Zstd),
        _ => None,
    };
    if let Some(codec) = codec {
        let inner = name.rsplit_once('.').map_or("", |(inner, _)| inner);
        return Some(if inner.ends_with(".tar") {
            ArchiveFormat::Tar(Some(codec))
        } else {
            ArchiveFormat::Packed(codec)
        });
    }
    Some(match (ext, mime) {
        (Some("tgz"), _) => ArchiveFormat::Tar(Some(Codec::Gzip)),
        (Some("tbz" | "tbz2"), _) => ArchiveFormat::Tar(Some(Codec::Bzip2)),
        (Some("txz"), _) => ArchiveFormat::Tar(Some(Codec::Xz)),
        (Some("tzst"), _) => ArchiveFormat::Tar(Some(Codec::Zstd)),
        (Some("tar"), _) | (_, "application/x-tar") => ArchiveFormat::Tar(None),
        (Some("7z"), _) | (_, "application/x-7z-compressed") => ArchiveFormat::SevenZip,
        (Some("rar"), _)
        | (_, "application/vnd.rar" | "application/x-rar-compressed" | "application/x-rar") => {
            ArchiveFormat::Rar
        }
        (Some("zip"), _) | (_, "application/zip" | "application/x-zip-compressed") => {
            ArchiveFormat::Zip
        }
        (_, "application/gzip" | "application/x-gzip") => ArchiveFormat::Packed(Codec::Gzip),
        (_, "application/x-bzip2") => ArchiveFormat::Packed(Codec::Bzip2),
        (_, "application/x-xz") => ArchiveFormat::Packed(Codec::Xz),
        (_, "application/zstd") => ArchiveFormat::Packed(Codec::Zstd),
        _ => return None,
    })
}

/// What `bytes` are, given what the name and type say. Reports and old
/// programs name HTML, RTF or tab-separated text after an Office format, and a
/// file of an unknown type may still be text.
fn detect_format(attachment: &Attachment, bytes: &[u8]) -> AttachmentFormat {
    use AttachmentFormat as Format;

    let sniffed = sniff_magic_mime(bytes);
    let named = classify_format(attachment, sniffed);
    let office = matches!(
        named,
        Format::LegacyDocument
            | Format::LegacySpreadsheet
            | Format::LegacyPresentation
            | Format::OutlookMessage
            | Format::Rtf
            | Format::Iwork
    );
    let modern = matches!(
        named,
        Format::Document | Format::Spreadsheet | Format::Presentation
    );
    match (sniffed, &named) {
        (Some("application/x-ole-storage"), _)
            if office || modern || named == Format::Unsupported =>
        {
            office::compound_format(bytes)
        }
        (Some("application/rtf"), _) if office || modern => Format::Rtf,
        (Some("application/pdf"), _) if office => Format::Pdf,
        (Some("text/html"), _) if office => Format::Html,
        (Some("application/zip"), Format::LegacyDocument) => Format::Document,
        (Some("application/zip"), Format::LegacySpreadsheet) => Format::Spreadsheet,
        (Some("application/zip"), Format::LegacyPresentation) => Format::Presentation,
        (Some("application/zip"), _) => named,
        (None, _) if (office || named == Format::Unsupported) && !bytes.is_empty() => {
            text_format(bytes, &named)
        }
        _ if office => Format::Unsupported,
        _ => named,
    }
}

/// How to show a file without a signature that is not what its name says.
fn text_format(bytes: &[u8], named: &AttachmentFormat) -> AttachmentFormat {
    if looks_binary(bytes) {
        return AttachmentFormat::Unsupported;
    }
    let text = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let text = text.trim_ascii_start();
    if text
        .get(..13)
        .is_some_and(|start| start.eq_ignore_ascii_case(b"MIME-Version:"))
    {
        return AttachmentFormat::Email;
    }
    if text.starts_with(b"<?xml") {
        return AttachmentFormat::Xml;
    }
    if *named == AttachmentFormat::LegacySpreadsheet {
        let first = text.split(|byte| *byte == b'\n').next().unwrap_or_default();
        let delimiter = if first.contains(&b'\t') { b'\t' } else { b',' };
        return AttachmentFormat::Csv { delimiter };
    }
    AttachmentFormat::Code {
        language: "plaintext".to_owned(),
    }
}

/// Whether `prefix`, the start of a file, is all its preview needs. Only then
/// may the rest stay on the server.
pub(crate) fn shows_from_prefix(attachment: &Attachment, prefix: &[u8]) -> bool {
    // What a compound file holds is only known from all of it.
    sniff_magic_mime(prefix) != Some("application/x-ole-storage")
        && matches!(
            detect_format(attachment, prefix),
            AttachmentFormat::Markdown
                | AttachmentFormat::Code { .. }
                | AttachmentFormat::Diff
                | AttachmentFormat::Csv { .. }
                | AttachmentFormat::Json
                | AttachmentFormat::Xml
                | AttachmentFormat::Unsupported
        )
}

/// Chooses the minimal fetch strategy for previewing `attachment`.
pub(crate) fn plan_fetch_strategy(attachment: &Attachment, force_full: bool) -> FetchStrategy {
    let format = classify_format(attachment, None);
    // A program has nothing to show. The start of any other unknown file
    // tells whether it has.
    if format == AttachmentFormat::Unsupported
        && inspect_attachment_metadata(attachment)
            .findings
            .iter()
            .any(|finding| finding.kind == AttachmentThreatKind::ExecutableOrScript)
    {
        return FetchStrategy::MetadataOnly;
    }
    if force_full {
        return FetchStrategy::Full;
    }
    match format {
        AttachmentFormat::Unsupported
        | AttachmentFormat::Markdown
        | AttachmentFormat::Code { .. }
        | AttachmentFormat::Diff
        | AttachmentFormat::Csv { .. }
        | AttachmentFormat::Json
        | AttachmentFormat::Xml => {
            if attachment.size > TEXT_PREFIX_BYTES {
                FetchStrategy::PrefixRange(TEXT_PREFIX_BYTES)
            } else {
                FetchStrategy::Full
            }
        }
        AttachmentFormat::Archive {
            kind: ArchiveFormat::Zip,
        } => {
            if attachment.location == AttachmentLocation::Remote
                && attachment.size > ZIP_TAIL_WINDOW_BYTES
            {
                FetchStrategy::ZipTailRange(ZIP_TAIL_WINDOW_BYTES)
            } else {
                FetchStrategy::Full
            }
        }
        _ => FetchStrategy::Full,
    }
}

fn svg_preview(bytes: &[u8], is_partial: bool) -> Result<ParsedPreview, String> {
    let mut unpacked = Vec::new();
    let bytes = if bytes.starts_with(&[0x1F, 0x8B]) {
        archives::unpack(bytes, Codec::Gzip)?
            .take(MAX_ARCHIVE_ENTRY_BYTES)
            .read_to_end(&mut unpacked)
            .map_err(|e| e.to_string())?;
        &unpacked
    } else {
        bytes
    };
    let (markup, _) = decode_text_bytes(bytes, is_partial);
    Ok(ParsedPreview::Svg {
        sanitized_markup: sanitize_svg(&markup)?,
    })
}

/// Whether `bytes` may be an SVG, plain or compressed. NSH goes by the
/// content of an image, not by its name, and would draw one itself.
fn may_be_svg(bytes: &[u8]) -> bool {
    let text = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    bytes.starts_with(&[0x1F, 0x8B]) || text.trim_ascii_start().starts_with(b"<")
}

/// An image as a file of the preview cache, or in memory without one.
fn image_preview(
    bytes: &[u8],
    mime: String,
    ext: &str,
    dimensions: Option<(u32, u32)>,
    cache_root: Option<&Path>,
) -> ParsedPreview {
    if let Some(root) = cache_root
        && let Ok(path) = write_preview_cache_file(root, bytes, ext)
    {
        return ParsedPreview::ImageFile {
            uri: path_to_file_uri(&path),
            mime,
            dimensions,
        };
    }
    ParsedPreview::ImageInline {
        bytes: bytes.to_vec(),
        mime,
        dimensions,
    }
}

fn pdf_preview(bytes: Vec<u8>) -> ParsedPreview {
    let summary = parse_pdf_summary(&bytes);
    ParsedPreview::Pdf { bytes, summary }
}

/// HTML that runs nothing and loads nothing but what a person follows.
fn clean_html(html: &str) -> String {
    ammonia::Builder::default()
        .url_schemes(std::collections::HashSet::from(["https", "mailto"]))
        .clean(html)
        .to_string()
}

fn has_zip_entry(bytes: &[u8], name: &str) -> bool {
    zip::ZipArchive::new(Cursor::new(bytes))
        .is_ok_and(|archive| archive.index_for_name(name).is_some())
}

/// OpenDocument files keep their content in one place, whatever their kind.
fn is_open_document(bytes: &[u8]) -> bool {
    has_zip_entry(bytes, "content.xml")
}

/// Checks image headers to reject pixel-flood bombs before UI rendering.
pub(crate) fn check_image_dimensions(bytes: &[u8]) -> Result<Option<(u32, u32)>, String> {
    let dims = sniff_image_dimensions(bytes);
    if let Some((w, h)) = dims {
        let pixels = u64::from(w).saturating_mul(u64::from(h));
        if w == 0 || h == 0 || w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM || pixels > MAX_IMAGE_PIXELS {
            return Err(format!(
                "Image dimensions ({w}x{h}) exceed safe preview limits."
            ));
        }
    }
    Ok(dims)
}

fn sniff_image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    // PNG IHDR: bytes 16..24
    if bytes.starts_with(b"\x89PNG\r\n\x1A\n") && bytes.len() >= 24 {
        let w = u32::from_be_bytes([
            *bytes.get(16)?,
            *bytes.get(17)?,
            *bytes.get(18)?,
            *bytes.get(19)?,
        ]);
        let h = u32::from_be_bytes([
            *bytes.get(20)?,
            *bytes.get(21)?,
            *bytes.get(22)?,
            *bytes.get(23)?,
        ]);
        return Some((w, h));
    }
    // GIF logical screen descriptor: bytes 6..10
    if (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) && bytes.len() >= 10 {
        let w = u16::from_le_bytes([*bytes.get(6)?, *bytes.get(7)?]);
        let h = u16::from_le_bytes([*bytes.get(8)?, *bytes.get(9)?]);
        return Some((u32::from(w), u32::from(h)));
    }
    // BMP DIB header: bytes 18..26
    if bytes.starts_with(b"BM") && bytes.len() >= 26 {
        let w = i32::from_le_bytes([
            *bytes.get(18)?,
            *bytes.get(19)?,
            *bytes.get(20)?,
            *bytes.get(21)?,
        ]);
        let h = i32::from_le_bytes([
            *bytes.get(22)?,
            *bytes.get(23)?,
            *bytes.get(24)?,
            *bytes.get(25)?,
        ]);
        return Some((w.unsigned_abs(), h.unsigned_abs()));
    }
    // JPEG SOF0/SOF2
    if bytes.starts_with(&[0xFF, 0xD8]) {
        let mut pos = 2usize;
        while pos + 9 < bytes.len() {
            if bytes.get(pos) != Some(&0xFF) {
                pos = pos.saturating_add(1);
                continue;
            }
            while bytes.get(pos) == Some(&0xFF) {
                pos = pos.saturating_add(1);
            }
            let marker = *bytes.get(pos)?;
            pos = pos.saturating_add(1);
            if matches!(marker, 0xD9 | 0xDA) {
                break;
            }
            if marker == 0x00 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
                continue;
            }
            let len = usize::from(u16::from_be_bytes([*bytes.get(pos)?, *bytes.get(pos + 1)?]));
            if matches!(marker, 0xC0..=0xC2) && pos + 7 < bytes.len() {
                let h = u16::from_be_bytes([*bytes.get(pos + 3)?, *bytes.get(pos + 4)?]);
                let w = u16::from_be_bytes([*bytes.get(pos + 5)?, *bytes.get(pos + 6)?]);
                return Some((u32::from(w), u32::from(h)));
            }
            if len < 2 {
                break;
            }
            pos = pos.checked_add(len)?;
        }
    }
    None
}

/// Decodes arbitrary text bytes with UTF-8 / UTF-16 BOM / GB18030 / Shift-JIS /
/// Windows-1252 fallback, stripping invisible spoofing characters. The start
/// of a longer file (`is_partial`) may end inside a character, which is left
/// out.
pub(crate) fn decode_text_bytes(bytes: &[u8], is_partial: bool) -> (String, &'static str) {
    let (decoded, charset) = decode_before_cleanup(bytes, is_partial);
    (clean_invisible_text(&decoded), charset)
}

/// Internal only. Inspect before sanitizing for a comparison, but never
/// render the raw decoded text in any preview or message.
fn decode_before_cleanup(bytes: &[u8], is_partial: bool) -> (Cow<'_, str>, &'static str) {
    if let Some((enc, bom_len)) = encoding_rs::Encoding::for_bom(bytes) {
        let slice = bytes.get(bom_len..).unwrap_or(bytes);
        let (decoded, _) = decode_as(enc, slice, is_partial);
        return (decoded, enc.name());
    }
    let utf8 = match std::str::from_utf8(bytes) {
        Ok(utf8) => Some(utf8),
        Err(error) if is_partial && error.error_len().is_none() => bytes
            .get(..error.valid_up_to())
            .and_then(|whole| std::str::from_utf8(whole).ok()),
        Err(_) => None,
    };
    if let Some(utf8) = utf8 {
        return (Cow::Borrowed(utf8), "UTF-8");
    }
    // Try GB18030 first (common for CJK email attachments), then Shift_JIS, else Windows-1252.
    for enc in [
        encoding_rs::GB18030,
        encoding_rs::SHIFT_JIS,
        encoding_rs::WINDOWS_1252,
    ] {
        let (decoded, had_errors) = decode_as(enc, bytes, is_partial);
        if !had_errors {
            return (decoded, enc.name());
        }
    }
    let (decoded, _, _) = encoding_rs::UTF_8.decode(bytes);
    (decoded, "UTF-8 (lossy)")
}

/// `bytes` in `encoding`, and whether some of them are no text in it. An
/// unfinished character at the end of a partial file is not such an error.
fn decode_as<'a>(
    encoding: &'static encoding_rs::Encoding,
    bytes: &'a [u8],
    is_partial: bool,
) -> (Cow<'a, str>, bool) {
    if !is_partial {
        return encoding.decode_without_bom_handling(bytes);
    }
    let mut decoder = encoding.new_decoder_without_bom_handling();
    let mut text = String::with_capacity(
        decoder
            .max_utf8_buffer_length(bytes.len())
            .unwrap_or(bytes.len()),
    );
    let (_, _, had_errors) = decoder.decode_to_string(bytes, &mut text, false);
    (Cow::Owned(text), had_errors)
}

/// Writes non-protected attachment bytes into `${cache_root}/preview/` keyed by
/// SHA-256 and prunes oldest files beyond [`PREVIEW_CACHE_MAX_BYTES`].
pub(crate) fn write_preview_cache_file(
    cache_root: &Path,
    bytes: &[u8],
    ext: &str,
) -> Result<PathBuf, String> {
    let preview_dir = cache_root.join("preview");
    fs::create_dir_all(&preview_dir).map_err(|e| e.to_string())?;
    let hash = sha256_hex(bytes);
    let clean_ext: String = ext
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(12)
        .collect();
    let filename = if clean_ext.is_empty() {
        hash
    } else {
        format!("{hash}.{clean_ext}")
    };
    let dest = preview_dir.join(filename);
    if !dest.exists() {
        let tmp = preview_dir.join(format!(
            ".tmp-{}",
            sha256_hex(dest.to_string_lossy().as_bytes())
        ));
        fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        if let Err(err) = fs::rename(&tmp, &dest) {
            fs::remove_file(&tmp).ok();
            if !dest.exists() {
                return Err(err.to_string());
            }
        }
    }
    prune_preview_cache(&preview_dir, PREVIEW_CACHE_MAX_BYTES).ok();
    Ok(dest)
}

fn prune_preview_cache(dir: &Path, max_bytes: u64) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| e.to_string())?;
    let mut files: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total: u64 = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if let Ok(meta) = entry.metadata()
            && meta.is_file()
        {
            let len = meta.len();
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            total = total.saturating_add(len);
            files.push((path, len, modified));
        }
    }
    if total <= max_bytes {
        return Ok(());
    }
    files.sort_by_key(|(_, _, mtime)| *mtime);
    for (path, len, _) in files {
        if total <= max_bytes {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
    Ok(())
}

/// Converts a local path to a `file://` URL suitable for NSH media elements.
pub(crate) fn path_to_file_uri(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let normalized = raw.replace('\\', "/");
    let mut out = String::with_capacity(normalized.len() + 16);
    if normalized.starts_with('/') {
        out.push_str("file://");
    } else {
        out.push_str("file:///");
    }
    for byte in normalized.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~' | b':') {
            out.push(char::from(*byte));
        } else {
            let hi = byte >> 4;
            let lo = byte & 0x0f;
            out.push('%');
            out.push(upper_hex_nibble(hi));
            out.push(upper_hex_nibble(lo));
        }
    }
    out
}

fn upper_hex_nibble(n: u8) -> char {
    match n {
        0..=9 => char::from(b'0' + n),
        10..=15 => char::from(b'A' + (n - 10)),
        _ => '0',
    }
}

/// Main parsing entrypoint turning fetched attachment bytes into a structured
/// [`ParsedPreview`].
///
/// `cache_root` is `None` for encrypted (`secure:`) attachments so decrypted
/// plaintext never touches the persistent preview cache on disk.
pub(crate) fn parse_attachment_preview(
    attachment: &Attachment,
    bytes: &[u8],
    is_partial: bool,
    cache_root: Option<&Path>,
    labels: &PreviewLabels,
) -> Result<ParsedPreview, String> {
    let format = detect_format(attachment, bytes);
    let safe = sanitize_filename(attachment.name.as_deref(), "attachment");
    let ext = extension_of(&safe.name).unwrap_or_default();
    let truncated_note =
        is_partial.then(|| format_file_size(u64::try_from(bytes.len()).unwrap_or(u64::MAX)));

    match format {
        AttachmentFormat::Image { .. } if may_be_svg(bytes) => svg_preview(bytes, is_partial),
        AttachmentFormat::Image { mime } => {
            if let Some(convert) = images::conversion(&mime) {
                let (png, size) = images::to_png(bytes, convert)?;
                let mime = "image/png".to_owned();
                return Ok(image_preview(&png, mime, "png", Some(size), cache_root));
            }
            let dimensions = check_image_dimensions(bytes)?;
            Ok(image_preview(bytes, mime, &ext, dimensions, cache_root))
        }
        AttachmentFormat::Svg => svg_preview(bytes, is_partial),
        AttachmentFormat::Markdown => {
            if looks_binary(bytes) {
                return Ok(ParsedPreview::Unsupported {
                    mime: attachment.mime_type.clone(),
                });
            }
            let (source, charset) = decode_text_bytes(bytes, is_partial);
            Ok(ParsedPreview::Markdown {
                source,
                charset: charset.to_owned(),
                truncated: truncated_note,
            })
        }
        AttachmentFormat::Diff => {
            if looks_binary(bytes) {
                return Ok(ParsedPreview::Unsupported {
                    mime: attachment.mime_type.clone(),
                });
            }
            let (patch, _) = decode_text_bytes(bytes, is_partial);
            Ok(ParsedPreview::Diff {
                patch,
                truncated: truncated_note,
            })
        }
        AttachmentFormat::Json => {
            if looks_binary(bytes) {
                return Ok(ParsedPreview::Unsupported {
                    mime: attachment.mime_type.clone(),
                });
            }
            let (source, _) = decode_text_bytes(bytes, is_partial);
            if !is_partial && let Ok(val) = serde_json::from_str::<serde_json::Value>(&source) {
                let pretty = serde_json::to_string_pretty(&val).unwrap_or_else(|_| source.clone());
                let mut count = 0usize;
                let nodes = json_to_tree("root", &val, &mut count);
                return Ok(ParsedPreview::StructuredTree {
                    pretty_source: pretty,
                    language: "json".to_owned(),
                    nodes,
                    truncated: None,
                });
            }
            Ok(ParsedPreview::Code {
                source,
                language: "json".to_owned(),
                charset: "UTF-8".to_owned(),
                truncated: truncated_note,
            })
        }
        AttachmentFormat::Xml => {
            if looks_binary(bytes) {
                return Ok(ParsedPreview::Unsupported {
                    mime: attachment.mime_type.clone(),
                });
            }
            let (source, _) = decode_text_bytes(bytes, is_partial);
            if !is_partial && let Ok(doc) = roxmltree::Document::parse(&source) {
                let mut count = 0usize;
                let root = xml_node_to_tree(doc.root_element(), "0", &mut count);
                let pretty = format_xml_pretty(doc.root_element());
                return Ok(ParsedPreview::StructuredTree {
                    pretty_source: pretty,
                    language: "xml".to_owned(),
                    nodes: vec![root],
                    truncated: None,
                });
            }
            Ok(ParsedPreview::Code {
                source,
                language: "xml".to_owned(),
                charset: "UTF-8".to_owned(),
                truncated: truncated_note,
            })
        }
        AttachmentFormat::Code { language } => {
            if looks_binary(bytes) {
                return Ok(ParsedPreview::Unsupported {
                    mime: attachment.mime_type.clone(),
                });
            }
            let (source, charset) = decode_text_bytes(bytes, is_partial);
            Ok(ParsedPreview::Code {
                source,
                language,
                charset: charset.to_owned(),
                truncated: truncated_note,
            })
        }
        AttachmentFormat::Csv { delimiter } => {
            let (decoded, _) = decode_text_bytes(bytes, is_partial);
            let sheet = parse_csv_sheet(&decoded, delimiter, &safe.name, labels)?;
            Ok(ParsedPreview::Table {
                sheets: vec![sheet],
                truncated: truncated_note,
            })
        }
        AttachmentFormat::Spreadsheet | AttachmentFormat::LegacySpreadsheet => {
            let sheets = if format == AttachmentFormat::LegacySpreadsheet {
                office::excel_sheets(bytes)?
            } else if is_open_document(bytes) {
                parse_ods_sheets(bytes, labels)?
            } else if has_zip_entry(bytes, "xl/workbook.bin") {
                office::binary_sheets(bytes)?
            } else {
                parse_xlsx_sheets(bytes, labels)?
            };
            if sheets.is_empty() {
                return Err("No readable sheets found in spreadsheet.".to_owned());
            }
            Ok(ParsedPreview::Table {
                sheets,
                truncated: None,
            })
        }
        AttachmentFormat::Document | AttachmentFormat::LegacyDocument => {
            let md = if format == AttachmentFormat::LegacyDocument {
                office::word_markdown(bytes, labels)?
            } else if is_open_document(bytes) {
                parse_odt_markdown(bytes)?
            } else {
                parse_docx_markdown(bytes, labels)?
            };
            Ok(ParsedPreview::RichDocument {
                title: Some(safe.name),
                markdown: md,
                note: None,
            })
        }
        AttachmentFormat::Presentation | AttachmentFormat::LegacyPresentation => {
            let md = if format == AttachmentFormat::LegacyPresentation {
                office::powerpoint_markdown(bytes, labels)?
            } else if is_open_document(bytes) {
                office::open_document_slides(bytes, labels)?
            } else {
                parse_pptx_markdown(bytes, labels)?
            };
            Ok(ParsedPreview::RichDocument {
                title: Some(safe.name),
                markdown: md,
                note: Some(labels.slides_note.clone()),
            })
        }
        AttachmentFormat::Rtf => Ok(office::rtf_preview(bytes, safe.name, labels)),
        AttachmentFormat::Iwork => match office::iwork_likeness(bytes) {
            Some(office::Likeness::Pdf(pdf)) => Ok(pdf_preview(pdf)),
            Some(office::Likeness::Jpeg(jpeg)) => {
                let dimensions = check_image_dimensions(&jpeg)?;
                let mime = "image/jpeg".to_owned();
                Ok(image_preview(&jpeg, mime, "jpg", dimensions, cache_root))
            }
            None => parse_archive_listing(bytes, ArchiveFormat::Zip, &safe.name),
        },
        AttachmentFormat::OutlookMessage => office::outlook_message(bytes),
        AttachmentFormat::Epub => {
            let (title, md) = parse_epub_markdown(bytes, labels)?;
            Ok(ParsedPreview::RichDocument {
                title: title.or(Some(safe.name)),
                markdown: md,
                note: None,
            })
        }
        AttachmentFormat::Ofd => parse_ofd_preview(bytes, &safe.name, labels),
        AttachmentFormat::Archive { kind } => parse_archive_listing(bytes, kind, &safe.name),
        AttachmentFormat::Pdf => Ok(pdf_preview(bytes.to_vec())),
        AttachmentFormat::Html => {
            let (raw, _) = decode_text_bytes(bytes, is_partial);
            Ok(ParsedPreview::Html {
                sanitized_html: clean_html(&raw),
            })
        }
        AttachmentFormat::Video { .. } | AttachmentFormat::Audio { .. } if is_playlist(bytes) => {
            Ok(ParsedPreview::Unsupported {
                mime: attachment.mime_type.clone(),
            })
        }
        AttachmentFormat::Video { mime } => {
            let Some(root) = cache_root else {
                return Err(
                    "Encrypted video attachments cannot be cached to disk for streaming preview."
                        .to_owned(),
                );
            };
            let path = write_preview_cache_file(root, bytes, &ext)?;
            Ok(ParsedPreview::Video {
                uri: path_to_file_uri(&path),
                mime,
            })
        }
        AttachmentFormat::Audio { mime } => {
            let Some(root) = cache_root else {
                return Err(
                    "Encrypted audio attachments cannot be cached to disk for streaming preview."
                        .to_owned(),
                );
            };
            let path = write_preview_cache_file(root, bytes, &ext)?;
            Ok(ParsedPreview::Audio {
                uri: path_to_file_uri(&path),
                mime,
            })
        }
        AttachmentFormat::Email => parse_eml_preview(bytes),
        AttachmentFormat::Calendar => {
            let (raw, _) = decode_text_bytes(bytes, is_partial);
            let events = parse_ics_events(&raw);
            Ok(ParsedPreview::Calendar {
                events,
                raw_fallback: raw,
            })
        }
        AttachmentFormat::Contact => {
            let (raw, _) = decode_text_bytes(bytes, is_partial);
            let cards = parse_vcf_cards(&raw);
            Ok(ParsedPreview::Contact {
                cards,
                raw_fallback: raw,
            })
        }
        AttachmentFormat::Unsupported => Ok(ParsedPreview::Unsupported {
            mime: attachment.mime_type.clone(),
        }),
    }
}

/// Attempts to read a ZIP archive's Central Directory directly from a trailing
/// byte slice (`tail`) fetched via `Query::Attachment { range }` so users can
/// browse a remote ZIP's file list without downloading the whole archive.
pub(crate) fn parse_zip_central_directory_from_tail(
    tail: &[u8],
    total_size: u64,
) -> Option<ParsedPreview> {
    if tail.len() < 22 || total_size < u64::try_from(tail.len()).ok()? {
        return None;
    }
    let tail_start_offset = total_size.checked_sub(u64::try_from(tail.len()).ok()?)?;
    // Locate End of Central Directory signature `PK\x05\x06` scanning backward.
    let mut eocd_pos = None;
    for pos in (0..=tail.len().saturating_sub(22)).rev() {
        if tail.get(pos..pos + 4) == Some(b"PK\x05\x06") {
            let comment_len = usize::from(u16::from_le_bytes([
                *tail.get(pos + 20)?,
                *tail.get(pos + 21)?,
            ]));
            if pos + 22 + comment_len == tail.len() {
                eocd_pos = Some(pos);
                break;
            }
        }
    }
    let eocd = eocd_pos?;
    let entry_count = usize::from(u16::from_le_bytes([
        *tail.get(eocd + 10)?,
        *tail.get(eocd + 11)?,
    ]));
    let cd_size = u64::from(u32::from_le_bytes([
        *tail.get(eocd + 12)?,
        *tail.get(eocd + 13)?,
        *tail.get(eocd + 14)?,
        *tail.get(eocd + 15)?,
    ]));
    let cd_offset = u64::from(u32::from_le_bytes([
        *tail.get(eocd + 16)?,
        *tail.get(eocd + 17)?,
        *tail.get(eocd + 18)?,
        *tail.get(eocd + 19)?,
    ]));
    // ZIP64 sentinel values fall back to full download.
    if entry_count == 0xFFFF || cd_offset == 0xFFFF_FFFF || cd_size == 0xFFFF_FFFF {
        return None;
    }
    if cd_offset < tail_start_offset {
        // Central Directory starts before our fetched tail window.
        return None;
    }
    let mut pos = usize::try_from(cd_offset.checked_sub(tail_start_offset)?).ok()?;
    let end = pos.checked_add(usize::try_from(cd_size).ok()?)?;
    if end > tail.len() {
        return None;
    }

    let mut entries = Vec::with_capacity(entry_count.min(MAX_ARCHIVE_ENTRIES));
    let mut truncated = false;
    while pos + 46 <= end {
        if tail.get(pos..pos + 4) != Some(b"PK\x01\x02") {
            break;
        }
        if entries.len() >= MAX_ARCHIVE_ENTRIES {
            truncated = true;
            break;
        }
        let flags = u16::from_le_bytes([*tail.get(pos + 8)?, *tail.get(pos + 9)?]);
        let compressed = u64::from(u32::from_le_bytes([
            *tail.get(pos + 20)?,
            *tail.get(pos + 21)?,
            *tail.get(pos + 22)?,
            *tail.get(pos + 23)?,
        ]));
        let uncompressed = u64::from(u32::from_le_bytes([
            *tail.get(pos + 24)?,
            *tail.get(pos + 25)?,
            *tail.get(pos + 26)?,
            *tail.get(pos + 27)?,
        ]));
        let name_len = usize::from(u16::from_le_bytes([
            *tail.get(pos + 28)?,
            *tail.get(pos + 29)?,
        ]));
        let extra_len = usize::from(u16::from_le_bytes([
            *tail.get(pos + 30)?,
            *tail.get(pos + 31)?,
        ]));
        let comment_len = usize::from(u16::from_le_bytes([
            *tail.get(pos + 32)?,
            *tail.get(pos + 33)?,
        ]));
        let name_start = pos + 46;
        let name_end = name_start.checked_add(name_len)?;
        let raw_name = tail.get(name_start..name_end)?;
        let extra = tail.get(name_end..name_end.checked_add(extra_len)?)?;
        let raw_name = zip_unicode_path(extra).unwrap_or(raw_name);
        let path = decode_zip_name(raw_name).into_owned();
        if !is_traversal_path(&path) {
            let is_dir = path.ends_with('/');
            entries.push(ArchiveEntry {
                path,
                size: uncompressed,
                compressed_size: compressed,
                is_dir,
                encrypted: (flags & 0x01) != 0,
            });
        }
        pos = name_end.checked_add(extra_len)?.checked_add(comment_len)?;
    }

    Some(ParsedPreview::Archive {
        entries,
        remote_listing_only: true,
        truncated,
    })
}

/// The name in the Info-ZIP Unicode Path field (0x7075), which stands for
/// the entry's own: after a version byte and a checksum of the latter.
fn zip_unicode_path(mut extra: &[u8]) -> Option<&[u8]> {
    while let [id_low, id_high, len_low, len_high, rest @ ..] = extra {
        let len = usize::from(u16::from_le_bytes([*len_low, *len_high]));
        let (field, next) = rest.split_at_checked(len)?;
        if u16::from_le_bytes([*id_low, *id_high]) == 0x7075 {
            return field.get(5..);
        }
        extra = next;
    }
    None
}

/// The characters of code page 437 from 0x80 on.
const CP437_HIGH: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»\
    ░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀\
    αßΓπΣσ\u{b5}τΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";

/// An entry's name as text. Many programs write names in UTF-8 or in the
/// system's Chinese encoding without marking which, so the bytes decide.
/// Otherwise they are in code page 437, the format's own. Listing the whole
/// archive, listing its tail and extracting all name an entry by this.
fn decode_zip_name(raw: &[u8]) -> Cow<'_, str> {
    if let Ok(name) = std::str::from_utf8(raw) {
        return Cow::Borrowed(name);
    }
    if has_common_chinese(raw)
        && let Some(name) =
            encoding_rs::GB18030.decode_without_bom_handling_and_without_replacement(raw)
    {
        return name;
    }
    let decode = |byte: &u8| {
        byte.checked_sub(0x80)
            .and_then(|high| CP437_HIGH.chars().nth(usize::from(high)))
            .unwrap_or_else(|| char::from(*byte))
    };
    Cow::Owned(raw.iter().map(decode).collect())
}

/// Whether `raw`, read as GB18030, has one of the common Chinese characters,
/// those of GB2312. The accented letters of Western names also pair up with
/// what follows them, but to rarer characters or, two in a row as in
/// `compañía`, to the kana and symbols GB2312 has below 0xB0.
fn has_common_chinese(mut raw: &[u8]) -> bool {
    while let [lead, rest @ ..] = raw {
        raw = match rest {
            [trail, rest @ ..] if !lead.is_ascii() => {
                if matches!(*lead, 0xB0..=0xF7) && *trail >= 0xA1 {
                    return true;
                }
                rest
            }
            _ => rest,
        };
    }
    false
}

/// How to open the archive in `bytes`.
pub(crate) fn archive_kind(attachment: &Attachment, bytes: &[u8]) -> ArchiveFormat {
    match detect_format(attachment, bytes) {
        AttachmentFormat::Archive { kind } => kind,
        _ => ArchiveFormat::Zip,
    }
}

/// The TAR in `bytes`, unpacked no further than [`MAX_TAR_BYTES`]: the reader
/// takes a long name or a PAX header whole into memory.
pub(crate) fn tar_stream(
    bytes: &[u8],
    codec: Option<Codec>,
) -> Result<std::io::Take<Box<dyn Read + '_>>, String> {
    let stream: Box<dyn Read + '_> = match codec {
        Some(codec) => archives::unpack(bytes, codec)?,
        None => Box::new(bytes),
    };
    Ok(stream.take(MAX_TAR_BYTES))
}

/// Safely extracts one entry from an archive for recursive in-app preview,
/// enforcing path-traversal and size caps.
pub(crate) fn extract_archive_entry(
    archive_bytes: &[u8],
    kind: ArchiveFormat,
    entry_path: &str,
) -> Result<Vec<u8>, String> {
    if is_traversal_path(entry_path) {
        return Err("Refused to extract unsafe archive path.".to_owned());
    }
    match kind {
        ArchiveFormat::Zip => {
            let mut archive =
                zip::ZipArchive::new(Cursor::new(archive_bytes)).map_err(|e| e.to_string())?;
            let index = (0..archive.len())
                .find(|index| {
                    archive
                        .by_index_raw(*index)
                        .is_ok_and(|file| decode_zip_name(file.name_raw()) == entry_path)
                })
                .ok_or_else(|| "Archive entry not found.".to_owned())?;
            let mut file = archive.by_index(index).map_err(|e| e.to_string())?;
            if file.size() > MAX_ARCHIVE_ENTRY_BYTES {
                return Err("Archive entry exceeds safe preview size limit.".to_owned());
            }
            let mut out = Vec::new();
            file.by_ref()
                .take(MAX_ARCHIVE_ENTRY_BYTES.saturating_add(1))
                .read_to_end(&mut out)
                .map_err(|e| e.to_string())?;
            if u64::try_from(out.len()).unwrap_or(u64::MAX) > MAX_ARCHIVE_ENTRY_BYTES {
                return Err("Decompressed archive entry exceeds safety limit.".to_owned());
            }
            Ok(out)
        }
        ArchiveFormat::SevenZip => archives::extract_seven_zip(archive_bytes, entry_path),
        ArchiveFormat::Rar => archives::extract_rar(archive_bytes, entry_path),
        ArchiveFormat::Tar(codec) => {
            let mut archive = tar::Archive::new(tar_stream(archive_bytes, codec)?);
            let entries = archive.entries().map_err(|e| e.to_string())?;
            for entry in entries {
                let entry = entry.map_err(|e| e.to_string())?;
                let path_str = entry
                    .path()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if path_str == entry_path {
                    if entry.size() > MAX_ARCHIVE_ENTRY_BYTES {
                        return Err("Archive entry exceeds safe preview size limit.".to_owned());
                    }
                    let mut out = Vec::new();
                    entry
                        .take(MAX_ARCHIVE_ENTRY_BYTES.saturating_add(1))
                        .read_to_end(&mut out)
                        .map_err(|e| e.to_string())?;
                    if u64::try_from(out.len()).unwrap_or(u64::MAX) > MAX_ARCHIVE_ENTRY_BYTES {
                        return Err("Decompressed archive entry exceeds safety limit.".to_owned());
                    }
                    return Ok(out);
                }
            }
            Err("Archive entry not found.".to_owned())
        }
        ArchiveFormat::Packed(codec) => {
            let mut out = Vec::new();
            archives::unpack(archive_bytes, codec)?
                .take(MAX_ARCHIVE_ENTRY_BYTES.saturating_add(1))
                .read_to_end(&mut out)
                .map_err(|e| e.to_string())?;
            if u64::try_from(out.len()).unwrap_or(u64::MAX) > MAX_ARCHIVE_ENTRY_BYTES {
                return Err("Decompressed stream exceeds safety limit.".to_owned());
            }
            Ok(out)
        }
    }
}

/// The entries of the archive called `archive_name`.
fn parse_archive_listing(
    bytes: &[u8],
    kind: ArchiveFormat,
    archive_name: &str,
) -> Result<ParsedPreview, String> {
    let mut entries = Vec::new();
    let mut truncated = false;
    match kind {
        ArchiveFormat::Zip => {
            let mut archive =
                zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
            let count = archive.len();
            if count > MAX_ARCHIVE_ENTRIES {
                truncated = true;
            }
            for idx in 0..count.min(MAX_ARCHIVE_ENTRIES) {
                let Ok(file) = archive.by_index_raw(idx) else {
                    continue;
                };
                let path = decode_zip_name(file.name_raw()).into_owned();
                if is_traversal_path(&path) {
                    continue;
                }
                entries.push(ArchiveEntry {
                    is_dir: file.is_dir(),
                    size: file.size(),
                    compressed_size: file.compressed_size(),
                    encrypted: file.encrypted(),
                    path,
                });
            }
        }
        ArchiveFormat::SevenZip => (entries, truncated) = archives::list_seven_zip(bytes)?,
        ArchiveFormat::Rar => (entries, truncated) = archives::list_rar(bytes)?,
        ArchiveFormat::Tar(codec) => {
            let mut archive = tar::Archive::new(tar_stream(bytes, codec)?);
            let iter = archive.entries().map_err(|e| e.to_string())?;
            for item in iter {
                if entries.len() >= MAX_ARCHIVE_ENTRIES {
                    truncated = true;
                    break;
                }
                let Ok(entry) = item else {
                    truncated = true;
                    break;
                };
                let path = entry
                    .path()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if path.is_empty() || is_traversal_path(&path) {
                    continue;
                }
                entries.push(ArchiveEntry {
                    is_dir: entry.header().entry_type().is_dir(),
                    size: entry.size(),
                    compressed_size: entry.size(),
                    encrypted: false,
                    path,
                });
            }
        }
        ArchiveFormat::Packed(codec) => {
            let stored = (codec == Codec::Gzip)
                .then(|| flate2::read::GzDecoder::new(bytes))
                .and_then(|decoder| {
                    let name = decoder.header()?.filename()?;
                    Some(String::from_utf8_lossy(name).into_owned())
                })
                .filter(|name| !name.is_empty() && !is_traversal_path(name));
            // `report.csv.xz` holds `report.csv`.
            let path = stored
                .or_else(|| Some(archive_name.rsplit_once('.')?.0.to_owned()))
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "content".to_owned());
            let size = std::io::copy(
                &mut archives::unpack(bytes, codec)?.take(MAX_ARCHIVE_ENTRY_BYTES),
                &mut std::io::sink(),
            )
            .map_err(|e| e.to_string())?;
            entries.push(ArchiveEntry {
                path,
                size,
                compressed_size: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
                is_dir: false,
                encrypted: false,
            });
        }
    }
    Ok(ParsedPreview::Archive {
        entries,
        remote_listing_only: false,
        truncated,
    })
}

fn parse_csv_sheet(
    text: &str,
    delimiter: u8,
    name: &str,
    labels: &PreviewLabels,
) -> Result<SheetData, String> {
    let mut rdr = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes());
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut max_cols = 0usize;
    let mut truncated = false;

    for record in rdr.records() {
        let Ok(rec) = record else {
            continue;
        };
        if rows.len() > MAX_TABLE_ROWS {
            truncated = true;
            break;
        }
        let cols: Vec<String> = rec.iter().take(MAX_TABLE_COLS).map(str::to_owned).collect();
        max_cols = max_cols.max(cols.len());
        rows.push(cols);
    }

    if rows.is_empty() {
        return Ok(SheetData {
            name: name.to_owned(),
            headers: vec![numbered(&labels.column, 1)],
            rows: Vec::new(),
            truncated: false,
        });
    }

    let first = rows.remove(0);
    let mut headers = Vec::with_capacity(max_cols.max(1));
    for idx in 0..max_cols.max(1) {
        let label = first
            .get(idx)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| numbered(&labels.column, idx + 1));
        headers.push(label);
    }
    for row in &mut rows {
        row.resize(headers.len(), String::new());
    }
    Ok(SheetData {
        name: name.to_owned(),
        headers,
        rows,
        truncated,
    })
}

fn read_zip_xml(archive: &mut zip::ZipArchive<Cursor<&[u8]>>, name: &str) -> Option<String> {
    let mut entry = archive.by_name(name).ok()?;
    if entry.size() > 8 * 1024 * 1024 {
        return None;
    }
    let mut buf = Vec::new();
    entry
        .by_ref()
        .take(8 * 1024 * 1024 + 1)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() != usize::try_from(entry.size()).ok()? {
        return None;
    }
    String::from_utf8(buf).ok()
}

fn parse_xlsx_sheets(bytes: &[u8], labels: &PreviewLabels) -> Result<Vec<SheetData>, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let shared_strings = read_zip_xml(&mut archive, "xl/sharedStrings.xml")
        .map(|xml| parse_xlsx_shared_strings(&xml))
        .unwrap_or_default();
    let mut dates = XlsxDates {
        formats: read_zip_xml(&mut archive, "xl/styles.xml")
            .map(|xml| parse_xlsx_date_formats(&xml))
            .unwrap_or_default(),
        from_1904: false,
    };

    let mut sheet_targets: Vec<(String, String)> = Vec::new();
    if let (Some(wb_xml), Some(rels_xml)) = (
        read_zip_xml(&mut archive, "xl/workbook.xml"),
        read_zip_xml(&mut archive, "xl/_rels/workbook.xml.rels"),
    ) {
        let mut rel_map: HashMap<String, String> = HashMap::new();
        if let Ok(doc) = roxmltree::Document::parse(&rels_xml) {
            for node in doc.descendants().filter(|n| n.has_tag_name("Relationship")) {
                if let (Some(id), Some(target)) = (node.attribute("Id"), node.attribute("Target")) {
                    let normalized = if target.starts_with("xl/") {
                        target.to_owned()
                    } else {
                        format!("xl/{}", target.trim_start_matches('/'))
                    };
                    rel_map.insert(id.to_owned(), normalized);
                }
            }
        }
        if let Ok(doc) = roxmltree::Document::parse(&wb_xml) {
            dates.from_1904 = doc
                .descendants()
                .find(|n| n.has_tag_name("workbookPr"))
                .and_then(|n| n.attribute("date1904"))
                .is_some_and(|value| matches!(value, "1" | "true"));
            for node in doc.descendants().filter(|n| n.has_tag_name("sheet")) {
                let name = node.attribute("name").map_or_else(
                    || numbered(&labels.sheet, sheet_targets.len() + 1),
                    str::to_owned,
                );
                let rid = node
                    .attributes()
                    .find(|a| a.name() == "id")
                    .map(|a| a.value().to_owned());
                if let Some(rid) = rid
                    && let Some(path) = rel_map.get(&rid)
                {
                    sheet_targets.push((name, path.clone()));
                }
            }
        }
    }
    if sheet_targets.is_empty() {
        sheet_targets.push((
            numbered(&labels.sheet, 1),
            "xl/worksheets/sheet1.xml".to_owned(),
        ));
    }

    let mut sheets = Vec::new();
    for (sheet_name, path) in sheet_targets.into_iter().take(MAX_SHEETS) {
        let Some(xml) = read_zip_xml(&mut archive, &path) else {
            continue;
        };
        if let Ok(sheet) = parse_xlsx_worksheet(&sheet_name, &xml, &shared_strings, &dates) {
            sheets.push(sheet);
        }
    }
    Ok(sheets)
}

fn parse_xlsx_shared_strings(xml: &str) -> Vec<String> {
    let Ok(doc) = roxmltree::Document::parse(xml) else {
        return Vec::new();
    };
    let mut strings = Vec::new();
    for si in doc.descendants().filter(|n| n.has_tag_name("si")) {
        let mut text = String::new();
        for t in si.descendants().filter(|n| n.has_tag_name("t")) {
            if let Some(s) = t.text() {
                text.push_str(s);
            }
        }
        strings.push(text);
    }
    strings
}

/// What a workbook says about the numbers that stand for dates.
struct XlsxDates {
    /// By cell style; `None` for a style that shows plain numbers.
    formats: Vec<Option<DateFormat>>,
    /// Days count from 1904 instead of 1900.
    from_1904: bool,
}

/// The parts of a date a number format shows.
#[derive(Debug, Clone, Copy, Default)]
struct DateFormat {
    date: bool,
    time: bool,
    /// A length of time: its hours go past 24.
    elapsed: bool,
}

impl DateFormat {
    /// The formats a workbook names without spelling them out, those of the
    /// Chinese, Japanese and Korean versions included.
    fn builtin(id: u32) -> Option<Self> {
        Self::parse(match id {
            14..=17 | 27..=31 | 36 | 50..=54 | 57 | 58 => "ymd",
            18..=21 | 32..=35 | 45 | 47 | 55 | 56 => "hms",
            22 => "ymd hms",
            46 => "[h]:mm:ss",
            _ => return None,
        })
    }

    fn parse(code: &str) -> Option<Self> {
        let mut format = Self::default();
        let mut months_or_minutes = false;
        let mut chars = code.chars();
        while let Some(next) = chars.next() {
            match next.to_ascii_lowercase() {
                // The formats of negative numbers and zero follow.
                ';' => break,
                '"' => {
                    for quoted in chars.by_ref() {
                        if quoted == '"' {
                            break;
                        }
                    }
                }
                '\\' | '_' | '*' => {
                    chars.next();
                }
                // A color, a language, or hours that go past 24.
                '[' => {
                    let inner: String = chars.by_ref().take_while(|c| *c != ']').collect();
                    let inner = inner.to_ascii_lowercase();
                    if !inner.is_empty()
                        && ['h', 'm', 's']
                            .into_iter()
                            .any(|unit| inner.trim_matches(unit).is_empty())
                    {
                        format.time = true;
                        format.elapsed = true;
                    }
                }
                'y' | 'd' => format.date = true,
                'h' | 's' => format.time = true,
                'm' => months_or_minutes = true,
                _ => {}
            }
        }
        format.date |= months_or_minutes && !format.time;
        (format.date || format.time).then_some(format)
    }

    /// `value`, a count of days, as text. `None` where it is no date.
    fn show(self, value: &str, from_1904: bool) -> Option<String> {
        const DAY: u64 = 24 * 60 * 60;
        let days: f64 = value.trim().parse().ok()?;
        let total = Duration::try_from_secs_f64(days * 86_400.0 + 0.5)
            .ok()?
            .as_secs();
        let (day, second) = (total / DAY, total % DAY);
        let clock = |hours: u64| {
            let (minutes, seconds) = (second / 60 % 60, second % 60);
            if seconds == 0 {
                format!("{hours:02}:{minutes:02}")
            } else {
                format!("{hours:02}:{minutes:02}:{seconds:02}")
            }
        };
        if self.elapsed {
            return Some(clock(total / 3600));
        }
        // Counting from 1900, day 1 is the first and day 0 no date.
        let dated = self.date && (day > 0 || from_1904);
        if !dated {
            return self.time.then(|| clock(second / 3600));
        }
        let date = if day == 60 && !from_1904 {
            // Excel counts a day that 1900 did not have.
            "1900-02-29".to_owned()
        } else {
            let start = if from_1904 {
                jiff::civil::date(1904, 1, 1)
            } else if day < 60 {
                jiff::civil::date(1899, 12, 31)
            } else {
                jiff::civil::date(1899, 12, 30)
            };
            let days = jiff::Span::new().try_days(i64::try_from(day).ok()?).ok()?;
            start.checked_add(days).ok()?.to_string()
        };
        Some(if self.time {
            format!("{date} {}", clock(second / 3600))
        } else {
            date
        })
    }
}

/// The date format of each cell style in `xl/styles.xml`.
fn parse_xlsx_date_formats(xml: &str) -> Vec<Option<DateFormat>> {
    let Ok(doc) = roxmltree::Document::parse(xml) else {
        return Vec::new();
    };
    let custom: HashMap<&str, Option<DateFormat>> = doc
        .descendants()
        .filter(|n| n.has_tag_name("numFmts"))
        .flat_map(|n| n.children())
        .filter_map(|n| {
            Some((
                n.attribute("numFmtId")?,
                DateFormat::parse(n.attribute("formatCode")?),
            ))
        })
        .collect();
    doc.descendants()
        .filter(|n| n.has_tag_name("cellXfs"))
        .flat_map(|n| n.children())
        .filter(|n| n.has_tag_name("xf"))
        .map(|xf| {
            let id = xf.attribute("numFmtId")?;
            match custom.get(id) {
                Some(format) => *format,
                None => DateFormat::builtin(id.parse().ok()?),
            }
        })
        .collect()
}

fn parse_xlsx_worksheet(
    name: &str,
    xml: &str,
    shared: &[String],
    dates: &XlsxDates,
) -> Result<SheetData, String> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| e.to_string())?;
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut truncated = false;
    let mut text_bytes = 0_usize;

    for row_node in doc.descendants().filter(|n| n.has_tag_name("row")) {
        if rows.len() > MAX_TABLE_ROWS || text_bytes > MAX_SHEET_TEXT_BYTES {
            truncated = true;
            break;
        }
        let mut row: Vec<String> = Vec::new();
        for cell in row_node.children().filter(|n| n.has_tag_name("c")) {
            let col_idx = cell
                .attribute("r")
                .and_then(xlsx_col_index)
                .unwrap_or(row.len());
            if col_idx >= MAX_TABLE_COLS {
                continue;
            }
            if row.len() <= col_idx {
                row.resize(col_idx + 1, String::new());
            }
            let cell_type = cell.attribute("t").unwrap_or("");
            let value: Cow<'_, str> = if cell_type == "s" {
                cell.children()
                    .find(|n| n.has_tag_name("v"))
                    .and_then(|n| n.text())
                    .and_then(|idx| idx.trim().parse::<usize>().ok())
                    .and_then(|idx| shared.get(idx))
                    .map(String::as_str)
                    .unwrap_or_default()
                    .into()
            } else if cell_type == "inlineStr" {
                cell.descendants()
                    .filter(|n| n.has_tag_name("t"))
                    .filter_map(|n| n.text())
                    .collect::<String>()
                    .into()
            } else {
                let raw = cell
                    .children()
                    .find(|n| n.has_tag_name("v"))
                    .and_then(|n| n.text())
                    .unwrap_or_default();
                matches!(cell_type, "" | "n")
                    .then(|| {
                        let style: usize = cell.attribute("s")?.parse().ok()?;
                        let format = (*dates.formats.get(style)?)?;
                        format.show(raw, dates.from_1904)
                    })
                    .flatten()
                    .map_or(Cow::Borrowed(raw), Cow::Owned)
            };
            if let Some(slot) = row.get_mut(col_idx) {
                cell_start(&value, &mut truncated).clone_into(slot);
            }
        }
        text_bytes += row.iter().map(String::len).sum::<usize>();
        rows.push(row);
    }
    Ok(shape_sheet(name, rows, truncated))
}

/// As much of `text` as a table cell holds, noting in `cut` that there was
/// more.
fn cell_start<'a>(text: &'a str, cut: &mut bool) -> &'a str {
    match text.char_indices().nth(MAX_CELL_CHARS) {
        Some((end, _)) => {
            *cut = true;
            text.get(..end).unwrap_or_default()
        }
        None => text,
    }
}

/// A sheet as a table: its first row names the columns, by letter where it
/// leaves one empty, and every row is as long as the longest.
fn shape_sheet(name: &str, mut rows: Vec<Vec<String>>, truncated: bool) -> SheetData {
    let col_count = rows.iter().map(Vec::len).max().unwrap_or(0).max(1);
    let headers = if !rows.is_empty() {
        let first = rows.remove(0);
        (0..col_count)
            .map(|i| {
                first
                    .get(i)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| excel_col_letter(i))
            })
            .collect()
    } else {
        (0..col_count).map(excel_col_letter).collect()
    };
    for row in &mut rows {
        row.resize(col_count, String::new());
    }
    SheetData {
        name: name.to_owned(),
        headers,
        rows,
        truncated,
    }
}

fn xlsx_col_index(cell_ref: &str) -> Option<usize> {
    let mut acc = 0usize;
    let mut seen = false;
    for b in cell_ref.bytes() {
        if b.is_ascii_alphabetic() {
            seen = true;
            let digit = usize::from(b.to_ascii_uppercase().checked_sub(b'A')?) + 1;
            acc = acc.checked_mul(26)?.checked_add(digit)?;
        } else {
            break;
        }
    }
    seen.then(|| acc.saturating_sub(1))
}

fn excel_col_letter(mut idx: usize) -> String {
    let mut chars = Vec::new();
    loop {
        let rem = u8::try_from(idx % 26).unwrap_or(0);
        chars.push(char::from(b'A' + rem));
        if idx < 26 {
            break;
        }
        idx = idx / 26 - 1;
    }
    chars.into_iter().rev().collect()
}

fn parse_ods_sheets(bytes: &[u8], labels: &PreviewLabels) -> Result<Vec<SheetData>, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let xml = read_zip_xml(&mut archive, "content.xml")
        .ok_or_else(|| "ODS content.xml not found".to_owned())?;
    let doc = roxmltree::Document::parse(&xml).map_err(|e| e.to_string())?;
    let mut sheets = Vec::new();

    for table in doc
        .descendants()
        .filter(|n| n.tag_name().name() == "table")
        .take(MAX_SHEETS)
    {
        let name = table
            .attributes()
            .find(|a| a.name() == "name")
            .map(|a| a.value().to_owned())
            .unwrap_or_else(|| numbered(&labels.sheet, sheets.len() + 1));
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut max_cols = 0usize;
        let mut truncated = false;
        let mut text_bytes = 0_usize;

        for row_node in table
            .children()
            .filter(|n| n.tag_name().name() == "table-row")
        {
            if rows.len() > MAX_TABLE_ROWS || text_bytes > MAX_SHEET_TEXT_BYTES {
                truncated = true;
                break;
            }
            let mut row = Vec::new();
            for cell in row_node
                .children()
                .filter(|n| n.tag_name().name() == "table-cell")
            {
                let repeat = cell
                    .attributes()
                    .find(|a| a.name() == "number-columns-repeated")
                    .and_then(|a| a.value().parse::<usize>().ok())
                    .unwrap_or(1)
                    .min(MAX_TABLE_COLS.saturating_sub(row.len()));
                let text: String = cell
                    .descendants()
                    .filter(|n| n.is_text())
                    .filter_map(|n| n.text())
                    .collect::<Vec<_>>()
                    .join(" ");
                let text = cell_start(&text, &mut truncated);
                for _ in 0..repeat {
                    if row.len() >= MAX_TABLE_COLS {
                        break;
                    }
                    row.push(text.to_owned());
                }
            }
            while row.last().is_some_and(|s| s.is_empty()) {
                row.pop();
            }
            if !row.is_empty() {
                max_cols = max_cols.max(row.len());
                text_bytes += row.iter().map(String::len).sum::<usize>();
                rows.push(row);
            }
        }
        let col_count = max_cols.max(1);
        let headers = if !rows.is_empty() {
            let first = rows.remove(0);
            (0..col_count)
                .map(|i| {
                    first
                        .get(i)
                        .filter(|s| !s.trim().is_empty())
                        .cloned()
                        .unwrap_or_else(|| excel_col_letter(i))
                })
                .collect()
        } else {
            (0..col_count).map(excel_col_letter).collect()
        };
        for row in &mut rows {
            row.resize(col_count, String::new());
        }
        sheets.push(SheetData {
            name,
            headers,
            rows,
            truncated,
        });
    }
    Ok(sheets)
}

fn parse_docx_markdown(bytes: &[u8], labels: &PreviewLabels) -> Result<String, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let xml = read_zip_xml(&mut archive, "word/document.xml")
        .ok_or_else(|| "DOCX word/document.xml not found".to_owned())?;
    let doc = roxmltree::Document::parse(&xml).map_err(|e| e.to_string())?;
    let mut md = String::new();

    if let Some(body) = doc.descendants().find(|n| n.tag_name().name() == "body") {
        for child in body.children() {
            if md.len() >= MAX_DOC_TEXT_BYTES {
                if !labels.truncated.is_empty() {
                    md.push_str(&format!("\n\n*{}*\n", labels.truncated));
                }
                break;
            }
            match child.tag_name().name() {
                "p" => {
                    let heading = docx_heading_level(child);
                    let is_list = child.descendants().any(|n| n.tag_name().name() == "numPr");
                    let text = collect_word_text(child);
                    if !text.trim().is_empty() {
                        if let Some(level) = heading {
                            for _ in 0..level.min(6) {
                                md.push('#');
                            }
                            md.push(' ');
                        } else if is_list {
                            md.push_str("- ");
                        }
                        md.push_str(text.trim());
                        md.push_str("\n\n");
                    }
                }
                "tbl" => {
                    let mut tbl_rows: Vec<Vec<String>> = Vec::new();
                    for tr in child.children().filter(|n| n.tag_name().name() == "tr") {
                        let cells: Vec<String> = tr
                            .children()
                            .filter(|n| n.tag_name().name() == "tc")
                            .map(|tc| collect_word_text(tc).replace('\n', " ").replace('|', "\\|"))
                            .collect();
                        if !cells.is_empty() {
                            tbl_rows.push(cells);
                        }
                    }
                    push_markdown_table(&mut md, &tbl_rows);
                }
                _ => {}
            }
        }
    }
    if md.trim().is_empty() && !labels.no_text.is_empty() {
        Ok(format!("*{}*", labels.no_text))
    } else {
        Ok(clean_invisible_text(&md))
    }
}

fn docx_heading_level(p: roxmltree::Node<'_, '_>) -> Option<usize> {
    let style = p
        .descendants()
        .find(|n| n.tag_name().name() == "pStyle")
        .and_then(|n| n.attributes().find(|a| a.name() == "val"))
        .map(|a| a.value())?;
    let lower = style.to_ascii_lowercase();
    if lower == "title" {
        return Some(1);
    }
    if let Some(rest) = lower.strip_prefix("heading") {
        return rest
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|l| (1..=6).contains(l));
    }
    None
}

fn collect_word_text(node: roxmltree::Node<'_, '_>) -> String {
    let mut out = String::new();
    for d in node.descendants() {
        match d.tag_name().name() {
            "t" => {
                // Element::text only reads the first child. XML comments
                // can split a single Word run, including amounts and bidi
                // controls. Read every text fragment, never comment text.
                for part in d
                    .children()
                    .filter(|n| n.is_text())
                    .filter_map(|n| n.text())
                {
                    out.push_str(part);
                }
            }
            "tab" => out.push('\t'),
            "br" | "cr" => out.push('\n'),
            "noBreakHyphen" => out.push('\u{2011}'),
            _ => {}
        }
    }
    out
}

fn parse_odt_markdown(bytes: &[u8]) -> Result<String, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let xml = read_zip_xml(&mut archive, "content.xml")
        .ok_or_else(|| "ODT content.xml not found".to_owned())?;
    let doc = roxmltree::Document::parse(&xml).map_err(|e| e.to_string())?;
    let mut md = String::new();
    for node in doc.descendants() {
        if md.len() >= MAX_DOC_TEXT_BYTES {
            break;
        }
        match node.tag_name().name() {
            "h" => {
                let level = node
                    .attributes()
                    .find(|a| a.name() == "outline-level")
                    .and_then(|a| a.value().parse::<usize>().ok())
                    .unwrap_or(2)
                    .clamp(1, 6);
                let text: String = node
                    .descendants()
                    .filter(|n| n.is_text())
                    .filter_map(|n| n.text())
                    .collect();
                if !text.trim().is_empty() {
                    for _ in 0..level {
                        md.push('#');
                    }
                    md.push(' ');
                    md.push_str(text.trim());
                    md.push_str("\n\n");
                }
            }
            "p" => {
                let text: String = node
                    .descendants()
                    .filter(|n| n.is_text())
                    .filter_map(|n| n.text())
                    .collect();
                if !text.trim().is_empty() {
                    md.push_str(text.trim());
                    md.push_str("\n\n");
                }
            }
            _ => {}
        }
    }
    Ok(clean_invisible_text(&md))
}

fn parse_pptx_markdown(bytes: &[u8], labels: &PreviewLabels) -> Result<String, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let mut slide_names: Vec<(usize, String)> = Vec::new();
    for idx in 0..archive.len() {
        if let Ok(file) = archive.by_index_raw(idx) {
            let name = file.name().to_owned();
            if let Some(rest) = name.strip_prefix("ppt/slides/slide")
                && let Some(num_str) = rest.strip_suffix(".xml")
                && let Ok(num) = num_str.parse::<usize>()
            {
                slide_names.push((num, name));
            }
        }
    }
    slide_names.sort_by_key(|(num, _)| *num);

    let mut md = String::new();
    for (num, name) in slide_names.into_iter().take(100) {
        if md.len() >= MAX_DOC_TEXT_BYTES {
            break;
        }
        let Some(xml) = read_zip_xml(&mut archive, &name) else {
            continue;
        };
        let Ok(doc) = roxmltree::Document::parse(&xml) else {
            continue;
        };
        if !labels.slide.is_empty() {
            md.push_str(&format!("## {}\n\n", numbered(&labels.slide, num)));
        }
        for p in doc.descendants().filter(|n| n.tag_name().name() == "p") {
            let line: String = p
                .descendants()
                .filter(|n| n.tag_name().name() == "t")
                .filter_map(|n| n.text())
                .collect();
            if !line.trim().is_empty() {
                md.push_str("- ");
                md.push_str(line.trim());
                md.push('\n');
            }
        }
        md.push('\n');
    }
    if md.trim().is_empty() && !labels.no_text.is_empty() {
        Ok(format!("*{}*", labels.no_text))
    } else {
        Ok(clean_invisible_text(&md))
    }
}

fn parse_epub_markdown(
    bytes: &[u8],
    labels: &PreviewLabels,
) -> Result<(Option<String>, String), String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let container = read_zip_xml(&mut archive, "META-INF/container.xml")
        .ok_or_else(|| "EPUB container.xml not found".to_owned())?;
    let opf_path = roxmltree::Document::parse(&container)
        .ok()
        .and_then(|doc| {
            doc.descendants()
                .find(|n| n.tag_name().name() == "rootfile")
                .and_then(|n| n.attribute("full-path"))
                .map(str::to_owned)
        })
        .ok_or_else(|| "EPUB rootfile not found".to_owned())?;
    let opf_dir = opf_path
        .rsplit_once('/')
        .map(|(d, _)| format!("{d}/"))
        .unwrap_or_default();
    let opf_xml = read_zip_xml(&mut archive, &opf_path)
        .ok_or_else(|| "EPUB OPF file not found".to_owned())?;
    let opf_doc = roxmltree::Document::parse(&opf_xml).map_err(|e| e.to_string())?;

    let title = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "title")
        .and_then(|n| n.text())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let mut manifest: HashMap<String, String> = HashMap::new();
    for item in opf_doc
        .descendants()
        .filter(|n| n.tag_name().name() == "item")
    {
        if let (Some(id), Some(href)) = (item.attribute("id"), item.attribute("href")) {
            manifest.insert(id.to_owned(), format!("{opf_dir}{href}"));
        }
    }
    let mut md = String::new();
    if let Some(book_title) = &title {
        md.push_str("# ");
        md.push_str(book_title);
        md.push_str("\n\n");
    }
    for itemref in opf_doc
        .descendants()
        .filter(|n| n.tag_name().name() == "itemref")
        .take(30)
    {
        if md.len() >= MAX_DOC_TEXT_BYTES {
            if !labels.truncated.is_empty() {
                md.push_str(&format!("\n\n*{}*\n", labels.truncated));
            }
            break;
        }
        let Some(idref) = itemref.attribute("idref") else {
            continue;
        };
        let Some(href) = manifest.get(idref) else {
            continue;
        };
        let Some(xhtml) = read_zip_xml(&mut archive, href) else {
            continue;
        };
        let plain = strip_html_tags(&xhtml);
        if !plain.trim().is_empty() {
            md.push_str(plain.trim());
            md.push_str("\n\n---\n\n");
        }
    }
    Ok((title, clean_invisible_text(&md)))
}

fn push_markdown_table(md: &mut String, rows: &[Vec<String>]) {
    let Some(first) = rows.first() else {
        return;
    };
    let cols = rows
        .iter()
        .map(Vec::len)
        .max()
        .unwrap_or(first.len())
        .max(1);
    md.push('|');
    for c in 0..cols {
        md.push(' ');
        md.push_str(first.get(c).map_or("", String::as_str).trim());
        md.push_str(" |");
    }
    md.push('\n');
    md.push('|');
    for _ in 0..cols {
        md.push_str(" --- |");
    }
    md.push('\n');
    for row in rows.iter().skip(1) {
        md.push('|');
        for c in 0..cols {
            md.push(' ');
            md.push_str(row.get(c).map_or("", String::as_str).trim());
            md.push_str(" |");
        }
        md.push('\n');
    }
    md.push('\n');
}

fn parse_pdf_summary(bytes: &[u8]) -> PdfSummary {
    let version = bytes
        .get(5..8)
        .and_then(|s| std::str::from_utf8(s).ok())
        .filter(|s| s.chars().all(|c| c.is_ascii_digit() || c == '.'))
        .map(str::to_owned);
    // Rough page count from `/Type /Page` markers (excluding `/Pages`).
    let text_lossy = String::from_utf8_lossy(bytes);
    let mut pages = 0usize;
    let mut rest = text_lossy.as_ref();
    while let Some(pos) = rest.find("/Type") {
        let after = rest.get(pos + 5..).unwrap_or_default().trim_start();
        if let Some(after_page) = after.strip_prefix("/Page") {
            let next_char = after_page.chars().next();
            if !matches!(next_char, Some('s' | 'L' | 'M')) {
                pages = pages.saturating_add(1);
            }
        }
        rest = rest.get(pos + 5..).unwrap_or_default();
    }
    let title = extract_pdf_info_string(bytes, b"/Title");
    let author = extract_pdf_info_string(bytes, b"/Author");
    let extracted_text = extract_pdf_literal_text(&text_lossy);

    PdfSummary {
        version,
        page_estimate: (pages > 0).then_some(pages),
        title,
        author,
        extracted_text,
    }
}

fn extract_pdf_info_string(pdf: &[u8], key: &[u8]) -> Option<String> {
    let pos = pdf.windows(key.len()).position(|w| w == key)?;
    let mut rest = pdf.get(pos + key.len()..)?;
    while let Some(&b) = rest.first() {
        if b.is_ascii_whitespace() {
            rest = rest.get(1..)?;
        } else {
            break;
        }
    }
    let raw_bytes = if rest.starts_with(b"(") {
        parse_pdf_literal_bytes(rest.get(1..)?)?
    } else if rest.starts_with(b"<") && !rest.starts_with(b"<<") {
        parse_pdf_hex_bytes(rest.get(1..)?)?
    } else {
        return None;
    };
    let decoded = decode_pdf_string_bytes(&raw_bytes);
    let trimmed = decoded.trim();
    (!trimmed.is_empty()).then(|| clean_invisible_text(trimmed))
}

fn parse_pdf_literal_bytes(input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut depth = 1usize;
    let mut i = 0usize;
    while i < input.len() && out.len() < 4096 {
        let b = *input.get(i)?;
        i += 1;
        if b == b'\\' {
            let esc = *input.get(i)?;
            i += 1;
            match esc {
                b'n' => out.push(b'\n'),
                b'r' => out.push(b'\r'),
                b't' => out.push(b'\t'),
                b'b' => out.push(0x08),
                b'f' => out.push(0x0C),
                b'(' | b')' | b'\\' => out.push(esc),
                b'0'..=b'7' => {
                    let mut oct = u32::from(esc - b'0');
                    for _ in 0..2 {
                        if let Some(&d) = input.get(i)
                            && (b'0'..=b'7').contains(&d)
                        {
                            oct = oct * 8 + u32::from(d - b'0');
                            i += 1;
                        } else {
                            break;
                        }
                    }
                    out.push(u8::try_from(oct & 0xFF).unwrap_or(0));
                }
                _ => out.push(esc),
            }
        } else if b == b'(' {
            depth += 1;
            out.push(b);
        } else if b == b')' {
            depth -= 1;
            if depth == 0 {
                return Some(out);
            }
            out.push(b);
        } else {
            out.push(b);
        }
    }
    None
}

fn parse_pdf_hex_bytes(input: &[u8]) -> Option<Vec<u8>> {
    let end = input.iter().position(|&b| b == b'>')?;
    let hex_slice = input.get(..end)?;
    let mut nibbles = Vec::new();
    for &b in hex_slice {
        if b.is_ascii_whitespace() {
            continue;
        }
        let val = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => return None,
        };
        nibbles.push(val);
    }
    if nibbles.len() % 2 == 1 {
        nibbles.push(0);
    }
    let mut out = Vec::with_capacity(nibbles.len() / 2);
    for &[hi, lo] in nibbles.as_chunks::<2>().0 {
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn decode_pdf_string_bytes(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let body = bytes.get(2..).unwrap_or_default();
        let units: Vec<u16> = body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_be_bytes(pair))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let body = bytes.get(2..).unwrap_or_default();
        let units: Vec<u16> = body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_le_bytes(pair))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_owned();
    }
    let (decoded, _, _) = encoding_rs::WINDOWS_1252.decode(bytes);
    decoded.into_owned()
}

/// Heuristic check preventing binary containers/blobs mislabeled as `text/*`
/// from being decoded into garbage text.
fn looks_binary(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    // UTF-16 with BOM contains intentional NUL bytes.
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return false;
    }
    let sample = bytes.get(..bytes.len().min(4096)).unwrap_or(bytes);
    let mut suspicious = 0usize;
    for &b in sample {
        if b == 0 {
            return true;
        }
        if b < 0x20 && !matches!(b, b'\n' | b'\r' | b'\t' | 0x0C) {
            suspicious += 1;
        }
    }
    suspicious.saturating_mul(10) > sample.len()
}

/// Whether `bytes` name media instead of being it. A player would fetch what
/// the sender lists, which tells them the file was opened.
fn is_playlist(bytes: &[u8]) -> bool {
    let text = bytes
        .strip_prefix(b"\xEF\xBB\xBF")
        .unwrap_or(bytes)
        .trim_ascii_start();
    !looks_binary(bytes)
        || [b"#EXTM3U".as_slice(), b"<", b"["]
            .iter()
            .any(|start| text.starts_with(start))
}

/// Parses Chinese OFD (GB/T 33190) fixed-layout documents (e.g. e-invoices)
/// into both vector SVG page layouts and a structured Markdown text summary.
fn parse_ofd_preview(
    bytes: &[u8],
    fallback_title: &str,
    labels: &PreviewLabels,
) -> Result<ParsedPreview, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let ofd_xml = read_zip_xml(&mut archive, "OFD.xml")
        .ok_or_else(|| "OFD.xml not found inside archive".to_owned())?;
    let ofd_doc = roxmltree::Document::parse(&ofd_xml).map_err(|e| e.to_string())?;

    let mut title = None;
    let mut meta_lines: Vec<String> = Vec::new();
    if let Some(info) = ofd_doc
        .descendants()
        .find(|n| n.tag_name().name() == "DocInfo")
    {
        for child in info.children().filter(|n| n.is_element()) {
            let tag = child.tag_name().name();
            if tag == "CustomDatas" {
                for cd in child
                    .children()
                    .filter(|n| n.tag_name().name() == "CustomData")
                {
                    if let Some(name) = cd.attribute("Name")
                        && let Some(val) = cd.text().map(str::trim).filter(|s| !s.is_empty())
                    {
                        meta_lines.push(format!("- **{name}**: {val}"));
                    }
                }
            } else if let Some(val) = child.text().map(str::trim).filter(|s| !s.is_empty()) {
                if tag == "Title" {
                    title = Some(val.to_owned());
                }
                if matches!(
                    tag,
                    "Title" | "Author" | "Creator" | "CreationDate" | "Subject"
                ) {
                    meta_lines.push(format!("- **{tag}**: {val}"));
                }
            }
        }
    }

    let doc_root = ofd_doc
        .descendants()
        .find(|n| n.tag_name().name() == "DocRoot")
        .and_then(|n| n.text())
        .map(|s| s.trim().trim_start_matches('/').to_owned())
        .unwrap_or_else(|| "Doc_0/Document.xml".to_owned());
    let doc_dir = parent_zip_dir(&doc_root);
    let doc_xml = read_zip_xml(&mut archive, &doc_root)
        .ok_or_else(|| format!("OFD document root '{doc_root}' not found"))?;
    let doc = roxmltree::Document::parse(&doc_xml).map_err(|e| e.to_string())?;

    let default_box = doc
        .descendants()
        .find(|n| n.tag_name().name() == "PhysicalBox")
        .and_then(|n| n.text())
        .and_then(parse_ofd_box)
        .unwrap_or((0.0, 0.0, 210.0, 140.0));

    let mut templates: HashMap<String, String> = HashMap::new();
    for tpl in doc
        .descendants()
        .filter(|n| n.tag_name().name() == "TemplatePage")
    {
        if let (Some(id), Some(loc)) = (tpl.attribute("ID"), tpl.attribute("BaseLoc")) {
            templates.insert(id.to_owned(), resolve_zip_path(&doc_dir, loc));
        }
    }

    let mut page_locs: Vec<String> = Vec::new();
    for page in doc.descendants().filter(|n| n.tag_name().name() == "Page") {
        if let Some(loc) = page.attribute("BaseLoc") {
            page_locs.push(resolve_zip_path(&doc_dir, loc));
        }
    }
    if page_locs.is_empty() {
        page_locs.push(resolve_zip_path(&doc_dir, "Pages/Page_0/Content.xml"));
    }

    let mut pages = Vec::new();
    let mut summary_md = String::new();
    if let Some(t) = &title {
        summary_md.push_str("# ");
        summary_md.push_str(t);
        summary_md.push_str("\n\n");
    } else {
        summary_md.push_str("# ");
        summary_md.push_str(fallback_title);
        summary_md.push_str("\n\n");
    }
    if !meta_lines.is_empty() {
        for line in &meta_lines {
            summary_md.push_str(line);
            summary_md.push('\n');
        }
        summary_md.push('\n');
    }

    let mut template_budget = MAX_OFD_TEMPLATE_BYTES;
    for (page_idx, loc) in page_locs.into_iter().take(20).enumerate() {
        let Some(page_xml) = read_zip_xml(&mut archive, &loc) else {
            continue;
        };
        let Ok(page_doc) = roxmltree::Document::parse(&page_xml) else {
            continue;
        };
        let page_box = page_doc
            .descendants()
            .find(|n| n.tag_name().name() == "PhysicalBox")
            .and_then(|n| n.text())
            .and_then(parse_ofd_box)
            .unwrap_or(default_box);
        let width = page_box.2.max(10.0);
        let height = page_box.3.max(10.0);

        let mut svg_body = String::new();
        let mut text_items: Vec<(f32, f32, String)> = Vec::new();

        // Render referenced template layers (e.g. invoice grid/header) first.
        let tpl_ids: Vec<String> = page_doc
            .descendants()
            .filter(|n| n.tag_name().name() == "Template")
            .filter_map(|n| n.attribute("TemplateID").map(str::to_owned))
            .collect();
        for tid in tpl_ids {
            if let Some(tpl_path) = templates.get(&tid)
                && let Some(tpl_xml) = read_zip_xml(&mut archive, tpl_path)
            {
                let Some(left) = template_budget.checked_sub(tpl_xml.len()) else {
                    break;
                };
                template_budget = left;
                let Ok(tpl_doc) = roxmltree::Document::parse(&tpl_xml) else {
                    continue;
                };
                render_ofd_layer_tree(&tpl_doc, &mut svg_body, &mut text_items);
            }
        }
        // Render page content layer on top.
        render_ofd_layer_tree(&page_doc, &mut svg_body, &mut text_items);

        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped positive page dimensions in mm fit in u32"
        )]
        let width_mm = width.clamp(1.0, 2000.0).round() as u32;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped positive page dimensions in mm fit in u32"
        )]
        let height_mm = height.clamp(1.0, 2000.0).round() as u32;

        let svg_markup = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w_px:.1}" height="{h_px:.1}" viewBox="0 0 {width:.2} {height:.2}"><rect x="0" y="0" width="{width:.2}" height="{height:.2}" fill="white"/>{svg_body}</svg>"#,
            w_px = width * 4.0,
            h_px = height * 4.0,
        );
        pages.push(OfdPagePreview {
            svg_markup,
            width_mm,
            height_mm,
        });

        // Reconstruct reading-order text lines for summary tab.
        text_items.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
        if page_idx > 0 {
            summary_md.push_str(&format!(
                "\n## {}\n\n",
                numbered(&labels.page, page_idx + 1)
            ));
        }
        let mut last_y: Option<f32> = None;
        for (y, _x, txt) in text_items {
            if let Some(prev_y) = last_y {
                if (y - prev_y).abs() > 2.2 {
                    summary_md.push('\n');
                } else {
                    summary_md.push(' ');
                }
            }
            summary_md.push_str(&txt);
            last_y = Some(y);
        }
        summary_md.push('\n');
    }

    if pages.is_empty() {
        return Err("No renderable pages found in OFD document.".to_owned());
    }

    Ok(ParsedPreview::Ofd {
        title,
        pages,
        summary_markdown: clean_invisible_text(&summary_md),
    })
}

fn render_ofd_layer_tree(
    doc: &roxmltree::Document<'_>,
    svg: &mut String,
    text_items: &mut Vec<(f32, f32, String)>,
) {
    for node in doc.descendants() {
        match node.tag_name().name() {
            "PathObject" => render_ofd_path_object(node, svg),
            "TextObject" => render_ofd_text_object(node, svg, text_items),
            _ => {}
        }
    }
}

fn render_ofd_path_object(node: roxmltree::Node<'_, '_>, svg: &mut String) {
    let Some((bx, by, _, _)) = node.attribute("Boundary").and_then(parse_ofd_box) else {
        return;
    };
    let Some(abbr) = node
        .children()
        .find(|n| n.tag_name().name() == "AbbreviatedData")
        .and_then(|n| n.text())
    else {
        return;
    };
    let path_d = ofd_abbreviated_to_svg_path(abbr);
    if path_d.is_empty() {
        return;
    }
    let stroke_enabled = node
        .attribute("Stroke")
        .is_none_or(|v| !v.eq_ignore_ascii_case("false"));
    let fill_enabled = node
        .attribute("Fill")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let line_width = node
        .attribute("LineWidth")
        .and_then(|v| v.trim().parse::<f32>().ok())
        .unwrap_or(0.353)
        .clamp(0.1, 8.0);
    let stroke_color = if stroke_enabled {
        ofd_child_color(node, "StrokeColor").unwrap_or_else(|| "black".to_owned())
    } else {
        "none".to_owned()
    };
    let fill_color = if fill_enabled {
        ofd_child_color(node, "FillColor").unwrap_or_else(|| "black".to_owned())
    } else {
        "none".to_owned()
    };
    let transform = ofd_transform_attr(bx, by, node.attribute("CTM"));
    svg.push_str(&format!(
        r#"<path d="{path_d}" fill="{fill_color}" stroke="{stroke_color}" stroke-width="{line_width:.3}" transform="{transform}"/>"#
    ));
}

fn render_ofd_text_object(
    node: roxmltree::Node<'_, '_>,
    svg: &mut String,
    text_items: &mut Vec<(f32, f32, String)>,
) {
    let Some((bx, by, _, _)) = node.attribute("Boundary").and_then(parse_ofd_box) else {
        return;
    };
    let font_size = node
        .attribute("Size")
        .and_then(|v| v.trim().parse::<f32>().ok())
        .unwrap_or(3.2)
        .clamp(1.2, 48.0);
    let fill_color = ofd_child_color(node, "FillColor").unwrap_or_else(|| "black".to_owned());
    let transform = ofd_transform_attr(bx, by, node.attribute("CTM"));

    for tc in node
        .children()
        .filter(|n| n.tag_name().name() == "TextCode")
    {
        let Some(raw_text) = tc.text() else {
            continue;
        };
        if raw_text.trim().is_empty() {
            continue;
        }
        let tx = tc
            .attribute("X")
            .and_then(|v| v.trim().parse::<f32>().ok())
            .unwrap_or(0.0);
        let ty = tc
            .attribute("Y")
            .and_then(|v| v.trim().parse::<f32>().ok())
            .unwrap_or(font_size);
        let escaped = escape_xml_text(raw_text);
        svg.push_str(&format!(
            r#"<text x="{tx:.2}" y="{ty:.2}" font-size="{font_size:.2}" fill="{fill_color}" font-family="PingFang SC, Hiragino Sans GB, Microsoft YaHei, sans-serif" transform="{transform}">{escaped}</text>"#
        ));
        text_items.push((by + ty, bx + tx, raw_text.trim().to_owned()));
    }
}

fn ofd_transform_attr(bx: f32, by: f32, ctm: Option<&str>) -> String {
    if let Some(ctm_str) = ctm {
        let nums: Vec<f32> = ctm_str
            .split_whitespace()
            .filter_map(|s| s.parse::<f32>().ok())
            .collect();
        if let [a, b, c, d, e, f] = nums.as_slice() {
            return format!(
                "translate({bx:.2},{by:.2}) matrix({a:.4},{b:.4},{c:.4},{d:.4},{e:.2},{f:.2})"
            );
        }
    }
    format!("translate({bx:.2},{by:.2})")
}

fn ofd_child_color(node: roxmltree::Node<'_, '_>, tag: &str) -> Option<String> {
    let val = node
        .children()
        .find(|n| n.tag_name().name() == tag)
        .and_then(|n| n.attribute("Value"))?;
    let nums: Vec<u8> = val
        .split_whitespace()
        .filter_map(|s| s.parse::<u8>().ok())
        .collect();
    match nums.as_slice() {
        [r, g, b] => Some(format!("rgb({r},{g},{b})")),
        [gray] => Some(format!("rgb({gray},{gray},{gray})")),
        _ => None,
    }
}

fn ofd_abbreviated_to_svg_path(abbr: &str) -> String {
    let mut out = String::with_capacity(abbr.len() + 8);
    for token in abbr.split_whitespace() {
        match token {
            "S" | "M" => {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push('M');
            }
            "L" => {
                out.push(' ');
                out.push('L');
            }
            "Q" => {
                out.push(' ');
                out.push('Q');
            }
            "B" => {
                out.push(' ');
                out.push('C');
            }
            "C" => {
                out.push(' ');
                out.push('Z');
            }
            "A" => {
                out.push(' ');
                out.push('A');
            }
            other => {
                if other.parse::<f32>().is_ok() {
                    out.push(' ');
                    out.push_str(other);
                }
            }
        }
    }
    out
}

fn parse_ofd_box(raw: &str) -> Option<(f32, f32, f32, f32)> {
    let nums: Vec<f32> = raw
        .split_whitespace()
        .filter_map(|s| s.parse::<f32>().ok())
        .collect();
    match nums.as_slice() {
        [x, y, w, h] => Some((*x, *y, *w, *h)),
        _ => None,
    }
}

fn parent_zip_dir(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((dir, _)) => format!("{dir}/"),
        None => String::new(),
    }
}

fn resolve_zip_path(base_dir: &str, loc: &str) -> String {
    let trimmed = loc.trim();
    if let Some(abs) = trimmed.strip_prefix('/') {
        abs.to_owned()
    } else if trimmed.starts_with(base_dir) && !base_dir.is_empty() {
        trimmed.to_owned()
    } else {
        format!("{base_dir}{trimmed}")
    }
}

fn escape_xml_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}
fn extract_pdf_literal_text(pdf: &str) -> String {
    let mut out = String::new();
    let mut rest = pdf;
    while let Some(bt) = rest.find("BT") {
        if out.len() >= 16_384 {
            break;
        }
        let after_bt = rest.get(bt + 2..).unwrap_or_default();
        let Some(et) = after_bt.find("ET") else {
            break;
        };
        let block = after_bt.get(..et).unwrap_or_default();
        let mut chars = block.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '(' {
                let mut lit = String::new();
                let mut escaped = false;
                for c in chars.by_ref() {
                    if escaped {
                        lit.push(c);
                        escaped = false;
                    } else if c == '\\' {
                        escaped = true;
                    } else if c == ')' {
                        break;
                    } else if !c.is_control() || c == '\n' || c == '\t' {
                        lit.push(c);
                    }
                }
                if !lit.trim().is_empty() {
                    out.push_str(lit.trim());
                    out.push(' ');
                }
            }
        }
        if !out.ends_with('\n') && !out.is_empty() {
            out.push('\n');
        }
        rest = after_bt.get(et + 2..).unwrap_or_default();
    }
    clean_invisible_text(out.trim())
}

fn parse_eml_preview(bytes: &[u8]) -> Result<ParsedPreview, String> {
    let msg = mail_parser::MessageParser::default()
        .parse(bytes)
        .ok_or_else(|| "Unable to parse RFC 5322 email attachment.".to_owned())?;
    let subject = msg
        .subject()
        .map(clean_invisible_text)
        .unwrap_or_else(|| "(No subject)".to_owned());
    let from = format_mp_addresses(msg.from());
    let to = format_mp_addresses(msg.to());
    let date = msg.date().map(|d| d.to_rfc3339());
    let text_body = msg.body_text(0).map(|s| clean_invisible_text(&s));
    let sanitized_html = msg.body_html(0).map(|html| clean_html(&html));
    let inner_attachments = msg
        .attachments()
        .map(|part| {
            let name = part
                .attachment_name()
                .map(|n| sanitize_filename(Some(n), "attachment").name)
                .unwrap_or_else(|| "attachment".to_owned());
            let size = format_file_size(u64::try_from(part.decoded_len()).unwrap_or(u64::MAX));
            format!("{name} ({size})")
        })
        .collect();

    Ok(ParsedPreview::Email {
        subject,
        from,
        to,
        date,
        text_body,
        sanitized_html,
        inner_attachments,
    })
}

fn format_mp_addresses(addr: Option<mail_parser::AddressList<'_>>) -> String {
    let Some(addr) = addr else {
        return String::new();
    };
    addr.mailboxes()
        .filter_map(|item| {
            let email = item.address()?;
            match item.name() {
                Some(name) if !name.trim().is_empty() => Some(format!("{name} <{email}>")),
                _ => Some(email.to_owned()),
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn parse_ics_events(raw: &str) -> Vec<CalendarEventPreview> {
    let unfolded = unfold_ical_lines(raw);
    let mut events = Vec::new();
    let mut current: Option<CalendarEventPreview> = None;

    for line in unfolded.lines() {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("BEGIN:VEVENT") {
            current = Some(CalendarEventPreview {
                summary: "(Untitled event)".to_owned(),
                start: None,
                end: None,
                location: None,
                organizer: None,
                description: None,
            });
            continue;
        }
        if trimmed.eq_ignore_ascii_case("END:VEVENT") {
            if let Some(ev) = current.take() {
                events.push(ev);
            }
            continue;
        }
        let Some(ev) = current.as_mut() else {
            continue;
        };
        let Some((key_raw, val_raw)) = trimmed.split_once(':') else {
            continue;
        };
        let key = key_raw
            .split(';')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        let val = unescape_ical_text(val_raw.trim());
        if val.is_empty() {
            continue;
        }
        match key.as_str() {
            "SUMMARY" => ev.summary = val,
            "DTSTART" => ev.start = Some(val),
            "DTEND" => ev.end = Some(val),
            "LOCATION" => ev.location = Some(val),
            "ORGANIZER" => {
                ev.organizer = Some(
                    val.trim_start_matches("mailto:")
                        .trim_start_matches("MAILTO:")
                        .to_owned(),
                );
            }
            "DESCRIPTION" => ev.description = Some(val),
            _ => {}
        }
    }
    events
}

fn parse_vcf_cards(raw: &str) -> Vec<ContactCardPreview> {
    let unfolded = unfold_ical_lines(raw);
    let mut cards = Vec::new();
    let mut current: Option<ContactCardPreview> = None;

    for line in unfolded.lines() {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("BEGIN:VCARD") {
            current = Some(ContactCardPreview {
                full_name: "(Unnamed contact)".to_owned(),
                emails: Vec::new(),
                phones: Vec::new(),
                org: None,
                title: None,
            });
            continue;
        }
        if trimmed.eq_ignore_ascii_case("END:VCARD") {
            if let Some(card) = current.take() {
                cards.push(card);
            }
            continue;
        }
        let Some(card) = current.as_mut() else {
            continue;
        };
        let Some((key_raw, val_raw)) = trimmed.split_once(':') else {
            continue;
        };
        let key = key_raw
            .split(';')
            .next()
            .unwrap_or_default()
            .rsplit('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        let val = unescape_ical_text(val_raw.trim());
        if val.is_empty() {
            continue;
        }
        match key.as_str() {
            "FN" => card.full_name = val,
            "EMAIL" => card.emails.push(val),
            "TEL" => card.phones.push(val),
            "ORG" => card.org = Some(val.replace(';', " · ")),
            "TITLE" => card.title = Some(val),
            _ => {}
        }
    }
    cards
}

fn unfold_ical_lines(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for line in raw.replace("\r\n", "\n").lines() {
        if let Some(rest) = line.strip_prefix(' ').or_else(|| line.strip_prefix('\t')) {
            out.push_str(rest);
        } else {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(line);
        }
    }
    out
}

fn unescape_ical_text(input: &str) -> String {
    input
        .replace("\\n", "\n")
        .replace("\\N", "\n")
        .replace("\\,", ",")
        .replace("\\;", ";")
        .replace("\\\\", "\\")
}

fn json_to_tree(prefix: &str, value: &serde_json::Value, count: &mut usize) -> Vec<TreeNodeData> {
    if *count >= MAX_TREE_NODES {
        return Vec::new();
    }
    match value {
        serde_json::Value::Object(map) => map
            .iter()
            .filter_map(|(k, v)| {
                if *count >= MAX_TREE_NODES {
                    return None;
                }
                *count = count.saturating_add(1);
                let id = format!("{prefix}.{k}");
                let (label, children) = match v {
                    serde_json::Value::Object(inner) => (
                        format!("{k}: {{…}} ({})", inner.len()),
                        json_to_tree(&id, v, count),
                    ),
                    serde_json::Value::Array(arr) => (
                        format!("{k}: […] ({})", arr.len()),
                        json_to_tree(&id, v, count),
                    ),
                    _ => (format!("{k}: {v}"), Vec::new()),
                };
                Some(TreeNodeData {
                    id,
                    label,
                    children,
                })
            })
            .collect(),
        serde_json::Value::Array(arr) => arr
            .iter()
            .enumerate()
            .filter_map(|(idx, v)| {
                if *count >= MAX_TREE_NODES {
                    return None;
                }
                *count = count.saturating_add(1);
                let id = format!("{prefix}[{idx}]");
                let (label, children) = match v {
                    serde_json::Value::Object(inner) => (
                        format!("[{idx}] {{…}} ({})", inner.len()),
                        json_to_tree(&id, v, count),
                    ),
                    serde_json::Value::Array(inner) => (
                        format!("[{idx}] […] ({})", inner.len()),
                        json_to_tree(&id, v, count),
                    ),
                    _ => (format!("[{idx}] {v}"), Vec::new()),
                };
                Some(TreeNodeData {
                    id,
                    label,
                    children,
                })
            })
            .collect(),
        _ => {
            *count = count.saturating_add(1);
            vec![TreeNodeData {
                id: prefix.to_owned(),
                label: value.to_string(),
                children: Vec::new(),
            }]
        }
    }
}

fn xml_node_to_tree(node: roxmltree::Node<'_, '_>, id: &str, count: &mut usize) -> TreeNodeData {
    *count = count.saturating_add(1);
    let mut label = format!("<{}>", node.tag_name().name());
    let attrs: Vec<String> = node
        .attributes()
        .take(3)
        .map(|a| format!("{}={}", a.name(), a.value()))
        .collect();
    if !attrs.is_empty() {
        label.push_str(" [");
        label.push_str(&attrs.join(" "));
        label.push(']');
    }
    let has_elem_children = node.children().any(|n| n.is_element());
    if !has_elem_children && let Some(text) = node.text().map(str::trim).filter(|t| !t.is_empty()) {
        let snippet: String = text.chars().take(120).collect();
        label.push_str("  ");
        label.push_str(&snippet);
        if text.chars().count() > 120 {
            label.push('…');
        }
    }
    let mut children = Vec::new();
    for (idx, child) in node.children().filter(|n| n.is_element()).enumerate() {
        if *count >= MAX_TREE_NODES {
            break;
        }
        children.push(xml_node_to_tree(child, &format!("{id}.{idx}"), count));
    }
    TreeNodeData {
        id: id.to_owned(),
        label,
        children,
    }
}

/// Formats an XML element tree with clean 2-space indentation for source viewing.
fn format_xml_pretty(root: roxmltree::Node<'_, '_>) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    write_pretty_xml_node(root, 0, &mut out);
    out
}

fn write_pretty_xml_node(node: roxmltree::Node<'_, '_>, depth: usize, out: &mut String) {
    if out.len() > MAX_DOC_TEXT_BYTES || depth > 48 {
        return;
    }
    for _ in 0..depth {
        out.push_str("  ");
    }
    let name = node.tag_name().name();
    out.push('<');
    out.push_str(name);
    for attr in node.attributes() {
        out.push(' ');
        out.push_str(attr.name());
        out.push_str("=\"");
        out.push_str(&escape_xml_text(attr.value()));
        out.push('"');
    }
    let elem_children: Vec<_> = node.children().filter(|n| n.is_element()).collect();
    let text_val = node.text().map(str::trim).filter(|s| !s.is_empty());
    if elem_children.is_empty() {
        match text_val {
            Some(val) => {
                out.push('>');
                out.push_str(&escape_xml_text(val));
                out.push_str("</");
                out.push_str(name);
                out.push_str(">\n");
            }
            None => out.push_str("/>\n"),
        }
        return;
    }
    out.push_str(">\n");
    for child in elem_children {
        write_pretty_xml_node(child, depth + 1, out);
    }
    for _ in 0..depth {
        out.push_str("  ");
    }
    out.push_str("</");
    out.push_str(name);
    out.push_str(">\n");
}

fn strip_html_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let mut in_tag = false;
    for ch in html.chars() {
        if ch == '<' {
            in_tag = true;
            if !out.ends_with('\n') && !out.ends_with(' ') {
                out.push(' ');
            }
        } else if ch == '>' {
            in_tag = false;
        } else if !in_tag {
            out.push(ch);
        }
    }
    out
}

fn extension_of(name: &str) -> Option<String> {
    let (_, ext) = name.rsplit_once('.')?;
    (!ext.is_empty()).then(|| ext.to_ascii_lowercase())
}

fn is_raster_image(mime: &str, ext: Option<&str>) -> bool {
    matches!(
        mime,
        "image/png"
            | "image/jpeg"
            | "image/jpg"
            | "image/gif"
            | "image/webp"
            | "image/bmp"
            | "image/heic"
            | "image/heif"
            | "image/avif"
            | "image/tiff"
            | "image/x-icon"
            | "image/vnd.microsoft.icon"
            | "image/x-tga"
            | "image/x-portable-anymap"
            | "image/qoi"
            | "image/vnd.ms-dds"
            | "image/vnd.adobe.photoshop"
    ) || matches!(
        ext,
        Some(
            "png"
                | "jpg"
                | "jpeg"
                | "gif"
                | "webp"
                | "bmp"
                | "heic"
                | "heif"
                | "avif"
                | "tif"
                | "tiff"
                | "ico"
                | "tga"
                | "pbm"
                | "pgm"
                | "ppm"
                | "pnm"
                | "qoi"
                | "dds"
                | "psd"
        )
    )
}

fn raster_mime_from_ext(ext: Option<&str>) -> &'static str {
    match ext {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        Some("heic" | "heif") => "image/heic",
        Some("avif") => "image/avif",
        Some("tif" | "tiff") => "image/tiff",
        Some("ico") => "image/x-icon",
        Some("tga") => "image/x-tga",
        Some("pbm" | "pgm" | "ppm" | "pnm") => "image/x-portable-anymap",
        Some("qoi") => "image/qoi",
        Some("dds") => "image/vnd.ms-dds",
        Some("psd") => "image/vnd.adobe.photoshop",
        _ => "image/png",
    }
}

fn is_video(mime: &str, ext: Option<&str>) -> bool {
    mime.starts_with("video/")
        || matches!(
            ext,
            Some(
                "mp4"
                    | "m4v"
                    | "mov"
                    | "webm"
                    | "mkv"
                    | "avi"
                    | "3gp"
                    | "3g2"
                    | "mpg"
                    | "mpeg"
                    | "ogv"
            )
        )
}

fn video_mime_from_ext(ext: Option<&str>) -> &'static str {
    match ext {
        Some("mov") => "video/quicktime",
        Some("webm") => "video/webm",
        Some("mkv") => "video/x-matroska",
        Some("avi") => "video/x-msvideo",
        Some("3gp") => "video/3gpp",
        Some("3g2") => "video/3gpp2",
        Some("mpg" | "mpeg") => "video/mpeg",
        Some("ogv") => "video/ogg",
        _ => "video/mp4",
    }
}

fn is_audio(mime: &str, ext: Option<&str>) -> bool {
    mime.starts_with("audio/")
        || matches!(
            ext,
            Some(
                "mp3"
                    | "m4a"
                    | "aac"
                    | "wav"
                    | "ogg"
                    | "oga"
                    | "flac"
                    | "opus"
                    | "aif"
                    | "aiff"
                    | "caf"
                    | "amr"
            )
        )
}

fn audio_mime_from_ext(ext: Option<&str>) -> &'static str {
    match ext {
        Some("mp3") => "audio/mpeg",
        Some("m4a" | "aac") => "audio/mp4",
        Some("wav") => "audio/wav",
        Some("ogg" | "oga" | "opus") => "audio/ogg",
        Some("flac") => "audio/flac",
        Some("aif" | "aiff") => "audio/aiff",
        Some("caf") => "audio/x-caf",
        Some("amr") => "audio/amr",
        _ => "audio/mpeg",
    }
}

fn code_language_for(ext: Option<&str>, mime: &str) -> Option<&'static str> {
    if let Some(ext) = ext {
        let lang = match ext {
            "rs" => Some("rust"),
            "ts" => Some("typescript"),
            "tsx" => Some("tsx"),
            "js" | "mjs" | "cjs" => Some("javascript"),
            "jsx" => Some("jsx"),
            "py" | "pyi" => Some("python"),
            "go" => Some("go"),
            "java" => Some("java"),
            "kt" | "kts" => Some("kotlin"),
            "swift" => Some("swift"),
            "c" | "h" => Some("c"),
            "cc" | "cpp" | "cxx" | "hpp" | "hxx" => Some("cpp"),
            "cs" => Some("csharp"),
            "rb" => Some("ruby"),
            "php" => Some("php"),
            "sql" => Some("sql"),
            "sh" | "bash" | "zsh" => Some("bash"),
            "fish" => Some("fish"),
            "ps1" => Some("powershell"),
            "yaml" | "yml" => Some("yaml"),
            "toml" => Some("toml"),
            "ini" | "cfg" | "conf" | "env" | "properties" => Some("ini"),
            "css" => Some("css"),
            "scss" | "sass" => Some("scss"),
            "less" => Some("less"),
            "lua" => Some("lua"),
            "r" => Some("r"),
            "dart" => Some("dart"),
            "zig" => Some("zig"),
            "proto" => Some("protobuf"),
            "graphql" | "gql" => Some("graphql"),
            "nix" => Some("nix"),
            "tex" | "latex" => Some("latex"),
            "dockerfile" => Some("dockerfile"),
            "makefile" | "mk" => Some("makefile"),
            "txt" | "log" | "text" | "asc" | "pem" | "pub" => Some("plaintext"),
            _ => None,
        };
        if lang.is_some() {
            return lang;
        }
    }
    match mime {
        "application/javascript" | "text/javascript" => Some("javascript"),
        "application/typescript" => Some("typescript"),
        "application/x-yaml" | "text/yaml" => Some("yaml"),
        "application/toml" => Some("toml"),
        "application/sql" => Some("sql"),
        "application/x-sh" | "text/x-shellscript" => Some("bash"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use fluxmail_proto::PartId;

    use super::*;

    fn make_att(name: &str, mime: &str, size: u64, location: AttachmentLocation) -> Attachment {
        Attachment {
            part: PartId("2".to_owned()),
            name: Some(name.to_owned()),
            mime_type: mime.to_owned(),
            size,
            content_id: None,
            inline: false,
            location,
        }
    }

    #[test]
    fn plans_prefix_range_for_large_code_and_tail_range_for_remote_zip() {
        let log_att = make_att(
            "server.log",
            "text/plain",
            5 * 1024 * 1024,
            AttachmentLocation::Remote,
        );
        assert_eq!(
            plan_fetch_strategy(&log_att, false),
            FetchStrategy::PrefixRange(TEXT_PREFIX_BYTES)
        );
        assert_eq!(plan_fetch_strategy(&log_att, true), FetchStrategy::Full);

        let remote_zip = make_att(
            "release.zip",
            "application/zip",
            10 * 1024 * 1024,
            AttachmentLocation::Remote,
        );
        assert_eq!(
            plan_fetch_strategy(&remote_zip, false),
            FetchStrategy::ZipTailRange(ZIP_TAIL_WINDOW_BYTES)
        );

        let local_zip = make_att(
            "release.zip",
            "application/zip",
            10 * 1024 * 1024,
            AttachmentLocation::LocalMessage,
        );
        assert_eq!(plan_fetch_strategy(&local_zip, false), FetchStrategy::Full);
    }

    #[test]
    fn parses_zip_central_directory_from_tail_slice() {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("docs/readme.md", opts).unwrap();
            zw.write_all(b"# Hello Zip").unwrap();
            zw.start_file("src/main.rs", opts).unwrap();
            zw.write_all(b"fn main() {}").unwrap();
            zw.finish().unwrap();
        }
        let zip_bytes = buf.into_inner();
        let parsed = parse_zip_central_directory_from_tail(
            &zip_bytes,
            u64::try_from(zip_bytes.len()).unwrap(),
        )
        .unwrap();
        let ParsedPreview::Archive {
            entries,
            remote_listing_only,
            ..
        } = parsed
        else {
            panic!("expected archive preview");
        };
        assert!(remote_listing_only);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path, "docs/readme.md");
        assert_eq!(entries[1].path, "src/main.rs");

        let extracted =
            extract_archive_entry(&zip_bytes, ArchiveFormat::Zip, "docs/readme.md").unwrap();
        assert_eq!(extracted, b"# Hello Zip");
    }

    fn shown(name: &str, mime: &str, bytes: &[u8]) -> Result<ParsedPreview, String> {
        let size = u64::try_from(bytes.len()).unwrap();
        let file = make_att(name, mime, size, AttachmentLocation::Cached);
        parse_attachment_preview(&file, bytes, false, None, &labels("en"))
    }

    #[test]
    fn an_office_name_over_other_content_shows_the_content() {
        let ParsedPreview::Table { sheets, .. } = shown(
            "export.xls",
            "application/vnd.ms-excel",
            b"Name\tCity\nAda\tLondon\n",
        )
        .unwrap() else {
            panic!("expected a table");
        };
        assert_eq!(sheets[0].headers, ["Name", "City"]);
        assert_eq!(sheets[0].rows, [["Ada", "London"]]);

        let html = shown(
            "report.xls",
            "application/vnd.ms-excel",
            b"<html><body><table><tr><td>42</td></tr></table></body></html>",
        );
        assert!(matches!(html, Ok(ParsedPreview::Html { sanitized_html })
            if sanitized_html.contains("42")));

        let rtf = shown(
            "letter.doc",
            "application/msword",
            br"{\rtf1\ansi\ansicpg936 \'c4\'fa\'ba\'c3 *all*\par}",
        );
        assert!(
            matches!(rtf, Ok(ParsedPreview::RichDocument { markdown, .. })
            if markdown == "\u{60a8}\u{597d} \\*all\\*\n\n")
        );

        // A private key shares its extension with Keynote.
        let key = shown("server.key", "", b"-----BEGIN PRIVATE KEY-----\n");
        assert!(matches!(key, Ok(ParsedPreview::Code { .. })));
    }

    #[test]
    fn an_unknown_type_shows_as_text_only_when_it_is_text() {
        let octets = "application/octet-stream";
        assert!(matches!(
            shown("settings.unknownext", octets, "配置 = 1\n".as_bytes()),
            Ok(ParsedPreview::Code { source, .. }) if source == "配置 = 1\n"
        ));
        assert!(matches!(
            shown("firmware.unknownext", octets, &[0, 1, 2, 3]),
            Ok(ParsedPreview::Unsupported { .. })
        ));

        let file = |name, size| make_att(name, octets, size, AttachmentLocation::Remote);
        let large = 10 * 1024 * 1024;
        assert_eq!(
            plan_fetch_strategy(&file("dump.unknownext", large), false),
            FetchStrategy::PrefixRange(TEXT_PREFIX_BYTES)
        );
        assert_eq!(
            plan_fetch_strategy(&file("setup.exe", large), false),
            FetchStrategy::MetadataOnly
        );
        assert!(shows_from_prefix(&file("dump", large), b"plain text"));
        assert!(!shows_from_prefix(&file("scan", large), b"%PDF-1.7\n"));
    }

    #[test]
    fn compressed_files_and_tars_open_with_every_codec() {
        let mut tar = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(5);
        header.set_cksum();
        tar.append_data(&mut header, "docs/a.txt", &b"hello"[..])
            .unwrap();
        let tar = tar.into_inner().unwrap();

        let bzip = |data: &[u8]| {
            let mut out = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
            out.write_all(data).unwrap();
            out.finish().unwrap()
        };
        let gzip = |data: &[u8]| {
            let mut out = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            out.write_all(data).unwrap();
            out.finish().unwrap()
        };
        let zstd = |data: &[u8]| {
            ruzstd::encoding::compress_to_vec(data, ruzstd::encoding::CompressionLevel::Fastest)
        };
        // "hello\n", made by `xz`.
        let xz = {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD
                .decode(
                    "/Td6WFoAAATm1rRGBMAKBiEBFgAAAAAAAAAAAKowjqYBAAVoZWxsbwoAAAClYJfxlPb94AABJgY6\
                     kzsKH7bzfQEAAAAABFla",
                )
                .unwrap()
        };

        for (name, bytes) in [
            ("files.tar.gz", gzip(&tar)),
            ("files.tar.bz2", bzip(&tar)),
            ("files.tzst", zstd(&tar)),
        ] {
            let Ok(ParsedPreview::Archive { entries, .. }) = shown(name, "", &bytes) else {
                panic!("{name} did not open");
            };
            assert_eq!(entries[0].path, "docs/a.txt", "{name}");
            let file = make_att(name, "", 1, AttachmentLocation::Cached);
            let kind = archive_kind(&file, &bytes);
            let entry = extract_archive_entry(&bytes, kind, "docs/a.txt").unwrap();
            assert_eq!(entry, b"hello", "{name}");
        }
        for (name, bytes, content) in [
            ("a.txt.gz", gzip(b"hello"), &b"hello"[..]),
            ("a.txt.bz2", bzip(b"hello"), b"hello"),
            ("a.txt.zst", zstd(b"hello"), b"hello"),
            ("a.txt.xz", xz, b"hello\n"),
        ] {
            let Ok(ParsedPreview::Archive { entries, .. }) = shown(name, "", &bytes) else {
                panic!("{name} did not open");
            };
            assert_eq!(entries[0].path, "a.txt", "{name}");
            assert_eq!(entries[0].size, u64::try_from(content.len()).unwrap());
            let file = make_att(name, "", 1, AttachmentLocation::Cached);
            let kind = archive_kind(&file, &bytes);
            assert_eq!(
                extract_archive_entry(&bytes, kind, "a.txt").unwrap(),
                content
            );
        }
    }

    #[test]
    fn decodes_gb18030_chinese_text_without_mojibake() {
        let (encoded, _, _) = encoding_rs::GB18030.encode("附件预览测试内容");
        let (decoded, charset) = decode_text_bytes(&encoded, false);
        assert_eq!(decoded, "附件预览测试内容");
        assert_eq!(charset, "gb18030");
    }

    #[test]
    fn a_file_cut_inside_a_character_keeps_its_encoding() {
        let whole = "你好".as_bytes();
        let cut = &whole[..whole.len() - 1];
        assert_eq!(decode_text_bytes(cut, true), ("你".to_owned(), "UTF-8"));
        let (whole, _, _) = encoding_rs::GB18030.encode("你好");
        let cut = &whole[..whole.len() - 1];
        assert_eq!(decode_text_bytes(cut, true), ("你".to_owned(), "gb18030"));
        // A whole file that ends in a Latin letter loses nothing.
        let (whole, _, _) = encoding_rs::WINDOWS_1252.encode("café");
        assert_eq!(
            decode_text_bytes(&whole, false),
            ("café".to_owned(), "windows-1252")
        );
    }

    fn labels(tag: &str) -> PreviewLabels {
        let translations = crate::i18n::translations();
        PreviewLabels::read(|key| translations.translate(tag, key, &[]))
    }

    #[test]
    fn review_probe_compare_preserves_display_changing_characters() {
        use super::paragraphs::{compare, read};
        let text = make_att(
            "contract.txt",
            "text/plain",
            0,
            AttachmentLocation::LocalMessage,
        );
        let doc = make_att(
            "contract.docx",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            0,
            AttachmentLocation::LocalMessage,
        );
        let word = |line: &str| {
            zipped(&[(
                "word/document.xml",
                &format!("<document><body><p><r><t>{line}</t></r></p></body></document>"),
            )])
        };
        let a = "Pay USD 123.00";
        let b = "Pay USD \u{202E}123\u{202C}.00";
        let identical =
            |file: &Attachment, old: &[u8], new: &[u8]| match (read(file, old), read(file, new)) {
                (Ok(x), Ok(y)) => compare(&x, &y).is_empty(),
                _ => false,
            };
        let result = (
            identical(&text, a.as_bytes(), b.as_bytes()),
            identical(&doc, &word(a), &word(b)),
        );
        assert_eq!(
            result,
            (false, false),
            "display-affecting Unicode stripped before comparing TXT and DOCX"
        );
        let blocked = Err("attachments.versions.direction");
        assert_eq!(read(&text, b.as_bytes()), blocked);
        assert_eq!(read(&doc, &word(b)), blocked);
        assert_eq!(read(&doc, &word("Pay USD &#x202E;123&#x202C;.00")), blocked);
        let split = word("Pay USD <!--x-->123.00");
        let changed = word("Pay USD <!--x-->&#x202E;123&#x202C;.00");
        assert_eq!(
            (read(&doc, &split), read(&doc, &changed)),
            (Ok(vec![a.to_owned()]), blocked.clone())
        );
        let cdata = word("<!--x-->Pay USD 1<!--comment-->2<![CDATA[3.]]>00");
        assert_eq!(read(&doc, &cdata).unwrap(), [a]);
        assert_eq!(
            parse_docx_markdown(&cdata, &labels("en")).unwrap().trim(),
            a
        );
        assert_eq!(
            read(
                &doc,
                &word("Pay USD <!--x--><![CDATA[\u{202E}123\u{202C}]]>.00")
            ),
            blocked
        );
        let long = word(&format!("1<!--x-->{}", "2".repeat(MAX_DOC_TEXT_BYTES)));
        assert_eq!(read(&doc, &long), Err("attachments.versions.large"));
        let utf16: Vec<_> = std::iter::once(0xfeff)
            .chain(b.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(read(&text, &utf16), blocked);
        assert_eq!(decode_text_bytes(&utf16, false).0, a);
        for control in [
            '\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{2066}', '\u{2069}',
        ] {
            assert_eq!(read(&text, format!("USD {control}25").as_bytes()), blocked);
        }
        let rtl = "المبلغ 123";
        assert_eq!(read(&doc, &word(rtl)).unwrap(), [rtl]);
        assert_eq!(read(&text, rtl.as_bytes()).unwrap(), [rtl]);
    }

    #[test]
    fn comparing_document_paragraphs_keeps_repeated_clauses_and_rejects_scans() {
        use super::paragraphs::{compare, read};
        let text = make_att(
            "contract.txt",
            "text/plain",
            0,
            AttachmentLocation::LocalMessage,
        );
        let doc = make_att(
            "offer.docx",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            0,
            AttachmentLocation::LocalMessage,
        );
        let word = |body: &str| {
            zipped(&[(
                "word/document.xml",
                &format!("<document><body>{body}</body></document>"),
            )])
        };
        let previous = read(
            &text,
            "Tax included\r\n\r\nPay in 30 days\nTax included".as_bytes(),
        )
        .unwrap();
        let current = read(&doc, &word("<p><t>Tax included</t></p><p><t>Pay in </t><t>60 days</t></p><p><t>Tax included</t></p>")).unwrap();
        let changes = compare(&previous, &current);
        let detail = changes
            .iter()
            .map(|c| (c.added, c.number, c.text.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            detail,
            [(false, 2, "Pay in 30 days"), (true, 2, "Pay in 60 days")]
        );
        assert!(compare(&previous, &previous).is_empty());
        assert!(read(&doc, &word("<p><t>Label</t><drawing/></p>")).is_err());
        assert!(read(&doc, &word("<p><ins><t>Pending revision</t></ins></p>")).is_err());
        assert!(read(&text, "a\n".repeat(2049).as_bytes()).is_err());
        assert!(read(&text, b"\0\x01\x02").is_err());
        for inline in [
            r#"<sym char="20AC"/>"#,
            r#"<fldSimple instr="=60"><t>30</t></fldSimple>"#,
            r#"<footnoteReference id="3"/>"#,
            "<oMath/>",
        ] {
            let body = format!("<p><t>Payment</t>{inline}<t>100</t></p>");
            assert!(read(&doc, &word(&body)).is_err(), "{inline}");
        }
        assert_eq!(
            read(
                &doc,
                &word("<p><t>A</t><noBreakHyphen/><t>30</t><cr/><t>net</t></p>")
            )
            .unwrap(),
            ["A\u{2011}30\nnet"]
        );
    }

    fn zipped(files: &[(&str, &str)]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, content) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(content.as_bytes()).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    #[test]
    fn search_excludes_invented_column_numbers_slide_titles_and_empty_document_notes() {
        let labels = PreviewLabels::for_search();
        let empty = zipped(&[("word/document.xml", "<document><body/></document>")]);
        assert!(parse_docx_markdown(&empty, &labels).unwrap().is_empty());
        let slides = zipped(&[(
            "ppt/slides/slide17.xml",
            "<slide><p><t>Plan</t></p></slide>",
        )]);
        let text = parse_pptx_markdown(&slides, &labels).unwrap();
        assert!(text.contains("Plan") && !text.contains("17"));
        let csv = parse_csv_sheet(",Price\nLunch,14", b',', "data.csv", &labels).unwrap();
        assert_eq!(csv.headers, ["", "Price"]);
    }

    /// The first column of a workbook with a header and `cells`.
    fn xlsx_column(workbook_pr: &str, cells: &[(&str, &str)]) -> Vec<String> {
        let rows: String = cells
            .iter()
            .enumerate()
            .map(|(row, (style, value))| {
                let row = row + 2;
                format!("<row r=\"{row}\"><c r=\"A{row}\" s=\"{style}\"><v>{value}</v></c></row>")
            })
            .collect();
        let bytes = zipped(&[
            (
                "xl/workbook.xml",
                &format!(
                    "<workbook xmlns:r=\"r\"><workbookPr {workbook_pr}/><sheets>\
                     <sheet name=\"Plan\" r:id=\"rId1\"/></sheets></workbook>"
                ),
            ),
            (
                "xl/_rels/workbook.xml.rels",
                "<Relationships><Relationship Id=\"rId1\" Target=\"worksheets/sheet1.xml\"/>\
                 </Relationships>",
            ),
            (
                "xl/styles.xml",
                "<styleSheet><numFmts><numFmt numFmtId=\"164\" \
                 formatCode=\"yyyy&quot;年&quot;m&quot;月&quot;d&quot;日&quot; hh:mm\"/>\
                 <numFmt numFmtId=\"165\" formatCode=\"[Red]0.00&quot;d&quot;\"/></numFmts>\
                 <cellXfs><xf numFmtId=\"0\"/><xf numFmtId=\"14\"/><xf numFmtId=\"164\"/>\
                 <xf numFmtId=\"165\"/><xf numFmtId=\"20\"/><xf numFmtId=\"46\"/></cellXfs>\
                 </styleSheet>",
            ),
            (
                "xl/worksheets/sheet1.xml",
                &format!(
                    "<worksheet><sheetData><row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>When\
                     </t></is></c></row>{rows}</sheetData></worksheet>"
                ),
            ),
        ]);
        let sheets = parse_xlsx_sheets(&bytes, &labels("en")).unwrap();
        sheets[0].rows.iter().map(|row| row[0].clone()).collect()
    }

    #[test]
    fn excel_dates_show_as_dates_and_other_numbers_stay() {
        let shown = xlsx_column(
            "",
            &[
                ("0", "46381"),
                ("1", "46381"),
                ("2", "46381.628472222219"),
                ("3", "46381"),
                ("4", "0.5"),
                ("5", "1.5"),
                ("1", "59"),
                ("1", "61"),
            ],
        );
        assert_eq!(
            shown,
            [
                "46381",
                "2026-12-25",
                "2026-12-25 15:05",
                "46381",
                "12:00",
                "36:00",
                "1900-02-28",
                "1900-03-01",
            ]
        );
        assert_eq!(
            xlsx_column("date1904=\"1\"", &[("1", "44919"), ("1", "0")]),
            ["2026-12-25", "1904-01-01"]
        );
    }

    /// A ZIP with an entry named by the bytes `raw` lists it as `shown`,
    /// whole or from its tail, and opens it by that name.
    fn assert_zip_entry_shows_as(raw: &[u8], shown: &str) {
        // The writer marks names as UTF-8, so a placeholder of the same
        // length takes the bytes other programs write.
        let placeholder = "x".repeat(raw.len());
        let mut bytes = zipped(&[(&placeholder, "第三季度"), ("readme.txt", "hello")]);
        let mut replaced = 0;
        for at in 0..bytes.len() - raw.len() {
            if bytes[at..].starts_with(placeholder.as_bytes()) {
                bytes[at..at + raw.len()].copy_from_slice(raw);
                replaced += 1;
            }
        }
        assert_eq!(replaced, 2);
        let size = u64::try_from(bytes.len()).unwrap();
        let whole = parse_archive_listing(&bytes, ArchiveFormat::Zip, "names.zip").unwrap();
        for listing in [
            parse_zip_central_directory_from_tail(&bytes[10..], size).unwrap(),
            whole,
        ] {
            let ParsedPreview::Archive { entries, .. } = listing else {
                panic!("expected archive preview");
            };
            assert_eq!(entries[0].path, shown);
            let opened =
                extract_archive_entry(&bytes, ArchiveFormat::Zip, &entries[0].path).unwrap();
            assert_eq!(opened, "第三季度".as_bytes());
        }
    }

    #[test]
    fn a_remote_zip_with_chinese_names_lists_and_opens_them() {
        // The second name also has a character outside GB2312.
        for name in ["报告.txt", "朱镕基.txt"] {
            let (raw, _, _) = encoding_rs::GB18030.encode(name);
            assert_zip_entry_shows_as(&raw, name);
        }
    }

    #[test]
    fn an_older_zip_with_western_names_lists_and_opens_them() {
        assert_zip_entry_shows_as(b"\x9Abersicht.pdf", "Übersicht.pdf");
        assert_zip_entry_shows_as(b"M\x81ller.txt", "Müller.txt");
        assert_zip_entry_shows_as(b"Gr\x94\xE1e.txt", "Größe.txt");
        assert_zip_entry_shows_as(b"compa\xA4\xA1a.pdf", "compañía.pdf");
        assert_zip_entry_shows_as(b"N\xA3\xA4ez.pdf", "Núñez.pdf");
    }

    #[test]
    fn what_the_preview_adds_to_slides_is_in_the_shown_language() {
        let bytes = zipped(&[("ppt/slides/slide2.xml", "<sld><p><t>Roadmap</t></p></sld>")]);
        let deck = make_att(
            "deck.pptx",
            "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            200,
            AttachmentLocation::LocalMessage,
        );
        let parsed = parse_attachment_preview(&deck, &bytes, false, None, &labels("zh")).unwrap();
        let ParsedPreview::RichDocument { markdown, note, .. } = parsed else {
            panic!("expected rich doc");
        };
        assert_eq!(note.as_deref(), Some("仅显示幻灯片文字"));
        assert!(markdown.contains("## 第 2 张幻灯片"));
        assert!(markdown.contains("Roadmap"));
        assert!(!markdown.contains("Slide"));
    }

    #[test]
    fn parses_csv_xlsx_docx_and_ics() {
        let csv_att = make_att(
            "metrics.csv",
            "text/csv",
            40,
            AttachmentLocation::LocalMessage,
        );
        let parsed = parse_attachment_preview(
            &csv_att,
            b"name,score\nAlice,95\nBob,88\n",
            false,
            None,
            &labels("en"),
        )
        .unwrap();
        let ParsedPreview::Table { sheets, .. } = parsed else {
            panic!("expected table");
        };
        assert_eq!(sheets[0].headers, vec!["name", "score"]);
        assert_eq!(sheets[0].rows.len(), 2);

        // Minimal DOCX
        let mut docx_buf = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut docx_buf);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("word/document.xml", opts).unwrap();
            zw.write_all(br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Quarterly Report</w:t></w:r></w:p><w:p><w:r><w:t>Revenue grew 20%.</w:t></w:r></w:p></w:body></w:document>"#).unwrap();
            zw.finish().unwrap();
        }
        let docx_att = make_att(
            "q4.docx",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            200,
            AttachmentLocation::LocalMessage,
        );
        let docx_parsed = parse_attachment_preview(
            &docx_att,
            &docx_buf.into_inner(),
            false,
            None,
            &labels("en"),
        )
        .unwrap();
        let ParsedPreview::RichDocument { markdown, .. } = docx_parsed else {
            panic!("expected rich doc");
        };
        assert!(markdown.contains("# Quarterly Report"));
        assert!(markdown.contains("Revenue grew 20%."));

        // Minimal ICS
        let ics = b"BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nSUMMARY:Design Sync\r\nDTSTART:20261215T090000Z\r\nLOCATION:Room A\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let ics_att = make_att(
            "invite.ics",
            "text/calendar",
            120,
            AttachmentLocation::LocalMessage,
        );
        let ics_parsed =
            parse_attachment_preview(&ics_att, ics, false, None, &labels("en")).unwrap();
        let ParsedPreview::Calendar { events, .. } = ics_parsed else {
            panic!("expected calendar");
        };
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].summary, "Design Sync");
        assert_eq!(events[0].location.as_deref(), Some("Room A"));
    }

    #[test]
    fn an_svg_named_as_a_photo_is_never_shown_as_one() {
        let photo = make_att(
            "photo.png",
            "image/png",
            200,
            AttachmentLocation::LocalMessage,
        );
        let parse =
            |bytes: &[u8]| parse_attachment_preview(&photo, bytes, false, None, &labels("en")).ok();
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="9"/></svg>"#;
        for file in [
            svg.to_owned(),
            format!("\u{FEFF}\n<!-- a comment first --><!DOCTYPE svg>{svg}"),
        ] {
            assert!(
                !matches!(
                    parse(file.as_bytes()),
                    Some(ParsedPreview::ImageInline { .. } | ParsedPreview::ImageFile { .. })
                ),
                "{file}"
            );
        }
        let Some(ParsedPreview::Svg { sanitized_markup }) = parse(svg.as_bytes()) else {
            panic!("expected an SVG");
        };
        assert!(sanitized_markup.contains("<rect"));

        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gzip.write_all(svg.replace("<rect", "<script>x()</script><rect").as_bytes())
            .unwrap();
        let Some(ParsedPreview::Svg { sanitized_markup }) = parse(&gzip.finish().unwrap()) else {
            panic!("expected an SVG");
        };
        assert!(sanitized_markup.contains("<rect"));
        assert!(!sanitized_markup.contains("script"));

        // The type may hold one too, which `data:{type};base64,` would open.
        let typed = make_att(
            "photo.png",
            "image/svg+xml,%3Csvg/%3E",
            200,
            AttachmentLocation::LocalMessage,
        );
        assert_eq!(
            classify_format(&typed, Some("image/png")),
            AttachmentFormat::Image {
                mime: "image/png".to_owned()
            }
        );
    }

    #[test]
    fn a_workbook_cannot_multiply_one_string_into_gigabytes() {
        let long = "x".repeat(100 * 1024);
        let cells: String = ('A'..='Z')
            .map(|column| format!("<c r=\"{column}1\" t=\"s\"><v>0</v></c>"))
            .collect();
        let rows = format!("<row>{cells}</row>").repeat(60);
        let xlsx = zipped(&[
            (
                "xl/sharedStrings.xml",
                &format!("<sst><si><t>{long}</t></si></sst>"),
            ),
            (
                "xl/worksheets/sheet1.xml",
                &format!("<worksheet>{rows}</worksheet>"),
            ),
        ]);
        let row = format!(
            "<table-row><table-cell number-columns-repeated=\"64\">{long}</table-cell></table-row>"
        );
        let ods = zipped(&[(
            "content.xml",
            &format!("<doc><table name=\"a\">{}</table></doc>", row.repeat(20)),
        )]);
        for (name, bytes) in [("book.xlsx", xlsx), ("book.ods", ods)] {
            let ParsedPreview::Table { sheets, .. } = shown(name, "", &bytes).unwrap() else {
                panic!("{name} is a table");
            };
            let sheet = sheets.first().unwrap();
            let text: usize = sheet
                .headers
                .iter()
                .chain(sheet.rows.iter().flatten())
                .map(String::len)
                .sum();
            assert!(sheet.truncated, "{name}");
            assert!(
                text <= MAX_SHEET_TEXT_BYTES + MAX_TABLE_COLS * MAX_CELL_CHARS,
                "{name}: {text}"
            );
        }
    }

    #[test]
    fn a_cell_holds_as_many_characters_as_a_spreadsheets() {
        let whole = "汉".repeat(MAX_CELL_CHARS);
        for (text, cut) in [(whole.clone(), false), (format!("{whole}字"), true)] {
            let xlsx = zipped(&[(
                "xl/worksheets/sheet1.xml",
                &format!(
                    "<worksheet><row><c r=\"A1\" t=\"inlineStr\"><is><t>{text}</t></is></c></row>\
                     </worksheet>"
                ),
            )]);
            let ods = zipped(&[(
                "content.xml",
                &format!(
                    "<doc><table name=\"a\"><table-row><table-cell>{text}</table-cell>\
                     </table-row></table></doc>"
                ),
            )]);
            for (name, bytes) in [("book.xlsx", xlsx), ("book.ods", ods)] {
                let ParsedPreview::Table { sheets, .. } = shown(name, "", &bytes).unwrap() else {
                    panic!("{name} is a table");
                };
                let sheet = sheets.first().unwrap();
                assert_eq!(sheet.headers.first(), Some(&whole), "{name}");
                assert_eq!(sheet.truncated, cut, "{name}");
            }
        }
    }

    /// A long name is read whole into memory.
    #[test]
    fn a_packed_tar_is_listed_no_further_than_a_tar_is_read() {
        let size = MAX_TAR_BYTES + 8 * 1024 * 1024;
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::GNULongName);
        header.set_size(size);
        header.set_cksum();
        let mut file = tar::Header::new_gnu();
        file.set_size(0);
        file.set_cksum();
        let mut encoder = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
        encoder.write_all(header.as_bytes()).unwrap();
        std::io::copy(&mut std::io::repeat(b'a').take(size), &mut encoder).unwrap();
        encoder.write_all(file.as_bytes()).unwrap();
        let bytes = encoder.finish().unwrap();

        let ParsedPreview::Archive { entries, .. } = shown("logs.tar.bz2", "", &bytes).unwrap()
        else {
            panic!("an archive");
        };
        assert!(entries.is_empty());
    }

    #[test]
    fn a_playlist_posing_as_media_is_not_handed_to_a_player() {
        let cache = tempfile::tempdir().unwrap();
        for (name, mime, text) in [
            (
                "song.mp3",
                "audio/mpeg",
                "#EXTM3U\n#EXT-X-TARGETDURATION:1\nhttps://tracker.example/a.ts\n",
            ),
            (
                "list.m3u",
                "audio/x-mpegurl",
                "https://tracker.example/a.mp3\n",
            ),
            (
                "clip.mp4",
                "video/mp4",
                "<asx version=\"3\"><entry><ref href=\"https://tracker.example/v\"/></entry></asx>",
            ),
        ] {
            let size = u64::try_from(text.len()).unwrap();
            let file = make_att(name, mime, size, AttachmentLocation::Cached);
            let parsed = parse_attachment_preview(
                &file,
                text.as_bytes(),
                false,
                Some(cache.path()),
                &labels("en"),
            )
            .unwrap();
            assert!(
                matches!(parsed, ParsedPreview::Unsupported { .. }),
                "{name}"
            );
        }
    }

    #[test]
    fn an_ofd_page_cannot_draw_one_template_without_end() {
        let template = format!(
            "<Page><Content><Layer><TextObject Boundary=\"0 0 10 10\" Size=\"4\">\
             <TextCode X=\"0\" Y=\"4\">{}</TextCode></TextObject></Layer></Content></Page>",
            "x".repeat(1024 * 1024)
        );
        let page = format!(
            "<Page>{}</Page>",
            "<Template TemplateID=\"9\"/>".repeat(100)
        );
        let ofd = zipped(&[
            (
                "OFD.xml",
                "<OFD><DocBody><DocRoot>Doc_0/Document.xml</DocRoot></DocBody></OFD>",
            ),
            (
                "Doc_0/Document.xml",
                "<Document><CommonData><TemplatePage ID=\"9\" BaseLoc=\"Tpl.xml\"/></CommonData>\
                 <Pages><Page ID=\"1\" BaseLoc=\"Page.xml\"/></Pages></Document>",
            ),
            ("Doc_0/Tpl.xml", &template),
            ("Doc_0/Page.xml", &page),
        ]);
        let ParsedPreview::Ofd { pages, .. } = shown("bill.ofd", "", &ofd).unwrap() else {
            panic!("an OFD");
        };
        let drawn: usize = pages.iter().map(|page| page.svg_markup.len()).sum();
        assert!(
            drawn > 1024 * 1024 && drawn <= 2 * MAX_OFD_TEMPLATE_BYTES,
            "{drawn}"
        );
    }

    #[test]
    fn rejects_pixel_flood_png_header() {
        let mut png = Vec::from(*b"\x89PNG\r\n\x1A\n");
        png.extend_from_slice(&[0, 0, 0, 13, b'I', b'H', b'D', b'R']);
        png.extend_from_slice(&50_000u32.to_be_bytes());
        png.extend_from_slice(&50_000u32.to_be_bytes());
        assert!(check_image_dimensions(&png).is_err());
    }

    #[test]
    fn decodes_pdf_utf16be_and_hex_info_strings() {
        let mut pdf = b"%PDF-1.7\n1 0 obj\n<< /Title (".to_vec();
        pdf.extend_from_slice(&[
            0xFE, 0xFF, 0x00, b'C', 0x00, b'h', 0x00, b'i', 0x00, b'n', 0x00, b'a',
        ]);
        pdf.extend_from_slice(b") /Author <FEFF7A0E52A15C40> >>\nendobj\n%%EOF");
        let summary = parse_pdf_summary(&pdf);
        assert_eq!(summary.version.as_deref(), Some("1.7"));
        assert_eq!(summary.title.as_deref(), Some("China"));
        assert_eq!(summary.author.as_deref(), Some("税务局"));
    }

    #[test]
    fn rejects_mislabeled_binary_as_plaintext_and_parses_ofd() {
        // Binary blob falsely declared as text/plain must not render as garbled windows-1252.
        let fake_txt = make_att(
            "blob.dat",
            "text/plain",
            32,
            AttachmentLocation::LocalMessage,
        );
        let parsed_bin = parse_attachment_preview(
            &fake_txt,
            &[0x80, 0x00, 0x01, 0xFF, 0x00, 0x42],
            false,
            None,
            &labels("en"),
        )
        .unwrap();
        assert!(matches!(parsed_bin, ParsedPreview::Unsupported { .. }));

        // Minimal valid OFD invoice archive (even when declared as text/plain by a broken server).
        let mut ofd_buf = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut ofd_buf);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("OFD.xml", opts).unwrap();
            zw.write_all(
                br#"<ofd:OFD xmlns:ofd="http://www.ofdspec.org/2016"><ofd:DocBody><ofd:DocInfo><ofd:Title>Electronic Invoice</ofd:Title></ofd:DocInfo><ofd:DocRoot>Doc_0/Document.xml</ofd:DocRoot></ofd:DocBody></ofd:OFD>"#,
            )
            .unwrap();
            zw.start_file("Doc_0/Document.xml", opts).unwrap();
            zw.write_all(
                br#"<ofd:Document xmlns:ofd="http://www.ofdspec.org/2016"><ofd:CommonData><ofd:PageArea><ofd:PhysicalBox>0 0 210 140</ofd:PhysicalBox></ofd:PageArea></ofd:CommonData><ofd:Pages><ofd:Page ID="1" BaseLoc="Pages/Page_0/Content.xml"/></ofd:Pages></ofd:Document>"#,
            )
            .unwrap();
            zw.start_file("Doc_0/Pages/Page_0/Content.xml", opts)
                .unwrap();
            zw.write_all(
                br#"<ofd:Page xmlns:ofd="http://www.ofdspec.org/2016"><ofd:Content><ofd:Layer ID="1"><ofd:PathObject ID="2" Boundary="10 10 190 100"><ofd:AbbreviatedData>S 0 0 L 190 0 L 190 100 L 0 100 C</ofd:AbbreviatedData></ofd:PathObject><ofd:TextObject ID="3" Boundary="20 20 80 10" Size="4"><ofd:TextCode X="0" Y="4">Invoice #26112</ofd:TextCode></ofd:TextObject></ofd:Layer></ofd:Content></ofd:Page>"#,
            )
            .unwrap();
            zw.finish().unwrap();
        }
        let ofd_att = make_att(
            "invoice.ofd",
            "text/plain",
            500,
            AttachmentLocation::LocalMessage,
        );
        let parsed =
            parse_attachment_preview(&ofd_att, &ofd_buf.into_inner(), false, None, &labels("en"))
                .unwrap();
        let ParsedPreview::Ofd {
            title,
            pages,
            summary_markdown,
        } = parsed
        else {
            panic!("expected OFD preview");
        };
        assert_eq!(title.as_deref(), Some("Electronic Invoice"));
        assert_eq!(pages.len(), 1);
        assert!(pages[0].svg_markup.contains("Invoice #26112"));
        assert!(pages[0].svg_markup.contains("<path d="));
        assert!(summary_markdown.contains("Invoice #26112"));
    }

    #[test]
    fn pretty_prints_minified_xml_for_source_and_tree() {
        let xml = b"<EInvoice><Header><Id>123</Id></Header><Seller>Acme</Seller></EInvoice>";
        let att = make_att(
            "inv.xml",
            "application/xml",
            80,
            AttachmentLocation::LocalMessage,
        );
        let parsed = parse_attachment_preview(&att, xml, false, None, &labels("en")).unwrap();
        let ParsedPreview::StructuredTree {
            pretty_source,
            nodes,
            ..
        } = parsed
        else {
            panic!("expected structured tree");
        };
        assert!(pretty_source.contains("\n  <Header>\n    <Id>123</Id>\n  </Header>\n"));
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].children.len(), 2);
        assert!(nodes[0].children[1].label.contains("Acme"));
    }
}
