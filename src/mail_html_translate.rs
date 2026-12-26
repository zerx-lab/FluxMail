//! Layout-preserving HTML translation planner and rehydrator.
//!
//! Works like browser webpage translation: extracts translatable prose blocks
//! from sanitized email HTML while keeping every structural container, CSS
//! style, image, table, and attribute intact. Balanced inline formatting tags
//! (`<strong>`, `<a>`, `<span>`, `<em>`, …) inside a sentence are replaced with
//! lightweight indexed placeholders (`<b id="0">`, `<a id="1">`, …) so the
//! translation provider sees the full sentence context and places inline
//! emphasis/links at the natural grammatical position in the target language.
//!
//! During rehydration, only known placeholder IDs map back to their exact
//! original sanitized tags; all translated text is HTML-escaped and any
//! unclosed inline placeholder is closed automatically so an untrusted
//! provider can never inject markup or break the DOM.

/// A compiled plan for translating one sanitized HTML body without losing its
/// layout or styling.
#[derive(Debug, Clone)]
pub(crate) struct HtmlTranslationPlan {
    parts: Vec<PlanPart>,
    segments: Vec<String>,
}

#[derive(Debug, Clone)]
enum PlanPart {
    Verbatim(String),
    Segment {
        index: usize,
        leading_ws: String,
        trailing_ws: String,
        slots: Vec<InlineSlot>,
    },
}

#[derive(Debug, Clone)]
struct InlineSlot {
    open_tag: String,
    close_tag: String,
    placeholder: &'static str,
}

#[derive(Debug, Clone)]
enum Token {
    Raw(String),
    InlineOpen { raw: String, name: String },
    InlineClose { raw: String, name: String },
    Text(String),
}

impl HtmlTranslationPlan {
    /// Parses sanitized HTML into verbatim structural parts and a list of
    /// translatable segments ready for `TranslationRequest::texts`.
    ///
    /// Preformatted text is taken for code and kept, unless the message has
    /// no other prose: then its lines are the message.
    pub(crate) fn parse(html: &str) -> Self {
        let plan = Self::from_tokens(tokenize(html, false));
        if plan.segments.is_empty() {
            Self::from_tokens(tokenize(html, true))
        } else {
            plan
        }
    }

    fn from_tokens(tokens: Vec<Token>) -> Self {
        let mut parts = Vec::new();
        let mut segments = Vec::new();
        let mut run = Vec::new();

        for token in tokens {
            match token {
                Token::Raw(raw) => {
                    flush_run(&mut run, &mut parts, &mut segments);
                    push_verbatim(&mut parts, raw);
                }
                other => run.push(other),
            }
        }
        flush_run(&mut run, &mut parts, &mut segments);

        Self { parts, segments }
    }

    /// Move the prose into the translation request. The layout is rebuilt
    /// from the currently authorized HTML when displaying the response.
    pub(crate) fn into_segments(self) -> Vec<String> {
        self.segments
    }

    /// Splices `translated` (1-to-1 with [`Self::into_segments`]) back into the
    /// original HTML layout.
    pub(crate) fn apply(&self, translated: &[String]) -> String {
        let mut out = String::new();
        for part in &self.parts {
            match part {
                PlanPart::Verbatim(raw) => out.push_str(raw),
                PlanPart::Segment {
                    index,
                    leading_ws,
                    trailing_ws,
                    slots,
                } => {
                    out.push_str(leading_ws);
                    let text = translated
                        .get(*index)
                        .or_else(|| self.segments.get(*index))
                        .map(String::as_str)
                        .unwrap_or_default();
                    if slots.is_empty() {
                        out.push_str(&escape_html(text));
                    } else {
                        out.push_str(&rehydrate_with_slots(text, slots));
                    }
                    out.push_str(trailing_ws);
                }
            }
        }
        out
    }
}

fn push_verbatim(parts: &mut Vec<PlanPart>, text: String) {
    if text.is_empty() {
        return;
    }
    if let Some(PlanPart::Verbatim(last)) = parts.last_mut() {
        last.push_str(&text);
    } else {
        parts.push(PlanPart::Verbatim(text));
    }
}

/// Pushes text as a token, or line by line with the breaks kept as they are.
fn push_text(tokens: &mut Vec<Token>, text: &str, by_line: bool) {
    if !by_line {
        tokens.push(Token::Text(text.to_owned()));
        return;
    }
    for line in text.split_inclusive('\n') {
        let prose = line.trim_end_matches(['\r', '\n']);
        if !prose.is_empty() {
            tokens.push(Token::Text(prose.to_owned()));
        }
        if let Some(end) = line.get(prose.len()..)
            && !end.is_empty()
        {
            tokens.push(Token::Raw(end.to_owned()));
        }
    }
}

