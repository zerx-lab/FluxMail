//! What an account's server can do beyond mail, for the account pages: DKIM
//! signing, Sieve scripts, shared folders, storage limits, read receipts and
//! the mailboxes of a JMAP sign-in.
//!
//! Which of these a server has is only known by asking it, so an answer is a
//! [`ServerData`]: a page hides what is [`ServerData::Unsupported`].

use fluxmail_proto::{
    AccountId, AclEntry, AclRights, Command, CustomOAuth, DkimKeyConfig, DkimKeySource,
    DkimPublication, Event, Failure, FailureKind, IdentityId, JmapAccount, MailboxId, OutboxId,
    OutboxItem, Query, QuotaLimit, QuotaRoot, ReceiptPolicy, Response, ServerSettings,
    SharingPrincipal, SieveScript,
};
use nsh_core::prelude::*;

use super::{Message, Preferences, Store, describe};

/// What a server answered about one of its features.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ServerData<T> {
    Loading,
    Ready(T),
    /// The server does not have the feature.
    Unsupported,
    Failed(Message),
}

impl<T> From<Result<T, Failure>> for ServerData<T> {
    fn from(result: Result<T, Failure>) -> Self {
        match result {
            Ok(value) => Self::Ready(value),
            Err(failure) if failure.kind == FailureKind::Unsupported => Self::Unsupported,
            Err(failure) => Self::Failed(describe(&failure)),
        }
    }
}

/// Why the server did not take a script, and the line it stopped at.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SieveRefusal {
    pub(crate) message: Message,
    pub(crate) line: Option<usize>,
}

impl From<Message> for SieveRefusal {
    fn from(message: Message) -> Self {
        Self {
            message,
            line: None,
        }
    }
}

/// Why a person's access to a folder did not change, or not all of it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AccessRefusal {
    pub(crate) message: Message,
    /// Who has access now, where that may differ from what the page shows.
    pub(crate) now: Option<Vec<AclEntry>>,
}

impl From<Message> for AccessRefusal {
    fn from(message: Message) -> Self {
        Self { message, now: None }
    }
}

/// Why the limits of a quota root did not change.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LimitsRefusal {
    pub(crate) message: Message,
    /// The roots as they are now, when somebody else changed this one.
    pub(crate) now: Option<Vec<QuotaRoot>>,
}

impl From<Message> for LimitsRefusal {
    fn from(message: Message) -> Self {
        Self { message, now: None }
    }
}

/// Whether both roots set the same limits, however much of them is used.
fn same_limits(one: &QuotaRoot, other: &QuotaRoot) -> bool {
    let within = |one: &QuotaRoot, other: &QuotaRoot| {
        one.quotas.iter().all(|quota| {
            other
                .quotas
                .iter()
                .any(|known| (known.resource, known.limit) == (quota.resource, quota.limit))
        }) && one.others.iter().all(|quota| {
            other
                .others
                .iter()
                .any(|known| (&known.resource, known.limit) == (&quota.resource, quota.limit))
        })
    };
    within(one, other) && within(other, one)
}

/// What `entries` let `identifier` do; empty when they do not name them.
fn rights_of<'a>(entries: &'a [AclEntry], identifier: &str) -> &'a str {
    entries
        .iter()
        .find(|entry| entry.identifier == identifier)
        .map_or("", |entry| entry.rights.as_str())
}

/// The rights in `rights` that `others` lacks.
fn beyond(rights: &str, others: &str) -> String {
    rights
        .chars()
        .filter(|right| !others.contains(*right))
        .collect()
}

/// Whether both hold the same rights, in whatever order.
pub(crate) fn same_rights(one: &str, other: &str) -> bool {
    beyond(one, other).is_empty() && beyond(other, one).is_empty()
}

/// The line (from 1) a Sieve server's error names. Servers word their errors
/// freely, but name the line as `line 3`.
fn sieve_error_line(message: &str) -> Option<usize> {
    let lower = message.to_ascii_lowercase();
    let mut parts = lower.split("line");
    let mut before = parts.next()?;
    parts.find_map(|after| {
        let inside_a_word = before.ends_with(|ch: char| ch.is_ascii_alphanumeric());
        before = after;
        let digits: String = after
            .trim_start_matches([' ', ':', '#'])
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        digits
            .parse()
            .ok()
            .filter(|line| *line > 0 && !inside_a_word)
    })
}

