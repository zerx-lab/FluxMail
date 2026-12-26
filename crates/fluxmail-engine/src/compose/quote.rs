//! The words around a message that quotes another: the subject of an
//! answer or a forward, the line that introduces the quote, the quoted text
//! and HTML, and where the signature goes.
//!
//! The engine writes no wording of its own: the client passes its lines
//! ([`QuoteStyle`]) in the person's language, and this module fills in the
//! message's data. Everything here is a pure function of its input.

use fluxmail_proto::{Correspondent, QuoteStyle, SignaturePosition};
use mail_parser::html_to_text;

use crate::calendar::local_minutes;
use crate::threading::starts_with_marker;

/// What a quote says about the message it quotes.
pub(crate) struct Original<'a> {
    pub from: Option<&'a Correspondent>,
    pub to: &'a [Correspondent],
    pub cc: &'a [Correspondent],
    pub subject: &'a str,
    /// Seconds since the Unix epoch, UTC.
    pub date: i64,
}

/// A person as a line shows them: `Name <address>`, or the address alone.
fn display(person: &Correspondent) -> String {
    match person.name.as_deref().map(str::trim) {
        Some(name) if !name.is_empty() => format!("{name} <{}>", person.address),
        _ => person.address.clone(),
    }
}

/// The name of a person, else the address.
fn short(person: &Correspondent) -> &str {
    match person.name.as_deref().map(str::trim) {
        Some(name) if !name.is_empty() => name,
        _ => &person.address,
    }
}

/// `text` as one line: line breaks and control characters become spaces.
fn one_line(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .trim()
        .to_owned()
}

fn people(list: &[Correspondent]) -> String {
    list.iter().map(display).collect::<Vec<_>>().join(", ")
}

fn date_of(original: &Original<'_>, offset: i32) -> String {
    local_minutes(original.date, offset).unwrap_or_default()
}

/// `template` with the message's data in place of its placeholders (see
/// [`QuoteStyle`]); text that is no placeholder stays as written.
pub(crate) fn expand(template: &str, original: &Original<'_>, offset: i32) -> String {
    let mut out = String::with_capacity(template.len().saturating_add(48));
    let mut chars = template.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                out.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                out.push('}');
            }
            '{' => {
                let mut name = String::new();
                let mut closed = false;
                for next in chars.by_ref() {
                    if next == '}' {
                        closed = true;
                        break;
                    }
                    name.push(next);
                }
                match (name.as_str(), original.from) {
                    ("name", Some(from)) => out.push_str(&one_line(short(from))),
                    ("address", Some(from)) => out.push_str(&from.address),
                    ("from", Some(from)) => out.push_str(&one_line(&display(from))),
                    ("name" | "address" | "from", None) => {}
                    ("date", _) => out.push_str(&date_of(original, offset)),
                    ("subject", _) => out.push_str(&one_line(original.subject)),
                    _ => {
                        out.push('{');
                        out.push_str(&name);
                        if closed {
                            out.push('}');
                        }
                    }
                }
            }
            _ => out.push(ch),
        }
    }
    out
}

/// The subject of an answer: the subject, behind `Re: ` unless it has an
/// answer's marker already.
pub(crate) fn reply_subject(subject: &str) -> String {
    let subject = subject.trim();
    if starts_with_marker(subject, false) {
        subject.to_owned()
    } else {
        format!("Re: {subject}")
    }
}

/// The subject of a forward: the subject, behind `Fwd: ` unless it has a
/// forward's marker already.
pub(crate) fn forward_subject(subject: &str) -> String {
    let subject = subject.trim();
    if starts_with_marker(subject, true) {
        subject.to_owned()
    } else {
        format!("Fwd: {subject}")
    }
}

/// `text` as a quote, each line behind `> `. A line that is quoted already
/// gets one more `>` (`>> `), an empty line a bare `>`. The lines are the
/// ones the writer meant: a `format=flowed` message is joined again when it
/// is read, and wrapped again when the answer is written.
pub(crate) fn quote_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len().saturating_add(text.len() / 8));
    let body = text.trim_end();
    let mut started = false;
    for line in body.lines() {
        if !started && line.trim().is_empty() {
            continue;
        }
        if started {
            out.push('\n');
        }
        started = true;
        if line.trim().is_empty() {
            out.push('>');
        } else if line.starts_with('>') {
            out.push('>');
            out.push_str(line.trim_end());
        } else {
            out.push_str("> ");
            out.push_str(line.trim_end());
        }
    }
    out
}