/// The tokens of `html`. With `pre_lines`, the lines of preformatted text are
/// prose of their own; without it such text is kept whole.
fn tokenize(html: &str, pre_lines: bool) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut in_pre = false;
    let bytes = html.as_bytes();
    let mut pos = 0usize;
    let mut skip_tag: Option<String> = None;

    while pos < bytes.len() {
        let rest = html.get(pos..).unwrap_or_default();

        if let Some(skipping) = &skip_tag {
            if let Some(end_offset) = find_closing_tag_end(rest, skipping) {
                if let Some(chunk) = rest.get(..end_offset) {
                    tokens.push(Token::Raw(chunk.to_owned()));
                }
                pos = pos.saturating_add(end_offset);
                skip_tag = None;
            } else {
                tokens.push(Token::Raw(rest.to_owned()));
                break;
            }
            continue;
        }

        let Some(lt_rel) = rest.find('<') else {
            if !rest.is_empty() {
                push_text(&mut tokens, rest, in_pre);
            }
            break;
        };

        if lt_rel > 0
            && let Some(text) = rest.get(..lt_rel)
        {
            push_text(&mut tokens, text, in_pre);
        }
        pos = pos.saturating_add(lt_rel);
        let tag_rest = html.get(pos..).unwrap_or_default();

        // HTML comment `<!-- ... -->`
        if tag_rest.starts_with("<!--") {
            let end_len = tag_rest
                .find("-->")
                .map_or(tag_rest.len(), |idx| idx.saturating_add(3));
            if let Some(comment) = tag_rest.get(..end_len) {
                tokens.push(Token::Raw(comment.to_owned()));
            }
            pos = pos.saturating_add(end_len);
            continue;
        }

        let Some(gt_rel) = find_tag_close(tag_rest) else {
            tokens.push(Token::Text(tag_rest.to_owned()));
            break;
        };
        let tag_len = gt_rel.saturating_add(1);
        let raw_tag = tag_rest.get(..tag_len).unwrap_or_default();
        pos = pos.saturating_add(tag_len);

        let inner = raw_tag
            .strip_prefix('<')
            .and_then(|s| s.strip_suffix('>'))
            .unwrap_or_default()
            .trim();

        if inner.starts_with('!') || inner.starts_with('?') {
            tokens.push(Token::Raw(raw_tag.to_owned()));
            continue;
        }

        let is_closing = inner.starts_with('/');
        let is_self_closing = !is_closing && inner.ends_with('/');
        let name = inner
            .trim_start_matches('/')
            .split(|c: char| c.is_ascii_whitespace() || c == '/')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();

        if name.is_empty() {
            tokens.push(Token::Raw(raw_tag.to_owned()));
            continue;
        }

        if pre_lines && name == "pre" {
            in_pre = !is_closing;
            tokens.push(Token::Raw(raw_tag.to_owned()));
            continue;
        }

        if !is_closing && !is_self_closing && is_skip_container(&name) {
            tokens.push(Token::Raw(raw_tag.to_owned()));
            skip_tag = Some(name);
            continue;
        }

        if !is_self_closing && is_inline_tag(&name) {
            if is_closing {
                tokens.push(Token::InlineClose {
                    raw: raw_tag.to_owned(),
                    name,
                });
            } else {
                tokens.push(Token::InlineOpen {
                    raw: raw_tag.to_owned(),
                    name,
                });
            }
        } else {
            tokens.push(Token::Raw(raw_tag.to_owned()));
        }
    }

    tokens
}

/// Finds the closing `>` of a tag while ignoring `>` inside quoted attributes.
fn find_tag_close(tag_start: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (idx, b) in tag_start.bytes().enumerate() {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(idx),
            None => {}
        }
    }
    None
}

/// Finds the byte offset right after the matching `</name>` closing tag.
fn find_closing_tag_end(rest: &str, name: &str) -> Option<usize> {
    let mut search_from = 0usize;
    while let Some(slice) = rest.get(search_from..) {
        let lt_rel = slice.find("</")?;
        let candidate_start = search_from.saturating_add(lt_rel);
        let candidate = rest.get(candidate_start..)?;
        let gt_rel = candidate.find('>')?;
        let inner = candidate.get(2..gt_rel)?.trim();
        let tag_name = inner
            .split(|c: char| c.is_ascii_whitespace() || c == '/')
            .next()
            .unwrap_or_default();
        if tag_name.eq_ignore_ascii_case(name) {
            return Some(candidate_start.saturating_add(gt_rel).saturating_add(1));
        }
        search_from = candidate_start.saturating_add(2);
    }
    None
}

fn is_skip_container(name: &str) -> bool {
    matches!(
        name,
        "style" | "script" | "svg" | "title" | "head" | "pre" | "code" | "kbd" | "samp" | "var"
    )
}

fn is_inline_tag(name: &str) -> bool {
    matches!(
        name,
        "a" | "abbr"
            | "b"
            | "bdi"
            | "bdo"
            | "cite"
            | "del"
            | "dfn"
            | "em"
            | "font"
            | "i"
            | "ins"
            | "mark"
            | "q"
            | "s"
            | "small"
            | "span"
            | "strike"
            | "strong"
            | "sub"
            | "sup"
            | "time"
            | "u"
    )
}

