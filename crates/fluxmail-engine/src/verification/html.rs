//! Extract visible text and approximate emphasis from original email HTML.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;

use html5ever::{Attribute, namespace_url, ns, parse_document, tendril::TendrilSink};
use markup5ever_rcdom::{Handle, NodeData, RcDom};

// The caller bounds the input. Bound our recursive walks independently of the
// parser, whose DOM also drops deeply nested nodes iteratively.
const MAX_DEPTH: usize = 96;

pub(super) fn blocks(html: &str, mut emit: impl FnMut(&str, bool)) {
    let dom = parse_document(RcDom::default(), Default::default()).one(html);
    let mut styles = Styles::default();
    styles.collect(&dom.document, MAX_DEPTH);
    let mut lines = Lines {
        text: String::new(),
        emphasis: Vec::new(),
        space: false,
        digit_span: false,
        stopped: false,
        emit: &mut emit,
    };
    styles.render(&dom.document, TextStyle::default(), MAX_DEPTH, &mut lines);
    lines.flush();
}

#[derive(Clone, Copy, Default)]
struct TextStyle {
    size: FontSize,
    prominent: bool,
    pre: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum FontSize {
    Zero,
    #[default]
    Normal,
    Large,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Style {
    hidden: bool,
    font_size: Option<FontSize>,
    prominent: bool,
    block: bool,
    pre: bool,
}

impl Style {
    fn apply(self, target: &mut Self) {
        target.hidden |= self.hidden;
        target.font_size = self.font_size.or(target.font_size);
        target.prominent |= self.prominent;
        target.block |= self.block;
        target.pre |= self.pre;
    }
}

#[derive(Default)]
struct Styles {
    tags: HashMap<Box<str>, Style>,
    classes: HashMap<Box<str>, Style>,
    ids: HashMap<Box<str>, Style>,
}

impl Styles {
    fn collect(&mut self, node: &Handle, depth: usize) {
        if depth == 0 {
            return;
        }
        if let NodeData::Element { name, attrs, .. } = &node.data {
            if name.ns != ns!(html) {
                return;
            }
            match name.local.as_ref() {
                "style" => {
                    if attr(&attrs.borrow(), "media").is_none_or(|media| {
                        let media = media.trim();
                        media.is_empty()
                            || media.eq_ignore_ascii_case("all")
                            || media.eq_ignore_ascii_case("screen")
                    }) {
                        for child in node.children.borrow().iter() {
                            if let NodeData::Text { contents } = &child.data {
                                self.sheet(&contents.borrow());
                            }
                        }
                    }
                    return;
                }
                "blockquote" | "noscript" | "template" => return,
                _ => {}
            }
        }
        for child in node.children.borrow().iter() {
            self.collect(child, depth - 1);
        }
    }

    fn sheet(&mut self, css: &str) {
        let css = without_comments(css);
        for rule in css_parts(css.trim().trim_start_matches("<!--"), CssParts::Rules) {
            let Some((selectors, declarations)) = rule.split_once('{') else {
                continue;
            };
            if selectors.trim_start().starts_with('@') {
                continue;
            }
            let style = declarations_style(declarations);
            if style == Style::default() {
                continue;
            }
            for selector in css_parts(selectors, CssParts::Selectors).map(str::trim) {
                let (map, key) = if let Some(class) = selector.strip_prefix('.') {
                    (&mut self.classes, class)
                } else if let Some(id) = selector.strip_prefix('#') {
                    (&mut self.ids, id)
                } else {
                    (&mut self.tags, selector)
                };
                if !key.is_empty()
                    && key
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                {
                    if let Some(found) = map.get_mut(key) {
                        style.apply(found);
                    } else {
                        map.insert(key.into(), style);
                    }
                }
            }
        }
    }

    fn element(&self, tag: &str, attrs: &[Attribute], inherited: TextStyle) -> Option<Element> {
        if matches!(
            tag,
            "head"
                | "title"
                | "script"
                | "style"
                | "noscript"
                | "template"
                | "blockquote"
                | "iframe"
                | "object"
                | "textarea"
                | "select"
                | "button"
                | "audio"
                | "video"
                | "canvas"
                | "ruby"
                | "rp"
                | "rt"
        ) || attr(attrs, "hidden").is_some()
            || attr(attrs, "aria-hidden").is_some_and(|value| value.eq_ignore_ascii_case("true"))
            || attr(attrs, "type").is_some_and(|value| value.eq_ignore_ascii_case("cite"))
            || attr(attrs, "id").is_some_and(excluded_marker)
        {
            return None;
        }

        let mut style = self.tags.get(tag).copied().unwrap_or_default();
        if let Some(classes) = attr(attrs, "class") {
            for class in classes.split_ascii_whitespace() {
                if excluded_marker(class) {
                    return None;
                }
                if let Some(rule) = self.classes.get(class) {
                    rule.apply(&mut style);
                }
            }
        }
        if let Some(rule) = attr(attrs, "id").and_then(|id| self.ids.get(id)) {
            rule.apply(&mut style);
        }
        if let Some(inline) = attr(attrs, "style") {
            declarations_style(&without_comments(inline)).apply(&mut style);
        }
        if style.hidden {
            return None;
        }

        let heading = matches!(tag, "h1" | "h2" | "h3" | "h4" | "h5" | "h6");
        let legacy_large = tag == "font"
            && attr(attrs, "size").is_some_and(|size| {
                size.trim().parse::<i8>().is_ok_and(|n| n >= 4)
                    || matches!(size.trim(), "+1" | "+2" | "+3")
            });
        Some(Element {
            text: TextStyle {
                size: style.font_size.unwrap_or(inherited.size),
                prominent: inherited.prominent
                    || style.prominent
                    || heading
                    || legacy_large
                    || matches!(tag, "b" | "strong" | "big"),
                pre: inherited.pre || style.pre || tag == "pre",
            },
            block: style.block || heading || block_tag(tag),
        })
    }

    fn render(&self, node: &Handle, inherited: TextStyle, depth: usize, lines: &mut Lines<'_>) {
        if depth == 0 {
            lines.flush();
            return;
        }
        match &node.data {
            NodeData::Text { contents } => lines.push(&contents.borrow(), inherited),
            NodeData::Document => self.children(node, inherited, depth, lines),
            NodeData::Element { name, attrs, .. } if name.ns == ns!(html) => {
                let attrs = attrs.borrow();
                let tag = name.local.as_ref();
                let Some(element) = self.element(tag, &attrs, inherited) else {
                    return;
                };
                if matches!(tag, "br" | "hr") {
                    lines.flush();
                    return;
                }
                if element.block {
                    lines.flush();
                }
                if attr(&attrs, "id").is_some_and(forward_id) {
                    lines.flush();
                    lines.stopped = true;
                }
                if !lines.stopped {
                    if tag == "span"
                        && depth > 1
                        && !element.block
                        && element.text.size != FontSize::Zero
                        && let Some(digit) = span_digit(node)
                    {
                        lines.push_digit_span(digit, element.text);
                    } else if tag != "tr" || !self.digit_row(node, element.text, depth, lines) {
                        self.children(node, element.text, depth, lines);
                    }
                }
                if element.block {
                    lines.flush();
                }
            }
            _ => {}
        }
    }

    fn children(&self, node: &Handle, inherited: TextStyle, depth: usize, lines: &mut Lines<'_>) {
        for child in node.children.borrow().iter() {
            if lines.stopped {
                break;
            }
            self.render(child, inherited, depth - 1, lines);
        }
    }

    /// Concatenate a row only when every visible cell contains one digit.
    fn digit_row(
        &self,
        node: &Handle,
        inherited: TextStyle,
        depth: usize,
        lines: &mut Lines<'_>,
    ) -> bool {
        if depth <= 1 {
            return false;
        }
        for cell in node.children.borrow().iter() {
            let NodeData::Element { name, attrs, .. } = &cell.data else {
                continue;
            };
            if !matches!(name.local.as_ref(), "td" | "th") {
                lines.clear();
                return false;
            }
            let attrs = attrs.borrow();
            let Some(element) = self.element(&name.local, &attrs, inherited) else {
                continue;
            };
            let mut digit = None;
            if attr(&attrs, "id").is_some_and(forward_id)
                || !self.cell_digit(cell, element.text, depth - 1, &mut digit)
            {
                lines.clear();
                return false;
            }
            let Some((ch, prominent)) = digit else {
                lines.clear();
                return false;
            };
            lines.push_char(ch, prominent);
        }
        lines.flush();
        true
    }

    fn cell_digit(
        &self,
        node: &Handle,
        inherited: TextStyle,
        depth: usize,
        digit: &mut Option<(char, bool)>,
    ) -> bool {
        depth > 0
            && node
                .children
                .borrow()
                .iter()
                .all(|child| match &child.data {
                    NodeData::Text { contents } if inherited.size != FontSize::Zero => {
                        contents.borrow().trim().chars().all(|ch| {
                            if digit.is_some() || !ch.is_numeric() {
                                return false;
                            }
                            *digit = Some((
                                ch,
                                inherited.prominent || inherited.size == FontSize::Large,
                            ));
                            true
                        })
                    }
                    NodeData::Element { name, attrs, .. } if name.ns == ns!(html) => {
                        let tag = name.local.as_ref();
                        let attrs = attrs.borrow();
                        self.element(tag, &attrs, inherited).is_none_or(|element| {
                            !matches!(tag, "table" | "br" | "hr")
                                && !attr(&attrs, "id").is_some_and(forward_id)
                                && self.cell_digit(child, element.text, depth - 1, digit)
                        })
                    }
                    _ => true,
                })
    }
}

struct Element {
    text: TextStyle,
    block: bool,
}

fn span_digit(node: &Handle) -> Option<char> {
    let children = node.children.borrow();
    let [child] = children.as_slice() else {
        return None;
    };
    let NodeData::Text { contents } = &child.data else {
        return None;
    };
    let contents = contents.borrow();
    let mut chars = contents.chars();
    let digit = chars.next().filter(|ch| ch.is_numeric())?;
    chars.next().is_none().then_some(digit)
}

fn attr<'a>(attrs: &'a [Attribute], name: &str) -> Option<&'a str> {
    attrs.iter().find_map(|attr| {
        (attr.name.ns == ns!() && attr.name.local.as_ref() == name).then_some(attr.value.as_ref())
    })
}

