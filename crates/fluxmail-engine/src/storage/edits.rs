//! What a person changed of a message's flags and keywords that its server
//! has yet to learn. Every [`Storage`](crate::Storage) keeps it by these
//! rules.

use fluxmail_proto::MessageFlags;

/// The flags and keywords of a message that differ here from what its server
/// was last known to have.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlagEdits {
    /// The flags changed here: `true` marks one, whose new value is the
    /// message's own.
    pub flags: MessageFlags,
    /// Keywords the message has here and not on the server, sorted.
    pub added: Vec<String>,
    /// Keywords the message has on the server and not here, sorted.
    pub removed: Vec<String>,
    /// The message was changed before edits were kept: which of its flags
    /// and keywords changed is not known, so all of them count as edited
    /// until the server's are.
    pub unsure: bool,
}

impl FlagEdits {
    /// Whether the server has everything.
    pub fn is_empty(&self) -> bool {
        self.flags == MessageFlags::default()
            && self.added.is_empty()
            && self.removed.is_empty()
            && !self.unsure
    }

    /// Records that the flags went from `before` to `after`: a change the
    /// server has to be told (`dirty`), or one it knows.
    pub fn change_flags(&mut self, before: MessageFlags, after: MessageFlags, dirty: bool) {
        let unsure = self.unsure;
        self.flags = zip(
            self.flags,
            zip(before, after, |before, after| before != after),
            |edited, changed| match (changed, dirty) {
                (false, _) => edited,
                // Changing an edited flag gives it back the server's value.
                (true, true) => unsure || !edited,
                (true, false) => false,
            },
        );
    }

    /// Records that the keywords went from `before` to `after`, as
    /// [`change_flags`](Self::change_flags) does for flags.
    pub fn change_keywords(&mut self, before: &[String], after: &[String], dirty: bool) {
        for gone in before.iter().filter(|keyword| !holds(after, keyword)) {
            let was_added = take(&mut self.added, gone);
            if dirty && (self.unsure || !was_added) {
                put(&mut self.removed, gone);
            }
        }
        for new in after.iter().filter(|keyword| !holds(before, keyword)) {
            let was_removed = take(&mut self.removed, new);
            if dirty && (self.unsure || !was_removed) {
                put(&mut self.added, new);
            }
        }
    }

    /// Records that the server has what `sent` carried of a message whose
    /// flags were `sent_flags` then and are `flags` and `keywords` now. What
    /// changed since stays edited.
    pub fn settle(
        &mut self,
        sent: &Self,
        sent_flags: MessageFlags,
        flags: MessageFlags,
        keywords: &[String],
    ) {
        let changed = zip(sent_flags, flags, |sent, now| sent != now);
        self.flags = pick(sent.flags, changed, self.flags);
        for keyword in &sent.added {
            if holds(keywords, keyword) {
                take(&mut self.added, keyword);
            } else {
                put(&mut self.removed, keyword);
            }
        }
        for keyword in &sent.removed {
            if holds(keywords, keyword) {
                put(&mut self.added, keyword);
            } else {
                take(&mut self.removed, keyword);
            }
        }
        self.unsure &= !sent.unsure;
    }

    /// The flags and keywords of a message that has `flags` and `keywords`
    /// now, once its server refused these edits, sent when it had the flags
    /// `sent`: what the server was last known to have where they were made,
    /// and what is there now elsewhere.
    pub fn undo(
        &self,
        sent: MessageFlags,
        flags: MessageFlags,
        keywords: &[String],
    ) -> (MessageFlags, Vec<String>) {
        let server = zip(sent, sent, |sent, _| !sent);
        let kept = keywords
            .iter()
            .filter(|keyword| !holds(&self.added, keyword));
        let returned = self
            .removed
            .iter()
            .filter(|keyword| !holds(keywords, keyword));
        (
            pick(self.flags, server, flags),
            kept.chain(returned).cloned().collect(),
        )
    }

