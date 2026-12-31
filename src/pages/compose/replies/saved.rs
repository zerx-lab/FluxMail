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

impl Opening {
    fn same_reply(&self, stamp: DraftStamp, current: &ReplyActivity) -> bool {
        stamp.follows(self.stamp)
            && current.account == self.first.account
            && current
                .parent
                .as_ref()
                .is_some_and(|parent| !parent.trim().is_empty())
            && current.parent == self.first.parent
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
