//! `FETCH` answers as the engine sees them.

use std::ops::{Range, RangeInclusive};

use fluxmail_engine::{FlagState, RemoteMessage, SessionFeatures, Uid};
use fluxmail_proto::MessageFlags;

use crate::client::Answer;
use crate::response::{self, Fetch, Response};
use crate::utf7;

/// The header fields the engine reads: addressing, threading, the content
/// type, unsubscribing, receipts and Autocrypt.
const HEADER_FIELDS: &str = "DATE FROM TO CC SUBJECT MESSAGE-ID IN-REPLY-TO REFERENCES \
CONTENT-TYPE LIST-ID LIST-UNSUBSCRIBE LIST-UNSUBSCRIBE-POST DISPOSITION-NOTIFICATION-TO AUTOCRYPT";

/// What a list needs of a message and nothing of the body: the header
/// fields, the structure (for the paperclip), and what the server offers
/// beyond that (mod-sequences, Gmail's thread and labels, object ids).
/// `PEEK` keeps the fetch from marking anything seen.
pub(crate) fn envelope_items(features: SessionFeatures) -> String {
    let mut items = format!(
        "(UID FLAGS INTERNALDATE RFC822.SIZE BODYSTRUCTURE BODY.PEEK[HEADER.FIELDS ({HEADER_FIELDS})]"
    );
    if features.condstore {
        items.push_str(" MODSEQ");
    }
    if features.gmail {
        items.push_str(" X-GM-THRID X-GM-LABELS");
    }
    if features.preview {
        // `LAZY` lets a server answer `NIL` for a preview it has not made
        // yet, instead of reading the message to make it (RFC 8970).
        items.push_str(" PREVIEW (LAZY)");
    }
    if features.objectid {
        items.push_str(" EMAILID THREADID");
    }
    if features.savedate {
        items.push_str(" SAVEDATE");
    }
    items.push(')');
    items
}

/// The flags FluxMail shows and the keywords of a message's flag list:
/// `\Seen`, `\Flagged`, `\Answered`, `\Draft` and `$Forwarded` are shown;
/// the other system flags (`\Deleted`, `\Recent`) are left out; everything
/// else is a keyword.
pub(crate) fn flags_of(names: &[String]) -> (MessageFlags, Vec<String>) {
    let mut flags = MessageFlags::default();
    let mut keywords = Vec::new();
    for name in names {
        if name.eq_ignore_ascii_case("\\Seen") {
            flags.seen = true;
        } else if name.eq_ignore_ascii_case("\\Flagged") {
            flags.flagged = true;
        } else if name.eq_ignore_ascii_case("\\Answered") {
            flags.answered = true;
        } else if name.eq_ignore_ascii_case("\\Draft") {
            flags.draft = true;
        } else if name.eq_ignore_ascii_case("$Forwarded") {
            flags.forwarded = true;
        } else if !name.starts_with('\\') {
            keywords.push(name.clone());
        }
    }
    (flags, keywords)
}

/// The envelopes of the `FETCH` answers whose uid is `from` or above, uid
/// ascending. An answer without a uid or size is a flag update the server
/// volunteered for another message, not a message asked for.
pub(crate) fn envelopes(answer: &Answer, from: Uid, utf8: bool) -> Vec<RemoteMessage> {
    let mut messages: Vec<RemoteMessage> = answer
        .untagged
        .iter()
        .filter_map(|line| match response::parse(line)? {
            Response::Fetch(fetch) => envelope(&fetch, utf8),
            _ => None,
        })
        .filter(|message| message.uid >= from)
        .collect();
    messages.sort_unstable_by_key(|message| message.uid);
    messages
}

fn envelope(fetch: &Fetch<'_>, utf8: bool) -> Option<RemoteMessage> {
    let (flags, keywords) = fetch.flags.as_deref().map(flags_of).unwrap_or_default();
    let header = fetch
        .body
        .iter()
        .find(|(section, _)| section.starts_with("HEADER.FIELDS"))
        .and_then(|(_, data)| data.as_deref())
        .map(<[u8]>::to_vec)
        .unwrap_or_default();
    let gmail_labels = fetch
        .gmail_labels
        .iter()
        .flatten()
        .map(|label| {
            if utf8 {
                label.clone()
            } else {
                utf7::decode(label)
            }
        })
        .collect();
    Some(RemoteMessage {
        uid: fetch.uid?,
        flags,
        keywords,
        internal_date: fetch.internal_date,
        size: fetch.size?,
        header,
        has_attachments: fetch
            .structure
            .as_ref()
            .is_some_and(fluxmail_engine::BodyPart::has_attachments),
        mod_seq: fetch.mod_seq,
        gmail_thread: fetch.gmail_thread,
        gmail_labels,
        preview: fetch
            .preview
            .as_deref()
            .map(str::trim)
            .filter(|preview| !preview.is_empty())
            .map(str::to_owned),
        email_id: fetch.email_id.clone(),
        thread_id: fetch.thread_id.clone(),
        saved: fetch.saved,
    })
}

