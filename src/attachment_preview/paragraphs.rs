//! Text only. Refuse partial reads rather than reporting two truncated
//! documents as equal. Paragraph numbers count nonempty blocks.
use super::{
    Attachment, AttachmentFormat, Cursor, MAX_DOC_TEXT_BYTES, clean_invisible_text,
    collect_word_text, decode_before_cleanup, detect_format, looks_binary, read_zip_xml,
};

const LIMIT: usize = 2048;
const INCOMPLETE: &str = "attachments.versions.incomplete";
const LARGE: &str = "attachments.versions.large";

pub(crate) fn read(file: &Attachment, bytes: &[u8]) -> Result<Vec<String>, &'static str> {
    let mut rows = Vec::new();
    let mut total = 0;
    let mut push = |text: &str| {
        // Bidi_Control can change the order of visible amounts. A safe
        // preview removes overrides, so check decoded text before cleanup.
        if text.chars().any(|ch| matches!(
            ch,
            '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        )) {
            return Err("attachments.versions.direction");
        }
        let text = clean_invisible_text(text);
        let text = text.trim();
        if text.is_empty() {
            return Ok(());
        }
        total += text.len();
        if total > MAX_DOC_TEXT_BYTES || rows.len() >= LIMIT {
            return Err(LARGE);
        }
        if text.contains(['\0', '\u{fffd}']) {
            return Err(INCOMPLETE);
        }
        rows.push(text.to_owned());
        Ok(())
    };
    match detect_format(file, bytes) {
        AttachmentFormat::Document => {
            let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| INCOMPLETE)?;
            let xml = read_zip_xml(&mut archive, "word/document.xml").ok_or(INCOMPLETE)?;
            let doc = roxmltree::Document::parse(&xml).map_err(|_| INCOMPLETE)?;
            let root = doc.root_element();
            if root.tag_name().name() != "document" {
                return Err(INCOMPLETE);
            }
            let mut bodies = root.children().filter(|n| n.tag_name().name() == "body");
            let body = bodies.next().ok_or(INCOMPLETE)?;
            if bodies.next().is_some() {
                return Err(INCOMPLETE);
            }
            // A drawing may itself be a scanned page. Changes awaiting
            // acceptance and inserted external content also have no single
            // unambiguous text representation. A cached field result need
            // not reflect its calculation. Omitting a symbol (such as a
            // currency sign) or a footnote would also hide material terms.
            if body.descendants().any(|node| {
                matches!(
                    node.tag_name().name(),
                    "altChunk"
                        | "drawing"
                        | "pict"
                        | "object"
                        | "del"
                        | "ins"
                        | "moveFrom"
                        | "moveTo"
                        | "delText"
                        | "fldSimple"
                        | "fldChar"
                        | "instrText"
                        | "sym"
                        | "subDoc"
                        | "AlternateContent"
                        | "footnoteReference"
                        | "endnoteReference"
                        | "oMath"
                )
            }) {
                return Err(INCOMPLETE);
            }
            for paragraph in body.descendants().filter(|p| p.tag_name().name() == "p") {
                push(&collect_word_text(paragraph))?;
            }
        }
        AttachmentFormat::Code { .. } | AttachmentFormat::Markdown if !looks_binary(bytes) => {
            if bytes.len() > MAX_DOC_TEXT_BYTES {
                return Err(LARGE);
            }
            let (text, _) = decode_before_cleanup(bytes, false);
            for line in text.split(['\r', '\n']) {
                push(line)?;
            }
        }
        _ => return Err(INCOMPLETE),
    }
    if rows.is_empty() {
        return Err(INCOMPLETE);
    }
    Ok(rows)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Change {
    pub added: bool,
    pub number: usize,
    pub text: String,
}

/// Longest common subsequence, keeping duplicate clauses and their order.
/// Intern text first, so repeating one long paragraph cannot turn each
/// comparison into a scan of the full string. LIMIT bounds the table to 8 MiB.
pub(crate) fn compare(before: &[String], after: &[String]) -> Vec<Change> {
    let mut keys = std::collections::HashMap::new();
    for line in before.iter().chain(after) {
        let id = keys.len();
        keys.entry(line).or_insert(id);
    }
    let old: Vec<_> = before.iter().map(|line| keys.get(line)).collect();
    let new: Vec<_> = after.iter().map(|line| keys.get(line)).collect();
    let mut table = Vec::<Vec<u16>>::with_capacity(old.len() + 1);
    table.push(vec![0; new.len() + 1]);
    for left in &old {
        let Some(previous) = table.last() else { break };
        let mut row = Vec::with_capacity(new.len() + 1);
        row.push(0);
        let mut last = 0;
        for (right, pair) in new.iter().zip(previous.windows(2)) {
            if let [diagonal, above] = pair {
                last = if left == right {
                    diagonal.saturating_add(1)
                } else {
                    last.max(*above)
                };
                row.push(last);
            }
        }
        table.push(row);
    }
    let score = |i: usize, j: usize| {
        table
            .get(i)
            .and_then(|row| row.get(j))
            .copied()
            .unwrap_or(0)
    };
    let (mut i, mut j) = (before.len(), after.len());
    let mut changes = Vec::new();
    while i != 0 || j != 0 {
        if i > 0 && j > 0 && old.get(i - 1) == new.get(j - 1) {
            i -= 1;
            j -= 1;
            continue;
        }
        let added = j > 0 && (i == 0 || score(i, j - 1) >= score(i - 1, j));
        let (line, source) = if added {
            (&mut j, after)
        } else {
            (&mut i, before)
        };
        *line -= 1;
        if let Some(text) = source.get(*line) {
            changes.push(Change {
                added,
                number: *line + 1,
                text: text.clone(),
            });
        }
    }
    changes.reverse();
    changes
}
