//! The FluxMail account, the settings it carries between devices, and the
//! anonymous usage report.

use fluxmail_proto::EmailAddress;
use nsh_core::prelude::*;

use crate::{
    extensions::{SurfaceId, ensure_extensions},
    i18n::tr,
    store::{Cloud, CloudAccount, CloudFailure, CloudStanding, Credentials, Entry, Store},
    ui::{self, Variant},
};

/// Standalone hot-swappable FluxMail account settings surface.
pub(crate) fn cloud_settings_surface() -> impl IntoElement {
    ensure_extensions().render_surface(SurfaceId::SETTINGS_CLOUD, cloud_settings_view)
}

fn cloud_settings_view() -> impl IntoElement {
    view().child(use_context::<Cloud>().map(|cloud| {
        cloud.look();
        view()
            .gap_6()
            .child(dynamic(move || {
                let standing = cloud.standing();
                untracked(|| match standing {
                    CloudStanding::Unknown => ui::note(tr("cloud.checking")).into_element(),
                    CloudStanding::SignedOut => signed_out(cloud).into_element(),
                    CloudStanding::SignedIn(account) => signed_in(cloud, account).into_element(),
                    CloudStanding::Failed(failure) => failed(cloud, failure).into_element(),
                })
            }))
            .child(ui::form_section(
                tr("cloud.usage.title"),
                ui::form().row(ui::switch_row(
                    "cloud.usage.switch",
                    Some("cloud.usage.about"),
                    move || cloud.reports_usage(),
                    move |on| cloud.set_reports_usage(on),
                )),
            ))
    }))
}

fn failed(cloud: Cloud, failure: CloudFailure) -> impl IntoElement {
    view()
        .gap_3()
        .items_start()
        .child(ui::inline_error(tr(failure.label())))
        .child(
            ui::button(Variant::Outline, tr("cloud.retry"))
                .busy(move || cloud.busy())
                .on_press(move || cloud.look()),
        )
}

/// Why the last request was refused, under what it was made with.
fn refusal(failure: impl Fn() -> Option<CloudFailure> + 'static) -> impl IntoElement {
    dynamic(move || failure().map(|failure| ui::inline_error(tr(failure.label()))))
}

fn signed_out(cloud: Cloud) -> impl IntoElement {
    let email = signal(String::new());
    let password = signal(String::new());
    let failure = signal(None::<CloudFailure>);
    let enter = move |entry| {
        failure.set(None);
        let credentials = Credentials {
            email: email.with_untracked(|email| email.trim().to_owned()),
            password: password.get_untracked(),
        };
        cloud.enter(entry, credentials, move |result| {
            // Signed in, this form is gone.
            failure.try_set(result.err());
        });
    };
    view()
        .gap_3()
        .child(ui::form_section(
            tr("cloud.account.title"),
            ui::form()
                .row(
                    ui::text_field("cloud.email", email)
                        .email()
                        .inline()
                        .disabled(move || cloud.busy()),
                )
                .row(
                    ui::text_field("cloud.password", password)
                        .masked()
                        .inline()
                        .disabled(move || cloud.busy())
                        .on_submit(move || enter(Entry::SignIn)),
                )
                .footer(tr("cloud.account.about")),
        ))
        .child(refusal(move || failure.get()))
        .child(
            view()
                .flex_row()
                .gap_2()
                .child(
                    ui::button(Variant::Primary, tr("cloud.sign_in"))
                        .busy(move || cloud.busy())
                        .on_press(move || enter(Entry::SignIn)),
                )
                .child(
                    ui::button(Variant::Outline, tr("cloud.register"))
                        .busy(move || cloud.busy())
                        .on_press(move || enter(Entry::Register)),
                ),
        )
}

fn signed_in(cloud: Cloud, account: CloudAccount) -> impl IntoElement {
    let email = account.email;
    let leaving = signal(None::<CloudFailure>);
    view()
        .gap_6()
        .child(
            view()
                .gap_3()
                .child(ui::form_section(
                    tr("cloud.account.title"),
                    ui::form().row(
                        ui::setting(move || email.clone()).control(
                            ui::button(Variant::Outline, tr("cloud.sign_out"))
                                .busy(move || cloud.busy())
                                .on_press(move || {
                                    cloud.sign_out(move |result| {
                                        leaving.try_set(result.err());
                                    });
                                }),
                        ),
                    ),
                ))
                .child(refusal(move || leaving.get())),
        )
        .child(
            use_context::<Store>()
                .filter(|_| cloud.can_share())
                .map(|store| sharing(cloud, store)),
        )
        .child(change_email(cloud))
        .child(change_password(cloud))
}

