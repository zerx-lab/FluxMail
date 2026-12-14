use fluxmail_proto::{
    MessageId, UnsubscribeMethod,
};
use nsh_core::{element::open_url, prelude::*};

use super::BodyHandle;
use crate::{
    i18n::tr,
    mail_security::{LinkDecision, LinkWarning, clean_invisible_text, inspect_link},
    store::{Message, Store},
    ui::{self, ButtonSize, Variant},
};

pub(super) fn notices(store: Store, id: MessageId, body: BodyHandle) -> impl IntoElement {
    view()
        .gap_2()
        .child(unsubscribe_notice(store, id, body))
}

#[derive(Clone, PartialEq)]
enum UnsubscribeStatus {
    Idle,
    Checking,
    Submitting,
    Done(&'static str),
    Failed(Message),
}

#[derive(Clone, PartialEq)]
struct UnsubscribeChoice {
    method: UnsubscribeMethod,
    warnings: Vec<LinkWarning>,
}

fn unsubscribe_notice(store: Store, id: MessageId, body: BodyHandle) -> impl IntoElement {
    let owner = Owner::current();
    let status = signal(UnsubscribeStatus::Idle);
    let pending = signal(None::<UnsubscribeChoice>);
    let check = move || {
        status.set(UnsubscribeStatus::Checking);
        owner.run(|| {
            spawn(async move {
                match unsubscribe_choice(store, id).await {
                    Ok(choice) => batch(|| {
                        pending.set(Some(choice));
                        status.set(UnsubscribeStatus::Idle);
                    }),
                    Err(error) => status.set(UnsubscribeStatus::Failed(error)),
                }
            });
        });
    };
    let confirm = move || {
        let Some(choice) = pending.get_untracked() else {
            return;
        };
        batch(|| {
            status.set(UnsubscribeStatus::Submitting);
            pending.set(None);
        });
        store.run_operation(async move {
            let outcome = match choice.method {
                UnsubscribeMethod::Web { url } => open_url(url)
                    .await
                    .then_some("mail.reader.unsubscribe.page_opened")
                    .ok_or(Message::Label("mail.reader.unsubscribe.page_failed")),
                method => {
                    let success = match method {
                        UnsubscribeMethod::OneClick => "mail.reader.unsubscribe.request_sent",
                        _ => "mail.reader.unsubscribe.mail_queued",
                    };
                    store
                        .confirm_unsubscribe(id, method)
                        .await
                        .map(|()| success)
                }
            };
            status.try_set(match outcome {
                Ok(key) => UnsubscribeStatus::Done(key),
                Err(error) => UnsubscribeStatus::Failed(error),
            });
        });
    };
    let busy = move || {
        status.with(|status| {
            matches!(
                status,
                UnsubscribeStatus::Checking | UnsubscribeStatus::Submitting
            )
        })
    };

    when(
        move || body.with(|body| body.is_some_and(|b| b.unsubscribe.is_some())),
        move || {
            view()
                .gap_1()
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(ui::note(tr("mail.reader.unsubscribe.list")))
                        .child(when(
                            move || !status.with(|s| matches!(s, UnsubscribeStatus::Done(_))),
                            move || {
                                ui::sized_button(Variant::Outline, ButtonSize::Sm, move || {
                                    let key = status.with(|s| match s {
                                        UnsubscribeStatus::Checking => {
                                            "mail.reader.unsubscribe.checking"
                                        }
                                        UnsubscribeStatus::Submitting => {
                                            "mail.reader.unsubscribe.submitting"
                                        }
                                        _ => "mail.reader.unsubscribe.open",
                                    });
                                    nsh_core::t!(key)
                                })
                                .busy(busy)
                                .disabled(move || busy() || pending.with(Option::is_some))
                                .on_press(check)
                            },
                        )),
                )
                .child(dynamic(move || {
                    status.with(|s| match s {
                        UnsubscribeStatus::Done(key) => Some(ui::note(tr(key)).into_element()),
                        UnsubscribeStatus::Failed(error) => {
                            let error = error.clone();
                            Some(ui::inline_error(move || error.text()).into_element())
                        }
                        _ => None,
                    })
                }))
                .child(dynamic(move || {
                    pending.with(|choice| {
                        choice.as_ref().map(|choice| {
                            untracked(|| {
                                unsubscribe_dialog(choice, move || pending.set(None), confirm)
                            })
                        })
                    })
                }))
        },
    )
}

