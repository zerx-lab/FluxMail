//! `format=flowed` text (RFC 3676): plain text whose long lines a writer
//! wrapped at spaces, each wrapped line ending in a space (a soft break),
//! so a reader can join them again and wrap at its own width.
//!
//! [`decode`] gives the text a person wrote: soft breaks joined, space
//! stuffing removed. [`encode`] is its inverse for outgoing text: it wraps
//! at [`WIDTH`] and stuffs the lines that would otherwise be misread.
//!
//! Quoting follows the mail in the wild rather than the letter of the RFC:
//! a quote prefix is a run of `>` marks, each with at most one space after
//! it (`> > text` and `>> text` are both depth 2), and a wrapped quoted line
//! repeats its prefix.

/// The most characters of a line [`encode`] writes, soft-break space and
/// quote prefix included (RFC 3676 section 4.2).
pub(crate) const WIDTH: usize = 78;

/// The signature separator: a line that ends in a space and is nevertheless
/// not soft-broken (RFC 3676 section 4.3).
const SIGNATURE_SEPARATOR: &str = "-- ";

/// The byte length of the quote prefix of `line`: `>` marks with at most
/// one space after each. A space after the last mark is part of the prefix,
/// where RFC 3676 calls it space stuffing.
fn quote_prefix(line: &str) -> usize {
    let bytes = line.as_bytes();
    let mut at = 0;
    while bytes.get(at) == Some(&b'>') {
        at += 1;
        if bytes.get(at) == Some(&b' ') {
            at += 1;
        }
    }
    at
}

/// The text of a `format=flowed` body: the lines that end in a space joined
/// with the line that follows them at the same quote depth, a stuffing space
/// removed from the lines of the unquoted text. `delete_space` is the
/// `delsp=yes` parameter: the space of a soft break is removed too.
///
/// A line break stays when the next line is empty or at another quote depth,
/// and after the signature separator `-- `. The lines keep the line breaks
/// they came with.
pub(crate) fn decode(text: &str, delete_space: bool) -> String {
    let mut out = String::with_capacity(text.len());
    // The quote depth and line break of the line whose break waits to see
    // whether the next line continues it.
    let mut open: Option<(usize, &str)> = None;
    for raw in text.split_inclusive('\n') {
        let (line, terminator) = split_terminator(raw);
        let (prefix, rest) = line
            .split_at_checked(quote_prefix(line))
            .unwrap_or(("", line));
        let depth = prefix.bytes().filter(|byte| *byte == b'>').count();
        let content = if depth == 0 {
            rest.strip_prefix(' ').unwrap_or(rest)
        } else {
            rest
        };
        let continues = !content.is_empty() && open.is_some_and(|(held, _)| held == depth);
        if let Some((_, held)) = open.take()
            && !continues
        {
            out.push_str(held);
        }
        if !continues {
            out.push_str(prefix);
        }
        let soft = content.ends_with(' ') && content != SIGNATURE_SEPARATOR;
        if soft {
            out.push_str(if delete_space {
                content.strip_suffix(' ').unwrap_or(content)
            } else {
                content
            });
            open = Some((depth, terminator));
        } else {
            out.push_str(content);
            out.push_str(terminator);
        }
    }
    if let Some((_, held)) = open {
        out.push_str(held);
    }
    out
}

/// `line` without its line break, and the line break.
fn split_terminator(raw: &str) -> (&str, &str) {
    let line = raw.strip_suffix('\n').unwrap_or(raw);
    let line = line.strip_suffix('\r').unwrap_or(line);
    let end = line.len();
    (line, raw.get(end..).unwrap_or_default())
}

/// `text` as `format=flowed` (without `delsp`) with CRLF line breaks: lines
/// longer than [`WIDTH`] wrapped after a space, trailing spaces removed from
/// the lines that end a paragraph, and a space put before the lines that
/// would else be taken for something else: those that start with a space or
/// `From `.
///
/// A word longer than the width keeps its own line. A line that starts with
/// `>` is a quote and stays one: its prefix is repeated on every line it is
/// wrapped to. Nothing wraps before a word that starts with `>`.
pub(crate) fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 32 + 2);
    for (index, raw) in text.split('\n').enumerate() {
        if index > 0 {
            out.push_str("\r\n");
        }
        paragraph(raw.strip_suffix('\r').unwrap_or(raw), &mut out);
    }
    out
}

