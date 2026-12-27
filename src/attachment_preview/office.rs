//! Office files besides the current Microsoft ones: the binary Word, Excel and
//! PowerPoint formats, Outlook messages, OpenDocument presentations, iWork
//! documents and RTF. Text only, except where the file has a picture of itself.

use std::{
    collections::HashMap,
    io::{Cursor, Read},
};

use calamine::{Data, DataType as _, ExcelDateTime, Reader as _, Xls, XlsOptions, Xlsb};
use fluxmail_rtf as rtf;

use super::{
    AttachmentFormat, DateFormat, MAX_DOC_TEXT_BYTES, MAX_SHEETS, MAX_TABLE_COLS, MAX_TABLE_ROWS,
    ParsedPreview, PreviewLabels, SheetData, clean_html, decode_text_bytes, numbered, read_zip_xml,
    shape_sheet,
};
use crate::{
    attachment_security::MAX_ARCHIVE_ENTRY_BYTES,
    mail_security::{clean_invisible_text, format_file_size, sanitize_filename},
};

const MAX_STREAM_BYTES: u64 = 64 * 1024 * 1024;
/// The cells of all sheets of an old workbook, the empty ones between others
/// included: it is read whole.
const MAX_WORKBOOK_CELLS: usize = 8_000_000;
const MAX_SLIDES: usize = 100;

type Compound<'a> = cfb::CompoundFile<Cursor<&'a [u8]>>;

fn compound(bytes: &[u8]) -> Result<Compound<'_>, String> {
    cfb::CompoundFile::open(Cursor::new(bytes)).map_err(|error| error.to_string())
}

fn stream(file: &mut Compound<'_>, path: &str) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    file.open_stream(path)
        .and_then(|stream| stream.take(MAX_STREAM_BYTES).read_to_end(&mut bytes))
        .map_err(|error| error.to_string())?;
    Ok(bytes)
}

