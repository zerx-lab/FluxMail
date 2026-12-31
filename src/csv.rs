//! Read local CSV files and tab-separated spreadsheet selections. Keep
//! source lines for the user to verify individual rows before importing.

/// Bound both the cells we read and the rectangle produced by padding
/// sparse rows. A wide header and many short rows can otherwise turn a
/// small pasted table into millions of empty strings.
pub(crate) const MAX_CELLS: usize = 512_000;

/// A table whose rows all have as many cells as it has headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Table {
    pub(crate) headers: Vec<String>,
    pub(crate) rows: Vec<Record>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Record {
    /// The line of the text it starts on, from 1.
    pub(crate) line: usize,
    pub(crate) cells: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TableError {
    TooManyCells,
    /// The bytes are not text in an encoding a table is saved in.
    Encoding,
    /// There is no header row.
    Empty,
    /// There is a header row and nothing under it.
    NoRows,
    /// The quote opened on this line is never closed.
    OpenQuote(usize),
    /// The row on this line has more cells than there are headers.
    ExtraCells(usize),
}

/// The text of a file: UTF-8, or UTF-16 with a byte order mark, which is what
/// spreadsheets save as "Unicode text".
pub(crate) fn decode(bytes: Vec<u8>) -> Result<String, TableError> {
    let wide = |rest: &[u8], unit: fn([u8; 2]) -> u16| {
        let (pairs, []) = rest.as_chunks::<2>() else {
            return Err(TableError::Encoding);
        };
        char::decode_utf16(pairs.iter().map(|pair| unit(*pair)))
            .collect::<Result<String, _>>()
            .map_err(|_| TableError::Encoding)
    };
    match bytes.as_slice() {
        [0xff, 0xfe, rest @ ..] => wide(rest, u16::from_le_bytes),
        [0xfe, 0xff, rest @ ..] => wide(rest, u16::from_be_bytes),
        _ => String::from_utf8(bytes).map_err(|_| TableError::Encoding),
    }
}

/// Reads `text`, whose first row names the columns. Rows without any text are
/// left out, short rows are filled up with empty cells.
pub(crate) fn parse(text: &str) -> Result<Table, TableError> {
    parse_with_limit(text, MAX_CELLS)
}

fn parse_with_limit(text: &str, limit: usize) -> Result<Table, TableError> {
    parse_table(text, limit, true)
}

/// Column mapping can use the first row as data. Its trailing empty cells
/// still count, and even a single row is useful. The caller must check
/// Table::has_unheaded_data if the user designates it as a header instead.
pub(crate) fn parse_for_mapping(text: &str) -> Result<Table, TableError> {
    parse_table(text, MAX_CELLS, false)
}

fn named_width(headers: &[String]) -> usize {
    headers
        .iter()
        .rposition(|h| !h.trim().is_empty())
        .map_or(0, |last| last + 1)
}

impl Table {
    pub(crate) fn has_unheaded_data(&self) -> bool {
        let width = named_width(&self.headers);
        width < self.headers.len()
            && self.rows.iter().any(|row| {
                row.cells
                    .iter()
                    .skip(width)
                    .any(|cell| !cell.trim().is_empty())
            })
    }
}

fn parse_table(text: &str, limit: usize, require_header: bool) -> Result<Table, TableError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut records = records(text, delimiter(text), limit)?.into_iter();
    let mut headers = records.next().ok_or(TableError::Empty)?.cells;
    if require_header {
        headers.truncate(named_width(&headers));
    }
    for header in &mut headers {
        *header = header.trim().to_owned();
    }
    if records
        .len()
        .saturating_add(1)
        .saturating_mul(headers.len())
        > limit
    {
        return Err(TableError::TooManyCells);
    }
    let rows = records
        .map(|mut record| {
            let extra = record.cells.iter().skip(headers.len());
            if extra.into_iter().any(|cell| !cell.trim().is_empty()) {
                return Err(TableError::ExtraCells(record.line));
            }
            record.cells.resize(headers.len(), String::new());
            Ok(record)
        })
        .collect::<Result<Vec<_>, _>>()?;
    if require_header && rows.is_empty() {
        return Err(TableError::NoRows);
    }
    Ok(Table { headers, rows })
}

/// What separates the cells, by the first row with text, outside quotes: a tab
/// if it has one, for nobody writes those in a column's name; else whichever
/// of comma and semicolon it has more of.
fn delimiter(text: &str) -> char {
    let mut counts = [('\t', 0_usize), (',', 0), (';', 0)];
    let mut quoted = false;
    let mut blank = true;
    for ch in text.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                blank = false;
            }
            '\n' | '\r' if !quoted => {
                if !blank {
                    break;
                }
                counts = counts.map(|(ch, _)| (ch, 0));
            }
            _ if quoted => {}
            _ => {
                if let Some((_, count)) = counts.iter_mut().find(|(one, _)| *one == ch) {
                    *count += 1;
                } else if !ch.is_whitespace() {
                    blank = false;
                }
            }
        }
    }
    match counts {
        [(tab, 1..), ..] => tab,
        [_, (_, commas), (semicolon, semicolons)] if semicolons > commas => semicolon,
        _ => ',',
    }
}