fn block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "address"
            | "article"
            | "aside"
            | "caption"
            | "center"
            | "dd"
            | "details"
            | "dialog"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "header"
            | "legend"
            | "li"
            | "main"
            | "menu"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "summary"
            | "table"
            | "tbody"
            | "td"
            | "tfoot"
            | "th"
            | "thead"
            | "tr"
            | "ul"
    )
}

fn excluded_marker(value: &str) -> bool {
    [
        "d-none",
        "hide",
        "hidden",
        "preheader",
        "sr-only",
        "visually-hidden",
        "gmail_quote",
        "gmail_signature",
        "gmail_extra",
        "yahoo_quoted",
        "moz-cite-prefix",
        "moz-signature",
        "protonmail_quote",
        "protonmail_signature_block",
        "apple-mail-signature",
        "signature",
    ]
    .iter()
    .any(|marker| value.eq_ignore_ascii_case(marker))
}

fn forward_id(value: &str) -> bool {
    value.eq_ignore_ascii_case("divRplyFwdMsg") || value.eq_ignore_ascii_case("replyForwardMsg")
}

struct Lines<'a> {
    text: String,
    emphasis: Vec<Range<usize>>,
    space: bool,
    digit_span: bool,
    stopped: bool,
    emit: &'a mut dyn FnMut(&str, bool),
}