/// What a compound file holds, whatever its name says.
pub(super) fn compound_format(bytes: &[u8]) -> AttachmentFormat {
    let Ok(file) = compound(bytes) else {
        return AttachmentFormat::Unsupported;
    };
    if file.is_stream("WordDocument") {
        AttachmentFormat::LegacyDocument
    } else if file.is_stream("Workbook") || file.is_stream("Book") {
        AttachmentFormat::LegacySpreadsheet
    } else if file.is_stream("PowerPoint Document") {
        AttachmentFormat::LegacyPresentation
    } else if file.is_stream("__properties_version1.0") {
        AttachmentFormat::OutlookMessage
    } else {
        AttachmentFormat::Unsupported
    }
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    let end = at.checked_add(2)?;
    Some(u16::from_le_bytes(bytes.get(at..end)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let end = at.checked_add(4)?;
    Some(u32::from_le_bytes(bytes.get(at..end)?.try_into().ok()?))
}

fn size_at(bytes: &[u8], at: usize) -> Option<usize> {
    usize::try_from(u32_at(bytes, at)?).ok()
}

fn utf16(bytes: &[u8]) -> String {
    encoding_rs::UTF_16LE
        .decode_without_bom_handling(bytes)
        .0
        .into_owned()
}

fn decode_code_page(page: Option<u32>, bytes: &[u8]) -> String {
    let label = match page {
        Some(932) => "shift_jis".to_owned(),
        Some(936) => "gbk".to_owned(),
        Some(949) => "euc-kr".to_owned(),
        Some(950) => "big5".to_owned(),
        Some(10000) => "macintosh".to_owned(),
        Some(20866) => "koi8-r".to_owned(),
        Some(54936) => "gb18030".to_owned(),
        Some(65001) => "utf-8".to_owned(),
        Some(page @ (874 | 1250..=1258)) => format!("windows-{page}"),
        _ => "windows-1252".to_owned(),
    };
    encoding_rs::Encoding::for_label(label.as_bytes())
        .unwrap_or(encoding_rs::WINDOWS_1252)
        .decode_without_bom_handling(bytes)
        .0
        .into_owned()
}

/// Adds `line` as Markdown that shows exactly its characters.
fn push_escaped(md: &mut String, line: &str) {
    for (index, ch) in line.trim().char_indices() {
        let special = matches!(
            ch,
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '#' | '|' | '~' | '$' | '&'
        );
        if special || (index == 0 && matches!(ch, '-' | '+' | '=')) {
            md.push('\\');
        }
        md.push(ch);
    }
}

/// Plain text as Markdown, a paragraph for each of its lines.
fn paragraphs(text: &str, labels: &PreviewLabels) -> String {
    let mut md = String::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        if md.len() >= MAX_DOC_TEXT_BYTES {
            md.push_str(&format!("*{}*\n", labels.truncated));
            break;
        }
        push_escaped(&mut md, line);
        md.push_str("\n\n");
    }
    or_no_text(&md, labels)
}

fn or_no_text(md: &str, labels: &PreviewLabels) -> String {
    if md.trim().is_empty() {
        format!("*{}*", labels.no_text)
    } else {
        clean_invisible_text(md)
    }
}

pub(super) fn rtf_preview(bytes: &[u8], title: String, labels: &PreviewLabels) -> ParsedPreview {
    let text = match rtf::body(bytes, decode_code_page) {
        Some(rtf::Body::Html(html)) => {
            return ParsedPreview::Html {
                sanitized_html: clean_html(&html),
            };
        }
        Some(rtf::Body::Text(text)) => text,
        None => String::new(),
    };
    ParsedPreview::RichDocument {
        title: Some(title),
        markdown: paragraphs(&text, labels),
        note: None,
    }
}

/// The text of a Word 97 to 2003 document (MS-DOC).
pub(super) fn word_markdown(bytes: &[u8], labels: &PreviewLabels) -> Result<String, String> {
    let mut file = compound(bytes)?;
    let document = stream(&mut file, "WordDocument")?;
    let flags = u16_at(&document, 0x0A).unwrap_or_default();
    if flags & 0x0100 != 0 {
        return Err("The document is encrypted.".to_owned());
    }
    let table = if flags & 0x0200 != 0 {
        "1Table"
    } else {
        "0Table"
    };
    let table = stream(&mut file, table)?;
    let text = word_text(&document, &table)
        .ok_or_else(|| "Unsupported Word document version.".to_owned())?;
    Ok(paragraphs(&word_lines(&text), labels))
}

/// The characters of the main text, put together from the pieces the piece
/// table names.
fn word_text(document: &[u8], table: &[u8]) -> Option<String> {
    const FIRST_WORD_97: u16 = 0x00C1;
    const COMPRESSED: u32 = 1 << 30;

    if u16_at(document, 0)? != 0xA5EC || u16_at(document, 2)? < FIRST_WORD_97 {
        return None;
    }
    let length = size_at(document, 0x4C)?;
    let start = size_at(document, 0x01A2)?;
    let end = start.checked_add(size_at(document, 0x01A6)?)?;
    let mut clx = table.get(start..end)?;
    // Formatting comes before the piece table.
    while clx.first() == Some(&1) {
        clx = clx.get(usize::from(u16_at(clx, 1)?).checked_add(3)?..)?;
    }
    if clx.first() != Some(&2) {
        return None;
    }
    let pieces = clx.get(5..size_at(clx, 1)?.checked_add(5)?)?;
    let count = pieces.len().checked_sub(4)? / 12;
    let mut text = String::new();
    for index in 0..count {
        let first = size_at(pieces, index * 4)?;
        let last = size_at(pieces, (index + 1) * 4)?.min(length);
        if first >= last || text.len() >= 2 * MAX_DOC_TEXT_BYTES {
            break;
        }
        let place = u32_at(pieces, (count + 1) * 4 + index * 8 + 2)?;
        let offset = usize::try_from(place & (COMPRESSED - 1)).ok()?;
        let characters = last - first;
        if place & COMPRESSED != 0 {
            let start = offset / 2;
            let bytes = document.get(start..start.checked_add(characters)?)?;
            text.push_str(&decode_code_page(None, bytes));
        } else {
            let end = offset.checked_add(characters.checked_mul(2)?)?;
            text.push_str(&utf16(document.get(offset..end)?));
        }
    }
    Some(text)
}

/// Word's characters for structure as lines: cells side by side, without the
/// instructions of fields.
fn word_lines(text: &str) -> String {
    let mut out = String::new();
    // For each open field, whether its result has started.
    let mut fields: Vec<bool> = Vec::new();
    let mut cell_ended = false;
    for ch in text.chars() {
        match ch {
            '\u{13}' => fields.push(false),
            '\u{14}' => {
                if let Some(shown) = fields.last_mut() {
                    *shown = true;
                }
            }
            '\u{15}' => {
                fields.pop();
            }
            _ if fields.contains(&false) => {}
            '\u{7}' if cell_ended => {
                // The end of a row follows its last cell.
                out.truncate(out.trim_end_matches([' ', '|']).len());
                out.push('\n');
                cell_ended = false;
                continue;
            }
            '\u{7}' => {
                out.push_str(" | ");
                cell_ended = true;
                continue;
            }
            '\r' | '\u{B}' | '\u{C}' => out.push('\n'),
            '\u{1E}' => out.push('-'),
            '\t' => out.push('\t'),
            ch if ch.is_control() => {}
            ch => out.push(ch),
        }
        cell_ended = false;
    }
    out
}

/// One record of a PowerPoint stream (MS-PPT) and what follows it.
struct Record<'a> {
    instance: u16,
    kind: u16,
    container: bool,
    data: &'a [u8],
    rest: &'a [u8],
}

