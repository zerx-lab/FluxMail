//! A colleague can answer a shared mailbox while the composer is open.
//! The inline hint is advisory. Sending always reads a fresh snapshot.
use crate::{
    nav::{Nav, ensure_nav},
    store::{Message, Store},
    ui,
};
use fluxmail_proto::{ComposeId, Draft, OutboxState, ReplyActivity, ReplyHistoryGap, ReplySource};
use nsh_core::prelude::*;
use std::rc::Rc;

#[derive(Clone, Copy)]
pub(super) struct Replies {
    nav: Nav,
    compose: ComposeId,
    seen: Signal<Option<Rc<ReplyActivity>>>,
}

pub(super) enum Review {
    Keep,
    Send(Option<ReplyActivity>),
}

fn counts(current: &ReplyActivity) -> String {
    if !current.sent_elsewhere.is_empty() {
        return nsh_core::t!(
            "compose.replies.across_accounts",
            sent = current.sent.len(),
            other = current.sent_elsewhere.len(),
            queued = current.queued.len()
        );
    }
    nsh_core::t!(
        "compose.replies.found",
        sent = current.sent.len(),
        queued = current.queued.len()
    )
}

fn unknown(activity: Option<&ReplyActivity>) -> String {
    let key = match activity.and_then(|review| review.history_gap) {
        Some(ReplyHistoryGap::NoSent) => "compose.replies.no_sent",
        Some(ReplyHistoryGap::Unreadable) => "compose.replies.unreadable",
        Some(ReplyHistoryGap::NotSynced) => "compose.replies.not_synced",
        Some(ReplyHistoryGap::OlderMessages) => "compose.replies.older",
        None => "compose.replies.unknown",
    };
    nsh_core::t!(key)
}

fn newly_arrived(current: &ReplyActivity, prior: Option<&ReplyActivity>) -> bool {
    prior.is_some_and(|prior| {
        current.source == prior.source
            && current.parent == prior.parent
            && current.account == prior.account
            && (current.sent.iter().any(|sent| !prior.sent.contains(sent))
                || current
                    .sent_elsewhere
                    .iter()
                    .any(|id| !prior.sent_elsewhere.contains(id))
                || current.queued.iter().any(|id| !prior.queued.contains(id)))
    })
}

impl Replies {
    pub(super) fn watch(
        store: Store,
        compose: ComposeId,
        quote: Signal<Option<Rc<Draft>>>,
    ) -> Self {
        let seen = signal(None);
        let source = computed(move || {
            store.reply_source(compose, quote.with(|draft| draft.as_ref()?.reply_of))
        });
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
            compose,
            seen,
        }
    }

    fn snapshot(self, source: ReplySource) -> Option<Rc<ReplyActivity>> {
        self.seen
            .try_get()
            .flatten()
            .filter(|previous| previous.source == source)
    }

    pub(super) fn banner(self, store: Store, quote: Signal<Option<Rc<Draft>>>) -> impl IntoElement {
        dynamic(move || {
            let source =
                store.reply_source(self.compose, quote.with(|draft| draft.as_ref()?.reply_of))?;
            let found = self.seen.get().filter(|activity| activity.source == source);
            if matches!(source, ReplySource::SavedDraft(_))
                && found.as_deref().is_none_or(|review| !review.is_reply())
            {
                return None;
            }
            let mut parts = Vec::new();
            if let Some(activity) = found.as_deref()
                && activity.has_replies()
            {
                parts.push(counts(activity));
            }
            if found
                .as_deref()
                .is_none_or(|activity| !store.can_compare_replies(activity))
            {
                parts.push(unknown(found.as_deref()));
            }
            (!parts.is_empty()).then(|| view().px_5().py_1().child(ui::note(parts.join(" "))))
        })
    }

    pub(super) async fn review(self, store: Store, draft: &Draft) -> Result<Review, Message> {
        let Some(source) = store.reply_source(self.compose, draft.reply_of) else {
            return Ok(Review::Send(None));
        };
        let prior = self.snapshot(source);
        let current = store.reply_activity(source).await?;
        self.seen.try_set(Some(Rc::new(current.clone())));
        // The engine only carries over In-Reply-To for a replaced draft
        // in the same account. Plain messages need no reply review.
        if !current.is_reply()
            || (matches!(source, ReplySource::SavedDraft(_)) && current.account != draft.account)
        {
            return Ok(Review::Send(None));
        }
        if !current.has_replies() {
            return Ok(Review::Send(Some(current)));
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
        if !store.can_compare_replies(&current) {
            lines.push(unknown(Some(&current)));
        }
        lines.push(nsh_core::t!("compose.replies.keep_hint"));
        // A delivery receipt for a different account is evidence, not
        // permission to expose that account's private copy here.
        if latest.is_none() && current.queued.is_empty() {
            let answer = ui::choose_text(
                title,
                lines.join("\n"),
                [
                    ("keep", "compose.replies.keep"),
                    ("send", "compose.replies.send"),
                ],
            )
            .await?;
            return Ok(if answer.as_deref() == Some("send") {
                Review::Send(Some(current))
            } else {
                Review::Keep
            });
        }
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
            Some("send") => Ok(Review::Send(Some(current))),
            Some("inspect") => {
                if let Some(reply) = latest {
                    self.nav
                        .open_reader(reply.id, nsh_core::t!("compose.replies.copy").into());
                } else {
                    let mut details = Vec::new();
                    let mut other_account = false;
                    for item in store.current_outbox().await?.into_iter().filter(|item| {
                        item.state != OutboxState::Returned && current.queued.contains(&item.id)
                    }) {
                        // An explicit local reply can be queued with another
                        // sender. Leave that account's details in its outbox.
                        if item.account != current.account {
                            other_account = true;
                            continue;
                        }
                        if details.len() >= 5 {
                            continue;
                        }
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
                    if other_account {
                        details.push(nsh_core::t!("compose.replies.other_account"));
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
                Ok(Review::Keep)
            }
            _ => Ok(Review::Keep),
        }
    }
}
