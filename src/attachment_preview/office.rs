//! Office files besides the current Microsoft ones: the binary Word, Excel and
//! PowerPoint formats, Outlook messages, OpenDocument presentations, iWork
//! documents and RTF. Text only, except where the file has a picture of itself.

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    io::{Cursor, Read, Write},
};

use calamine::{Data, DataRef, DataType as _, ExcelDateTime, Reader as _, Xls, XlsOptions, Xlsb};
use fluxmail_rtf as rtf;

use super::{
    AttachmentFormat, DateFormat, MAX_DOC_TEXT_BYTES, MAX_SHEET_TEXT_BYTES, MAX_SHEETS,
    MAX_TABLE_COLS, MAX_TABLE_ROWS, ParsedPreview, PreviewLabels, SheetData, cell_start,
    clean_html, decode_text_bytes, numbered, read_zip_xml, shape_sheet,
};
use crate::{
    attachment_security::MAX_ARCHIVE_ENTRY_BYTES,
    mail_security::{clean_invisible_text, format_file_size, sanitize_filename},
};

const MAX_STREAM_BYTES: u64 = 64 * 1024 * 1024;
/// The cells of all sheets of an old workbook, the empty ones between others
/// included: it is read whole.
const MAX_WORKBOOK_CELLS: usize = 8_000_000;
/// The characters those cells say, counted once for every cell that says them.
const MAX_WORKBOOK_CHARS: u64 = 64 * 1024 * 1024;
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