fn placeholder_tag_for(name: &str) -> &'static str {
    match name {
        "a" => "a",
        "b" | "strong" | "em" | "i" | "u" => "b",
        _ => "span",
    }
}

/// Flushes a contiguous run of `Text`, `InlineOpen`, and `InlineClose` tokens.
fn flush_run(run: &mut Vec<Token>, parts: &mut Vec<PlanPart>, segments: &mut Vec<String>) {
    if run.is_empty() {
        return;
    }
    let tokens = std::mem::take(run);
    process_slice(&tokens, parts, segments);
}

fn process_slice(tokens: &[Token], parts: &mut Vec<PlanPart>, segments: &mut Vec<String>) {
    if tokens.is_empty() {
        return;
    }

    // Strip any outer whitespace text and single wrapping balanced inline tag
    // pairs (for example `<a href="...">View build details</a>` -> keeps the
    // `<a>` wrapper verbatim and sends only `"View build details"`).
    let mut start = 0usize;
    let mut end = tokens.len();
    let mut trailing_verbatim: Vec<String> = Vec::new();

    loop {
        // Emit leading whitespace-only Text tokens verbatim.
        while start < end
            && let Some(Token::Text(t)) = tokens.get(start)
            && t.trim().is_empty()
        {
            push_verbatim(parts, t.clone());
            start += 1;
        }
        // Hold trailing whitespace-only Text tokens verbatim.
        while start < end
            && let Some(Token::Text(t)) = tokens.get(end - 1)
            && t.trim().is_empty()
        {
            trailing_verbatim.push(t.clone());
            end -= 1;
        }

        // Peel a single outer inline pair wrapping the entire remaining slice.
        if end.saturating_sub(start) >= 2
            && let (
                Some(Token::InlineOpen {
                    raw: open_raw,
                    name: open_name,
                }),
                Some(Token::InlineClose {
                    raw: close_raw,
                    name: close_name,
                }),
            ) = (tokens.get(start), tokens.get(end - 1))
            && open_name == close_name
            && inner_slice_is_balanced(tokens.get(start + 1..end - 1).unwrap_or_default())
        {
            push_verbatim(parts, open_raw.clone());
            trailing_verbatim.push(close_raw.clone());
            start += 1;
            end -= 1;
            continue;
        }
        break;
    }

    let core = tokens.get(start..end).unwrap_or_default();
    if !core.is_empty() {
        if let Some(matches) = match_balanced_inline_pairs(core) {
            emit_balanced_run(core, &matches, parts, segments);
        } else {
            // Unbalanced inline tags (e.g. an `<a>` spanning across a block
            // boundary): fall back to translating each individual text token
            // safely while keeping every inline tag verbatim.
            for token in core {
                match token {
                    Token::Text(text) => emit_plain_text_token(text, parts, segments),
                    Token::Raw(raw)
                    | Token::InlineOpen { raw, .. }
                    | Token::InlineClose { raw, .. } => push_verbatim(parts, raw.clone()),
                }
            }
        }
    }

    for raw in trailing_verbatim.into_iter().rev() {
        push_verbatim(parts, raw);
    }
}

fn inner_slice_is_balanced(tokens: &[Token]) -> bool {
    match_balanced_inline_pairs(tokens).is_some()
}

/// If all `InlineOpen`/`InlineClose` tags in `tokens` are properly balanced,
/// returns for each open token index its matching close token index.
fn match_balanced_inline_pairs(tokens: &[Token]) -> Option<Vec<Option<usize>>> {
    let mut pairs = vec![None; tokens.len()];
    let mut stack: Vec<(usize, &str)> = Vec::new();
    for (idx, token) in tokens.iter().enumerate() {
        match token {
            Token::InlineOpen { name, .. } => stack.push((idx, name.as_str())),
            Token::InlineClose { name, .. } => {
                let (open_idx, open_name) = stack.pop()?;
                if open_name != name.as_str() {
                    return None;
                }
                if let Some(slot) = pairs.get_mut(open_idx) {
                    *slot = Some(idx);
                }
            }
            Token::Text(_) | Token::Raw(_) => {}
        }
    }
    stack.is_empty().then_some(pairs)
}

fn emit_plain_text_token(raw_text: &str, parts: &mut Vec<PlanPart>, segments: &mut Vec<String>) {
    let (leading_ws, trimmed, trailing_ws) = split_outer_whitespace(raw_text);
    let decoded = decode_html_entities(trimmed);
    if !is_translatable_prose(&decoded) {
        push_verbatim(parts, raw_text.to_owned());
        return;
    }
    let index = segments.len();
    segments.push(decoded);
    parts.push(PlanPart::Segment {
        index,
        leading_ws: leading_ws.to_owned(),
        trailing_ws: trailing_ws.to_owned(),
        slots: Vec::new(),
    });
}