/// An account's Sieve scripts, followed while the calling page lives.
#[derive(Clone, Copy)]
pub(crate) struct SieveList {
    store: Store,
    account: AccountId,
    scripts: Signal<ServerData<Vec<SieveScript>>>,
    /// The script last stored with warnings, and what the server said.
    warnings: Signal<Option<(String, Vec<String>)>>,
    /// Whether FluxMail can change the rules the scripts hold, once the
    /// engine said.
    rules_editable: Signal<Option<bool>>,
}

impl SieveList {
    pub(crate) fn watch(store: Store, account: AccountId) -> Self {
        let scripts = signal(ServerData::Loading);
        let warnings = signal(None);
        let rules_editable = signal(None);
        let subscription = store.subscribe_events(move |event| match event {
            Event::SieveScriptsChanged {
                account: changed,
                scripts: now,
            } if *changed == account => scripts.set(ServerData::Ready(now.clone())),
            Event::SieveWarnings {
                account: changed,
                script,
                warnings: now,
            } if *changed == account => warnings.set(Some((script.clone(), now.clone()))),
            Event::RulesChanged {
                account: changed,
                rules,
            } if *changed == account => rules_editable.set(Some(rules.editable)),
            _ => {}
        });
        cleanup(move || store.unsubscribe_event(subscription));
        let list = Self {
            store,
            account,
            scripts,
            warnings,
            rules_editable,
        };
        list.reload();
        list
    }

    async fn ask(self) -> Result<Vec<SieveScript>, Failure> {
        let account = self.account;
        self.store
            .ask(Query::SieveScripts { account }, |response| match response {
                Response::SieveScripts(scripts) => Some(scripts),
                _ => None,
            })
            .await
    }

    /// The scripts as the server has them at this moment. The list shows
    /// them too.
    pub(crate) async fn current(self) -> Result<Vec<SieveScript>, Message> {
        let scripts = self.ask().await.map_err(|failure| describe(&failure))?;
        self.scripts.try_set(ServerData::Ready(scripts.clone()));
        Ok(scripts)
    }

    /// Asks again. The store runs it: the button that asks for it goes away
    /// with the failure it stands under.
    pub(crate) fn reload(self) {
        self.scripts.set(ServerData::Loading);
        self.rules_editable.set(None);
        self.store.run_operation(async move {
            let result = self.ask().await;
            // A change can be announced while the first answer is under way.
            if self.scripts.try_get() == Some(ServerData::Loading) {
                self.scripts.set(result.into());
            }
        });
        self.store.run_operation(async move {
            let account = self.account;
            let editable = self
                .store
                .ask(Query::Rules { account }, |response| match response {
                    Response::Rules(rules) => Some(rules.editable),
                    _ => None,
                })
                .await;
            if let Ok(editable) = editable
                && self.rules_editable.try_get() == Some(None)
            {
                self.rules_editable.set(Some(editable));
            }
        });
    }

    /// Whether the scripts keep FluxMail from changing the account's rules
    /// (tracked).
    pub(crate) fn blocks_rules(self) -> bool {
        self.rules_editable.get() == Some(false)
    }

    pub(crate) fn read<T>(self, f: impl FnOnce(&ServerData<Vec<SieveScript>>) -> T) -> T {
        self.scripts.with(f)
    }

    /// The server's warnings about `script` as last stored (tracked).
    pub(crate) fn warnings(self, script: &str) -> Vec<String> {
        self.warnings.with(|known| {
            known
                .as_ref()
                .filter(|(name, _)| name == script)
                .map(|(_, warnings)| warnings.clone())
                .unwrap_or_default()
        })
    }

    /// Stores `content` as script `name`, which the server checks first.
    /// Which script runs stays as it is.
    pub(crate) async fn put(self, name: String, content: String) -> Result<(), SieveRefusal> {
        self.warnings.try_set(None);
        self.store
            .send_raw(Command::PutSieveScript {
                account: self.account,
                script: SieveScript {
                    name,
                    active: false,
                    content,
                },
            })
            .await
            .map_err(|failure| SieveRefusal {
                line: sieve_error_line(&failure.message),
                message: describe(&failure),
            })
    }

    pub(crate) async fn delete(self, name: String) -> Result<(), Message> {
        self.store
            .send(Command::DeleteSieveScript {
                account: self.account,
                name,
            })
            .await
    }

    /// Makes `name` the script the server runs.
    pub(crate) async fn start(self, name: String) -> Result<(), Message> {
        self.activate(Some(name)).await
    }

