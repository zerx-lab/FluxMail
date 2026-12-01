//! `BODYSTRUCTURE` as the engine reads and caches it: the session's
//! [`BodyPart`] tree, its conversion to the [`parse::Structure`] that
//! rebuilds a message's content from some of its parts, and the bytes it is
//! stored as (see [`Storage::set_message_structure`](crate::Storage)).

use serde::{Deserialize, Serialize};

use crate::parse::{self, Structure};
use crate::{BodyPart, Disposition, PartEncoding};

/// A [`BodyPart`] as it is stored.
#[derive(Serialize, Deserialize)]
struct Stored {
    section: String,
    mime_type: String,
    params: Vec<(String, String)>,
    disposition: Option<(String, Vec<(String, String)>)>,
    content_id: Option<String>,
    encoding: String,
    size: u32,
    parts: Vec<Stored>,
}

/// The bytes the structure is stored as.
pub(super) fn encode(root: &BodyPart) -> Option<Vec<u8>> {
    serde_json::to_vec(&stored(root)).ok()
}

/// The structure the bytes hold; `None` for bytes this engine cannot read.
pub(super) fn decode(bytes: &[u8]) -> Option<BodyPart> {
    serde_json::from_slice(bytes).ok().map(restored)
}

fn stored(part: &BodyPart) -> Stored {
    Stored {
        section: part.section.clone(),
        mime_type: part.mime_type.clone(),
        params: part.params.clone(),
        disposition: part
            .disposition
            .as_ref()
            .map(|disposition| (disposition.kind.clone(), disposition.params.clone())),
        content_id: part.content_id.clone(),
        encoding: encoding_name(part.encoding).to_owned(),
        size: part.size,
        parts: part.parts.iter().map(stored).collect(),
    }
}

fn restored(stored: Stored) -> BodyPart {
    BodyPart {
        section: stored.section,
        mime_type: stored.mime_type,
        params: stored.params,
        disposition: stored
            .disposition
            .map(|(kind, params)| Disposition { kind, params }),
        content_id: stored.content_id,
        encoding: encoding_of(&stored.encoding),
        size: stored.size,
        parts: stored.parts.into_iter().map(restored).collect(),
    }
}

fn encoding_name(encoding: PartEncoding) -> &'static str {
    match encoding {
        PartEncoding::SevenBit => "7bit",
        PartEncoding::EightBit => "8bit",
        PartEncoding::Binary => "binary",
        PartEncoding::Base64 => "base64",
        PartEncoding::QuotedPrintable => "quoted-printable",
        PartEncoding::Other => "x-other",
    }
}

fn encoding_of(name: &str) -> PartEncoding {
    match name {
        "7bit" => PartEncoding::SevenBit,
        "8bit" => PartEncoding::EightBit,
        "binary" => PartEncoding::Binary,
        "base64" => PartEncoding::Base64,
        "quoted-printable" => PartEncoding::QuotedPrintable,
        _ => PartEncoding::Other,
    }
}

/// The part of `root` with this IMAP section number.
pub(super) fn find<'a>(root: &'a BodyPart, section: &str) -> Option<&'a BodyPart> {
    if !root.section.is_empty() && root.section == section {
        return Some(root);
    }
    root.parts.iter().find_map(|part| find(part, section))
}

/// The structure the parser reads. The parts named by `decoded` are the
/// ones whose content will be handed over already decoded: their transfer
/// encoding is dropped so it is not undone twice.
pub(super) fn structure(root: &BodyPart, decoded: &dyn Fn(&str) -> bool) -> Structure {
    let (media_type, subtype) = root
        .mime_type
        .split_once('/')
        .unwrap_or((root.mime_type.as_str(), ""));
    Structure {
        media_type: media_type.to_owned(),
        subtype: subtype.to_owned(),
        params: root.params.clone(),
        id: root.content_id.clone(),
        disposition: root
            .disposition
            .as_ref()
            .map(|disposition| parse::Disposition {
                kind: disposition.kind.clone(),
                params: disposition.params.clone(),
            }),
        encoding: if decoded(&root.section) {
            String::new()
        } else {
            encoding_name(root.encoding).to_owned()
        },
        size: u64::from(root.size),
        children: root
            .parts
            .iter()
            .map(|part| structure(part, decoded))
            .collect(),
    }
}

/// The bytes of the files of a message, as encoded: everything its
/// structure holds except the `body` sections (the text and HTML parts a
/// reader shows).
pub(super) fn weight(root: &BodyPart, body: &[String]) -> u64 {
    if body.contains(&root.section) {
        0
    } else if root.mime_type.starts_with("multipart/") {
        root.parts.iter().map(|part| weight(part, body)).sum()
    } else {
        u64::from(root.size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(section: &str, mime: &str, size: u32, parts: Vec<BodyPart>) -> BodyPart {
        BodyPart {
            section: section.to_owned(),
            mime_type: mime.to_owned(),
            params: vec![("charset".to_owned(), "utf-8".to_owned())],
            disposition: (mime == "application/pdf").then(|| Disposition {
                kind: "attachment".to_owned(),
                params: vec![("filename".to_owned(), "a.pdf".to_owned())],
            }),
            content_id: None,
            encoding: if mime == "application/pdf" {
                PartEncoding::Base64
            } else {
                PartEncoding::SevenBit
            },
            size,
            parts,
        }
    }

    fn mixed() -> BodyPart {
        part(
            "",
            "multipart/mixed",
            0,
            vec![
                part("1", "text/plain", 120, Vec::new()),
                part("2", "application/pdf", 9_000_000, Vec::new()),
            ],
        )
    }

    #[test]
    fn a_stored_structure_reads_back_as_it_was() {
        let root = mixed();

        let bytes = encode(&root).unwrap();

        assert_eq!(decode(&bytes), Some(root));
        assert_eq!(decode(b"not a structure"), None);
    }

    #[test]
    fn sections_are_found_by_number_and_the_root_of_a_multipart_is_none() {
        let root = mixed();

        assert_eq!(find(&root, "2").map(|part| part.size), Some(9_000_000));
        assert!(find(&root, "").is_none());
        assert!(find(&root, "3").is_none());
        let single = part("1", "text/plain", 5, Vec::new());
        assert!(find(&single, "1").is_some());
    }

    #[test]
    fn only_the_files_weigh() {
        let root = mixed();

        assert_eq!(weight(&root, &["1".to_owned()]), 9_000_000);
        assert_eq!(weight(&root, &["1".to_owned(), "2".to_owned()]), 0);
    }

    #[test]
    fn a_decoded_part_loses_its_transfer_encoding() {
        let root = mixed();

        let all = structure(&root, &|_| false);
        let decoded = structure(&root, &|section| section == "2");

        assert_eq!(all.media_type, "multipart");
        assert_eq!(all.children[1].encoding, "base64");
        assert_eq!(decoded.children[1].encoding, "");
        assert_eq!(decoded.children[0].encoding, "7bit");
        assert_eq!(
            decoded.children[1].disposition.as_ref().unwrap().kind,
            "attachment"
        );
    }
}
