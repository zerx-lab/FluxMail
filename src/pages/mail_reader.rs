//! The selected message, its body request and the actions that act on it.

use std::rc::Rc;

use fluxmail_proto::{
    AccountId, Correspondent, FlagChange, Mailbox, MailboxId, MailboxRole, MessageBody, MessageId,
    MessageSummary, ProtectedHeaders,
};
use nsh_core::prelude::*;

use super::compose::ComposeRequest;
use crate::{
    i18n::tr,
    nav::Nav,
    store::{Message, Store},
    ui::{self, Icon, PaneSurface, reader as styled},
};

pub(super) fn reader(
    store: Store,
    nav: Nav,
    selected: Memo<Option<Rc<MessageSummary>>>,
    compose: Signal<Option<ComposeRequest>>,
) -> AnyElement {
    // Flag updates and list refreshes can replace the summary for the same ID.
    // Only a different ID may dispose the body request and reset its scroll.
    let id = computed(move || selected.with(|message| message.as_ref().map(|message| message.id)));
    ui::pane(PaneSurface::Reader, tr("mail.message"))
        .untitled()
        .back("nav.back", move || nav.show_message_list())
        .content(dynamic(move || match id.get() {
            Some(id) => untracked(|| selected_message(store, nav, selected, id, compose)),
            None => ui::pane_placeholder(
                Icon::MailOpen,
                tr("mail.no_selection"),
                tr("mail.no_selection_hint"),
            )
            .into_element(),
        }))
}