    /// Stops script `name`. The server can only stop whichever runs, so it
    /// is asked first: another one started meanwhile goes on.
    pub(crate) async fn stop(self, name: &str) -> Result<(), Message> {
        let scripts = self.current().await?;
        if scripts
            .iter()
            .any(|script| script.active && script.name == name)
        {
            self.activate(None).await?;
        }
        Ok(())
    }

    async fn activate(self, name: Option<String>) -> Result<(), Message> {
        self.store
            .send(Command::ActivateSieveScript {
                account: self.account,
                name,
            })
            .await
    }

    pub(crate) async fn rename(self, from: String, to: String) -> Result<(), Message> {
        self.store
            .send(Command::RenameSieveScript {
                account: self.account,
                from,
                to,
            })
            .await
    }
}

/// What an account does with read receipts it is asked for, followed while
/// the calling page lives.
pub(crate) fn watch_receipt_policy(
    store: Store,
    account: AccountId,
) -> ReadSignal<ServerData<ReceiptPolicy>> {
    let policy = signal(ServerData::Loading);
    let subscription = store.subscribe_events(move |event| {
        if let Event::ReceiptPolicyChanged {
            account: changed,
            policy: now,
        } = event
            && *changed == account
        {
            policy.set(ServerData::Ready(*now));
        }
    });
    cleanup(move || store.unsubscribe_event(subscription));
    spawn(async move {
        let result = store
            .ask(
                Query::ReceiptPolicy { account },
                |response| match response {
                    Response::ReceiptPolicy(policy) => Some(policy),
                    _ => None,
                },
            )
            .await;
        if policy.with_untracked(|state| *state == ServerData::Loading) {
            policy.set(result.into());
        }
    });
    policy.read_only()
}

impl Store {
    /// Asks the engine, keeping the kind of a failure: whether a server lacks
    /// a feature decides whether its page shows at all.
    async fn ask<T>(
        self,
        query: Query,
        answer: impl FnOnce(Response) -> Option<T>,
    ) -> Result<T, Failure> {
        answer(self.query_raw(query).await?).ok_or_else(|| {
            Failure::new(
                FailureKind::Internal,
                "the mail engine gave an unexpected answer",
            )
        })
    }

    /// Whether the server has what `query` asks about. One that cannot be
    /// reached may have it: its page then shows why it did not answer.
    pub(crate) async fn offers(self, query: Query) -> bool {
        !matches!(
            self.query_raw(query).await,
            Err(failure) if failure.kind == FailureKind::Unsupported
        )
    }

    /// Clears the color of each account that is removed.
    pub(crate) fn forget_colors_of_removed_accounts(self, preferences: Preferences) {
        self.subscribe_events(move |event| {
            if let Event::AccountRemoved { id } = event {
                preferences.set_account_color(*id, None);
            }
        });
    }

    /// Changes the name recipients see; the list follows the engine's event.
    pub(crate) async fn rename_account(
        self,
        id: AccountId,
        display_name: String,
    ) -> Result<(), Message> {
        self.send(Command::UpdateAccount { id, display_name }).await
    }

    pub(crate) async fn set_receipt_policy(
        self,
        account: AccountId,
        policy: ReceiptPolicy,
    ) -> Result<(), Message> {
        self.send(Command::SetReceiptPolicy { account, policy })
            .await
    }

    /// The identity's signing setup; `None` when it does not sign.
    pub(crate) async fn dkim_key(self, identity: IdentityId) -> ServerData<Option<DkimKeyConfig>> {
        self.ask(Query::DkimKey { identity }, |response| match response {
            Response::DkimKey(key) => Some(key),
            _ => None,
        })
        .await
        .into()
    }

    pub(crate) async fn set_dkim_key(
        self,
        identity: IdentityId,
        domain: String,
        selector: String,
        source: DkimKeySource,
    ) -> Result<(), Message> {
        self.send(Command::SetDkimKey {
            identity,
            domain,
            selector,
            source,
        })
        .await
    }

    pub(crate) async fn remove_dkim_key(self, identity: IdentityId) -> Result<(), Message> {
        self.send(Command::RemoveDkimKey { identity }).await
    }

    /// What DNS holds now at the name of the identity's DKIM record.
    pub(crate) async fn dkim_publication(
        self,
        identity: IdentityId,
    ) -> Result<DkimPublication, Message> {
        match self.request(Query::DkimPublication { identity }).await? {
            Response::DkimPublication(publication) => Ok(publication),
            _ => Err(Message::Internal(
                "expected what DNS holds of the DKIM record".to_owned(),
            )),
        }
    }
    /// The quota roots of an IMAP account with every limit they hold.
    pub(crate) async fn quota_roots(self, account: AccountId) -> ServerData<Vec<QuotaRoot>> {
        self.ask_quota_roots(account).await.into()
    }