fn emit_balanced_run(
    tokens: &[Token],
    pairs: &[Option<usize>],
    parts: &mut Vec<PlanPart>,
    segments: &mut Vec<String>,
) {
    // Check if the visible plain text of this run is actually translatable prose.
    let mut plain = String::new();
    for token in tokens {
        if let Token::Text(text) = token {
            plain.push_str(&decode_html_entities(text));
        }
    }
    if !is_translatable_prose(plain.trim()) {
        for token in tokens {
            match token {
                Token::Text(raw)
                | Token::Raw(raw)
                | Token::InlineOpen { raw, .. }
                | Token::InlineClose { raw, .. } => push_verbatim(parts, raw.clone()),
            }
        }
        return;
    }

    // Fast path: single plain text token with no inline formatting tags.
    if tokens.len() == 1
        && let Some(Token::Text(text)) = tokens.first()
    {
        emit_plain_text_token(text, parts, segments);
        return;
    }

    // Extract outer whitespace from first/last tokens if they are Text.
    let mut leading_ws = String::new();
    let mut trailing_ws = String::new();
    let mut slots: Vec<InlineSlot> = Vec::new();
    let mut close_slot_by_idx: Vec<Option<usize>> = vec![None; tokens.len()];
    let mut segment = String::new();

    for (idx, token) in tokens.iter().enumerate() {
        match token {
            Token::InlineOpen { raw, name } => {
                let Some(close_idx) = pairs.get(idx).copied().flatten() else {
                    continue;
                };
                let close_raw = match tokens.get(close_idx) {
                    Some(Token::InlineClose { raw, .. }) => raw.clone(),
                    _ => format!("</{name}>"),
                };
                let slot_id = slots.len();
                let placeholder = placeholder_tag_for(name);
                slots.push(InlineSlot {
                    open_tag: raw.clone(),
                    close_tag: close_raw,
                    placeholder,
                });
                if let Some(entry) = close_slot_by_idx.get_mut(close_idx) {
                    *entry = Some(slot_id);
                }
                segment.push_str(&format!(r#"<{placeholder} id="{slot_id}">"#));
            }
            Token::InlineClose { .. } => {
                if let Some(slot_id) = close_slot_by_idx.get(idx).copied().flatten()
                    && let Some(slot) = slots.get(slot_id)
                {
                    segment.push_str(&format!("</{}>", slot.placeholder));
                }
            }
            Token::Text(text) => {
                let mut slice = text.as_str();
                if idx == 0 {
                    let (lead, rest) = split_leading_ws(slice);
                    leading_ws.push_str(lead);
                    slice = rest;
                }
                if idx + 1 == tokens.len() {
                    let (rest, trail) = split_trailing_ws(slice);
                    trailing_ws.push_str(trail);
                    slice = rest;
                }
                let decoded = decode_html_entities(slice);
                // Escape `<`, `>`, `&` in prose text when placeholders are
                // present so raw text can never collide with `<b id="0">`.
                segment.push_str(&escape_html(&decoded));
            }
            Token::Raw(_) => {}
        }
    }

    let index = segments.len();
    segments.push(segment);
    parts.push(PlanPart::Segment {
        index,
        leading_ws,
        trailing_ws,
        slots,
    });
}

/// Rehydrates a translated segment containing `<b id="N">`, `<a id="N">`, or
/// `<span id="N">` placeholders back into the exact original sanitized HTML
/// tags while HTML-escaping all text and guaranteeing balanced closing tags.
fn rehydrate_with_slots(translated: &str, slots: &[InlineSlot]) -> String {
    let mut out = String::with_capacity(translated.len() + slots.len() * 24);
    let mut used = vec![false; slots.len()];
    let mut open_stack: Vec<usize> = Vec::new();
    let mut pos = 0usize;

    while pos < translated.len() {
        let rest = translated.get(pos..).unwrap_or_default();
        let Some(lt_rel) = rest.find('<') else {
            out.push_str(&escape_html(&decode_html_entities(rest)));
            break;
        };
        if lt_rel > 0
            && let Some(text) = rest.get(..lt_rel)
        {
            out.push_str(&escape_html(&decode_html_entities(text)));
        }
        pos = pos.saturating_add(lt_rel);
        let tag_rest = translated.get(pos..).unwrap_or_default();
        let Some(gt_rel) = find_tag_close(tag_rest) else {
            out.push_str(&escape_html(&decode_html_entities(tag_rest)));
            break;
        };
        let raw_tag = tag_rest.get(..=gt_rel).unwrap_or_default();
        pos = pos.saturating_add(gt_rel).saturating_add(1);

        let inner = raw_tag
            .strip_prefix('<')
            .and_then(|s| s.strip_suffix('>'))
            .unwrap_or_default()
            .trim();

        if inner.starts_with('/') {
            let close_name = inner
                .trim_start_matches('/')
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            // Pop matching open slot (or top if placeholder tag matches).
            if let Some(stack_pos) = open_stack.iter().rposition(|&slot_id| {
                slots
                    .get(slot_id)
                    .is_some_and(|s| s.placeholder == close_name.as_str())
            }) {
                while open_stack.len() > stack_pos {
                    if let Some(slot_id) = open_stack.pop()
                        && let Some(slot) = slots.get(slot_id)
                    {
                        out.push_str(&slot.close_tag);
                    }
                }
            }
        } else if let Some(slot_id) = parse_placeholder_id(inner)
            && let Some(slot) = slots.get(slot_id)
            && !used.get(slot_id).copied().unwrap_or(true)
        {
            if let Some(flag) = used.get_mut(slot_id) {
                *flag = true;
            }
            out.push_str(&slot.open_tag);
            open_stack.push(slot_id);
        }
        // Any unknown tag injected by a translator is silently discarded.
    }

    // Close any placeholder tags that the translator failed to close.
    while let Some(slot_id) = open_stack.pop() {
        if let Some(slot) = slots.get(slot_id) {
            out.push_str(&slot.close_tag);
        }
    }

    out
}

fn parse_placeholder_id(inner: &str) -> Option<usize> {
    let tag = inner.split_whitespace().next()?.to_ascii_lowercase();
    if !matches!(tag.as_str(), "a" | "b" | "span") {
        return None;
    }
    let lower = inner.to_ascii_lowercase();
    let id_pos = lower.find("id=")?;
    let after = inner.get(id_pos + 3..)?.trim_start();
    let digits = if let Some(quoted) = after.strip_prefix('"') {
        quoted.split('"').next()?
    } else if let Some(quoted) = after.strip_prefix('\'') {
        quoted.split('\'').next()?
    } else {
        after.split(|c: char| !c.is_ascii_digit()).next()?
    };
    digits.parse::<usize>().ok()
}

fn split_outer_whitespace(text: &str) -> (&str, &str, &str) {
    let (leading, after_lead) = split_leading_ws(text);
    let (core, trailing) = split_trailing_ws(after_lead);
    (leading, core, trailing)
}

fn split_leading_ws(text: &str) -> (&str, &str) {
    let idx = text
        .char_indices()
        .find(|(_, c)| !c.is_whitespace())
        .map_or(text.len(), |(i, _)| i);
    (
        text.get(..idx).unwrap_or_default(),
        text.get(idx..).unwrap_or_default(),
    )
}

fn split_trailing_ws(text: &str) -> (&str, &str) {
    let trimmed = text.trim_end();
    (trimmed, text.get(trimmed.len()..).unwrap_or_default())
}

/// Returns true when `text` contains human-readable prose worth translating
/// (as opposed to pure punctuation, numbers, URLs, or bare email addresses).
fn is_translatable_prose(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if !trimmed.chars().any(char::is_alphabetic) {
        return false;
    }
    if !trimmed.contains(char::is_whitespace) {
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("mailto:")
            || lower.starts_with("www.")
        {
            return false;
        }
        if trimmed.contains('@') && trimmed.contains('.') {
            return false;
        }
    }
    true
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

pub(crate) fn decode_html_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '&' {
            out.push(ch);
            continue;
        }
        let mut entity = String::new();
        let mut terminated = false;
        while let Some(&peek) = chars.peek() {
            if peek == ';' {
                let _ = chars.next();
                terminated = true;
                break;
            }
            if entity.len() >= 10 || peek.is_whitespace() || peek == '<' || peek == '&' {
                break;
            }
            let _ = chars.next();
            entity.push(peek);
        }
        if terminated && let Some(decoded) = decode_single_entity(&entity) {
            out.push_str(&decoded);
        } else {
            out.push('&');
            out.push_str(&entity);
            if terminated {
                out.push(';');
            }
        }
    }
    out
}

fn decode_single_entity(entity: &str) -> Option<String> {
    match entity {
        "amp" => Some("&".to_owned()),
        "lt" => Some("<".to_owned()),
        "gt" => Some(">".to_owned()),
        "quot" => Some("\"".to_owned()),
        "apos" | "#39" => Some("'".to_owned()),
        "nbsp" => Some(" ".to_owned()),
        "ndash" => Some("–".to_owned()),
        "mdash" => Some("—".to_owned()),
        "rsquo" => Some("’".to_owned()),
        "lsquo" => Some("‘".to_owned()),
        "rdquo" => Some("”".to_owned()),
        "ldquo" => Some("“".to_owned()),
        "hellip" => Some("…".to_owned()),
        "copy" => Some("©".to_owned()),
        other => {
            let rest = other.strip_prefix('#')?;
            let code = if let Some(hex) = rest.strip_prefix('x').or_else(|| rest.strip_prefix('X'))
            {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                rest.parse::<u32>().ok()?
            };
            char::from_u32(code).map(|c| c.to_string())
        }
    }
}

/// Offline language detector backed by `whatlang` (69+ global languages) with
/// email-specific denoising and Simplified/Traditional Chinese refinement.
///
/// Returns a normalized BCP-47 / ISO-639 tag (e.g. `"en"`, `"zh-CN"`, `"zh-TW"`,
/// `"zh"`, `"ja"`, `"ko"`, `"fr"`, `"de"`, `"es"`, `"it"`, `"nl"`, `"tr"`,
/// `"vi"`, `"th"`, `"uk"`, `"ar"`, `"hi"`, …) or `None` when the sample is too
/// short, noisy, or low-confidence to classify reliably.
pub(crate) fn detect_language(text: &str) -> Option<&'static str> {
    let cleaned = clean_sample_for_detection(text);
    if !has_enough_prose(&cleaned) {
        return None;
    }
    let info = whatlang::detect(&cleaned)?;
    Some(map_whatlang(info.lang(), &cleaned))
}

