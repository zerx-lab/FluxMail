//! Alerts for new mail: picks what the person asked to hear about, gathers
//! mail that arrives together into one alert, and shows it as a system
//! notification, in the macOS Dynamic Island, or both.
//!
//! Which mail, when and what an alert says is in [`super::alert_rules`]; the
//! island itself is in [`island`].

mod follow_up;
mod island;

use std::{
    cmp::Reverse,
    collections::{HashMap, VecDeque},
    time::Duration,
};

use fluxmail_proto::{
    AccountId, CodeExposure, Event, JunkState, MailboxId, MessageId, MessageSummary,
    NewMailSettings, Query, Response, VerificationCode,
};
use nsh_core::{
    notifications::{Notification, NotificationPermission},
    prelude::*,
};

use self::island::IslandState;
pub(crate) use self::island::{IslandPhase, alert_panel_supported, dynamic_island_supported};
use super::{
    Message, Preferences, Residency, Store,
    alert_rules::{self, AlertContent, LISTED},
    gmail::{Either, race},
    try_use_residency,
};
use crate::nav::Nav;

/// How long mail that arrives together is gathered into one alert.
const GATHER: Duration = Duration::from_millis(900);

/// How long a system notification waits to learn whether a message carries a
/// sign-in code.
const CODE_LOOKUP: Duration = Duration::from_secs(5);

/// Maximum number of recent message summaries retained for instant alert lookup.
const SUMMARY_CACHE_CAPACITY: usize = 256;

/// What an alert shows of an incoming message.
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
    /// When the message was sent, in Unix seconds; `None` in the preview.
    pub(crate) date: Option<i64>,
    pub(crate) preview: Option<SharedString>,
    pub(crate) is_vip: bool,
    pub(crate) phishing: bool,
    /// The sender may show their domain's logo or site icon: the message
    /// has a `From` and is neither marked junk nor phishing.
    pub(crate) domain_pictures: bool,
    pub(crate) verification: Option<VerificationCode>,
    /// How many more messages arrived together with this one.
    pub(crate) others: usize,
}

impl IncomingMailAlert {
    /// Builds an alert from a stored [`MessageSummary`].
    pub(crate) fn from_summary(summary: &MessageSummary, is_vip: bool) -> Self {
        let (sender_name, sender_short_name, sender_address) = match &summary.from {
            Some(from) => {
                let addr = from.address.trim();
                let name = from
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .unwrap_or(addr);
                (
                    name.to_owned(),
                    short_sender_name(name, addr),
                    addr.to_owned(),
                )
            }
            None => {
                let unknown = nsh_core::t!("mail.reader.unknown_sender");
                (unknown.clone(), unknown, String::new())
            }
        };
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
            date: Some(summary.date),
            preview,
            is_vip,
            phishing: summary.phishing(),
            domain_pictures: summary.from.is_some()
                && summary.junk_state() != JunkState::Junk
                && !summary.phishing(),
            verification: None,
            others: 0,
        }
    }

    /// Sample alert used by the Settings preview button so users can try the
    /// alert panel, quick reply, verification copy, and undo flow without
    /// waiting for a real incoming email.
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
            date: None,
            preview: None,
            is_vip: false,
            phishing: false,
            domain_pictures: false,
            verification: None,
            others: 0,
        }
    }

    /// The secondary line shown under the sender name (subject, or preview when
    /// subject is empty), with how many more arrived.
    pub(crate) fn subtitle(&self) -> SharedString {
        let line = if !self.subject.is_empty() {
            self.subject.clone()
        } else {
            self.preview.clone().unwrap_or_default()
        };
        if self.others == 0 {
            return line;
        }
        nsh_core::t!(
            "notifications.island.others",
            subject = line,
            count = self.others
        )
        .into()
    }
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

    fn remove(&mut self, id: MessageId) {
        if self.by_id.remove(&id).is_some() {
            self.order.retain(|known| *known != id);
        }
    }
}

/// New mail an alert was picked for.
#[derive(Clone, Copy)]
pub(super) struct Arrival {
    pub(super) id: MessageId,
    pub(super) vip: bool,
}

/// Mail that arrived together and is still there.
pub(super) struct News {
    /// The first [`LISTED`], newest first.
    newest: Vec<IncomingMailAlert>,
    count: usize,
}

/// Ambient router of new mail alerts and Dynamic Island controller.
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
    /// The island was asked to close over a typed reply; the next time
    /// discards it.
    discard_asked: Signal<bool>,
    /// The reply field takes the focus once it shows.
    reply_focus: Signal<bool>,
    island: Stored<IslandState>,
    permission: Signal<NotificationPermission>,
    /// The system was asked for the permission in this run.
    asked: Stored<bool>,
    /// The engine's part of the settings; `None` until loaded.
    settings: Signal<Option<NewMailSettings>>,
    settings_events: Stored<u64>,
    summaries: Stored<SummaryCache>,
    follow_ups: Stored<follow_up::FollowUps>,
    /// Oldest first, waiting for [`GATHER`] to end.
    arrivals: Stored<Vec<Arrival>>,
}