fn record(bytes: &[u8]) -> Option<Record<'_>> {
    let head = u16_at(bytes, 0)?;
    let end = size_at(bytes, 4)?.checked_add(8)?;
    Some(Record {
        instance: head >> 4,
        kind: u16_at(bytes, 2)?,
        container: head & 0x0F == 0x0F,
        data: bytes.get(8..end)?,
        rest: bytes.get(end..)?,
    })
}

fn records(mut bytes: &[u8]) -> impl Iterator<Item = Record<'_>> {
    std::iter::from_fn(move || {
        let next = record(bytes)?;
        bytes = next.rest;
        Some(next)
    })
}

/// The lines of a text record; `None` for any other.
fn slide_text(record: &Record<'_>) -> Option<Vec<String>> {
    const UNICODE: u16 = 0x0FA0;
    const LATIN: u16 = 0x0FA8;

    let text = match record.kind {
        UNICODE => utf16(record.data),
        LATIN => record.data.iter().copied().map(char::from).collect(),
        _ => return None,
    };
    Some(
        text.split(['\r', '\u{B}'])
            .map(|line| line.trim().to_owned())
            .filter(|line| !line.is_empty())
            .collect(),
    )
}

fn drawn_text(container: &[u8], depth: usize, lines: &mut Vec<String>) {
    const MAX_DEPTH: usize = 16;

    for record in records(container) {
        if let Some(text) = slide_text(&record) {
            lines.extend(text);
        } else if record.container && depth < MAX_DEPTH {
            drawn_text(record.data, depth + 1, lines);
        }
    }
}

/// The slide text of a PowerPoint 97 to 2003 presentation.
pub(super) fn powerpoint_markdown(bytes: &[u8], labels: &PreviewLabels) -> Result<String, String> {
    let mut file = compound(bytes)?;
    let document = stream(&mut file, "PowerPoint Document")?;
    let user = stream(&mut file, "Current User")?;
    let slides = powerpoint_slides(&document, &user)
        .ok_or_else(|| "Unsupported PowerPoint file.".to_owned())?;
    Ok(slides_markdown(slides, labels))
}