/// Returns `true` when the detected language of `text` differs from
/// `target_code`, meaning the reader should offer to translate the message.
pub(crate) fn needs_translation(text: &str, target_code: &str) -> bool {
    let Some(detected) = detect_language(text) else {
        return false;
    };
    !languages_match(detected, target_code)
}

/// Strips quoted reply lines, URLs, email addresses, and pure numeric/symbol
/// tokens so language detection focuses on the message's actual prose.
fn clean_sample_for_detection(text: &str) -> String {
    const MAX_SAMPLE_CHARS: usize = 4096;
    let mut out = String::with_capacity(text.len().min(MAX_SAMPLE_CHARS));
    let mut count = 0usize;

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('>') {
            continue;
        }
        let mut line_has_word = false;
        for token in trimmed.split_whitespace() {
            let lower = token.to_ascii_lowercase();
            if lower.starts_with("http://")
                || lower.starts_with("https://")
                || lower.starts_with("mailto:")
                || token.contains('@')
                || !token.chars().any(char::is_alphabetic)
            {
                continue;
            }
            if line_has_word {
                out.push(' ');
                count += 1;
            } else if !out.is_empty() {
                out.push('\n');
                count += 1;
            }
            for ch in token.chars() {
                if count >= MAX_SAMPLE_CHARS {
                    return out;
                }
                out.push(ch);
                count += 1;
            }
            line_has_word = true;
        }
    }
    out
}

