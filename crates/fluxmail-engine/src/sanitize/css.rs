//! Safe extraction, sanitization, and `#fluxmail-root` scoping of `<style>`
//! blocks from HTML emails.
//!
//! Modern emails place most layout rules in `<style>` blocks (e.g. list
//! resets, flex/inline-block cards, button styles, responsive `@media`
//! queries). Stripping `<style>` wholesale degrades those emails into unstyled
//! lists. This module keeps only safe rules:
//! - Only qualified rules and `@media` (max depth 2) survive; `@import`,
//!   `@font-face`, `@keyframes`, etc. are dropped (with remote references
//!   counted).
//! - Every selector is validated and scoped under `#fluxmail-root`, with
//!   leading `html` / `body` / `:root` mapped to the sender's document boxes.
//! - Every declaration must pass the same property whitelist (`STYLE_PROPERTIES`)
//!   and value checks as inline `style` attributes, and remote `url(...)` inside
//!   `<style>` is never loaded (matching the reader's `AlwaysBlocked` policy for
//!   CSS stylesheet resources).
//! - Output never contains `<` or `\`, preventing `</style>` breakout and CSS
//!   escape smuggling.

use std::sync::atomic::Ordering;

use html5ever::{
    Attribute,
    tokenizer::{
        BufferQueue, EndTag, StartTag, Token, TokenSink, TokenSinkResult, Tokenizer,
        states::RawKind,
    },
};

use super::{
    Found, Remote, STYLE_PROPERTIES, Surface, declarations, keep_declaration, remote_references,
};

/// The wrapper element ID inside the sandboxed reader document.
pub(super) const SCOPE_ROOT: &str = "#fluxmail-root";

/// Maximum `@media` nesting depth accepted inside a stylesheet.
const MAX_MEDIA_DEPTH: u8 = 2;

/// Properties that bare `html` / `body` / `:root` rules may not apply to
/// `#fluxmail-root`, so an email cannot break WebView auto-sizing or
/// horizontal overflow scrolling.
const ROOT_FORBIDDEN_PROPS: &[&str] = &[
    "height",
    "max-height",
    "overflow",
    "overflow-x",
    "overflow-y",
];

/// Ammonia parses a fragment, so its tree has neither document attributes
/// nor stylesheets. Collect only those tokens, without building a second DOM.
#[derive(Default)]
pub(super) struct Presentation {
    pub html: Option<Vec<Attribute>>,
    pub body: Option<Vec<Attribute>>,
    pub css: String,
}

struct Collector<'a> {
    presentation: Presentation,
    remote: Remote,
    found: &'a Found,
    template_depth: usize,
    sheet: Option<(String, String)>,
}

pub(super) fn presentation(html: &str, remote: Remote, found: &Found) -> Presentation {
    let mut input = BufferQueue::default();
    input.push_back(html.into());
    let mut tokenizer = Tokenizer::new(
        Collector {
            presentation: Presentation::default(),
            remote,
            found,
            template_depth: 0,
            sheet: None,
        },
        Default::default(),
    );
    // The collector treats scripts as raw text and never suspends parsing.
    let result = tokenizer.feed(&mut input);
    debug_assert!(matches!(
        result,
        html5ever::tokenizer::TokenizerResult::Done
    ));
    tokenizer.end();
    tokenizer.sink.presentation
}

