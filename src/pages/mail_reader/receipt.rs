//! The bar that answers a sender's request for a read receipt.

use std::rc::Rc;

use fluxmail_proto::{KEYWORD_MDN_SENT, MailboxRole, MessageId, MessageSummary, ReceiptPolicy};
use nsh_core::prelude::*;

use super::{
    BodyHandle,
    stack::{Focus, Kind, Notice, Weight},
};
use crate::{
    i18n::tr,
    store::{Message, Store},
    ui::{
        self, ButtonSize, Icon, Variant,
        reader::security::{Tone, fine_print, notice, notice_actions},
    },
};

/// What the person decides about a receipt request.
#[derive(Clone, Copy, PartialEq)]
enum Answer {
    Send,
    /// Tells the sender that no confirmation will come.
    Decline,
    /// Tells nobody anything, and does not ask again.
    Ignore,
}

/// Asks once, above the message, and never takes the focus. It stays away
/// where the account never sends receipts, and where the engine has answered
/// by itself: `opened` holds once marking the message read, which is what
/// makes the engine answer, is done.
pub(super) fn receipt_bar(
    store: Store,
    id: MessageId,
    body: BodyHandle,
    selected: Memo<Option<Rc<MessageSummary>>>,
    role: impl Fn() -> Option<MailboxRole> + Copy + 'static,
    opened: Signal<bool>,
    focus: Focus,
) -> Notice {
    let working = signal(None::<Answer>);
    let settled = signal(false);
    let failure = signal(None::<Message>);
    let asked_by = computed(move || {
        body.with(|body| {
            body.filter(|body| body.id == id)
                .and_then(|body| body.receipt_to.as_ref())
                .map(|person| person.address.clone())
        })
    });
    let account = computed(move || {
        let answered = selected.with(|message| {
            message.as_ref().is_none_or(|message| {
                message
                    .keywords
                    .iter()
                    .any(|keyword| keyword.eq_ignore_ascii_case(KEYWORD_MDN_SENT))
            })
        });
        // An answer to spam only confirms the address, and one's own mail
        // asks others, not oneself.
        let received = !matches!(
            role(),
            Some(MailboxRole::Sent | MailboxRole::Drafts | MailboxRole::Junk)
        );
        (!answered && received && asked_by.with(Option::is_some))
            .then(|| selected.with(|message| message.as_ref().map(|message| message.account)))
            .flatten()
    });
    let open = resource(
        move || account.get().map(|account| (account, opened.get())),
        move |(account, opened), _| async move {
            let wanted = async {
                match store.message_receipt_policy(account).await? {
                    ReceiptPolicy::Never => Ok(false),
                    ReceiptPolicy::Always if !opened => Ok(false),
                    ReceiptPolicy::Ask | ReceiptPolicy::Always => store.receipt_wanted(id).await,
                }
            }
            .await;
            if let Err(error) = &wanted {
                store.report("mail.reader.receipt.failed", Message::clone(error));
            }
            wanted
        },
    );
    let answer = move |choice: Answer| {
        if working.with_untracked(Option::is_some) {
            return;
        }
        batch(|| {
            working.set(Some(choice));
            failure.set(None);
        });
        store.run_operation(async move {
            let outcome = match choice {
                Answer::Send => store.send_read_receipt(id).await,
                Answer::Decline => store.decline_read_receipt(id).await,
                Answer::Ignore => store.ignore_read_receipt(id).await,
            };
            match outcome {
                Ok(()) => {
                    // The cached body still carries the request.
                    store.invalidate_body(id);
                    batch(|| {
                        settled.try_set(true);
                        focus.settled(Kind::Receipt, Weight::Request);
                    });
                    match choice {
                        Answer::Send => store
                            .notifications()
                            .done(nsh_core::t!("mail.reader.receipt.sent")),
                        Answer::Decline => store
                            .notifications()
                            .done(nsh_core::t!("mail.reader.receipt.declined")),
                        Answer::Ignore => {}
                    }
                }
                Err(error) => {
                    failure.try_set(Some(error));
                }
            }
            working.try_set(None);
        });
    };
    let shown = move || {
        !settled.get()
            && account.with(Option::is_some)
            && open.with(|wanted| wanted.copied().unwrap_or(false))
    };
    Notice::new(
        Kind::Receipt,
        move || shown().then_some(Weight::Request),
        move || {
            let busy = move || working.with(Option::is_some);
            let action = move |variant, key: &'static str, choice| {
                ui::sized_button(variant, ButtonSize::Sm, tr(key))
                    .disabled(busy)
                    .on_press(move || answer(choice))
            };
            notice(
                Tone::Quiet,
                Icon::MailCheck,
                tr("mail.reader.receipt.title"),
                view()
                    .gap_1()
                    .child(fine_print(move || {
                        nsh_core::t!(
                            "mail.reader.receipt.hint",
                            address = asked_by.get().unwrap_or_default()
                        )
                    }))
                    .child(fine_print(tr("mail.reader.receipt.effect")))
                    .child(dynamic(move || {
                        failure
                            .get()
                            .map(|error| ui::inline_error(move || error.text()))
                    })),
                notice_actions()
                    .child(action(
                        Variant::Outline,
                        "mail.reader.receipt.send",
                        Answer::Send,
                    ))
                    .child(action(
                        Variant::Ghost,
                        "mail.reader.receipt.decline",
                        Answer::Decline,
                    ))
                    .child(action(
                        Variant::Ghost,
                        "mail.reader.receipt.ignore",
                        Answer::Ignore,
                    )),
            )
            .test_id("reader-receipt")
        },
    )
}
