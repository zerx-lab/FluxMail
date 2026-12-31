//! The macOS Dynamic Island: which alert it shows, the queue behind it and
//! its quick reply with undo. What reaches it is decided in [`super`].

use std::{collections::VecDeque, time::Duration};

use fluxmail_proto::{
    ComposeId, Event, FailureKind, FlagChange, MessageId, OutboxId, OutboxItem, OutboxState,
    QuoteKind, QuoteLabels, QuoteRequest, QuoteStyle, VerificationCode,
};
use nsh_core::{platform::Os, prelude::*};

use super::{IncomingMailAlert, MailAlerts};
use crate::{
    nav::ComposeRequest,
    store::{Message, next_compose_id, quote_offset_minutes},
};

/// How long the quick-reply undo bar sweeps before releasing the send.
pub(crate) const ISLAND_UNDO_SECONDS: u32 = 4;

/// Auto-dismiss timeout while the Dynamic Island sits untouched in compact state.
const COMPACT_AUTODISMISS: Duration = Duration::from_millis(6500);

/// Grace period after the pointer leaves an empty expanded island before collapsing.
const HOVER_COLLAPSE_GRACE: Duration = Duration::from_millis(900);

/// How long the green "Sent!" pill remains visible before retracting into the notch.
const SENT_HOLD: Duration = Duration::from_millis(1300);

/// How long a released reply may take to be delivered before the island says
/// it waits in the outbox.
const DELIVERY_GRACE: Duration = Duration::from_secs(6);

/// How long a server that was asked to give a reply back may take to answer
/// before the island leaves the answer to the outbox.
const UNDO_ANSWER: Duration = Duration::from_secs(30);

/// How long the island says that a reply stayed in the outbox.
const KEPT_HOLD: Duration = Duration::from_secs(3);

/// Duration of the retract animation before closing the overlay window.
const CLOSE_RETRACT: Duration = Duration::from_millis(260);

/// Whether this platform has the macOS Dynamic Island.
pub(crate) fn dynamic_island_supported() -> bool {
    is_desktop() && os() == Os::MacOs
}

/// Whether this platform shows new mail in an in-app alert panel: the macOS
/// Dynamic Island or the Windows bottom-right notification panel. Linux
/// keeps system notifications only.
pub(crate) fn alert_panel_supported() -> bool {
    is_desktop() && matches!(os(), Os::MacOs | Os::Windows)
}

/// Lifecycle phase of the macOS Dynamic Island overlay.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum IslandPhase {
    /// Overlay window closed.
    #[default]
    Hidden,
    /// Compact banner showing avatar, sender, subject/snippet, and timestamp.
    Compact,
    /// Expanded banner with quick-reply pill input and circular send button.
    Expanded,
    /// Quick reply queued with an active undo countdown progress bar.
    Sending {
        compose_id: Option<ComposeId>,
        outbox_id: Option<OutboxId>,
        reply_text: SharedString,
        undo_secs: u32,
        send_token: u64,
        /// The undo window is over and delivery has begun.
        released: bool,
    },
    /// Undo was pressed. Whether the reply is taken back is not known yet:
    /// its text returns to the input only once that is confirmed.
    Undoing {
        compose_id: ComposeId,
        /// `None` until the outbox reports the entry to cancel.
        outbox_id: Option<OutboxId>,
        reply_text: SharedString,
        send_token: u64,
    },
    /// The reply could not be taken back, or no answer came; the outbox has
    /// what becomes of it.
    NotUndone,
    /// Reply confirmed sent ("✓ Sent!" green pill) before retracting.
    Sent,
    /// The reply is still in the outbox, which takes over from here: not
    /// delivered yet, or refused.
    Kept { failed: bool },
    /// Retracting back up into the notch prior to closing the overlay window.
    Closing,
}

/// A reply asked back whose server has not said yet what becomes of it. A
/// confirmed cancel deletes the outbox entry, so the text is kept here.
struct UnansweredUndo {
    id: OutboxId,
    alert: IncomingMailAlert,
    reply_text: SharedString,
}