    async fn ask_quota_roots(self, account: AccountId) -> Result<Vec<QuotaRoot>, Failure> {
        self.ask(Query::QuotaRoots { account }, |response| match response {
            Response::QuotaRoots(roots) => Some(roots),
            _ => None,
        })
        .await
    }

    /// Sets every limit of the quota root `seen`: one left out of `limits`
    /// is lifted. Refused when its limits are no longer those `seen`.
    pub(crate) async fn set_quota(
        self,
        account: AccountId,
        seen: QuotaRoot,
        limits: Vec<QuotaLimit>,
    ) -> Result<(), LimitsRefusal> {
        let roots = self
            .ask_quota_roots(account)
            .await
            .map_err(|failure| describe(&failure))?;
        let unchanged = roots
            .iter()
            .any(|root| root.root == seen.root && same_limits(root, &seen));
        if !unchanged {
            return Err(LimitsRefusal {
                message: Message::Label("accounts.limits.changed"),
                now: Some(roots),
            });
        }
        self.send(Command::SetQuota {
            account,
            root: seen.root,
            limits,
        })
        .await?;
        Ok(())
    }

    /// Who may do what in a folder.
    pub(crate) async fn folder_access(
        self,
        account: AccountId,
        mailbox: MailboxId,
    ) -> ServerData<Vec<AclEntry>> {
        self.ask_access(account, mailbox).await.into()
    }

    async fn ask_access(
        self,
        account: AccountId,
        mailbox: MailboxId,
    ) -> Result<Vec<AclEntry>, Failure> {
        self.ask(
            Query::MailboxAcl { account, mailbox },
            |response| match response {
                Response::MailboxAcl(entries) => Some(entries),
                _ => None,
            },
        )
        .await
    }

    /// Reads who has access again and refuses when `identifier` no longer
    /// has the rights `seen`: somebody else changed them, and the person at
    /// this page has to know before changing them too. Rights that are
    /// `wanted` already are no obstacle.
    async fn unchanged_access(
        self,
        account: AccountId,
        mailbox: MailboxId,
        identifier: &str,
        seen: &str,
        wanted: &str,
    ) -> Result<Vec<AclEntry>, AccessRefusal> {
        let entries = self
            .ask_access(account, mailbox)
            .await
            .map_err(|failure| describe(&failure))?;
        let now = rights_of(&entries, identifier);
        if same_rights(now, seen) || same_rights(now, wanted) {
            Ok(entries)
        } else {
            Err(AccessRefusal {
                message: Message::Label("accounts.sharing.changed"),
                now: Some(entries),
            })
        }
    }

    /// Which rights the server lets `identifier` have in a folder.
    pub(crate) async fn folder_access_rights(
        self,
        account: AccountId,
        mailbox: MailboxId,
        identifier: String,
    ) -> ServerData<AclRights> {
        self.ask(
            Query::MailboxAclRights {
                account,
                mailbox,
                identifier,
            },
            |response| match response {
                Response::MailboxAclRights(rights) => Some(rights),
                _ => None,
            },
        )
        .await
        .into()
    }

    /// The people and groups a server offers to share with. Only JMAP servers
    /// list them; elsewhere the person types a name.
    pub(crate) async fn sharing_principals(
        self,
        account: AccountId,
    ) -> ServerData<Vec<SharingPrincipal>> {
        self.ask(
            Query::SharingPrincipals { account },
            |response| match response {
                Response::SharingPrincipals(principals) => Some(principals),
                _ => None,
            },
        )
        .await
        .into()
    }

    /// Changes the rights of `identifier` from `seen` to `wanted`. Only the
    /// difference is sent, so that rights this app does not know stay.
    pub(crate) async fn change_folder_access(
        self,
        account: AccountId,
        mailbox: MailboxId,
        identifier: String,
        seen: String,
        wanted: String,
    ) -> Result<(), AccessRefusal> {
        let entries = self
            .unchanged_access(account, mailbox, &identifier, &seen, &wanted)
            .await?;
        let now = rights_of(&entries, &identifier);
        // Adding comes first: whoever gives up managing the folder could
        // not add anything afterwards.
        for (sign, rights) in [('+', beyond(&wanted, now)), ('-', beyond(now, &wanted))] {
            if rights.is_empty() {
                continue;
            }
            let sent = self
                .send(Command::SetMailboxAcl {
                    account,
                    mailbox,
                    identifier: identifier.clone(),
                    rights: format!("{sign}{rights}"),
                })
                .await;
            if let Err(message) = sent {
                // The first half may have been done.
                let now = self.ask_access(account, mailbox).await.ok();
                return Err(AccessRefusal { message, now });
            }
        }
        Ok(())
    }

