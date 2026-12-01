//! `FETCH` answers as the engine sees them.

use std::ops::RangeInclusive;

use fluxmail_engine::{RemoteMessage, Uid};
use fluxmail_proto::MessageFlags;
use imap::types::{Fetch, Fetches, Flag};

/// What a list needs of a message: the header fields the engine reads
/// (`Date`, `From`, `To`, `Subject`) and nothing of the body. `PEEK` keeps
/// the fetch from marking anything seen.
pub(crate) const ENVELOPE_ITEMS: &str = "(UID FLAGS INTERNALDATE RFC822.SIZE \
BODY.PEEK[HEADER.FIELDS (DATE FROM TO SUBJECT)])";

/// The flags FluxMail shows; others (`\Deleted`, keywords) are left out.
pub(crate) fn flags(flags: &[Flag<'_>]) -> MessageFlags {
    let mut known = MessageFlags::default();
    for flag in flags {
        match flag {
            Flag::Seen => known.seen = true,
            Flag::Flagged => known.flagged = true,
            Flag::Answered => known.answered = true,
            Flag::Draft => known.draft = true,
            _ => {}
        }
    }
    known
}

/// The envelopes of a `FETCH` answer whose uid is `from` or above, uid
/// ascending. An answer without a uid or size is a flag update the server
/// volunteered for another message, not a message asked for.
pub(crate) fn envelopes(fetches: &Fetches, from: Uid) -> Vec<RemoteMessage> {
    let mut messages: Vec<RemoteMessage> = fetches
        .iter()
        .filter_map(envelope)
        .filter(|message| message.uid >= from)
        .collect();
    messages.sort_unstable_by_key(|message| message.uid);
    messages
}

fn envelope(fetch: &Fetch<'_>) -> Option<RemoteMessage> {
    Some(RemoteMessage {
        uid: fetch.uid?,
        flags: flags(fetch.flags()),
        internal_date: fetch.internal_date().map(|date| date.timestamp()),
        size: fetch.size?,
        header: fetch.header().map(<[u8]>::to_vec).unwrap_or_default(),
    })
}

/// The `(uid, flags)` pairs of a `FETCH (UID FLAGS)` answer for uids in
/// `uids`, uid ascending.
pub(crate) fn flag_states(
    fetches: &Fetches,
    uids: &RangeInclusive<Uid>,
) -> Vec<(Uid, MessageFlags)> {
    let mut states: Vec<(Uid, MessageFlags)> = fetches
        .iter()
        .filter_map(|fetch| {
            let uid = fetch.uid.filter(|uid| uids.contains(uid))?;
            Some((uid, flags(fetch.flags())))
        })
        .collect();
    states.sort_unstable_by_key(|(uid, _)| *uid);
    states
}

/// The full message `uid` of a `FETCH BODY.PEEK[]` answer.
pub(crate) fn raw(fetches: &Fetches, uid: Uid) -> Option<Vec<u8>> {
    fetches
        .iter()
        .filter(|fetch| fetch.uid == Some(uid))
        .find_map(Fetch::body)
        .map(<[u8]>::to_vec)
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use fluxmail_proto::MessageFlags;
    use imap::types::Flag;

    use super::flags;

    #[test]
    fn the_four_shown_flags_map_one_to_one() {
        assert_eq!(flags(&[]), MessageFlags::default());
        assert_eq!(
            flags(&[Flag::Seen]),
            MessageFlags {
                seen: true,
                ..MessageFlags::default()
            }
        );
        assert_eq!(
            flags(&[Flag::Draft, Flag::Answered, Flag::Flagged, Flag::Seen]),
            MessageFlags {
                seen: true,
                flagged: true,
                answered: true,
                draft: true,
            }
        );
    }

    #[test]
    fn other_flags_are_ignored() {
        let others = [
            Flag::Deleted,
            Flag::Recent,
            Flag::MayCreate,
            Flag::Custom(Cow::Borrowed("$Forwarded")),
            Flag::Custom(Cow::Borrowed("\\Seenish")),
        ];
        assert_eq!(flags(&others), MessageFlags::default());
    }
}
