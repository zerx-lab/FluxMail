//! Sieve's lexical and grammatical layer (RFC 5228 sections 2 and 8): the
//! commands of a script, whatever wrote it. What the commands mean to
//! FluxMail's rules is [`super::read`]'s business.
//!
//! The lexer knows quoted strings, `text:` multi-line strings (dot-stuffed,
//! up to a line of a lone dot), string lists, numbers with their `K`, `M`
//! and `G` quantifiers, tags, identifiers, `#` and `/* */` comments. The
//! parser knows commands with arguments, a test or a block, tests with
//! arguments and test lists (`allof`, `anyof`, `not` and the rest, which
//! are tests like any other), and blocks nested up to [`DEPTH`] deep.
//! Names of commands, tests and tags are folded to lower case.
//!
//! One comment is more than a comment: `# rule "<name>"` right before a
//! top-level command names the rule that command makes. The name is a JSON
//! string; a comment that starts alike and is not one is a plain comment.

use std::iter::Peekable;
use std::str::Chars;
use std::vec::IntoIter;

/// How deep blocks and tests nest at most. A script nested deeper is
/// refused rather than followed down.
const DEPTH: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Word(String),
    Tag(String),
    Number(u64),
    Text(String),
    Punctuation(char),
    /// `# rule "<name>"`: the name, decoded.
    Rule(String),
}

/// The tokens of `source`, whose line breaks are all `\n`; `None` for text
/// that is no Sieve (a stray character, an unterminated string or comment).
fn tokens(source: &str) -> Option<Vec<Token>> {
    let mut chars = source.chars().peekable();
    let mut tokens = Vec::new();
    while let Some(&ch) = chars.peek() {
        match ch {
            ch if ch.is_whitespace() => {
                chars.next();
            }
            '#' => {
                chars.next();
                let line = line(&mut chars);
                if let Some(name) = line.trim().strip_prefix("rule ")
                    && let Ok(name) = serde_json::from_str::<String>(name.trim())
                {
                    tokens.push(Token::Rule(name));
                }
            }
            '/' => {
                chars.next();
                if chars.next()? != '*' {
                    return None;
                }
                loop {
                    if chars.next()? == '*' && chars.next_if_eq(&'/').is_some() {
                        break;
                    }
                }
            }
            '"' => {
                chars.next();
                let mut text = String::new();
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => text.push(chars.next()?),
                        next => text.push(next),
                    }
                }
                tokens.push(Token::Text(text));
            }
            ':' => {
                chars.next();
                let word = word(&mut chars);
                if word.is_empty() {
                    return None;
                }
                tokens.push(Token::Tag(word.to_ascii_lowercase()));
            }
            '0'..='9' => {
                let mut digits = String::new();
                while let Some(digit) = chars.next_if(char::is_ascii_digit) {
                    digits.push(digit);
                }
                let unit: u64 = match chars.peek() {
                    Some('K' | 'k') => 1 << 10,
                    Some('M' | 'm') => 1 << 20,
                    Some('G' | 'g') => 1 << 30,
                    _ => 1,
                };
                if unit != 1 {
                    chars.next();
                }
                tokens.push(Token::Number(
                    digits.parse::<u64>().ok()?.checked_mul(unit)?,
                ));
            }
            '{' | '}' | '(' | ')' | ',' | ';' | '[' | ']' => {
                chars.next();
                tokens.push(Token::Punctuation(ch));
            }
            ch if ch.is_ascii_alphabetic() || ch == '_' => {
                let word = word(&mut chars);
                if word.eq_ignore_ascii_case("text") && chars.next_if_eq(&':').is_some() {
                    tokens.push(Token::Text(multiline(&mut chars)?));
                } else {
                    tokens.push(Token::Word(word.to_ascii_lowercase()));
                }
            }
            _ => return None,
        }
    }
    Some(tokens)
}

fn word(chars: &mut Peekable<Chars<'_>>) -> String {
    let mut word = String::new();
    while let Some(next) = chars.next_if(|next| next.is_ascii_alphanumeric() || *next == '_') {
        word.push(next);
    }
    word
}

/// The rest of the line, without its line break.
fn line(chars: &mut Peekable<Chars<'_>>) -> String {
    let mut line = String::new();
    while let Some(next) = chars.next_if(|next| *next != '\n') {
        line.push(next);
    }
    line
}

/// What follows `text:`: spaces and a comment up to the end of the line,
/// then lines up to one that is a lone dot. A line that starts with a dot
/// lost one (RFC 5228 section 2.4.2); every line, the last too, ends with
/// a line break.
fn multiline(chars: &mut Peekable<Chars<'_>>) -> Option<String> {
    while chars.next_if(|next| matches!(next, ' ' | '\t')).is_some() {}
    if chars.next_if_eq(&'#').is_some() {
        line(chars);
    }
    chars.next_if_eq(&'\n')?;
    let mut text = String::new();
    loop {
        let line = line(chars);
        chars.next_if_eq(&'\n')?;
        if line == "." {
            return Some(text);
        }
        text.push_str(line.strip_prefix('.').unwrap_or(&line));
        text.push('\n');
    }
}

/// An argument of a command or test.
#[derive(Debug)]
pub(super) enum Arg {
    Tag(String),
    Number(u64),
    /// A string or a string list.
    Strings(Vec<String>),
}