    /// The flags and keywords of a message that has `flags` here when its
    /// server has `server` and `keywords`: the server's, with these edits
    /// made to them. Forgets the edits the server has by now.
    pub fn merge(
        &mut self,
        flags: MessageFlags,
        server: MessageFlags,
        keywords: &[String],
    ) -> (MessageFlags, Vec<String>) {
        let merged = pick(self.flags, flags, server);
        self.flags = zip(merged, server, |merged, server| merged != server);
        self.added.retain(|keyword| !holds(keywords, keyword));
        self.removed.retain(|keyword| holds(keywords, keyword));
        self.unsure = false;
        let mut kept: Vec<String> = keywords
            .iter()
            .filter(|keyword| !holds(&self.removed, keyword))
            .chain(&self.added)
            .cloned()
            .collect();
        kept.sort_unstable();
        kept.dedup();
        (merged, kept)
    }

    /// The `keywords` of a message once its server has given each first name
    /// of `renamed` the second one. All change at once, so names can be
    /// swapped. An edit of a renamed keyword becomes one of its new name.
    pub fn rename_keywords(
        &mut self,
        keywords: &[String],
        renamed: &[(String, String)],
    ) -> Vec<String> {
        self.added = rename(&self.added, renamed);
        self.removed = rename(&self.removed, renamed);
        rename(keywords, renamed)
    }
}

fn rename(keywords: &[String], renamed: &[(String, String)]) -> Vec<String> {
    let mut names: Vec<String> = keywords
        .iter()
        .map(|keyword| {
            renamed
                .iter()
                .find(|(from, _)| from.eq_ignore_ascii_case(keyword))
                .map_or(keyword, |(_, to)| to)
                .clone()
        })
        .collect();
    names.sort_unstable();
    names.dedup();
    names
}

fn zip(left: MessageFlags, right: MessageFlags, with: impl Fn(bool, bool) -> bool) -> MessageFlags {
    MessageFlags {
        seen: with(left.seen, right.seen),
        flagged: with(left.flagged, right.flagged),
        answered: with(left.answered, right.answered),
        draft: with(left.draft, right.draft),
        forwarded: with(left.forwarded, right.forwarded),
    }
}

/// Of each flag, `yes` where `mask` is set and `no` elsewhere.
fn pick(mask: MessageFlags, yes: MessageFlags, no: MessageFlags) -> MessageFlags {
    zip(
        zip(mask, yes, |mask, yes| mask && yes),
        zip(mask, no, |mask, no| !mask && no),
        |yes, no| yes || no,
    )
}

/// Whether `keywords` has `keyword`, regardless of case as on a server.
fn holds(keywords: &[String], keyword: &str) -> bool {
    keywords
        .iter()
        .any(|held| held.eq_ignore_ascii_case(keyword))
}

fn put(keywords: &mut Vec<String>, keyword: &str) {
    if !holds(keywords, keyword) {
        keywords.push(keyword.to_owned());
        keywords.sort_unstable();
    }
}

