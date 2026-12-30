//! Which mailbox a JMAP sign-in opens: the person's own, or one somebody
//! shares with them.

use fluxmail_proto::{Account, Auth, JmapAccount, JmapSettings, OutboxItem, ServerSettings};
use nsh_core::prelude::*;

use super::{
    guard::{Guard, error_line},
    shell::{server_view, tool_dialog},
};
use crate::{
    i18n::tr,
    mail_security::clean_invisible_text,
    store::{Message, ServerData, Store},
    ui::{self, UiLabel, Variant},
};

fn label(mailbox: &JmapAccount) -> String {
    let name = clean_invisible_text(&mailbox.name).replace(char::is_control, " ");
    let name = name.trim();
    let name = if name.is_empty() || name == mailbox.id || name.contains("://") {
        nsh_core::t!("accounts.mailboxes.unnamed")
    } else {
        name.to_owned()
    };
    match (mailbox.is_personal, mailbox.is_read_only) {
        (true, false) => name,
        (true, true) => nsh_core::t!("accounts.mailboxes.read_only", name = name),
        (false, false) => nsh_core::t!("accounts.mailboxes.shared", name = name),
        (false, true) => {
            nsh_core::t!("accounts.mailboxes.shared_read_only", name = name)
        }
    }
}

/// A display name must come from this server's list. Never fall back to an
/// opaque ID, the login address or the session URL.
fn listed(mailboxes: &[JmapAccount], id: &str) -> Option<String> {
    let mut matching = mailboxes.iter().filter(|mailbox| mailbox.id == id);
    let mailbox = matching.next()?;
    matching.next().is_none().then(|| label(mailbox))
}

/// What switching does, naming the messages of `stranded` it loses sight of.
fn consequence(destination: &str, stranded: &[OutboxItem]) -> String {
    let mut text = nsh_core::t!("accounts.mailboxes.destination", name = destination);
    text.push_str("\n\n");
    text.push_str(&nsh_core::t!("accounts.mailboxes.confirm_hint"));
    if stranded.is_empty() {
        return text;
    }
    text.push_str("\n\n");
    text.push_str(&nsh_core::t!("accounts.mailboxes.confirm_stranded"));
    for item in stranded {
        let subject = if item.subject.is_empty() {
            nsh_core::t!("mail.no_subject")
        } else {
            item.subject.clone()
        };
        let time = item
            .scheduled
            .and_then(|scheduled| ui::message_date(scheduled.at));
        text.push('\n');
        text.push_str(&match time {
            Some(time) => {
                nsh_core::t!(
                    "accounts.mailboxes.stranded_at",
                    subject = subject,
                    time = time
                )
            }
            None => nsh_core::t!("accounts.mailboxes.stranded", subject = subject),
        });
    }
    text
}