fn powerpoint_slides(document: &[u8], user: &[u8]) -> Option<Vec<Vec<String>>> {
    const USER_EDIT: u16 = 0x0FF5;
    const PERSIST_DIRECTORY: u16 = 0x1772;
    const SLIDE_LIST: u16 = 0x0FF0;
    const SLIDE_PERSIST: u16 = 0x03F3;
    const MAX_EDITS: usize = 1_000;

    // Each save adds to the file and says which objects it replaced: the
    // newest place of an object counts.
    let mut places: HashMap<u32, usize> = HashMap::new();
    let mut root = None;
    let mut edit = size_at(user, 16)?;
    for _ in 0..MAX_EDITS {
        let record = record(document.get(edit..)?)?;
        if record.kind != USER_EDIT {
            return None;
        }
        if root.is_none() {
            root = Some(u32_at(record.data, 16)?);
        }
        let directory = size_at(record.data, 12)?;
        let directory = self::record(document.get(directory..)?)?;
        if directory.kind != PERSIST_DIRECTORY {
            return None;
        }
        let mut at = 0;
        while let Some(head) = u32_at(directory.data, at) {
            at += 4;
            for id in (head & 0x000F_FFFF..).take(usize::try_from(head >> 20).ok()?) {
                places.entry(id).or_insert(size_at(directory.data, at)?);
                at += 4;
            }
        }
        // An edit refers to an earlier one, further up in the stream.
        match size_at(record.data, 8)? {
            0 => break,
            earlier if earlier < edit => edit = earlier,
            _ => return None,
        }
    }
    let object = |id: u32| record(document.get(*places.get(&id)?..)?);

    let mut slides: Vec<(u32, Vec<String>)> = Vec::new();
    for list in records(object(root?)?.data)
        .filter(|record| record.kind == SLIDE_LIST && record.instance == 0)
    {
        // The outline: each slide and the text of its placeholders.
        for record in records(list.data) {
            if record.kind == SLIDE_PERSIST {
                if slides.len() == MAX_SLIDES {
                    break;
                }
                slides.push((u32_at(record.data, 0)?, Vec::new()));
            } else if let Some(text) = slide_text(&record)
                && let Some((_, lines)) = slides.last_mut()
            {
                lines.extend(text);
            }
        }
    }
    Some(
        slides
            .into_iter()
            .map(|(id, mut lines)| {
                if let Some(slide) = object(id) {
                    drawn_text(slide.data, 0, &mut lines);
                }
                lines
            })
            .collect(),
    )
}

fn slides_markdown(slides: Vec<Vec<String>>, labels: &PreviewLabels) -> String {
    let mut md = String::new();
    for (index, lines) in slides.into_iter().enumerate() {
        if md.len() >= MAX_DOC_TEXT_BYTES {
            md.push_str(&format!("*{}*\n", labels.truncated));
            break;
        }
        md.push_str(&format!("## {}\n\n", numbered(&labels.slide, index + 1)));
        for line in lines {
            md.push_str("- ");
            push_escaped(&mut md, &line);
            md.push('\n');
        }
        md.push('\n');
    }
    or_no_text(&md, labels)
}

/// The slide text of an OpenDocument presentation.
pub(super) fn open_document_slides(bytes: &[u8], labels: &PreviewLabels) -> Result<String, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let xml = read_zip_xml(&mut archive, "content.xml")
        .ok_or_else(|| "ODP content.xml not found".to_owned())?;
    let doc = roxmltree::Document::parse(&xml).map_err(|e| e.to_string())?;
    let slides = doc
        .descendants()
        .filter(|node| node.tag_name().name() == "page")
        .take(MAX_SLIDES)
        .map(|page| {
            page.descendants()
                .filter(|node| matches!(node.tag_name().name(), "p" | "h"))
                .map(|line| {
                    line.descendants()
                        .filter(|node| node.is_text())
                        .filter_map(|node| node.text())
                        .collect::<String>()
                })
                .filter(|line| !line.trim().is_empty())
                .collect()
        })
        .collect();
    Ok(slides_markdown(slides, labels))
}

fn cell_text(cell: &Data) -> String {
    match cell {
        Data::DateTime(moment) => moment_text(moment),
        other => other.to_string(),
    }
}

fn moment_text(moment: &ExcelDateTime) -> String {
    let days = moment.as_f64();
    if moment.is_duration() || days < 1.0 {
        let format = DateFormat {
            date: false,
            time: true,
            elapsed: moment.is_duration(),
        };
        return format.show(&days.to_string(), false).unwrap_or_default();
    }
    let (year, month, day, hour, minute, second, _) = moment.to_ymd_hms_milli();
    let date = format!("{year:04}-{month:02}-{day:02}");
    match (hour, minute, second) {
        (0, 0, 0) => date,
        (_, _, 0) => format!("{date} {hour:02}:{minute:02}"),
        _ => format!("{date} {hour:02}:{minute:02}:{second:02}"),
    }
}