/// What a table cell shows of `cell`, noting in `cut` that there was more.
fn cell_text(cell: &Data, cut: &mut bool) -> String {
    match cell {
        Data::DateTime(moment) => moment_text(moment),
        Data::String(text) => cell_start(text, cut).to_owned(),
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

/// The records of a BIFF stream from `at`: where each one's data starts, its
/// type and its data. Ends at the first that is cut short.
fn biff_records(stream: &[u8], mut at: usize) -> impl Iterator<Item = (usize, u16, &[u8])> {
    std::iter::from_fn(move || {
        let &[kind_low, kind_high, low, high] = stream.get(at..)?.first_chunk()?;
        let start = at.saturating_add(4);
        at = start.saturating_add(usize::from(u16::from_le_bytes([low, high])));
        let kind = u16::from_le_bytes([kind_low, kind_high]);
        Some((start, kind, stream.get(start..at)?))
    })
}

/// The length of each string of a shared string table, read as calamine reads
/// them: `data` is the record's, and `more` that of its `CONTINUE` records.
fn string_lengths<'a>(data: &'a [u8], mut more: impl Iterator<Item = &'a [u8]>) -> Vec<u16> {
    let mut lengths = Vec::new();
    let mut data = data.get(8..).unwrap_or_default();
    loop {
        if data.is_empty() {
            let Some(next) = more.next() else {
                return lengths;
            };
            data = next;
        }
        if data.is_empty() {
            lengths.push(0);
            continue;
        }
        let Some((&[low, high, flags], mut rest)) = data.split_first_chunk() else {
            return lengths;
        };
        // Formatting runs and phonetic data follow the characters.
        let mut after = 0_usize;
        if flags & 0x8 != 0 {
            let Some((&runs, tail)) = rest.split_first_chunk() else {
                return lengths;
            };
            after = usize::from(u16::from_le_bytes(runs)).saturating_mul(4);
            rest = tail;
        }
        if flags & 0x4 != 0 {
            let Some((&extra, tail)) = rest.split_first_chunk() else {
                return lengths;
            };
            let Ok(extra) = usize::try_from(i32::from_le_bytes(extra)) else {
                return lengths;
            };
            after = after.saturating_add(extra);
            rest = tail;
        }
        data = rest;
        let length = u16::from_le_bytes([low, high]);
        lengths.push(length);
        let mut left = usize::from(length);
        let mut width = if flags & 0x1 != 0 { 2 } else { 1 };
        while left > 0 {
            let read = left.min(data.len() / width);
            data = data.get(read * width..).unwrap_or_default();
            left -= read;
            if left > 0 {
                // What continues a string says anew how wide it is.
                let Some((&flags, tail)) = more.next().and_then(<[u8]>::split_first) else {
                    return lengths;
                };
                width = if flags & 0x1 != 0 { 2 } else { 1 };
                data = tail;
            }
        }
        while after > 0 {
            if data.is_empty() {
                let Some(next) = more.next() else {
                    return lengths;
                };
                data = next;
            }
            let read = after.min(data.len());
            data = data.get(read..).unwrap_or_default();
            after -= read;
        }
    }
}

/// The characters calamine takes room for to hold what a record of a cell
/// says.
fn record_characters(kind: u16, data: &[u8], shared: &[u16]) -> u16 {
    let count = |at| {
        data.get(at..)
            .and_then(<[u8]>::first_chunk)
            .map(|&count| u16::from_le_bytes(count))
    };
    match kind {
        // LabelSst names a shared string.
        0x00FD => data
            .get(6..)
            .and_then(<[u8]>::first_chunk)
            .and_then(|&index| usize::try_from(u32::from_le_bytes(index)).ok())
            .and_then(|index| shared.get(index).copied()),
        // Label and RString, then the text a formula came to.
        0x0204 | 0x00D6 => count(6),
        0x0207 => count(0),
        _ => None,
    }
    .unwrap_or_default()
}

/// The old workbook in `bytes`, as calamine may be given it.
///
/// It reads a workbook whole, giving every cell its own copy of a shared
/// string and decoding a shared formula again for each cell, before any of it
/// can be looked at. So what the cells say is counted here first, record by
/// record as calamine reads them, and the formulas, which are not shown, are
/// emptied.
fn bounded_workbook(bytes: &[u8]) -> Result<Cow<'_, [u8]>, String> {
    let mut file = compound(bytes)?;
    // As calamine picks it.
    let path = if file.is_stream("Workbook") {
        "Workbook"
    } else {
        "Book"
    };
    let mut workbook = Vec::new();
    file.open_stream(path)
        .and_then(|mut stream| stream.read_to_end(&mut workbook))
        .map_err(|error| error.to_string())?;

    // The globals say where the sheets start and what the shared strings are.
    let mut globals = true;
    let mut starts = Vec::new();
    let mut sheets = Vec::new();
    let mut shared = Vec::new();
    let mut formulas = Vec::new();
    for (at, kind, data) in biff_records(&workbook, 0) {
        let start = at.saturating_sub(4);
        starts.push(start);
        // Where a formula keeps the length of its tokens.
        if kind == 0x0006 && data.len() >= 22 {
            formulas.push(at.saturating_add(20));
        }
        if !globals {
            continue;
        }
        match kind {
            0x000A => globals = false,
            0x0085 => sheets.extend(data.first_chunk().map(|&at| u32::from_le_bytes(at))),
            0x00FC => {
                let more = biff_records(&workbook, at.saturating_add(data.len()))
                    .take_while(|(_, kind, _)| *kind == 0x003C)
                    .map(|(_, _, data)| data);
                shared = string_lengths(data, more);
            }
            _ => {}
        }
    }

    // Sheets follow one another, so reading them all passes each record about
    // once. Those that miss their end run on through the ones after them.
    let mut passes_left = starts.len().saturating_mul(4);
    let mut characters = 0_u64;
    let mut read = HashSet::new();
    for sheet in sheets {
        // Elsewhere than at a record's start, it would read records that the
        // emptying below has not seen. It reads and keeps a sheet again for
        // every name it has, so each may have one, and they start where a
        // sheet does: names into the middle of one would read it again too.
        let sheet = usize::try_from(sheet)
            .ok()
            .filter(|at| starts.binary_search(at).is_ok() && read.insert(*at))
            .filter(|&at| {
                biff_records(&workbook, at)
                    .next()
                    .is_some_and(|(_, kind, _)| kind == 0x0809)
            })
            .ok_or("Spreadsheet is damaged.")?;
        // A chart inside a sheet is a stream of its own, which is skipped.
        let mut begun = false;
        let mut depth = 0_usize;
        for (_, kind, data) in biff_records(&workbook, sheet) {
            passes_left = passes_left
                .checked_sub(1)
                .ok_or("Spreadsheet is damaged.")?;
            match kind {
                0x0809 if begun => depth += 1,
                0x0809 => begun = true,
                0x000A if depth > 0 => depth -= 1,
                0x000A => break,
                _ if depth == 0 => {
                    characters += u64::from(record_characters(kind, data, &shared));
                    if characters > MAX_WORKBOOK_CHARS {
                        return Err("Spreadsheet exceeds safe preview size limit.".to_owned());
                    }
                }
                _ => {}
            }
        }
    }

    if formulas.is_empty() {
        return Ok(Cow::Borrowed(bytes));
    }
    // A formula without tokens is decoded to a short line saying so.
    for at in formulas {
        if let Some(length) = workbook.get_mut(at..at.saturating_add(2)) {
            length.fill(0);
        }
    }
    let mut file =
        cfb::CompoundFile::open(Cursor::new(bytes.to_vec())).map_err(|error| error.to_string())?;
    file.open_stream(path)
        .and_then(|mut stream| {
            stream.write_all(&workbook)?;
            stream.flush()
        })
        .map_err(|error| error.to_string())?;
    Ok(Cow::Owned(file.into_inner().into_inner()))
}

