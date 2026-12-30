//! HTML that comes from the outside, made safe to show: no scripts, event
//! handlers, forms, frames, dangerous links or styles, and no resource that
//! lives on a remote server unless the person allowed it. A remote resource
//! is what lets a sender learn that, when and from where a message was
//! opened.
//!
//! What stays is what a mail reader needs: text, tables, lists, images that
//! are part of the message (`cid:` and small `data:` images), links
//! (`http`, `https`, `mailto`, `tel`), inline styles, and sanitized `<style>`
//! blocks scoped under `#fluxmail-root` (with `@import`, `@font-face`,
//! remote `url()`, and unsafe properties removed).

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use ammonia::Builder;
use cssparser::{ParseError, Parser, SourcePosition, Token};
/// What a blocked image becomes: an image of one transparent pixel, so the
/// page loads nothing.
pub(crate) use fluxmail_proto::BLOCKED_IMAGE_SRC as PLACEHOLDER;
use fluxmail_proto::RemoteContentRule;

mod css;

/// What to do with a resource on a remote server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Remote {
    /// Replace it by a placeholder (an image) or remove it, and count it.
    Block,
    /// Keep it: the person allowed remote content for the sender.
    Allow,
    /// Remove it without a trace, for HTML that goes into a message the
    /// person writes: nothing there is the person's to count.
    Strip,
}

/// Safe HTML, and what was found of remote resources.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Clean {
    pub html: String,
    /// How many were left out until the person allows them.
    pub blocked: u32,
    /// How many of all found load once the person allows them.
    pub loadable: u32,
    /// How many of all found never load: unencrypted ones, style sheets and
    /// what style sheets name.
    pub unloadable: u32,
}

/// The remote resources found while cleaning, whether kept or left out.
#[derive(Default)]
struct Found {
    loadable: AtomicU32,
    unloadable: AtomicU32,
}

impl Found {
    /// Counts what `target` names on `surface`, when it is remote.
    fn see(&self, surface: Surface, target: Target) {
        let count = match target {
            Target::Inline | Target::Other => return,
            Target::RemoteHttps if !matches!(surface, Surface::Stylesheet) => &self.loadable,
            Target::RemoteHttps | Target::RemoteInsecure | Target::UnsupportedRemote => {
                &self.unloadable
            }
        };
        count.fetch_add(1, Ordering::Relaxed);
    }
}

/// `html` made safe, with remote resources handled as `remote` says.
pub(crate) fn clean(html: &str, remote: Remote) -> Clean {
    // Remove controls before classification so stripping them cannot create a
    // CSS function or URL scheme after the resource check.
    let html = strip_dangerous_invisible(html);
    let html = html.as_ref();
    let found = Arc::new(Found::default());
    let seen = Arc::clone(&found);
    let mut builder = Builder::default();
    builder
        .add_tags(["font", "section", "main", "center"])
        .add_tag_attributes("div", ["align"])
        .add_tag_attributes("p", ["align"])
        .add_tag_attributes("img", ["align", "border", "hspace", "vspace"])
        .add_tag_attributes("col", ["width", "span"])
        .add_tag_attributes("colgroup", ["width", "span"])
        .add_tag_attributes("font", ["color", "face", "size"])
        .add_tag_attributes(
            "table",
            [
                "width",
                "height",
                "border",
                "cellpadding",
                "cellspacing",
                "align",
                "bgcolor",
                "background",
            ],
        )
        .add_tag_attributes("tr", ["height", "align", "valign", "bgcolor", "background"])
        .add_tag_attributes(
            "td",
            [
                "width",
                "height",
                "align",
                "valign",
                "bgcolor",
                "background",
            ],
        )
        .add_tag_attributes(
            "th",
            [
                "width",
                "height",
                "align",
                "valign",
                "bgcolor",
                "background",
            ],
        )
        .add_generic_attributes(["style", "dir", "lang", "class", "id"])
        .url_schemes(HashSet::from([
            "http", "https", "mailto", "tel", "cid", "data",
        ]))
        .clean_content_tags(HashSet::from([
            "script", "style", "title", "head", "noscript", "template", "iframe", "object",
            "embed", "textarea", "select", "option",
        ]))
        // `style` filters the declarations. Ammonia's own style filter writes
        // the values anew and loses the inside of a nested function.
        .attribute_filter(move |element, name, value| {
            attribute(element, name, value, remote, &seen)
        });
    let cleaned_body = builder.clean(html).to_string();
    let combined = if remote == Remote::Strip {
        cleaned_body
    } else {
        let presentation = css::presentation(html, remote, &found);
        if presentation.html.is_none() && presentation.body.is_none() && presentation.css.is_empty()
        {
            cleaned_body
        } else {
            // Only the host creates these elements. The original fragment was
            // already sanitized without them, including any forged closing tags.
            builder.add_tags(["fluxmail-html", "fluxmail-body"]);
            let mut out = String::with_capacity(cleaned_body.len() + presentation.css.len() + 96);
            if !presentation.css.is_empty() {
                out.push_str("<style>");
                out.push_str(&presentation.css);
                out.push_str("</style>");
            }
            document_box(&mut out, &builder, "fluxmail-html", presentation.html);
            document_box(&mut out, &builder, "fluxmail-body", presentation.body);
            out.push_str(&cleaned_body);
            out.push_str("</fluxmail-body></fluxmail-html>");
            out
        }
    };
    // HTML entities can also introduce controls into parsed text nodes.
    let safe = match strip_dangerous_invisible(&combined) {
        Cow::Borrowed(_) => combined,
        Cow::Owned(safe) => safe,
    };
    let loadable = found.loadable.load(Ordering::Relaxed);
    let unloadable = found
        .unloadable
        .load(Ordering::Relaxed)
        .saturating_add(remote_link_stylesheets(html));
    Clean {
        html: safe,
        blocked: if remote == Remote::Block {
            loadable.saturating_add(unloadable)
        } else {
            0
        },
        loadable,
        unloadable,
    }
}

