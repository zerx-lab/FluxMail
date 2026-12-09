//! Window dialogs for writing mail and following its progress in the outbox.

use std::{rc::Rc, sync::Arc};

use fluxmail_proto::{
    AccountId, ComposeId, Correspondent, Draft, EmailAddress, MessageId, OutboxId, OutboxItem,
    OutboxKind, OutboxState, QuoteKind, QuoteLabels, QuoteRequest, QuoteStyle,
};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    store::{ComposeSender, Message, Store, next_compose_id},
    ui::{self, ButtonSize, Icon, ModalPlacement, Variant},
};

const DIALOG_WIDTH: Points = px(560.0);

/// The entry points for a new composition.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum ComposeRequest {
    New,
    Reply(MessageId, Option<SharedString>),
    Forward(MessageId),
}

impl ComposeRequest {
    fn title(&self) -> &'static str {
        match self {
            Self::New => "compose.new",
            Self::Reply(_, _) => "compose.reply",
            Self::Forward(_) => "compose.forward",
        }
    }

    fn initial_body(&self) -> Option<SharedString> {
        match self {
            Self::Reply(_, body) => body.clone(),
            Self::New | Self::Forward(_) => None,
        }
    }

    async fn prepare(self, store: Store, compose: ComposeId) -> Result<Prepared, Message> {
        let initial_body = self.initial_body();
        let (message, kind) = match self {
            Self::New => {
                return Ok(Prepared {
                    senders: store.compose_senders().await?,
                    quote: None,
                    initial_body: None,
                });
            }
            Self::Reply(message, _) => (message, QuoteKind::Reply),
            Self::Forward(message) => (message, QuoteKind::ForwardInline),
        };
        let (quote, sender) = store
            .prepare_quote(QuoteRequest {
                message,
                kind,
                compose,
                identity: None,
                style: QuoteStyle {
                    attribution: nsh_core::t!("compose.quote.attribution"),
                    forward_banner: nsh_core::t!("compose.quote.banner"),
                    labels: QuoteLabels {
                        from: nsh_core::t!("compose.from"),
                        date: nsh_core::t!("compose.quote.date"),
                        subject: nsh_core::t!("compose.subject"),
                        to: nsh_core::t!("compose.to"),
                        cc: nsh_core::t!("compose.cc"),
                    },
                    utc_offset_minutes: 0,
                },
            })
            .await?;
        Ok(Prepared {
            senders: vec![sender],
            quote: Some(Rc::new(quote)),
            initial_body,
        })
    }
}

#[derive(Clone, PartialEq)]
struct Prepared {
    senders: Vec<ComposeSender>,
    quote: Option<Rc<Draft>>,
    initial_body: Option<SharedString>,
}
/// Mounts a composer for the request until it is cleared.
pub(crate) fn compose_dialog(
    store: Store,
    request: Signal<Option<ComposeRequest>>,
) -> impl IntoElement {
    dynamic(move || {
        request
            .get()
            .map(|shown| untracked(|| composer(store, shown, move || request.set(None))))
    })
}