fn selected_message(
    store: Store,
    nav: Nav,
    selected: Memo<Option<Rc<MessageSummary>>>,
    id: MessageId,
    compose: Signal<Option<ComposeRequest>>,
) -> AnyElement {
    let body = resource(
        move || Some(id),
        move |id, _| async move {
            let result = store.body(id).await.and_then(|body| {
                if body.id == id {
                    Ok(Body::from(body))
                } else {
                    Err(Message::MailOperation)
                }
            });
            if let Err(error) = &result {
                store.report("mail.reader.failed", error.clone());
            }
            result
        },
    );
    let envelope = computed(move || {
        body.with(|body| {
            selected.with(|message| message.as_ref().map(|message| Envelope::new(message, body)))
        })
    });
    let seen = computed(move || {
        selected.with(|message| message.as_ref().is_some_and(|message| message.flags.seen))
    });
    let starred = computed(move || {
        selected.with(|message| {
            message
                .as_ref()
                .is_some_and(|message| message.flags.flagged)
        })
    });
    let location = computed(move || {
        selected.with(|message| {
            message
                .as_ref()
                .map(|message| (message.account, message.mailbox))
        })
    });
    let folders = computed(move || {
        location
            .get()
            .map_or_else(FolderActions::default, |(account, source)| {
                FolderActions::new(store.mailboxes(), account, source)
            })
    });
    let moving = signal(false);
    let pending = signal(None::<Action>);

    // Wait for the menu or picker to close before dispatch. Once started,
    // the operation reports its failure even if this message is left.
    effect(move || {
        let Some(action) = pending.get() else {
            return;
        };
        if !folders.with_untracked(|folders| action.available(folders)) {
            store.report("notifications.message_action", Message::MailOperation);
            pending.set(None);
            return;
        }
        let owner = Owner::current();
        store.run_operation(async move {
            match apply(store, id, folders, action, owner).await {
                Ok(true) if owner.is_live() => nav.show_message_list(),
                Ok(_) => {}
                Err(error) => store.report("notifications.message_action", error),
            }
            pending.try_set(None);
        });
    });
    let busy = move || pending.with(Option::is_some);
    let flag_disabled = move || busy() || !folders.with(|folders| folders.flags);
    let start = move |action| {
        if pending.with_untracked(Option::is_none) {
            pending.set(Some(action));
        }
    };
    // Opening an unread message reads it, as Mail does; the toolbar's
    // button marks it unread again.
    if !seen.get_untracked() && folders.with_untracked(|folders| folders.flags) {
        store.run_operation(async move {
            let read = FlagChange {
                seen: Some(true),
                ..FlagChange::default()
            };
            if let Err(error) = store.set_flags(id, read).await {
                store.report("notifications.message_action", error);
            }
        });
    }
    let archive = move || folders.with(FolderActions::archive);
    let trash = move || folders.with(|folders| folders.destination(MailboxRole::Trash));
    let actions = ui::menu(styled::actions_trigger(), false)
        .child(
            ui::menu_item(Some(Icon::MoveTo), tr("mail.reader.move"), move || {
                moving.set(true)
            })
            .disabled(move || busy() || folders.with(|folders| folders.destinations.is_empty())),
        )
        .child(when(
            move || folders.with(FolderActions::permanent_delete),
            move || {
                ui::danger_menu_item(
                    Some(Icon::Trash),
                    tr("mail.reader.delete_menu"),
                    move || {
                        start(Action::Delete);
                    },
                )
                .disabled(busy)
            },
        ));
    let respond = styled::toolbar_group()
        .child(
            styled::toolbar_button(|| (Icon::Reply, None), tr("mail.reader.reply"))
                .on_press(move || compose.set(Some(ComposeRequest::Reply(id, None)))),
        )
        .child(
            styled::toolbar_button(|| (Icon::ForwardMail, None), tr("mail.reader.forward"))
                .on_press(move || compose.set(Some(ComposeRequest::Forward(id)))),
        );
    let file = styled::toolbar_group()
        .child(
            styled::toolbar_button(|| (Icon::Archive, None), tr("mail.reader.archive"))
                .disabled(move || busy() || archive().is_none())
                .on_press(move || {
                    if let Some(to) = archive() {
                        start(Action::Move(to));
                    }
                }),
        )
        .child(
            styled::toolbar_button(|| (Icon::Trash, None), tr("mail.reader.trash"))
                .disabled(move || busy() || trash().is_none())
                .on_press(move || {
                    if let Some(to) = trash() {
                        start(Action::Move(to));
                    }
                }),
        );
    let mark = styled::toolbar_group()
        .child(
            styled::toolbar_button(
                move || {
                    let glyph = if seen.get() {
                        Icon::Mail
                    } else {
                        Icon::MailOpen
                    };
                    (glyph, None)
                },
                move || {
                    nsh_core::t!(if seen.get() {
                        "mail.reader.mark_unread"
                    } else {
                        "mail.reader.mark_read"
                    })
                },
            )
            .disabled(flag_disabled)
            .on_press(move || start(Action::Seen(!seen.get_untracked()))),
        )
        .child(
            styled::toolbar_button(
                move || {
                    if starred.get() {
                        (Icon::StarFilled, Some(ui::star_color()))
                    } else {
                        (Icon::Star, None)
                    }
                },
                move || {
                    nsh_core::t!(if starred.get() {
                        "mail.reader.unstar"
                    } else {
                        "mail.reader.star"
                    })
                },
            )
            .disabled(flag_disabled)
            .on_press(move || start(Action::Star(!starred.get_untracked()))),
        );
    let trailing = styled::toolbar_group().child(actions);
    let quick_draft = signal(String::new());
    let send_quick = move || {
        let text = quick_draft.with_untracked(|value| {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| SharedString::from(trimmed.to_owned()))
        });
        quick_draft.set(String::new());
        compose.set(Some(ComposeRequest::Reply(id, text)));
    };

    view()
        .flex_1()
        .min_h(px(0.0))
        .child(styled::toolbar(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(respond)
                .child(file)
                .child(mark),
            trailing,
        ))
        .child(when(busy, || ui::loading_state("mail.reader.moving")))
        .child(styled::message(
            dynamic(move || {
                envelope.with(|envelope| {
                    envelope
                        .as_ref()
                        .map_or_else(|| view().into_element(), Envelope::view)
                })
            }),
            dynamic(move || message_content(body)),
        ))
        .child(styled::quick_reply_bar(quick_draft, send_quick))
        .child(when(moving, move || {
            folder_picker(
                folders,
                move |to| start(Action::Move(to)),
                move || moving.set(false),
            )
        }))
        .into_element()
}

