//! Action fields and provider-specific destinations.

use std::rc::Rc;

use fluxmail_proto::{
    EmailAddress, Mailbox, MailboxId, MailboxRole, MatchKind, RuleAction, TextMatch,
};
use nsh_core::prelude::*;

use super::{EditorScope, RuleSupport, match_picker};
use crate::{
    i18n::tr,
    nav::folder_sort_rank,
    pages::settings::data::folder_label,
    ui::{self, Variant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Move,
    Copy,
    Read,
    Flag,
    Keyword,
    Delete,
    Forward,
    Reject,
    Ereject,
    Discard,
    AddHeader,
    DeleteHeader,
    Notify,
    Redirect,
    ForwardAttachment,
}

impl Kind {
    const ALL: [Self; 15] = [
        Self::Move,
        Self::Copy,
        Self::Read,
        Self::Flag,
        Self::Keyword,
        Self::Delete,
        Self::Forward,
        Self::Reject,
        Self::Ereject,
        Self::Discard,
        Self::AddHeader,
        Self::DeleteHeader,
        Self::Notify,
        Self::Redirect,
        Self::ForwardAttachment,
    ];

    fn key(self) -> &'static str {
        match self {
            Self::Move => "rules.move",
            Self::Copy => "rules.copy",
            Self::Read => "rules.mark_read",
            Self::Flag => "rules.flag",
            Self::Keyword => "rules.keyword",
            Self::Delete => "rules.trash",
            Self::Forward => "rules.forward",
            Self::Reject => "rules.reject",
            Self::Ereject => "rules.ereject",
            Self::Discard => "rules.discard",
            Self::AddHeader => "rules.add_header",
            Self::DeleteHeader => "rules.delete_header",
            Self::Notify => "rules.notify",
            Self::Redirect => "rules.redirect",
            Self::ForwardAttachment => "rules.forward_attachment",
        }
    }

    fn supported(self, host: RuleSupport) -> bool {
        match self {
            Self::Reject | Self::Ereject | Self::AddHeader | Self::DeleteHeader => {
                host == RuleSupport::Sieve
            }
            Self::ForwardAttachment => matches!(host, RuleSupport::Local | RuleSupport::Outlook),
            Self::Notify => matches!(host, RuleSupport::Local | RuleSupport::Sieve),
            Self::Flag => host != RuleSupport::Outlook,
            Self::Discard | Self::Redirect => host != RuleSupport::Gmail,
            _ => true,
        }
    }
}

impl From<&RuleAction> for Kind {
    fn from(action: &RuleAction) -> Self {
        match action {
            RuleAction::MoveTo(_) => Self::Move,
            RuleAction::CopyTo(_) => Self::Copy,
            RuleAction::MarkRead => Self::Read,
            RuleAction::Flag => Self::Flag,
            RuleAction::AddKeyword(_) => Self::Keyword,
            RuleAction::Delete => Self::Delete,
            RuleAction::Forward(_) => Self::Forward,
            RuleAction::Reject(_) => Self::Reject,
            RuleAction::Ereject(_) => Self::Ereject,
            RuleAction::Discard => Self::Discard,
            RuleAction::AddHeader { .. } => Self::AddHeader,
            RuleAction::DeleteHeader { .. } => Self::DeleteHeader,
            RuleAction::Notify { .. } => Self::Notify,
            RuleAction::Redirect(_) => Self::Redirect,
            RuleAction::ForwardAsAttachment(_) => Self::ForwardAttachment,
        }
    }
}