impl TokenSink for Collector<'_> {
    type Handle = ();

    fn process_token(&mut self, token: Token, _: u64) -> TokenSinkResult<()> {
        use TokenSinkResult::{Continue, RawData};
        match token {
            Token::TagToken(tag) => match (tag.kind, tag.name.as_ref()) {
                (StartTag, "script") => return RawData(RawKind::ScriptData),
                (StartTag, "title" | "textarea") => return RawData(RawKind::Rcdata),
                (StartTag, "noscript" | "iframe" | "xmp" | "noembed" | "noframes") => {
                    return RawData(RawKind::Rawtext);
                }
                (StartTag, "template") => self.template_depth += 1,
                (EndTag, "template") => self.template_depth = self.template_depth.saturating_sub(1),
                (StartTag, "style") => {
                    if self.template_depth == 0 {
                        let media = tag
                            .attrs
                            .iter()
                            .find(|a| a.name.local.as_ref() == "media")
                            .map_or("", |a| a.value.trim());
                        if media.is_empty()
                            || (is_safe_media_query(media) && !media.eq_ignore_ascii_case("print"))
                        {
                            self.sheet = Some((media.to_owned(), String::new()));
                        }
                    }
                    return RawData(RawKind::Rawtext);
                }
                (EndTag, "style") => {
                    if let Some((media, raw)) = self.sheet.take() {
                        let css = strip_comments(&raw);
                        let out = &mut self.presentation.css;
                        if media.is_empty()
                            || media.eq_ignore_ascii_case("all")
                            || media.eq_ignore_ascii_case("screen")
                        {
                            sanitize_rules(&css, self.remote, self.found, 0, out);
                        } else {
                            let mut inner = String::new();
                            sanitize_rules(&css, self.remote, self.found, 1, &mut inner);
                            if !inner.is_empty() {
                                out.push_str(&format!("@media {media}{{{inner}}}"));
                            }
                        }
                    }
                }
                (StartTag, "html")
                    if self.template_depth == 0 && self.presentation.html.is_none() =>
                {
                    self.presentation.html = Some(tag.attrs);
                }
                (StartTag, "body")
                    if self.template_depth == 0 && self.presentation.body.is_none() =>
                {
                    self.presentation.body = Some(tag.attrs);
                }
                _ => {}
            },
            Token::CharacterTokens(text) => {
                if let Some((_, css)) = &mut self.sheet {
                    css.push_str(&text);
                }
            }
            _ => {}
        }
        Continue
    }
}

/// Removes `/* ... */` comments and legacy HTML `<!--` / `-->` wrappers
/// (CSS CDO/CDC tokens) outside quoted strings, replacing each with a space
/// so adjacent tokens never merge. A line break ends a string and spoils its
/// declaration: a backslash takes its place, which [`keep_declaration`]
/// rejects, so what follows is read as an engine reads it.
fn strip_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut chars = css.char_indices().peekable();
    let mut quote: Option<char> = None;
    let mut opened = 0;

    while let Some((idx, ch)) = chars.next() {
        match (quote, ch) {
            (Some(_), '\n' | '\r' | '\u{c}') => {
                quote = None;
                out.truncate(opened);
                out.push('\\');
                out.push(ch);
            }
            (_, '\\') => {
                out.push(ch);
                if let Some((_, next_ch)) = chars.next() {
                    out.push(next_ch);
                }
            }
            (Some(q), _) if ch == q => {
                quote = None;
                out.push(ch);
            }
            (Some(_), _) => out.push(ch),
            (None, '"' | '\'') => {
                quote = Some(ch);
                opened = out.len();
                out.push(ch);
            }
            (None, '/') if chars.peek().is_some_and(|&(_, next)| next == '*') => {
                chars.next();
                while let Some((_, c)) = chars.next() {
                    if c == '*' && chars.peek().is_some_and(|&(_, next)| next == '/') {
                        chars.next();
                        break;
                    }
                }
                out.push(' ');
            }
            (None, '<') if css.get(idx..).is_some_and(|s| s.starts_with("<!--")) => {
                for _ in 0..3 {
                    chars.next();
                }
                out.push(' ');
            }
            (None, '-') if css.get(idx..).is_some_and(|s| s.starts_with("-->")) => {
                for _ in 0..2 {
                    chars.next();
                }
                out.push(' ');
            }
            (None, _) => out.push(ch),
        }
    }
    out
}

