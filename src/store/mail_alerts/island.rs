//! The macOS Dynamic Island: which alert it shows, the queue behind it and
//! its quick reply with undo. What reaches it is decided in [`super`].

use std::{collections::VecDeque, time::Duration};

use fluxmail_proto::{
    ComposeId, Event, FailureKind, FlagChange, OutboxId, OutboxState, QuoteKind, QuoteLabels,
    QuoteRequest, QuoteStyle,
};
use nsh_core::{platform::Os, prelude::*};

use super::{IncomingMailAlert, MailAlerts};
use crate::store::{Message, next_compose_id};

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

/// How long the island says that a reply stayed in the outbox.
const KEPT_HOLD: Duration = Duration::from_secs(3);

/// Duration of the retract animation before closing the overlay window.
const CLOSE_RETRACT: Duration = Duration::from_millis(260);

/// Whether this platform has the Dynamic Island.
pub(crate) fn dynamic_island_supported() -> bool {
    is_desktop() && os() == Os::MacOs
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
    /// Reply confirmed sent ("✓ Sent!" green pill) before retracting.
    Sent,
    /// The reply is still in the outbox, which takes over from here: not
    /// delivered yet, or refused.
    Kept { failed: bool },
    /// Retracting back up into the notch prior to closing the overlay window.
    Closing,
}

#[derive(Default)]
pub(super) struct IslandState {
    queue: VecDeque<IncomingMailAlert>,
    hovered: bool,
    input_focused: bool,
    /// Generation counter cancelling stale auto-dismiss / hover / close timers.
    timer_gen: u64,
    /// Generation counter for active quick-reply send attempts.
    send_gen: u64,
    /// Set if the user pressed Undo before `OutboxChanged` reported the `OutboxId`.
    pending_cancel_compose: Option<ComposeId>,
}