/// Writes one line of the text as one or more flowed lines, the last without
/// its line break.
fn paragraph(line: &str, out: &mut String) {
    let (prefix, content) = line
        .split_at_checked(quote_prefix(line))
        .unwrap_or(("", line));
    if content == SIGNATURE_SEPARATOR {
        out.push_str(line);
        return;
    }
    let content = content.trim_end_matches(' ');
    if content.is_empty() {
        // A prefix that ends in a space would make an empty line soft.
        out.push_str(prefix.trim_end_matches(' '));
        return;
    }
    let width = WIDTH.saturating_sub(prefix.chars().count()).max(1);
    let mut start = 0;
    let mut length = 0;
    let mut limit = width.saturating_sub(usize::from(needs_stuffing(prefix, content)));
    let mut unit = 0;
    while unit < content.len() {
        let end = unit_end(content, unit);
        let chars = content
            .get(unit..end)
            .map_or(0, |word| word.chars().count());
        if length > 0
            && length + chars > limit
            && content
                .get(unit..)
                .is_some_and(|rest| !rest.starts_with('>'))
        {
            segment(prefix, content.get(start..unit).unwrap_or_default(), out);
            out.push_str("\r\n");
            start = unit;
            length = 0;
            limit = width.saturating_sub(usize::from(needs_stuffing(
                prefix,
                content.get(start..).unwrap_or_default(),
            )));
        }
        length += chars;
        unit = end;
    }
    segment(prefix, content.get(start..).unwrap_or_default(), out);
}

/// Writes one line: the prefix, a stuffing space where the text needs one,
/// the text.
fn segment(prefix: &str, text: &str, out: &mut String) {
    out.push_str(prefix);
    if needs_stuffing(prefix, text) {
        out.push(' ');
    }
    out.push_str(text);
}

/// Whether a line of unquoted text must start with an extra space so that a
/// reader takes it for what it is: a leading space would be removed as
/// stuffing, and `From ` is what mbox files escape.
fn needs_stuffing(prefix: &str, text: &str) -> bool {
    prefix.is_empty() && (text.starts_with(' ') || text.starts_with("From "))
}