/// Parses and sanitizes a sequence of CSS rules (either top-level or inside a
/// `@media` block).
fn sanitize_rules(css: &str, remote: Remote, found: &Found, depth: u8, out: &mut String) {
    let mut pos = 0usize;
    while pos < css.len() {
        let rest = css.get(pos..).unwrap_or_default();
        let trimmed = rest.trim_start_matches(|ch: char| ch.is_ascii_whitespace() || ch == ';');
        pos += rest.len() - trimmed.len();
        if pos >= css.len() {
            break;
        }

        if trimmed.starts_with('@') {
            let Some((prelude, kind, next_pos)) = scan_prelude(css, pos) else {
                break;
            };
            pos = next_pos;
            match kind {
                PreludeEnd::Semicolon => {
                    let count = remote_references(&prelude.to_ascii_lowercase());
                    found.unloadable.fetch_add(count, Ordering::Relaxed);
                }
                PreludeEnd::OpenBrace => {
                    let Some((block, after_block)) = scan_block(css, pos) else {
                        break;
                    };
                    pos = after_block;
                    if let Some(media_query) = parse_media_prelude(prelude)
                        && depth < MAX_MEDIA_DEPTH
                        && is_safe_media_query(media_query)
                    {
                        let mut inner = String::new();
                        sanitize_rules(block, remote, found, depth + 1, &mut inner);
                        if !inner.is_empty() {
                            out.push_str("@media ");
                            out.push_str(media_query);
                            out.push('{');
                            out.push_str(&inner);
                            out.push('}');
                        }
                    } else {
                        let count = remote_references(&block.to_ascii_lowercase());
                        found.unloadable.fetch_add(count, Ordering::Relaxed);
                    }
                }
            }
        } else {
            let Some((prelude, kind, next_pos)) = scan_prelude(css, pos) else {
                break;
            };
            pos = next_pos;
            match kind {
                PreludeEnd::Semicolon => {
                    // Stray declaration or malformed rule outside a block; ignore.
                }
                PreludeEnd::OpenBrace => {
                    let Some((block, after_block)) = scan_block(css, pos) else {
                        break;
                    };
                    pos = after_block;
                    sanitize_qualified_rule(prelude, block, remote, found, out);
                }
            }
        }
    }
}

enum PreludeEnd {
    Semicolon,
    OpenBrace,
}

/// Scans from `start` until the first top-level `;` or `{` (respecting strings
/// and parentheses/brackets). Returns `(slice_before_delim, kind, pos_after_delim)`.
fn scan_prelude(css: &str, start: usize) -> Option<(&str, PreludeEnd, usize)> {
    let slice = css.get(start..)?;
    let mut quote: Option<char> = None;
    let mut paren = 0u32;
    let mut bracket = 0u32;
    let mut chars = slice.char_indices();

    while let Some((idx, ch)) = chars.next() {
        match (quote, ch) {
            (Some(_), '\\') => {
                chars.next();
            }
            (Some(q), _) if ch == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(ch),
            (None, '(') => paren = paren.saturating_add(1),
            (None, ')') => paren = paren.saturating_sub(1),
            (None, '[') => bracket = bracket.saturating_add(1),
            (None, ']') => bracket = bracket.saturating_sub(1),
            (None, ';') if paren == 0 && bracket == 0 => {
                let text = slice.get(..idx)?;
                return Some((text, PreludeEnd::Semicolon, start + idx + 1));
            }
            (None, '{') if paren == 0 && bracket == 0 => {
                let text = slice.get(..idx)?;
                return Some((text, PreludeEnd::OpenBrace, start + idx + 1));
            }
            (None, '}') if paren == 0 && bracket == 0 => {
                // Unexpected closing brace; skip past it.
                return Some(("", PreludeEnd::Semicolon, start + idx + 1));
            }
            _ => {}
        }
    }
    None
}

/// Scans the contents of a `{ ... }` block starting immediately after `{`.
/// Returns `(inner_text, pos_after_closing_brace)`. The end of the sheet closes
/// what is open (CSS Syntax Level 3, "consume a simple block"); a sheet that
/// ends inside a string gives `None`.
fn scan_block(css: &str, start: usize) -> Option<(&str, usize)> {
    let slice = css.get(start..)?;
    let mut quote: Option<char> = None;
    let mut depth = 1u32;
    let mut chars = slice.char_indices();

    while let Some((idx, ch)) = chars.next() {
        match (quote, ch) {
            (Some(_), '\\') => {
                chars.next();
            }
            (Some(q), _) if ch == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(ch),
            (None, '{') => depth = depth.saturating_add(1),
            (None, '}') => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let inner = slice.get(..idx)?;
                    return Some((inner, start + idx + 1));
                }
            }
            _ => {}
        }
    }
    quote.is_none().then_some((slice, css.len()))
}