/// Returns the ambient [`MailAlerts`] if mounted in the current tree.
pub(crate) fn try_use_mail_alerts() -> Option<MailAlerts> {
    use_context::<MailAlerts>()
}

impl MailAlerts {
    /// Starts listening for new mail and for presses on its notifications.
    pub(crate) fn start(store: Store, prefs: Preferences, nav: Nav) -> Self {
        let alerts = Self {
            owner: Owner::current(),
            store,
            prefs,
            nav,
            residency: try_use_residency(),
            phase: signal(IslandPhase::Hidden),
            alert: signal(None),
            reply_draft: signal(String::new()),
            discard_asked: signal(false),
            reply_focus: signal(false),
            island: stored(IslandState::default()),
            permission: signal(NotificationPermission::Default),
            asked: stored(false),
            settings: signal(None),
            settings_events: stored(0),
            summaries: stored(SummaryCache::default()),
            follow_ups: stored(follow_up::FollowUps::default()),
            arrivals: stored(Vec::new()),
        };

        let listener_id = store.subscribe_events(move |event| alerts.on_engine_event(event));
        cleanup(move || store.unsubscribe_event(listener_id));

        alerts.refresh_permission();
        alerts.spawn_task(async move {
            loop {
                let id = next_notification_press().await;
                alerts.open_pressed(&id);
            }
        });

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

    /// Whether the system lets the app notify, as last heard (tracked).
    pub(crate) fn permission(self) -> NotificationPermission {
        self.permission.get()
    }

    /// Queries the current system notification permission without prompting.
    pub(crate) fn refresh_permission(self) {
        self.spawn_task(async move {
            let status = notification_permission().await;
            self.permission.set(status);
        });
    }

    /// Prompts the user for the system's notification permission.
    pub(crate) fn request_permission(self) {
        self.asked.replace(true);
        self.spawn_task(async move {
            let status = request_notification_permission().await;
            self.permission.set(status);
        });
    }

    /// The folders and senders the engine treats apart; `None` until
    /// [`Self::load_settings`] (tracked).
    pub(crate) fn settings(self) -> Option<NewMailSettings> {
        self.settings.get()
    }

    pub(crate) async fn load_settings(self) -> Result<(), Message> {
        let before = self.settings_events.get();
        let Response::NewMailSettings(settings) =
            self.store.request(Query::NewMailSettings).await?
        else {
            return Err(Message::Internal("expected new mail settings".to_owned()));
        };
        // A change heard meanwhile is newer than this answer.
        if self.settings_events.get() == before {
            self.settings.set(Some(settings));
        }
        Ok(())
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
            Event::MessagesRemoved { ids, .. } => {
                self.forget_follow_ups(ids);
                self.summaries.with(|cache| {
                    for id in ids {
                        cache.remove(*id);
                    }
                });
                self.forget_queued(ids);
            }
            Event::AccountRemoved { id } => self.forget_reply_account(*id),
            Event::ReplyRemindersChanged(reminders) => self.update_replies(reminders),
            Event::FollowUpNeeded { messages } => self.unanswered(messages),
            Event::TaskReminder {
                message,
                subject,
                at,
            } => self.task_due(*message, *at, subject),
            Event::NewMail {
                messages,
                vip,
                personal,
                ..
            } => self.gather(messages, vip, personal),
            Event::NewMailSettingsChanged(settings) => {
                self.settings_events
                    .with(|events| *events = events.wrapping_add(1));
                self.settings.set(Some(settings.clone()));
            }
            Event::OutboxChanged(_)
            | Event::OutboxUpserted(_)
            | Event::MessageSent { .. }
            | Event::OutgoingCanceled { .. } => self.follow_reply(event),
            _ => {}
        }
    }

    /// Keeps the new mail the person wants to hear about now; the first of
    /// it starts the wait for what arrives together with it.
    fn gather(self, messages: &[MessageId], vip: &[MessageId], personal: &[MessageId]) {
        let rules = untracked(|| self.prefs.alert_rules());
        if untracked(|| rules.quiet.now()) {
            return;
        }
        let first = self.arrivals.with(|waiting| {
            let first = waiting.is_empty();
            waiting.extend(messages.iter().filter_map(|&id| {
                let vip = vip.contains(&id);
                rules
                    .scope
                    .picks(vip, personal.contains(&id))
                    .then_some(Arrival { id, vip })
            }));
            first && !waiting.is_empty()
        });
        if first {
            self.spawn_task(async move {
                timer(GATHER).await;
                let arrived = self.arrivals.with(std::mem::take);
                self.announce(&arrived).await;
            });
        }
    }

