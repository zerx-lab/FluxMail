//! macOS incoming mail alert router and Dynamic Island state controller.
//!
//! Strictly active on macOS desktop (`is_desktop() && os() == Os::MacOs`).
//! Subscribes to [`Store`] events (`MessagesUpserted`, `NewMail`, `OutboxChanged`,
//! `MessageSent`, `OutgoingCanceled`) and routes newly arrived messages to
//! macOS system notifications, the floating notch Dynamic Island, or both,
//! according to [`Preferences::mail_notification`].

use std::{
    collections::{HashMap, VecDeque},
    time::Duration,
};

use fluxmail_proto::{
    AccountId, ComposeId, Event, FailureKind, FlagChange, JunkState, MailboxId, MailboxRole,
    MessageId, MessageScope, MessageSummary, OutboxId, OutboxState, QuoteKind, QuoteLabels,
    QuoteRequest, QuoteStyle, VerificationCode,
};
use nsh_core::{
    notifications::{Notification, NotificationPermission},
    platform::Os,
    prelude::*,
};

use super::{Message, Preferences, Residency, Store, next_compose_id, try_use_residency};
use crate::nav::Nav;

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

/// Maximum number of recent message summaries retained for instant alert lookup.
const SUMMARY_CACHE_CAPACITY: usize = 256;

/// Returns whether macOS incoming mail notifications & Dynamic Island are active
/// on the current platform.
pub(crate) fn macos_mail_alerts_supported() -> bool {
    is_desktop() && os() == Os::MacOs
}

/// Metadata displayed for an incoming email in the macOS Dynamic Island.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IncomingMailAlert {
    /// `None` when triggered by the Settings preview button.
    pub(crate) message_id: Option<MessageId>,
    pub(crate) account_id: Option<AccountId>,
    pub(crate) mailbox_id: Option<MailboxId>,
    pub(crate) sender_name: SharedString,
    /// First name / compact handle shown in "Sending to <name>…".
    pub(crate) sender_short_name: SharedString,
    pub(crate) sender_address: SharedString,
    pub(crate) subject: SharedString,
    pub(crate) preview: Option<SharedString>,
    pub(crate) is_vip: bool,
    pub(crate) phishing: bool,
    /// The sender may show their domain's logo or site icon: the message
    /// has a `From` and is neither marked junk nor phishing.
    pub(crate) domain_pictures: bool,
    pub(crate) verification: Option<VerificationCode>,
}

impl IncomingMailAlert {
    /// Builds an alert from a stored [`MessageSummary`].
    pub(crate) fn from_summary(summary: &MessageSummary, is_vip: bool) -> Self {
        let (sender_name, sender_address) = match &summary.from {
            Some(from) => {
                let addr = from.address.trim();
                let name = from
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .unwrap_or(addr);
                (name.to_owned(), addr.to_owned())
            }
            None => (nsh_core::t!("mail.unknown_sender"), String::new()),
        };
        let sender_short_name = short_sender_name(&sender_name, &sender_address);
        let subject = summary.subject.trim();
        let subject = if subject.is_empty() {
            nsh_core::t!("mail.no_subject")
        } else {
            subject.to_owned()
        };
        let preview = summary
            .preview
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(|text| SharedString::from(text.to_owned()));
        Self {
            message_id: Some(summary.id),
            account_id: Some(summary.account),
            mailbox_id: Some(summary.mailbox),
            sender_name: SharedString::from(sender_name),
            sender_short_name: SharedString::from(sender_short_name),
            sender_address: SharedString::from(sender_address),
            subject: SharedString::from(subject),
            preview,
            is_vip,
            phishing: summary.phishing(),
            domain_pictures: summary.from.is_some()
                && summary.junk_state() != JunkState::Junk
                && !summary.phishing(),
            verification: None,
        }
    }

    /// Sample alert used by the Settings preview button so users can try the
    /// Dynamic Island animation, quick reply, and undo flow without waiting
    /// for a real incoming email.
    pub(crate) fn preview_sample() -> Self {
        let sender = nsh_core::t!("notifications.island.preview_sender");
        let short = short_sender_name(&sender, "sam@fluxmail.app");
        Self {
            message_id: None,
            account_id: None,
            mailbox_id: None,
            sender_name: SharedString::from(sender),
            sender_short_name: SharedString::from(short),
            sender_address: SharedString::from("sam@fluxmail.app"),
            subject: SharedString::from(nsh_core::t!("notifications.island.preview_subject")),
            preview: None,
            is_vip: false,
            phishing: false,
            domain_pictures: false,
            verification: None,
        }
    }