impl MailAlerts {
    /// Whether the Dynamic Island overlay window should currently be mounted.
    pub(crate) fn is_window_open(self) -> bool {
        dynamic_island_supported() && !matches!(self.phase.get(), IslandPhase::Hidden)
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

    /// Opens a sample Dynamic Island alert from Settings for live preview.
    pub(crate) fn present_preview(self) {
        if !dynamic_island_supported() {
            return;
        }
        self.present_alert(IncomingMailAlert::preview_sample());
    }

    /// Presents `alert` in the macOS Dynamic Island (or queues it if the user is
    /// actively composing/sending a reply on another alert).
    pub(crate) fn present_alert(self, alert: IncomingMailAlert) {
        if !dynamic_island_supported() {
            return;
        }
        let busy = matches!(
            self.phase.get_untracked(),
            IslandPhase::Sending { .. } | IslandPhase::Sent | IslandPhase::Kept { .. }
        ) || (matches!(self.phase.get_untracked(), IslandPhase::Expanded)
            && !self.reply_draft.with_untracked(|s| s.trim().is_empty()));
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
            self.reply_draft.set(String::new());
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
        // Pointer movement during retraction must not invalidate the close timer.
        if !self.accepts_actions() {
            return;
        }
        self.island.with(|state| state.hovered = hovered);
        if hovered {
            self.bump_timer();
            if matches!(self.phase.get_untracked(), IslandPhase::Compact) {
                self.phase.set(IslandPhase::Expanded);
            }
            return;
        }
        let phase = self.phase.get_untracked();
        let has_draft = self.reply_draft.with_untracked(|s| !s.trim().is_empty());
        let focused = self.island.with(|state| state.input_focused);
        if matches!(phase, IslandPhase::Expanded) && !has_draft && !focused {
            let timer_id = self.bump_timer();
            self.spawn_task(async move {
                timer(HOVER_COLLAPSE_GRACE).await;
                let still_idle = self.island.with(|state| {
                    state.timer_gen == timer_id && !state.hovered && !state.input_focused
                }) && self.reply_draft.with_untracked(|s| s.trim().is_empty())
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
            state.send_gen = state.send_gen.wrapping_add(1);
            state.pending_cancel_compose = None;
            state.send_gen
        });

        let reply_shared = SharedString::from(reply_text.clone());

        if let Some(message_id) = alert.message_id {
            let compose_id = next_compose_id();
            batch(|| {
                self.reply_draft.set(String::new());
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
                            utc_offset_minutes: 0,
                        },
                    })
                    .await;

                let mut draft = match prepared {
                    Ok((draft, _)) => draft,
                    Err(error) => {
                        self.restore_failed_reply(send_token, reply_shared, error);
                        return;
                    }
                };

                // If the user already pressed Undo while prepare_quote was in flight, abort.
                if !self.is_active_send(send_token) {
                    return;
                }

                draft.compose = compose_id;
                draft.html = None;
                draft.text = Some(match draft.text.take() {
                    Some(quoted) if !quoted.trim().is_empty() => {
                        format!("{reply_text}\n\n{quoted}")
                    }
                    _ => reply_text,
                });

                if let Err(error) = self.store.send_with_undo(draft, ISLAND_UNDO_SECONDS).await {
                    self.restore_failed_reply(send_token, reply_shared, error);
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
                self.reply_draft.set(String::new());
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

    /// Cancels an in-flight quick reply during the undo window and restores the
    /// draft text so the user can edit or discard it.
    pub(crate) fn undo_send(self) {
        let IslandPhase::Sending {
            compose_id,
            outbox_id,
            reply_text,
            released: false,
            ..
        } = self.phase.get_untracked()
        else {
            return;
        };

        self.bump_timer();
        self.island.with(|state| {
            state.send_gen = state.send_gen.wrapping_add(1);
            if outbox_id.is_none() {
                state.pending_cancel_compose = compose_id;
            }
        });

        batch(|| {
            self.reply_draft.set(reply_text.to_string());
            self.phase.set(IslandPhase::Expanded);
        });

        if let Some(id) = outbox_id {
            self.spawn_task(async move {
                if let Err(error) = self.store.cancel_outgoing(id).await {
                    log::debug!("dynamic island undo cancel failed: {error:?}");
                }
            });
        }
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
        self.dismiss();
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
    /// the Dynamic Island.
    pub(crate) fn open_current_message(self) {
        let Some(alert) = self.alert.get_untracked() else {
            self.dismiss();
            return;
        };
        if let Some(message_id) = alert.message_id {
            self.open_message(message_id);
            self.dismiss();
        } else {
            // Preview alert: clicking the header expands the quick reply bar.
            self.expand();
        }
    }

    /// Smoothly retracts the Dynamic Island back into the notch and closes the
    /// overlay window.
    pub(crate) fn dismiss(self) {
        let current = self.phase.get_untracked();
        if matches!(current, IslandPhase::Hidden | IslandPhase::Closing) {
            return;
        }
        let timer_id = self.bump_timer();
        self.island.with(|state| {
            state.hovered = false;
            state.input_focused = false;
        });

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

    fn close_now(self) {
        let next = self.island.with(|state| state.queue.pop_front());
        if let Some(alert) = next {
            self.show_alert(alert);
        } else {
            batch(|| {
                self.reply_draft.set(String::new());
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

    fn restore_failed_reply(self, send_token: u64, reply_text: SharedString, error: Message) {
        if !self.is_active_send(send_token) {
            return;
        }
        self.store.report("compose.outbox.send_failed", error);
        batch(|| {
            self.reply_draft.set(reply_text.to_string());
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
            Event::OutboxChanged(items) => {
                // Check for deferred undo cancellation first.
                let pending_cancel = self.island.with(|state| state.pending_cancel_compose);
                if let Some(compose_id) = pending_cancel
                    && let Some(item) = items.iter().find(|item| item.compose == compose_id)
                {
                    let id = item.id;
                    self.island
                        .with(|state| state.pending_cancel_compose = None);
                    self.spawn_task(async move {
                        if let Err(error) = self.store.cancel_outgoing(id).await {
                            log::debug!("dynamic island deferred cancel failed: {error:?}");
                        }
                    });
                }

                // Bind OutboxId for an active quick-reply send.
                let current = self.phase.get_untracked();
                if let IslandPhase::Sending {
                    compose_id: Some(cid),
                    outbox_id,
                    reply_text,
                    undo_secs,
                    send_token,
                    released,
                } = current
                    && let Some(item) = items.iter().find(|item| item.compose == cid)
                {
                    // The outbox reports the failure and keeps the reply; a
                    // second copy here could be sent twice. Without a
                    // connection it goes out later by itself.
                    if let OutboxState::Failed(failure) = &item.state {
                        self.finish(if item.accepted {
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
            }
            Event::MessageSent { id, .. } => {
                if let IslandPhase::Sending {
                    outbox_id: Some(active_id),
                    ..
                } = self.phase.get_untracked()
                    && active_id == *id
                {
                    self.finish(IslandPhase::Sent);
                }
            }
            _ => {}
        }
    }
}