fn has_enough_prose(cleaned: &str) -> bool {
    let mut non_latin_letters = 0usize;
    let mut total_letters = 0usize;
    for ch in cleaned.chars() {
        if !ch.is_alphabetic() {
            continue;
        }
        total_letters += 1;
        if !ch.is_ascii_alphabetic() && !('\u{00C0}'..='\u{024F}').contains(&ch) {
            non_latin_letters += 1;
        }
        if non_latin_letters >= 2 || total_letters >= 6 {
            return true;
        }
    }
    false
}

fn map_whatlang(lang: whatlang::Lang, sample: &str) -> &'static str {
    use whatlang::Lang;
    match lang {
        Lang::Cmn => refine_chinese_variant(sample),
        Lang::Eng => "en",
        Lang::Jpn => "ja",
        Lang::Kor => "ko",
        Lang::Fra => "fr",
        Lang::Deu => "de",
        Lang::Spa => "es",
        Lang::Rus => "ru",
        Lang::Por => "pt",
        Lang::Ara => "ar",
        Lang::Ita => "it",
        Lang::Nld => "nl",
        Lang::Pol => "pl",
        Lang::Tur => "tr",
        Lang::Vie => "vi",
        Lang::Tha => "th",
        Lang::Ind => "id",
        Lang::Hin => "hi",
        Lang::Ukr => "uk",
        Lang::Heb => "he",
        Lang::Ell => "el",
        Lang::Swe => "sv",
        Lang::Ces => "cs",
        Lang::Ron => "ro",
        Lang::Hun => "hu",
        Lang::Fin => "fi",
        Lang::Dan => "da",
        Lang::Nob => "nb",
        Lang::Pes => "fa",
        Lang::Urd => "ur",
        Lang::Ben => "bn",
        Lang::Tam => "ta",
        Lang::Tel => "te",
        Lang::Mar => "mr",
        Lang::Mya => "my",
        Lang::Khm => "km",
        Lang::Tgl => "tl",
        Lang::Srp => "sr",
        Lang::Hrv => "hr",
        Lang::Bul => "bg",
        Lang::Slk => "sk",
        Lang::Slv => "sl",
        Lang::Cat => "ca",
        Lang::Afr => "af",
        other => other.code(),
    }
}

fn refine_chinese_variant(sample: &str) -> &'static str {
    let mut simp = 0usize;
    let mut trad = 0usize;
    for ch in sample.chars() {
        if is_simplified_han(ch) {
            simp += 1;
        } else if is_traditional_han(ch) {
            trad += 1;
        }
    }
    if trad > simp {
        "zh-TW"
    } else if simp > trad {
        "zh-CN"
    } else {
        "zh"
    }
}

