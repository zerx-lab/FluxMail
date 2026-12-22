//! New mail alerts: which mail alerts, how it is announced, what a
//! notification shows, and when the app keeps quiet.

mod folders;
mod people;
mod quiet;

use nsh_core::{notifications::NotificationPermission, platform::Os, prelude::*};

use crate::{
    extensions::{SlotId, SurfaceId, ensure_extensions},
    i18n::tr,
    store::{
        AlertContent, AlertRules, AlertScope, MailAlerts, MailNotificationMode, Message,
        Preferences, dynamic_island_supported, try_use_mail_alerts, use_preferences, use_store,
    },
    ui::{self, Variant, option},
};

/// Standalone hot-swappable notifications settings surface.
pub(crate) fn notifications_settings_surface() -> impl IntoElement {
    ensure_extensions().render_surface(
        SurfaceId::SETTINGS_NOTIFICATIONS,
        notifications_settings_view,
    )
}

fn notifications_settings_view() -> impl IntoElement {
    let store = use_store();
    let prefs = use_preferences();
    let alerts = try_use_mail_alerts();
    let scope = computed(move || prefs.alert_rules().scope);
    let on = move || scope.get() != AlertScope::Off;
    let system = computed(move || on() && prefs.mail_notification().uses_system());

    if let Some(alerts) = alerts {
        alerts.refresh_permission();
    }
    // Loaded once for the parts below, which come and go with the scope.
    let engine = alerts.map(EngineSettings::load);

    view()
        .gap_6()
        .child(ui::section(
            tr("notifications.scope.title"),
            scope_choice(prefs),
        ))
        .child(when(
            move || scope.get() == AlertScope::Important,
            move || engine.map(|engine| ui::cross_fade(people::section(store, engine))),
        ))
        .child(dynamic_island_supported().then(|| {
            when(on, move || {
                ui::cross_fade(ui::section(
                    tr("notifications.mail.title"),
                    delivery_mode(prefs, alerts),
                ))
            })
        }))
        .child(when(system, move || {
            ui::cross_fade(
                view()
                    .gap_6()
                    .child(alerts.map(|alerts| {
                        ui::section(
                            tr("notifications.mail.permission.title"),
                            system_permission(alerts),
                        )
                    }))
                    .child(ui::section(
                        tr("notifications.content.title"),
                        content_choice(prefs),
                    )),
            )
        }))
        .child(when(on, move || {
            ui::cross_fade(
                view()
                    .gap_6()
                    .child(ui::section(
                        tr("notifications.quiet.title"),
                        quiet::hours(prefs),
                    ))
                    .child(engine.map(|engine| folders::section(store, engine)))
                    .child(ui::section(
                        tr("notifications.background.title"),
                        ui::note(tr(background_note())),
                    )),
            )
        }))
        .child(ensure_extensions().render_slot(SlotId::SettingsNotificationsAfter))
}

/// The settings the engine keeps, as this page loads them.
#[derive(Clone, Copy)]
struct EngineSettings {
    /// The page's: a retry goes on after its button is gone.
    owner: Owner,
    alerts: MailAlerts,
    failed: Signal<Option<Message>>,
}

impl EngineSettings {
    fn load(alerts: MailAlerts) -> Self {
        let settings = Self {
            owner: Owner::current(),
            alerts,
            failed: signal(None),
        };
        settings.reload();
        settings
    }

    fn reload(self) {
        self.failed.set(None);
        self.owner.run(|| {
            spawn(async move {
                if let Err(message) = self.alerts.load_settings().await {
                    self.failed.set(Some(message));
                }
            });
        });
    }

    /// `content` once the settings are there; until then that they are on
    /// their way, or why not and how to try again.
    fn show<E: IntoElement + 'static>(self, content: impl Fn() -> E + 'static) -> impl IntoElement {
        let loaded = computed(move || self.alerts.settings().is_some());
        dynamic(move || {
            if loaded.get() {
                return untracked(|| ui::cross_fade(content()).into_element());
            }
            match self.failed.get() {
                Some(message) => view()
                    .gap_2()
                    .child(ui::inline_error(move || message.text()))
                    .child(
                        ui::button(Variant::Outline, tr("common.retry"))
                            .self_start()
                            .on_press(move || self.reload()),
                    )
                    .into_element(),
                None => ui::loading_banner("notifications.loading").into_element(),
            }
        })
    }
}