/// The sheets of an Excel 5 to 2003 workbook.
pub(super) fn excel_sheets(bytes: &[u8]) -> Result<Vec<SheetData>, String> {
    let mut options = XlsOptions::default();
    options.max_cells = MAX_WORKBOOK_CELLS;
    let mut book = Xls::new_with_options(Cursor::new(bytes), options).map_err(|e| e.to_string())?;
    let mut sheets = Vec::new();
    for name in book.sheet_names().into_iter().take(MAX_SHEETS) {
        let Ok(range) = book.worksheet_range(&name) else {
            continue;
        };
        let left = range
            .start()
            .and_then(|(_, column)| usize::try_from(column).ok())
            .unwrap_or_default();
        let rows = range
            .rows()
            .take(MAX_TABLE_ROWS + 1)
            .map(|cells| {
                let mut row: Vec<String> = std::iter::repeat_n(String::new(), left)
                    .chain(cells.iter().map(cell_text))
                    .take(MAX_TABLE_COLS)
                    .collect();
                while row.last().is_some_and(String::is_empty) {
                    row.pop();
                }
                row
            })
            .collect();
        let truncated = range.height() > MAX_TABLE_ROWS + 1;
        sheets.push(shape_sheet(&name, rows, truncated));
    }
    Ok(sheets)
}

/// The sheets of a binary workbook (`.xlsb`), cell by cell: a sheet with cells
/// far apart takes no more room than what is shown of it.
pub(super) fn binary_sheets(bytes: &[u8]) -> Result<Vec<SheetData>, String> {
    let mut book: Xlsb<_> = Xlsb::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let mut sheets = Vec::new();
    for name in book.sheet_names().into_iter().take(MAX_SHEETS) {
        let Ok(mut cells) = book.worksheet_cells_reader(&name) else {
            continue;
        };
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut truncated = false;
        while let Some(cell) = cells.next_cell().map_err(|e| e.to_string())? {
            let (row, column) = cell.get_position();
            let (Ok(row), Ok(column)) = (usize::try_from(row), usize::try_from(column)) else {
                continue;
            };
            if cell.get_value().is_empty() || column >= MAX_TABLE_COLS {
                continue;
            }
            if row > MAX_TABLE_ROWS {
                truncated = true;
                break;
            }
            if rows.len() <= row {
                rows.resize_with(row + 1, Vec::new);
            }
            if let Some(row) = rows.get_mut(row) {
                if row.len() <= column {
                    row.resize(column + 1, String::new());
                }
                if let Some(slot) = row.get_mut(column) {
                    *slot = cell_text(&Data::from(cell.get_value().clone()));
                }
            }
        }
        sheets.push(shape_sheet(&name, rows, truncated));
    }
    Ok(sheets)
}

/// A property of an Outlook item (MS-OXMSG): text, in whichever of the two
/// types it is kept.
fn item_text(file: &mut Compound<'_>, storage: &str, id: u16, page: Option<u32>) -> Option<String> {
    let text = if let Ok(bytes) = stream(file, &format!("{storage}__substg1.0_{id:04X}001F")) {
        utf16(&bytes)
    } else {
        let bytes = stream(file, &format!("{storage}__substg1.0_{id:04X}001E")).ok()?;
        match page {
            Some(page) => decode_code_page(Some(page), &bytes),
            None => decode_text_bytes(&bytes, false).0,
        }
    };
    let text = text.trim_matches('\0').trim();
    (!text.is_empty()).then(|| clean_invisible_text(text))
}

