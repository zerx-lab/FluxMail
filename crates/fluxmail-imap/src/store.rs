//! `UID STORE` commands for a batch of flag changes.

use fluxmail_engine::Uid;
use fluxmail_proto::MessageFlags;

/// The longest uid set one command carries. Servers must take command
/// lines of 8000 bytes (RFC 7162 section 4); the rest of the line is the
/// tag, `UID STORE` and the change, under 100.
const MAX_SET_BYTES: usize = 7_000;

/// One `UID STORE` command: the uid set and the change sent for it, such as
/// `+FLAGS.SILENT (\Seen)`.
pub(crate) type Store = (String, &'static str);

/// The commands that set `\Seen` and `\Flagged` of each message to what
/// `changes` say, leaving other flags alone: the messages that gain or lose
/// each flag form four groups, one command per group (and per
/// [`MAX_SET_BYTES`] of uids in it). Nothing to change, nothing to send.
pub(crate) fn commands(changes: &[(Uid, MessageFlags)]) -> Vec<Store> {
    let mut seen = Vec::new();
    let mut unseen = Vec::new();
    let mut flagged = Vec::new();
    let mut unflagged = Vec::new();
    for (uid, flags) in changes {
        if flags.seen {
            seen.push(*uid);
        } else {
            unseen.push(*uid);
        }
        if flags.flagged {
            flagged.push(*uid);
        } else {
            unflagged.push(*uid);
        }
    }
    let mut stores = Vec::new();
    for (mut group, change) in [
        (seen, "+FLAGS.SILENT (\\Seen)"),
        (unseen, "-FLAGS.SILENT (\\Seen)"),
        (flagged, "+FLAGS.SILENT (\\Flagged)"),
        (unflagged, "-FLAGS.SILENT (\\Flagged)"),
    ] {
        group.sort_unstable();
        group.dedup();
        push(&mut stores, &group, change);
    }
    stores
}

/// Adds one command per chunk of `uids` (ascending, no duplicates).
fn push(stores: &mut Vec<Store>, uids: &[Uid], change: &'static str) {
    stores.extend(uid_sets(uids).into_iter().map(|set| (set, change)));
}

/// `uids` as IMAP sequence sets: runs of consecutive uids become `a:b`,
/// the parts are joined by commas, and a set that would pass
/// [`MAX_SET_BYTES`] starts the next one.
fn uid_sets(uids: &[Uid]) -> Vec<String> {
    let mut sets = Vec::new();
    let mut set = String::new();
    let mut run: Option<(Uid, Uid)> = None;
    for &uid in uids {
        run = match run {
            Some((first, last)) if last.checked_add(1) == Some(uid) => Some((first, uid)),
            Some(finished) => {
                append(&mut sets, &mut set, finished);
                Some((uid, uid))
            }
            None => Some((uid, uid)),
        };
    }
    if let Some(finished) = run {
        append(&mut sets, &mut set, finished);
    }
    if !set.is_empty() {
        sets.push(set);
    }
    sets
}

/// Appends the run `first..=last` to `set`, closing `set` into `sets`
/// first when it would grow too long.
fn append(sets: &mut Vec<String>, set: &mut String, (first, last): (Uid, Uid)) {
    let part = if first == last {
        first.to_string()
    } else {
        format!("{first}:{last}")
    };
    if !set.is_empty() && set.len() + 1 + part.len() > MAX_SET_BYTES {
        sets.push(std::mem::take(set));
    }
    if !set.is_empty() {
        set.push(',');
    }
    set.push_str(&part);
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::MessageFlags;

    use super::{MAX_SET_BYTES, commands, uid_sets};

    fn flags(seen: bool, flagged: bool) -> MessageFlags {
        MessageFlags {
            seen,
            flagged,
            ..MessageFlags::default()
        }
    }

    fn lines(changes: &[(u32, MessageFlags)]) -> Vec<String> {
        commands(changes)
            .into_iter()
            .map(|(set, change)| format!("{set} {change}"))
            .collect()
    }

    #[test]
    fn runs_become_ranges_and_singles_stay() {
        assert_eq!(uid_sets(&[1, 2, 3, 7]), ["1:3,7"]);
        assert_eq!(uid_sets(&[4]), ["4"]);
        assert_eq!(uid_sets(&[1, 3, 5]), ["1,3,5"]);
        assert_eq!(uid_sets(&[9, 10]), ["9:10"]);
        assert!(uid_sets(&[]).is_empty());
    }

    #[test]
    fn the_largest_uid_ends_a_run_without_overflowing() {
        assert_eq!(
            uid_sets(&[u32::MAX - 1, u32::MAX]),
            ["4294967294:4294967295"]
        );
    }

    #[test]
    fn long_sets_are_split_below_the_line_limit() {
        // Every other uid, so no run shortens the set.
        let uids: Vec<u32> = (0..4000).map(|n| 2 * n + 1).collect();
        let sets = uid_sets(&uids);
        assert!(sets.len() > 1);
        let mut joined = Vec::new();
        for set in &sets {
            assert!(set.len() <= MAX_SET_BYTES, "{} bytes", set.len());
            joined.extend(set.split(',').map(|uid| uid.parse::<u32>().unwrap()));
        }
        // Nothing lost, nothing repeated, order kept.
        assert_eq!(joined, uids);
    }

    #[test]
    fn a_batch_makes_one_command_per_group() {
        let changes = [
            (1, flags(true, false)),
            (2, flags(true, false)),
            (3, flags(true, false)),
            (7, flags(true, false)),
            (5, flags(false, false)),
        ];
        assert_eq!(
            lines(&changes),
            [
                "1:3,7 +FLAGS.SILENT (\\Seen)",
                "5 -FLAGS.SILENT (\\Seen)",
                "1:3,5,7 -FLAGS.SILENT (\\Flagged)",
            ]
        );
    }

    #[test]
    fn unsorted_and_repeated_uids_are_normalized() {
        let changes = [
            (9, flags(false, true)),
            (8, flags(false, true)),
            (9, flags(false, true)),
            (2, flags(true, true)),
        ];
        assert_eq!(
            lines(&changes),
            [
                "2 +FLAGS.SILENT (\\Seen)",
                "8:9 -FLAGS.SILENT (\\Seen)",
                "2,8:9 +FLAGS.SILENT (\\Flagged)",
            ]
        );
    }

    #[test]
    fn every_group_gets_its_own_command() {
        assert_eq!(
            lines(&[(1, flags(true, false)), (2, flags(false, true))]),
            [
                "1 +FLAGS.SILENT (\\Seen)",
                "2 -FLAGS.SILENT (\\Seen)",
                "2 +FLAGS.SILENT (\\Flagged)",
                "1 -FLAGS.SILENT (\\Flagged)",
            ]
        );
        assert_eq!(
            lines(&[(7, flags(true, true)), (8, flags(true, true))]),
            [
                "7:8 +FLAGS.SILENT (\\Seen)",
                "7:8 +FLAGS.SILENT (\\Flagged)",
            ]
        );
    }

    #[test]
    fn answered_and_draft_are_never_sent() {
        let flags = MessageFlags {
            seen: true,
            flagged: false,
            answered: true,
            draft: true,
        };
        assert_eq!(
            lines(&[(4, flags)]),
            ["4 +FLAGS.SILENT (\\Seen)", "4 -FLAGS.SILENT (\\Flagged)"]
        );
    }

    #[test]
    fn nothing_to_change_sends_nothing() {
        assert!(commands(&[]).is_empty());
    }
}
