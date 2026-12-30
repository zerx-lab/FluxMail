//! Resolve the sender from the reviewed contacts, independently from the
//! inbox currently selected in the mail workspace.

use fluxmail_proto::AccountId;
use nsh_core::prelude::*;

use super::Preview;
use crate::{
    i18n::tr,
    store::{ComposeSender, Message, Store},
    ui,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Local,
    Account(AccountId),
    Mixed,
}

impl Source {
    fn for_rows(preview: &Preview) -> Self {
        let mut accounts = preview
            .rows
            .iter()
            .map(|person| person.source.as_ref().map(|source| source.account));
        let first = accounts.next().flatten();
        if accounts.any(|account| account != first) {
            return Self::Mixed;
        }
        first.map_or(Self::Local, Self::Account)
    }

    fn permits(self, sender: &ComposeSender) -> bool {
        match self {
            Self::Account(account) => sender.account == account,
            Self::Mixed | Self::Local => true,
        }
    }

    fn suggested(self, senders: &[ComposeSender]) -> Option<ComposeSender> {
        let mut matching = senders.iter().filter(|sender| self.permits(sender));
        let first = matching.next()?;
        (self != Self::Mixed && matching.next().is_none()).then(|| first.clone())
    }
}

#[derive(Clone, Copy)]
pub(super) struct Sender {
    senders: Resource<Vec<ComposeSender>, Message>,
    available: Memo<Vec<ComposeSender>>,
    approved: Signal<Option<ComposeSender>>,
    blind: Signal<Option<bool>>,
    mixed: Memo<bool>,
    changed: Signal<bool>,
    busy: Signal<bool>,
}

impl Sender {
    pub(super) fn new(
        store: Store,
        preview: Resource<Preview, Message>,
        busy: Signal<bool>,
    ) -> Self {
        let senders = resource(
            move || Some(store.accounts()),
            move |_, _| async move { store.compose_senders().await },
        );
        let source = computed(move || preview.with(|preview| preview.map(Source::for_rows)));
        let available = computed(move || {
            let Some(source) = source.get() else {
                return Vec::new();
            };
            senders.with(|list| {
                list.into_iter()
                    .flatten()
                    .filter(|sender| source.permits(sender))
                    .cloned()
                    .collect::<Vec<_>>()
            })
        });
        let approved = signal(None::<ComposeSender>);
        let changed = signal(false);
        // Suggest only once. A removed account or alias cannot silently
        // replace a sender that was already shown to the writer.
        let first = stored(true);
        effect(move || {
            if let Some(source) = source.get()
                && !senders.loading()
                && senders.error().is_none()
                && let Some(list) = senders.get()
                && first.replace(false)
            {
                approved.set(source.suggested(&list));
            }
        });
        Self {
            senders,
            available,
            approved,
            blind: signal(None),
            mixed: computed(move || source.get() == Some(Source::Mixed)),
            changed,
            busy,
        }
    }

    pub(super) fn approval(self) -> Option<(ComposeSender, bool)> {
        let sender = self.approved.get()?;
        let blind = self.blind.get()?;
        (!self.senders.loading()
            && self.senders.error().is_none()
            && self.available.with(|list| list.contains(&sender)))
        .then_some((sender, blind))
    }

    pub(super) fn reset(self, identity_changed: bool) {
        self.approved.set(None);
        self.blind.set(None);
        if identity_changed {
            self.changed.set(true);
            self.senders.refetch();
        }
    }

    pub(super) fn fields(self, store: Store) -> impl IntoElement {
        let label = move |sender: &ComposeSender| {
            let Some(account) = store
                .accounts()
                .into_iter()
                .find(|account| account.id == sender.account)
            else {
                return sender.address.to_string();
            };
            if sender
                .address
                .as_str()
                .eq_ignore_ascii_case(account.address.as_str())
            {
                sender.address.to_string()
            } else {
                format!("{} · {}", sender.address, account.address)
            }
        };
        let shown = move || {
            self.approved.with(|sender| {
                sender
                    .as_ref()
                    .filter(|sender| self.available.with(|list| list.contains(sender)))
                    .map_or_else(tr("contacts.team.choose_sender"), label)
            })
        };
        let enabled =
            move || !self.busy.get() && !self.senders.loading() && self.senders.error().is_none();
        let menu = ui::menu(
            ui::dropdown_field_trigger(
                move || shown().into(),
                move || nsh_core::t!("contacts.team.sender", address = shown()),
                move || enabled() && !self.available.with(Vec::is_empty),
            ),
            true,
        )
        .child(each(
            move || self.available.get(),
            |sender: &ComposeSender| sender.identity,
            move |item, _| {
                ui::check_menu_item(
                    move || item.with(label),
                    move || {
                        item.with(|sender| {
                            self.approved.with(|picked| picked.as_ref() == Some(sender))
                        })
                    },
                    move || {
                        if enabled() {
                            self.approved.set(Some(item.get_untracked()));
                            self.changed.set(false);
                        }
                    },
                )
            },
        ));
        view()
            .gap_1()
            .child(ui::caption(tr("compose.from")))
            .child(menu)
            .child(when(
                move || self.senders.error().is_some(),
                move || {
                    ui::retry_state("contacts.team.sender_error", move || self.senders.refetch())
                },
            ))
            .child(when(
                move || enabled() && self.available.with(Vec::is_empty),
                || ui::note(tr("contacts.team.sender_missing")),
            ))
            .child(when(self.changed, || {
                ui::inline_error(tr("contacts.team.sender_changed"))
            }))
            .child(when(self.mixed, || ui::note(tr("contacts.team.mixed"))))
            .child(
                ui::choice(
                    "contacts.team.delivery",
                    vec![
                        ui::option(Some(false), "compose.to"),
                        ui::option(Some(true), "compose.bcc"),
                    ],
                    move || self.blind.get(),
                    move |choice| self.blind.set(choice),
                )
                .disabled(move || self.busy.get()),
            )
            .child(ui::note(move || {
                nsh_core::t!(match self.blind.get() {
                    None => "contacts.team.delivery_hint",
                    Some(true) => "contacts.team.blind_hint",
                    Some(false) => "contacts.team.visible_hint",
                })
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fluxmail_proto::IdentityId;

    #[test]
    fn only_a_unique_safe_sender_is_suggested_for_the_reviewed_book() {
        let sender = |id, account| ComposeSender {
            account: AccountId::new(account),
            mailbox: 0,
            identity: IdentityId::new(id),
            address: format!("alias{id}@example.org").into(),
        };
        let personal = sender(1, 1);
        let work = sender(2, 2);
        let mixed = [personal.clone(), work.clone()];
        let owner = Source::Account(work.account);
        assert!(owner.suggested(&mixed).as_ref() == Some(&work));
        assert!(Source::Local.suggested(&mixed).is_none());
        assert!(
            Source::Mixed
                .suggested(std::slice::from_ref(&personal))
                .is_none()
        );
        assert!(owner.suggested(&[personal]).is_none());
        assert!(owner.suggested(&[work, sender(3, 2)]).is_none());
    }
}
