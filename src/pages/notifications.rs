//! macOS-only settings section for incoming mail alerts: choose between macOS
//! system notifications, the floating notch Dynamic Island, or both.

use nsh_core::{notifications::NotificationPermission, prelude::*};

use crate::{
    extensions::{SlotId, SurfaceId, ensure_extensions},
    i18n::tr,
    store::{MailNotificationMode, Preferences, try_use_mail_alerts, use_preferences},
    ui::{self, Variant, option},
};

/// Standalone hot-swappable macOS notifications settings surface.
pub(crate) fn notifications_settings_surface() -> impl IntoElement {
    ensure_extensions().render_surface(
        SurfaceId::SETTINGS_NOTIFICATIONS,
        notifications_settings_view,
    )
}

fn notifications_settings_view() -> impl IntoElement {
    let prefs = use_preferences();
    let extensions = ensure_extensions();
    let alerts = try_use_mail_alerts();

    if let Some(alerts) = alerts {
        alerts.refresh_permission();
    }

    view()
        .gap_6()
        .child(ui::section(
            tr("notifications.mail.title"),
            delivery_mode(prefs, alerts),
        ))
        .child(dynamic(move || {
            let alerts = alerts?;
            prefs.mail_notification().uses_system().then(|| {
                ui::section(
                    tr("notifications.mail.permission.title"),
                    system_permission(alerts),
                )
                .into_element()
            })
        }))
        .child(extensions.render_slot(SlotId::SettingsNotificationsAfter))
}

fn delivery_mode(prefs: Preferences, alerts: Option<crate::store::MailAlerts>) -> impl IntoElement {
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

fn system_permission(alerts: crate::store::MailAlerts) -> impl IntoElement {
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
