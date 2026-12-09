//! Safe extraction, sanitization, and `#fluxmail-root` scoping of `<style>`
//! blocks from HTML emails.
//!
//! Modern emails place most layout rules in `<style>` blocks (e.g. list
//! resets, flex/inline-block cards, button styles, responsive `@media`
//! queries). Stripping `<style>` wholesale degrades those emails into unstyled
//! lists. This module keeps only safe rules:
//! - Only qualified rules and `@media` (max depth 2) survive; `@import`,
//!   `@font-face`, `@keyframes`, etc. are dropped (with remote references
//!   counted when blocking).
//! - Every selector is validated and scoped under `#fluxmail-root`, with
//!   leading `html` / `body` / `:root` rewritten to `#fluxmail-root`.
//! - Every declaration must pass the same property whitelist (`STYLE_PROPERTIES`)
//!   and value checks as inline `style` attributes, and remote `url(...)` inside
//!   `<style>` is never loaded (matching the reader's `AlwaysBlocked` policy for
//!   CSS stylesheet resources).
//! - Output never contains `<` or `\`, preventing `</style>` breakout and CSS
//!   escape smuggling.

use std::sync::atomic::{AtomicU32, Ordering};

use super::{Remote, STYLE_PROPERTIES, declarations, keep_declaration, remote_references};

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

/// Extracts all active `<style>` blocks from raw `html` (skipping HTML
/// comments and inert containers like `<script>` / `<template>` / `<noscript>`
/// / `<textarea>`), sanitizes and scopes their CSS rules, and returns the
/// combined stylesheet text (empty if no safe rules remain).
pub(super) fn extract_and_sanitize_styles(
    html: &str,
    remote: Remote,
    blocked: &AtomicU32,
) -> String {
    let mut out = String::new();
    let mut rest = html;

    while let Some(lt) = rest.find('<') {
        let after_lt = rest.get(lt + 1..).unwrap_or_default();
        if after_lt.starts_with("!--") {
            if let Some(end) = after_lt.find("-->") {
                rest = after_lt.get(end + 3..).unwrap_or_default();
                continue;
            }
            break;
        }
        let Some(gt) = after_lt.find('>') else {
            break;
        };
        let tag_inner = after_lt.get(..gt).unwrap_or_default().trim();
        let after_tag = after_lt.get(gt + 1..).unwrap_or_default();

        if tag_inner.starts_with('/') || tag_inner.starts_with('!') || tag_inner.starts_with('?') {
            rest = after_tag;
            continue;
        }

        let tag_name = tag_inner
            .split(|ch: char| ch.is_ascii_whitespace() || ch == '/')
            .next()
            .unwrap_or_default();

        if tag_name.eq_ignore_ascii_case("script")
            || tag_name.eq_ignore_ascii_case("textarea")
            || tag_name.eq_ignore_ascii_case("noscript")
            || tag_name.eq_ignore_ascii_case("template")
        {
            let close_needle = format!("</{}", tag_name.to_ascii_lowercase());
            if let Some(close_pos) = find_ascii_case_insensitive(after_tag, &close_needle) {
                let after_close = after_tag.get(close_pos..).unwrap_or_default();
                if let Some(close_gt) = after_close.find('>') {
                    rest = after_close.get(close_gt + 1..).unwrap_or_default();
                    continue;
                }
            }
            break;
        }

        if tag_name.eq_ignore_ascii_case("style") {
            if tag_inner.ends_with('/') {
                rest = after_tag;
                continue;
            }
            let Some(close_pos) = find_ascii_case_insensitive(after_tag, "</style") else {
                break;
            };
            let css_raw = after_tag.get(..close_pos).unwrap_or_default();
            if style_tag_applies_to_screen(tag_inner) {
                let cleaned = strip_comments(css_raw);
                sanitize_rules(&cleaned, remote, blocked, 0, &mut out);
            }
            let after_close = after_tag.get(close_pos..).unwrap_or_default();
            if let Some(close_gt) = after_close.find('>') {
                rest = after_close.get(close_gt + 1..).unwrap_or_default();
                continue;
            }
            break;
        }

        rest = after_tag;
    }

    out
}

/// Returns `true` unless the `<style>` tag declares a non-screen `media`
/// attribute (such as `media="print"`).
fn style_tag_applies_to_screen(tag_inner: &str) -> bool {
    let lower = tag_inner.to_ascii_lowercase();
    let Some(pos) = find_attr_value_start(&lower, "media") else {
        return true;
    };
    let after = lower.get(pos..).unwrap_or_default().trim_start();
    let val = match after.chars().next() {
        Some(q @ ('"' | '\'')) => after
            .get(1..)
            .unwrap_or_default()
            .split(q)
            .next()
            .unwrap_or_default(),
        _ => after
            .split(|ch: char| ch.is_ascii_whitespace() || ch == '/')
            .next()
            .unwrap_or_default(),
    };
    let val = val.trim();
    val.is_empty() || val.contains("screen") || val.contains("all")
}