fn languages_match(detected: &str, target_code: &str) -> bool {
    let d = normalize_lang(detected);
    let t = normalize_lang(target_code);
    if d == t {
        return true;
    }
    // Ambiguous Han text (`"zh"`) matches both Simplified and Traditional Chinese
    // so short Chinese messages do not falsely prompt for translation.
    if d == "zh" && matches!(t.as_str(), "zh-cn" | "zh-tw") {
        return true;
    }
    false
}

fn normalize_lang(code: &str) -> String {
    let lower = code.trim().to_ascii_lowercase();
    match lower.as_str() {
        "zh-cn" | "zh-hans" => "zh-cn".to_owned(),
        "zh-tw" | "zh-hk" | "zh-hant" => "zh-tw".to_owned(),
        "zh" | "cmn" => "zh".to_owned(),
        _ => lower.split('-').next().unwrap_or(lower.as_str()).to_owned(),
    }
}

fn is_simplified_han(ch: char) -> bool {
    matches!(
        ch,
        '这' | '个'
            | '们'
            | '为'
            | '国'
            | '时'
            | '来'
            | '发'
            | '会'
            | '对'
            | '说'
            | '里'
            | '后'
            | '经'
            | '学'
            | '体'
            | '点'
            | '机'
            | '关'
            | '实'
            | '现'
            | '电'
            | '应'
            | '从'
            | '无'
            | '进'
            | '给'
            | '认'
            | '让'
            | '过'
            | '还'
            | '没'
            | '种'
            | '样'
            | '业'
            | '问'
            | '题'
            | '请'
            | '谢'
            | '欢'
            | '迎'
            | '构'
            | '邮'
            | '件'
            | '译'
    )
}