/// Sharing the settings between devices, and which accounts take part.
fn sharing(cloud: Cloud, store: Store) -> impl IntoElement {
    let accounts = computed(move || {
        cloud.shares().then(|| {
            let here: Vec<EmailAddress> = store
                .accounts()
                .into_iter()
                .map(|account| account.address)
                .collect();
            (here, cloud.offered())
        })
    });
    let status = move || match cloud.synced() {
        _ if cloud.syncing() => nsh_core::t!("cloud.sync.running"),
        Some(at) => nsh_core::t!("cloud.sync.at", time = ui::list_date(at)),
        None => nsh_core::t!("cloud.sync.never"),
    };
    let delete = move || {
        store.run_operation(async move {
            let agreed = ui::confirm_destructive(
                nsh_core::t!("cloud.sync.delete_title"),
                "cloud.sync.delete_consequence",
                "cloud.sync.delete",
            )
            .await;
            match agreed {
                Ok(true) => cloud.delete_copy(),
                Ok(false) => {}
                Err(message) => store.report("cloud.sync.delete_title", message),
            }
        });
    };
    view()
        .gap_3()
        .child(ui::form_section(
            tr("cloud.sync.title"),
            ui::form()
                .row(ui::switch_row(
                    "cloud.sync.switch",
                    Some("cloud.sync.about"),
                    move || cloud.shares(),
                    move |on| cloud.set_shares(on),
                ))
                .row_when(
                    move || cloud.shares(),
                    move || {
                        ui::setting(status).control(
                            view()
                                .flex_row()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    ui::button(Variant::Outline, tr("cloud.sync.now"))
                                        .busy(move || cloud.syncing())
                                        .on_press(move || cloud.sync_now()),
                                )
                                .child(
                                    ui::button(Variant::Outline, tr("cloud.sync.delete"))
                                        .disabled(move || cloud.syncing())
                                        .on_press(delete),
                                ),
                        )
                    },
                ),
        ))
        .child(refusal(move || cloud.sharing_failure()))
        .child(dynamic(move || {
            accounts
                .get()
                .filter(|(here, offered)| !here.is_empty() || !offered.is_empty())
                .map(|(here, offered)| untracked(|| shared_accounts(cloud, here, offered)))
        }))
}

fn shared_accounts(
    cloud: Cloud,
    here: Vec<EmailAddress>,
    offered: Vec<EmailAddress>,
) -> impl IntoElement {
    let mut form = ui::form();
    for address in here {
        let address = stored(address);
        form = form.row(ui::named_switch_row(
            move || address.with(|address| address.to_string()),
            String::new,
            move || address.with(|address| cloud.shares_account(address)),
            move |on| address.with(|address| cloud.set_shares_account(address, on)),
        ));
    }
    for address in offered {
        let address = stored(address);
        let name = move || address.with(|address| address.to_string());
        form = form.row(
            ui::setting(name).hint(tr("cloud.sync.elsewhere")).control(
                view()
                    .flex_row()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        ui::button(Variant::Outline, tr("cloud.sync.add"))
                            .accessibility_label(move || {
                                Some(nsh_core::t!("cloud.sync.add_named", address = name()).into())
                            })
                            .disabled(move || cloud.syncing())
                            .on_press(move || address.with(|address| cloud.take_offered(address))),
                    )
                    .child(
                        ui::button(Variant::Outline, tr("cloud.sync.remove"))
                            .accessibility_label(move || {
                                Some(
                                    nsh_core::t!("cloud.sync.remove_named", address = name())
                                        .into(),
                                )
                            })
                            .disabled(move || cloud.syncing())
                            .on_press(move || address.with(|address| cloud.drop_offered(address))),
                    ),
            ),
        );
    }
    ui::form_section(tr("cloud.sync.accounts"), form)
}

fn change_email(cloud: Cloud) -> impl IntoElement {
    let email = signal(String::new());
    let password = signal(String::new());
    let failure = signal(None::<CloudFailure>);
    let change = move || {
        failure.set(None);
        cloud.change_email(
            password.get_untracked(),
            email.with_untracked(|email| email.trim().to_owned()),
            move |result| {
                // Changed, the account's row shows the new address and this
                // form is a fresh one.
                failure.try_set(result.err());
            },
        );
    };
    view()
        .gap_3()
        .child(ui::form_section(
            tr("cloud.email.title"),
            ui::form()
                .row(
                    ui::text_field("cloud.email.next", email)
                        .email()
                        .inline()
                        .disabled(move || cloud.busy()),
                )
                .row(
                    ui::text_field("cloud.email.password", password)
                        .masked()
                        .inline()
                        .disabled(move || cloud.busy())
                        .on_submit(change),
                ),
        ))
        .child(refusal(move || failure.get()))
        .child(
            view().flex_row().child(
                ui::button(Variant::Outline, tr("cloud.email.change"))
                    .busy(move || cloud.busy())
                    .on_press(change),
            ),
        )
}

fn change_password(cloud: Cloud) -> impl IntoElement {
    let current = signal(String::new());
    let next = signal(String::new());
    let failure = signal(None::<CloudFailure>);
    let changed = signal(false);
    let change = move || {
        batch(|| {
            failure.set(None);
            changed.set(false);
        });
        cloud.change_password(
            current.get_untracked(),
            next.get_untracked(),
            move |result| {
                if result.is_ok() {
                    current.try_set(String::new());
                    next.try_set(String::new());
                    changed.try_set(true);
                }
                failure.try_set(result.err());
            },
        );
    };
    view()
        .gap_3()
        .child(ui::form_section(
            tr("cloud.password.title"),
            ui::form()
                .row(
                    ui::text_field("cloud.password.current", current)
                        .masked()
                        .inline()
                        .disabled(move || cloud.busy()),
                )
                .row(
                    ui::text_field("cloud.password.next", next)
                        .masked()
                        .inline()
                        .disabled(move || cloud.busy())
                        .on_submit(change),
                ),
        ))
        .child(refusal(move || failure.get()))
        .child(when(
            move || changed.get(),
            || ui::note(tr("cloud.password.changed")),
        ))
        .child(
            view().flex_row().child(
                ui::button(Variant::Outline, tr("cloud.password.change"))
                    .busy(move || cloud.busy())
                    .on_press(change),
            ),
        )
}
