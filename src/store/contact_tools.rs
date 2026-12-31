//! Contact group, address-book synchronization and vCard protocol operations.

use fluxmail_proto::{
    AccountId, Bytes, Command, ContactGroup, ContactGroupReview, ContactId, ContactImport,
    ContactImportReview, ContactPageRequest, ContactRosterReview, ContactRosterRow, ContactScope,
    ContactSort, ContactSummary, Query, Response, ServerSettings,
};
use nsh_core::prelude::SharedString;

use super::{Message, Store};

/// A synced group can only refer to saved cards in its own address book.
pub(crate) fn fits_group(person: &ContactSummary, group: &ContactGroup) -> bool {
    !person.collected
        && group.source.as_ref().is_none_or(|source| {
            person.source.as_ref() == Some(source)
                && group.book.is_some()
                && person.book == group.book
        })
}

/// Whether `person` fits `group` and is not in it yet.
pub(crate) fn can_join_group(person: &ContactSummary, group: &ContactGroup) -> bool {
    fits_group(person, group) && !group.members.contains(&person.id)
}

impl Store {
    pub(crate) async fn review_contact_group(
        self,
        id: ContactId,
        scope: ContactScope,
    ) -> Result<ContactGroupReview, Message> {
        match self
            .request(Query::ContactGroupReview { id, scope })
            .await?
        {
            Response::ContactGroupReview(review) if !review.version.0.is_empty() => Ok(review),
            _ => Err(Message::Internal(
                "expected a group membership review".into(),
            )),
        }
    }

    pub(crate) async fn apply_contact_group_review(
        self,
        id: ContactId,
        scope: ContactScope,
        expected: Bytes,
        add: Vec<ContactId>,
        remove: Vec<ContactId>,
    ) -> Result<(), Message> {
        self.send(Command::ApplyContactGroupReview {
            id,
            scope,
            expected,
            add,
            remove,
        })
        .await
    }

    pub(crate) async fn group_from_selection(
        self,
        name: String,
        people: Vec<ContactSummary>,
    ) -> Result<(), Message> {
        self.send(Command::CreateContactGroupChecked { name, people })
            .await
            .map_err(|error| match error {
                Message::Conflict | Message::NotFound => {
                    Message::Label("contacts.team.group_changed")
                }
                Message::Invalid(_) => Message::Label("contacts.team.group_name"),
                other => other,
            })
    }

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
        let people = self.contact_summaries(&group.members).await?;
        if people.len() != group.members.len() {
            return Err(Message::Label("contacts.tools.group_changed"));
        }
        Ok((group.name, people))
    }

    /// The contacts of `ids` that still exist, fetched in batches without
    /// reading photos or notes.
    pub(crate) async fn contact_summaries(
        self,
        ids: &[ContactId],
    ) -> Result<Vec<ContactSummary>, Message> {
        let mut people = Vec::with_capacity(ids.len());
        for ids in ids.chunks(100) {
            let page = self
                .contact_page(ContactPageRequest {
                    scope: ContactScope::Ids(ids.to_vec()),
                    sort: ContactSort::Name,
                    limit: 100,
                    ..ContactPageRequest::default()
                })
                .await?;
            people.extend(page.items);
        }
        Ok(people)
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

    pub(crate) async fn review_contact_roster(
        self,
        rows: Vec<ContactRosterRow>,
    ) -> Result<ContactRosterReview, Message> {
        let count = rows.len();
        match self.request(Query::ContactRosterReview { rows }).await? {
            Response::ContactRosterReview(report)
                if report.outcomes.len() == count && !report.version.0.is_empty() =>
            {
                Ok(report)
            }
            _ => Err(Message::Internal(
                "expected a complete roster review".into(),
            )),
        }
    }

    pub(crate) async fn import_contact_roster(
        self,
        rows: Vec<ContactRosterRow>,
        expected: Bytes,
        fill_empty: bool,
        replace_rows: Vec<usize>,
    ) -> Result<(), Message> {
        self.send(Command::ImportContactRoster {
            rows,
            expected,
            fill_empty,
            replace_rows,
        })
        .await
    }

    pub(crate) async fn review_contact_vcard(
        self,
        data: Bytes,
    ) -> Result<ContactImportReview, Message> {
        match self.request(Query::VcardImportReview { data }).await {
            Ok(Response::VcardImportReview(review)) => Ok(review),
            Ok(_) => Err(Message::Internal("expected vCard import review".to_owned())),
            Err(Message::Conflict) => Err(Message::Label("book.import.conflict")),
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn import_contact_vcard(
        self,
        data: Bytes,
        expected: Bytes,
        replace_existing: bool,
    ) -> Result<(), Message> {
        self.send(Command::ImportVcardChecked {
            data,
            expected,
            replace_existing,
        })
        .await
        .map_err(|error| match error {
            Message::Conflict => Message::Label("book.import.changed"),
            other => other,
        })
    }

    /// Says what an import did: its dialog is closed by then.
    pub(super) fn contact_roster_imported(self, report: ContactImport) {
        let summary = if report == ContactImport::default() {
            nsh_core::t!("contacts.team.roster_unchanged")
        } else {
            nsh_core::t!(
                "contacts.team.roster_done",
                added = report.added,
                updated = report.updated
            )
        };
        self.notifications.done(summary);
    }

    pub(super) fn contacts_imported(self, report: ContactImport) {
        self.notifications
            .done(if report == ContactImport::default() {
                nsh_core::t!("contacts.tools.import_unchanged")
            } else {
                nsh_core::t!(
                    "contacts.tools.imported",
                    added = report.added,
                    updated = report.updated
                )
            });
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