/// Chooses the mailbox of a JMAP account whose settings are `settings`.
pub(super) fn mailboxes_dialog(
    store: Store,
    account: ReadSignal<Account>,
    settings: JmapSettings,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let id = account.with_untracked(|account| account.id);
    let known = signal(ServerData::<(Vec<JmapAccount>, Option<String>)>::Loading);
    // Keep the configured mode distinct from the actual opened mailbox.
    let original = settings.account_id.clone();
    let default = original.is_none();
    let current = {
        let expected = settings.clone();
        let epoch = store.sender_epoch(id);
        computed(move || {
            store.sender_epoch(id) == epoch
                && account.with(|account| {
                    account.id == id && matches!(&account.settings, Some(ServerSettings::Jmap(actual)) if *actual == expected)
                })
        })
    };
    let picked = signal(original.clone());
    let takes_secret = settings.auth.takes_secret();
    let secret_label = if settings.auth == Auth::Token {
        "accounts.add.token"
    } else {
        "accounts.server.password"
    };
    let secret = signal(String::new());
    let saving = signal(false);
    let error = signal(None::<Message>);
    let guard = Guard::new(error);
    let load = move || {
        known.set(ServerData::Loading);
        store.run_operation(async move {
            let answer = store.jmap_accounts(id, default).await;
            known.try_set(answer);
        });
    };
    load();
    let changed = {
        let original = original.clone();
        move || picked.with(|picked| *picked != original)
    };
    guard.hold(changed.clone(), move || saving.get());
    let dismiss = {
        let changed = changed.clone();
        move || {
            if !saving.get_untracked() {
                guard.leave(untracked(&changed), close);
            }
        }
    };
    let save = {
        let changed = changed.clone();
        move || {
            if saving.get_untracked() || !untracked(&changed) || !untracked(|| current.get()) {
                return;
            }
            let target = picked.get_untracked();
            let Some((destination, opened)) = known.with_untracked(|known| {
                let ServerData::Ready((mailboxes, opened)) = known else {
                    return None;
                };
                let name = match target.as_deref() {
                    None => nsh_core::t!("accounts.mailboxes.default"),
                    Some(id) => listed(mailboxes, id)?,
                };
                Some((name, opened.clone()))
            }) else {
                error.set(Some(Message::Label("accounts.mailboxes.changed")));
                return;
            };
            let secret = secret.get_untracked();
            if takes_secret && secret.is_empty() {
                error.set(Some(Message::Label("accounts.mailboxes.secret_missing")));
                return;
            }
            batch(|| {
                error.set(None);
                saving.set(true);
            });
            let settings = ServerSettings::Jmap(JmapSettings {
                account_id: target,
                ..settings.clone()
            });
            let auth = settings.auth();
            let secret = takes_secret.then_some(secret);
            store.run_operation(async move {
                let result = async {
                    let stranded = store.stranded_outgoing(id).await?;
                    if saving.try_get() != Some(true) || !current.get() {
                        return Err(Message::Label("accounts.mailboxes.changed"));
                    }
                    let agreed = ui::confirm_destructive_text(
                        nsh_core::t!("accounts.mailboxes.confirm_title"),
                        consequence(&destination, &stranded),
                        "accounts.mailboxes.confirm",
                    )
                    .await?;
                    if agreed {
                        if (default && store.jmap_opened_account(id).await? != opened)
                            || saving.try_get() != Some(true)
                            || !current.get()
                        {
                            return Err(Message::Label("accounts.mailboxes.changed"));
                        }
                        let abandon = stranded.iter().map(|item| item.id).collect();
                        store.open_mailbox(id, settings, secret, abandon).await?;
                    }
                    Ok::<_, Message>(agreed)
                }
                .await;
                let open = saving.try_set(false);
                match result {
                    Ok(true) if open => close(),
                    Ok(_) => {}
                    Err(message) if open => error.set(Some(message.refused(&auth))),
                    Err(message) => store.report("notifications.mailbox_choice", message),
                }
            });
        }
    };
    let on_submit = save.clone();
    let needs_secret = {
        let changed = changed.clone();
        move || takes_secret && current.get() && changed()
    };
    let body = ui::dialog_body()
        .gap_4()
        .child(ui::note(tr("accounts.mailboxes.hint")))
        .child(server_view(
            move || known.get(),
            "accounts.mailboxes.loading",
            "accounts.mailboxes.failed",
            load,
            move |(mailboxes, opened)| {
                if !current.get() {
                    return ui::inline_error(tr("accounts.mailboxes.changed")).into_element();
                }
                let status = match (original.as_deref(), opened.as_deref()) {
                    (Some(id), _) if listed(&mailboxes, id).is_none() => {
                        Some(ui::inline_error(tr("accounts.mailboxes.gone")).into_element())
                    }
                    (Some(_), _) => None,
                    (None, Some(id)) => Some(match listed(&mailboxes, id) {
                        Some(name) => {
                            ui::note(nsh_core::t!("accounts.mailboxes.bound", name = name))
                                .into_element()
                        }
                        None => {
                            ui::inline_error(tr("accounts.mailboxes.bound_gone")).into_element()
                        }
                    }),
                    (None, None) => Some(ui::note(tr("accounts.mailboxes.first")).into_element()),
                };
                // Options are places in the list; the first is the default.
                let ids: Vec<Option<String>> = std::iter::once(None)
                    .chain(mailboxes.iter().map(|mailbox| Some(mailbox.id.clone())))
                    .collect();
                let options = std::iter::once(ui::option(0, "accounts.mailboxes.default"))
                    .chain(mailboxes.iter().enumerate().map(|(at, mailbox)| {
                        ui::option_label(at.saturating_add(1), UiLabel::from(label(mailbox)))
                    }))
                    .collect();
                let places = ids.clone();
                let choice = ui::choice(
                    "accounts.mailboxes.title",
                    options,
                    move || {
                        picked.with(|picked| {
                            places
                                .iter()
                                .position(|id| id == picked)
                                // One that is gone: no option is picked.
                                .unwrap_or(usize::MAX)
                        })
                    },
                    move |at: usize| {
                        let Some(target) = ids.get(at) else {
                            return;
                        };
                        batch(|| {
                            error.set(None);
                            picked.set(target.clone());
                        });
                    },
                )
                .stacked()
                .disabled(move || saving.get());
                view()
                    .gap_3()
                    .child(status)
                    .child(choice)
                    .child(when(
                        move || !default && picked.with(Option::is_none),
                        || ui::note(tr("accounts.mailboxes.first")),
                    ))
                    .into_element()
            },
        ))
        .child(when(needs_secret, move || {
            let on_submit = on_submit.clone();
            ui::cross_fade(
                view()
                    .gap_2()
                    .child(
                        ui::text_field(secret_label, secret)
                            .masked()
                            .disabled(move || saving.get())
                            .on_edit(move || error.set(None))
                            .on_submit(on_submit),
                    )
                    .child(ui::note(tr("accounts.mailboxes.secret_hint"))),
            )
        }));
    let footer = ui::dialog_footer(
        view().flex_1().gap_2().child(error_line(error)).child(
            view()
                .flex_row()
                .justify_end()
                .gap_2()
                .child(
                    ui::button(Variant::Ghost, tr("common.cancel"))
                        .disabled(move || saving.get())
                        .on_press(dismiss.clone()),
                )
                .child(
                    ui::button(Variant::Primary, tr("accounts.mailboxes.save"))
                        .busy(move || saving.get())
                        .disabled(move || saving.get() || !current.get() || !changed())
                        .on_press(save),
                ),
        ),
    );
    tool_dialog(
        tr("accounts.mailboxes.title"),
        ui::DIALOG_WIDTH,
        dismiss,
        body,
        footer,
    )
}