fn scope_choice(prefs: Preferences) -> impl IntoElement {
    view()
        .gap_3()
        .child(
            ui::choice(
                "notifications.scope.title",
                vec![
                    option(AlertScope::All, "notifications.scope.all"),
                    option(AlertScope::Important, "notifications.scope.important"),
                    option(AlertScope::Off, "notifications.scope.off"),
                ],
                move || prefs.alert_rules().scope,
                move |scope| {
                    prefs.set_alert_rules(AlertRules {
                        scope,
                        ..untracked(|| prefs.alert_rules())
                    });
                },
            )
            .stacked(),
        )
        .child(ui::note(move || {
            nsh_core::t!(match prefs.alert_rules().scope {
                AlertScope::All => "notifications.scope.all_hint",
                AlertScope::Important => "notifications.scope.important_hint",
                AlertScope::Off => "notifications.scope.off_hint",
            })
        }))
}

fn delivery_mode(prefs: Preferences, alerts: Option<MailAlerts>) -> impl IntoElement {
    view()
        .gap_3()
        .child(ui::choice(
            "notifications.mail.title",
            vec![
                option(
                    MailNotificationMode::System,
                    "notifications.mail.mode.system",
                ),
                option(
                    MailNotificationMode::DynamicIsland,
                    "notifications.mail.mode.dynamic_island",
                ),
                option(MailNotificationMode::Both, "notifications.mail.mode.both"),
            ],
            move || prefs.mail_notification(),
            move |mode| {
                prefs.set_mail_notification(mode);
                if mode.uses_system()
                    && let Some(alerts) = alerts
                {
                    alerts.refresh_permission();
                }
            },
        ))
        .child(ui::note(tr("notifications.mail.hint")))
        .child(dynamic(move || {
            let alerts = alerts?;
            prefs.mail_notification().uses_dynamic_island().then(|| {
                view()
                    .pt_2()
                    .gap_2()
                    .items_start()
                    .child(
                        ui::button(Variant::Outline, tr("notifications.mail.preview"))
                            .on_press(move || alerts.present_preview()),
                    )
                    .child(ui::note(tr("notifications.mail.preview_hint")))
                    .into_element()
            })
        }))
}

fn system_permission(alerts: MailAlerts) -> impl IntoElement {
    view()
        .gap_3()
        .items_start()
        .child(ui::note(move || {
            let key = match alerts.permission() {
                NotificationPermission::Granted => "notifications.mail.permission.granted",
                NotificationPermission::Default => "notifications.mail.permission.default",
                NotificationPermission::Denied => "notifications.mail.permission.denied",
                NotificationPermission::Unavailable => "notifications.mail.permission.unavailable",
            };
            SharedString::from(nsh_core::t!(key))
        }))
        .child(when(
            move || alerts.permission() == NotificationPermission::Default,
            move || {
                ui::button(
                    Variant::Outline,
                    tr("notifications.mail.permission.request"),
                )
                .on_press(move || alerts.request_permission())
            },
        ))
}

fn content_choice(prefs: Preferences) -> impl IntoElement {
    view()
        .gap_3()
        .child(
            ui::choice(
                "notifications.content.title",
                vec![
                    option(AlertContent::Full, "notifications.content.full"),
                    option(AlertContent::Sender, "notifications.content.sender"),
                ],
                move || prefs.alert_rules().content,
                move |content| {
                    prefs.set_alert_rules(AlertRules {
                        content,
                        ..untracked(|| prefs.alert_rules())
                    });
                },
            )
            .stacked(),
        )
        .child(ui::note(tr("notifications.content.hint")))
}

/// What becomes of the alerts while the app is not in front. NSH has no
/// background work on the phones: the app syncs only while it runs.
fn background_note() -> &'static str {
    match os() {
        Os::Ios => "notifications.background.ios",
        Os::Android => "notifications.background.android",
        _ => "notifications.background.desktop",
    }
}