async fn unsubscribe_choice(store: Store, id: MessageId) -> Result<UnsubscribeChoice, Message> {
    let method = store.unsubscribe_method(id).await?;
    let (method, warnings) = match method {
        UnsubscribeMethod::Web { url } => match inspect_link(&url, "", false) {
            LinkDecision::Open(url) => (UnsubscribeMethod::Web { url }, Vec::new()),
            LinkDecision::Confirm { url, warnings } => (UnsubscribeMethod::Web { url }, warnings),
            _ => return Err(Message::Label("mail.reader.link_blocked")),
        },
        UnsubscribeMethod::None => {
            return Err(Message::Label("mail.reader.unsubscribe.unavailable"));
        }
        method => (method, Vec::new()),
    };
    Ok(UnsubscribeChoice { method, warnings })
}

fn unsubscribe_dialog(
    choice: &UnsubscribeChoice,
    close: impl Fn() + Copy + 'static,
    confirm: impl Fn() + 'static,
) -> AnyElement {
    let (title, description, action) = match &choice.method {
        UnsubscribeMethod::OneClick => (
            "mail.reader.unsubscribe.one_click_title",
            "mail.reader.unsubscribe.one_click_hint",
            "mail.reader.unsubscribe.confirm",
        ),
        UnsubscribeMethod::Mailto { .. } => (
            "mail.reader.unsubscribe.mail_title",
            "mail.reader.unsubscribe.mail_hint",
            "mail.reader.unsubscribe.send_mail",
        ),
        _ => (
            "mail.reader.unsubscribe.web_title",
            "mail.reader.unsubscribe.web_hint",
            "mail.reader.unsubscribe.open_page",
        ),
    };
    let details = match &choice.method {
        UnsubscribeMethod::Mailto {
            address,
            subject,
            body,
            cc,
        } => Some(
            view()
                .gap_1()
                .child(detail("mail.reader.unsubscribe.to", address))
                .child(
                    (!cc.is_empty()).then(|| detail("mail.reader.unsubscribe.cc", &cc.join(", "))),
                )
                .child(
                    subject
                        .as_deref()
                        .map(|value| detail("mail.reader.unsubscribe.subject", value)),
                )
                .child(
                    body.as_deref()
                        .map(|value| detail("mail.reader.unsubscribe.body", value)),
                )
                .into_element(),
        ),
        UnsubscribeMethod::Web { url } => {
            Some(detail("mail.reader.link_destination", url).into_element())
        }
        _ => None,
    };
    ui::modal(
        tr(title),
        ui::DIALOG_WIDTH,
        ui::ModalPlacement::Center,
        close,
        view()
            .child(ui::dialog_header(tr(title), close))
            .child(
                scroll().max_h(px(288.0)).child(
                    ui::dialog_body()
                        .gap_3()
                        .child(ui::note(tr(description)))
                        .children(
                            choice
                                .warnings
                                .iter()
                                .map(|warning| ui::note(tr(warning.key()))),
                        )
                        .child(details),
                ),
            )
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(ui::button(Variant::Outline, tr("common.cancel")).on_press(close))
                    .child(ui::button(Variant::Primary, tr(action)).on_press(confirm)),
            )),
    )
    .into_element()
}

fn detail(label: &'static str, value: &str) -> View {
    view()
        .gap_0p5()
        .child(ui::note(tr(label)))
        .child(text(clean_invisible_text(value)).selectable(true))
}