pub(in crate::pages::settings::rules) fn action_label(action: &RuleAction) -> String {
    nsh_core::t!(Kind::from(action).key())
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Line {
    key: u64,
    kind: Signal<Kind>,
    folder: Signal<Option<MailboxId>>,
    primary: Signal<String>,
    secondary: Signal<String>,
    how: Signal<MatchKind>,
    flag: Signal<bool>,
}

impl Line {
    pub(super) fn new(key: u64, action: RuleAction) -> Self {
        let kind = Kind::from(&action);
        let mut folder = None;
        let mut primary = String::new();
        let mut secondary = String::new();
        let mut how = MatchKind::Contains;
        let mut flag = false;
        match action {
            RuleAction::CopyTo(id) | RuleAction::MoveTo(id) => folder = Some(id),
            RuleAction::Forward(address)
            | RuleAction::ForwardAsAttachment(address)
            | RuleAction::Redirect(address) => primary = address.as_str().to_owned(),
            RuleAction::Reject(reason)
            | RuleAction::Ereject(reason)
            | RuleAction::AddKeyword(reason) => primary = reason,
            RuleAction::AddHeader { name, value, last } => {
                primary = name;
                secondary = value;
                flag = last;
            }
            RuleAction::DeleteHeader { name, value } => {
                primary = name;
                if let Some(value) = value {
                    secondary = value.value;
                    how = value.how;
                    flag = true;
                }
            }
            RuleAction::Notify { to, message } => {
                primary = to.as_str().to_owned();
                secondary = message.unwrap_or_default();
            }
            RuleAction::MarkRead | RuleAction::Flag | RuleAction::Delete | RuleAction::Discard => {}
        }
        Self {
            key,
            kind: signal(kind),
            folder: signal(folder),
            primary: signal(primary),
            secondary: signal(secondary),
            how: signal(how),
            flag: signal(flag),
        }
    }

    pub(super) fn key(&self) -> u64 {
        self.key
    }

    /// Use the raw inputs rather than parsed addresses or trimmed values.
    pub(super) fn inputs(self) -> (impl PartialEq, [Signal<String>; 2]) {
        (
            (
                self.kind.get(),
                self.folder.get(),
                self.how.get(),
                self.flag.get(),
            ),
            [self.primary, self.secondary],
        )
    }

    pub(super) fn value(&self) -> Result<RuleAction, &'static str> {
        let folder = || self.folder.get_untracked().ok_or("rules.error.folder");
        let primary = || self.primary.with_untracked(|value| value.trim().to_owned());
        let nonempty = |error| {
            let value = primary();
            if value.is_empty() {
                Err(error)
            } else {
                Ok(value)
            }
        };
        let email = || {
            self.primary.with_untracked(|value| {
                EmailAddress::parse(value.trim()).map_err(|_| "rules.error.address")
            })
        };
        Ok(match self.kind.get_untracked() {
            Kind::Move => RuleAction::MoveTo(folder()?),
            Kind::Copy => RuleAction::CopyTo(folder()?),
            Kind::Read => RuleAction::MarkRead,
            Kind::Flag => RuleAction::Flag,
            Kind::Keyword => RuleAction::AddKeyword(nonempty("rules.error.keyword")?),
            Kind::Delete => RuleAction::Delete,
            Kind::Discard => RuleAction::Discard,
            Kind::Forward => RuleAction::Forward(email()?),
            Kind::ForwardAttachment => RuleAction::ForwardAsAttachment(email()?),
            Kind::Redirect => RuleAction::Redirect(email()?),
            Kind::Reject => RuleAction::Reject(nonempty("rules.error.reason")?),
            Kind::Ereject => RuleAction::Ereject(nonempty("rules.error.reason")?),
            Kind::AddHeader => RuleAction::AddHeader {
                name: nonempty("rules.error.header")?,
                value: self.secondary.get_untracked(),
                last: self.flag.get_untracked(),
            },
            Kind::DeleteHeader => RuleAction::DeleteHeader {
                name: nonempty("rules.error.header")?,
                value: self.flag.get_untracked().then(|| TextMatch {
                    how: self.how.get_untracked(),
                    value: self.secondary.get_untracked(),
                    negated: false,
                }),
            },
            Kind::Notify => RuleAction::Notify {
                to: email()?,
                message: self
                    .secondary
                    .with_untracked(|message| (!message.is_empty()).then(|| message.clone())),
            },
        })
    }
}

