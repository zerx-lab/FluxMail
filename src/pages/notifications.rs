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
        Preferences, alert_panel_supported, dynamic_island_supported, try_use_mail_alerts,
        use_preferences, use_store,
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

    let form = ui::form().row(scope_choice(prefs));
    let form = if alert_panel_supported() {
        delivery_mode(prefs, alerts, on, form)
    } else {
        form
    };
    let form = match alerts {
        Some(alerts) => form.row_when(move || system.get(), move || system_permission(alerts)),
        None => form,
    };
    let form = form
        .row_when(move || system.get(), move || content_choice(prefs))
        .footer(move || {
            if on() {
                nsh_core::t!(background_note())
            } else {
                String::new()
            }
        });

    view()
        .gap_6()
        .child(form)
        .child(when(
            move || scope.get() == AlertScope::Important,
            move || engine.map(|engine| ui::cross_fade(people::section(store, engine))),
        ))
        .child(when(on, move || {
            ui::cross_fade(
                view()
                    .gap_6()
                    .child(ui::form_section(
                        tr("notifications.quiet.title"),
                        quiet::hours(prefs),
                    ))
                    .child(engine.map(|engine| folders::section(store, engine))),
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
    .stacked()
    .row()
    .hint(move || {
        nsh_core::t!(match prefs.alert_rules().scope {
            AlertScope::All => "notifications.scope.all_hint",
            AlertScope::Important => "notifications.scope.important_hint",
            AlertScope::Off => "notifications.scope.off_hint",
        })
    })
}

fn delivery_mode(
    prefs: Preferences,
    alerts: Option<MailAlerts>,
    on: impl Fn() -> bool + Copy + 'static,
    form: ui::Form,
) -> ui::Form {
    // The same preference picks the platform's own alert panel: the Dynamic
    // Island on macOS, the bottom-right notification panel on Windows.
    let panel_mode = if dynamic_island_supported() {
        "notifications.mail.mode.dynamic_island"
    } else {
        "notifications.mail.mode.panel"
    };
    let form = form.row_when(on, move || {
        ui::choice(
            "notifications.mail.title",
            vec![
                option(
                    MailNotificationMode::System,
                    "notifications.mail.mode.system",
                ),
                option(MailNotificationMode::DynamicIsland, panel_mode),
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
        )
        .row()
    });
    let Some(alerts) = alerts else {
        return form;
    };
    let preview = if dynamic_island_supported() {
        "notifications.mail.preview"
    } else {
        "notifications.mail.preview_panel"
    };
    form.row_when(
        move || on() && prefs.mail_notification().uses_dynamic_island(),
        move || {
            ui::setting(tr("notifications.mail.preview_row")).control(
                ui::button(Variant::Outline, tr(preview))
                    .on_press(move || alerts.present_preview()),
            )
        },
    )
}

fn system_permission(alerts: MailAlerts) -> impl IntoElement {
    ui::setting(tr("notifications.mail.permission.title"))
        .hint(move || {
            nsh_core::t!(match alerts.permission() {
                NotificationPermission::Granted => "notifications.mail.permission.granted",
                NotificationPermission::Default => "notifications.mail.permission.default",
                NotificationPermission::Denied => "notifications.mail.permission.denied",
                NotificationPermission::Unavailable => "notifications.mail.permission.unavailable",
            })
        })
        .control(when(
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
    .stacked()
    .row()
    .hint(tr("notifications.content.hint"))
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