/// An Outlook message (`.msg`).
pub(super) fn outlook_message(bytes: &[u8]) -> Result<ParsedPreview, String> {
    const SUBJECT: u16 = 0x0037;
    const SENDER_NAME: u16 = 0x0C1A;
    const SENDER_ADDRESS: u16 = 0x0C1F;
    const SENDER_SMTP: u16 = 0x5D01;
    const DISPLAY_TO: u16 = 0x0E04;
    const BODY: u16 = 0x1000;
    const LONG_FILENAME: u16 = 0x3707;
    const FILENAME: u16 = 0x3704;
    const SUBMITTED: u32 = 0x0039_0040;
    const DELIVERED: u32 = 0x0E06_0040;
    const MESSAGE_CODE_PAGE: u32 = 0x3FFD_0003;
    const INTERNET_CODE_PAGE: u32 = 0x3FDE_0003;

    let mut file = compound(bytes)?;
    // Values of a fixed size: a header, then 16 bytes for each.
    let fixed = stream(&mut file, "__properties_version1.0")?;
    let value = |tag: u32| {
        fixed
            .get(32..)?
            .as_chunks::<16>()
            .0
            .iter()
            .find(|entry| u32_at(entry.as_slice(), 0) == Some(tag))?
            .get(8..16)
    };
    let number = |tag| value(tag).and_then(|bytes| u32_at(bytes, 0));
    let page = number(MESSAGE_CODE_PAGE).or_else(|| number(INTERNET_CODE_PAGE));
    let date = value(SUBMITTED)
        .or_else(|| value(DELIVERED))
        .and_then(|bytes| file_time(u64::from_le_bytes(bytes.try_into().ok()?)));

    let mut text = |id| item_text(&mut file, "", id, page);
    let subject = text(SUBJECT).unwrap_or_else(|| "(No subject)".to_owned());
    let name = text(SENDER_NAME);
    let address = text(SENDER_SMTP).or_else(|| {
        // Inside an organization this may be a directory path instead.
        text(SENDER_ADDRESS).filter(|address| address.contains('@'))
    });
    let from = match (name, address) {
        (Some(name), Some(address)) if name != address => format!("{name} <{address}>"),
        (name, address) => address.or(name).unwrap_or_default(),
    };
    let to = text(DISPLAY_TO).unwrap_or_default();
    let mut text_body = text(BODY);

    let html = ["1013001F", "1013001E", "10130102"]
        .into_iter()
        .find_map(|tag| {
            let bytes = stream(&mut file, &format!("__substg1.0_{tag}")).ok()?;
            Some(match (tag, number(INTERNET_CODE_PAGE)) {
                ("1013001F", _) => utf16(&bytes),
                (_, Some(page)) => decode_code_page(Some(page), &bytes),
                (_, None) => decode_text_bytes(&bytes, false).0,
            })
        })
        .or_else(|| {
            let packed = stream(&mut file, "__substg1.0_10090102").ok()?;
            match rtf::body(&rtf::decompress(&packed)?, decode_code_page)? {
                rtf::Body::Html(html) => Some(html),
                rtf::Body::Text(text) => {
                    text_body.get_or_insert(text);
                    None
                }
            }
        });

    let storages: Vec<String> = file
        .read_root_storage()
        .filter(|entry| entry.is_storage() && entry.name().starts_with("__attach_version1.0_"))
        .map(|entry| format!("{}/", entry.name()))
        .collect();
    let inner_attachments = storages
        .iter()
        .map(|storage| {
            let name = item_text(&mut file, storage, LONG_FILENAME, page)
                .or_else(|| item_text(&mut file, storage, FILENAME, page));
            let name = sanitize_filename(name.as_deref(), "attachment").name;
            // A message inside a message has no bytes of its own.
            match file.entry(format!("{storage}__substg1.0_37010102")) {
                Ok(data) if data.is_stream() => {
                    format!("{name} ({})", format_file_size(data.len()))
                }
                _ => name,
            }
        })
        .collect();

    Ok(ParsedPreview::Email {
        subject,
        from,
        to,
        date,
        text_body,
        sanitized_html: html.map(|html| clean_html(&html)),
        inner_attachments,
    })
}

/// A Windows FILETIME, which counts from 1601 in steps of 100 ns.
fn file_time(ticks: u64) -> Option<String> {
    const TO_UNIX_SECONDS: i64 = 11_644_473_600;

    let seconds = i64::try_from(ticks / 10_000_000).ok()? - TO_UNIX_SECONDS;
    Some(jiff::Timestamp::from_second(seconds).ok()?.to_string())
}

/// The picture of itself an iWork document carries.
pub(super) enum Likeness {
    Pdf(Vec<u8>),
    Jpeg(Vec<u8>),
}