/// Whether taking `item` back still awaits its server's answer.
fn cancel_pending(item: &OutboxItem) -> bool {
    item.undo.is_some_and(|undo| undo.cancellation_requested)
        || item
            .scheduled
            .is_some_and(|scheduled| scheduled.cancellation_requested)
}

#[derive(Default)]
pub(super) struct IslandState {
    queue: VecDeque<IncomingMailAlert>,
    unanswered: Vec<UnansweredUndo>,
    /// Replies given back after the island had moved on; they show before
    /// the queue.
    returned: VecDeque<UnansweredUndo>,
    hovered: bool,
    input_focused: bool,
    /// Generation counter cancelling stale auto-dismiss / hover / close timers.
    timer_gen: u64,
    /// Generation counter for active quick-reply send attempts.
    send_gen: u64,
}

impl MailAlerts {
    /// Whether the alert panel overlay window should currently be mounted.
    pub(crate) fn is_window_open(self) -> bool {
        alert_panel_supported() && !matches!(self.phase.get(), IslandPhase::Hidden)
    }

    /// Current phase of the Dynamic Island (tracked).
    pub(crate) fn phase(self) -> IslandPhase {
        self.phase.get()
    }

    /// Active alert shown in the Dynamic Island (tracked).
    pub(crate) fn current_alert(self) -> Option<IncomingMailAlert> {
        self.alert.get()
    }

    /// The current sender's picture as the mail list shows it: their
    /// contact's photo, else their domain's logo or site icon (tracked).
    pub(crate) fn sender_picture(self) -> Option<nsh_core::element::ImageSrc> {
        let (address, domain_pictures, mailbox) = self.alert.with(|alert| {
            alert
                .as_ref()
                .map(|a| (a.sender_address.clone(), a.domain_pictures, a.mailbox_id))
        })?;
        let domain_pictures =
            domain_pictures && !mailbox.is_some_and(|mailbox| self.store.is_junk_folder(mailbox));
        self.store
            .avatar(&address, domain_pictures, self.prefs.site_icons())
    }

    /// Signal holding the current quick-reply input text.
    pub(crate) fn reply_draft(self) -> Signal<String> {
        self.reply_draft
    }

    /// Replaces the quick-reply text. Closing the island asks again before
    /// it discards the new one.
    pub(crate) fn set_reply_draft(self, text: String) {
        batch(|| {
            self.reply_draft.set(text);
            self.discard_asked.set(false);
        });
    }

    /// Whether closing the island once more discards the typed reply
    /// (tracked).
    pub(crate) fn discard_asked(self) -> bool {
        self.discard_asked.get()
    }

    fn has_draft(self) -> bool {
        self.reply_draft
            .with_untracked(|text| !text.trim().is_empty())
    }

    /// Whether retracting now would lose a reply: one typed, being sent or
    /// being taken back.
    fn holds_reply(self) -> bool {
        match self.phase.get_untracked() {
            IslandPhase::Sending { .. } | IslandPhase::Undoing { .. } => true,
            IslandPhase::Compact | IslandPhase::Expanded => self.has_draft(),
            _ => false,
        }
    }

    /// Opens a sample alert from Settings for live preview.
    pub(crate) fn present_preview(self) {
        if !alert_panel_supported() {
            return;
        }
        let mut sample = IncomingMailAlert::preview_sample();
        // Lets the sample show the verification-code copy action too.
        sample.verification = Some(VerificationCode {
            code: "482913".to_owned(),
            expires_at: None,
        });
        self.present_alert(sample);
    }

    /// Presents `alert` in the macOS Dynamic Island, or queues it while the
    /// person is at another alert: an action must reach the message it was
    /// aimed at.
    pub(crate) fn present_alert(self, alert: IncomingMailAlert) {
        if !alert_panel_supported() {
            return;
        }
        let busy = match self.phase.get_untracked() {
            IslandPhase::Hidden => false,
            IslandPhase::Compact => self
                .island
                .with(|state| state.hovered || state.input_focused),
            _ => true,
        };
        if busy {
            self.island.with(|state| {
                if state.queue.len() >= 8 {
                    state.queue.pop_front();
                }
                state.queue.push_back(alert);
            });
            return;
        }
        self.show_alert(alert);
    }

