//! Reports a message to whoever can act on it.

use fluxmail_proto::{AbuseKind, EmailAddress, MessageId};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    store::{Message, Store},
    ui::{self, Variant},
};

/// The report's form. It stays open until the report is queued, so a refusal
/// can be answered here, and asks before it drops something typed. `close`
/// may run once the message is left: the report is sent all the same.
pub(super) fn abuse_dialog(
    store: Store,
    id: MessageId,
    initial: AbuseKind,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let kind = signal(initial);
    let address = signal(String::new());
    let comment = signal(String::new());
    let sending = signal(false);
    let failure = signal(None::<Message>);
    let busy = move || sending.get();
    let owner = Owner::current();
    let asking = stored(false);
    let dismiss = move || {
        if sending.get_untracked() {
            return;
        }
        let typed = |field: Signal<String>| field.with_untracked(|text| !text.trim().is_empty());
        if !typed(address) && !typed(comment) {
            close();
            return;
        }
        if asking.replace(true) {
            return;
        }
        owner.run(|| {
            spawn(async move {
                let answer = ui::confirm_destructive(
                    nsh_core::t!("mail.reader.abuse.discard_title"),
                    "mail.reader.abuse.discard_hint",
                    "mail.reader.abuse.discard",
                )
                .await;
                asking.replace(false);
                match answer {
                    Ok(true) => close(),
                    Ok(false) => {}
                    Err(error) => failure.set(Some(error)),
                }
            });
        });
    };
    let submit = move || {
        if sending.get_untracked() {
            return;
        }
        let typed = address.with_untracked(|address| address.trim().to_owned());
        let to = match (!typed.is_empty()).then(|| EmailAddress::parse(&typed)) {
            Some(Err(error)) => {
                failure.set(Some(Message::Address(error)));
                return;
            }
            Some(Ok(address)) => Some(address),
            None => None,
        };
        let note = comment.with_untracked(|comment| comment.trim().to_owned());
        let named = to.is_some();
        batch(|| {
            sending.set(true);
            failure.set(None);
        });
        store.run_operation(async move {
            let outcome = store
                .report_abuse(
                    id,
                    kind.get_untracked(),
                    to,
                    (!note.is_empty()).then_some(note),
                )
                .await;
            sending.try_set(false);
            match outcome {
                Ok(()) => {
                    store
                        .notifications()
                        .done(nsh_core::t!("mail.reader.abuse.sent"));
                    close();
                }
                // Without an address, the message had to name one.
                Err(Message::Invalid(_)) if !named => {
                    failure.try_set(Some(Message::Label("mail.reader.abuse.no_address")));
                }
                Err(error) => {
                    failure.try_set(Some(error));
                }
            }
        });
    };
    ui::modal(
        tr("mail.reader.abuse.title"),
        ui::DIALOG_WIDTH,
        ui::ModalPlacement::Adaptive,
        dismiss,
        view()
            .style_when(ui::is_compact, |s| s.flex_1().min_h(px(0.0)))
            .child(ui::dialog_header_with_disabled_close(
                tr("mail.reader.abuse.title"),
                busy,
                dismiss,
            ))
            .child(
                scroll()
                    .style_when(ui::is_compact, |s| s.flex_1())
                    .style_when(|| !ui::is_compact(), |s| s.max_h(px(440.0)))
                    .child(
                        ui::dialog_body()
                            .gap_4()
                            .child(ui::note(tr("mail.reader.abuse.hint")))
                            .child(
                                view()
                                    .gap_1()
                                    .child(ui::caption(tr("mail.reader.abuse.kind")))
                                    .child(
                                        ui::choice(
                                            "mail.reader.abuse.kind",
                                            vec![
                                                ui::option(
                                                    AbuseKind::Abuse,
                                                    "mail.reader.abuse.spam",
                                                ),
                                                ui::option(
                                                    AbuseKind::Fraud,
                                                    "mail.reader.abuse.fraud",
                                                ),
                                                ui::option(
                                                    AbuseKind::Virus,
                                                    "mail.reader.abuse.virus",
                                                ),
                                                ui::option(
                                                    AbuseKind::NotSpam,
                                                    "mail.reader.abuse.not_spam",
                                                ),
                                                ui::option(
                                                    AbuseKind::Other,
                                                    "mail.reader.abuse.other",
                                                ),
                                            ],
                                            move || kind.get(),
                                            move |next| kind.set(next),
                                        )
                                        .auto_focus()
                                        .stacked()
                                        .disabled(busy),
                                    ),
                            )
                            .child(
                                view()
                                    .gap_1()
                                    .child(
                                        ui::text_field("mail.reader.abuse.to", address)
                                            .email()
                                            .optional()
                                            .placeholder("mail.reader.abuse.to_example")
                                            .disabled(busy)
                                            .on_edit(move || failure.set(None))
                                            .on_submit(submit),
                                    )
                                    .child(ui::note(tr("mail.reader.abuse.to_hint"))),
                            )
                            .child(
                                ui::text_field("mail.reader.abuse.comment", comment)
                                    .multiline()
                                    .optional()
                                    .disabled(busy),
                            )
                            .child(dynamic(move || {
                                failure
                                    .get()
                                    .map(|error| ui::inline_error(move || error.text()))
                            })),
                    ),
            )
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::button(Variant::Outline, tr("common.cancel"))
                            .disabled(busy)
                            .on_press(dismiss),
                    )
                    .child(
                        ui::button(Variant::Primary, tr("mail.reader.abuse.send"))
                            .disabled(busy)
                            .on_press(submit),
                    ),
            )),
    )
}
