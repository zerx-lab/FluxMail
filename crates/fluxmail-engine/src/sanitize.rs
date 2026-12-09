//! HTML that comes from the outside, made safe to show: no scripts, event
//! handlers, forms, frames, dangerous links or styles, and no resource that
//! lives on a remote server unless the person allowed it. A remote resource
//! is what lets a sender learn that, when and from where a message was
//! opened.
//!
//! What stays is what a mail reader needs: text, tables, lists, images that
//! are part of the message (`cid:` and small `data:` images), links
//! (`http`, `https`, `mailto`, `tel`) and the inline styles that only change
//! how text and boxes look. `<style>` blocks go: a style sheet cannot be
//! made safe by filtering its declarations one by one.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use ammonia::Builder;
use fluxmail_proto::RemoteContentRule;

/// An image of one transparent pixel: what a blocked image becomes, so the
/// page keeps its layout and loads nothing.
pub(crate) const PLACEHOLDER: &str =
    "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";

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

/// Safe HTML, and how many remote resources were left out of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Clean {
    pub html: String,
    pub blocked: u32,
}

/// `html` made safe, with remote resources handled as `remote` says.
pub(crate) fn clean(html: &str, remote: Remote) -> Clean {
    let counter = Arc::new(AtomicU32::new(0));
    let seen = Arc::clone(&counter);
    let mut builder = Builder::default();
    builder
        .add_tags(["font", "section", "main"])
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
        .add_generic_attributes(["style", "dir"])
        .url_schemes(HashSet::from([
            "http", "https", "mailto", "tel", "cid", "data",
        ]))
        .clean_content_tags(HashSet::from([
            "script", "style", "title", "head", "noscript", "template", "iframe", "object",
            "embed", "textarea", "select", "option", "button",
        ]))
        .filter_style_properties(STYLE_PROPERTIES.iter().copied().collect())
        .attribute_filter(move |element, name, value| {
            attribute(element, name, value, remote, &seen)
        });
    let safe = strip_dangerous_invisible(&builder.clean(html).to_string());
    let mut blocked = counter.load(Ordering::Relaxed);
    if remote == Remote::Block {
        blocked = blocked.saturating_add(remote_style_sheets(html));
    }
    Clean {
        html: safe,
        blocked,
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
fn strip_dangerous_invisible(input: &str) -> String {
    if !input.chars().any(is_dangerous_invisible) {
        return input.to_owned();
    }
    input
        .chars()
        .filter(|&ch| !is_dangerous_invisible(ch))
        .collect()
}

fn is_dangerous_invisible(ch: char) -> bool {
    matches!(
        ch,
        '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{E0000}'..='\u{E007F}'
    )
}

/// What a URL in HTML or CSS points at.
enum Target {
    /// Part of the message: a `cid:` reference or a small embedded image.
    Inline,
    /// A remote HTTPS server.
    RemoteHttps,
    /// An unencrypted HTTP or protocol-relative remote URL; never loaded even
    /// when the sender is allowed, so cleartext HTTP never leaks traffic.
    RemoteInsecure,
    /// Anything else: relative, unknown schemes, scripts.
    Other,
}

fn target(url: &str) -> Target {
    let url = url.trim_matches(|ch: char| ch.is_whitespace() || ch.is_control());
    let head = |prefix: &str| {
        url.get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    };
    if head("cid:") {
        return Target::Inline;
    }
    if head("data:image/") {
        let kind = url.get("data:image/".len()..).unwrap_or_default();
        let kind = kind.split([';', ',']).next().unwrap_or_default();
        return if ["png", "gif", "jpeg", "jpg", "webp", "bmp"]
            .iter()
            .any(|known| kind.eq_ignore_ascii_case(known))
        {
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
    blocked: &AtomicU32,
) -> Option<Cow<'u, str>> {
    match (element, name) {
        ("img", "src") => match target(value) {
            Target::Inline => Some(Cow::Borrowed(value)),
            Target::RemoteHttps => match remote {
                Remote::Allow => Some(Cow::Borrowed(value)),
                Remote::Block => {
                    blocked.fetch_add(1, Ordering::Relaxed);
                    Some(Cow::Borrowed(PLACEHOLDER))
                }
                Remote::Strip => None,
            },
            Target::RemoteInsecure => match remote {
                Remote::Block => {
                    blocked.fetch_add(1, Ordering::Relaxed);
                    Some(Cow::Borrowed(PLACEHOLDER))
                }
                Remote::Allow => Some(Cow::Borrowed(PLACEHOLDER)),
                Remote::Strip => None,
            },
            Target::Other => None,
        },
        ("a" | "area", "href") => {
            let url = value.trim_matches(|ch: char| ch.is_whitespace() || ch.is_control());
            let head = |prefix: &str| {
                url.get(..prefix.len())
                    .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
            };
            (head("http://")
                || head("https://")
                || head("mailto:")
                || head("tel:")
                || head("//")
                || url.starts_with('#'))
            .then_some(Cow::Borrowed(value))
        }
        (_, "background") => match target(value) {
            Target::Inline => Some(Cow::Borrowed(value)),
            Target::RemoteHttps => match remote {
                Remote::Allow => Some(Cow::Borrowed(value)),
                Remote::Block => {
                    blocked.fetch_add(1, Ordering::Relaxed);
                    None
                }
                Remote::Strip => None,
            },
            Target::RemoteInsecure => {
                if remote == Remote::Block {
                    blocked.fetch_add(1, Ordering::Relaxed);
                }
                None
            }
            Target::Other => None,
        },
        (_, "style") => style(value, remote, blocked),
        _ => Some(Cow::Borrowed(value)),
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

/// A `style` attribute without the declarations that load remote content
/// or cannot be read with certainty (CSS escapes can spell anything).
fn style<'u>(value: &'u str, remote: Remote, blocked: &AtomicU32) -> Option<Cow<'u, str>> {
    let mut kept: Vec<&str> = Vec::new();
    let mut changed = false;
    for declaration in declarations(value) {
        if declaration.trim().is_empty() {
            changed = true;
            continue;
        }
        if keep_declaration(declaration, remote, blocked) {
            kept.push(declaration.trim());
        } else {
            changed = true;
        }
    }
    if kept.is_empty() {
        return None;
    }
    if changed {
        Some(Cow::Owned(kept.join(";")))
    } else {
        Some(Cow::Borrowed(value))
    }
}

fn keep_declaration(declaration: &str, remote: Remote, blocked: &AtomicU32) -> bool {
    if declaration.contains('\\') {
        return false;
    }
    let lower = declaration.to_ascii_lowercase();
    if lower.contains("javascript:") || lower.contains("expression(") {
        return false;
    }
    if LOADING_FUNCTIONS
        .iter()
        .any(|function| lower.contains(function))
    {
        if remote == Remote::Block && (lower.contains("http") || lower.contains("//")) {
            blocked.fetch_add(1, Ordering::Relaxed);
        }
        return false;
    }
    let mut rest = lower.as_str();
    let mut any_remote = false;
    let mut any_insecure = false;
    while let Some(at) = rest.find("url(") {
        let after = rest.get(at + "url(".len()..).unwrap_or_default();
        let after = after.trim_start();
        let url = match after.chars().next() {
            Some(quote @ ('"' | '\'')) => after
                .get(1..)
                .unwrap_or_default()
                .split(quote)
                .next()
                .unwrap_or_default(),
            _ => after.split(')').next().unwrap_or_default(),
        };
        match target(url) {
            Target::Inline => {}
            Target::RemoteHttps => any_remote = true,
            Target::RemoteInsecure => {
                any_remote = true;
                any_insecure = true;
            }
            Target::Other => return false,
        }
        rest = after;
    }
    if !any_remote {
        return true;
    }
    match remote {
        Remote::Allow => !any_insecure,
        Remote::Block => {
            blocked.fetch_add(1, Ordering::Relaxed);
            false
        }
        Remote::Strip => false,
    }
}

/// The declarations of a `style` attribute: split at the semicolons that
/// are neither in a string nor in parentheses (`url(data:image/png;base64,
/// ...)`).
fn declarations(style: &str) -> impl Iterator<Item = &str> {
    let mut start = 0;
    let mut depth = 0u32;
    let mut quote: Option<char> = None;
    let mut ends = Vec::new();
    for (at, ch) in style.char_indices() {
        match (quote, ch) {
            (Some(open), _) if ch == open => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(ch),
            (None, '(') => depth = depth.saturating_add(1),
            (None, ')') => depth = depth.saturating_sub(1),
            (None, ';') if depth == 0 => ends.push(at),
            _ => {}
        }
    }
    ends.push(style.len());
    ends.into_iter().filter_map(move |end| {
        let piece = style.get(start..end);
        start = end.saturating_add(1);
        piece
    })
}

/// How many style sheets on remote servers the HTML asks for: `<link
/// rel="stylesheet">` and `@import` or `url()` in `<style>` blocks. They are
/// removed whatever the count says; the count is what a prompt shows.
fn remote_style_sheets(html: &str) -> u32 {
    let lower = html.to_ascii_lowercase();
    let mut count = 0u32;
    let mut rest = lower.as_str();
    while let Some(at) = rest.find("<link") {
        let tag = rest.get(at..).unwrap_or_default();
        let end = tag.find('>').unwrap_or(tag.len());
        let tag = tag.get(..end).unwrap_or_default();
        if tag.contains("stylesheet") && (tag.contains("http") || tag.contains("//")) {
            count = count.saturating_add(1);
        }
        rest = rest.get(at + "<link".len()..).unwrap_or_default();
    }
    let mut rest = lower.as_str();
    while let Some(at) = rest.find("<style") {
        let block = rest.get(at..).unwrap_or_default();
        let end = block.find("</style").unwrap_or(block.len());
        let block = block.get(..end).unwrap_or_default();
        count = count.saturating_add(remote_references(block));
        rest = rest.get(at + end.max("<style".len())..).unwrap_or_default();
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
    "background",
    "background-color",
    "background-image",
    "background-position",
    "background-repeat",
    "background-size",
    "border",
    "border-bottom",
    "border-bottom-color",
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
    "border-top-style",
    "border-top-width",
    "border-width",
    "box-sizing",
    "clear",
    "color",
    "direction",
    "display",
    "float",
    "font",
    "font-family",
    "font-size",
    "font-style",
    "font-variant",
    "font-weight",
    "height",
    "letter-spacing",
    "line-height",
    "list-style",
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
    "opacity",
    "overflow-wrap",
    "padding",
    "padding-bottom",
    "padding-left",
    "padding-right",
    "padding-top",
    "table-layout",
    "text-align",
    "text-decoration",
    "text-indent",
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
        ] {
            assert!(!out.html.contains(gone), "{gone} in {}", out.html);
        }
        assert!(out.html.contains("Hi"));
        assert!(out.html.contains(r#"href="https://ok.example/""#));
        assert_eq!(out.blocked, 0);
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
    fn style_sheets_are_removed_and_the_remote_ones_counted() {
        let out = block(
            r#"<link rel="stylesheet" href="https://t.example/a.css">
<style>@import url(https://t.example/b.css); @import "https://t.example/c.css"; p { background: url(https://t.example/d.png) }</style>
<style>p { color: red }</style><p>Body</p>"#,
        );
        assert_eq!(out.blocked, 4);
        assert!(!out.html.contains("t.example"));
        assert!(!out.html.contains("color: red"));
        assert!(out.html.contains("Body"));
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