/// Parse the sender's document attributes through the very same attribute and
/// CSS policy as descendants. Never splice raw tag text into the safe fragment.
fn document_box(
    out: &mut String,
    builder: &Builder<'_>,
    name: &str,
    attrs: Option<Vec<html5ever::Attribute>>,
) {
    let mut tag = format!("<{name}");
    let mut legacy = String::new();
    let mut inline = None;
    for attr in attrs.into_iter().flatten() {
        let key = attr.name.local.as_ref();
        match key {
            "style" => inline = Some(attr.value),
            "class" | "dir" | "id" | "lang" => {
                tag.push(' ');
                tag.push_str(key);
                tag.push_str("=\"");
                tag.push_str(&ammonia::clean_text(&attr.value));
                tag.push('"');
            }
            "bgcolor" | "text"
                if attr
                    .value
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '#') =>
            {
                legacy.push_str(if key == "bgcolor" {
                    "background-color:"
                } else {
                    "color:"
                });
                legacy.push_str(&attr.value);
                legacy.push(';');
            }
            _ => {}
        }
    }
    if let Some(style) = inline {
        legacy.push_str(&style);
    }
    if !legacy.is_empty() {
        tag.push_str(" style=\"");
        tag.push_str(&ammonia::clean_text(&legacy));
        tag.push('"');
    }
    tag.push('>');
    if tag.len() == name.len() + 2 {
        out.push_str(&tag);
        return;
    }
    let clean = builder.clean(&tag).to_string();
    if let Some((open, _)) = clean.rsplit_once("</") {
        out.push_str(open);
    }
}

/// Whether `rules` let the messages of `address` load remote content: the
/// address itself, or its domain or a domain above it.
pub(crate) fn allows(rules: &[RemoteContentRule], address: &str) -> bool {
    let address = bare_address(address).to_ascii_lowercase();
    let Some((_, domain)) = address.rsplit_once('@') else {
        return false;
    };
    rules.iter().any(|rule| match rule {
        RemoteContentRule::Sender(sender) => sender.eq_ignore_ascii_case(&address),
        RemoteContentRule::Domain(allowed) => {
            let allowed = allowed.to_ascii_lowercase();
            domain == allowed
                || domain
                    .strip_suffix(allowed.as_str())
                    .is_some_and(|head| head.ends_with('.'))
        }
    })
}

/// `address` without a display name or angle brackets, as the mail in the
/// wild writes it.
fn bare_address(address: &str) -> String {
    let address = match (address.rfind('<'), address.rfind('>')) {
        (Some(open), Some(close)) if open < close => address.get(open + 1..close).unwrap_or(""),
        _ => address,
    };
    address.trim().to_owned()
}

/// Removes invisible control characters used for payload smuggling or visual
/// spoofing (Unicode Tags U+E0000..=U+E007F and bidi override/isolate controls
/// U+202A..=U+202E, U+2066..=U+2069).
fn strip_dangerous_invisible(input: &str) -> Cow<'_, str> {
    if !input.chars().any(is_dangerous_invisible) {
        return Cow::Borrowed(input);
    }
    Cow::Owned(
        input
            .chars()
            .filter(|&ch| !is_dangerous_invisible(ch))
            .collect(),
    )
}

fn is_dangerous_invisible(ch: char) -> bool {
    matches!(
        ch,
        '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{E0000}'..='\u{E007F}'
    )
}

/// One-view consent affects rendering only, never the persistent sender rule.
pub(crate) fn remote_mode(allowed: bool, once: bool) -> Remote {
    if allowed || once {
        Remote::Allow
    } else {
        Remote::Block
    }
}

fn load_image(https: bool, remote: Remote) -> bool {
    https && matches!(remote, Remote::Allow)
}

/// What an HTML or CSS resource reference points at.
#[derive(Clone, Copy)]
enum Target {
    /// Part of the message: a `cid:` reference or a raster `data:` image.
    Inline,
    RemoteHttps,
    /// An unencrypted HTTP or protocol-relative remote URL.
    RemoteInsecure,
    /// A reference in a CSS loading function we do not support.
    UnsupportedRemote,
    /// Anything else: relative, unknown schemes, scripts.
    Other,
}

#[derive(Clone, Copy)]
enum Surface {
    Image,
    Background,
    StyleAttribute,
    Stylesheet,
}

enum ResourceAction {
    Keep,
    Placeholder,
    Drop,
}

/// Shared decision for resource-bearing values before they reach the renderer.
/// Style sheets cannot request remote images, even with consent.
fn resource_action(surface: Surface, target: Target, remote: Remote) -> ResourceAction {
    use ResourceAction::{Drop, Keep, Placeholder};

    match target {
        Target::Inline => Keep,
        Target::Other | Target::UnsupportedRemote => Drop,
        Target::RemoteHttps | Target::RemoteInsecure => {
            let https = matches!(target, Target::RemoteHttps);
            if !matches!(surface, Surface::Stylesheet) && load_image(https, remote) {
                Keep
            } else {
                match (surface, remote) {
                    (Surface::Image, Remote::Block | Remote::Allow) => Placeholder,
                    _ => Drop,
                }
            }
        }
    }
}

/// Every URL in a CSS declaration must be admissible. Accumulate the most
/// restrictive target so a later local or HTTPS URL cannot mask an earlier one.
fn merge_css_targets(previous: Target, next: Target) -> Target {
    match (previous, next) {
        (Target::Other, _) | (_, Target::Other) => Target::Other,
        (Target::UnsupportedRemote, _) | (_, Target::UnsupportedRemote) => {
            Target::UnsupportedRemote
        }
        (Target::RemoteInsecure, _) | (_, Target::RemoteInsecure) => Target::RemoteInsecure,
        (Target::RemoteHttps, _) | (_, Target::RemoteHttps) => Target::RemoteHttps,
        (Target::Inline, Target::Inline) => Target::Inline,
    }
}