#[derive(Debug)]
pub(super) struct Test {
    pub(super) name: String,
    pub(super) args: Vec<Arg>,
    /// The tests it takes: one for `not`, the list for `allof` and `anyof`.
    pub(super) tests: Vec<Test>,
}

impl Test {
    /// A bare test of that name, like `true` and `false`.
    pub(super) fn is_literal(&self, name: &str) -> bool {
        self.name == name && self.args.is_empty() && self.tests.is_empty()
    }

    pub(super) fn literal(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            args: Vec::new(),
            tests: Vec::new(),
        }
    }

    fn holds(&self, text: &str) -> bool {
        any_holds(&self.args, text) || self.tests.iter().any(|test| test.holds(text))
    }
}

/// Whether a string among `args` holds `text`.
fn any_holds(args: &[Arg], text: &str) -> bool {
    args.iter().any(|arg| {
        matches!(arg, Arg::Strings(strings) if strings.iter().any(|string| string.contains(text)))
    })
}

#[derive(Debug)]
pub(super) struct Command {
    /// The name `# rule "<name>"` gave a top-level command.
    pub(super) rule: Option<String>,
    pub(super) name: String,
    pub(super) args: Vec<Arg>,
    /// What an `if` or `elsif` tests.
    pub(super) test: Option<Test>,
    pub(super) block: Option<Vec<Command>>,
}

impl Command {
    /// Whether a string anywhere in the command, its test or its block holds
    /// `text`.
    pub(super) fn holds(&self, text: &str) -> bool {
        any_holds(&self.args, text)
            || self.test.as_ref().is_some_and(|test| test.holds(text))
            || self.block.iter().flatten().any(|inner| inner.holds(text))
    }
}

/// The commands of the script `source`; `None` when it is not Sieve.
pub(super) fn commands(source: &str) -> Option<Vec<Command>> {
    let text = source.replace("\r\n", "\n");
    Parser {
        tokens: tokens(&text)?.into_iter().peekable(),
    }
    .block(0, false)
}

struct Parser {
    tokens: Peekable<IntoIter<Token>>,
}

impl Parser {
    /// Commands up to the end of the script (`nested` false) or of a block
    /// (`nested` true, whose closing brace is consumed).
    fn block(&mut self, depth: usize, nested: bool) -> Option<Vec<Command>> {
        if depth > DEPTH {
            return None;
        }
        let mut commands = Vec::new();
        let mut rule = None;
        loop {
            match self.tokens.next() {
                None => return (!nested).then_some(commands),
                Some(Token::Punctuation('}')) if nested => return Some(commands),
                Some(Token::Rule(name)) => rule = (!nested).then_some(name),
                Some(Token::Word(name)) => {
                    let args = self.args()?;
                    let test = match self.tokens.peek() {
                        Some(Token::Word(_)) => Some(self.test(depth + 1)?),
                        _ => None,
                    };
                    let block = match self.tokens.next()? {
                        Token::Punctuation(';') => None,
                        Token::Punctuation('{') => Some(self.block(depth + 1, true)?),
                        _ => return None,
                    };
                    commands.push(Command {
                        rule: rule.take(),
                        name,
                        args,
                        test,
                        block,
                    });
                }
                Some(_) => return None,
            }
        }
    }

    fn test(&mut self, depth: usize) -> Option<Test> {
        if depth > DEPTH {
            return None;
        }
        let Some(Token::Word(name)) = self.tokens.next() else {
            return None;
        };
        let args = self.args()?;
        let tests = match self.tokens.peek() {
            Some(Token::Word(_)) => vec![self.test(depth + 1)?],
            Some(Token::Punctuation('(')) => {
                self.tokens.next();
                let mut tests = vec![self.test(depth + 1)?];
                loop {
                    match self.tokens.next()? {
                        Token::Punctuation(',') => tests.push(self.test(depth + 1)?),
                        Token::Punctuation(')') => break,
                        _ => return None,
                    }
                }
                tests
            }
            _ => Vec::new(),
        };
        Some(Test { name, args, tests })
    }

    fn args(&mut self) -> Option<Vec<Arg>> {
        let mut args = Vec::new();
        loop {
            match self.tokens.peek() {
                Some(Token::Tag(_)) => {
                    let Some(Token::Tag(tag)) = self.tokens.next() else {
                        return None;
                    };
                    args.push(Arg::Tag(tag));
                }
                Some(Token::Number(_)) => {
                    let Some(Token::Number(number)) = self.tokens.next() else {
                        return None;
                    };
                    args.push(Arg::Number(number));
                }
                Some(Token::Text(_)) => {
                    let Some(Token::Text(text)) = self.tokens.next() else {
                        return None;
                    };
                    args.push(Arg::Strings(vec![text]));
                }
                Some(Token::Punctuation('[')) => {
                    self.tokens.next();
                    let mut strings = Vec::new();
                    loop {
                        let Some(Token::Text(text)) = self.tokens.next() else {
                            return None;
                        };
                        strings.push(text);
                        match self.tokens.next()? {
                            Token::Punctuation(',') => {}
                            Token::Punctuation(']') => break,
                            _ => return None,
                        }
                    }
                    args.push(Arg::Strings(strings));
                }
                _ => return Some(args),
            }
        }
    }
}