    /// Show the header immediately. Only the visible alert needs a body; the
    /// store shares this request with the reader without changing read flags.
    fn show_alert(self, alert: IncomingMailAlert) {
        let target = alert.message_id.filter(|_| !alert.phishing);
        let timer_gen = self.bump_timer();
        batch(|| {
            self.set_reply_draft(String::new());
            self.reply_focus.set(false);
            self.alert.set(Some(alert));
            self.phase.set(IslandPhase::Compact);
        });
        self.schedule_auto_dismiss(timer_gen, COMPACT_AUTODISMISS);
        let Some(id) = target else { return };
        self.spawn_task(async move {
            let body = match self.store.body(id).await {
                Ok(body) => body,
                Err(error) => {
                    log::debug!("island verification lookup message={id} failed: {error:?}");
                    return;
                }
            };
            let Some(code) = body.verification_code.as_deref() else {
                return;
            };
            if self.alert.with_untracked(|current| {
                current
                    .as_ref()
                    .is_some_and(|a| a.message_id == Some(id) && !a.phishing)
            }) {
                self.alert.update(|current| {
                    if let Some(alert) = current {
                        alert.verification = Some(code.clone());
                    }
                });
            }
        });
    }

    /// Expands the Dynamic Island to show the quick-reply pill bar.
    pub(crate) fn expand(self) {
        if matches!(self.phase.get_untracked(), IslandPhase::Compact) {
            self.bump_timer();
            self.phase.set(IslandPhase::Expanded);
        }
    }

    /// Opens the quick reply with the focus in its field, for the keyboard.
    pub(crate) fn start_reply(self) {
        if self.accepts_actions() {
            self.expand();
            self.reply_focus.set(true);
        }
    }

    /// Whether the reply field should take the focus now (tracked); asking
    /// settles it.
    pub(crate) fn take_reply_focus(self) -> bool {
        let wanted = self.reply_focus.get();
        if wanted {
            self.reply_focus.set(false);
        }
        wanted
    }

    /// Tracks pointer hover over the Dynamic Island body.
    pub(crate) fn set_hovered(self, hovered: bool) {
        if matches!(self.phase.get_untracked(), IslandPhase::Hidden) {
            return;
        }
        // The pointer may come or go while a reply is on its way or the island
        // retracts before the next alert.
        self.island.with(|state| state.hovered = hovered);
        // Its movement must not invalidate the timers of those phases.
        if !self.accepts_actions() {
            return;
        }
        if hovered {
            self.bump_timer();
            // On the Windows panel hovering only holds the alert open; the
            // quick reply opens from its button.
            if dynamic_island_supported()
                && matches!(self.phase.get_untracked(), IslandPhase::Compact)
            {
                self.phase.set(IslandPhase::Expanded);
            }
            return;
        }
        let phase = self.phase.get_untracked();
        let focused = self.island.with(|state| state.input_focused);
        if matches!(phase, IslandPhase::Expanded) && !self.has_draft() && !focused {
            let timer_id = self.bump_timer();
            self.spawn_task(async move {
                timer(HOVER_COLLAPSE_GRACE).await;
                let still_idle = self.island.with(|state| {
                    state.timer_gen == timer_id && !state.hovered && !state.input_focused
                }) && !self.has_draft()
                    && matches!(self.phase.get_untracked(), IslandPhase::Expanded);
                if still_idle {
                    self.phase.set(IslandPhase::Compact);
                    let next_timer_id = self.bump_timer();
                    self.schedule_auto_dismiss(next_timer_id, Duration::from_secs(4));
                }
            });
        } else if matches!(phase, IslandPhase::Compact) {
            let timer_id = self.bump_timer();
            self.schedule_auto_dismiss(timer_id, Duration::from_secs(4));
        }
    }