/// The header lines an inline forward shows, one per line.
fn forward_lines(style: &QuoteStyle, original: &Original<'_>) -> Vec<(String, String)> {
    let labels = &style.labels;
    let mut lines = Vec::with_capacity(5);
    if let Some(from) = original.from {
        lines.push((labels.from.clone(), one_line(&display(from))));
    }
    lines.push((
        labels.date.clone(),
        date_of(original, style.utc_offset_minutes),
    ));
    lines.push((labels.subject.clone(), one_line(original.subject)));
    if !original.to.is_empty() {
        lines.push((labels.to.clone(), one_line(&people(original.to))));
    }
    if !original.cc.is_empty() {
        lines.push((labels.cc.clone(), one_line(&people(original.cc))));
    }
    lines
}

/// The text of an inline forward: the banner, the original's header lines,
/// a blank line and the original's text as it is.
pub(crate) fn forward_text(style: &QuoteStyle, original: &Original<'_>, text: &str) -> String {
    let mut out = expand(&style.forward_banner, original, style.utc_offset_minutes);
    out.push('\n');
    for (label, value) in forward_lines(style, original) {
        out.push_str(&format!("{label}: {value}\n"));
    }
    out.push('\n');
    out.push_str(text.trim_matches(['\r', '\n']));
    out
}

/// `text` with the characters HTML reserves written as entities.
pub(crate) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// The HTML of an answer's quote: the introducing line, then the original
/// (`html` must be safe already) in a `blockquote`.
pub(crate) fn quote_html(attribution: &str, html: &str) -> String {
    format!(
        "<div>{}</div><blockquote type=\"cite\" style=\"margin:0 0 0 0.8ex;border-left:2px solid #ccc;padding-left:1ex\">{html}</blockquote>",
        escape(attribution)
    )
}

/// The HTML of an inline forward: the banner, the original's header lines
/// and the original (`html` must be safe already).
pub(crate) fn forward_html(style: &QuoteStyle, original: &Original<'_>, html: &str) -> String {
    let mut out = format!(
        "<div>{}</div>",
        escape(&expand(
            &style.forward_banner,
            original,
            style.utc_offset_minutes
        ))
    );
    out.push_str("<div>");
    for (label, value) in forward_lines(style, original) {
        out.push_str(&format!("{}: {}<br>", escape(&label), escape(&value)));
    }
    out.push_str("</div><br>");
    out.push_str(html);
    out
}

/// The plain-text body of a draft that quotes a message: an empty line to
/// write in, the quote, and the signature where the identity puts it (above
/// the quote or below it).
pub(crate) fn arrange_text(
    quoted: &str,
    signature: Option<&str>,
    position: SignaturePosition,
) -> String {
    match (signature, position) {
        (Some(signature), SignaturePosition::Above) => format!("\n\n{signature}\n\n{quoted}"),
        (Some(signature), SignaturePosition::Below) => format!("\n\n{quoted}\n\n{signature}"),
        (None, _) => format!("\n\n{quoted}"),
    }
}

/// [`arrange_text`] for the HTML body.
pub(crate) fn arrange_html(
    quoted: &str,
    signature: Option<&str>,
    position: SignaturePosition,
) -> String {
    match (signature, position) {
        (Some(signature), SignaturePosition::Above) => {
            format!("<p><br></p>{signature}{quoted}")
        }
        (Some(signature), SignaturePosition::Below) => {
            format!("<p><br></p>{quoted}{signature}")
        }
        (None, _) => format!("<p><br></p>{quoted}"),
    }
}

/// What [`arrange_html`] opens the place to write in with.
const EMPTY_LINE: &str = "<p><br></p>";

/// What opens the quoted message in [`quote_html`].
const CITE: &str = "<blockquote type=\"cite\"";

/// Whether `html` starts with a signature, whosever it is.
fn signed(html: &str) -> bool {
    html.starts_with("<div>-- <br>") || html.starts_with("<p>-- <br>")
}