    /// Takes `identifier`, who had the rights `seen`, off a folder's list.
    pub(crate) async fn remove_folder_access(
        self,
        account: AccountId,
        mailbox: MailboxId,
        identifier: String,
        seen: String,
    ) -> Result<(), AccessRefusal> {
        let entries = self
            .unchanged_access(account, mailbox, &identifier, &seen, "")
            .await?;
        if entries.iter().any(|entry| entry.identifier == identifier) {
            self.send(Command::DeleteMailboxAcl {
                account,
                mailbox,
                identifier,
            })
            .await?;
        }
        Ok(())
    }

    /// The server's mailbox list and, in default mode, the mailbox that
    /// this sign-in actually opened. A failed lookup is not an unbound login.
    pub(crate) async fn jmap_accounts(
        self,
        account: AccountId,
        default: bool,
    ) -> ServerData<(Vec<JmapAccount>, Option<String>)> {
        let accounts = match self
            .ask(Query::JmapAccounts { account }, |response| match response {
                Response::JmapAccounts(accounts) => Some(accounts),
                _ => None,
            })
            .await
        {
            Ok(accounts) => accounts,
            Err(failure) => return Err(failure).into(),
        };
        let opened = if default {
            match self.jmap_opened_account(account).await {
                Ok(opened) => opened,
                Err(message) => return ServerData::Failed(message),
            }
        } else {
            None
        };
        ServerData::Ready((accounts, opened))
    }

    pub(crate) async fn jmap_opened_account(
        self,
        account: AccountId,
    ) -> Result<Option<String>, Message> {
        match self.query_raw(Query::JmapOpenedAccount { account }).await {
            Ok(Response::JmapOpenedAccount(opened)) => Ok(opened),
            _ => Err(Message::Label("accounts.mailboxes.binding_failed")),
        }
    }

    /// The messages the server holds for a JMAP account whose mailbox is no
    /// longer available: opening another one loses sight of them.
    pub(crate) async fn stranded_outgoing(
        self,
        account: AccountId,
    ) -> Result<Vec<OutboxItem>, Message> {
        match self.request(Query::StrandedOutgoing { account }).await? {
            Response::Outbox(items) => Ok(items),
            _ => Err(Message::Internal("expected outbox entries".to_owned())),
        }
    }

    /// Opens another mailbox of a JMAP sign-in, dropping the messages
    /// `abandon` of [`stranded_outgoing`](Self::stranded_outgoing). The
    /// engine wants the password or token again where the sign-in takes one,
    /// and none after a browser sign-in.
    pub(crate) async fn open_mailbox(
        self,
        id: AccountId,
        settings: ServerSettings,
        secret: Option<String>,
        abandon: Vec<OutboxId>,
    ) -> Result<(), Message> {
        self.send(Command::OpenMailbox {
            id,
            settings,
            secret,
            abandon,
        })
        .await
    }

    /// What the sign-in server at `issuer` says about itself, without the
    /// app's registration there.
    pub(crate) async fn discover_oauth(self, issuer: String) -> Result<CustomOAuth, Message> {
        match self.request(Query::DiscoverOAuth { issuer }).await? {
            Response::DiscoverOAuth(server) => Ok(server),
            _ => Err(Message::Internal(
                "expected the sign-in server's description".to_owned(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_a_server_names_is_found_in_its_own_wording() {
        for (message, line) in [
            (
                "main script: line 3: error: unknown command 'fileout'",
                Some(3),
            ),
            ("Line 12: syntax error", Some(12)),
            ("unexpected token at line 7, column 2", Some(7)),
            ("the server is offline 5 minutes", None),
            ("line 0: nothing", None),
            ("script too large", None),
        ] {
            assert_eq!(sieve_error_line(message), line, "{message}");
        }
    }

    #[test]
    fn only_a_missing_feature_is_unsupported() {
        let answer = |kind| ServerData::<()>::from(Err(Failure::new(kind, "no")));
        assert_eq!(answer(FailureKind::Unsupported), ServerData::Unsupported);
        assert!(matches!(
            answer(FailureKind::PermissionDenied),
            ServerData::Failed(Message::Denied(_))
        ));
    }
}
