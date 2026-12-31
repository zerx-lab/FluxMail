//! A colleague can answer a shared mailbox while the composer is open.
//! The inline hint is advisory. Sending always reads a fresh snapshot.
use crate::{
    nav::{Nav, ensure_nav},
    store::{Message, Store},
    ui,
};
use fluxmail_proto::{Draft, MessageId, ReplyActivity, SyncState};
use nsh_core::prelude::*;
use std::rc::Rc;

#[derive(Clone, Copy)]
pub(super) struct Replies {
    nav: Nav,
    seen: Signal<Option<Rc<ReplyActivity>>>,
}

fn counts(current: &ReplyActivity) -> String {
    nsh_core::t!(
        "compose.replies.found",
        sent = current.sent.len(),
        queued = current.queued.len()
    )
}

fn incomplete(store: Store, current: &ReplyActivity) -> bool {
    !current.comparable
        || !store
            .account_sync(current.account)
            .is_some_and(|state| state.state == SyncState::Idle)
}

fn newly_arrived(current: &ReplyActivity, prior: Option<&ReplyActivity>) -> bool {
    prior.is_some_and(|prior| {
        current.original == prior.original
            && current.account == prior.account
            && (current.sent.iter().any(|sent| !prior.sent.contains(sent))
                || current.queued.iter().any(|id| !prior.queued.contains(id)))
    })
}

impl Replies {
    pub(super) fn watch(store: Store, quote: Signal<Option<Rc<Draft>>>) -> Self {
        let seen = signal(None);
        let source = computed(move || quote.with(|draft| draft.as_ref()?.reply_of));
        effect(move || {
            seen.set(None);
            if let Some(id) = source.get() {
                spawn(async move {
                    if let Ok(found) = store.reply_activity(id).await
                        && source.try_get() == Some(Some(id))
                    {
                        seen.try_set(Some(Rc::new(found)));
                    }
                });
            }
        });
        Self {
            nav: ensure_nav(),
            seen,
        }
    }

    pub(super) fn snapshot(self, source: MessageId) -> Option<Rc<ReplyActivity>> {
        self.seen
            .try_get()
            .flatten()
            .filter(|previous| previous.original == source)
    }

    pub(super) fn banner(self, store: Store, quote: Signal<Option<Rc<Draft>>>) -> impl IntoElement {
        dynamic(move || {
            let original = quote.with(|draft| draft.as_ref()?.reply_of)?;
            let found = self
                .seen
                .get()
                .filter(|activity| activity.original == original);
            let mut parts = Vec::new();
            if let Some(activity) = found.as_deref()
                && (!activity.sent.is_empty() || !activity.queued.is_empty())
            {
                parts.push(counts(activity));
            }
            if found
                .as_deref()
                .is_none_or(|activity| incomplete(store, activity))
            {
                parts.push(nsh_core::t!("compose.replies.unknown"));
            }
            (!parts.is_empty()).then(|| view().px_5().py_1().child(ui::note(parts.join(" "))))
        })
    }

    pub(super) async fn review(
        self,
        store: Store,
        original: MessageId,
        prior: Option<Rc<ReplyActivity>>,
    ) -> Result<Option<ReplyActivity>, Message> {
        let current = store.reply_activity(original).await?;
        self.seen.try_set(Some(Rc::new(current.clone())));
        if current.sent.is_empty() && current.queued.is_empty() {
            return Ok(Some(current));
        }
        let title = if newly_arrived(&current, prior.as_deref()) {
            nsh_core::t!("compose.replies.new")
        } else {
            nsh_core::t!("compose.replies.title")
        };
        let latest = current.sent.last().copied();
        let mut lines = vec![counts(&current)];
        if let Some(sent) = latest {
            lines.push(nsh_core::t!(
                "compose.replies.recent",
                date = ui::full_date(sent.date),
                time = ui::day_time(sent.date)
            ));
        }
        if incomplete(store, &current) {
            lines.push(nsh_core::t!("compose.replies.unknown"));
        }
        lines.push(nsh_core::t!("compose.replies.keep_hint"));
        let inspect = if latest.is_some() {
            "compose.replies.view"
        } else {
            "compose.replies.pending"
        };
        let answer = ui::choose_text(
            title,
            lines.join("\n"),
            [
                ("inspect", inspect),
                ("keep", "compose.replies.keep"),
                ("send", "compose.replies.send"),
            ],
        )
        .await?;
        match answer.as_deref() {
            Some("send") => Ok(Some(current)),
            Some("inspect") => {
                if let Some(reply) = latest {
                    self.nav
                        .open_reader(reply.id, nsh_core::t!("compose.replies.copy").into());
                } else {
                    let mut details = Vec::new();
                    for item in store
                        .current_outbox()
                        .await?
                        .into_iter()
                        .filter(|item| {
                            item.account == current.account && current.queued.contains(&item.id)
                        })
                        .take(5)
                    {
                        let at = item
                            .scheduled
                            .map_or(item.queued_at, |schedule| schedule.at);
                        let key = if item.scheduled.is_some() {
                            "compose.replies.scheduled"
                        } else {
                            "compose.replies.queued"
                        };
                        details.push(nsh_core::t!(
                            key,
                            date = ui::full_date(at),
                            time = ui::day_time(at),
                            subject = item.subject
                        ));
                    }
                    if details.is_empty() {
                        details.push(nsh_core::t!("compose.replies.changed"));
                    }
                    ui::confirm_text(
                        nsh_core::t!("compose.replies.pending"),
                        details.join("\n"),
                        "compose.replies.keep",
                    )
                    .await?;
                }
                Ok(None)
            }
            _ => Ok(None),
        }
    }
}
