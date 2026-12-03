//! `UID STORE` commands for a batch of flag changes.

use std::collections::HashMap;

use fluxmail_engine::{FlagUpdate, RemoteError, Uid};

use crate::error::protocol;

/// Messages that get the same change: the flags and keywords to add, the
/// ones to clear, and the mod-sequence they must not have outlived.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Batch {
    pub(crate) uids: Vec<Uid>,
    /// Flags and keywords as IMAP names (`\Seen`, `$Forwarded`, `$Junk`).
    pub(crate) add: Vec<String>,
    pub(crate) remove: Vec<String>,
    pub(crate) unchanged_since: Option<u64>,
}

type Key = (Vec<String>, Vec<String>, Option<u64>);

/// Groups `updates` by what they change, in the order the groups first
/// appear. An update that changes nothing is dropped. A keyword both added
/// and removed by one update is removed.
pub(crate) fn batches(updates: &[FlagUpdate]) -> Result<Vec<Batch>, RemoteError> {
    let mut batches: Vec<Batch> = Vec::new();
    let mut index: HashMap<Key, usize> = HashMap::new();
    for update in updates {
        let (add, remove) = atoms(update)?;
        if add.is_empty() && remove.is_empty() {
            continue;
        }
        let key = (add, remove, update.unchanged_since);
        match index.get(&key).and_then(|at| batches.get_mut(*at)) {
            Some(batch) => batch.uids.push(update.uid),
            None => {
                index.insert(key.clone(), batches.len());
                batches.push(Batch {
                    uids: vec![update.uid],
                    add: key.0,
                    remove: key.1,
                    unchanged_since: key.2,
                });
            }
        }
    }
    Ok(batches)
}

/// The flags to add and to clear for one update.
fn atoms(update: &FlagUpdate) -> Result<(Vec<String>, Vec<String>), RemoteError> {
    let mut add = Vec::new();
    let mut remove = Vec::new();
    let system = [
        (update.seen, "\\Seen"),
        (update.flagged, "\\Flagged"),
        (update.answered, "\\Answered"),
        (update.draft, "\\Draft"),
        (update.forwarded, "$Forwarded"),
    ];
    for (change, name) in system {
        match change {
            Some(true) => add.push(name.to_owned()),
            Some(false) => remove.push(name.to_owned()),
            None => {}
        }
    }
    for keyword in update.add_keywords.iter().chain(&update.remove_keywords) {
        if !is_keyword(keyword) {
            return Err(protocol(format!(
                "{keyword:?} is not a keyword IMAP can carry"
            )));
        }
    }
    for keyword in &update.remove_keywords {
        if !has_keyword(&remove, keyword) {
            remove.push(keyword.clone());
        }
    }
    for keyword in &update.add_keywords {
        if !has_keyword(&remove, keyword) && !has_keyword(&add, keyword) {
            add.push(keyword.clone());
        }
    }
    Ok((add, remove))
}

fn has_keyword(keywords: &[String], name: &str) -> bool {
    keywords
        .iter()
        .any(|keyword| keyword.eq_ignore_ascii_case(name))
}

/// Whether `keyword` is an IMAP atom (RFC 3501 section 9) that is no system
/// flag: printable ASCII without the atom specials `( ) { SP % * " \ ]`.
pub(crate) fn is_keyword(keyword: &str) -> bool {
    !keyword.is_empty()
        && keyword.chars().all(|c| {
            c.is_ascii_graphic() && !matches!(c, '(' | ')' | '{' | '%' | '*' | '"' | '\\' | ']')
        })
}

#[cfg(test)]
mod tests {
    use fluxmail_engine::FlagUpdate;
    use fluxmail_proto::MessageFlags;

    use super::{Batch, batches, is_keyword};

    fn seen_and_flagged(seen: bool, flagged: bool) -> MessageFlags {
        MessageFlags {
            seen,
            flagged,
            ..MessageFlags::default()
        }
    }

    #[test]
    fn messages_with_the_same_change_share_a_batch() {
        let updates = [
            FlagUpdate::seen_and_flagged(7, seen_and_flagged(true, true)),
            FlagUpdate::seen_and_flagged(8, seen_and_flagged(true, true)),
            FlagUpdate::seen_and_flagged(9, seen_and_flagged(true, false)),
            FlagUpdate::seen_and_flagged(10, seen_and_flagged(true, true)),
        ];
        assert_eq!(
            batches(&updates).unwrap(),
            [
                Batch {
                    uids: vec![7, 8, 10],
                    add: vec!["\\Seen".to_owned(), "\\Flagged".to_owned()],
                    remove: vec![],
                    unchanged_since: None,
                },
                Batch {
                    uids: vec![9],
                    add: vec!["\\Seen".to_owned()],
                    remove: vec!["\\Flagged".to_owned()],
                    unchanged_since: None,
                },
            ]
        );
    }

    #[test]
    fn answered_draft_forwarded_and_keywords_are_modelled() {
        let update = FlagUpdate {
            uid: 4,
            answered: Some(true),
            draft: Some(false),
            forwarded: Some(true),
            add_keywords: ["$label1", "$LABEL1", "$junk"].map(str::to_owned).into(),
            remove_keywords: ["$Junk", "$JUNK", "$NotJunk"].map(str::to_owned).into(),
            unchanged_since: Some(99),
            ..FlagUpdate::default()
        };
        let batches = batches(&[update]).unwrap();
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].add, ["\\Answered", "$Forwarded", "$label1"]);
        assert_eq!(batches[0].remove, ["\\Draft", "$Junk", "$NotJunk"]);
        assert_eq!(batches[0].unchanged_since, Some(99));
    }

    #[test]
    fn updates_that_change_nothing_send_nothing() {
        assert!(batches(&[]).unwrap().is_empty());
        let nothing = FlagUpdate {
            uid: 1,
            ..FlagUpdate::default()
        };
        assert!(batches(&[nothing]).unwrap().is_empty());
    }

    #[test]
    fn different_mod_sequences_do_not_share_a_batch() {
        let update = |uid, unchanged_since| FlagUpdate {
            uid,
            seen: Some(true),
            unchanged_since,
            ..FlagUpdate::default()
        };
        let planned =
            batches(&[update(1, Some(5)), update(2, Some(6)), update(3, Some(5))]).unwrap();
        assert_eq!(planned.len(), 2);
        assert_eq!(planned[0].uids, [1, 3]);
    }

    #[test]
    fn keywords_must_be_atoms() {
        for good in ["$Junk", "$label1", "Work", "a.b-c"] {
            assert!(is_keyword(good), "{good}");
        }
        for bad in [
            "",
            "two words",
            "a(b",
            "a\"b",
            "\\Seen",
            "a]b",
            "ünï",
            "a%b",
            "a*b",
            "a\nb",
        ] {
            assert!(!is_keyword(bad), "{bad:?}");
        }
        let update = FlagUpdate {
            uid: 1,
            add_keywords: vec!["no good".to_owned()],
            ..FlagUpdate::default()
        };
        assert!(batches(&[update]).is_err());
    }
}