fn message_content(body: Resource<Body, Message>) -> AnyElement {
    if body.loading() {
        return ui::loading_state("mail.reader.loading").into_element();
    }
    if body.with_error(|error| error.is_some()) {
        return ui::retry_state("mail.reader.failed", move || body.refetch()).into_element();
    }
    body.with(|body| match body.and_then(|body| body.text.as_ref()) {
        Some(text) => styled::plain_text(text.clone()).into_element(),
        None => ui::note(tr("mail.reader.empty_body")).into_element(),
    })
}

struct Body {
    text: Option<SharedString>,
    cc: Vec<Correspondent>,
    bcc: Vec<Correspondent>,
    reply_to: Vec<Correspondent>,
    protected: Option<Box<ProtectedHeaders>>,
}

impl From<MessageBody> for Body {
    fn from(body: MessageBody) -> Self {
        Self {
            text: body
                .text
                .filter(|text| !text.trim().is_empty())
                .map(SharedString::from),
            cc: body.cc,
            bcc: body.bcc,
            reply_to: body.reply_to,
            protected: body.protected_headers,
        }
    }
}

#[derive(PartialEq)]
struct Envelope {
    subject: Option<SharedString>,
    /// The sender's name, else their address.
    sender: Option<SharedString>,
    /// The sender's address, where their name is shown above it.
    address: Option<SharedString>,
    to: Option<SharedString>,
    cc: Option<SharedString>,
    bcc: Option<SharedString>,
    reply_to: Option<SharedString>,
    date: Option<SharedString>,
}

impl Envelope {
    fn new(message: &MessageSummary, body: Option<&Body>) -> Self {
        let protected = body.and_then(|body| body.protected.as_deref());
        let subject = protected
            .and_then(|headers| headers.subject.as_deref())
            .unwrap_or(&message.subject);
        let from = protected
            .and_then(|headers| headers.from.as_ref())
            .or(message.from.as_ref());
        let to = protected
            .map(|headers| headers.to.as_slice())
            .filter(|to| !to.is_empty())
            .unwrap_or(&message.to);
        let cc = protected
            .map(|headers| headers.cc.as_slice())
            .filter(|cc| !cc.is_empty())
            .or_else(|| {
                body.map(|body| body.cc.as_slice())
                    .filter(|cc| !cc.is_empty())
            })
            .unwrap_or(&message.cc);
        let reply_to = protected
            .map(|headers| headers.reply_to.as_slice())
            .filter(|reply_to| !reply_to.is_empty())
            .or_else(|| body.map(|body| body.reply_to.as_slice()))
            .unwrap_or_default();
        let (sender, address) = from.map_or((None, None), sender);
        Self {
            subject: (!subject.trim().is_empty()).then(|| SharedString::from(subject.to_owned())),
            sender,
            address,
            to: addresses(to.iter()),
            cc: addresses(cc.iter()),
            bcc: body.and_then(|body| addresses(body.bcc.iter())),
            reply_to: addresses(reply_to.iter()),
            date: ui::message_date(
                protected
                    .and_then(|headers| headers.date)
                    .unwrap_or(message.date),
            ),
        }
    }