fn composer(
    store: Store,
    request: ComposeRequest,
    dismiss: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let compose = next_compose_id();
    let prepared = signal(None::<Result<Prepared, Message>>);
    let revision = signal(0_u32);
    let prepare_request = request.clone();
    effect(move || {
        revision.get();
        prepared.set(None);
        let prepare_request = prepare_request.clone();
        spawn(async move {
            let result = prepare_request.prepare(store, compose).await;
            if let Err(error) = &result {
                store.report("compose.load_failed", error.clone());
            }
            prepared.set(Some(result));
        });
    });
    let busy = signal(false);
    let dirty = signal(false);
    let confirming = stored(false);
    let queued = signal(None::<Action>);
    let close = move || {
        if busy.get_untracked() || confirming.get() {
            return;
        }
        if !dirty.get_untracked() || queued.get_untracked().is_some() {
            dismiss();
            return;
        }
        confirming.replace(true);
        spawn(async move {
            let discard = ui::confirm_destructive(
                nsh_core::t!("compose.discard_title"),
                "compose.discard_hint",
                "compose.discard",
            )
            .await;
            confirming.replace(false);
            match discard {
                Ok(true) => dismiss(),
                Ok(false) => {}
                Err(error) => store.report("notifications.discard_confirmation", error),
            }
        });
    };
    let title = tr(request.title());
    let body = dynamic(move || {
        if let Some(action) = queued.get() {
            return queued_state(action, dismiss).into_element();
        }
        match prepared.get() {
            None => ui::loading_state("compose.loading").into_element(),
            Some(Err(_)) => ui::retry_state("compose.load_failed", move || {
                revision.update(|revision| *revision = revision.wrapping_add(1));
            })
            .into_element(),
            Some(Ok(prepared)) => untracked(|| {
                draft_form(store, compose, prepared, busy, dirty, queued).into_element()
            }),
        }
    });
    ui::modal(
        title,
        DIALOG_WIDTH,
        ModalPlacement::Center,
        close,
        view()
            .child(ui::dialog_header(title, close))
            .child(view().px_6().pt_4().pb_6().child(body)),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Save,
    Send,
}

fn queued_state(action: Action, close: impl Fn() + 'static) -> impl IntoElement {
    let (title, hint) = match action {
        Action::Save => ("compose.draft_queued", "compose.draft_queued_hint"),
        Action::Send => ("compose.send_queued", "compose.send_queued_hint"),
    };
    view().gap_4().child(ui::empty_state(title, hint)).child(
        ui::button(Variant::Primary, tr("common.close"))
            .self_end()
            .on_press(close),
    )
}

#[derive(Clone, PartialEq)]
enum Issue {
    NoRecipient,
    InvalidAddress(&'static str),
}

impl Issue {
    fn text(&self) -> SharedString {
        match self {
            Self::NoRecipient => nsh_core::t!("compose.recipient_required"),
            Self::InvalidAddress(field) => {
                nsh_core::t!("compose.recipient_invalid", field = nsh_core::t!(*field))
            }
        }
        .into()
    }
}

#[derive(Clone, Copy)]
struct Fields {
    sender: Signal<ComposeSender>,
    to: Signal<String>,
    cc: Signal<String>,
    bcc: Signal<String>,
    subject: Signal<String>,
    body: Signal<String>,
}

impl Fields {
    fn new(
        sender: ComposeSender,
        quote: Option<&Draft>,
        initial_body: Option<&SharedString>,
    ) -> Self {
        Self {
            sender: signal(sender),
            to: signal(quote.map(|draft| addresses(&draft.to)).unwrap_or_default()),
            cc: signal(quote.map(|draft| addresses(&draft.cc)).unwrap_or_default()),
            bcc: signal(quote.map(|draft| addresses(&draft.bcc)).unwrap_or_default()),
            subject: signal(quote.map(|draft| draft.subject.clone()).unwrap_or_default()),
            body: signal(
                initial_body
                    .map(|body| body.to_string())
                    .unwrap_or_default(),
            ),
        }
    }
    fn prepare(
        self,
        compose: ComposeId,
        quote: Option<&Draft>,
        action: Action,
    ) -> Result<Draft, Issue> {
        let parse = |input: Signal<String>, original: &[Correspondent], field| {
            input.with_untracked(|input| recipients(input, original, field))
        };
        let to = parse(
            self.to,
            quote.map_or(&[], |draft| draft.to.as_slice()),
            "compose.to",
        )?;
        let cc = parse(
            self.cc,
            quote.map_or(&[], |draft| draft.cc.as_slice()),
            "compose.cc",
        )?;
        let bcc = parse(
            self.bcc,
            quote.map_or(&[], |draft| draft.bcc.as_slice()),
            "compose.bcc",
        )?;
        if action == Action::Send && to.is_empty() && cc.is_empty() && bcc.is_empty() {
            return Err(Issue::NoRecipient);
        }
        let mut draft = quote.cloned().unwrap_or_else(|| {
            self.sender.with_untracked(|sender| {
                let mut draft = new_draft(compose, sender.account);
                draft.identity = Some(sender.identity);
                draft
            })
        });
        draft.to = to;
        draft.cc = cc;
        draft.bcc = bcc;
        draft.subject = self.subject.get_untracked();
        self.body
            .with_untracked(|body| prepend_body(&mut draft, body));
        Ok(draft)
    }
}

fn draft_form(
    store: Store,
    compose: ComposeId,
    prepared: Prepared,
    busy: Signal<bool>,
    dirty: Signal<bool>,
    queued: Signal<Option<Action>>,
) -> impl IntoElement {
    let Some(default) = prepared.senders.first() else {
        return ui::empty_state("compose.no_sender", "compose.no_sender_hint").into_element();
    };
    let fields = Fields::new(
        default.clone(),
        prepared.quote.as_deref(),
        prepared.initial_body.as_ref(),
    );
    let issue = signal(None::<Issue>);
    let pending = signal(None::<Action>);
    let edit = move || {
        dirty.set(true);
        issue.set(None);
    };
    let sender = sender_field(fields.sender, prepared.senders, busy, edit);
    let quote = prepared.quote;
    let original = quote.as_ref().map(Rc::clone);
    let submit = move |action| {
        if busy.get_untracked() {
            return;
        }
        let draft = match fields.prepare(compose, quote.as_deref(), action) {
            Ok(draft) => draft,
            Err(error) => {
                issue.set(Some(error));
                return;
            }
        };
        batch(|| {
            issue.set(None);
            busy.set(true);
            pending.set(Some(action));
        });
        store.run_operation(async move {
            let result = store.queue_composition(draft, action == Action::Send).await;
            batch(|| {
                pending.try_set(None);
                busy.try_set(false);
                match result {
                    Ok(()) => {
                        queued.try_set(Some(action));
                    }
                    Err(error) => {
                        let title = match action {
                            Action::Save => "notifications.save_draft",
                            Action::Send => "notifications.send_message",
                        };
                        store.report(title, error);
                    }
                }
            });
        });
    };
    let save = submit.clone();
    view()
        .gap_3()
        .child(
            scroll()
                .max_h(move || px((window().height.0 - 180.0).clamp(96.0, 540.0)))
                .keyboard_taps(KeyboardTaps::Handled)
                .child(
                    view()
                        .gap_3()
                        .p_1()
                        .child(sender)
                        .child(
                            ui::text_field("compose.to", fields.to)
                                .email()
                                .disabled(move || busy.get())
                                .on_edit(edit),
                        )
                        .child(
                            view()
                                .flex_row()
                                .gap_3()
                                .child(
                                    view().flex_1().min_w(px(0.0)).child(
                                        ui::text_field("compose.cc", fields.cc)
                                            .optional()
                                            .email()
                                            .disabled(move || busy.get())
                                            .on_edit(edit),
                                    ),
                                )
                                .child(
                                    view().flex_1().min_w(px(0.0)).child(
                                        ui::text_field("compose.bcc", fields.bcc)
                                            .optional()
                                            .email()
                                            .disabled(move || busy.get())
                                            .on_edit(edit),
                                    ),
                                ),
                        )
                        .child(ui::note(tr("compose.recipient_hint")))
                        .child(
                            ui::text_field("compose.subject", fields.subject)
                                .disabled(move || busy.get())
                                .on_edit(edit),
                        )
                        .child(
                            ui::text_field("compose.body", fields.body)
                                .multiline()
                                .disabled(move || busy.get())
                                .on_edit(edit),
                        )
                        .child(original.map(quote_details)),
                ),
        )
        .child(when(
            move || issue.with(Option::is_some),
            move || {
                ui::inline_error(move || {
                    issue.with(|error| error.as_ref().map(Issue::text).unwrap_or_default())
                })
            },
        ))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .justify_end()
                .gap_2()
                .child(
                    ui::button(Variant::Outline, tr("compose.save"))
                        .busy(move || pending.get() == Some(Action::Save))
                        .disabled(busy)
                        .on_press(move || save(Action::Save)),
                )
                .child(
                    ui::icon_label_button(Variant::Primary, Icon::Send, tr("compose.send"))
                        .busy(move || pending.get() == Some(Action::Send))
                        .disabled(busy)
                        .on_press(move || submit(Action::Send)),
                ),
        )
        .into_element()
}

fn sender_field(
    selected: Signal<ComposeSender>,
    senders: Vec<ComposeSender>,
    busy: Signal<bool>,
    edit: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let address = move || selected.with(|sender| sender.address.clone());
    let picker = (senders.len() > 1).then(|| {
        when(
            move || !busy.get(),
            move || {
                ui::menu(
                    ui::menu_trigger(ButtonSize::Md, Icon::More, tr("compose.choose_sender")),
                    false,
                )
                .children(senders.iter().map(|sender| {
                    let sender = sender.clone();
                    let account = sender.account;
                    let address = sender.address.clone();
                    ui::check_menu_item(
                        move || address.to_string(),
                        move || selected.with(|sender| sender.account == account),
                        move || {
                            if !busy.get_untracked()
                                && selected.with_untracked(|current| current.account != account)
                            {
                                selected.set(sender.clone());
                                edit();
                            }
                        },
                    )
                }))
            },
        )
    });
    view().gap_1().child(ui::caption(tr("compose.from"))).child(
        view()
            .flex_row()
            .items_center()
            .gap_2()
            .child(text(address).selectable(true).min_w(px(0.0)))
            .child(picker),
    )
}

fn quote_details(quote: Rc<Draft>) -> impl IntoElement {
    let show = signal(false);
    let attachments = (!quote.attachments.is_empty()).then(|| {
        let names = quote
            .attachments
            .iter()
            .map(|file| file.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        ui::note(move || nsh_core::t!("compose.included_attachments", names = names))
    });
    view()
        .gap_2()
        .child(attachments)
        .child(
            ui::button(Variant::Ghost, move || {
                if show.get() {
                    nsh_core::t!("compose.hide_quote")
                } else {
                    nsh_core::t!("compose.show_quote")
                }
            })
            .self_start()
            .on_press(move || show.update(|open| *open = !*open)),
        )
        .child(when(show, move || {
            let preview = quote
                .text
                .as_deref()
                .unwrap_or_default()
                .trim_start_matches('\n');
            ui::note(SharedString::from(Arc::<str>::from(preview)))
        }))
}

fn new_draft(compose: ComposeId, account: AccountId) -> Draft {
    Draft {
        compose,
        account,
        identity: None,
        to: Vec::new(),
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: String::new(),
        text: None,
        html: None,
        attachments: Vec::new(),
        reply_of: None,
        forward_of: None,
        request_receipt: false,
        protection: None,
        dsn: None,
        require_tls: false,
        priority: None,
        sensitivity: None,
        reply_to: None,
        headers: Vec::new(),
        invitation: None,
        deliver_by: None,
    }
}

fn addresses(people: &[Correspondent]) -> String {
    people
        .iter()
        .map(|person| person.address.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn recipients(
    input: &str,
    original: &[Correspondent],
    field: &'static str,
) -> Result<Vec<Correspondent>, Issue> {
    input
        .split([',', ';', '，', '；', '\n', '\r'])
        .map(str::trim)
        .filter(|address| !address.is_empty())
        .map(|address| {
            let parsed = EmailAddress::parse(address).map_err(|_| Issue::InvalidAddress(field))?;
            // The protocol address parser also serves account setup; submission takes dot-atoms.
            let valid_local = address.split_once('@').is_some_and(|(local, _)| {
                local.split('.').all(|atom| {
                    !atom.is_empty()
                        && atom.chars().all(|ch| {
                            ch.is_alphanumeric()
                                || "!#$%&'*+-/=?^_`{|}~".contains(ch)
                                || (!ch.is_ascii() && !ch.is_whitespace() && !ch.is_control())
                        })
                })
            });
            if !valid_local {
                return Err(Issue::InvalidAddress(field));
            }
            let name = original
                .iter()
                .find(|person| person.address.trim().eq_ignore_ascii_case(address))
                .and_then(|person| person.name.clone());
            Ok(Correspondent {
                name,
                address: parsed.into(),
            })
        })
        .collect()
}

/// The editable field is the new text above an intact quote. Preserve the HTML rendition,
/// inline Content-IDs, signatures and attachment references supplied by the engine.
fn prepend_body(draft: &mut Draft, entered: &str) {
    if entered.is_empty() {
        return;
    }
    draft.text = Some(match draft.text.take() {
        Some(quote) if !quote.is_empty() => {
            let gap = if quote.starts_with("\n\n") {
                ""
            } else {
                "\n\n"
            };
            format!("{entered}{gap}{quote}")
        }
        _ => entered.to_owned(),
    });
    if let Some(quote) = draft.html.take() {
        let mut html = String::with_capacity(entered.len() + quote.len() + 56);
        html.push_str("<div style=\"white-space: pre-wrap\">");
        for ch in entered.chars() {
            match ch {
                '&' => html.push_str("&amp;"),
                '<' => html.push_str("&lt;"),
                '>' => html.push_str("&gt;"),
                '\n' => html.push_str("<br>"),
                '\r' => {}
                _ => html.push(ch),
            }
        }
        html.push_str("</div>");
        html.push_str(&quote);
        draft.html = Some(html);
    }
}

/// Mounts a window dialog for the engine's current outbox.
pub(crate) fn outbox_dialog(store: Store, open: Signal<bool>) -> impl IntoElement {
    when(open, move || {
        let title = tr("compose.outbox.title");
        let items = computed(move || store.outbox());
        let pending = signal(None::<OutboxRequest>);
        let close = move || {
            if pending.with_untracked(Option::is_none) {
                open.set(false);
            }
        };
        effect(move || {
            let Some(request) = pending.get() else { return };
            store.run_operation(async move {
                let subject = request.subject.clone();
                if let Err(error) = request.run(store).await {
                    store.report_for("notifications.outbox_action", subject, error);
                }
                pending.try_set(None);
            });
        });
        ui::modal(
            title,
            DIALOG_WIDTH,
            ModalPlacement::Center,
            close,
            view().child(ui::dialog_header(title, close)).child(
                view().gap_3().px_6().pt_4().pb_6().child(
                    when(
                        move || items.with(Vec::is_empty),
                        || ui::empty_state("compose.outbox.empty", "compose.outbox.empty_hint"),
                    )
                    .otherwise(move || {
                        virtual_list(
                            move || items.with(Vec::len),
                            move |at| {
                                let item = computed(move || {
                                    items.with(|items| items.get(at.index()).cloned())
                                });
                                outbox_row(item, pending)
                            },
                        )
                        .keys(move || {
                            items.with(|items| items.iter().map(|item| item.id).collect::<Vec<_>>())
                        })
                        .estimated_item_size(px(112.0))
                        .h(move || px((window().height.0 - 180.0).clamp(96.0, 400.0)))
                    }),
                ),
            ),
        )
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OutboxAction {
    Retry,
    Cancel,
}

#[derive(Clone, PartialEq)]
struct OutboxRequest {
    id: OutboxId,
    action: OutboxAction,
    subject: SharedString,
}

impl OutboxRequest {
    async fn run(self, store: Store) -> Result<(), Message> {
        match self.action {
            OutboxAction::Retry => store.retry_outgoing(self.id).await,
            OutboxAction::Cancel => {
                let confirmed = ui::confirm_destructive(
                    nsh_core::t!("compose.outbox.cancel_title", subject = self.subject),
                    "compose.outbox.cancel_hint",
                    "compose.outbox.cancel_confirm",
                )
                .await?;
                if confirmed {
                    store.cancel_outgoing(self.id).await
                } else {
                    Ok(())
                }
            }
        }
    }
}

impl OutboxAction {
    fn available(self, item: &OutboxItem) -> bool {
        match self {
            Self::Retry => matches!(item.state, OutboxState::Failed(_)),
            Self::Cancel => {
                if let Some(scheduled) = item.scheduled {
                    return scheduled.cancelable && !scheduled.cancellation_requested;
                }
                if let Some(undo) = item.undo {
                    return !undo.cancellation_requested;
                }
                !matches!(item.state, OutboxState::Working)
            }
        }
    }
}

fn outbox_row(
    item: Memo<Option<OutboxItem>>,
    pending: Signal<Option<OutboxRequest>>,
) -> impl IntoElement {
    let title = move || {
        item.with(|item| {
            item.as_ref()
                .map(|item| outbox_subject(&item.subject))
                .unwrap_or_default()
        })
    };
    let status = move || item.with(|item| item.as_ref().map(outbox_status).unwrap_or_default());
    let available = move |action: OutboxAction| {
        item.with(|item| item.as_ref().is_some_and(|item| action.available(item)))
    };
    let run = move |action: OutboxAction| {
        if pending.get_untracked().is_some() {
            return;
        }
        let request = item.with_untracked(|item| {
            item.as_ref()
                .filter(|item| action.available(item))
                .map(|item| OutboxRequest {
                    id: item.id,
                    action,
                    subject: outbox_subject(&item.subject),
                })
        });
        if let Some(request) = request {
            pending.set(Some(request));
        }
    };
    view()
        .gap_1()
        .p_2()
        .child(ui::caption(title))
        .child(ui::note(status))
        .child(when(
            move || item.with(|item| item.as_ref().is_some_and(|item| !item.to.is_empty())),
            move || {
                ui::note(move || {
                    item.with(|item| {
                        item.as_ref()
                            .map(|item| {
                                nsh_core::t!(
                                    "compose.outbox.recipient",
                                    address = addresses(&item.to)
                                )
                            })
                            .unwrap_or_default()
                    })
                })
            },
        ))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .gap_1()
                .child(when(
                    move || available(OutboxAction::Retry),
                    move || {
                        let busy =
                            move || outbox_action_pending(item, pending, OutboxAction::Retry);
                        ui::button(Variant::Outline, tr("common.retry"))
                            .busy(busy)
                            .disabled(move || pending.with(Option::is_some))
                            .on_press(move || run(OutboxAction::Retry))
                    },
                ))
                .child(when(
                    move || available(OutboxAction::Cancel),
                    move || {
                        let busy =
                            move || outbox_action_pending(item, pending, OutboxAction::Cancel);
                        ui::button(Variant::Ghost, tr("compose.outbox.cancel"))
                            .busy(busy)
                            .disabled(move || pending.with(Option::is_some))
                            .on_press(move || run(OutboxAction::Cancel))
                    },
                )),
        )
}

fn outbox_action_pending(
    item: Memo<Option<OutboxItem>>,
    pending: Signal<Option<OutboxRequest>>,
    action: OutboxAction,
) -> bool {
    pending.with(|request| {
        request.as_ref().is_some_and(|request| {
            request.action == action
                && item.with(|item| item.as_ref().is_some_and(|item| item.id == request.id))
        })
    })
}

fn outbox_subject(subject: &str) -> SharedString {
    if subject.trim().is_empty() {
        nsh_core::t!("compose.outbox.no_subject").into()
    } else {
        Arc::<str>::from(subject).into()
    }
}

fn outbox_status(item: &OutboxItem) -> String {
    let key = if item
        .scheduled
        .is_some_and(|held| held.cancellation_requested)
        || item.undo.is_some_and(|held| held.cancellation_requested)
    {
        "compose.outbox.canceling"
    } else if item.scheduled.is_some() && !matches!(item.state, OutboxState::Failed(_)) {
        "compose.outbox.scheduled"
    } else {
        match (item.kind, &item.state) {
            (OutboxKind::Send, OutboxState::Queued) => "compose.outbox.send_queued",
            (OutboxKind::Send, OutboxState::Working) => "compose.outbox.sending",
            (OutboxKind::Send, OutboxState::Failed(_)) => "compose.outbox.send_failed",
            (OutboxKind::SaveDraft, OutboxState::Queued) => "compose.outbox.save_queued",
            (OutboxKind::SaveDraft, OutboxState::Working) => "compose.outbox.saving",
            (OutboxKind::SaveDraft, OutboxState::Failed(_)) => "compose.outbox.save_failed",
        }
    };
    nsh_core::t!(key)
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::{AttachmentContent, NewAttachment, PartId, Scheduled};

    use super::*;

    #[test]
    fn replies_keep_recipient_names_when_the_address_field_is_edited() {
        let original = [Correspondent {
            name: Some("Doe, Ada".to_owned()),
            address: "ada@example.com".to_owned(),
        }];
        let parsed = recipients(
            "ada@EXAMPLE.COM； lin@example.org\n",
            &original,
            "compose.to",
        );
        assert!(matches!(&parsed, Ok(recipients) if recipients == &[
            original.first().unwrap().clone(),
            Correspondent { name: None, address: "lin@example.org".to_owned() },
        ]));
        assert!(matches!(
            recipients("a..b@example.org", &[], "compose.bcc"),
            Err(Issue::InvalidAddress("compose.bcc"))
        ));
    }

    #[test]
    fn typed_reply_is_escaped_in_html_and_keeps_original_inline_parts() {
        let mut draft = new_draft(ComposeId(1), AccountId::new(1));
        draft.text = Some("\n\n> Original text".to_owned());
        draft.html = Some("<blockquote><img src=\"cid:original\"></blockquote>".to_owned());
        let original = MessageId::new(31);
        draft.reply_of = Some(original);
        draft.attachments.push(NewAttachment {
            name: "picture.png".to_owned(),
            mime_type: "image/png".to_owned(),
            content_id: Some("original".to_owned()),
            content: AttachmentContent::Part {
                message: original,
                part: PartId("2".to_owned()),
            },
        });
        let files = draft.attachments.clone();
        prepend_body(&mut draft, "A < B & C\nHello");
        assert_eq!(
            draft.text.as_deref(),
            Some("A < B & C\nHello\n\n> Original text")
        );
        assert_eq!(
            draft.html.as_deref(),
            Some(
                "<div style=\"white-space: pre-wrap\">A &lt; B &amp; C<br>Hello</div><blockquote><img src=\"cid:original\"></blockquote>"
            )
        );
        assert_eq!(draft.attachments, files);
        assert_eq!(draft.reply_of, Some(original));
    }

    #[test]
    fn a_server_hold_already_canceling_cannot_be_canceled_again() {
        let item = OutboxItem {
            id: OutboxId::new(1),
            compose: ComposeId(1),
            account: AccountId::new(1),
            kind: OutboxKind::Send,
            subject: String::new(),
            to: Vec::new(),
            queued_at: 0,
            state: OutboxState::Queued,
            undo: None,
            scheduled: Some(Scheduled {
                at: 60,
                on_server: true,
                cancelable: true,
                cancellation_requested: true,
            }),
        };
        assert!(!OutboxAction::Cancel.available(&item));
        assert!(!OutboxAction::Retry.available(&item));
    }
}
