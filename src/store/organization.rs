//! On-device reminders about mail leaving the selected organization's
//! domains. Domain data belongs to one mailbox, including all its identities.
//! No address book lookup, DNS lookup, or implicit trust in a sender's domain.

use std::collections::BTreeSet;

use fluxmail_proto::{Account, AccountId, Draft, EmailAddress, ServerSettings};
use nsh_core::storage::Storage;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Message, Store};

const KEY: &str = "fluxmail.organization_domains";
const MAX_DOMAINS: usize = 64;
const PREVIEW_DOMAINS: usize = 3;

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Domains(BTreeSet<String>);

/// Accept only names that can actually appear in an outgoing mailbox.
/// Use the same ASCII form as the mail engine for the entire domain.
fn domain_key(name: &str) -> Option<String> {
    if !name
        .chars()
        .all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '.'))
    {
        return None;
    }
    let name = idna::domain_to_ascii_strict(name).ok()?;
    EmailAddress::parse(&format!("a@{name}")).ok()?;
    let (_, last) = name.rsplit_once('.')?;
    (!last.bytes().all(|ch| ch.is_ascii_digit())).then_some(name)
}

impl Domains {
    pub(crate) fn parse(typed: &str) -> Result<Self, Message> {
        let mut domains = BTreeSet::new();
        for part in typed
            .split([',', ';', '，', '；', '\n', '\r'])
            .map(str::trim)
        {
            if part.is_empty() {
                continue;
            }
            let Some(domain) = domain_key(part) else {
                return Err(Message::Label("office.domains.invalid"));
            };
            domains.insert(domain);
            if domains.len() > MAX_DOMAINS {
                return Err(Message::Label("office.domains.many"));
            }
        }
        if domains.is_empty() {
            return Err(Message::Label("office.domains.empty"));
        }
        Ok(Self(domains))
    }

    pub(crate) fn entered(&self) -> String {
        self.0.iter().cloned().collect::<Vec<_>>().join(", ")
    }

    pub(crate) fn count(&self) -> usize {
        self.0.len()
    }

    /// An empty list is an explicit opt-out. A malformed address can never
    /// be classified as internal, even if it ends with a familiar domain.
    pub(crate) fn external(&self, address: &str) -> bool {
        !self.0.is_empty()
            && recipient_domain(address).is_none_or(|domain| !self.0.contains(&domain))
    }
}

fn recipient_domain(address: &str) -> Option<String> {
    let email = EmailAddress::parse(address).ok()?;
    domain_key(email.as_str().split_once('@')?.1)
}

/// Whose list this is. Editing an IMAP or POP3 server's host, port, security
/// or username still opens the same address's mail, so only the address tells
/// such accounts apart; a delegated Graph or JMAP mailbox has its own list.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Owner(AccountId, String);

impl Owner {
    fn of(account: &Account) -> Self {
        let mailbox = match account.settings {
            Some(ServerSettings::Imap(_) | ServerSettings::Pop3(_)) => {
                format!("server:{:x}", Sha256::digest(account.address.as_str()))
            }
            _ => account.mailbox_fingerprint(),
        };
        Self(account.id, mailbox)
    }

    fn present(&self, accounts: &[Account]) -> bool {
        accounts
            .iter()
            .any(|account| account.id == self.0 && Self::of(account) == *self)
    }
}

/// What was checked, before a confirmation dialog or an async send. Also
/// record the mailbox while reminders are off so a newly enabled reminder
/// or a switch of delegated mailbox cannot be missed.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct RecipientPolicy {
    mailbox: Owner,
    pub(crate) domains: Domains,
}

/// The visible domains help distinguish a supplier from the wrong customer.
/// Blind recipient addresses and domains never enter a review summary.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ExternalRecipients {
    pub(crate) visible: usize,
    pub(crate) blind: usize,
    pub(crate) domains: Vec<String>,
}