    async fn announce(self, arrived: &[Arrival]) {
        let news = self.news(arrived).await;
        let mode = untracked(|| self.prefs.mail_notification());
        if mode.uses_dynamic_island()
            && let Some(alert) = news.newest.first()
        {
            self.present_alert(IncomingMailAlert {
                others: news.count - 1,
                ..alert.clone()
            });
        }
        // Last: it may wait for a message's text.
        if mode.uses_system()
            && let Some(notice) = self.system_notice(news).await
        {
            self.notify(notice);
        }
    }

    /// What is left to tell of `arrived`. Servers list new mail in either
    /// order and accounts report on their own, so the date decides what is
    /// newest. Mail deleted meanwhile does not count.
    pub(super) async fn news(self, arrived: &[Arrival]) -> News {
        let mut found = Vec::with_capacity(arrived.len());
        let mut unread = 0;
        for arrival in arrived.iter().rev() {
            match self.summary(arrival.id).await {
                Ok(summary) => found.push((summary, arrival.vip)),
                Err(Message::NotFound) => {}
                Err(_) => unread += 1,
            }
        }
        found.sort_by_key(|(summary, _)| Reverse(summary.date));
        News {
            newest: found
                .iter()
                .take(LISTED)
                .map(|(summary, vip)| IncomingMailAlert::from_summary(summary, *vip))
                .collect(),
            count: found.len() + unread,
        }
    }

    /// The system notification about `news`. It shows on the lock screen, so
    /// a sign-in code stays out of it, and so does text that could hold one
    /// while the engine cannot tell.
    pub(super) async fn system_notice(self, mut news: News) -> Option<Notification> {
        let content = untracked(|| self.prefs.alert_rules().content);
        if content == AlertContent::Full {
            for alert in &mut news.newest {
                let Some(id) = alert
                    .message_id
                    .filter(|_| alert_rules::may_show_code(alert))
                else {
                    continue;
                };
                let withheld = match race(self.code_exposure(id), timer(CODE_LOOKUP)).await {
                    Either::First(Ok(CodeExposure::None)) => continue,
                    Either::First(Ok(CodeExposure::Recognized)) => "notifications.notice.code",
                    Either::First(Ok(CodeExposure::Possible)) => "notifications.notice.one",
                    Either::First(Err(error)) => {
                        log::debug!("new mail alert: message={id}: {error:?}");
                        "notifications.notice.one"
                    }
                    Either::Second(()) => "notifications.notice.one",
                };
                untracked(|| alert_rules::withhold(alert, withheld));
            }
        }
        untracked(|| alert_rules::notice(&news.newest, news.count, content))
    }

    async fn code_exposure(self, id: MessageId) -> Result<CodeExposure, Message> {
        match self.store.request(Query::CodeExposure { id }).await? {
            Response::CodeExposure(exposure) => Ok(exposure),
            _ => Err(Message::MailOperation),
        }
    }

    async fn summary(self, id: MessageId) -> Result<MessageSummary, Message> {
        if let Some(summary) = self.summaries.with(|cache| cache.get(id)) {
            return Ok(summary);
        }
        self.store
            .message_summary(id)
            .await
            .inspect_err(|error| log::debug!("new mail alert: message={id}: {error:?}"))
    }

    fn notify(self, notice: Notification) {
        self.spawn_task(async move {
            let mut permission = notification_permission().await;
            if permission == NotificationPermission::Default && !self.asked.replace(true) {
                permission = request_notification_permission().await;
            }
            self.permission.set(permission);
            if permission == NotificationPermission::Granted && !show_notification(notice).await {
                log::warn!("new mail alert: the system did not take the notification");
            }
        });
    }

    /// Opens the message a pressed notification was about.
    pub(super) fn open_pressed(self, notification: &str) {
        if let Some(token) = notification.strip_prefix("calendar:") {
            self.focus_main_window();
            // Legacy ids were calendar:<row id>:<start>. SQLite may reuse
            // that row for a different meeting, even at the same time.
            if token.len() == 32 && token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                self.nav.open_calendar_reminder(token.to_owned());
            } else {
                self.store.report(
                    "calendar.open_failed",
                    Message::Label("calendar.alert.expired"),
                );
            }
        } else if let Some((message, at)) = follow_up::pressed(notification) {
            self.store.notifications.dismiss_follow_up(message, at);
            self.open_message(message);
        } else if let Some(id) = alert_rules::noticed_message(notification) {
            self.open_message(id);
        }
    }

    /// Shows the message in its folder. One that is gone by now is said to
    /// be, and the folder on the screen stays.
    fn open_message(self, id: MessageId) {
        self.focus_main_window();
        self.spawn_task(async move {
            // The press may have started the app, so nothing is known of
            // the message yet.
            match self.summary(id).await {
                Ok(message) => self.nav.open_message(Some(message.mailbox), id),
                Err(Message::NotFound) => self.store.report(
                    "notifications.message_gone",
                    Message::Label("notifications.message_gone_hint"),
                ),
                Err(_) => self.nav.open_message(None, id),
            }
        });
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