    /// Tracks keyboard focus on the quick-reply input field.
    pub(crate) fn set_input_focused(self, focused: bool) {
        self.island.with(|state| state.input_focused = focused);
        if focused {
            self.bump_timer();
            if matches!(self.phase.get_untracked(), IslandPhase::Compact) {
                self.phase.set(IslandPhase::Expanded);
            }
        } else {
            let hovered = self.island.with(|state| state.hovered);
            if !hovered {
                self.set_hovered(false);
            }
        }
    }

    /// Submits the current quick-reply draft. Real alerts send through the mail
    /// engine using `Command::SendWithUndo`; preview alerts run a local undo
    /// countdown that finishes in the "Sent!" state without touching the network.
    pub(crate) fn submit_reply(self) {
        if !matches!(self.phase.get_untracked(), IslandPhase::Expanded) {
            return;
        }
        let reply_text = self.reply_draft.with_untracked(|s| s.trim().to_owned());
        if reply_text.is_empty() {
            return;
        }
        let Some(alert) = self.alert.get_untracked() else {
            return;
        };

        self.bump_timer();
        let send_token = self.island.with(|state| {
            // The input leaves the island with its focus.
            state.input_focused = false;
            state.send_gen = state.send_gen.wrapping_add(1);
            state.send_gen
        });

        let reply_shared = SharedString::from(reply_text.clone());

        if let Some(message_id) = alert.message_id {
            let compose_id = next_compose_id();
            let utc_offset_minutes = alert.date.map_or(0, quote_offset_minutes);
            batch(|| {
                self.set_reply_draft(String::new());
                self.phase.set(IslandPhase::Sending {
                    compose_id: Some(compose_id),
                    outbox_id: None,
                    reply_text: reply_shared.clone(),
                    undo_secs: ISLAND_UNDO_SECONDS,
                    send_token,
                    released: false,
                });
            });

            self.spawn_task(async move {
                // The reply goes out with no protection chosen for it, and
                // the quote of an encrypted original would be in the clear:
                // such an answer goes on in the composer, which protects it.
                match self.store.body(message_id).await {
                    Ok(body) if body.security.as_ref().is_some_and(|s| s.encrypted) => {
                        if self.is_undoing(send_token) {
                            self.restore_reply(&reply_shared);
                        } else {
                            self.focus_main_window();
                            self.nav.open_compose(ComposeRequest::Reply(
                                message_id,
                                Some(reply_shared),
                            ));
                            self.dismiss();
                        }
                        return;
                    }
                    Ok(_) => {}
                    Err(error) => {
                        self.restore_unsent(send_token, &reply_shared, error);
                        return;
                    }
                }

                let prepared = self
                    .store
                    .prepare_quote(QuoteRequest {
                        message: message_id,
                        kind: QuoteKind::Reply,
                        compose: compose_id,
                        identity: None,
                        signature_identity: None,
                        style: QuoteStyle {
                            attribution: nsh_core::t!("compose.quote.attribution"),
                            forward_banner: nsh_core::t!("compose.quote.banner"),
                            labels: QuoteLabels {
                                from: nsh_core::t!("compose.from"),
                                date: nsh_core::t!("compose.quote.date"),
                                subject: nsh_core::t!("compose.subject"),
                                to: nsh_core::t!("compose.to"),
                                cc: nsh_core::t!("compose.cc"),
                            },
                            utc_offset_minutes,
                        },
                    })
                    .await;

                let (mut draft, sender, unsigned) = match prepared {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        self.restore_unsent(send_token, &reply_shared, error);
                        return;
                    }
                };

                // Undo came before anything was queued: there is nothing to cancel.
                if self.is_undoing(send_token) {
                    self.restore_reply(&reply_shared);
                    return;
                }

                draft.compose = compose_id;
                // The notification cannot show the actual Reply-To or its
                // other recipients. Hand off the exact quote and unsent text
                // instead of submitting it from the overlay.
                if !self.is_active_send(send_token) {
                    return;
                }
                let review = self
                    .store
                    .reply_activity(fluxmail_proto::ReplySource::Original(message_id))
                    .await;
                if self.is_undoing(send_token) {
                    self.restore_reply(&reply_shared);
                    return;
                }
                if !self.is_active_send(send_token) {
                    return;
                }
                let Some(policy) = self.store.recipient_policy(draft.account) else {
                    self.restore_unsent(
                        send_token,
                        &reply_shared,
                        Message::Label("compose.files.sender_missing"),
                    );
                    return;
                };
                let external = policy.review_draft(&draft).is_some();
                let safe = review.as_ref().is_ok_and(|found| {
                    found.comparable
                        && found.sent.is_empty()
                        && found.queued.is_empty()
                        && self.store.account_sync(found.account).is_some_and(|sync| {
                            matches!(
                                sync.state,
                                fluxmail_proto::SyncState::Idle
                                    | fluxmail_proto::SyncState::Syncing
                            )
                        })
                });
                if external || !safe {
                    self.focus_main_window();
                    self.nav
                        .review_draft(draft, unsigned, reply_text, sender.mailbox);
                    self.store.notifications().done(if external {
                        nsh_core::t!("office.review.quick")
                    } else {
                        nsh_core::t!("compose.replies.quick")
                    });
                    self.dismiss();
                    return;
                }
                let Ok(reviewed) = review else { return };
                draft.html = None;
                draft.text = Some(match draft.text.take() {
                    Some(quoted) if !quoted.trim().is_empty() => {
                        format!("{reply_text}\n\n{quoted}")
                    }
                    _ => reply_text,
                });

                if let Err(error) = self
                    .store
                    .send_reviewed_reply(draft, ISLAND_UNDO_SECONDS, reviewed)
                    .await
                {
                    self.restore_unsent(send_token, &reply_shared, error);
                    return;
                }

                // Only `MessageSent` says it was delivered. Offline, or with a
                // slow server, the reply waits in the outbox.
                timer(Duration::from_secs(u64::from(ISLAND_UNDO_SECONDS))).await;
                self.release_send(send_token);
                timer(DELIVERY_GRACE).await;
                if self.is_active_send(send_token) {
                    self.finish(IslandPhase::Kept { failed: false });
                }
            });
        } else {
            // Preview alert from Settings: simulate the undo window locally.
            batch(|| {
                self.set_reply_draft(String::new());
                self.phase.set(IslandPhase::Sending {
                    compose_id: None,
                    outbox_id: None,
                    reply_text: reply_shared,
                    undo_secs: ISLAND_UNDO_SECONDS,
                    send_token,
                    released: false,
                });
            });
            self.spawn_task(async move {
                timer(Duration::from_secs(u64::from(ISLAND_UNDO_SECONDS))).await;
                if self.is_active_send(send_token) {
                    self.finish(IslandPhase::Sent);
                }
            });
        }
    }

    /// Asks for a quick reply back during its undo window. The text returns
    /// to the input once the reply is known not to go out.
    pub(crate) fn undo_send(self) {
        let IslandPhase::Sending {
            compose_id,
            outbox_id,
            reply_text,
            send_token,
            released: false,
            ..
        } = self.phase.get_untracked()
        else {
            return;
        };
        let Some(compose_id) = compose_id else {
            // A settings preview sends nothing.
            self.restore_reply(&reply_text);
            return;
        };
        self.phase.set(IslandPhase::Undoing {
            compose_id,
            outbox_id,
            reply_text,
            send_token,
        });
        // Without an ID yet, `follow_reply` cancels the entry once it shows up.
        if let Some(id) = outbox_id {
            self.cancel_reply(id, send_token);
        }
    }

    /// Cancels the outbox entry of the reply being undone. Success only means
    /// that the request was taken: `OutgoingCanceled` confirms it.
    fn cancel_reply(self, id: OutboxId, send_token: u64) {
        self.spawn_task(async move {
            let Err(error) = self.store.cancel_outgoing(id).await else {
                timer(UNDO_ANSWER).await;
                if self.is_undoing(send_token) {
                    self.keep_unanswered(id);
                    self.finish(IslandPhase::NotUndone);
                }
                return;
            };
            log::debug!("dynamic island undo of outbox={id} failed: {error:?}");
            let IslandPhase::Undoing {
                compose_id,
                reply_text,
                send_token: active,
                ..
            } = self.phase.get_untracked()
            else {
                return;
            };
            if active != send_token {
                return;
            }
            self.store.report(
                "notifications.island.undo_failed",
                Message::Label("notifications.island.undo_failed_detail"),
            );
            self.phase.set(IslandPhase::Sending {
                compose_id: Some(compose_id),
                outbox_id: Some(id),
                reply_text,
                undo_secs: ISLAND_UNDO_SECONDS,
                send_token,
                released: true,
            });
            timer(DELIVERY_GRACE).await;
            if self.is_active_send(send_token) {
                self.finish(IslandPhase::Kept { failed: false });
            }
        });
    }

    /// Only incoming alerts have actions; a pending send has its own Undo control.
    pub(crate) fn accepts_actions(self) -> bool {
        self.phase
            .with(|phase| matches!(phase, IslandPhase::Compact | IslandPhase::Expanded))
    }

    /// Capture the target before dismissal can advance the queue. A settings
    /// preview has no message, so the same action only retracts the preview.
    pub(crate) fn mark_current_read(self) {
        if !self.accepts_actions() {
            return;
        }
        let message = self
            .alert
            .with_untracked(|alert| alert.as_ref().and_then(|a| a.message_id));
        if !self.holds_reply() {
            self.dismiss();
        }
        if let Some(id) = message {
            self.spawn_task(async move {
                let read = FlagChange {
                    seen: Some(true),
                    ..FlagChange::default()
                };
                if let Err(error) = self.store.set_flags(id, read).await {
                    self.store.report("notifications.message_action", error);
                }
            });
        }
    }

    /// Opens the currently displayed email in FluxMail's main window and closes
    /// the Dynamic Island, unless it holds a reply.
    pub(crate) fn open_current_message(self) {
        let Some(alert) = self.alert.get_untracked() else {
            self.dismiss();
            return;
        };
        if let Some(message_id) = alert.message_id {
            self.open_message(message_id);
            if !self.holds_reply() {
                self.dismiss();
            }
        } else {
            // Preview alert: clicking the header expands the quick reply bar.
            self.start_reply();
        }
    }

    /// Escape and the close button. A typed reply is discarded only when
    /// asked for twice, and a reply being sent or taken back stays until its
    /// end is known.
    pub(crate) fn request_dismiss(self) {
        match self.phase.get_untracked() {
            IslandPhase::Sending { .. } | IslandPhase::Undoing { .. } => {}
            IslandPhase::Expanded if self.has_draft() && !self.discard_asked.get_untracked() => {
                self.discard_asked.set(true);
            }
            _ => self.dismiss(),
        }
    }

    /// Smoothly retracts the Dynamic Island back into the notch and closes the
    /// overlay window.
    fn dismiss(self) {
        let current = self.phase.get_untracked();
        if matches!(current, IslandPhase::Hidden | IslandPhase::Closing) {
            return;
        }
        let timer_id = self.bump_timer();
        self.island.with(|state| state.input_focused = false);

        if reduce_motion() {
            self.close_now();
            return;
        }

        self.phase.set(IslandPhase::Closing);
        self.spawn_task(async move {
            timer(CLOSE_RETRACT).await;
            let still_closing = self.island.with(|state| state.timer_gen == timer_id)
                && matches!(self.phase.get_untracked(), IslandPhase::Closing);
            if still_closing {
                self.close_now();
            }
        });
    }

    /// Mail deleted while its alert waited is no news any more.
    pub(super) fn forget_queued(self, removed: &[MessageId]) {
        self.island.with(|state| {
            state
                .queue
                .retain(|alert| !alert.message_id.is_some_and(|id| removed.contains(&id)));
        });
    }

    /// Keeps the reply being undone for an answer that comes late.
    fn keep_unanswered(self, id: OutboxId) {
        let IslandPhase::Undoing { reply_text, .. } = self.phase.get_untracked() else {
            return;
        };
        let Some(alert) = self.alert.get_untracked() else {
            return;
        };
        self.island.with(|state| {
            state.unanswered.push(UnansweredUndo {
                id,
                alert,
                reply_text,
            });
        });
    }

    /// The server gave `id` back after all: its text returns to the input as
    /// soon as the island is free.
    fn return_unanswered(self, id: OutboxId) {
        let returned = self.island.with(|state| {
            let at = state.unanswered.iter().position(|undo| undo.id == id)?;
            let undo = state.unanswered.remove(at);
            state.returned.push_back(undo);
            Some(())
        });
        if returned.is_some()
            && matches!(
                self.phase.get_untracked(),
                IslandPhase::Hidden | IslandPhase::NotUndone
            )
        {
            self.close_now();
        }
    }

    fn close_now(self) {
        if let Some(undo) = self.island.with(|state| state.returned.pop_front()) {
            self.show_alert(undo.alert);
            self.expand();
            self.set_reply_draft(undo.reply_text.to_string());
            return;
        }
        let next = self.island.with(|state| state.queue.pop_front());
        if let Some(alert) = next {
            self.show_alert(alert);
        } else {
            // The window closes under the pointer, which is not told so.
            self.island.with(|state| state.hovered = false);
            batch(|| {
                self.set_reply_draft(String::new());
                self.alert.set(None);
                self.phase.set(IslandPhase::Hidden);
            });
        }
    }

    /// Shows how the reply ended for a moment, then retracts.
    fn finish(self, outcome: IslandPhase) {
        let timer_id = self.bump_timer();
        let hold = if outcome == IslandPhase::Sent {
            SENT_HOLD
        } else {
            KEPT_HOLD
        };
        self.phase.set(outcome.clone());
        self.spawn_task(async move {
            timer(hold).await;
            if self.island.with(|state| state.timer_gen == timer_id)
                && self.phase.get_untracked() == outcome
            {
                self.dismiss();
            }
        });
    }

    /// The undo window of a reply is over: taking it back is no longer sure.
    fn release_send(self, send_token: u64) {
        if self.is_active_send(send_token) {
            self.phase.update(|phase| {
                if let IslandPhase::Sending { released, .. } = phase {
                    *released = true;
                }
            });
        }
    }

    /// The reply never reached the outbox. That is a failure to report unless
    /// it was being undone anyway.
    fn restore_unsent(self, send_token: u64, reply_text: &SharedString, error: Message) {
        if self.is_active_send(send_token) {
            self.store.report("compose.outbox.send_failed", error);
        } else if !self.is_undoing(send_token) {
            return;
        }
        self.restore_reply(reply_text);
    }

    /// Puts the text of a reply that does not go out back into the input.
    fn restore_reply(self, reply_text: &SharedString) {
        batch(|| {
            self.set_reply_draft(reply_text.to_string());
            self.phase.set(IslandPhase::Expanded);
        });
    }

    fn is_active_send(self, send_token: u64) -> bool {
        matches!(
            self.phase.get_untracked(),
            IslandPhase::Sending {
                send_token: active,
                ..
            } if active == send_token
        )
    }

    fn is_undoing(self, send_token: u64) -> bool {
        matches!(
            self.phase.get_untracked(),
            IslandPhase::Undoing {
                send_token: active,
                ..
            } if active == send_token
        )
    }

    fn bump_timer(self) -> u64 {
        self.island.with(|state| {
            state.timer_gen = state.timer_gen.wrapping_add(1);
            state.timer_gen
        })
    }

    fn schedule_auto_dismiss(self, expected_gen: u64, delay: Duration) {
        self.spawn_task(async move {
            timer(delay).await;
            let should_dismiss = self.island.with(|state| {
                state.timer_gen == expected_gen && !state.hovered && !state.input_focused
            }) && matches!(self.phase.get_untracked(), IslandPhase::Compact);
            if should_dismiss {
                self.dismiss();
            }
        });
    }

    /// Follows the quick reply through the outbox.
    pub(super) fn follow_reply(self, event: &Event) {
        match event {
            Event::OutboxChanged(items) => self.island.with(|state| {
                // Refused for good: the outbox keeps the reply and its text.
                // An entry that is gone was sent or given back, which its
                // own event tells.
                state.unanswered.retain(|undo| {
                    items
                        .iter()
                        .find(|item| item.id == undo.id)
                        .is_none_or(cancel_pending)
                });
            }),
            Event::MessageSent { id, .. } => self
                .island
                .with(|state| state.unanswered.retain(|undo| undo.id != *id)),
            Event::OutgoingCanceled { id, .. } => self.return_unanswered(*id),
            _ => {}
        }
        match event {
            Event::OutboxChanged(items) => match self.phase.get_untracked() {
                // Bind OutboxId for an active quick-reply send.
                IslandPhase::Sending {
                    compose_id: Some(cid),
                    outbox_id,
                    reply_text,
                    undo_secs,
                    send_token,
                    released,
                } => {
                    let Some(item) = items.iter().find(|item| item.compose == cid) else {
                        return;
                    };
                    // The outbox reports the failure and keeps the reply; a
                    // second copy here could be sent twice. Without a
                    // connection it goes out later by itself.
                    if let OutboxState::Failed(failure) = &item.state {
                        self.finish(if item.accepted && !item.partial {
                            IslandPhase::Sent
                        } else {
                            IslandPhase::Kept {
                                failed: failure.kind != FailureKind::Unavailable,
                            }
                        });
                    } else if outbox_id != Some(item.id) {
                        self.phase.set(IslandPhase::Sending {
                            compose_id: Some(cid),
                            outbox_id: Some(item.id),
                            reply_text,
                            undo_secs,
                            send_token,
                            released,
                        });
                    }
                }
                IslandPhase::Undoing {
                    compose_id,
                    outbox_id,
                    reply_text,
                    send_token,
                } => {
                    let Some(item) = items.iter().find(|item| item.compose == compose_id) else {
                        return;
                    };
                    // A server that refuses to give the reply back fails the
                    // entry, which the outbox reports. One out of reach is
                    // asked again.
                    if let OutboxState::Failed(failure) = &item.state {
                        if item.accepted && !item.partial {
                            self.finish(IslandPhase::Sent);
                        } else if !cancel_pending(item) {
                            self.finish(IslandPhase::NotUndone);
                        } else if failure.kind != FailureKind::Unavailable {
                            // It is asked again only once the person acts,
                            // on a sign-in for example.
                            self.keep_unanswered(item.id);
                            self.finish(IslandPhase::NotUndone);
                        }
                    } else if outbox_id.is_none() {
                        self.phase.set(IslandPhase::Undoing {
                            compose_id,
                            outbox_id: Some(item.id),
                            reply_text,
                            send_token,
                        });
                        self.cancel_reply(item.id, send_token);
                    }
                }
                _ => {}
            },
            Event::MessageSent { id, .. } => {
                if let IslandPhase::Sending {
                    outbox_id: Some(active_id),
                    ..
                }
                | IslandPhase::Undoing {
                    outbox_id: Some(active_id),
                    ..
                } = self.phase.get_untracked()
                    && active_id == *id
                {
                    self.finish(IslandPhase::Sent);
                }
            }
            Event::OutgoingCanceled { id, .. } => {
                if let IslandPhase::Undoing {
                    outbox_id: Some(active_id),
                    reply_text,
                    ..
                } = self.phase.get_untracked()
                    && active_id == *id
                {
                    self.restore_reply(&reply_text);
                }
            }
            _ => {}
        }
    }
}