fn find_attr_value_start(lower_tag: &str, attr_name: &str) -> Option<usize> {
    let mut offset = 0usize;
    while let Some(rel) = lower_tag.get(offset..)?.find(attr_name) {
        let abs = offset + rel;
        let before_ok = abs == 0
            || lower_tag
                .get(..abs)
                .and_then(|s| s.chars().next_back())
                .is_some_and(|ch| ch.is_ascii_whitespace());
        let after = lower_tag.get(abs + attr_name.len()..)?;
        if before_ok {
            let trimmed = after.trim_start();
            if let Some(eq_rest) = trimmed.strip_prefix('=') {
                let consumed = after.len() - eq_rest.len();
                return Some(abs + attr_name.len() + consumed);
            }
        }
        offset = abs + attr_name.len();
    }
    None
}

fn find_ascii_case_insensitive(haystack: &str, needle_lower: &str) -> Option<usize> {
    let needle_len = needle_lower.len();
    if needle_len == 0 || haystack.len() < needle_len {
        return None;
    }
    let bytes = haystack.as_bytes();
    let needle = needle_lower.as_bytes();
    let last = bytes.len() - needle_len;
    for i in 0..=last {
        if let Some(window) = bytes.get(i..i + needle_len)
            && window.eq_ignore_ascii_case(needle)
        {
            return Some(i);
        }
    }
    None
}

/// Removes `/* ... */` comments and legacy HTML `<!--` / `-->` wrappers
/// (CSS CDO/CDC tokens) outside quoted strings, replacing each with a space
/// so adjacent tokens never merge.
fn strip_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut chars = css.char_indices().peekable();
    let mut quote: Option<char> = None;

    while let Some((idx, ch)) = chars.next() {
        match (quote, ch) {
            (Some(_), '\\') => {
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
fn sanitize_rules(css: &str, remote: Remote, blocked: &AtomicU32, depth: u8, out: &mut String) {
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
                    if remote == Remote::Block {
                        let count = remote_references(&prelude.to_ascii_lowercase());
                        if count > 0 {
                            blocked.fetch_add(count, Ordering::Relaxed);
                        }
                    }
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
                        sanitize_rules(block, remote, blocked, depth + 1, &mut inner);
                        if !inner.is_empty() {
                            out.push_str("@media ");
                            out.push_str(media_query);
                            out.push('{');
                            out.push_str(&inner);
                            out.push('}');
                        }
                    } else if remote == Remote::Block {
                        let count = remote_references(&block.to_ascii_lowercase());
                        if count > 0 {
                            blocked.fetch_add(count, Ordering::Relaxed);
                        }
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
                    sanitize_qualified_rule(prelude, block, remote, blocked, out);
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
/// Returns `(inner_text, pos_after_closing_brace)`.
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
    None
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
        || query.contains('\\')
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
    blocked: &AtomicU32,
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

    // Remote URLs inside `<style>` are never loaded (matching the reader's
    // `AlwaysBlocked` policy for stylesheet resources), while still counting
    // them when `remote == Remote::Block`.
    let css_remote = match remote {
        Remote::Block => Remote::Block,
        Remote::Allow | Remote::Strip => Remote::Strip,
    };

    let mut all_decls = Vec::new();
    let mut root_decls = Vec::new();

    for raw_decl in declarations(block) {
        let decl = raw_decl.trim();
        if decl.is_empty() {
            continue;
        }
        let Some((raw_prop, raw_val)) = decl.split_once(':') else {
            continue;
        };
        let prop = raw_prop.trim().to_ascii_lowercase();
        let val = raw_val.trim();
        if prop.is_empty() || val.is_empty() || val.contains('<') {
            continue;
        }
        let allowed_prop = STYLE_PROPERTIES.contains(&prop.as_str());
        if !keep_declaration(decl, css_remote, blocked) {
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

    // Rewrite leading `html`, `body`, `:root` (including `html body`, `html > body`).
    let mut rest = sel;
    let mut matched_root = false;
    loop {
        if let Some(after) = strip_leading_root_token(rest) {
            matched_root = true;
            let trimmed = after.trim_start();
            if trimmed.is_empty() {
                return Some((SCOPE_ROOT.to_owned(), true));
            }
            if let Some(after_child) = trimmed.strip_prefix('>') {
                let next = after_child.trim_start();
                if strip_leading_root_token(next).is_some() {
                    rest = next;
                    continue;
                }
                return Some((format!("{SCOPE_ROOT} > {next}"), false));
            }
            if strip_leading_root_token(trimmed).is_some() {
                rest = trimmed;
                continue;
            }
            return Some((format!("{SCOPE_ROOT} {trimmed}"), false));
        }
        break;
    }

    if matched_root {
        return Some((SCOPE_ROOT.to_owned(), true));
    }
    Some((format!("{SCOPE_ROOT} {sel}"), false))
}

/// If `sel` begins with a standalone `html`, `body`, or `:root` token (followed
/// by end-of-string, ASCII whitespace, or a combinator), returns the remainder.
fn strip_leading_root_token(sel: &str) -> Option<&str> {
    for token in [":root", "html", "body"] {
        let Some(head) = sel.get(..token.len()) else {
            continue;
        };
        if !head.eq_ignore_ascii_case(token) {
            continue;
        }
        let tail = sel.get(token.len()..).unwrap_or_default();
        let boundary = tail.is_empty()
            || tail
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_whitespace() || matches!(ch, '>' | '+' | '~'));
        if boundary {
            return Some(tail);
        }
    }
    None
}