/// Undoes [`arrange_html`] in the body of a message written here: what the
/// person wrote, and the quote with the empty line above it, `None` when the
/// message quotes nothing. The signature of a message without a quote, which
/// ends it, is left out: it is added again when the message is queued.
pub(crate) fn split_html<'a>(html: &'a str, signature: Option<&str>) -> (&'a str, Option<&'a str>) {
    // The editor writes no `div`: one that follows an empty line opens the
    // quote, perhaps below a signature the identity no longer has.
    let quote = html.match_indices(EMPTY_LINE).find_map(|(at, line)| {
        let (written, quote) = html.split_at_checked(at)?;
        let rest = quote.strip_prefix(line)?;
        let below = signature
            .and_then(|signature| rest.strip_prefix(signature))
            .unwrap_or(rest);
        let quotes = if signed(below) {
            below.contains(CITE)
        } else {
            below.starts_with("<div>")
        };
        quotes.then_some((written, quote))
    });
    if let Some((written, quote)) = quote {
        return (written, Some(quote));
    }
    let written = html.trim_end();
    let written = signature
        .and_then(|signature| written.strip_suffix(signature.trim_end()))
        .unwrap_or(written);
    (written, None)
}

/// The plain text of the `quote` that [`split_html`] found with
/// `html_signature`, as [`arrange_text`] made it: `text`, the message's whole
/// text, from the line that introduces the quote, or from the `signature`
/// above that line.
pub(crate) fn split_text(
    text: &str,
    quote: &str,
    signature: Option<&str>,
    html_signature: Option<&str>,
) -> String {
    let below = quote.strip_prefix(EMPTY_LINE).unwrap_or(quote);
    let below = html_signature
        .and_then(|signature| below.strip_prefix(signature))
        .unwrap_or(below);
    let lead = if signed(below) {
        below
            .split(CITE)
            .next()
            .and_then(|above| above.rsplit("<div>").next())
    } else {
        below.strip_prefix("<div>")
    };
    let lead = lead
        .and_then(|block| block.split("</div>").next())
        .map(html_to_text)
        .unwrap_or_default();
    let lead = lead.trim();
    let mut start = 0;
    let found = text.split_inclusive('\n').find_map(|line| {
        let at = start;
        start += line.len();
        (!lead.is_empty() && line.trim() == lead).then_some(at)
    });
    let Some((above, quoted)) = found.and_then(|at| text.split_at_checked(at)) else {
        return format!("\n\n{}", html_to_text(quote).trim());
    };
    let quoted = quoted.trim_end();
    match signature {
        Some(signature) if above.trim_end().ends_with(signature.trim_end()) => {
            arrange_text(quoted, Some(signature), SignaturePosition::Above)
        }
        _ => arrange_text(quoted, None, SignaturePosition::Above),
    }
}

/// The quote that [`split_html`] and [`split_text`] found, as text and HTML,
/// without the signature that [`arrange_html`] and [`arrange_text`] put above
/// or below it. `None` when the HTML holds no `html_signature`.
pub(crate) fn unsigned(
    text: &str,
    html: &str,
    signature: Option<&str>,
    html_signature: Option<&str>,
) -> Option<(String, String)> {
    let block = html_signature?.trim_end();
    let below = html.strip_prefix(EMPTY_LINE).unwrap_or(html);
    let bare = below
        .strip_prefix(block)
        .or_else(|| below.trim_end().strip_suffix(block))?;
    let html = arrange_html(bare, None, SignaturePosition::Above);
    let text = signature
        .and_then(|signature| {
            let signature = signature.trim_end();
            let text = text.trim();
            text.strip_prefix(signature)
                .or_else(|| text.strip_suffix(signature))
        })
        .map_or_else(|| html_to_text(&html), str::to_owned);
    Some((
        arrange_text(text.trim(), None, SignaturePosition::Above),
        html,
    ))
}

/// The name of the file a message attached to a forward gets: its subject,
/// without what a file name cannot hold, and `.eml`.
pub(crate) fn attachment_name(subject: &str) -> String {
    let cleaned: String = subject
        .chars()
        .map(|ch| {
            if ch.is_control() || "/\\:*?\"<>|".contains(ch) {
                ' '
            } else {
                ch
            }
        })
        .collect();
    let stem: String = cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(80)
        .collect();
    let stem = stem.trim_matches('.').trim();
    if stem.is_empty() {
        "message.eml".to_owned()
    } else {
        format!("{stem}.eml")
    }
}

#[cfg(test)]
mod tests;