fn target(url: &str) -> Target {
    // URL parsing trims only ASCII C0 controls and space, not Unicode
    // whitespace that would leave what looks like an absolute URL relative.
    // Only the start is read: a style sheet may hold as many `url(` as it has
    // room for, each followed by all the rest.
    let url = url.trim_start_matches(|ch: char| ch <= ' ');
    let head = |prefix: &str| {
        url.get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    };
    if head("cid:") {
        return Target::Inline;
    }
    if head("data:image/") {
        let kind = url.get("data:image/".len()..).unwrap_or_default();
        return if ["png", "gif", "jpeg", "jpg", "webp", "bmp"]
            .iter()
            .any(|known| {
                kind.get(..known.len())
                    .is_some_and(|start| start.eq_ignore_ascii_case(known))
                    && kind
                        .get(known.len()..)
                        .and_then(|rest| rest.chars().next())
                        .is_none_or(|next| matches!(next, ';' | ',') || next <= ' ')
            }) {
            Target::Inline
        } else {
            Target::Other
        };
    }
    if head("https:") {
        return Target::RemoteHttps;
    }
    if head("http:") || head("//") {
        return Target::RemoteInsecure;
    }
    Target::Other
}

/// One attribute of one element, as it comes out of the parser: `None`
/// removes it, `Some` is what it becomes.
fn attribute<'u>(
    element: &str,
    name: &str,
    value: &'u str,
    remote: Remote,
    found: &Found,
) -> Option<Cow<'u, str>> {
    // Ammonia has resolved HTML entities before calling this filter.
    let value = strip_dangerous_invisible(value);
    let surface = match (element, name) {
        ("img", "src") => Surface::Image,
        (_, "background") => Surface::Background,
        ("a" | "area", "href") => {
            let url = value.trim_matches(|ch: char| ch.is_whitespace() || ch.is_control());
            let head = |prefix: &str| {
                url.get(..prefix.len())
                    .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
            };
            let link = head("http://")
                || head("https://")
                || head("mailto:")
                || head("tel:")
                || head("//")
                || url.starts_with('#');
            return link.then_some(value);
        }
        (_, "style") => return style(value, remote, found),
        (_, "id") => {
            let trimmed = value.trim();
            let collides = trimmed
                .get(.."fluxmail-".len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("fluxmail-"));
            return (!trimmed.is_empty() && !collides).then_some(value);
        }
        _ => return Some(value),
    };
    let target = target(&value);
    found.see(surface, target);
    match resource_action(surface, target, remote) {
        ResourceAction::Keep => Some(value),
        ResourceAction::Placeholder => Some(Cow::Borrowed(PLACEHOLDER)),
        ResourceAction::Drop => None,
    }
}

/// CSS functions that load something, and `expression()`, which runs
/// something in old engines.
const LOADING_FUNCTIONS: [&str; 8] = [
    "image-set(",
    "-webkit-image-set(",
    "image(",
    "src(",
    "cross-fade(",
    "element(",
    "paint(",
    "expression(",
];

/// A `style` attribute with the declarations of [`STYLE_PROPERTIES`] only,
/// without those that load remote content or cannot be read with certainty
/// (CSS escapes can spell anything).
fn style<'u>(value: Cow<'u, str>, remote: Remote, found: &Found) -> Option<Cow<'u, str>> {
    let mut kept = String::with_capacity(value.len());
    for declaration in declarations(&value) {
        let allowed = declaration.split_once(':').and_then(|(key, val)| {
            let (key, val) = (key.trim(), val.trim());
            (!val.is_empty()
                && STYLE_PROPERTIES
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(key)))
            .then_some((key, val))
        });
        // A property the allowlist drops loads nothing, as in a style sheet.
        let surface = if allowed.is_some() {
            Surface::StyleAttribute
        } else {
            Surface::Stylesheet
        };
        if !keep_declaration(&declaration, surface, remote, found) {
            continue;
        }
        let Some((key, val)) = allowed else { continue };
        if !kept.is_empty() {
            kept.push(';');
        }
        let at = kept.len();
        kept.push_str(key);
        if let Some(name) = kept.get_mut(at..) {
            name.make_ascii_lowercase();
        }
        kept.push(':');
        kept.push_str(val);
    }
    if kept.is_empty() {
        return None;
    }
    if kept == value {
        Some(value)
    } else {
        Some(Cow::Owned(kept))
    }
}

fn keep_declaration(declaration: &str, surface: Surface, remote: Remote, found: &Found) -> bool {
    let target = declaration_target(declaration);
    found.see(surface, target);
    matches!(
        resource_action(surface, target, remote),
        ResourceAction::Keep
    )
}

fn declaration_target(declaration: &str) -> Target {
    if declaration.contains(['\\', '{', '}']) {
        return Target::Other;
    }
    let lower = declaration.to_ascii_lowercase();
    if lower.contains("javascript:") || lower.contains("expression(") {
        return Target::Other;
    }
    if LOADING_FUNCTIONS
        .iter()
        .any(|function| lower.contains(function))
    {
        return if lower.contains("http") || lower.contains("//") {
            Target::UnsupportedRemote
        } else {
            Target::Other
        };
    }
    let mut rest = lower.as_str();
    let mut combined = Target::Inline;
    while let Some(at) = rest.find("url(") {
        let after = rest.get(at + "url(".len()..).unwrap_or_default();
        let after = after.trim_start_matches(|c: char| c.is_ascii_whitespace());
        let (url, end) = match after.chars().next() {
            Some(quote @ ('"' | '\'')) => (after.get(1..).unwrap_or_default(), quote),
            _ => (after, ')'),
        };
        // The start of a URL says what it points at. Reading to its end would
        // take quadratic time when it holds `url(` again, and going on from
        // there could pass over a URL an engine loads: this `url(` may itself
        // be text in a string.
        let url = url.trim_start_matches(|c: char| c <= ' ');
        let head = url.get(..url.floor_char_boundary(64)).unwrap_or(url);
        let url = head.split(end).next().unwrap_or_default();
        combined = merge_css_targets(combined, target(url));
        if matches!(combined, Target::Other) {
            break;
        }
        rest = after;
    }
    combined
}

