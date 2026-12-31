//! Pair messages with the local data left behind when a JMAP mailbox
//! closed. A sync can bring back only some labels of the same message.

use std::collections::BTreeMap;

use fluxmail_proto::{MessageId, ServerSettings};

/// The JMAP mailbox that settings of another protocol replace, and so what
/// becomes of what this device knows of it. Either way the account no longer
/// has it open: its name, left behind, would keep any other JMAP login from
/// ever connecting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftMailbox {
    /// The login's default one, which the next protocol reads too: its data
    /// stays with the account for the new copies to claim.
    Own,
    /// One chosen among the login's mailboxes, possibly another person's:
    /// its data is parked under its name.
    Chosen,
}

impl LeftMailbox {
    /// `None` unless the settings go from JMAP to another protocol.
    pub fn of(previous: Option<&ServerSettings>, next: &ServerSettings) -> Option<Self> {
        match (previous, next) {
            (Some(ServerSettings::Jmap(jmap)), next)
                if !matches!(next, ServerSettings::Jmap(_)) =>
            {
                Some(if jmap.account_id.is_some() {
                    Self::Chosen
                } else {
                    Self::Own
                })
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Strength {
    Header,
    Server,
    Original,
}

/// The unique strongest match for each key. A tie leaves it undecided
/// until another round brings back a better match.
fn choose<K: Ord, V: Copy>(
    choices: &mut BTreeMap<K, (Strength, Option<V>)>,
    key: K,
    strength: Strength,
    value: Option<V>,
) {
    choices
        .entry(key)
        .and_modify(|best| {
            if strength > best.0 {
                *best = (strength, value);
            } else if strength == best.0 {
                best.1 = None;
            }
        })
        .or_insert((strength, value));
}

/// Resolves the candidates of one open mailbox for
/// [`Storage::restore_parked`](crate::Storage::restore_parked).
#[derive(Default)]
pub struct ParkedMatches<P> {
    targets: BTreeMap<P, (Strength, Option<MessageId>)>,
}

impl<P: Copy + Ord> ParkedMatches<P> {
    /// The sender and date must match, and either the server ID or the
    /// Message-ID. `same_server` is None if either server ID is absent.
    /// Private data means a local task, expense or unsubscribe request.
    pub fn consider(
        &mut self,
        parked: P,
        message: MessageId,
        same_server: Option<bool>,
        same_folder: bool,
        private: bool,
        occupied: bool,
    ) {
        let strength = match same_server {
            Some(true) if same_folder => Strength::Original,
            Some(true) => Strength::Server,
            // Older tags and snoozes can survive a changed server ID.
            // Never attach private notes to a different server message.
            Some(false) if private => return,
            _ => Strength::Header,
        };
        // Only the original label can merge with edits already made
        // there. A partial round may already have restored another label
        // to this copy. Never consume a second record on the next round.
        let available = strength == Strength::Original || !private || !occupied;
        choose(
            &mut self.targets,
            parked,
            strength,
            available.then_some(message),
        );
    }

    /// A target takes every row of its original, which was parked again each
    /// time the mailbox closed before it was restored. Of weaker matches it
    /// takes one row at most, even if it is the only known label for several
    /// parked copies.
    #[must_use]
    pub fn resolve(self) -> BTreeMap<P, MessageId> {
        let mut back = BTreeMap::new();
        let mut rivals = BTreeMap::new();
        for (parked, (strength, target)) in self.targets {
            if let Some(id) = target {
                if strength == Strength::Original {
                    back.insert(parked, id);
                }
                choose(&mut rivals, id, strength, Some(parked));
            }
        }
        back.extend(
            rivals
                .into_iter()
                .filter_map(|(id, (_, parked))| Some((parked?, id))),
        );
        back
    }
}
