//! Contact group, address-book synchronization and vCard protocol operations.

use fluxmail_proto::{
    AccountId, Bytes, Command, ContactGroup, ContactId, ContactPageRequest, ContactScope,
    ContactSort, ContactSummary, Query, Response, ServerSettings,
};
use nsh_core::prelude::SharedString;

use super::{Message, Store};

/// A synced group can only refer to saved cards in its own address book.
pub(crate) fn can_join_group(person: &ContactSummary, group: &ContactGroup) -> bool {
    !person.collected
        && !group.members.contains(&person.id)
        && group
            .source
            .as_ref()
            .is_none_or(|source| person.source.as_ref() == Some(source))
}

impl Store {
    pub(crate) async fn create_contact_group(
        self,
        name: String,
        account: Option<AccountId>,
    ) -> Result<(), Message> {
        self.send(Command::AddContactGroup {
            name,
            members: Vec::new(),
            account,
        })
        .await
    }

    pub(crate) async fn rename_contact_group(
        self,
        id: ContactId,
        name: String,
    ) -> Result<(), Message> {
        self.send(Command::RenameContactGroup { id, name }).await
    }

    pub(crate) async fn delete_contact_group(self, id: ContactId) -> Result<(), Message> {
        self.send(Command::RemoveContactGroup { id }).await
    }

    pub(crate) async fn group_member_candidate(
        self,
        id: ContactId,
    ) -> Result<ContactSummary, Message> {
        self.contact_page(ContactPageRequest {
            scope: ContactScope::Ids(vec![id]),
            limit: 1,
            ..ContactPageRequest::default()
        })
        .await?
        .items
        .into_iter()
        .next()
        .ok_or(Message::NotFound)
    }

    pub(crate) async fn set_contact_group_member(
        self,
        id: ContactId,
        contact: ContactId,
        member: bool,
    ) -> Result<(), Message> {
        let command = if member {
            if self.contact(contact).await?.collected {
                return Err(Message::Label("contacts.tools.save_member_first"));
            }
            Command::AddContactGroupMembers {
                id,
                members: vec![contact],
            }
        } else {
            Command::RemoveContactGroupMembers {
                id,
                members: vec![contact],
            }
        };
        self.send(command).await
    }

    /// Puts saved contacts into a group, or takes them out of it.
    pub(crate) async fn set_contact_group_members(
        self,
        id: ContactId,
        members: Vec<ContactId>,
        member: bool,
    ) -> Result<(), Message> {
        self.send(if member {
            Command::AddContactGroupMembers { id, members }
        } else {
            Command::RemoveContactGroupMembers { id, members }
        })
        .await
    }

    pub(crate) fn has_sending_account(self) -> bool {
        self.accounts
            .with(|accounts| accounts.iter().any(|account| account.settings.is_some()))
    }

    pub(crate) async fn group_recipients(
        self,
        id: ContactId,
    ) -> Result<(String, Vec<ContactSummary>), Message> {
        let group = self
            .contact_groups()
            .await?
            .into_iter()
            .find(|group| group.id == id)
            .ok_or(Message::NotFound)?;
        let mut people = Vec::with_capacity(group.members.len());
        // Fetch the exact membership in batches, without reading photos or notes.
        for members in group.members.chunks(100) {
            let page = self
                .contact_page(ContactPageRequest {
                    scope: ContactScope::Ids(members.to_vec()),
                    sort: ContactSort::Name,
                    limit: 100,
                    ..ContactPageRequest::default()
                })
                .await?;
            if page.items.len() != members.len() {
                return Err(Message::Label("contacts.tools.group_changed"));
            }
            people.extend(page.items);
        }
        Ok((group.name, people))
    }

    pub(crate) async fn contact_sync_accounts(
        self,
    ) -> Result<Vec<(AccountId, SharedString)>, Message> {
        let accounts = self.accounts.with_untracked(|accounts| {
            accounts
                .iter()
                .map(|account| {
                    let native = matches!(
                        account.settings.as_ref(),
                        Some(
                            ServerSettings::Jmap(_)
                                | ServerSettings::Gmail(_)
                                | ServerSettings::Graph(_)
                        )
                    );
                    (
                        account.id,
                        SharedString::from(account.address.to_string()),
                        native,
                    )
                })
                .collect::<Vec<_>>()
        });
        let mut available = Vec::new();
        for (account, address, native) in accounts {
            if native || self.has_carddav(account).await? {
                available.push((account, address));
            }
        }
        Ok(available)
    }

    /// Account destinations that can hold a new synced contact group.
    pub(crate) async fn contact_group_destination(
        self,
        account: AccountId,
    ) -> Result<Option<SharedString>, Message> {
        let (address, native_groups) = self
            .accounts
            .with_untracked(|accounts| {
                accounts.iter().find(|row| row.id == account).map(|row| {
                    (
                        SharedString::from(row.address.to_string()),
                        matches!(
                            row.settings.as_ref(),
                            Some(ServerSettings::Jmap(_) | ServerSettings::Gmail(_))
                        ),
                    )
                })
            })
            .ok_or(Message::NotFound)?;
        Ok((native_groups || self.has_carddav(account).await?).then_some(address))
    }

    async fn has_carddav(self, account: AccountId) -> Result<bool, Message> {
        match self.request(Query::CardDav { account }).await? {
            Response::CardDav(settings) => Ok(settings.is_some()),
            _ => Err(Message::Internal(
                "unexpected CardDAV settings response".to_owned(),
            )),
        }
    }

    pub(crate) async fn sync_address_book(self, account: AccountId) -> Result<(), Message> {
        self.send(Command::SyncContacts { account })
            .await
            .map_err(|error| match error {
                Message::Conflict => Message::Label("contacts.tools.sync_conflict"),
                other => other,
            })
    }

    pub(crate) async fn import_contact_vcard(self, data: Bytes) -> Result<(), Message> {
        self.send(Command::ImportVcard { data }).await
    }

    /// The cards of `ids`, or of every contact when empty.
    pub(crate) async fn export_contact_vcard(self, ids: Vec<ContactId>) -> Result<Bytes, Message> {
        match self.request(Query::ExportVcard { ids }).await? {
            Response::ExportVcard(data) => Ok(data),
            _ => Err(Message::Internal(
                "unexpected vCard export response".to_owned(),
            )),
        }
    }
}
