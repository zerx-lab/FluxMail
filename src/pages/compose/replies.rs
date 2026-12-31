//! A colleague can answer a shared mailbox while the composer is open.
//! The inline hint is advisory. Sending always reads a fresh snapshot.
use crate::{
    nav::{Nav, ensure_nav},
    store::{Message, Store},
    ui,
};
use fluxmail_proto::{
    AccountId, ComposeId, Draft, OutboxState, ReplyActivity, ReplyHistoryGap, ReplySource,
};
use nsh_core::prelude::*;
use std::{cell::Cell, rc::Rc, time::Duration};

mod saved;

#[derive(Clone, Copy)]
pub(super) struct Replies {
    nav: Nav,
    compose: ComposeId,
    history: Stored<History>,
    seen: Signal<Option<Rc<ReplyActivity>>>,
}

#[derive(Default)]
pub(super) struct History {
    source: Option<ReplySource>,
    /// Compare with the start of this composition, even after switching
    /// tabs or putting the message on hold. The live banner is never reused.
    first: Option<Rc<ReplyActivity>>,
    was_complete: bool,
    request: u64,
    opening: Option<async_channel::Sender<()>>,
    // Survives the gap between MessagesRemoved and DraftSaved. A new
    // message must prove it is still a reply to the same parent.
    saved: Option<saved::Opening>,
}

impl History {
    fn pending(&self) -> Option<&async_channel::Sender<()>> {
        self.opening.as_ref().filter(|job| !job.is_closed())
    }

    /// A pending opening check belongs to the composition and original,
    /// not to the tab body that happened to start it.
    fn resume(&mut self, source: Option<ReplySource>) -> Option<async_channel::Sender<()>> {
        if self.source != source {
            self.source = source;
            self.request = self.request.wrapping_add(1);
            self.opening = None;
            self.first = None;
            self.was_complete = false;
        }
        self.pending().cloned()
    }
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

fn newly_arrived(current: &ReplyActivity, prior: &ReplyActivity) -> bool {
    current.parent == prior.parent
        && current.account == prior.account
        && (current.sent.iter().any(|sent| !prior.sent.contains(sent))
            || current
                .sent_elsewhere
                .iter()
                // A known queued reply retains its ID on delivery.
                .any(|id| !prior.sent_elsewhere.contains(id) && !prior.queued.contains(id))
            || current.queued.iter().any(|id| !prior.queued.contains(id)))
}

impl Replies {
    pub(super) fn watch(
        store: Store,
        compose: ComposeId,
        quote: Signal<Option<Rc<Draft>>>,
        history: Stored<History>,
        session_owner: Owner,
    ) -> Self {
        let replies = Self {
            nav: ensure_nav(),
            compose,
            history,
            seen: signal(None),
        };
        // Saving can finish before the first read. Let that read establish
        // its baseline before observing the server's replacement ID. Neither
        // saving nor a switch to an explicit original has to wait.
        // A remount may already see the new ID. Join the in-flight read
        // before following the replacement, even across a tab switch.
        let initial = history
            .with(|history| history.pending().and(history.source))
            .or_else(|| {
                untracked(|| {
                    store.reply_source(compose, quote.with(|draft| draft.as_ref()?.reply_of))
                })
            })
            .filter(|id| matches!(id, ReplySource::SavedDraft(_)))
            .map(|id| signal(Some(id)));
        let source = computed(move || {
            let original = quote.with(|draft| draft.as_ref()?.reply_of);
            initial
                .and_then(|pending| pending.get())
                .filter(|_| original.is_none())
                .or_else(|| store.reply_source(compose, original))
        });
        effect(move || {
            let original = source.get();
            let pending = replies.history.with(|history| history.resume(original));
            replies.seen.set(None);
            let Some(id) = original else { return };
            // A remounted editor missed events while it was off screen.
            // Read the latest state *after* the initial comparison is safe.
            let revision = signal(u64::from(pending.is_some()));
            let mut initial_sends = Vec::new();
            untracked(|| store.reply_queue_changed(&mut initial_sends));
            let sends = stored(initial_sends);
            effect(move || {
                if sends.with(|ids| store.reply_queue_changed(ids))
                    && replies
                        .history
                        .with(|history| history.first.as_ref().is_none_or(|item| item.is_reply()))
                {
                    revision.update(|n| *n = n.wrapping_add(1));
                }
            });
            let watch = store.subscribe_events(move |event| {
                let first = replies.history.with(|history| history.first.clone());
                if first.as_ref().is_some_and(|item| !item.is_reply()) {
                    return;
                }
                // The original can belong to a different account than the
                // chosen sender. The first read establishes whose Sent to watch.
                if store.reply_history_changed(event, first.map(|item| item.account)) {
                    revision.update(|n| *n = n.wrapping_add(1));
                }
            });
            cleanup(move || store.unsubscribe_event(watch));

            // A sync can finish while the opening snapshot is in flight.
            // Keep that baseline and coalesce those changes into one refresh.
            let opened = signal(false);
            if let Some(pending) = pending {
                spawn(async move {
                    pending.closed().await;
                    opened.try_set(true);
                });
            } else {
                let opening = replies.read(store, id);
                // Only the first read needs to survive switching tabs. Keep
                // later banner refreshes scoped to the mounted editor.
                let (waiting, done) = async_channel::bounded(1);
                let owner = replies.history.with(|history| {
                    if history.first.is_some() {
                        Owner::current()
                    } else {
                        history.opening = Some(waiting);
                        session_owner
                    }
                });
                owner.run(|| {
                    spawn(async move {
                        drop(
                            crate::extensions::answer_within(opening, Duration::from_secs(3)).await,
                        );
                        opened.try_set(true);
                        drop(done);
                    });
                });
            }
            effect(move || {
                if !opened.get() {
                    return;
                }
                if let Some(initial) = initial {
                    initial.set(None);
                }
                if revision.get() != 0 {
                    let read = replies.read(store, id);
                    spawn(async move {
                        drop(read.await);
                    });
                }
            });
        });
        replies
    }