/// The sheets of an Excel 5 to 2003 workbook.
pub(super) fn excel_sheets(bytes: &[u8]) -> Result<Vec<SheetData>, String> {
    let workbook = bounded_workbook(bytes)?;
    let mut options = XlsOptions::default();
    options.max_cells = MAX_WORKBOOK_CELLS;
    let mut book = Xls::new_with_options(Cursor::new(workbook.as_ref()), options)
        .map_err(|e| e.to_string())?;
    let mut sheets = Vec::new();
    for name in book.sheet_names().into_iter().take(MAX_SHEETS) {
        let Ok(range) = book.worksheet_range(&name) else {
            continue;
        };
        let left = range
            .start()
            .and_then(|(_, column)| usize::try_from(column).ok())
            .unwrap_or_default();
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut truncated = false;
        let mut text_bytes = 0_usize;
        for cells in range.rows().take(MAX_TABLE_ROWS + 1) {
            if text_bytes > MAX_SHEET_TEXT_BYTES {
                break;
            }
            let mut row: Vec<String> = std::iter::repeat_n(String::new(), left)
                .chain(cells.iter().map(|cell| cell_text(cell, &mut truncated)))
                .take(MAX_TABLE_COLS)
                .collect();
            while row.last().is_some_and(String::is_empty) {
                row.pop();
            }
            text_bytes += row.iter().map(String::len).sum::<usize>();
            rows.push(row);
        }
        truncated |= range.height() > rows.len();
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
        let mut text_bytes = 0_usize;
        while let Some(cell) = cells.next_cell().map_err(|e| e.to_string())? {
            let (row, column) = cell.get_position();
            let (Ok(row), Ok(column)) = (usize::try_from(row), usize::try_from(column)) else {
                continue;
            };
            if cell.get_value().is_empty() || column >= MAX_TABLE_COLS {
                continue;
            }
            if row > MAX_TABLE_ROWS || text_bytes > MAX_SHEET_TEXT_BYTES {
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
                    *slot = match cell.get_value() {
                        // Not copied whole first: every cell may name it.
                        DataRef::SharedString(text) => cell_start(text, &mut truncated).to_owned(),
                        value => cell_text(&Data::from(value.clone()), &mut truncated),
                    };
                    text_bytes += slot.len();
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
    use super::{super::MAX_CELL_CHARS, *};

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

    fn biff(kind: u16, data: &[u8]) -> Vec<u8> {
        let mut record = kind.to_le_bytes().to_vec();
        record.extend(u16::try_from(data.len()).unwrap().to_le_bytes());
        record.extend(data);
        record
    }

    /// An Excel 97 file of one sheet, `a`, with the records `cells`. The first
    /// of the `shared` strings runs on into a `CONTINUE` record.
    fn workbook_97(shared: &[&str], cells: &[u8]) -> Vec<u8> {
        workbook_named(&[(b'a', 0)], shared, cells)
    }

    /// As [`workbook_97`], with `names` for its sheet, each so many bytes past
    /// the start of it.
    fn workbook_named(names: &[(u8, u32)], shared: &[&str], cells: &[u8]) -> Vec<u8> {
        let (first, others) = shared.split_first().unwrap();
        let (head, tail) = first.as_bytes().split_at(first.len() / 2);
        let mut table = vec![0_u8; 8];
        table.extend(u16::try_from(first.len()).unwrap().to_le_bytes());
        table.push(0);
        table.extend(head);
        let mut rest = vec![0_u8];
        rest.extend(tail);
        for text in others {
            rest.extend(u16::try_from(text.len()).unwrap().to_le_bytes());
            rest.push(0);
            rest.extend(text.as_bytes());
        }
        let strings = [biff(0x00FC, &table), biff(0x003C, &rest)].concat();

        let sheets_at = |at: u32| -> Vec<u8> {
            names
                .iter()
                .flat_map(|(name, past)| {
                    let mut data = (at + past).to_le_bytes().to_vec();
                    data.extend([0, 0, 1, 0, *name]);
                    biff(0x0085, &data)
                })
                .collect()
        };
        let globals = |at| {
            [
                biff(0x0809, &[0, 6, 5, 0]),
                sheets_at(at),
                strings.clone(),
                biff(0x000A, &[]),
            ]
            .concat()
        };
        let at = u32::try_from(globals(0).len()).unwrap();
        let stream = [
            globals(at),
            biff(0x0809, &[0, 6, 0x10, 0]),
            cells.to_vec(),
            biff(0x000A, &[]),
        ]
        .concat();
        compound_file(&[("Workbook", stream)])
    }

    /// The row, column and format every cell record starts with.
    fn place(row: u16, column: u16) -> Vec<u8> {
        [row, column, 0]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect()
    }

    /// `rows` by 26 cells, each naming the shared string `index`.
    fn naming(rows: std::ops::Range<u16>, index: u32) -> Vec<u8> {
        rows.flat_map(|row| (0..26).map(move |column| (row, column)))
            .flat_map(|(row, column)| {
                let mut data = place(row, column);
                data.extend(index.to_le_bytes());
                biff(0x00FD, &data)
            })
            .collect()
    }

    fn shown_bytes(sheet: &SheetData) -> usize {
        sheet
            .headers
            .iter()
            .chain(sheet.rows.iter().flatten())
            .map(String::len)
            .sum()
    }

    #[test]
    fn an_old_workbook_cannot_multiply_one_string_into_gigabytes() {
        let long = "x".repeat(60_000);
        let shared = workbook_97(&[&long], &naming(0..60, 0));
        // Room is set aside for what a label claims to say, not for what it does.
        let labels: Vec<u8> = (0..1_100)
            .flat_map(|row| {
                let mut data = place(row, 0);
                data.extend([0xFF, 0xFF, 0, b'x']);
                biff(0x0204, &data)
            })
            .collect();
        for file in [shared, workbook_97(&["a"], &labels)] {
            assert_eq!(
                excel_sheets(&file).unwrap_err(),
                "Spreadsheet exceeds safe preview size limit."
            );
        }

        // Few enough to read: each cell and the sheet are still cut short.
        let sheets = excel_sheets(&workbook_97(&[&long], &naming(0..10, 0))).unwrap();
        let sheet = sheets.first().unwrap();
        assert!(sheet.truncated);
        assert!(shown_bytes(sheet) <= MAX_SHEET_TEXT_BYTES + MAX_TABLE_COLS * MAX_CELL_CHARS);
    }

    #[test]
    fn an_old_workbook_cannot_have_one_sheet_read_for_many_names() {
        let cells = naming(0..2, 0);
        // The second name is at the sheet's start, then at its first cell.
        for past in [0, 8] {
            let file = workbook_named(&[(b'a', 0), (b'b', past)], &["x"], &cells);
            assert_eq!(
                excel_sheets(&file).unwrap_err(),
                "Spreadsheet is damaged.",
                "{past}"
            );
        }
    }

    #[test]
    fn an_old_workbook_whose_sheets_run_through_one_another_is_refused() {
        // Every start but the last misses its end.
        let mut cells = biff(0x0809, &[]).repeat(9);
        cells.extend(naming(0..8, 0));
        let names: Vec<(u8, u32)> = (b'b'..=b'j').zip((8..).step_by(4)).collect();
        assert_eq!(names.len(), 9);
        assert_eq!(
            excel_sheets(&workbook_named(&names, &["x"], &cells)).unwrap_err(),
            "Spreadsheet is damaged."
        );
    }

    #[test]
    fn an_old_workbook_with_one_long_string_and_many_short_cells_opens() {
        let long = "x".repeat(MAX_CELL_CHARS);
        let mut cells = biff(0x00FD, &[place(0, 0), vec![0; 4]].concat());
        cells.extend(naming(1..201, 1));
        let sheets = excel_sheets(&workbook_97(&[&long, "a"], &cells)).unwrap();
        let sheet = sheets.first().unwrap();
        assert_eq!(sheet.headers.first(), Some(&long));
        assert_eq!(sheet.rows.len(), 200);
        assert_eq!(sheet.rows[199][25], "a");
        assert!(!sheet.truncated);
    }

    #[test]
    fn an_old_workbook_is_read_without_its_formulas() {
        // `1` after three runs of 255 spaces, shared by two cells.
        let mut tokens = vec![0x1E, 1, 0];
        for _ in 0..3 {
            tokens.extend([0x19, 0x40, 0, 0xFF]);
        }
        let formula = |row| {
            let mut data = place(row, 0);
            data.extend(1.0_f64.to_le_bytes());
            data.extend([0; 6]);
            // The tokens are those of the shared formula that starts at row 0.
            data.extend([5, 0, 1, 0, 0, 0, 0]);
            biff(0x0006, &data)
        };
        let mut shared = vec![0, 0, 1, 0, 0, 0, 0, 2];
        shared.extend(u16::try_from(tokens.len()).unwrap().to_le_bytes());
        shared.extend(tokens);
        let cells = [formula(0), biff(0x04BC, &shared), formula(1)].concat();
        let file = workbook_97(&["a"], &cells);

        let longest = |bytes: &[u8]| {
            let mut book = Xls::new(Cursor::new(bytes)).unwrap();
            let formulas = book.worksheet_formula("a").unwrap();
            formulas
                .used_cells()
                .map(|(_, _, f)| f.len())
                .max()
                .unwrap()
        };
        assert!(longest(&file) > 700);
        assert!(longest(&bounded_workbook(&file).unwrap()) < 100);

        let sheets = excel_sheets(&file).unwrap();
        let sheet = sheets.first().unwrap();
        assert_eq!(sheet.headers, ["1"]);
        assert_eq!(sheet.rows, [["1"]]);
    }

    /// A record of a binary workbook part.
    fn biff12(kind: u16, data: &[u8]) -> Vec<u8> {
        let low = u8::try_from(kind & 0x7F).unwrap();
        let high = u8::try_from(kind >> 7).unwrap();
        let mut record = if kind < 0x80 {
            vec![low]
        } else {
            vec![low | 0x80, high]
        };
        let mut left = data.len();
        loop {
            let byte = u8::try_from(left & 0x7F).unwrap();
            left >>= 7;
            if left == 0 {
                record.push(byte);
                break;
            }
            record.push(byte | 0x80);
        }
        record.extend(data);
        record
    }

    fn numbers(values: &[u32]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }

    #[test]
    fn a_binary_workbook_shows_only_the_start_of_a_long_string() {
        let counted = |text: &str| {
            let mut bytes = numbers(&[u32::try_from(text.len()).unwrap()]);
            bytes.extend(wide(text));
            bytes
        };
        let book = [
            biff12(
                0x009C,
                &[numbers(&[0, 1]), counted("rId1"), counted("a")].concat(),
            ),
            biff12(0x0090, &[]),
            biff12(0x009D, &[]),
        ]
        .concat();
        let strings = [
            biff12(0x009F, &numbers(&[1, 1])),
            biff12(
                0x0013,
                &[vec![0], counted(&"x".repeat(100 * 1024))].concat(),
            ),
        ]
        .concat();
        let mut sheet = [
            biff12(0x0081, &[]),
            biff12(0x0094, &numbers(&[0, 59, 0, 25])),
            biff12(0x0091, &[]),
        ]
        .concat();
        for row in 0..60 {
            sheet.extend(biff12(0x0000, &numbers(&[row])));
            for column in 0..26 {
                sheet.extend(biff12(0x0007, &numbers(&[column, 0, 0])));
            }
        }
        sheet.extend(biff12(0x0092, &[]));
        let rels: &[u8] = b"<Relationships><Relationship Id=\"rId1\" \
            Target=\"worksheets/sheet1.bin\"/></Relationships>";

        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, part) in [
            ("xl/_rels/workbook.bin.rels", rels),
            ("xl/workbook.bin", &book),
            ("xl/sharedStrings.bin", &strings),
            ("xl/worksheets/sheet1.bin", &sheet),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(part).unwrap();
        }
        let file = zip.finish().unwrap().into_inner();

        let sheets = binary_sheets(&file).unwrap();
        let sheet = sheets.first().unwrap();
        assert!(sheet.truncated);
        assert_eq!(sheet.headers.first().map(String::len), Some(MAX_CELL_CHARS));
        assert!(shown_bytes(sheet) <= MAX_SHEET_TEXT_BYTES + MAX_TABLE_COLS * MAX_CELL_CHARS);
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