/// The declarations of a `style` attribute or a rule's block, split where an
/// engine splits them, without those it would discard for a broken string,
/// address or bracket. Each stands on its own: nothing in it is left open, so
/// none can hide another from the checks that follow.
///
/// Lengths that follow the viewport (`100vh`) drop their declaration. The
/// reader makes its web view as large as the message, so such a length would
/// grow with every layout it causes. A width becomes the same share of its
/// container instead: mail made for phones sets `100vw`.
fn declarations(style: &str) -> Vec<String> {
    let mut input = Parser::new(style);
    let mut found = Vec::new();
    let mut declaration = String::new();
    let mut across = None;
    let mut sound = true;
    loop {
        let start = input.position();
        let token = input.next_including_whitespace_and_comments().cloned();
        if matches!(token, Ok(Token::Semicolon) | Err(_)) {
            let piece = std::mem::take(&mut declaration);
            if sound && !piece.trim().is_empty() {
                found.push(piece.trim().to_owned());
            }
            if token.is_err() {
                return found;
            }
            across = None;
            sound = true;
            continue;
        }
        let Ok(token) = token else { continue };
        if across.is_none()
            && let Token::Ident(property) = &token
        {
            across = Some(
                ["width", "min-width", "max-width"]
                    .iter()
                    .any(|width| property.eq_ignore_ascii_case(width)),
            );
        }
        let whole = copy_token(
            &mut input,
            start,
            &token,
            across == Some(true),
            0,
            &mut declaration,
        );
        sound &= whole.is_some();
    }
}

/// Copies `token`, with what it encloses, closing what the text ends inside
/// of. `None` when an engine discards the declaration, or it follows the
/// viewport.
fn copy_token<'i>(
    input: &mut Parser<'i>,
    start: SourcePosition,
    token: &Token<'i>,
    across: bool,
    depth: u8,
    out: &mut String,
) -> Option<()> {
    const MAX_DEPTH: u8 = 32;
    let text = input.slice_from(start);
    let close = match token {
        Token::Comment(_) => {
            out.push(' ');
            return Some(());
        }
        Token::Dimension { unit, .. } => {
            let unit = unit.to_ascii_lowercase();
            let plain = match unit.strip_prefix(['s', 'l', 'd']) {
                Some(plain) if plain.starts_with('v') => plain,
                _ => unit.as_str(),
            };
            match plain {
                "vw" if across => {
                    // An escaped unit is longer than its name, and refused
                    // later for its backslash.
                    out.push_str(text.get(..text.len().checked_sub(unit.len())?)?);
                    out.push('%');
                }
                "vw" | "vh" | "vi" | "vb" | "vmin" | "vmax" => return None,
                _ => out.push_str(text),
            }
            return Some(());
        }
        Token::QuotedString(_) => {
            out.push_str(text);
            let quote = text.chars().next()?;
            if text.len() < 2 || !text.ends_with(quote) {
                out.push(quote);
            }
            return Some(());
        }
        Token::UnquotedUrl(_) => {
            out.push_str(text);
            if !text.ends_with(')') {
                out.push(')');
            }
            return Some(());
        }
        Token::BadString(_)
        | Token::BadUrl(_)
        | Token::CloseParenthesis
        | Token::CloseSquareBracket
        | Token::CloseCurlyBracket
        | Token::CurlyBracketBlock
        | Token::CDO
        | Token::CDC => return None,
        Token::Function(_) | Token::ParenthesisBlock => ')',
        Token::SquareBracketBlock => ']',
        _ => {
            out.push_str(text);
            return Some(());
        }
    };
    if depth == MAX_DEPTH {
        return None;
    }
    out.push_str(text);
    let whole = input
        .parse_nested_block(|input| {
            let mut whole = Some(());
            loop {
                let start = input.position();
                let Ok(token) = input.next_including_whitespace_and_comments().cloned() else {
                    return Ok::<_, ParseError<()>>(whole);
                };
                let copied = copy_token(input, start, &token, across, depth + 1, out);
                whole = whole.and(copied);
            }
        })
        .ok()
        .flatten();
    out.push(close);
    whole
}

/// How many `<link rel="stylesheet">` tags on remote servers the HTML asks
/// for. They are removed whatever the count says; the count is what a prompt
/// shows. (`<style>` blocks are counted during CSS sanitization.)
fn remote_link_stylesheets(html: &str) -> u32 {
    let lower = html.to_ascii_lowercase();
    let mut count = 0u32;
    let mut rest = lower.as_str();
    while let Some(at) = rest.find("<link") {
        let tag = rest.get(at..).unwrap_or_default();
        // On from the end of the tag: a `<link` inside it is part of it, and
        // reading the rest again for each would take quadratic time.
        let (tag, after) = tag.split_once('>').unwrap_or((tag, ""));
        if tag.contains("stylesheet") && (tag.contains("http") || tag.contains("//")) {
            count = count.saturating_add(1);
        }
        rest = after;
    }
    count
}