fn parse_media_prelude(prelude: &str) -> Option<&str> {
    let trimmed = prelude.trim();
    let head = trimmed.get(..6)?;
    if !head.eq_ignore_ascii_case("@media") {
        return None;
    }
    let after = trimmed.get(6..)?;
    if !after
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_whitespace() || ch == '(')
    {
        return None;
    }
    let query = after.trim();
    (!query.is_empty()).then_some(query)
}

fn is_safe_media_query(query: &str) -> bool {
    if query.is_empty()
        || query.contains(['\\', '"', '\''])
        || query.contains("/*")
        || query.contains('<')
        || query.contains(';')
        || query.contains('{')
        || query.contains('}')
    {
        return false;
    }
    let lower = query.to_ascii_lowercase();
    if lower.contains("url(") || lower.contains("expression(") || lower.contains("javascript:") {
        return false;
    }
    let mut depth = 0i32;
    for ch in query.chars() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

fn sanitize_qualified_rule(
    prelude: &str,
    block: &str,
    remote: Remote,
    found: &Found,
    out: &mut String,
) {
    let mut root_selectors = Vec::new();
    let mut descendant_selectors = Vec::new();
    for raw_sel in split_selectors(prelude) {
        if let Some((scoped, targets_root)) = scope_selector(raw_sel) {
            if targets_root {
                if !root_selectors.contains(&scoped) {
                    root_selectors.push(scoped);
                }
            } else {
                descendant_selectors.push(scoped);
            }
        }
    }

    let mut all_decls = Vec::new();
    let mut root_decls = Vec::new();

    for decl in declarations(block) {
        let Some((raw_prop, raw_val)) = decl.split_once(':') else {
            continue;
        };
        let prop = raw_prop.trim().to_ascii_lowercase();
        let val = raw_val.trim();
        if prop.is_empty() || val.is_empty() || val.contains('<') {
            continue;
        }
        let allowed_prop = STYLE_PROPERTIES.contains(&prop.as_str());
        if !keep_declaration(&decl, Surface::Stylesheet, remote, found) {
            continue;
        }
        if !allowed_prop {
            continue;
        }
        let normalized = format!("{prop}:{val}");
        if !ROOT_FORBIDDEN_PROPS.contains(&prop.as_str()) {
            root_decls.push(normalized.clone());
        }
        all_decls.push(normalized);
    }

    if !root_selectors.is_empty() && !root_decls.is_empty() {
        out.push_str(&root_selectors.join(","));
        out.push('{');
        out.push_str(&root_decls.join(";"));
        out.push('}');
    }
    if !descendant_selectors.is_empty() && !all_decls.is_empty() {
        out.push_str(&descendant_selectors.join(","));
        out.push('{');
        out.push_str(&all_decls.join(";"));
        out.push('}');
    }
}

/// Splits a selector list on top-level `,` (respecting `(...)`, `[...]`, and
/// quoted strings).
fn split_selectors(prelude: &str) -> Vec<&str> {
    let mut result = Vec::new();
    let mut start = 0usize;
    let mut quote: Option<char> = None;
    let mut paren = 0u32;
    let mut bracket = 0u32;
    let mut chars = prelude.char_indices();

    while let Some((idx, ch)) = chars.next() {
        match (quote, ch) {
            (Some(_), '\\') => {
                chars.next();
            }
            (Some(q), _) if ch == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(ch),
            (None, '(') => paren = paren.saturating_add(1),
            (None, ')') => paren = paren.saturating_sub(1),
            (None, '[') => bracket = bracket.saturating_add(1),
            (None, ']') => bracket = bracket.saturating_sub(1),
            (None, ',') if paren == 0 && bracket == 0 => {
                if let Some(part) = prelude.get(start..idx) {
                    result.push(part);
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    if let Some(tail) = prelude.get(start..) {
        result.push(tail);
    }
    result
}

/// Validates a single CSS selector and scopes it under `#fluxmail-root`.
/// Returns `(scoped_selector, targets_root_directly)`.
fn scope_selector(raw: &str) -> Option<(String, bool)> {
    let sel = raw.trim();
    if sel.is_empty()
        || sel.contains('\\')
        || sel.contains('<')
        || sel.contains('@')
        || sel.contains('{')
        || sel.contains('}')
        || sel.contains(';')
        || sel.contains("/*")
    {
        return None;
    }
    let lower = sel.to_ascii_lowercase();
    if lower.contains("url(")
        || lower.contains("expression(")
        || lower.contains("javascript:")
        || lower.contains("#fluxmail-")
    {
        return None;
    }

    // Verify balanced (), [], and quotes.
    let mut quote: Option<char> = None;
    let mut paren = 0i32;
    let mut bracket = 0i32;
    for ch in sel.chars() {
        match (quote, ch) {
            (Some(q), _) if ch == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(ch),
            (None, '(') => paren += 1,
            (None, ')') => {
                paren -= 1;
                if paren < 0 {
                    return None;
                }
            }
            (None, '[') => bracket += 1,
            (None, ']') => {
                bracket -= 1;
                if bracket < 0 {
                    return None;
                }
            }
            _ => {}
        }
    }
    if quote.is_some() || paren != 0 || bracket != 0 {
        return None;
    }

    // Keep the two boxes distinct. Body classes, direct children and inherited
    // styles must resolve on the sender's boxes, never on the scroll container.
    let mut scoped = format!("{SCOPE_ROOT} ");
    let mut rest = sel;
    let mut targets_root = false;
    while let Some((name, tail)) = document_element(rest) {
        scoped.push_str(name);
        rest = tail;
        targets_root = true;
        let next = tail.trim_start();
        let next = next.strip_prefix('>').map_or(next, str::trim_start);
        if next == tail || document_element(next).is_none() {
            break;
        }
        scoped.push_str(tail.get(..tail.len() - next.len())?);
        rest = next;
    }
    scoped.push_str(rest);
    Some((scoped, targets_root && rest.is_empty()))
}

fn document_element(sel: &str) -> Option<(&'static str, &str)> {
    for (token, name) in [
        (":root", "fluxmail-html"),
        ("html", "fluxmail-html"),
        ("body", "fluxmail-body"),
    ] {
        if let Some(head) = sel.get(..token.len())
            && head.eq_ignore_ascii_case(token)
            && let Some(tail) = sel.get(token.len()..)
            && tail.chars().next().is_none_or(|ch| {
                ch.is_ascii_whitespace() || matches!(ch, '>' | '+' | '~' | '.' | '#' | '[' | ':')
            })
        {
            return Some((name, tail));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sheet(css: &str) -> String {
        let html = format!("<style>{css}</style>");
        presentation(&html, Remote::Block, &Found::default()).css
    }

    #[test]
    fn the_end_of_a_sheet_closes_the_blocks_it_leaves_open() {
        let whole = "@media (max-width:600px){.col{width:100%!important}}";
        let kept = "@media (max-width:600px){#fluxmail-root .col{width:100%!important}}";
        for cut in 0..=2 {
            let css = whole.get(..whole.len() - cut).unwrap();
            assert_eq!(sheet(css), kept, "{css}");
        }
        assert_eq!(
            sheet(".a{color:red}.b{color:blue"),
            "#fluxmail-root .a{color:red}#fluxmail-root .b{color:blue}"
        );
        // Inside a string it is not certain what the rest means.
        assert_eq!(
            sheet(".a{color:red}.b{color:blue;font-family:\"x"),
            "#fluxmail-root .a{color:red}"
        );
    }
}
