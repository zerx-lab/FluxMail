//! Optional, device-only reminders for one sending mailbox. Always begin
//! with an explicit list, even for a sender on a popular public domain.

use fluxmail_proto::{Account, AccountId, ServerSettings};
use nsh_core::prelude::*;

use super::{
    guard::{Guard, error_line},
    shell::tool_dialog,
};
use crate::{
    i18n::tr,
    store::{Domains, Message, RecipientPolicy, Store},
    ui::{self, Icon, Variant},
};

pub(super) fn setting(
    store: Store,
    account: ReadSignal<Account>,
    desktop: bool,
) -> impl IntoElement {
    let id = account.with_untracked(|a| a.id);
    let opened = signal(None::<RecipientPolicy>);
    let open = move || opened.set(store.recipient_policy(id));
    let address = move || {
        account.with(|a| {
            if let Some(ServerSettings::Graph(server)) = &a.settings
                && let Some(mailbox) = &server.mailbox
            {
                return nsh_core::t!(
                    "office.domains.shared",
                    mailbox = mailbox.to_string(),
                    account = a.address.to_string()
                );
            }
            a.address.to_string()
        })
    };
    let name = move || {
        Some(SharedString::from(nsh_core::t!(
            "office.domains.open",
            address = address()
        )))
    };
    let status = move || match store.recipient_policy(id).map(|p| p.domains.count()) {
        None | Some(0) => nsh_core::t!("office.domains.disabled"),
        Some(count) => nsh_core::t!("office.domains.active", count = count),
    };
    when(
        move || account.with(|a| a.settings.is_some()),
        move || {
            let action = if desktop {
                ui::accounts::property(
                    "office.domains.title",
                    ui::sized_icon_label_button(
                        Variant::Ghost,
                        ui::ButtonSize::Sm,
                        Icon::ShieldAlert,
                        status,
                    )
                    .accessibility_label(name)
                    .on_press(open),
                )
                .into_element()
            } else {
                view()
                    .child(ui::row_divider())
                    .child(
                        ui::nav_row(Icon::ShieldAlert, move || {
                            nsh_core::t!("office.domains.mobile", status = status())
                        })
                        .accessibility_label(name)
                        .on_press(open),
                    )
                    .into_element()
            };
            view().child(action).child(dynamic(move || {
                let before = opened.get()?;
                Some(untracked(|| {
                    dialog(store, id, address(), before, move || opened.set(None))
                }))
            }))
        },
    )
}

fn dialog(
    store: Store,
    account: AccountId,
    address: String,
    before: RecipientPolicy,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    store.notifications().defer_sync();
    let was_enabled = before.domains.count() > 0;
    let enabled = signal(was_enabled);
    let initial = before.domains.entered();
    let input = signal(initial.clone());
    let error = signal(None::<Message>);
    let guard = Guard::new(error);
    let dirty =
        computed(move || enabled.get() != was_enabled || input.with(|typed| *typed != initial));
    guard.hold(move || dirty.get(), || false);
    let dismiss = move || guard.leave(dirty.get_untracked(), close);
    let saved = stored(before);
    let save = move || {
        let parsed = if enabled.get_untracked() {
            input.with_untracked(|typed| Domains::parse(typed))
        } else {
            Ok(Domains::default())
        };
        let result = parsed.and_then(|domains| {
            saved.with(|policy| store.set_organization_domains(account, policy, domains))
        });
        match result {
            Ok(()) => close(),
            Err(problem) => error.set(Some(problem)),
        }
    };
    let body = ui::dialog_body()
        .gap_4()
        .child(ui::note(address))
        .child(
            ui::form()
                .row(ui::switch_row(
                    "office.domains.enable",
                    Some("office.domains.help"),
                    move || enabled.get(),
                    move |next| {
                        error.set(None);
                        enabled.set(next);
                    },
                ))
                .row_when(
                    move || enabled.get(),
                    move || {
                        ui::text_field("office.domains.field", input)
                            .inline()
                            .code()
                            .auto_focus()
                            .placeholder("office.domains.placeholder")
                            .on_edit(move || error.set(None))
                            .on_submit(save)
                    },
                ),
        )
        .child(
            when(enabled, move || {
                view()
                    .gap_2()
                    .child(ui::note(tr("office.domains.hint")))
                    .child(dynamic(move || {
                        let normalized =
                            input.with(|s| Domains::parse(s).ok().map(|d| d.entered()))?;
                        if input.with(|s| s.trim() == normalized) {
                            return None;
                        }
                        Some(ui::note(move || {
                            nsh_core::t!("office.domains.preview", domains = normalized.clone())
                        }))
                    }))
            })
            .otherwise(move || {
                (saved.with(|p| p.domains.count()) > 0)
                    .then(|| ui::note(tr("office.domains.clear")))
            }),
        );
    let footer = ui::dialog_footer(
        view().flex_1().gap_2().child(error_line(error)).child(
            view()
                .flex_row()
                .justify_end()
                .gap_2()
                .child(ui::button(Variant::Outline, tr("common.cancel")).on_press(dismiss))
                .child(
                    ui::button(Variant::Primary, tr("office.domains.save"))
                        .disabled(move || !dirty.get())
                        .on_press(save),
                ),
        ),
    );
    tool_dialog(
        tr("office.domains.title"),
        ui::FORM_DIALOG_WIDTH,
        dismiss,
        body,
        footer,
    )
}