/// Where the word that starts at `from` ends: after the spaces that follow
/// it. Spaces that start the text belong to the first word.
fn unit_end(text: &str, from: usize) -> usize {
    let bytes = text.as_bytes();
    let mut at = from;
    while bytes.get(at) == Some(&b' ') {
        at += 1;
    }
    while bytes.get(at).is_some_and(|byte| *byte != b' ') {
        at += 1;
    }
    while bytes.get(at) == Some(&b' ') {
        at += 1;
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<&str> {
        text.split("\r\n").collect()
    }

    #[test]
    fn soft_broken_lines_are_joined_and_stuffing_is_removed() {
        let wire = "Hello Bob, this paragraph was wrapped by the sender \r\n\
                    at a width of fifty-odd characters, as flowed \r\n\
                    text does.\r\n\
                    \r\n\
                    Fixed line one\r\n\
                    Fixed line two\r\n\
                    \x20From the stuffed line\r\n\
                    \x20 indented\r\n";
        assert_eq!(
            decode(wire, false),
            "Hello Bob, this paragraph was wrapped by the sender at a width of fifty-odd \
             characters, as flowed text does.\r\n\
             \r\n\
             Fixed line one\r\n\
             Fixed line two\r\n\
             From the stuffed line\r\n \
             indented\r\n"
        );
    }

    #[test]
    fn delsp_removes_the_space_of_a_soft_break() {
        let wire = "A very long compound wor \nd split in the middle.\n";
        assert_eq!(
            decode(wire, true),
            "A very long compound word split in the middle.\n"
        );
        assert_eq!(
            decode(wire, false),
            "A very long compound wor d split in the middle.\n"
        );
    }

    #[test]
    fn quotes_join_at_one_depth_and_keep_their_marks() {
        let wire = "> Ada wrote that the text \n\
                    > flows within a quote.\n\
                    >> Nested once \n\
                    >> more.\n\
                    > > Spaced nesting \n\
                    > > continues.\n\
                    \n\
                    Reply text.\n";
        assert_eq!(
            decode(wire, false),
            "> Ada wrote that the text flows within a quote.\n\
             >> Nested once more.\n\
             > > Spaced nesting continues.\n\
             \n\
             Reply text.\n"
        );
    }

    #[test]
    fn a_soft_line_stays_a_line_before_a_new_depth_an_empty_line_or_the_end() {
        assert_eq!(
            decode("Quote follows \n> quoted\n", false),
            "Quote follows \n> quoted\n"
        );
        assert_eq!(decode("Dangling \n\nNext\n", false), "Dangling \n\nNext\n");
        assert_eq!(decode("Dangling ", false), "Dangling ");
        assert_eq!(decode("", false), "");
    }

    #[test]
    fn the_signature_separator_does_not_join_the_signature_to_it() {
        let wire = "Thanks.\r\n-- \r\nAda Lovelace\r\nAnalytical Engines Ltd.\r\n";
        assert_eq!(decode(wire, false), wire);
    }

    #[test]
    fn a_short_text_encodes_to_itself_with_crlf_line_breaks() {
        assert_eq!(encode("Plain words."), "Plain words.");
        assert_eq!(encode("one\ntwo\r\nthree\n"), "one\r\ntwo\r\nthree\r\n");
        assert_eq!(encode(""), "");
    }

    #[test]
    fn a_long_paragraph_wraps_at_78_characters_with_soft_breaks() {
        let sentence = "The quick brown fox jumps over the lazy dog and keeps running through the \
                        forest until the evening, when it finally rests beside a quiet river.";
        let text = format!("{sentence} {sentence}");
        let wire = encode(&text);
        let wrapped = lines(&wire);
        assert!(wrapped.len() >= 4, "{wire:?}");
        let (last, soft) = wrapped.split_last().unwrap();
        for line in soft {
            assert!(line.ends_with(' '), "{line:?} is not a soft break");
        }
        assert!(!last.ends_with(' '));
        assert!(wrapped.iter().all(|line| line.chars().count() <= WIDTH));
        assert_eq!(decode(&wire, false), text);
    }

    #[test]
    fn stuffing_and_trailing_spaces_round_trip() {
        let text = "  indented code\nFrom the archive\n a leading space\nkept words  \nend   ";
        let wire = encode(text);
        assert_eq!(
            wire,
            "   indented code\r\n From the archive\r\n  a leading space\r\nkept words\r\nend"
        );
        assert_eq!(
            decode(&wire, false),
            "  indented code\r\nFrom the archive\r\n a leading space\r\nkept words\r\nend"
        );
    }

    #[test]
    fn a_continuation_line_that_starts_with_from_is_stuffed() {
        let text = format!(
            "{}From now on the words continue after the prefix.",
            "word ".repeat(15)
        );
        let wire = encode(&text);
        let wrapped = lines(&wire);
        assert_eq!(wrapped.len(), 2, "{wire:?}");
        assert!(wrapped[1].starts_with(" From now"), "{wire:?}");
        assert_eq!(decode(&wire, false), text);
    }

    #[test]
    fn quoted_lines_wrap_under_their_own_prefix_and_blank_quotes_stay_blank() {
        let text = format!(
            "> {}\n>\n>> {}\nReply.",
            "quoted words that wrap ".repeat(5).trim_end(),
            "deeper quoted words ".repeat(5).trim_end()
        );
        let wire = encode(&text);
        for line in lines(&wire) {
            assert!(line.chars().count() <= WIDTH, "{line:?}");
        }
        assert!(lines(&wire).contains(&">"), "{wire:?}");
        assert!(
            lines(&wire)
                .iter()
                .filter(|line| line.starts_with(">> "))
                .count()
                >= 2
        );
        assert_eq!(decode(&wire, false).replace("\r\n", "\n"), text);
    }

    #[test]
    fn nothing_wraps_before_a_word_that_starts_with_a_quote_mark() {
        // The `>` word would start the next line and turn it into a quote.
        let head = format!("{} > ", "x".repeat(76));
        let text = format!("{head}quote words");
        let wire = encode(&text);
        assert_eq!(lines(&wire), [head.as_str(), "quote words"]);
        assert_eq!(decode(&wire, false), text);
    }

    #[test]
    fn a_word_longer_than_the_width_keeps_its_own_line() {
        let url = format!("https://example.com/{}", "a".repeat(100));
        let text = format!("See {url} for details about it.");
        let wire = encode(&text);
        let wrapped = lines(&wire);
        assert_eq!(
            wrapped,
            ["See ", &format!("{url} "), "for details about it."]
        );
        assert_eq!(decode(&wire, false), text);
    }

    #[test]
    fn the_signature_separator_keeps_its_space_and_stays_fixed() {
        let text = "Thanks.\n\n-- \nAda\nAnalytical Engines";
        let wire = encode(text);
        assert_eq!(wire, "Thanks.\r\n\r\n-- \r\nAda\r\nAnalytical Engines");
        assert_eq!(decode(&wire, false).replace("\r\n", "\n"), text);
    }

    #[test]
    fn wide_characters_count_once_and_are_never_split() {
        let text = "分".repeat(120);
        let wire = encode(&text);
        assert_eq!(wire, text, "a word without spaces is never broken");
        let spaced = "字 ".repeat(60);
        let wire = encode(spaced.trim_end());
        assert!(
            lines(&wire)
                .iter()
                .all(|line| line.chars().count() <= WIDTH)
        );
        assert_eq!(decode(&wire, false), spaced.trim_end());
    }
}