impl RecipientPolicy {
    pub(crate) fn review<'a>(
        &self,
        visible: impl Iterator<Item = &'a str>,
        blind: impl Iterator<Item = &'a str>,
    ) -> Option<ExternalRecipients> {
        if self.domains.0.is_empty() {
            return None;
        }
        let mut result = ExternalRecipients::default();
        for address in visible {
            let domain = recipient_domain(address);
            if domain
                .as_ref()
                .is_some_and(|key| self.domains.0.contains(key))
            {
                continue;
            }
            result.visible += 1;
            if result.domains.len() < PREVIEW_DOMAINS
                && let Some(domain) = domain
                && !result.domains.contains(&domain)
            {
                result.domains.push(domain);
            }
        }
        result.blind = blind
            .filter(|address| self.domains.external(address))
            .count();
        (result.visible + result.blind > 0).then_some(result)
    }

    pub(crate) fn review_draft(&self, draft: &Draft) -> Option<ExternalRecipients> {
        self.review(
            draft.to.iter().chain(&draft.cc).map(|p| p.address.as_str()),
            draft.bcc.iter().map(|p| p.address.as_str()),
        )
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Book(Vec<(Owner, Domains)>);

impl Book {
    pub(super) fn load() -> Self {
        Storage::get_item(KEY)
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default()
    }

    fn save(&self) -> Result<(), Message> {
        let failure = Message::Label("office.domains.failed");
        let json = serde_json::to_string(self).map_err(|_| failure.clone())?;
        Storage::set_item(KEY, json).map_err(|_| failure)
    }

    fn policy(&self, account: &Account) -> RecipientPolicy {
        let mailbox = Owner::of(account);
        let domains = self
            .0
            .iter()
            .find(|(owner, _)| *owner == mailbox)
            .map(|(_, domains)| domains.clone())
            .unwrap_or_default();
        RecipientPolicy { mailbox, domains }
    }

    fn update(&mut self, before: &RecipientPolicy, domains: Domains) {
        self.0.retain(|(owner, _)| *owner != before.mailbox);
        if domains.count() > 0 {
            self.0.push((before.mailbox.clone(), domains));
        }
    }
}

impl Store {
    pub(crate) fn recipient_policy(self, id: AccountId) -> Option<RecipientPolicy> {
        self.accounts.with(|accounts| {
            let account = accounts
                .iter()
                .find(|a| a.id == id && a.settings.is_some())?;
            Some(self.organization_domains.with(|book| book.policy(account)))
        })
    }

    pub(crate) fn check_recipient_policy(
        self,
        id: AccountId,
        reviewed: &RecipientPolicy,
    ) -> Result<(), Message> {
        if self.recipient_policy(id).as_ref() != Some(reviewed) {
            return Err(Message::Label("office.domains.changed"));
        }
        Ok(())
    }

    pub(crate) fn set_organization_domains(
        self,
        id: AccountId,
        before: &RecipientPolicy,
        domains: Domains,
    ) -> Result<(), Message> {
        self.check_recipient_policy(id, before)?;
        let mut next = self.organization_domains.get_untracked();
        next.update(before, domains);
        next.save()?;
        self.organization_domains.set(next);
        Ok(())
    }

    pub(super) fn prune_organization_domains(self) {
        let mut next = self.organization_domains.get_untracked();
        let before = next.0.len();
        self.accounts.with_untracked(|accounts| {
            next.0.retain(|(key, _)| key.present(accounts));
        });
        if next.0.len() != before {
            if let Err(error) = next.save() {
                self.report("notifications.preferences", error);
            }
            self.organization_domains.set(next);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fluxmail_proto::{
        Auth, Correspondent, Endpoint, GraphSettings, ImapSettings, Pop3Retention, Pop3Settings,
        Security,
    };

    fn account(id: i64, delegated: &str) -> Account {
        Account {
            id: AccountId::new(id),
            display_name: "Office".into(),
            address: EmailAddress::parse("person@example.org").unwrap(),
            settings: Some(ServerSettings::Graph(GraphSettings {
                mailbox: Some(EmailAddress::parse(delegated).unwrap()),
            })),
            sync_interval_secs: None,
        }
    }

    #[test]
    fn internal_domains_are_exact_complete_mail_domains_with_an_ascii_idn_key() {
        let domains = Domains::parse(
            " Example.Org； Support.EXAMPLE.org, example.org\n例子.公司，xn--fsqu00a.xn--55qx5d ",
        )
        .unwrap();
        assert_eq!(domains.count(), 3);
        for address in [
            "a+sales@EXAMPLE.ORG",
            "b@support.example.org",
            "人@例子.公司",
            "b@xn--fsqu00a.xn--55qx5d",
        ] {
            assert!(!domains.external(address), "{address}");
        }
        for address in [
            "b@dept.example.org",
            "b@notexample.org",
            "b@example.org.evil.net",
            "b@exаmple.org",
            "b@outside.org@example.org",
            "b@outside.org <b@example.org>",
        ] {
            assert!(domains.external(address), "{address}");
        }
        assert!(!Domains::default().external("customer@example.net"));
    }

    #[test]
    fn invalid_domain_lists_are_rejected_as_a_whole() {
        for raw in [
            "",
            " , ；",
            ".example.org",
            "example.org.",
            "localhost",
            "1.2.3.4",
            "*.example.org",
            "@example.org",
            "support@example.org",
            "example.org:25",
            "example.org/abc",
            "https://example.org",
            "example.org,bad..domain",
            "bank\u{200b}.example.org",
            "examp-le.org example.org",
            "example.-org",
        ] {
            assert!(Domains::parse(raw).is_err(), "{raw:?}");
        }
        assert!(Domains::parse(&format!("{}.org", "a".repeat(64))).is_err());
        let raw = (0..=MAX_DOMAINS)
            .map(|n| format!("d{n}.org"))
            .collect::<Vec<_>>()
            .join(",");
        assert!(Domains::parse(&raw).is_err());
    }

    #[test]
    fn changing_a_delegated_mailbox_or_account_does_not_inherit_domain_approval() {
        let first = account(8, "sales@example.org");
        let second = account(8, "legal@example.org");
        let third = account(9, "sales@example.org");
        let mut book = Book::default();
        let off = book.policy(&first);
        book.update(&off, Domains::parse("example.org").unwrap());
        let json = serde_json::to_string(&book).unwrap();
        assert!(!json.contains("person@") && !json.contains("sales@"));
        let mut restored: Book = serde_json::from_str(&json).unwrap();
        let on = restored.policy(&first);
        assert!(on != off);
        assert_eq!(on.domains.count(), 1);
        assert!(on.mailbox.present(std::slice::from_ref(&first)));
        for changed in [second, third] {
            assert_eq!(restored.policy(&changed).domains.count(), 0);
            assert!(!on.mailbox.present(&[changed]));
        }
        restored.update(&on, Domains::default());
        assert!(restored.0.is_empty());
    }

    #[test]
    fn editing_a_mail_server_keeps_its_domain_list() {
        let endpoint = |host: &str, port, security| Endpoint {
            host: host.into(),
            port,
            security,
        };
        let server = |incoming: Endpoint, username: &str| Account {
            settings: Some(ServerSettings::Imap(ImapSettings {
                incoming,
                outgoing: endpoint("smtp.example.org", 465, Security::Tls),
                username: username.into(),
                auth: Auth::Password,
                sieve: None,
            })),
            ..account(8, "sales@example.org")
        };
        let before = server(
            endpoint("mail.example.org", 143, Security::StartTls),
            "person",
        );
        let mut book = Book::default();
        let off = book.policy(&before);
        book.update(&off, Domains::parse("example.org").unwrap());
        // A restart reads the list before it learns how the server is set now.
        let restored: Book = serde_json::from_str(&serde_json::to_string(&book).unwrap()).unwrap();
        let on = restored.policy(&before);
        let secured = server(endpoint("mail.example.org", 993, Security::Tls), "person");
        let renamed = server(
            endpoint("imap.example.net", 993, Security::Tls),
            "person@example.org",
        );
        let downloading = Account {
            settings: Some(ServerSettings::Pop3(Pop3Settings {
                incoming: endpoint("pop.example.org", 995, Security::Tls),
                outgoing: endpoint("smtp.example.org", 465, Security::Tls),
                username: "person".into(),
                auth: Auth::Password,
                retention: Pop3Retention::Keep,
                sieve: None,
            })),
            ..account(8, "sales@example.org")
        };
        for edited in [secured, renamed, downloading] {
            assert!(on.mailbox.present(std::slice::from_ref(&edited)));
            assert!(restored.policy(&edited) == on);
        }
        let other = Account {
            address: EmailAddress::parse("other@example.org").unwrap(),
            ..before
        };
        assert!(!on.mailbox.present(std::slice::from_ref(&other)));
        assert_eq!(restored.policy(&other).domains.count(), 0);
    }

    #[test]
    fn review_summarizes_visible_destinations_and_only_counts_blind_copies() {
        let sender = account(1, "sales@example.org");
        let mut policy = Book::default().policy(&sender);
        let mut draft = crate::nav::new_draft(fluxmail_proto::ComposeId(1), sender.id);
        let person = |address: &str| Correspondent {
            name: Some("CEO <ceo@example.org>".into()),
            address: address.into(),
        };
        draft.to = vec![person("a@example.org"), person("b@vendor.org")];
        draft.cc = vec![person("c@Vendor.org"), person("d@client.org")];
        draft.bcc = vec![person("e@private.org"), person("f@example.org")];
        assert!(policy.review_draft(&draft).is_none());
        policy.domains = Domains::parse("example.org").unwrap();
        let review = policy.review_draft(&draft).unwrap();
        assert_eq!((review.visible, review.blind), (3, 1));
        assert_eq!(review.domains, ["vendor.org", "client.org"]);
        draft.to.clear();
        draft.cc.clear();
        let review = policy.review_draft(&draft).unwrap();
        assert_eq!((review.visible, review.blind), (0, 1));
        assert!(review.domains.is_empty());
    }
}