/// The best picture in a Pages, Numbers or Keynote document. Newer ones only
/// have that of the first page.
pub(super) fn iwork_likeness(bytes: &[u8]) -> Option<Likeness> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).ok()?;
    let mut read = |suffix: &str| {
        let name = archive
            .file_names()
            .find(|name| {
                name.strip_suffix(suffix)
                    .is_some_and(|folder| folder.is_empty() || folder.ends_with('/'))
            })?
            .to_owned();
        let mut data = Vec::new();
        archive
            .by_name(&name)
            .ok()?
            .take(MAX_ARCHIVE_ENTRY_BYTES)
            .read_to_end(&mut data)
            .ok()?;
        Some(data)
    };
    if let Some(pdf) = read("QuickLook/Preview.pdf") {
        return Some(Likeness::Pdf(pdf));
    }
    read("preview.jpg")
        .or_else(|| read("QuickLook/Thumbnail.jpg"))
        .map(Likeness::Jpeg)
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    fn labels() -> PreviewLabels {
        PreviewLabels::read(|key| match key {
            "mail.reader.preview.slide" => "Slide %{number}".to_owned(),
            key => key.to_owned(),
        })
    }

    fn compound_file(streams: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut file = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        for (path, data) in streams {
            if let Some((storage, _)) = path.rsplit_once('/')
                && !file.exists(storage)
            {
                file.create_storage(storage).unwrap();
            }
            file.create_stream(path).unwrap().write_all(data).unwrap();
        }
        file.flush().unwrap();
        file.into_inner().into_inner()
    }

    fn wide(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn a_word_97_document_shows_its_pieces_without_field_codes() {
        let latin = b"Caf\xE9 *menu*\rTea\x07Milk\x07\x07";
        let unicode = "\u{13}HYPERLINK \"x\"\u{14}报价\u{15}单\r隐藏脚注";
        let shown = u32::try_from(latin.len() + unicode.chars().count() - 4).unwrap();
        let first = u32::try_from(latin.len()).unwrap();
        let end = shown + 4;

        let mut document = vec![0_u8; 0x400];
        document[..4].copy_from_slice(&[0xEC, 0xA5, 0xC1, 0x00]);
        document[0x0B] = 0x02;
        document[0x4C..0x50].copy_from_slice(&shown.to_le_bytes());
        document.extend_from_slice(latin);
        document.resize(0x600, 0);
        document.extend(wide(unicode));

        // A formatting block, then the piece table.
        let mut table = vec![1, 2, 0, 9, 9, 2];
        table.extend(28_u32.to_le_bytes());
        for position in [0, first, end] {
            table.extend(position.to_le_bytes());
        }
        for place in [(0x400_u32 * 2) | 1 << 30, 0x600] {
            table.extend([0, 0]);
            table.extend(place.to_le_bytes());
            table.extend([0, 0]);
        }
        let size = u32::try_from(table.len()).unwrap();
        document[0x01A6..0x01AA].copy_from_slice(&size.to_le_bytes());

        let file = compound_file(&[("WordDocument", document), ("1Table", table)]);
        assert_eq!(compound_format(&file), AttachmentFormat::LegacyDocument);
        assert_eq!(
            word_markdown(&file, &labels()).unwrap(),
            "Café \\*menu\\*\n\nTea \\| Milk\n\n报价单\n\n"
        );
    }

    fn atom(head: u16, kind: u16, data: &[u8]) -> Vec<u8> {
        let mut record = head.to_le_bytes().to_vec();
        record.extend(kind.to_le_bytes());
        record.extend(u32::try_from(data.len()).unwrap().to_le_bytes());
        record.extend(data);
        record
    }

    #[test]
    fn a_powerpoint_97_file_shows_the_slides_of_its_last_save() {
        let offset = |bytes: &[u8]| u32::try_from(bytes.len()).unwrap();
        let slide = |text: &str| {
            atom(
                0x0F,
                0x03EE,
                &atom(0x0F, 0xF00D, &atom(0, 0x0FA0, &wide(text))),
            )
        };
        let mut stream = Vec::new();

        let outline = [
            atom(0, 0x03F3, &2_u32.to_le_bytes()),
            atom(0, 0x0FA8, b"Title\rPoint"),
        ]
        .concat();
        let document_at = offset(&stream);
        stream.extend(atom(0x0F, 0x03E8, &atom(0x0F, 0x0FF0, &outline)));
        let old_at = offset(&stream);
        stream.extend(slide("before"));
        let save = |stream: &mut Vec<u8>, entries: &[u32], earlier: u32| {
            let directory = offset(stream);
            let entries: Vec<u8> = entries.iter().flat_map(|n| n.to_le_bytes()).collect();
            stream.extend(atom(0, 0x1772, &entries));
            let edit = offset(stream);
            let fields = [0, 0, earlier, directory, 1, 0, 0];
            let fields: Vec<u8> = fields.iter().flat_map(|n: &u32| n.to_le_bytes()).collect();
            stream.extend(atom(0, 0x0FF5, &fields));
            edit
        };
        let first = save(&mut stream, &[(2 << 20) | 1, document_at, old_at], 0);
        let new_at = offset(&stream);
        stream.extend(slide("改后"));
        let last = save(&mut stream, &[(1 << 20) | 2, new_at], first);

        let mut user = vec![0_u8; 16];
        user.extend(last.to_le_bytes());
        let file = compound_file(&[("PowerPoint Document", stream), ("Current User", user)]);
        assert_eq!(compound_format(&file), AttachmentFormat::LegacyPresentation);
        assert_eq!(
            powerpoint_markdown(&file, &labels()).unwrap(),
            "## Slide 1\n\n- Title\n- Point\n- 改后\n\n"
        );
    }

    #[test]
    fn an_outlook_message_shows_its_header_body_and_files() {
        let mut fixed = vec![0_u8; 32];
        fixed.extend(0x0039_0040_u32.to_le_bytes());
        fixed.extend([0; 4]);
        fixed.extend(((1_764_547_200_u64 + 11_644_473_600) * 10_000_000).to_le_bytes());
        let file = compound_file(&[
            ("__properties_version1.0", fixed),
            ("__substg1.0_0037001F", wide("会议纪要")),
            ("__substg1.0_0C1A001F", wide("Ada")),
            ("__substg1.0_5D01001F", wide("ada@example.org")),
            ("__substg1.0_0E04001F", wide("Grace")),
            ("__substg1.0_1000001F", wide("See the file.")),
            (
                "__substg1.0_10130102",
                b"<p>See the <b>file</b>.<script>x</script></p>".to_vec(),
            ),
            (
                "__attach_version1.0_#00000000/__substg1.0_3707001F",
                wide("notes.txt"),
            ),
            (
                "__attach_version1.0_#00000000/__substg1.0_37010102",
                b"notes".to_vec(),
            ),
        ]);
        assert_eq!(compound_format(&file), AttachmentFormat::OutlookMessage);
        let ParsedPreview::Email {
            subject,
            from,
            to,
            date,
            text_body,
            sanitized_html,
            inner_attachments,
        } = outlook_message(&file).unwrap()
        else {
            panic!("expected a message");
        };
        assert_eq!(subject, "会议纪要");
        assert_eq!(from, "Ada <ada@example.org>");
        assert_eq!(to, "Grace");
        assert_eq!(date.as_deref(), Some("2025-12-01T00:00:00Z"));
        assert_eq!(text_body.as_deref(), Some("See the file."));
        assert_eq!(
            sanitized_html.as_deref(),
            Some("<p>See the <b>file</b>.</p>")
        );
        assert_eq!(inner_attachments, ["notes.txt (5 B)"]);
    }

    #[test]
    fn a_damaged_office_file_is_refused() {
        for (path, data) in [
            ("WordDocument", vec![0xEC, 0xA5, 0xC1, 0x00]),
            ("PowerPoint Document", vec![0xFF; 64]),
            ("Workbook", vec![0xFF; 64]),
        ] {
            let mut streams = vec![(path, data)];
            streams.push(("0Table", Vec::new()));
            streams.push(("Current User", vec![0xFF; 32]));
            let file = compound_file(&streams);
            assert!(word_markdown(&file, &labels()).is_err());
            assert!(powerpoint_markdown(&file, &labels()).is_err());
            assert!(excel_sheets(&file).is_err());
        }
    }
}
