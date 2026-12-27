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
    store::{Message, ServerData, Store},
    ui::{self, UiLabel, Variant},
};

fn label(mailbox: &JmapAccount) -> String {
    match (mailbox.is_personal, mailbox.is_read_only) {
        (true, false) => mailbox.name.clone(),
        (true, true) => nsh_core::t!("accounts.mailboxes.read_only", name = &mailbox.name),
        (false, false) => nsh_core::t!("accounts.mailboxes.shared", name = &mailbox.name),
        (false, true) => {
            nsh_core::t!("accounts.mailboxes.shared_read_only", name = &mailbox.name)
        }
    }
}

/// What switching does, naming the messages of `stranded` it loses sight of.
fn consequence(stranded: &[OutboxItem]) -> String {
    let mut text = nsh_core::t!("accounts.mailboxes.confirm_hint");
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
    let known = signal(ServerData::<Vec<JmapAccount>>::Loading);
    // The server's id of the mailbox; `None` opens the one it prefers.
    let original = settings.account_id.clone();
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
            let answer = store.jmap_accounts(id).await;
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
            if saving.get_untracked() || !untracked(&changed) {
                return;
            }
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
                account_id: picked.get_untracked(),
                ..settings.clone()
            });
            let auth = settings.auth();
            let secret = takes_secret.then_some(secret);
            store.run_operation(async move {
                let result = async {
                    let stranded = store.stranded_outgoing(id).await?;
                    let agreed = ui::confirm_destructive_text(
                        nsh_core::t!("accounts.mailboxes.confirm_title"),
                        consequence(&stranded),
                        "accounts.mailboxes.confirm",
                    )
                    .await?;
                    if agreed {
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
        move || takes_secret && changed()
    };
    let body = ui::dialog_body()
        .gap_4()
        .child(ui::note(tr("accounts.mailboxes.hint")))
        .child(server_view(
            move || known.get(),
            "accounts.mailboxes.loading",
            "accounts.mailboxes.failed",
            load,
            move |mailboxes| {
                let gone = original
                    .as_ref()
                    .is_some_and(|open| mailboxes.iter().all(|mailbox| mailbox.id != *open));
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
                        batch(|| {
                            error.set(None);
                            picked.set(ids.get(at).cloned().flatten());
                        });
                    },
                )
                .stacked()
                .disabled(move || saving.get());
                view()
                    .gap_3()
                    .child(gone.then(|| ui::inline_error(tr("accounts.mailboxes.gone"))))
                    .child(choice)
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
                    ui::button(Variant::Outline, tr("common.cancel"))
                        .disabled(move || saving.get())
                        .on_press(dismiss.clone()),
                )
                .child(
                    ui::button(Variant::Primary, tr("accounts.mailboxes.save"))
                        .busy(move || saving.get())
                        .disabled(move || saving.get() || !changed())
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