impl Lines<'_> {
    fn push(&mut self, text: &str, style: TextStyle) {
        if style.size == FontSize::Zero {
            return;
        }
        for ch in text.chars() {
            if style.pre && ch == '\n' {
                self.flush();
                if self.stopped {
                    break;
                }
            } else if ch.is_ascii_whitespace() {
                self.space = !self.text.is_empty();
            } else {
                self.push_char(ch, style.prominent || style.size == FontSize::Large);
                self.digit_span = false;
            }
        }
    }

    fn push_digit_span(&mut self, digit: char, style: TextStyle) {
        // Ignore layout whitespace between single-digit spans. Retain it
        // around prose or whole codes.
        if self.digit_span {
            self.space = false;
        }
        self.push_char(digit, style.prominent || style.size == FontSize::Large);
        self.digit_span = true;
    }

    fn push_char(&mut self, ch: char, prominent: bool) {
        if self.space {
            self.text.push(' ');
            self.space = false;
        }
        let start = self.text.len();
        self.text.push(ch);
        if prominent && !ch.is_whitespace() {
            let end = self.text.len();
            if let Some(last) = self.emphasis.last_mut()
                && last.end == start
            {
                last.end = end;
            } else {
                self.emphasis.push(start..end);
            }
        }
    }

    fn clear(&mut self) {
        self.text.clear();
        self.emphasis.clear();
        self.space = false;
        self.digit_span = false;
    }

    fn flush(&mut self) {
        let line = self.text.trim();
        if !self.stopped && !line.is_empty() {
            if history_start(line) {
                self.stopped = true;
            } else if !line.starts_with('>') {
                emit_without_urls(&self.text, &self.emphasis, self.emit);
            }
        }
        self.clear();
    }
}

