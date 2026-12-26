//! One HTML part written so that nothing in it reaches past its end.
//!
//! The parts of a message are shown as one page. A part may stop inside an
//! attribute, a comment or a style sheet, and a page that simply goes on with
//! the next part reads that part as the rest of it: the text after
//! `<img src='https://example.org/?` becomes a piece of the URL.

use html5ever::{
    LocalName,
    tokenizer::{
        BufferQueue, StartTag, Tag, Token, TokenSink, TokenSinkResult, Tokenizer, states::RawKind,
    },
};

use crate::compose::quote::escape;

/// How many open elements are searched for the one an end tag closes.
const SEARCHED: usize = 512;

/// `html` with whole tags only, its text escaped, its style sheets unable to
/// open a tag, and every element it opened closed. Comments and what never
/// shows (scripts, frames) are left out.
pub(super) fn closed(html: &str) -> String {
    let mut input = BufferQueue::default();
    input.push_back(html.into());
    let mut tokenizer = Tokenizer::new(Writer::default(), Default::default());
    // The writer treats scripts as raw text and never suspends parsing.
    let result = tokenizer.feed(&mut input);
    debug_assert!(matches!(
        result,
        html5ever::tokenizer::TokenizerResult::Done
    ));
    tokenizer.end();
    let mut writer = tokenizer.sink;
    writer.end_sheet();
    for name in writer.open.iter().rev() {
        writer.out.push_str(&format!("</{name}>"));
    }
    writer.out
}

#[derive(Default)]
struct Writer {
    out: String,
    /// The elements that were opened and not closed, outermost first.
    open: Vec<LocalName>,
    /// The text of the style sheet being read.
    sheet: Option<String>,
    /// Inside an element whose text is left out.
    skipping: bool,
}

impl Writer {
    fn start(&mut self, tag: Tag) -> TokenSinkResult<()> {
        use TokenSinkResult::{Continue, RawData};
        let name = tag.name;
        match name.as_ref() {
            "script" => {
                self.skipping = true;
                return RawData(RawKind::ScriptData);
            }
            "iframe" => {
                self.skipping = true;
                return RawData(RawKind::Rawtext);
            }
            // Their text would be read as raw text again: it is markup here.
            "noscript" | "noembed" | "noframes" | "xmp" | "plaintext" => return Continue,
            other if !is_plain(other) => return Continue,
            _ => {}
        }
        self.out.push_str(&format!("<{name}"));
        for attribute in &tag.attrs {
            let key: &str = &attribute.name.local;
            if is_plain(key) {
                self.out
                    .push_str(&format!(" {key}=\"{}\"", escape(&attribute.value)));
            }
        }
        self.out
            .push_str(if tag.self_closing { " />" } else { ">" });
        match name.as_ref() {
            "area" | "base" | "br" | "col" | "embed" | "hr" | "img" | "input" | "link" | "meta"
            | "param" | "source" | "track" | "wbr" | "html" | "head" | "body" => return Continue,
            // A paragraph ends the one before it, and an end tag without a
            // paragraph makes an empty one.
            "p" => self.forget(&name),
            _ => {}
        }
        let next = match name.as_ref() {
            "title" | "textarea" => RawData(RawKind::Rcdata),
            "style" => {
                self.sheet = Some(String::new());
                RawData(RawKind::Rawtext)
            }
            _ => Continue,
        };
        self.open.push(name);
        next
    }

    fn end(&mut self, name: &LocalName) {
        match name.as_ref() {
            "script" | "iframe" => {
                self.skipping = false;
                return;
            }
            "noscript" | "noembed" | "noframes" | "xmp" | "plaintext" => return,
            "style" => self.end_sheet(),
            other if !is_plain(other) => return,
            _ => {}
        }
        self.forget(name);
        self.out.push_str(&format!("</{name}>"));
    }

    /// Takes the innermost open `name` off the list.
    fn forget(&mut self, name: &LocalName) {
        let from_end = self
            .open
            .iter()
            .rev()
            .take(SEARCHED)
            .position(|open| open == name);
        if let Some(at) = from_end
            .and_then(|back| self.open.len().checked_sub(back))
            .and_then(|after| after.checked_sub(1))
        {
            self.open.remove(at);
        }
    }

    /// Writes the style sheet that was read. It stays unescaped, and inside
    /// an `<svg>` it is markup like any other: no `<` in it may begin a tag.
    fn end_sheet(&mut self) {
        let Some(sheet) = self.sheet.take() else {
            return;
        };
        let sheet = sheet.replace("<!--", " ").replace("-->", " ");
        let mut chars = sheet.chars().peekable();
        while let Some(ch) = chars.next() {
            self.out.push(ch);
            if ch == '<' && chars.peek().copied().is_some_and(begins_tag) {
                self.out.push(' ');
            }
        }
    }
}

/// Whether a `<` before `next` is more than a character of the text.
fn begins_tag(next: char) -> bool {
    next.is_ascii_alphabetic() || matches!(next, '/' | '!' | '?')
}

/// A tag or attribute name that reads the same wherever it stands.
fn is_plain(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':' | b'.'))
}

impl TokenSink for Writer {
    type Handle = ();

    fn process_token(&mut self, token: Token, _: u64) -> TokenSinkResult<()> {
        match token {
            Token::TagToken(tag) if tag.kind == StartTag => return self.start(tag),
            Token::TagToken(tag) => self.end(&tag.name),
            Token::CharacterTokens(_) if self.skipping => {}
            Token::CharacterTokens(text) => match &mut self.sheet {
                Some(sheet) => sheet.push_str(&text),
                None => self.out.push_str(&escape(&text)),
            },
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

#[cfg(test)]
mod tests {
    use super::closed;

    #[test]
    fn a_part_keeps_its_markup_and_ends_what_it_began() {
        for (part, expected) in [
            (
                "<p>a &amp; b<br><img src=\"cid:logo\" alt='x \"y\"'></p>",
                "<p>a &amp; b<br><img src=\"cid:logo\" alt=\"x &quot;y&quot;\"></p>",
            ),
            ("<div><b>open", "<div><b>open</b></div>"),
            ("<p>one<p>two", "<p>one<p>two</p>"),
            ("text<img src='https://a.example/?", "text"),
            ("text<!-- never closed", "text"),
            (
                "<style>p{color:red}@media (width <= 9px){}<!-- a",
                "<style>p{color:red}@media (width <= 9px){}  a</style>",
            ),
            (
                "<svg><style><img src='https://a.example/?</style>",
                "<svg><style>< img src='https://a.example/?</style></svg>",
            ),
            ("a<script>b", "a"),
            ("a<plaintext>b", "ab"),
        ] {
            assert_eq!(closed(part), expected, "{part}");
        }
    }
}
