//! Pages of what a scope lists and of what senders have in a kind of folder,
//! continued by date and id.

use std::collections::BTreeSet;

use fluxmail_proto::{
    CorrespondenceCursor, CorrespondencePage, MessageSummary, ScopePage, ScopePageRequest,
    SenderCopies, sender_key,
};

use super::Engine;
use crate::Error;

impl Engine {
    pub(super) fn scope_page(&self, request: &ScopePageRequest) -> Result<ScopePage, Error> {
        let limit = request.limit.min(Self::MAX_PAGE_SIZE);
        let storage = self.shared.lock()?;
        let counts = request
            .counted
            .then(|| storage.scope_counts(request.scope, &request.pick))
            .transpose()?;
        let mut messages = if limit == 0 {
            Vec::new()
        } else {
            storage.scope_page(request.scope, &request.pick, request.after, limit + 1)?
        };
        let next = cut_page(&mut messages, limit);
        Ok(ScopePage {
            messages,
            next,
            counts,
        })
    }

    pub(super) fn sender_copies(
        &self,
        request: &SenderCopies,
    ) -> Result<CorrespondencePage, Error> {
        let limit = request.limit.min(Self::MAX_PAGE_SIZE);
        let senders: BTreeSet<String> = request
            .senders
            .iter()
            .map(|sender| sender_key(sender))
            .filter(|sender| !sender.is_empty())
            .collect();
        let senders: Vec<String> = senders.into_iter().collect();
        let mut messages = if limit == 0 || senders.is_empty() {
            Vec::new()
        } else {
            self.shared
                .lock()?
                .sender_copies(&senders, request.role, request.after, limit + 1)?
        };
        let next = cut_page(&mut messages, limit);
        Ok(CorrespondencePage { messages, next })
    }
}

/// Drops the row read past `limit`, which tells that more follow, and says
/// where they do.
fn cut_page(messages: &mut Vec<MessageSummary>, limit: u32) -> Option<CorrespondenceCursor> {
    if !u32::try_from(messages.len()).is_ok_and(|count| count > limit) {
        return None;
    }
    messages.pop();
    messages.last().map(|message| CorrespondenceCursor {
        date: message.date,
        id: message.id,
    })
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::{
        MailboxRole, MessageScope, Query, Response, ScopeCounts, ScopePage, ScopePageRequest,
        ScopePick, SenderCopies, SenderGrouping,
    };

    use crate::engine::rig::{Rig, server};
    use crate::testing::unseen;

    fn rig(senders: &[&str]) -> Rig {
        let fx = server();
        for (index, from) in senders.iter().enumerate() {
            let raw = format!(
                "From: {from}\r\nTo: ada@example.com\r\nSubject: m{index}\r\n\r\nHello\r\n"
            );
            fx.server.deliver_raw("INBOX", raw.as_bytes(), unseen());
        }
        Rig::new(fx)
    }

    fn page(rig: &Rig, request: ScopePageRequest) -> ScopePage {
        match rig.engine.query(Query::ScopePage(request)).unwrap() {
            Response::ScopePage(page) => page,
            other => panic!("answered {other:?}"),
        }
    }

    #[test]
    fn a_group_is_paged_with_its_counts_and_says_when_it_ends() {
        let rig = rig(&[
            "Eve <eve@one.example>",
            "Bob <bob@two.example>",
            "Eve <EVE@one.example>",
            "Ann <ann@one.example>",
        ]);
        let mut request = ScopePageRequest {
            scope: MessageScope::Role(MailboxRole::Inbox),
            pick: ScopePick::Group {
                by: SenderGrouping::Domain,
                key: "one.example".to_owned(),
            },
            after: None,
            limit: 2,
            counted: true,
        };
        let first = page(&rig, request.clone());
        assert_eq!(first.messages.len(), 2);
        assert_eq!(
            first.counts,
            Some(ScopeCounts {
                total: 3,
                unread: 3,
                highest: first.messages.iter().map(|message| message.id).max(),
            })
        );
        assert!(first.next.is_some());
        request.after = first.next;
        request.counted = false;
        let last = page(&rig, request.clone());
        assert_eq!(last.messages.len(), 1);
        assert_eq!((last.next, last.counts), (None, None));
        // Exactly full is not "more".
        request.after = None;
        request.limit = 3;
        assert_eq!(page(&rig, request).next, None);
    }

    #[test]
    fn senders_are_compared_by_key_and_blanks_name_nobody() {
        let rig = rig(&["Eve <eve@one.example>", "nobody"]);
        let copies = |senders: &[&str]| {
            let request = SenderCopies {
                senders: senders.iter().map(|&sender| sender.to_owned()).collect(),
                role: MailboxRole::Inbox,
                after: None,
                limit: 10,
            };
            match rig.engine.query(Query::SenderCopies(request)).unwrap() {
                Response::SenderCopies(page) => page.messages.len(),
                other => panic!("answered {other:?}"),
            }
        };
        assert_eq!(copies(&[" EVE@one.example "]), 1);
        assert_eq!(copies(&[" ", ""]), 0);
    }
}