fn history_start(line: &str) -> bool {
    if line == "--" {
        return true;
    }
    let banner = line
        .trim_matches(|ch: char| matches!(ch, '-' | '–' | '—' | ':' | '：') || ch.is_whitespace());
    [
        "forwarded message",
        "forwarded",
        "begin forwarded message",
        "original message",
        "转发邮件",
        "原始邮件",
    ]
    .iter()
    .any(|phrase| banner.eq_ignore_ascii_case(phrase))
        || (line
            .get(..3)
            .is_some_and(|start| start.eq_ignore_ascii_case("on "))
            && line
                .get(line.len().saturating_sub(7)..)
                .is_some_and(|end| end.eq_ignore_ascii_case(" wrote:")))
}

fn emit_without_urls(line: &str, emphasis: &[Range<usize>], emit: &mut dyn FnMut(&str, bool)) {
    let mut emphasis = emphasis.iter().peekable();
    let mut emit_range = |start, end| {
        let visible = line.get(start..end).unwrap_or_default().trim();
        if !visible.is_empty() {
            while emphasis.peek().is_some_and(|range| range.end <= start) {
                _ = emphasis.next();
            }
            let prominent = emphasis.peek().is_some_and(|range| range.start < end);
            emit(visible, prominent);
        }
    };
    let mut start = 0;
    let mut end = 0;
    for word in line.split_inclusive(char::is_whitespace) {
        if url_word(word.trim_end()) {
            emit_range(start, end);
            start = end + word.len();
        }
        end += word.len();
    }
    emit_range(start, end);
}

fn url_word(word: &str) -> bool {
    let word = word.trim_start_matches(|ch: char| !ch.is_alphanumeric() && ch != '/');
    [
        "http://", "https://", "ftp://", "mailto:", "tel:", "www.", "//", "data:",
    ]
    .iter()
    .any(|prefix| {
        word.get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    }) || word
        .split_once('@')
        .is_some_and(|(_, domain)| domain.contains('.'))
}

fn declarations_style(css: &str) -> Style {
    let mut style = Style::default();
    let mut short = false;
    let mut overflow_hidden = false;
    for declaration in css_parts(css, CssParts::Declarations) {
        let Some((key, value)) = declaration.split_once(':') else {
            continue;
        };
        let value = value.split('!').next().unwrap_or_default().trim();
        let key = ascii_lower(key.trim());
        let value = ascii_lower(value);
        match key.as_ref() {
            "display" => {
                style.hidden |= value == "none";
                style.block |= matches!(
                    value.as_ref(),
                    "block" | "flex" | "grid" | "list-item" | "table" | "table-row" | "table-cell"
                );
            }
            "visibility" => style.hidden |= matches!(value.as_ref(), "hidden" | "collapse"),
            "mso-hide" => style.hidden |= value == "all",
            "content-visibility" => style.hidden |= value == "hidden",
            "opacity" => style.hidden |= zero(&value),
            "color" => style.hidden |= value == "transparent",
            "font-size" => {
                style.font_size = if zero(&value) {
                    Some(FontSize::Zero)
                } else if matches!(
                    value.as_ref(),
                    "large" | "x-large" | "xx-large" | "xxx-large" | "larger"
                ) || at_least(&value, 20.0, 1.25)
                {
                    Some(FontSize::Large)
                } else {
                    Some(FontSize::Normal)
                };
            }
            "font-weight" => {
                style.prominent |= matches!(value.as_ref(), "bold" | "bolder")
                    || value.parse::<u16>().is_ok_and(|weight| weight >= 600)
            }
            "letter-spacing" => style.prominent |= at_least(&value, 2.0, 0.12),
            "white-space" => {
                style.pre |= matches!(
                    value.as_ref(),
                    "pre" | "pre-wrap" | "pre-line" | "break-spaces"
                )
            }
            "height" | "max-height" => short |= zero(&value),
            "overflow" | "overflow-y" => {
                overflow_hidden |= matches!(value.as_ref(), "hidden" | "clip")
            }
            _ => {}
        }
    }
    style.hidden |= short && overflow_hidden;
    style
}