fn is_traditional_han(ch: char) -> bool {
    matches!(
        ch,
        '這' | '個'
            | '們'
            | '為'
            | '國'
            | '時'
            | '來'
            | '發'
            | '會'
            | '對'
            | '說'
            | '裡'
            | '後'
            | '經'
            | '學'
            | '體'
            | '點'
            | '機'
            | '關'
            | '實'
            | '現'
            | '電'
            | '應'
            | '從'
            | '無'
            | '進'
            | '給'
            | '認'
            | '讓'
            | '過'
            | '還'
            | '沒'
            | '種'
            | '樣'
            | '業'
            | '問'
            | '題'
            | '請'
            | '謝'
            | '歡'
            | '迎'
            | '構'
            | '郵'
            | '譯'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_dark_card_layout_links_and_inline_emphasis() {
        let html = r#"<div style="background:#0f1419;padding:24px"><h1>Glama</h1><p>Hey Zerx,</p><p>The build for <strong style="color:#fff">FluxDown</strong> has succeeded.</p><p><a href="https://glama.ai/build/123" style="color:#aaa">View build details</a></p><p><strong>Important:</strong> Visit the <a href="https://glama.ai/releases">releases page</a> now.</p></div>"#;

        let plan = HtmlTranslationPlan::parse(html);
        assert_eq!(
            plan.segments.as_slice(),
            &[
                "Glama",
                "Hey Zerx,",
                r#"The build for <b id="0">FluxDown</b> has succeeded."#,
                "View build details",
                r#"<b id="0">Important:</b> Visit the <a id="1">releases page</a> now."#,
            ]
        );

        let translated = vec![
            "Glama".to_owned(),
            "你好 Zerx，".to_owned(),
            r#"<b id="0">FluxDown</b> 的构建已成功。"#.to_owned(),
            "查看构建详细信息".to_owned(),
            r#"<b id="0">重要提示：</b>立即访问<a id="1">发布页面</a>。"#.to_owned(),
        ];

        let out = plan.apply(&translated);
        assert_eq!(
            out,
            r#"<div style="background:#0f1419;padding:24px"><h1>Glama</h1><p>你好 Zerx，</p><p><strong style="color:#fff">FluxDown</strong> 的构建已成功。</p><p><a href="https://glama.ai/build/123" style="color:#aaa">查看构建详细信息</a></p><p><strong>重要提示：</strong>立即访问<a href="https://glama.ai/releases">发布页面</a>。</p></div>"#
        );
    }

    #[test]
    fn skips_style_code_urls_and_numbers() {
        let html = r#"<style>.card { color: red; }</style><p>2026-12-10</p><p>https://example.com/a</p><pre>cargo test</pre><p>Hello &amp; welcome</p>"#;
        let plan = HtmlTranslationPlan::parse(html);
        assert_eq!(plan.segments, ["Hello & welcome"]);
        let out = plan.apply(&["你好 & 欢迎".to_owned()]);
        assert_eq!(
            out,
            r#"<style>.card { color: red; }</style><p>2026-12-10</p><p>https://example.com/a</p><pre>cargo test</pre><p>你好 &amp; 欢迎</p>"#
        );
    }

    #[test]
    fn a_message_written_in_pre_is_translated_line_by_line() {
        let html = "<pre>Bonjour Ada,\n\n  merci pour <b>votre</b> message.\n<code>cargo test</code>\n</pre>";
        let plan = HtmlTranslationPlan::parse(html);
        assert_eq!(
            plan.segments,
            ["Bonjour Ada,", r#"merci pour <b id="0">votre</b> message."#]
        );
        let out = plan.apply(&[
            "Hello Ada,".to_owned(),
            r#"thank you for <b id="0">your</b> message."#.to_owned(),
        ]);
        assert_eq!(
            out,
            "<pre>Hello Ada,\n\n  thank you for <b>your</b> message.\n<code>cargo test</code>\n</pre>"
        );
    }

    #[test]
    fn blocks_injected_markup_and_closes_unclosed_placeholders() {
        let html = r#"<p>Click <a href="https://safe.example">here</a> now.</p>"#;
        let plan = HtmlTranslationPlan::parse(html);
        // Simulate a buggy/malicious translator injecting `<script>` and
        // forgetting to close `<a id="0">`.
        let out = plan.apply(&[r#"立即点击<script>alert(1)</script><a id="0">这里"#.to_owned()]);
        assert_eq!(
            out,
            r#"<p>立即点击alert(1)<a href="https://safe.example">这里</a></p>"#
        );
    }

    #[test]
    fn detects_languages_and_matches_against_target() {
        assert_eq!(
            detect_language("The build has succeeded. Please review the release details."),
            Some("en")
        );
        assert_eq!(
            detect_language("构建已成功，请查看详细信息。"),
            Some("zh-CN")
        );
        assert_eq!(
            detect_language("構建已成功，請查看詳細資訊。"),
            Some("zh-TW")
        );
        assert_eq!(
            detect_language("ビルドが成功しました。詳細を確認してください。"),
            Some("ja")
        );
        assert_eq!(
            detect_language("빌드가 성공했습니다. 세부 정보를 확인하세요."),
            Some("ko")
        );
        assert_eq!(
            detect_language("Bonjour, merci beaucoup pour votre message d'aujourd'hui."),
            Some("fr")
        );
        assert_eq!(
            detect_language("Hallo, vielen Dank für deine Nachricht und die schnelle Rückmeldung."),
            Some("de")
        );
        assert_eq!(
            detect_language("Hola, muchas gracias por tu mensaje y tu ayuda con el proyecto."),
            Some("es")
        );
        assert_eq!(
            detect_language("Ciao, grazie mille per il tuo messaggio di oggi."),
            Some("it")
        );
        assert_eq!(
            detect_language("Merhaba, mesajınız ve hızlı yanıtınız için çok teşekkür ederim."),
            Some("tr")
        );
        assert_eq!(
            detect_language("Xin chào, cảm ơn bạn rất nhiều vì đã gửi email cho chúng tôi."),
            Some("vi")
        );
        assert_eq!(
            detect_language("สวัสดีครับ ขอบคุณมากสำหรับข้อความของคุณ"),
            Some("th")
        );
        assert_eq!(
            detect_language("Привет, спасибо большое за ваше сообщение и помощь."),
            Some("ru")
        );
        assert_eq!(
            detect_language("Привіт, дуже дякую за ваше повідомлення та допомогу."),
            Some("uk")
        );
        assert_eq!(
            detect_language("مرحبا، شكرا جزيلا على رسالتك ومساعدتك اليوم."),
            Some("ar")
        );
        assert_eq!(
            detect_language("नमस्ते, आपके संदेश और सहायता के लिए बहुत धन्यवाद।"),
            Some("hi")
        );
        assert_eq!(
            detect_language("https://example.com 12345 user@example.org"),
            None
        );

        // Quoted English reply lines should not override a Chinese message.
        let mixed =
            "构建已成功，请查看详细信息。\n> On Mon, Alice wrote:\n> The build has succeeded.";
        assert_eq!(detect_language(mixed), Some("zh-CN"));

        assert!(!needs_translation(
            "The build has succeeded. Please review the details.",
            "en"
        ));
        assert!(needs_translation(
            "The build has succeeded. Please review the details.",
            "zh-CN"
        ));
        assert!(needs_translation("构建已成功，请查看详细信息。", "en"));
        assert!(!needs_translation("构建已成功，请查看详细信息。", "zh-CN"));
        assert!(needs_translation(
            "Ciao, grazie mille per il tuo messaggio di oggi.",
            "en"
        ));
        assert!(needs_translation(
            "สวัสดีครับ ขอบคุณมากสำหรับข้อความของคุณ",
            "zh-CN"
        ));
        assert!(!needs_translation("你好世界", "zh-CN"));
        assert!(!needs_translation("你好世界", "zh-TW"));
    }
}