    fn view(&self) -> AnyElement {
        let fields = view().pt_1().gap_0p5().children(
            [
                ("mail.reader.to", &self.to),
                ("mail.reader.cc", &self.cc),
                ("mail.reader.bcc", &self.bcc),
                ("mail.reader.reply_to", &self.reply_to),
            ]
            .into_iter()
            .filter_map(|(key, value)| {
                value
                    .clone()
                    .map(|value| styled::envelope_field(key, value))
            }),
        );
        let subject = self.subject.clone();
        styled::envelope(
            move || {
                subject
                    .clone()
                    .unwrap_or_else(|| nsh_core::t!("mail.no_subject").into())
            },
            self.sender
                .clone()
                .unwrap_or_else(|| nsh_core::t!("mail.reader.unknown_sender").into()),
            self.address.clone(),
            self.date.clone(),
            fields,
        )
        .into_element()
    }
}

/// How the envelope names its sender: their name with their address under
/// it, or their address alone where they gave no other name.
fn sender(from: &Correspondent) -> (Option<SharedString>, Option<SharedString>) {
    let name = from.name.as_deref().unwrap_or_default().trim();
    let address = from.address.trim();
    let address = (!address.is_empty()).then(|| SharedString::from(address.to_owned()));
    if name.is_empty()
        || address
            .as_deref()
            .is_some_and(|a| name.eq_ignore_ascii_case(a))
    {
        (address, None)
    } else {
        (Some(SharedString::from(name.to_owned())), address)
    }
}

fn addresses<'a>(
    correspondents: impl IntoIterator<Item = &'a Correspondent>,
) -> Option<SharedString> {
    let mut value = String::new();
    for correspondent in correspondents {
        let name = correspondent.name.as_deref().unwrap_or_default().trim();
        let address = correspondent.address.trim();
        if name.is_empty() && address.is_empty() {
            continue;
        }
        if !value.is_empty() {
            value.push_str(", ");
        }
        if name.is_empty() || name.eq_ignore_ascii_case(address) {
            value.push_str(address);
        } else {
            value.push_str(name);
            if !address.is_empty() {
                value.push_str(" <");
                value.push_str(address);
                value.push('>');
            }
        }
    }
    (!value.is_empty()).then(|| value.into())
}

#[derive(Default, PartialEq)]
struct FolderActions {
    flags: bool,
    delete: bool,
    source_role: Option<MailboxRole>,
    destinations: Vec<Mailbox>,
}

impl FolderActions {
    fn new(mut mailboxes: Vec<Mailbox>, account: AccountId, source: MailboxId) -> Self {
        let current = mailboxes
            .iter()
            .find(|folder| folder.account == account && folder.id == source);
        let rights = current.and_then(|folder| folder.rights);
        let flags = rights.is_none_or(|rights| rights.write);
        let delete = rights.is_none_or(|rights| rights.delete);
        let source_role = current.map(|folder| folder.role);
        if delete {
            mailboxes.retain(|folder| {
                folder.id != source
                    && folder.account == account
                    && folder.selectable
                    && folder.rights.is_none_or(|rights| rights.insert)
            });
            mailboxes.sort_unstable_by(|a, b| a.path.cmp(&b.path).then(a.id.cmp(&b.id)));
        } else {
            mailboxes.clear();
        }
        Self {
            flags,
            delete,
            source_role,
            destinations: mailboxes,
        }
    }

    fn destination(&self, role: MailboxRole) -> Option<MailboxId> {
        if self.source_role == Some(role) {
            return None;
        }
        self.destinations
            .iter()
            .find(|folder| folder.role == role)
            .map(|folder| folder.id)
    }

    fn archive(&self) -> Option<MailboxId> {
        if self.source_role == Some(MailboxRole::Archive) {
            return None;
        }
        // Gmail exposes its archive as All Mail, as in the engine's retention rules.
        self.destination(MailboxRole::Archive)
            .or_else(|| self.destination(MailboxRole::All))
    }

    fn permanent_delete(&self) -> bool {
        self.delete && self.source_role == Some(MailboxRole::Trash)
    }
}