fn zero(value: &str) -> bool {
    let value = value.trim_end_matches(|ch: char| ch.is_ascii_alphabetic() || ch == '%');
    value.parse::<f32>() == Ok(0.0)
}

fn at_least(value: &str, pixels: f32, ems: f32) -> bool {
    [
        ("px", pixels),
        ("pt", pixels * 0.75),
        ("rem", ems),
        ("em", ems),
        ("%", ems * 100.0),
    ]
    .into_iter()
    .any(|(unit, threshold)| {
        value
            .strip_suffix(unit)
            .and_then(|num| num.parse::<f32>().ok())
            .is_some_and(|num| num >= threshold)
    })
}

fn ascii_lower(value: &str) -> Cow<'_, str> {
    if value.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(value.to_ascii_lowercase())
    } else {
        Cow::Borrowed(value)
    }
}

/// Discard CSS comments outside strings so they cannot masquerade as rules.
fn without_comments(css: &str) -> Cow<'_, str> {
    if !css.contains("/*") {
        return Cow::Borrowed(css);
    }
    let mut out = String::new();
    let mut start = 0;
    let mut chars = css.char_indices().peekable();
    let mut quote = None;
    while let Some((at, ch)) = chars.next() {
        if ch == '\\' {
            _ = chars.next();
        } else if let Some(open) = quote {
            if ch == open {
                quote = None;
            }
        } else if matches!(ch, '\'' | '"') {
            quote = Some(ch);
        } else if ch == '/' && chars.next_if(|&(_, ch)| ch == '*').is_some() {
            out.push_str(css.get(start..at).unwrap_or_default());
            out.push(' ');
            start = css.len();
            while let Some((_, ch)) = chars.next() {
                if ch == '*'
                    && let Some((end, _)) = chars.next_if(|&(_, ch)| ch == '/')
                {
                    start = end + 1;
                    break;
                }
            }
        }
    }
    if start == 0 {
        return Cow::Borrowed(css);
    }
    out.push_str(css.get(start..).unwrap_or_default());
    Cow::Owned(out)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CssParts {
    Rules,
    Declarations,
    Selectors,
}

/// Yield top-level CSS pieces. A quoted string or URL can contain separators.
/// At-rules are yielded whole and ignored by the caller.
fn css_parts(css: &str, parts: CssParts) -> impl Iterator<Item = &str> {
    let mut chars = css.char_indices();
    let mut start = 0;
    let mut quote = None;
    let mut group = 0_usize;
    let mut braces = 0_usize;
    std::iter::from_fn(move || {
        while let Some((at, ch)) = chars.next() {
            if ch == '\\' {
                _ = chars.next();
                continue;
            }
            if let Some(open) = quote {
                if ch == open {
                    quote = None;
                }
                continue;
            }
            let end = match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    false
                }
                '(' | '[' => {
                    group += 1;
                    false
                }
                ')' | ']' => {
                    group = group.saturating_sub(1);
                    false
                }
                '{' if group == 0 => {
                    braces += 1;
                    false
                }
                '}' if group == 0 => {
                    braces = braces.saturating_sub(1);
                    parts == CssParts::Rules && braces == 0
                }
                ';' if parts != CssParts::Selectors => group == 0 && braces == 0,
                ',' if parts == CssParts::Selectors => group == 0 && braces == 0,
                _ => false,
            };
            if end {
                let part = css.get(start..at);
                start = at + 1;
                return part;
            }
        }
        if parts == CssParts::Rules || start == css.len() {
            return None;
        }
        let tail = css.get(start..);
        start = css.len();
        tail
    })
}