/// The flag states of `FETCH (UID FLAGS)` answers for uids in `uids`, uid
/// ascending.
pub(crate) fn flag_states(answer: &Answer, uids: &RangeInclusive<Uid>) -> Vec<FlagState> {
    let mut states: Vec<FlagState> = answer
        .untagged
        .iter()
        .filter_map(|line| {
            let Response::Fetch(fetch) = response::parse(line)? else {
                return None;
            };
            let uid = fetch.uid.filter(|uid| uids.contains(uid))?;
            let (flags, mut keywords) = flags_of(fetch.flags.as_deref()?);
            // Gmail's labels, where the fetch asked for them, are keywords
            // (its system labels, `\Inbox` and the like, are mailboxes).
            if let Some(labels) = &fetch.gmail_labels {
                keywords.extend(labels.iter().filter_map(|label| {
                    if label.eq_ignore_ascii_case("\\Important") {
                        Some("IMPORTANT".to_owned())
                    } else if label.starts_with('\\') {
                        None
                    } else {
                        Some(label.clone())
                    }
                }));
                keywords.sort_unstable();
                keywords.dedup();
            }
            Some(FlagState {
                uid,
                flags,
                keywords,
                mod_seq: fetch.mod_seq,
            })
        })
        .collect();
    states.sort_unstable_by_key(|state| state.uid);
    states
}

/// The structures in `FETCH` answers, each with its message.
pub(crate) fn structures(
    answer: &Answer,
) -> impl Iterator<Item = (Uid, fluxmail_engine::BodyPart)> + '_ {
    answer
        .untagged
        .iter()
        .filter_map(|line| match response::parse(line)? {
            Response::Fetch(fetch) => fetch.uid.zip(fetch.structure),
            _ => None,
        })
}

/// The structure of message `uid` in `FETCH` answers.
pub(crate) fn structure(answer: &Answer, uid: Uid) -> Option<fluxmail_engine::BodyPart> {
    structures(answer).find_map(|(found, root)| (found == uid).then_some(root))
}

/// Where `part` lies inside `whole`, when it is a slice of it.
fn span(whole: &[u8], part: &[u8]) -> Option<Range<usize>> {
    let start = part.as_ptr().addr().checked_sub(whole.as_ptr().addr())?;
    let end = start.checked_add(part.len())?;
    (end <= whole.len()).then_some(start..end)
}

/// The full message `uid` of `FETCH BODY.PEEK[]` answers. The message is
/// cut out of the answer it arrived in, not copied into a new buffer.
pub(crate) fn raw(answer: Answer, uid: Uid) -> Option<Vec<u8>> {
    for mut line in answer.untagged {
        // `Ok(range)`: the message lies in the answer at `range`; `Err`: an
        // owned copy (the parser had to unescape it).
        let located = {
            let Some(Response::Fetch(fetch)) = response::parse(&line) else {
                continue;
            };
            if fetch.uid != Some(uid) {
                continue;
            }
            let Some((_, data)) = fetch.body.iter().find(|(section, _)| section.is_empty()) else {
                continue;
            };
            // `NIL`: the message is gone.
            data.as_deref()
                .map(|data| span(&line, data).ok_or_else(|| data.to_vec()))
        };
        return match located? {
            Ok(range) => {
                line.truncate(range.end);
                line.drain(..range.start);
                Some(line)
            }
            Err(copy) => Some(copy),
        };
    }
    None
}

#[cfg(test)]
mod tests {
    use fluxmail_engine::SessionFeatures;
    use fluxmail_proto::MessageFlags;

    use super::{envelope_items, flags_of, span};

    fn names(flags: &[&str]) -> Vec<String> {
        flags.iter().map(|flag| (*flag).to_owned()).collect()
    }

    #[test]
    fn system_flags_map_one_to_one_and_the_rest_are_keywords() {
        assert_eq!(flags_of(&[]), (MessageFlags::default(), Vec::new()));
        let (flags, keywords) = flags_of(&names(&[
            "\\Draft",
            "\\Answered",
            "\\Flagged",
            "\\Seen",
            "$Forwarded",
            "\\Deleted",
            "\\Recent",
            "$Junk",
            "$label1",
        ]));
        assert_eq!(
            flags,
            MessageFlags {
                seen: true,
                flagged: true,
                answered: true,
                draft: true,
                forwarded: true,
            }
        );
        assert_eq!(keywords, ["$Junk", "$label1"]);
    }

    #[test]
    fn system_flags_match_in_any_case() {
        let (flags, keywords) = flags_of(&names(&["\\SEEN", "$forwarded"]));
        assert!(flags.seen && flags.forwarded);
        assert!(keywords.is_empty());
    }

    #[test]
    fn envelope_items_follow_the_features() {
        let plain = envelope_items(SessionFeatures::default());
        assert!(plain.starts_with("(UID FLAGS INTERNALDATE RFC822.SIZE BODYSTRUCTURE BODY.PEEK[HEADER.FIELDS (DATE FROM TO CC SUBJECT MESSAGE-ID IN-REPLY-TO REFERENCES CONTENT-TYPE LIST-ID LIST-UNSUBSCRIBE LIST-UNSUBSCRIBE-POST DISPOSITION-NOTIFICATION-TO AUTOCRYPT)]"));
        assert!(plain.ends_with("AUTOCRYPT)])"));
        let rich = envelope_items(SessionFeatures {
            condstore: true,
            gmail: true,
            ..SessionFeatures::default()
        });
        assert!(rich.ends_with("AUTOCRYPT)] MODSEQ X-GM-THRID X-GM-LABELS)"));
        let previewing = envelope_items(SessionFeatures {
            preview: true,
            ..SessionFeatures::default()
        });
        assert!(previewing.ends_with("AUTOCRYPT)] PREVIEW (LAZY))"));
    }

    #[test]
    fn a_span_is_found_only_inside_its_whole() {
        let whole = b"abcdef".to_vec();
        assert_eq!(span(&whole, &whole[2..4]), Some(2..4));
        assert_eq!(span(&whole, b"cd"), None);
    }
}