/// The records of `text` that hold any text.
fn records(text: &str, delimiter: char, limit: usize) -> Result<Vec<Record>, TableError> {
    let mut records = Vec::new();
    let mut remaining = limit;
    let mut chars = text.chars().peekable();
    let mut line = 1_usize;
    while chars.peek().is_some() {
        let start = line;
        let mut cells = Vec::new();
        let mut cell = String::new();
        // A quote opens a quoted cell only at the cell's start; anywhere else
        // it is a character like any other.
        let mut fresh = true;
        loop {
            match chars.next() {
                Some('"') if fresh => {
                    fresh = false;
                    let opened = line;
                    loop {
                        match chars.next() {
                            Some('"') if chars.next_if_eq(&'"').is_some() => cell.push('"'),
                            Some('"') => break,
                            Some(ch) => {
                                if ch == '\n' || ch == '\r' && chars.peek() != Some(&'\n') {
                                    line += 1;
                                }
                                cell.push(ch);
                            }
                            None => return Err(TableError::OpenQuote(opened)),
                        }
                    }
                }
                Some(ch) if ch == delimiter => {
                    // There must still be room for the cell after this one.
                    if cells.len().saturating_add(1) >= remaining {
                        return Err(TableError::TooManyCells);
                    }
                    cells.push(std::mem::take(&mut cell));
                    fresh = true;
                }
                Some(ch @ ('\r' | '\n')) => {
                    if ch == '\r' {
                        chars.next_if_eq(&'\n');
                    }
                    line += 1;
                    break;
                }
                Some(ch) => {
                    fresh = false;
                    cell.push(ch);
                }
                None => break,
            }
        }
        cells.push(cell);
        if cells.iter().any(|cell| !cell.trim().is_empty()) {
            remaining = remaining
                .checked_sub(cells.len())
                .ok_or(TableError::TooManyCells)?;
            records.push(Record { line: start, cells });
        }
    }
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_raw_and_padded_cells_are_bounded_before_expansion() {
        assert_eq!(
            parse_with_limit("a,b,c\nx\ny", 8),
            Err(TableError::TooManyCells)
        );
        assert_eq!(
            parse_with_limit("a,b,c\nx,,,,,,", 8),
            Err(TableError::TooManyCells)
        );
        assert_eq!(parse_with_limit("a,b,c\nx\ny", 9).unwrap().rows.len(), 2);
        assert!(parse_with_limit("a,b\n\"x, y\",z", 4).is_ok());
    }

    #[test]
    fn explicit_mapping_preserves_width_without_relaxing_named_imports_or_cell_limits() {
        let text = "Title,Owner,\nCheck,Bob,2030-01-07";
        assert_eq!(parse(text), Err(TableError::ExtraCells(2)));
        assert!(parse_for_mapping(text).unwrap().has_unheaded_data());
        assert_eq!(parse_for_mapping("Check,Bob,").unwrap().headers.len(), 3);
        assert_eq!(parse("Check,Bob,"), Err(TableError::NoRows));
        assert_eq!(
            parse_table("a,b,\nx\ny", 8, false),
            Err(TableError::TooManyCells)
        );
        assert_eq!(
            parse_for_mapping("a,b,\nx,y,z,extra"),
            Err(TableError::ExtraCells(2))
        );
    }

    fn cells(table: &Table) -> Vec<Vec<&str>> {
        table
            .rows
            .iter()
            .map(|row| row.cells.iter().map(String::as_str).collect())
            .collect()
    }

    #[test]
    fn quoted_cells_keep_delimiters_quotes_and_line_breaks() {
        let table = parse(
            "email,note\r\nada@example.org,\"Hello, \"\"Ada\"\"\r\nsecond line\"\r\ngrace@example.org,5\" lens\r\n",
        )
        .unwrap();
        assert_eq!(table.headers, ["email", "note"]);
        assert_eq!(
            cells(&table),
            [
                vec!["ada@example.org", "Hello, \"Ada\"\r\nsecond line"],
                vec!["grace@example.org", "5\" lens"],
            ]
        );
        // The line in the file, past the break inside the quotes.
        assert_eq!(table.rows[1].line, 4);
    }

    #[test]
    fn byte_order_marks_and_blank_lines_are_not_data() {
        let table = parse("\u{feff}\n\nemail,name\n\n , \nada@example.org\n\n").unwrap();
        assert_eq!(table.headers, ["email", "name"]);
        assert_eq!(cells(&table), [vec!["ada@example.org", ""]]);
        assert_eq!(table.rows[0].line, 6);
    }

    #[test]
    fn the_delimiter_is_read_from_the_header_outside_quotes() {
        let pasted = parse("email\tname, title\nada@example.org\tAda, Dr.").unwrap();
        assert_eq!(pasted.headers, ["email", "name, title"]);
        assert_eq!(cells(&pasted), [vec!["ada@example.org", "Ada, Dr."]]);
        let semicolons = parse("\"a,b,c\";email\n1;ada@example.org").unwrap();
        assert_eq!(semicolons.headers, ["a,b,c", "email"]);
        let single = parse("email\rada@example.org\r").unwrap();
        assert_eq!(cells(&single), [vec!["ada@example.org"]]);
    }

    #[test]
    fn malformed_tables_name_the_line() {
        assert_eq!(parse(" \n\n"), Err(TableError::Empty));
        assert_eq!(parse("email,name\n\n"), Err(TableError::NoRows));
        assert_eq!(
            parse("email\nada@example.org\n\"open"),
            Err(TableError::OpenQuote(3))
        );
        assert_eq!(
            parse("email,name,\nada@example.org,Ada,,\ngrace@example.org,Grace,extra"),
            Err(TableError::ExtraCells(3))
        );
    }

    #[test]
    fn files_decode_as_utf8_or_marked_utf16() {
        assert_eq!(decode("邮箱".into()).unwrap(), "邮箱");
        let wide: Vec<u8> = [0xff, 0xfe]
            .into_iter()
            .chain("邮箱".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        assert_eq!(decode(wide.clone()).unwrap(), "邮箱");
        assert_eq!(
            decode(wide[..wide.len() - 1].to_vec()),
            Err(TableError::Encoding)
        );
        // "邮" in GBK.
        assert_eq!(decode(vec![0xd3, 0xca]), Err(TableError::Encoding));
    }
}