fn folder_picker(
    folders: Memo<FolderActions>,
    on_select: impl Fn(MailboxId) + 'static,
    on_close: impl Fn() + 'static,
) -> impl IntoElement {
    ui::palette(
        tr("mail.reader.move_title"),
        tr("mail.reader.find_folder"),
        tr("mail.reader.no_folders"),
        move || {
            folders.with(|folders| {
                folders
                    .destinations
                    .iter()
                    .map(|folder| ui::PaletteItem {
                        id: folder.id.get().to_string(),
                        label: crate::nav::folder_display_name(folder),
                        group: String::new(),
                        shortcut: None,
                        checked: false,
                    })
                    .collect()
            })
        },
        move |id| {
            if let Ok(id) = id.parse() {
                on_select(MailboxId::new(id));
            }
        },
        on_close,
    )
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Seen(bool),
    Star(bool),
    Move(MailboxId),
    Delete,
}

impl Action {
    fn available(self, folders: &FolderActions) -> bool {
        match self {
            Self::Seen(_) | Self::Star(_) => folders.flags,
            Self::Move(to) => folders.destinations.iter().any(|folder| folder.id == to),
            Self::Delete => folders.permanent_delete(),
        }
    }
}

/// True if the command moved or removed the message.
async fn apply(
    store: Store,
    id: MessageId,
    folders: Memo<FolderActions>,
    action: Action,
    owner: Owner,
) -> Result<bool, Message> {
    match action {
        Action::Seen(seen) => {
            store
                .set_flags(
                    id,
                    FlagChange {
                        seen: Some(seen),
                        ..FlagChange::default()
                    },
                )
                .await?;
            Ok(false)
        }
        Action::Star(flagged) => {
            store
                .set_flags(
                    id,
                    FlagChange {
                        flagged: Some(flagged),
                        ..FlagChange::default()
                    },
                )
                .await?;
            Ok(false)
        }
        Action::Move(to) => {
            // Delete-to-Trash can expunge mail when Trash is unavailable. A move cannot.
            store.move_message(id, to).await?;
            Ok(true)
        }
        Action::Delete => {
            let confirmed = ui::confirm_destructive(
                nsh_core::t!("mail.reader.delete_prompt"),
                "mail.reader.delete_consequence",
                "mail.reader.delete",
            )
            .await?;
            if !confirmed || !owner.is_live() {
                return Ok(false);
            }
            if !folders.with_untracked(FolderActions::permanent_delete) {
                return Err(Message::MailOperation);
            }
            store.delete_message(id, true).await?;
            Ok(true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(id: i64, account: i64, role: MailboxRole, selectable: bool) -> Mailbox {
        Mailbox {
            id: MailboxId::new(id),
            account: AccountId::new(account),
            path: vec![format!("{role:?}")],
            role,
            total: 0,
            unread: 0,
            size: None,
            subscribed: true,
            selectable,
            color: None,
            shared: false,
            rights: None,
        }
    }

    #[test]
    fn trash_requires_a_selectable_folder_of_the_message_account() {
        let inbox = folder(1, 1, MailboxRole::Inbox, true);
        let other_trash = folder(2, 2, MailboxRole::Trash, true);
        let unselectable_trash = folder(3, 1, MailboxRole::Trash, false);
        let folders = FolderActions::new(
            vec![inbox.clone(), other_trash, unselectable_trash],
            inbox.account,
            inbox.id,
        );
        assert_eq!(folders.destination(MailboxRole::Trash), None);
        assert!(!folders.permanent_delete());
    }

    #[test]
    fn archive_can_move_into_all_mail_without_offering_a_move_from_all_mail() {
        let inbox = folder(1, 1, MailboxRole::Inbox, true);
        let all = folder(2, 1, MailboxRole::All, true);
        let folders = vec![inbox.clone(), all.clone()];
        assert_eq!(
            FolderActions::new(folders.clone(), inbox.account, inbox.id).archive(),
            Some(all.id),
        );
        assert_eq!(
            FolderActions::new(folders, all.account, all.id).archive(),
            None
        );
    }
}
