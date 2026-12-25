//! Splits texts to translate into requests the engine accepts.

use fluxmail_proto::TranslationRequest;

/// Where a translated piece goes: its text, and the white space of the
/// original between it and the piece before.
pub(super) struct Place {
    pub(super) text: usize,
    pub(super) gap: String,
}

/// The pieces of one request, each with its place.
#[derive(Default)]
pub(super) struct Batch {
    pub(super) texts: Vec<String>,
    pub(super) places: Vec<Place>,
    bytes: usize,
}

/// `texts` in order, in requests within the engine's limits. Only a text
/// that is over the limit by itself is cut.
pub(super) fn batches(texts: Vec<String>) -> Vec<Batch> {
    let mut batches = Vec::new();
    let mut batch = Batch::default();
    let mut add = |text: usize, gap: String, piece: String| {
        if batch.texts.len() >= TranslationRequest::MAX_SEGMENTS
            || batch.bytes.saturating_add(piece.len()) > TranslationRequest::MAX_BYTES
        {
            batches.push(std::mem::take(&mut batch));
        }
        batch.bytes = batch.bytes.saturating_add(piece.len());
        batch.texts.push(piece);
        batch.places.push(Place { text, gap });
    };
    for (index, text) in texts.into_iter().enumerate() {
        if text.len() <= TranslationRequest::MAX_BYTES {
            add(index, String::new(), text);
            continue;
        }
        let mut rest = text.as_str();
        let mut gap = "";
        while !rest.is_empty() {
            let (piece, after) = rest.split_at(cut(rest, TranslationRequest::MAX_BYTES));
            add(index, gap.to_owned(), piece.to_owned());
            rest = after.trim_start();
            gap = after
                .get(..after.len().saturating_sub(rest.len()))
                .unwrap_or_default();
        }
    }
    if !batch.texts.is_empty() {
        batches.push(batch);
    }
    batches
}

/// Where to cut `text` so that at most `limit` bytes come before: at the end
/// of a line, else of a word, else of a character.
fn cut(text: &str, limit: usize) -> usize {
    if text.len() <= limit {
        return text.len();
    }
    let head = text
        .get(..text.floor_char_boundary(limit))
        .unwrap_or_default();
    [
        head.rfind('\n'),
        head.rfind(char::is_whitespace),
        Some(head.len()),
    ]
    .into_iter()
    .flatten()
    .find(|at| *at > 0)
    .unwrap_or(text.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_over_the_limit_is_cut_at_a_line_and_joins_unchanged() {
        let line = "Bonjour, merci pour votre message.\n\n";
        let long = line.repeat(TranslationRequest::MAX_BYTES / line.len() + 10);
        let batches = batches(vec!["Objet".to_owned(), long.clone()]);
        assert!(batches.len() > 1);
        let mut joined = vec![String::new(); 2];
        for batch in &batches {
            let bytes: usize = batch.texts.iter().map(String::len).sum();
            assert!(bytes <= TranslationRequest::MAX_BYTES);
            for (place, text) in batch.places.iter().zip(&batch.texts) {
                assert!(text.ends_with(['.', 't', '\n']), "cut inside a line");
                joined[place.text].push_str(&place.gap);
                joined[place.text].push_str(text);
            }
        }
        assert_eq!(joined[0], "Objet");
        assert_eq!(joined[1].trim_end(), long.trim_end());
    }
}
