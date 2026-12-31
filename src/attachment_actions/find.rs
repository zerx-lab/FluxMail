//! On-demand search of the same bounded text we can preview. No content
//! index or preview-cache file is written. Each file is dropped before the
//! next one is read and the caller keeps at most one plain-text excerpt.
use super::{AttachmentActions, AttachmentData};
use crate::{
    attachment_preview::{
        AttachmentFormat, ParsedPreview, PreviewLabels, classify_format, parse_attachment_preview,
    },
    attachment_security::{PolicyDecision, evaluate_action, sniff_magic_mime},
    mail_security::clean_invisible_text,
    store::Message,
};
use fluxmail_proto::{Attachment, AttachmentAction, AttachmentRef, LocalAttachmentPreview};
use nsh_core::element::blocking;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TextMatch {
    Hit(String),
    Miss,
    NotLocal,
    NoText,
    Protected,
    Limit,
}

impl AttachmentActions {
    async fn checked_text_source(
        self,
        source: AttachmentRef,
        attachment: Attachment,
        bytes: fluxmail_proto::Bytes,
    ) -> Result<Result<AttachmentData, TextMatch>, Message> {
        if !u64::try_from(bytes.0.len()).is_ok_and(|size| size <= LocalAttachmentPreview::MAX_BYTES)
        {
            return Ok(Err(TextMatch::Limit));
        }
        let data = AttachmentData::from_part(
            source.message,
            Some(source.generation),
            attachment,
            Arc::new(bytes.0),
            true,
        );
        let report = data
            .inspect(
                self.extensions,
                source.message,
                AttachmentAction::Preview,
                false,
            )
            .await?;
        // A warning belongs in a deliberate, individual preview. Batch
        // search never bypasses warnings or asks to open an external app.
        if !matches!(
            evaluate_action(&report, AttachmentAction::Preview),
            PolicyDecision::Allow
        ) {
            return Ok(Err(TextMatch::Protected));
        }
        Ok(Ok(data))
    }

    pub(crate) async fn find_local_text(
        self,
        source: AttachmentRef,
        attachment: Attachment,
        term: &str,
        remaining: &mut u64,
    ) -> Result<TextMatch, Message> {
        if *remaining == 0 || attachment.size > LocalAttachmentPreview::MAX_BYTES {
            return Ok(TextMatch::Limit);
        }
        if source.part != attachment.part || source.part.0.starts_with("secure:") {
            return Ok(TextMatch::Protected);
        }
        let read = self
            .store
            .local_attachment_preview(source.clone(), *remaining)
            .await?;
        *remaining = remaining.saturating_sub(read.inspected);
        let Some(bytes) = read.data else {
            return Ok(TextMatch::NotLocal);
        };
        let data = match self.checked_text_source(source, attachment, bytes).await? {
            Ok(data) => data,
            Err(reason) => return Ok(reason),
        };
        let term = term.to_owned();
        let result = blocking(move || {
            let format = classify_format(&data.attachment, sniff_magic_mime(&data.bytes));
            if matches!(
                format,
                AttachmentFormat::Image { .. }
                    | AttachmentFormat::Svg
                    | AttachmentFormat::Archive { .. }
                    | AttachmentFormat::Video { .. }
                    | AttachmentFormat::Audio { .. }
                    | AttachmentFormat::Unsupported
                    | AttachmentFormat::Ofd
            ) {
                return TextMatch::NoText;
            }
            match parse_attachment_preview(
                &data.attachment,
                &data.bytes,
                false,
                None,
                &PreviewLabels::for_search(),
            ) {
                Ok(parsed) => find(parsed, &term),
                Err(_) => TextMatch::NoText,
            }
        })
        .await
        .map_err(|e| Message::Internal(e.to_string()))?;
        Ok(result)
    }

    async fn paragraph_source(
        self,
        source: AttachmentRef,
        attachment: Attachment,
        remaining: &mut u64,
    ) -> Result<Result<AttachmentData, TextMatch>, Message> {
        if *remaining == 0 || attachment.size > LocalAttachmentPreview::MAX_BYTES {
            return Ok(Err(TextMatch::Limit));
        }
        if source.part != attachment.part || source.part.0.starts_with("secure:") {
            return Ok(Err(TextMatch::Protected));
        }
        let read = self
            .store
            .local_attachment_preview(source.clone(), *remaining)
            .await?;
        *remaining = remaining.saturating_sub(read.inspected);
        let Some(bytes) = read.data else {
            return Ok(Err(TextMatch::NotLocal));
        };
        self.checked_text_source(source, attachment, bytes).await
    }

    pub(crate) async fn local_paragraphs(
        self,
        source: AttachmentRef,
        attachment: Attachment,
        remaining: &mut u64,
    ) -> Result<Vec<String>, Message> {
        let data = self
            .paragraph_source(source, attachment, remaining)
            .await?
            .map_err(|reason| {
                Message::Label(match reason {
                    TextMatch::Protected => "attachments.versions.blocked",
                    TextMatch::Limit => "attachments.versions.large",
                    _ => "attachments.versions.local",
                })
            })?;
        blocking(move || crate::attachment_preview::paragraphs::read(&data.attachment, &data.bytes))
            .await
            .map_err(|e| Message::Internal(e.to_string()))?
            .map_err(Message::Label)
    }
}