fn take(keywords: &mut Vec<String>, keyword: &str) -> bool {
    let before = keywords.len();
    keywords.retain(|held| !held.eq_ignore_ascii_case(keyword));
    keywords.len() != before
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEEN: MessageFlags = MessageFlags {
        seen: true,
        flagged: false,
        answered: false,
        draft: false,
        forwarded: false,
    };
    const FLAGGED: MessageFlags = MessageFlags {
        seen: false,
        flagged: true,
        ..SEEN
    };
    const BOTH: MessageFlags = MessageFlags {
        flagged: true,
        ..SEEN
    };
    const NONE: MessageFlags = MessageFlags {
        seen: false,
        ..SEEN
    };

    fn words(names: &[&str]) -> Vec<String> {
        names.iter().map(|&name| name.to_owned()).collect()
    }

    #[test]
    fn a_change_taken_back_leaves_nothing_to_send() {
        let mut edits = FlagEdits::default();
        edits.change_flags(NONE, SEEN, true);
        edits.change_keywords(&words(&["a"]), &words(&["b"]), true);
        assert_eq!(edits.flags, SEEN);
        assert_eq!(
            (edits.added.clone(), edits.removed.clone()),
            (words(&["b"]), words(&["a"]))
        );
        edits.change_flags(SEEN, NONE, true);
        edits.change_keywords(&words(&["b"]), &words(&["A"]), true);
        assert!(edits.is_empty());
    }

    #[test]
    fn a_change_the_server_knows_leaves_the_other_edits() {
        let mut edits = FlagEdits::default();
        edits.change_flags(NONE, FLAGGED, true);
        edits.change_keywords(&[], &words(&["mine"]), true);
        edits.change_flags(FLAGGED, BOTH, false);
        edits.change_keywords(&words(&["mine"]), &words(&["mine", "theirs"]), false);
        assert_eq!(edits.flags, FLAGGED);
        assert_eq!(edits.added, words(&["mine"]));
    }

    #[test]
    fn what_changes_while_edits_are_sent_stays_edited() {
        let mut edits = FlagEdits::default();
        edits.change_flags(NONE, BOTH, true);
        edits.change_keywords(&words(&["old"]), &words(&["new"]), true);
        let sent = edits.clone();
        // Taken back, and another flag changed, before the answer.
        edits.change_flags(BOTH, FLAGGED, true);
        edits.change_keywords(&words(&["new"]), &words(&["old"]), true);
        assert_eq!(edits.flags, FLAGGED);
        edits.settle(&sent, BOTH, FLAGGED, &words(&["old"]));
        assert_eq!(edits.flags, SEEN);
        assert_eq!(
            (edits.added, edits.removed),
            (words(&["old"]), words(&["new"]))
        );
    }

    #[test]
    fn refused_edits_are_undone_without_what_changed_since() {
        let mut edits = FlagEdits::default();
        edits.change_flags(NONE, SEEN, true);
        edits.change_keywords(&words(&["old"]), &words(&["new"]), true);
        let sent = edits.clone();
        // Another flag and keyword changed before the refusal.
        let now = words(&["later", "new"]);
        edits.change_flags(SEEN, BOTH, true);
        edits.change_keywords(&words(&["new"]), &now, true);

        let (flags, mut keywords) = sent.undo(SEEN, BOTH, &now);
        keywords.sort_unstable();
        assert_eq!((flags, &keywords), (FLAGGED, &words(&["later", "old"])));
        edits.change_flags(BOTH, flags, true);
        edits.change_keywords(&now, &keywords, true);
        assert_eq!(
            edits,
            FlagEdits {
                flags: FLAGGED,
                added: words(&["later"]),
                ..FlagEdits::default()
            }
        );
    }

    #[test]
    fn the_servers_state_is_taken_except_where_edited() {
        let mut edits = FlagEdits::default();
        edits.change_flags(NONE, FLAGGED, true);
        edits.change_keywords(&words(&["a", "b"]), &words(&["b", "c"]), true);
        let (flags, keywords) = edits.merge(FLAGGED, SEEN, &words(&["a", "d"]));
        assert_eq!(flags, BOTH);
        assert_eq!(keywords, words(&["c", "d"]));
        assert_eq!(edits.flags, FLAGGED);
        // The server has caught up.
        let merged = edits.merge(flags, BOTH, &words(&["c", "d"]));
        assert_eq!(merged, (BOTH, words(&["c", "d"])));
        assert!(edits.is_empty());
    }

    #[test]
    fn a_message_changed_before_edits_were_kept_counts_as_edited_throughout() {
        let all = zip(NONE, NONE, |_, _| true);
        let mut edits = FlagEdits {
            flags: all,
            added: words(&["a"]),
            removed: Vec::new(),
            unsure: true,
        };
        edits.change_flags(NONE, SEEN, true);
        edits.change_keywords(&words(&["a"]), &[], true);
        assert_eq!(edits.flags, all);
        assert_eq!(edits.removed, words(&["a"]));
        let sent = edits.clone();
        edits.settle(&sent, SEEN, SEEN, &[]);
        assert!(edits.is_empty());
    }

    #[test]
    fn renamed_keywords_can_swap_names() {
        let mut edits = FlagEdits {
            added: words(&["a"]),
            removed: words(&["b"]),
            ..FlagEdits::default()
        };
        let swap = [
            ("a".to_owned(), "b".to_owned()),
            ("b".to_owned(), "a".to_owned()),
        ];
        let keywords = edits.rename_keywords(&words(&["a", "c"]), &swap);
        assert_eq!(keywords, words(&["b", "c"]));
        assert_eq!((edits.added, edits.removed), (words(&["b"]), words(&["a"])));
    }
}