    /// The secondary line shown under the sender name (subject, or preview when
    /// subject is empty).
    pub(crate) fn subtitle(&self) -> SharedString {
        if !self.subject.is_empty() {
            self.subject.clone()
        } else {
            self.preview.clone().unwrap_or_default()
        }
    }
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
struct SummaryCache {
    by_id: HashMap<MessageId, MessageSummary>,
    order: VecDeque<MessageId>,
}

impl SummaryCache {
    fn insert(&mut self, summary: MessageSummary) {
        let id = summary.id;
        if let Some(pos) = self.order.iter().position(|known| *known == id) {
            self.order.remove(pos);
        }
        self.order.push_back(id);
        self.by_id.insert(id, summary);
        while self.order.len() > SUMMARY_CACHE_CAPACITY {
            if let Some(evicted) = self.order.pop_front() {
                self.by_id.remove(&evicted);
            }
        }
    }

    fn get(&self, id: MessageId) -> Option<MessageSummary> {
        self.by_id.get(&id).cloned()
    }
}

#[derive(Default)]
struct PendingState {
    queue: VecDeque<IncomingMailAlert>,
    hovered: bool,
    input_focused: bool,
    /// Generation counter cancelling stale auto-dismiss / hover / close timers.
    timer_gen: u64,
    /// Generation counter for active quick-reply send attempts.
    send_gen: u64,
    /// Set if the user pressed Undo before `OutboxChanged` reported the `OutboxId`.
    pending_cancel_compose: Option<ComposeId>,
    /// System notification permission cached once checked.
    permission_requested: bool,
}

/// Ambient macOS notification router and Dynamic Island controller.
#[derive(Clone, Copy)]
pub(crate) struct MailAlerts {
    owner: Owner,
    store: Store,
    prefs: Preferences,
    nav: Nav,
    residency: Option<Residency>,
    phase: Signal<IslandPhase>,
    alert: Signal<Option<IncomingMailAlert>>,
    reply_draft: Signal<String>,
    /// The reply field takes the focus once it shows.
    reply_focus: Signal<bool>,
    permission: Signal<NotificationPermission>,
    summaries: Stored<SummaryCache>,
    pending: Stored<PendingState>,
}

/// Returns the ambient [`MailAlerts`] if mounted in the current tree.
pub(crate) fn try_use_mail_alerts() -> Option<MailAlerts> {
    use_context::<MailAlerts>()
}

impl MailAlerts {
    /// Starts listening for incoming mail events and system notification clicks.
    /// Safe to create on every platform; all alerting behavior is gated to
    /// macOS desktop (`macos_mail_alerts_supported()`).
    pub(crate) fn start(store: Store, prefs: Preferences, nav: Nav) -> Self {
        let alerts = Self {
            owner: Owner::current(),
            store,
            prefs,
            nav,
            residency: try_use_residency(),
            phase: signal(IslandPhase::Hidden),
            reply_focus: signal(false),
            alert: signal(None),
            reply_draft: signal(String::new()),
            permission: signal(NotificationPermission::Default),
            summaries: stored(SummaryCache::default()),
            pending: stored(PendingState::default()),
        };

        let listener_id = store.subscribe_events(move |event| alerts.on_engine_event(event));
        cleanup(move || store.unsubscribe_event(listener_id));

        // Track macOS system notification permission and handle notification clicks.
        if macos_mail_alerts_supported() {
            alerts.refresh_permission();
            alerts.spawn_task(async move {
                loop {
                    let id = next_notification_press().await;
                    alerts.handle_system_notification_press(&id);
                }
            });
        }

        alerts
    }

    /// Spawns `future` under the root owner that created [`MailAlerts`], so
    /// transient UI branches (such as the reply pill inside `dynamic`) never
    /// cancel timers or in-flight sends when they unmount.
    fn spawn_task(self, future: impl Future<Output = ()> + 'static) {
        self.owner.run(|| {
            spawn(future);
        });
    }

    /// Current cached macOS system notification permission (tracked).
    pub(crate) fn permission(self) -> NotificationPermission {
        self.permission.get()
    }

    /// Queries the current system notification permission without prompting.
    pub(crate) fn refresh_permission(self) {
        if !macos_mail_alerts_supported() {
            return;
        }
        self.spawn_task(async move {
            let status = notification_permission().await;
            self.permission.set(status);
        });
    }