/// The `@import` rules and `url()` functions of a style sheet that name a
/// remote server.
fn remote_references(sheet: &str) -> u32 {
    let mut count = 0u32;
    for marker in ["@import", "url("] {
        let mut rest = sheet;
        while let Some(at) = rest.find(marker) {
            rest = rest.get(at + marker.len()..).unwrap_or_default();
            let url =
                rest.trim_start_matches(|ch: char| ch.is_whitespace() || ch == '"' || ch == '\'');
            if matches!(target(url), Target::RemoteHttps | Target::RemoteInsecure) {
                count = count.saturating_add(1);
            }
        }
    }
    count
}

/// The CSS properties a message may set in a `style` attribute: how text
/// and boxes look, nothing that positions content over the rest of the page
/// or reaches outside the message.
const STYLE_PROPERTIES: &[&str] = &[
    "align-content",
    "align-items",
    "align-self",
    "background",
    "background-color",
    "background-image",
    "background-position",
    "background-repeat",
    "background-size",
    "border",
    "border-bottom",
    "border-bottom-color",
    "border-bottom-left-radius",
    "border-bottom-right-radius",
    "border-bottom-style",
    "border-bottom-width",
    "border-collapse",
    "border-color",
    "border-left",
    "border-left-color",
    "border-left-style",
    "border-left-width",
    "border-radius",
    "border-right",
    "border-right-color",
    "border-right-style",
    "border-right-width",
    "border-spacing",
    "border-style",
    "border-top",
    "border-top-color",
    "border-top-left-radius",
    "border-top-right-radius",
    "border-top-style",
    "border-top-width",
    "border-width",
    "box-shadow",
    "box-sizing",
    "clear",
    "color",
    "column-gap",
    "direction",
    "display",
    "flex",
    "flex-basis",
    "flex-direction",
    "flex-flow",
    "flex-grow",
    "flex-shrink",
    "flex-wrap",
    "float",
    "font",
    "font-family",
    "font-size",
    "font-style",
    "font-variant",
    "font-weight",
    "gap",
    "height",
    "justify-content",
    "justify-items",
    "justify-self",
    "letter-spacing",
    "line-height",
    "list-style",
    "list-style-position",
    "list-style-type",
    "margin",
    "margin-bottom",
    "margin-left",
    "margin-right",
    "margin-top",
    "max-height",
    "max-width",
    "min-height",
    "min-width",
    "object-fit",
    "object-position",
    "opacity",
    "order",
    "outline",
    "outline-color",
    "outline-offset",
    "outline-style",
    "outline-width",
    "overflow",
    "overflow-wrap",
    "overflow-x",
    "overflow-y",
    "padding",
    "padding-bottom",
    "padding-left",
    "padding-right",
    "padding-top",
    "row-gap",
    "table-layout",
    "text-align",
    "text-decoration",
    "text-decoration-color",
    "text-decoration-line",
    "text-decoration-style",
    "text-indent",
    "text-overflow",
    "text-transform",
    "vertical-align",
    "visibility",
    "white-space",
    "width",
    "word-break",
    "word-spacing",
    "word-wrap",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn block(html: &str) -> Clean {
        clean(html, Remote::Block)
    }

    #[test]
    fn scripts_handlers_forms_and_frames_are_gone() {
        let out = block(
            r#"<p onclick="evil()">Hi</p><script>evil()</script>
<form action="https://x.example/post"><input name="a"><button>Go</button></form>
<iframe src="https://x.example/"></iframe><object data="x"></object>
<a href="javascript:evil()">one</a> <a href=" JaVaScRiPt:evil()">two</a>
<a href="data:text/html;base64,AAAA">three</a> <a href="https://ok.example/">four</a>
<img src="x" onerror="evil()">"#,
        );
        for gone in [
            "onclick",
            "script",
            "evil",
            "<form",
            "<input",
            "iframe",
            "object",
            "data:text",
            "onerror",
            "<button",
        ] {
            assert!(!out.html.contains(gone), "{gone} in {}", out.html);
        }
        assert!(out.html.contains("Hi"));
        assert!(out.html.contains("Go"));
        assert!(out.html.contains(r#"href="https://ok.example/""#));
        assert_eq!(out.blocked, 0);
    }

    #[test]
    fn a_button_leaves_its_text_in_the_link_around_it() {
        let out = block(
            r#"<a href="https://ok.example/verify"><button type="submit" formaction="https://x.example/" onclick="evil()"><b>Confirm</b> address</button></a>"#,
        );
        assert!(
            out.html.contains("><b>Confirm</b> address</a>"),
            "{}",
            out.html
        );
        assert!(out.html.contains(r#"href="https://ok.example/verify""#));
        for gone in ["button", "formaction", "submit", "evil"] {
            assert!(!out.html.contains(gone), "{gone} in {}", out.html);
        }
    }

    /// Quadratic scanning would take hours: the test runner's time limit
    /// fails it.
    #[test]
    fn counting_link_tags_takes_linear_time() {
        let tag = r#"<link rel="stylesheet" href="https://t.example/a.css""#;
        assert_eq!(remote_link_stylesheets(&tag.repeat(20_000)), 1);
        assert_eq!(remote_link_stylesheets(&"<link".repeat(200_000)), 0);
        assert_eq!(
            remote_link_stylesheets(&format!("{tag}>").repeat(20_000)),
            20_000
        );
    }

    /// Quadratic scanning would take minutes: the test runner's time limit
    /// fails it.
    #[test]
    fn urls_inside_a_css_url_take_linear_time_and_hide_none_after_it() {
        let nested = format!("background:url(\"{}cid:x\")", "cid:url(".repeat(200_000));
        assert!(matches!(declaration_target(&nested), Target::Inline));
        let picture = format!(
            "background:url( ' data:image/png;base64,{}')",
            "A".repeat(9000)
        );
        assert!(matches!(declaration_target(&picture), Target::Inline));
        for hidden in [
            r#"font-family:"url(cid:x",url(https://t.example/a.png)"#,
            r#"font-family:"url('cid:x",url(https://t.example/a.png),"'""#,
        ] {
            assert!(
                matches!(declaration_target(hidden), Target::RemoteHttps),
                "{hidden}"
            );
        }
    }

    /// A gradient of colour functions, or a sum in brackets, keeps its closing
    /// brackets: without them it would swallow the declarations after it.
    #[test]
    fn nested_functions_in_a_style_attribute_stay_whole() {
        let out = block(
            r#"<p style="Background: linear-gradient(90deg, rgba(0, 0, 0, 0.5) 0%, #fff 100%); width: calc(100% - (2 * var(--gap, 4px))); color: #fff">x</p>"#,
        );
        assert!(
            out.html.contains(
                r#"style="background:linear-gradient(90deg, rgba(0, 0, 0, 0.5) 0%, #fff 100%);width:calc(100% - (2 * var(--gap, 4px)));color:#fff""#
            ),
            "{}",
            out.html
        );
    }

    /// Quadratic scanning would take minutes: the test runner's time limit
    /// fails it.
    #[test]
    fn counting_the_urls_of_a_dropped_rule_takes_linear_time() {
        let spaced = format!("{}{}", "url(".repeat(100_000), " ".repeat(500_000));
        assert_eq!(remote_references(&spaced), 0);
        assert_eq!(remote_references(&"url(data:image/".repeat(100_000)), 0);
    }

    #[test]
    fn remote_images_become_placeholders_and_are_counted() {
        let out = block(
            r#"<img src="https://t.example/pixel.gif" width="1"><img src="//cdn.example/a.png">
<img src="cid:logo@example"><img src="data:image/png;base64,AAAA"><img src="/relative.png">
<img src="data:image/svg+xml;base64,AAAA">"#,
        );
        assert_eq!(out.blocked, 2);
        assert!(!out.html.contains("t.example"));
        assert!(!out.html.contains("cdn.example"));
        assert!(!out.html.contains("relative.png"));
        assert!(!out.html.contains("svg"));
        assert!(out.html.contains(PLACEHOLDER));
        assert!(out.html.contains(r#"src="cid:logo@example""#));
        assert!(out.html.contains("data:image/png;base64,AAAA"));
    }

    #[test]
    fn allowed_remote_content_is_kept_and_not_counted() {
        let out = clean(
            r#"<img src="https://t.example/a.gif"><p style="background:url(https://t.example/b.png);color:red">x</p>"#,
            Remote::Allow,
        );
        assert_eq!(out.blocked, 0);
        assert!(out.html.contains("https://t.example/a.gif"));
        assert!(out.html.contains("https://t.example/b.png"));
        assert!(out.html.contains("color:red"));
    }

    #[test]
    fn what_no_consent_can_load_is_counted_apart_with_and_without_it() {
        let html = r#"<img src="https://t.example/a.png"><img src="http://t.example/b.png">
<link rel="stylesheet" href="https://t.example/a.css">
<style>@import "https://t.example/b.css"; p { background: url(https://t.example/c.png) }</style>
<p style="background:url(https://t.example/d.png)">x</p>"#;
        for (remote, blocked) in [(Remote::Block, 6), (Remote::Allow, 0)] {
            let out = clean(html, remote);
            assert_eq!(
                (out.blocked, out.loadable, out.unloadable),
                (blocked, 2, 4),
                "{remote:?}"
            );
        }
    }

    #[test]
    fn remote_content_in_styles_and_backgrounds_is_blocked() {
        let out = block(
            r#"<table background="https://t.example/bg.png"><tr><td style="background-image:url('https://t.example/c.png');color:blue" background="cid:bg@x">x</td></tr></table>
<p style="background:url(//t.example/d.png)">y</p>
<p style="list-style:image-set('https://t.example/e.png' 1x)">z</p>"#,
        );
        assert_eq!(out.blocked, 4);
        assert!(!out.html.contains("t.example"));
        assert!(out.html.contains("color:blue"));
        assert!(out.html.contains(r#"background="cid:bg@x""#));
    }

    #[test]
    fn style_sheets_keep_safe_scoped_rules_and_block_remote_ones() {
        let out = block(
            r#"<link rel="stylesheet" href="https://t.example/a.css">
<style>@import url(https://t.example/b.css); @import "https://t.example/c.css"; p { background: url(https://t.example/d.png) }</style>
<style>p { color: red; position: fixed }</style><p class="msg">Body</p>"#,
        );
        assert_eq!(out.blocked, 4);
        assert!(!out.html.contains("t.example"));
        assert!(!out.html.contains("position"));
        assert!(
            out.html
                .contains("<style>#fluxmail-root p{color:red}</style>")
        );
        assert!(out.html.contains(r#"class="msg""#));
        assert!(out.html.contains("Body"));
    }

    #[test]
    fn scoped_styles_handle_root_rewrites_media_queries_and_security_boundaries() {
        let out = clean(
            r#"<style>
                /* comment */
                * { margin: 0; list-style: none; }
                body, html { height: 100%; overflow: hidden; background: #f2f2f2; font-size: 12px; }
                .badge span:nth-of-type(1) { color: #d93026; border-radius: 13px; }
                @media screen and (max-width: 600px) {
                    .card { display: flex; gap: 8px; }
                }
                .evil { background: url(https://tracker.example/x.png); content: "</style><script>alert(1)</script>"; }
            </style>
            <!-- <style>.commented { color: green; }</style> -->
            <style media="print">.print-only { display: block; }</style>
            <div id="fluxmail-root" class="card"><span id="ok-id">Hi</span></div>"#,
            Remote::Allow,
        );
        assert!(
            out.html
                .contains("#fluxmail-root *{margin:0;list-style:none}")
        );
        assert!(
            out.html
                .contains("#fluxmail-root fluxmail-body,#fluxmail-root fluxmail-html{background:#f2f2f2;font-size:12px}")
        );
        assert!(!out.html.contains("height:100%"));
        assert!(!out.html.contains("overflow:hidden"));
        assert!(out.html.contains(
            "#fluxmail-root .badge span:nth-of-type(1){color:#d93026;border-radius:13px}"
        ));
        assert!(out.html.contains(
            "@media screen and (max-width: 600px){#fluxmail-root .card{display:flex;gap:8px}}"
        ));
        assert!(!out.html.contains("tracker.example"));
        assert!(!out.html.contains("<script>"));
        assert!(!out.html.contains("commented"));
        assert!(!out.html.contains("print-only"));
        assert!(!out.html.contains(r#"id="fluxmail-root""#));
        assert!(out.html.contains(r#"id="ok-id""#));
    }

    #[test]
    fn stripped_mode_omits_style_blocks() {
        let out = clean(
            r#"<style>p { color: red }</style><p style="overflow:hidden;display:flex;gap:4px">Hi</p>"#,
            Remote::Strip,
        );
        assert!(!out.html.contains("<style>"));
        assert!(out.html.contains("overflow:hidden"));
        assert!(out.html.contains("gap:4px"));
    }

    #[test]
    fn nested_style_and_cdo_comments_preserve_card_and_list_layout() {
        let out = clean(
            r#"<div style="overflow: hidden; height: 24px;">Nav</div>
            <div id="mc_message_body"><!DOCTYPE html><html><head><style>
            <!--
            * { margin: 0; padding: 0; list-style: none; }
            .handle-btn { display: inline-block; background-color: #0070cc; color: #ffffff; text-decoration: none; }
            .detail-mark-item2 { display: inline-block; border-radius: 13px; background-color: rgba(217, 48, 38, 0.08) !important; }
            -->
            </style></head><body>
            <a class="handle-btn" href="https://example.com/">Go</a>
            <ul><li class="detail-mark-item2"><span>1</span></li></ul>
            </body></html></div>"#,
            Remote::Block,
        );
        assert_eq!(out.blocked, 0);
        assert!(out.html.contains("overflow:hidden"));
        assert!(
            out.html
                .contains("#fluxmail-root *{margin:0;padding:0;list-style:none}")
        );
        assert!(out.html.contains("#fluxmail-root .handle-btn{display:inline-block;background-color:#0070cc;color:#ffffff;text-decoration:none}"));
        assert!(out.html.contains("#fluxmail-root .detail-mark-item2{display:inline-block;border-radius:13px;background-color:rgba(217, 48, 38, 0.08) !important}"));
        assert!(out.html.contains(r#"class="handle-btn""#));
        assert!(out.html.contains(r#"class="detail-mark-item2""#));
    }

    #[test]
    fn styles_keep_only_properties_that_do_not_escape_the_message() {
        let out = block(
            r#"<p style="position:fixed;top:0;z-index:9;color:red;width:100%;behavior:url(x.htc)">a</p>
<p style="c\6flor:red;background:u\72l(https://t.example/x.png)">b</p>
<p style="width:expression(alert(1))">c</p>"#,
        );
        assert!(out.html.contains("color:red"));
        assert!(out.html.contains("width:100%"));
        for gone in [
            "position",
            "z-index",
            "behavior",
            "expression",
            "t.example",
            "\\",
        ] {
            assert!(!out.html.contains(gone), "{gone} in {}", out.html);
        }
    }

    #[test]
    fn styles_drop_lengths_that_follow_the_viewport() {
        let out = block(
            r#"<style>.a{min-height:100vh;width:50%}.b{height:calc(100DVH - 10px);width:min(80vw, 600px);color:red}</style>
<p class="a b" style="Max-Width:90VW;font-size:14px;line-height:3vw">a</p>
<p style="background-image:url(cid:x5vh.png);padding:.5svmin 4px;margin:-2vw">b</p>
<p style="min-height:1e2vh;font:4vw/1.4 'Helvetica 5vh';font-family:'Face 7vh';color:#5vh">c</p>"#,
        );
        let hidden = block(
            "<p style=\"min-height:/*'*/100vh;color:red\">a</p>\n<p style=\"font-family:'x\n;min-height:100vh;color:blue\">b</p>\n<style>.c{font-family:'x\n;position:fixed;top:0;color:green}</style><p class=\"c\">c</p>",
        );
        for gone in ["vh", "position", "font-family"] {
            assert!(!hidden.html.contains(gone), "{gone} in {}", hidden.html);
        }
        for kept in ["color:red", "color:blue", "color:green"] {
            assert!(
                hidden.html.contains(kept),
                "{kept} missing from {}",
                hidden.html
            );
        }
        // Text that a scanner and an engine could split differently.
        for css in [
            "font-family:'a;font-family:\"\n;position:fixed;min-height:100vh;color:\";y:\";font-family:'b\"\n",
            "font-family:\"a\\\";font-family:\"\n;position:fixed;min-height:100vh;color:\";y:\"",
            "background:url(cid:x'y);position:fixed;min-height:100vh;color:')",
        ] {
            let out = block(&format!("<style>.a{{{css}}}</style><p class=\"a\">a</p>"));
            for gone in ["position", "vh"] {
                assert!(!out.html.contains(gone), "{gone} in {}", out.html);
            }
        }
        for css in [
            "color:\\\";font-family:x/*\"z\";color:b\"}.b{font-family:\"*/;position:fixed;min-height:100vh;color:red\"",
            "background:1.url(cid:x'y);position:fixed;min-height:100vh;color:')",
        ] {
            let out = block(&format!(
                "<style>.a{{{css}}}</style><p class=\"a\" style='{}'>a</p>",
                css.replace('\'', "&#39;")
            ));
            for gone in ["position", "vh"] {
                assert!(!out.html.contains(gone), "{gone} in {}", out.html);
            }
        }
        // What the text ends inside of is closed, as engines close it.
        assert_eq!(
            declarations("color:red;font-family:'Arial"),
            ["color:red", "font-family:'Arial'"]
        );
        assert_eq!(
            declarations("width:calc((100VW - 1px"),
            ["width:calc((100% - 1px))"]
        );
        // Neither length nor nesting costs more than one pass.
        assert_eq!(declarations(&"-5".repeat(200_000)).len(), 1);
        assert!(declarations(&"a(".repeat(200_000)).is_empty());
        for gone in ["100vh", "DVH", "vw", "VW", "svmin", "1e2", "Helvetica"] {
            assert!(!out.html.contains(gone), "{gone} in {}", out.html);
        }
        for kept in [
            "width:50%",
            "width:min(80%, 600px)",
            "max-width:90%",
            "color:red",
            "font-size:14px",
            "cid:x5vh.png",
            "Face 7vh",
        ] {
            assert!(out.html.contains(kept), "{kept} missing from {}", out.html);
        }
    }

    #[test]
    fn allowed_css_drops_a_declaration_if_any_url_is_insecure_or_unrecognized() {
        let out = clean(
            r#"<p style="background-image:url(http://insecure.example/a.png),url(https://tail.example/b.png);color:red">a</p>
<p style="background-image:url(https://head.example/a.png),url(data:image/svg+xml,unsafe);color:blue">b</p>
<p style="background-image:url(cid:logo),url(https://kept.example/a.png);color:green">c</p>
<p style="background-image:image-set('https://unsupported.example/x.png' 1x);color:black">d</p>
<p style="background-image:url('&#xa0;https://relative.example/x.png');color:white">e</p>"#,
            Remote::Allow,
        );
        for gone in [
            "insecure.example",
            "tail.example",
            "head.example",
            "unsafe",
            "unsupported.example",
            "relative.example",
        ] {
            assert!(!out.html.contains(gone), "{gone} in {}", out.html);
        }
        for kept in [
            "cid:logo",
            "kept.example",
            "color:red",
            "color:blue",
            "color:green",
            "color:black",
            "color:white",
        ] {
            assert!(out.html.contains(kept), "{kept} missing from {}", out.html);
        }
        assert_eq!(out.blocked, 0);
    }

    #[test]
    fn resource_classification_follows_invisible_control_removal() {
        let html = concat!(
            "<style>p{color:red;background-image:u\u{202e}rl(https://sheet.example/a.png)}</style>",
            "<p id='flux&#x202e;mail-root' style='color:blue;",
            "background-image:u&#x2066;rl(https://attribute.example/b.png)'>Hi&#x202e;</p>",
        );
        let blocked = block(html);
        assert_eq!(blocked.blocked, 2);
        assert!(!blocked.html.contains("attribute.example"));
        let allowed = clean(html, Remote::Allow);
        assert!(allowed.html.contains("attribute.example"));
        for out in [blocked, allowed] {
            assert!(
                out.html
                    .contains("<style>#fluxmail-root p{color:red}</style>")
            );
            assert!(out.html.contains("color:blue"));
            assert!(!out.html.contains("sheet.example"));
            assert!(!out.html.contains(r#"id="fluxmail-root""#));
            assert!(!out.html.contains('\u{202e}'));
            assert!(!out.html.contains('\u{2066}'));
        }
    }

    #[test]
    fn stripped_remote_content_leaves_no_placeholder() {
        let out = clean(
            r#"<img src="https://t.example/a.gif" alt="logo">"#,
            Remote::Strip,
        );
        assert_eq!(out.blocked, 0);
        assert!(!out.html.contains("t.example"));
        assert!(!out.html.contains(PLACEHOLDER));
        assert!(out.html.contains("logo"));
    }

    #[test]
    fn rules_match_an_address_a_domain_and_its_subdomains_only() {
        let rules = [
            RemoteContentRule::Sender("bob@mail.example.org".to_owned()),
            RemoteContentRule::Domain("news.example".to_owned()),
        ];
        assert!(allows(&rules, "Bob@Mail.Example.org"));
        assert!(allows(&rules, "Bob <bob@mail.example.org>"));
        assert!(!allows(&rules, "eve@mail.example.org"));
        assert!(allows(&rules, "a@news.example"));
        assert!(allows(&rules, "a@eu.News.example"));
        assert!(!allows(&rules, "a@evilnews.example"));
        assert!(!allows(&rules, "a@example"));
        assert!(!allows(&rules, "no address"));
    }

    #[test]
    fn allowed_remote_content_still_blocks_cleartext_http_and_strips_hidden_controls() {
        let out = clean(
            "<p>Hello\u{202E}gpj.exe\u{E0041}</p>\
             <img src=\"http://insecure.example/a.png\">\
             <img src=\"//proto-rel.example/b.png\">\
             <img src=\"https://safe.example/c.png\">\
             <p style=\"background:url(http://insecure.example/bg.png);color:green\">ok</p>",
            Remote::Allow,
        );
        assert!(!out.html.contains("insecure.example"), "{}", out.html);
        assert!(!out.html.contains("proto-rel.example"), "{}", out.html);
        assert!(
            out.html.contains("https://safe.example/c.png"),
            "{}",
            out.html
        );
        assert!(out.html.contains("color:green"), "{}", out.html);
        assert!(!out.html.contains('\u{202E}'));
        assert!(!out.html.contains('\u{E0041}'));
    }
}
