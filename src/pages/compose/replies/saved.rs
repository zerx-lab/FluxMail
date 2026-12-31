//! The server may replace a draft with a new message each time it is saved.
//! A changed ID alone is neither evidence of a different conversation nor
//! permission to reuse a previous comparison.
use std::rc::Rc;

use fluxmail_proto::{ReplyActivity, ReplySource};

use crate::store::DraftStamp;

#[derive(Clone)]
pub(super) struct Opening {
    stamp: DraftStamp,
    first: Rc<ReplyActivity>,
    was_complete: bool,
}

fn same_parent(first: &ReplyActivity, current: &ReplyActivity) -> bool {
    current.account == first.account
        && current
            .parent
            .as_ref()
            .is_some_and(|parent| !parent.trim().is_empty())
        && current.parent == first.parent
}

impl Opening {
    fn same_reply(&self, stamp: DraftStamp, current: &ReplyActivity) -> bool {
        stamp.follows(self.stamp) && same_parent(&self.first, current)
    }

    pub(super) fn observe(
        opening: &mut Option<Self>,
        stamp: Option<DraftStamp>,
        current: &Rc<ReplyActivity>,
    ) {
        if matches!(current.source, ReplySource::Original(_)) {
            *opening = None;
            return;
        }
        // A read of the disappearing draft may finish between its removal
        // and the save receipt. It cannot supersede the last valid result.
        let Some(stamp) = stamp else { return };
        if current
            .parent
            .as_ref()
            .is_none_or(|parent| parent.trim().is_empty())
        {
            *opening = None;
            return;
        }
        if let Some(previous) = opening
            && previous.same_reply(stamp, current)
        {
            previous.was_complete |= current.comparable;
        } else {
            *opening = Some(Self {
                stamp,
                first: Rc::clone(current),
                was_complete: current.comparable,
            });
        }
    }

    pub(super) fn compare(
        self,
        stamp: Option<DraftStamp>,
        current: &ReplyActivity,
    ) -> Option<(Rc<ReplyActivity>, bool)> {
        self.same_reply(stamp?, current)
            .then_some((self.first, self.was_complete))
    }
}

#[test]
fn identical_parent_headers_are_scoped_to_one_account_and_must_be_present() {
    use fluxmail_proto::{AccountId, MessageId};

    let reply = |account, id, parent: Option<&str>| ReplyActivity {
        source: ReplySource::SavedDraft(MessageId::new(id)),
        account: AccountId::new(account),
        parent: parent.map(str::to_owned),
        sent: Vec::new(),
        queued: Vec::new(),
        sent_elsewhere: Vec::new(),
        comparable: false,
        history_gap: None,
    };
    let ticket = Some("ticket@example.org");
    let first = reply(1, 6, ticket);
    assert!(same_parent(&first, &reply(1, 7, ticket)));
    assert!(!same_parent(&first, &reply(2, 7, ticket)));
    for missing in [None, Some(""), Some("  ")] {
        assert!(!same_parent(&reply(1, 6, missing), &reply(1, 7, missing)));
    }
}