pub(super) fn row(
    line: Line,
    scope: EditorScope,
    host: RuleSupport,
    submit: Rc<dyn Fn()>,
    remove: impl Fn() + 'static,
) -> impl IntoElement {
    let initial = line.kind.get_untracked();
    let options = Kind::ALL
        .into_iter()
        .filter(|kind| kind.supported(host) || *kind == initial)
        .map(|kind| (kind, kind.key()))
        .collect();
    view()
        .gap_2()
        .child(super::super::menu_option(
            "rules.action_kind",
            line.kind,
            options,
            Kind::key,
        ))
        .child(dynamic(move || {
            let body = view().gap_2();
            let kind = line.kind.get();
            let field = |label: &'static str, value: Signal<String>| {
                let submit = Rc::clone(&submit);
                ui::text_field(label, value).on_submit(move || submit())
            };
            match kind {
                Kind::Move | Kind::Copy => {
                    body.child(folder_picker(line.folder, scope, host, kind))
                }
                Kind::Forward | Kind::ForwardAttachment | Kind::Redirect => {
                    body.child(field("rules.address", line.primary).email())
                }
                Kind::Reject | Kind::Ereject => body.child(field("rules.reason", line.primary)),
                Kind::Keyword => body.child(field("rules.keyword_name", line.primary).code()),
                Kind::Read | Kind::Flag | Kind::Delete | Kind::Discard => body,
                Kind::Notify => body
                    .child(field("rules.address", line.primary).email())
                    .child(field("rules.notify_message", line.secondary).optional()),
                Kind::AddHeader => body
                    .child(field("rules.header_name", line.primary).code())
                    .child(field("rules.value", line.secondary).code())
                    .child(ui::switch_row(
                        "rules.header_last",
                        None,
                        move || line.flag.get(),
                        move |next| line.flag.set(next),
                    )),
                Kind::DeleteHeader => body
                    .child(field("rules.header_name", line.primary).code())
                    .child(ui::switch_row(
                        "rules.only_matching",
                        None,
                        move || line.flag.get(),
                        move |next| line.flag.set(next),
                    ))
                    .child(when(line.flag, {
                        let submit = Rc::clone(&submit);
                        move || {
                            let submit = Rc::clone(&submit);
                            view()
                                .gap_2()
                                .child(match_picker(
                                    line.how,
                                    [
                                        MatchKind::Contains,
                                        MatchKind::Is,
                                        MatchKind::Matches,
                                        MatchKind::Regex,
                                    ],
                                ))
                                .child(
                                    ui::text_field("rules.value", line.secondary)
                                        .code()
                                        .on_submit(move || submit()),
                                )
                        }
                    })),
            }
        }))
        .child(
            ui::button(Variant::Ghost, tr("rules.remove_action"))
                .self_start()
                .on_press(remove),
        )
}

fn filing_folder(mailbox: &Mailbox, scope: EditorScope, host: RuleSupport, kind: Kind) -> bool {
    mailbox.account == scope.account
        && mailbox.selectable
        && (host != RuleSupport::Gmail
            || mailbox.role == MailboxRole::Other
            || (kind == Kind::Move
                && matches!(mailbox.role, MailboxRole::All | MailboxRole::Trash)))
}

fn folder_picker(
    folder: Signal<Option<MailboxId>>,
    scope: EditorScope,
    host: RuleSupport,
    kind: Kind,
) -> impl IntoElement {
    view()
        .gap_1()
        .child(ui::caption(tr("rules.folder")))
        .child(dynamic(move || {
            let mut folders = scope.store.mailboxes();
            folders.retain(|folder| filing_folder(folder, scope, host, kind));
            folders.sort_unstable_by(|a, b| {
                folder_sort_rank(a)
                    .cmp(&folder_sort_rank(b))
                    .then_with(|| a.path.cmp(&b.path))
            });
            let folders = folders
                .iter()
                .map(|folder| (folder.id, SharedString::from(folder_label(folder))))
                .collect::<Vec<_>>();
            if folders.is_empty() {
                return ui::note(tr("rules.no_folders")).into_element();
            }
            let items = folders
                .iter()
                .map(|(id, name)| {
                    let id = *id;
                    let name = name.clone();
                    ui::check_menu_item(
                        move || name.to_string(),
                        move || folder.get() == Some(id),
                        move || folder.set(Some(id)),
                    )
                })
                .collect::<Vec<_>>();
            let label = move || {
                let current = folder.get();
                match folders.iter().find(|(id, _)| Some(*id) == current) {
                    Some((_, name)) => name.clone(),
                    None if current.is_some() => nsh_core::t!("rules.missing_folder").into(),
                    None => nsh_core::t!("rules.choose_folder").into(),
                }
            };
            ui::menu(
                ui::dropdown_field_trigger(label, tr("rules.folder"), || true),
                false,
            )
            .children(items)
            .into_element()
        }))
}