fn searchable(text: &str) -> String {
    let clean = clean_invisible_text(text);
    let mut line = String::with_capacity(clean.len());
    let mut gap = false;
    for ch in clean.chars() {
        if ch.is_control() || ch.is_whitespace() {
            gap = !line.is_empty();
        } else {
            if gap {
                line.push(' ');
                gap = false;
            }
            line.push(ch);
        }
    }
    line
}

fn excerpt(text: &str, needle: &str) -> Option<String> {
    let lower: String = text.chars().flat_map(char::to_lowercase).collect();
    let at = lower.find(needle)?;
    // Map the folded offset back to the original, including characters
    // whose lowercase representation has a different number of bytes.
    let mut position = 0;
    let mut first = 0;
    let mut after = 0;
    for (index, ch) in text.chars().enumerate() {
        if position <= at {
            first = index;
        }
        position += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
        after = index + 1;
        if position >= at + needle.len() {
            break;
        }
    }
    let start = first.saturating_sub(24);
    let mut chars = text.chars().skip(start);
    let mut sample = String::new();
    if start > 0 {
        sample.push('…');
    }
    sample.extend(chars.by_ref().take(after - start + 36));
    if chars.next().is_some() {
        sample.push('…');
    }
    Some(sample)
}

fn find(parsed: ParsedPreview, term: &str) -> TextMatch {
    let needle: String = searchable(term)
        .chars()
        .flat_map(char::to_lowercase)
        .collect();
    if needle.is_empty() {
        return TextMatch::NoText;
    }
    let mut readable = false;
    let mut check = |text: &str| {
        let text = searchable(text);
        readable |= !text.is_empty();
        excerpt(&text, &needle)
    };
    // File names, the names we supply for missing sheets, and preview
    // controls must never count as matches in the content.
    let found = match parsed {
        ParsedPreview::Code { source, .. }
        | ParsedPreview::Markdown { source, .. }
        | ParsedPreview::StructuredTree {
            pretty_source: source,
            ..
        }
        | ParsedPreview::Diff { patch: source, .. }
        | ParsedPreview::RichDocument {
            markdown: source, ..
        }
        | ParsedPreview::Calendar {
            raw_fallback: source,
            ..
        }
        | ParsedPreview::Contact {
            raw_fallback: source,
            ..
        } => check(&source),
        ParsedPreview::Html { sanitized_html } => {
            check(&mail_parser::html_to_text(&sanitized_html))
        }
        ParsedPreview::Pdf { summary, .. } => check(&summary.extracted_text),
        ParsedPreview::Table { sheets, .. } => sheets.into_iter().find_map(|sheet| {
            std::iter::once(sheet.headers)
                .chain(sheet.rows)
                .find_map(|cells| check(&cells.join(" ")))
        }),
        ParsedPreview::Email {
            subject,
            from,
            to,
            text_body,
            sanitized_html,
            ..
        } => {
            let body = text_body
                .or_else(|| sanitized_html.map(|html| mail_parser::html_to_text(&html)))
                .unwrap_or_default();
            check(&format!("{subject} {from} {to} {body}"))
        }
        _ => None,
    };
    if let Some(sample) = found {
        TextMatch::Hit(sample)
    } else if readable {
        TextMatch::Miss
    } else {
        TextMatch::NoText
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attachment_preview::{PdfSummary, SheetData};

    #[test]
    fn excerpts_preserve_spelling_and_drop_layout_controls() {
        let raw = format!(
            "{}İstanbul\u{202e}  合同\r\n  AbC-123 末尾{}",
            "帐".repeat(80),
            "X".repeat(100)
        );
        let text = searchable(&raw);
        let sample = excerpt(&text, "合同 abc-123").unwrap();
        assert!(sample.starts_with('…') && sample.ends_with('…'));
        assert!(sample.contains("İstanbul 合同 AbC-123 末尾"));
        assert!(!sample.contains('\u{202e}'));
        assert!(sample.chars().count() < 90);
        assert_eq!(excerpt("a.*b", "a.*b").as_deref(), Some("a.*b"));
        assert_eq!(excerpt("axxb", "a.*b"), None);
    }

    #[test]
    fn only_readable_preview_text_can_match() {
        let table = ParsedPreview::Table {
            sheets: vec![SheetData {
                name: "invoice.txt".into(),
                headers: vec!["Item".into(), "Number".into()],
                rows: vec![vec!["Hotel".into(), "HT-154".into()]],
                truncated: false,
            }],
            truncated: None,
        };
        assert_eq!(find(table.clone(), "invoice"), TextMatch::Miss);
        assert_eq!(
            find(table, "hotel  ht-154"),
            TextMatch::Hit("Hotel HT-154".into())
        );
        let pdf = ParsedPreview::Pdf {
            bytes: vec![],
            summary: PdfSummary {
                version: None,
                title: Some("invoice".into()),
                author: None,
                page_estimate: None,
                extracted_text: String::new(),
            },
        };
        assert_eq!(find(pdf, "invoice"), TextMatch::NoText);
        let html = ParsedPreview::Html {
            sanitized_html: "<a href=\"https://hidden.example\">Visible</a>".into(),
        };
        assert_eq!(find(html, "hidden"), TextMatch::Miss);
    }
}