    /// Prompts the user for macOS system notification permission.
    pub(crate) fn request_permission(self) {
        if !macos_mail_alerts_supported() {
            return;
        }
        self.pending.with(|state| state.permission_requested = true);
        self.spawn_task(async move {
            let status = request_notification_permission().await;
            self.permission.set(status);
        });
    }

    /// Whether the Dynamic Island overlay window should currently be mounted.
    pub(crate) fn is_window_open(self) -> bool {
        macos_mail_alerts_supported() && !matches!(self.phase.get(), IslandPhase::Hidden)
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
        if !macos_mail_alerts_supported() {
            return;
        }
        self.present_alert(IncomingMailAlert::preview_sample());
    }

    /// Presents `alert` in the macOS Dynamic Island (or queues it if the user is
    /// actively composing/sending a reply on another alert).
    pub(crate) fn present_alert(self, alert: IncomingMailAlert) {
        if !macos_mail_alerts_supported() {
            return;
        }
        let busy = matches!(
            self.phase.get_untracked(),
            IslandPhase::Sending { .. } | IslandPhase::Sent | IslandPhase::Kept { .. }
        ) || (matches!(self.phase.get_untracked(), IslandPhase::Expanded)
            && !self.reply_draft.with_untracked(|s| s.trim().is_empty()));
        if busy {
            self.pending.with(|state| {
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
        self.pending.with(|state| state.hovered = hovered);
        if hovered {
            self.bump_timer();
            if matches!(self.phase.get_untracked(), IslandPhase::Compact) {
                self.phase.set(IslandPhase::Expanded);
            }
            return;
        }
        let phase = self.phase.get_untracked();
        let has_draft = self.reply_draft.with_untracked(|s| !s.trim().is_empty());
        let focused = self.pending.with(|state| state.input_focused);
        if matches!(phase, IslandPhase::Expanded) && !has_draft && !focused {
            let timer_id = self.bump_timer();
            self.spawn_task(async move {
                timer(HOVER_COLLAPSE_GRACE).await;
                let still_idle = self.pending.with(|state| {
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
        self.pending.with(|state| state.input_focused = focused);
        if focused {
            self.bump_timer();
            if matches!(self.phase.get_untracked(), IslandPhase::Compact) {
                self.phase.set(IslandPhase::Expanded);
            }
        } else {
            let hovered = self.pending.with(|state| state.hovered);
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
        let send_token = self.pending.with(|state| {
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
        self.pending.with(|state| {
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
            self.nav.open_message(alert.mailbox_id, message_id);
            self.focus_main_window();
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
        self.pending.with(|state| {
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
            let still_closing = self.pending.with(|state| state.timer_gen == timer_id)
                && matches!(self.phase.get_untracked(), IslandPhase::Closing);
            if still_closing {
                self.close_now();
            }
        });
    }

    fn close_now(self) {
        let next = self.pending.with(|state| state.queue.pop_front());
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
            if self.pending.with(|state| state.timer_gen == timer_id)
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
        self.pending.with(|state| {
            state.timer_gen = state.timer_gen.wrapping_add(1);
            state.timer_gen
        })
    }

    fn schedule_auto_dismiss(self, expected_gen: u64, delay: Duration) {
        self.spawn_task(async move {
            timer(delay).await;
            let should_dismiss = self.pending.with(|state| {
                state.timer_gen == expected_gen && !state.hovered && !state.input_focused
            }) && matches!(self.phase.get_untracked(), IslandPhase::Compact);
            if should_dismiss {
                self.dismiss();
            }
        });
    }

    fn focus_main_window(self) {
        if let Some(residency) = self.residency {
            residency.show();
        }
    }

    fn on_engine_event(self, event: &Event) {
        match event {
            Event::MessagesUpserted(messages) => {
                self.summaries.with(|cache| {
                    for message in messages {
                        cache.insert(message.clone());
                    }
                });
            }
            Event::NewMail {
                account,
                messages,
                vip,
            } => {
                if !macos_mail_alerts_supported() || messages.is_empty() {
                    return;
                }
                self.handle_new_mail(*account, messages.clone(), vip.clone());
            }
            Event::OutboxChanged(items) => {
                // Check for deferred undo cancellation first.
                let pending_cancel = self.pending.with(|state| state.pending_cancel_compose);
                if let Some(compose_id) = pending_cancel
                    && let Some(item) = items.iter().find(|item| item.compose == compose_id)
                {
                    let id = item.id;
                    self.pending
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
    fn handle_new_mail(self, _account: AccountId, messages: Vec<MessageId>, vip: Vec<MessageId>) {
        // Pick the newest message from the batch (last in engine arrival order).
        let Some(&target_id) = messages.last() else {
            return;
        };
        let is_vip = vip.contains(&target_id);
        let cached = self.summaries.with(|cache| cache.get(target_id));
        if let Some(summary) = cached {
            self.dispatch_incoming_alert(IncomingMailAlert::from_summary(&summary, is_vip));
            return;
        }
        // Fallback when `NewMail` arrived before an upsert cache hit (e.g. unsnooze):
        self.spawn_task(async move {
            let fetched = self
                .store
                .messages(MessageScope::Role(MailboxRole::Inbox), None, 20)
                .await
                .ok()
                .and_then(|list| list.into_iter().find(|msg| msg.id == target_id));
            if let Some(summary) = fetched {
                self.summaries.with(|cache| cache.insert(summary.clone()));
                self.dispatch_incoming_alert(IncomingMailAlert::from_summary(&summary, is_vip));
            }
        });
    }
    fn dispatch_incoming_alert(self, alert: IncomingMailAlert) {
        let mode = untracked(|| self.prefs.mail_notification());
        if mode.uses_system() {
            self.send_system_notification(&alert);
        }
        if mode.uses_dynamic_island() {
            self.present_alert(alert);
        }
    }

    fn send_system_notification(self, alert: &IncomingMailAlert) {
        let notif_id = match alert.message_id {
            Some(id) => format!("mail:{}", id.get()),
            None => "mail:preview".to_owned(),
        };
        let title = alert.sender_name.to_string();
        let body = match &alert.preview {
            Some(preview)
                if !alert.subject.is_empty() && preview.as_ref() != alert.subject.as_ref() =>
            {
                format!("{}\n{}", alert.subject, preview)
            }
            _ => alert.subtitle().to_string(),
        };
        self.spawn_task(async move {
            let mut perm = notification_permission().await;
            if perm == NotificationPermission::Default {
                let already_asked = self.pending.with(|state| {
                    let prev = state.permission_requested;
                    state.permission_requested = true;
                    prev
                });
                if !already_asked {
                    perm = request_notification_permission().await;
                }
            }
            self.permission.set(perm);
            if perm == NotificationPermission::Granted {
                let _ = show_notification(Notification::new(notif_id, title, body)).await;
            }
        });
    }

    fn handle_system_notification_press(self, id: &str) {
        let Some(raw) = id.strip_prefix("mail:") else {
            return;
        };
        let Ok(numeric) = raw.parse::<i64>() else {
            return;
        };
        let message_id = MessageId::new(numeric);
        let mailbox = self
            .summaries
            .with(|cache| cache.get(message_id).map(|msg| msg.mailbox));
        self.nav.open_message(mailbox, message_id);
        self.focus_main_window();
    }
}

/// Extracts a concise display name for "Sending to <name>…": first token of a
/// display name (e.g. `"Sam Carter"` -> `"Sam"`), or the local part of an email
/// address (e.g. `"sam@example.com"` -> `"sam"`).
pub(crate) fn short_sender_name(name: &str, address: &str) -> String {
    let trimmed = name.trim();
    if !trimmed.is_empty()
        && !trimmed.contains('@')
        && let Some(first) = trimmed.split_whitespace().next()
    {
        return first.to_owned();
    }
    let addr = if trimmed.contains('@') {
        trimmed
    } else {
        address.trim()
    };
    if let Some((local, _)) = addr.split_once('@')
        && !local.is_empty()
    {
        return local.to_owned();
    }
    if !trimmed.is_empty() {
        trimmed.to_owned()
    } else {
        addr.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_sender_name_picks_first_name_or_local_part() {
        assert_eq!(short_sender_name("Sam Carter", "sam@example.com"), "Sam");
        assert_eq!(short_sender_name("Ada", "ada@example.org"), "Ada");
        assert_eq!(
            short_sender_name("sam@example.com", "sam@example.com"),
            "sam"
        );
        assert_eq!(short_sender_name("", "alice@corp.io"), "alice");
        assert_eq!(short_sender_name("林微", "lin@example.cn"), "林微");
    }
}