#[cfg(test)]
mod tests {
    use super::blocks;

    fn extract(html: &str) -> Vec<(String, bool)> {
        let mut result = Vec::new();
        blocks(html, |line, prominent| {
            result.push((line.to_owned(), prominent))
        });
        result
    }

    #[test]
    fn renders_visible_html_lines_and_keeps_unicode() {
        let html = "<p>您的验证码&nbsp;<span>１</span>\n <span>٢</span> <span>3</span></p>\
                    <p><span>123456</span> <span>789012</span></p>\
                    <div>Next<br><span style='display:block'>Another</span>Line &amp; entities</div>\
                    <pre>preserved\nnew line</pre>";
        assert_eq!(
            extract(html),
            [
                ("您的验证码\u{a0}１٢3".into(), false),
                ("123456 789012".into(), false),
                ("Next".into(), false),
                ("Another".into(), false),
                ("Line & entities".into(), false),
                ("preserved".into(), false),
                ("new line".into(), false),
            ]
        );
    }

    #[test]
    fn excludes_hidden_styles_quoted_history_and_signatures() {
        let html = "<style>/* .kept {display:none} */ .omitted, #private { DISPLAY: NONE !important }\
                    @media print { .kept {display:none} } .spaced {letter-spacing: .25em}\
                    [data-label='a,.kept,b'] {display:none}</style>\
                    <p hidden='false'>101010</p><p class='omitted'>121212</p><p id='private'>123123</p>\
                    <p style='max-height:0; overflow:hidden'>222222</p><p aria-hidden='true'>232323</p>\
                    <p class='preheader'>252525</p><p style='opacity: 0.0'>262626</p>\
                    <script>333333</script><noscript>555555</noscript><blockquote>345345</blockquote>\
                    <div class='gmail_signature'>565656</div><div class='yahoo_quoted'>666666</div>\
                    <p class='kept' style='font-family: \"name; display:none\"'>Code</p>\
                    <p class='spaced'>787878</p><p>---------- Forwarded message ----------</p>\
                    <p>999999</p>";
        assert_eq!(
            extract(html),
            [("Code".into(), false), ("787878".into(), true)]
        );
    }

    #[test]
    fn joins_only_rows_of_single_digits_and_keeps_prominence() {
        let html = "<table><tr><td><div><b>０</b></div></td><td>１</td><td>2</td>\
                    <td hidden>9</td><td>٣</td></tr>\
                    <tr><th>Item</th><td>1</td><td>2</td></tr>\
                    <tr><td>345</td><td>678</td></tr></table>\
                    <div style='font-size:0'>omitted<span style='font-size:24px'>101010</span></div>\
                    <h3>Heading</h3><p>Normal</p>";
        assert_eq!(
            extract(html),
            [
                ("０１2٣".into(), true),
                ("Item".into(), false),
                ("1".into(), false),
                ("2".into(), false),
                ("345".into(), false),
                ("678".into(), false),
                ("101010".into(), true),
                ("Heading".into(), true),
                ("Normal".into(), false),
            ]
        );
    }

    #[test]
    fn ignores_visible_urls_and_link_targets_while_keeping_labels() {
        let html = "<p>Visit <a href='https://example.com/101010'><b>https://example.com/101010</b></a> \
                    or <a href='https://example.com/202020'><b>enter the code</b></a>.</p>\
                    <p>www.example.com/303030 support404040@example.com</p>\
                    <div>-- <br>505050</div>";
        assert_eq!(
            extract(html),
            [("Visit".into(), false), ("or enter the code.".into(), true)]
        );
    }

    #[test]
    fn bounds_depth_and_resumes_at_later_siblings() {
        let html = format!(
            "{}111111{}<p>222222</p>",
            "<div>".repeat(300),
            "</div>".repeat(300)
        );
        assert_eq!(extract(&html), [("222222".into(), false)]);
    }
}