    /// Take a ticket before spawning. A late background read must never
    /// replace a newer check, including the one made just before submission.
    fn read(
        self,
        store: Store,
        source: ReplySource,
    ) -> impl Future<Output = Result<ReplyActivity, Message>> {
        let stamp = store.draft_stamp(self.compose, source);
        let ticket = self
            .history
            .try_with(|history| {
                (history.source == Some(source)).then(|| {
                    history.request = history.request.wrapping_add(1);
                    history.request
                })
            })
            .flatten();
        async move {
            let result = store.reply_activity(source).await;
            let latest = result.as_ref().ok().cloned().map(Rc::new);
            let current = self.history.try_with(|history| {
                if Some(history.request) != ticket {
                    return false;
                }
                if let Some(found) = &latest {
                    history.first.get_or_insert_with(|| Rc::clone(found));
                    history.was_complete |= found.comparable;
                    saved::Opening::observe(&mut history.saved, stamp, found);
                }
                true
            });
            if current == Some(true) {
                self.seen.try_set(latest);
            }
            result
        }
    }

    pub(super) fn banner(self, store: Store, quote: Signal<Option<Rc<Draft>>>) -> impl IntoElement {
        dynamic(move || {
            let source =
                store.reply_source(self.compose, quote.with(|draft| draft.as_ref()?.reply_of))?;
            let found = self.seen.get().filter(|activity| activity.source == source);
            if matches!(source, ReplySource::SavedDraft(_))
                && !found.as_deref().map_or_else(
                    || {
                        self.history.with(|history| {
                            history
                                .first
                                .as_ref()
                                .is_some_and(|r| r.source == source && r.is_reply())
                        })
                    },
                    ReplyActivity::is_reply,
                )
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

    pub(super) async fn review(
        self,
        store: Store,
        source: ReplySource,
        sender: AccountId,
        waiting: Signal<Option<super::Waiting>>,
        called_off: &Cell<bool>,
    ) -> Result<Review, Message> {
        // Stopping and immediately retrying must share the same opening
        // check. A stopped attempt never opens a dialog or clears a new wait.
        if let Some(opening) = self
            .history
            .try_with(|history| history.opening.clone())
            .flatten()
        {
            opening.closed().await;
            if called_off.get() {
                return Ok(Review::Keep);
            }
        }
        let (prior, was_complete, saved) = self
            .history
            .try_with(|history| {
                (
                    history.first.clone(),
                    history.was_complete,
                    history.saved.clone(),
                )
            })
            .unwrap_or_default();
        let current = self.read(store, source).await?;
        if called_off.get() {
            return Ok(Review::Keep);
        }
        waiting.try_set(None);
        // The engine only carries over In-Reply-To for a replaced draft
        // in the same account. Plain messages need no reply review.
        if !current.is_reply()
            || (matches!(source, ReplySource::SavedDraft(_)) && current.account != sender)
        {
            return Ok(Review::Send(None));
        }
        // Only the comparison follows a replacement. Enqueue the fresh
        // snapshot below, including the actual message ID checked by the engine.
        let prior = match source {
            ReplySource::Original(_) => prior
                .filter(|first| first.source == source)
                .map(|first| (first, was_complete)),
            ReplySource::SavedDraft(_) => saved.and_then(|opening| {
                opening.compare(store.draft_stamp(self.compose, source), &current)
            }),
        };
        if !current.has_replies() {
            // A new gap may first be discovered by this very read, before
            // the writer has had a chance to see the banner. Don't interrupt
            // routine manual replies for a gap present from the beginning.
            if !current.comparable
                && prior.as_ref().is_some_and(|(first, complete)| {
                    *complete || first.history_gap != current.history_gap
                })
            {
                let answer = ui::choose_text(
                    nsh_core::t!("compose.replies.history_changed"),
                    unknown(Some(&current)),
                    [
                        ("keep", "compose.replies.keep"),
                        ("send", "compose.replies.send"),
                    ],
                )
                .await?;
                if answer.as_deref() != Some("send") {
                    return Ok(Review::Keep);
                }
            }
            return Ok(Review::Send(Some(current)));
        }
        let title = if prior
            .as_ref()
            .is_some_and(|(first, _)| newly_arrived(&current, first))
        {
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
