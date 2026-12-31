//! The account tools and the other ways to sign in, headless, over an engine
//! that answers as a mail server with these features would.

use std::{
    cell::{Cell, RefCell},
    future::ready,
    rc::Rc,
    time::Duration,
};

use fluxmail_proto::{
    AclEntry, AclRights, Auth, CustomOAuth, DkimAlgorithm, DkimKeyConfig, DkimKeySource,
    DkimPublication, Endpoint, Identity, IdentityId, ImapSettings, JmapAccount, JmapSettings,
    KeywordHue, Mailbox, MailboxId, MailboxRole, OAuthProvider, OtherQuota, OutboxId, OutboxItem,
    OutboxKind, OutboxState, PrincipalKind, Quota, QuotaLimit, QuotaResource, QuotaRoot,
    ReceiptPolicy, RuleHost, RuleSet, Security, ServerSettings, SharingPrincipal, SieveScript,
    SignaturePosition,
};
use nsh_core::{
    JsonValue, Size,
    element::desktop::window as app_window,
    platform::{Idiom, Os},
};
use nsh_engine::{EngineConfig, Root};
use nsh_testing::{DialogAnswer, Headless};

use super::*;
use crate::{
    backend::Backend,
    nav::{AddStep, Nav},
    pages, ui,
};

const TOOLS: &str = "role:button[Advanced]";
const ALERT: &str = "role:alert";
const BACK: &str = "role:button[Back]";
const REAUTHORIZE: &str = "role:button[Reauthorize]";
const USE_CODE: &str = "role:button[Sign in on another device]";
const GONE: Duration = Duration::from_secs(5);
const ACCOUNT: AccountId = AccountId::new(1);

/// A mail server's features, and what the app asked of them.
#[derive(Default)]
struct Server {
    /// Without any of the features the tools are for.
    bare: Cell<bool>,
    /// Refuses the next command.
    refuses: Cell<bool>,
    /// Refuses the next command of this kind: `run`, `rename` or `delete`.
    refuses_to: Cell<Option<&'static str>>,
    /// Has not told its folders yet.
    folderless: Cell<bool>,
    /// Only Team still has server history.
    more_history: Cell<bool>,
    /// Fails to list whom to share with.
    nameless: Cell<bool>,
    /// Fails to list the sending identities once.
    unidentified: Cell<bool>,
    /// Lists nobody to share with.
    lonely: Cell<bool>,
    subscribers: RefCell<Vec<Sender<Event>>>,
    accounts: RefCell<Vec<Account>>,
    scripts: RefCell<Vec<SieveScript>>,
    people: RefCell<Vec<AclEntry>>,
    limits: RefCell<Vec<QuotaLimit>>,
    key: RefCell<Option<DkimKeyConfig>>,
    receipts: Cell<ReceiptPolicy>,
    provider: RefCell<Option<OAuthProvider>>,
    codes: Cell<u32>,
    /// Unsent messages and queued changes of the mailbox open now.
    queued: Cell<u32>,
    /// The server holds a message of the mailbox that is gone.
    strands: Cell<bool>,
    /// The actual mailbox behind this login's server-default mode.
    opened: Cell<Option<&'static str>>,
    fail_opened: Cell<bool>,
    /// How often DNS was asked for the DKIM record.
    lookups: Cell<u32>,
    /// While set, sign-in servers, history reads and removals of someone's
    /// access answer only once the sender is dropped.
    holding: Cell<bool>,
    held: RefCell<Vec<Sender<()>>>,
    log: RefCell<Vec<String>>,
}

thread_local! {
    static SERVER: RefCell<Rc<Server>> = RefCell::default();
}

fn server() -> Rc<Server> {
    SERVER.with(|server| Rc::clone(&server.borrow()))
}

fn address() -> EmailAddress {
    EmailAddress::parse("ann@example.net").unwrap()
}

fn imap(auth: Auth) -> ServerSettings {
    let endpoint = |host: &str, port| Endpoint {
        host: host.to_owned(),
        port,
        security: Security::Tls,
    };
    ServerSettings::Imap(ImapSettings {
        incoming: endpoint("imap.example.net", 993),
        outgoing: endpoint("smtp.example.net", 465),
        username: address().to_string(),
        auth,
        sieve: None,
    })
}

fn jmap(mailbox: Option<&str>) -> ServerSettings {
    ServerSettings::Jmap(JmapSettings {
        session_url: "https://jmap.example.net/session".to_owned(),
        username: address().to_string(),
        auth: Auth::Token,
        account_id: mailbox.map(str::to_owned),
    })
}

fn organization() -> CustomOAuth {
    CustomOAuth {
        issuer: Some("https://login.example.net".to_owned()),
        authorization_endpoint: "https://login.example.net/authorize".to_owned(),
        token_endpoint: "https://login.example.net/token".to_owned(),
        revocation_endpoint: None,
        device_authorization_endpoint: None,
        userinfo_endpoint: None,
        client_id: String::new(),
        client_secret: None,
        scopes: Vec::new(),
        sasl: Default::default(),
        client_auth: Default::default(),
        registration_endpoint: None,
        auth_methods_supported: Vec::new(),
        initial_access_token: None,
        private_key: None,
        private_key_id: None,
    }
}

impl Server {
    fn publish(&self, event: &Event) {
        self.subscribers
            .borrow_mut()
            .retain(|subscriber| subscriber.try_send(event.clone()).is_ok());
    }

    fn add(&self, settings: Option<ServerSettings>) -> Account {
        let account = Account {
            id: ACCOUNT,
            display_name: String::new(),
            address: address(),
            settings,
            sync_interval_secs: None,
        };
        self.accounts.borrow_mut().push(account.clone());
        account
    }

    fn update(&self, change: impl FnOnce(&mut Account)) {
        let account = {
            let mut accounts = self.accounts.borrow_mut();
            change(&mut accounts[0]);
            accounts[0].clone()
        };
        self.publish(&Event::AccountUpdated(account));
    }

    /// Ends the sign-in under way as the provider would.
    fn answer_sign_in(&self, approved: bool) {
        let Some(provider) = self.provider.take() else {
            return;
        };
        self.publish(&if approved {
            Event::AuthorizationCompleted {
                account: ACCOUNT,
                provider,
            }
        } else {
            Event::AuthorizationFailed {
                account: ACCOUNT,
                failure: Failure::new(FailureKind::Unauthenticated, "declined"),
            }
        });
    }

    fn scripts_changed(&self) {
        self.publish(&Event::SieveScriptsChanged {
            account: ACCOUNT,
            scripts: self.scripts.borrow().clone(),
        });
        self.publish(&Event::RulesChanged {
            account: ACCOUNT,
            rules: self.rules(),
        });
    }

    /// Rules can be changed unless the script that runs says more than they
    /// can, whatever its first line claims.
    fn rules(&self) -> RuleSet {
        RuleSet {
            host: RuleHost::Sieve,
            rules: Vec::new(),
            editable: self
                .scripts
                .borrow()
                .iter()
                .all(|script| !script.active || script.content == "# FluxMail rules\n"),
        }
    }

    fn mailboxes(&self) -> Vec<Mailbox> {
        if self.accounts.borrow().is_empty() || self.folderless.get() {
            return Vec::new();
        }
        [
            (1, "Inbox", MailboxRole::Inbox),
            (2, "Team", MailboxRole::Other),
        ]
        .into_iter()
        .map(|(id, name, role)| Mailbox {
            id: MailboxId::new(id),
            account: ACCOUNT,
            path: vec![name.to_owned()],
            role,
            total: 0,
            unread: 0,
            size: None,
            subscribed: true,
            selectable: true,
            color: None,
            has_older: self.more_history.get() && id == 2,
            shared: false,
            rights: None,
        })
        .collect()
    }

    /// The one quota root. Like a real server, it names only what is
    /// limited.
    fn quota_root(&self) -> QuotaRoot {
        let limits = self.limits.borrow();
        let quotas = limits.iter().map(|limit| Quota {
            root: String::new(),
            resource: limit.resource,
            used: match limit.resource {
                QuotaResource::Storage => 5 * 1024 * 1024,
                _ => 12,
            },
            limit: Some(limit.limit),
        });
        QuotaRoot {
            root: String::new(),
            quotas: quotas.collect(),
            others: vec![OtherQuota {
                resource: "X-FILES".to_owned(),
                used: 4,
                limit: 70,
            }],
        }
    }

    /// What people at other apps change. Nothing tells this one.
    fn changed_elsewhere(&self, what: &str) {
        match what {
            "others-share" => {
                for entry in self.people.borrow_mut().iter_mut() {
                    if entry.identifier == "bob" {
                        entry.rights = "lrswite0".to_owned();
                    }
                }
            }
            "others-write" => {
                self.scripts.borrow_mut()[0].content = "discard;".to_owned();
            }
            "others-unnamed" => self.people.borrow_mut().push(AclEntry {
                identifier: "zoe".to_owned(),
                rights: String::new(),
                others: vec!["mayRename".to_owned(), "x:pin".to_owned()],
            }),
            "others-limit" => {
                self.limits.replace(vec![
                    QuotaLimit {
                        resource: QuotaResource::Storage,
                        limit: 40 * 1024 * 1024,
                    },
                    QuotaLimit {
                        resource: QuotaResource::Messages,
                        limit: 900,
                    },
                ]);
            }
            _ => {
                self.activate(None);
                self.scripts.borrow_mut().push(SieveScript {
                    name: "theirs".to_owned(),
                    active: true,
                    content: "fileinto \"x\";".to_owned(),
                });
            }
        }
    }

    fn activate(&self, name: Option<&str>) {
        for script in self.scripts.borrow_mut().iter_mut() {
            script.active = Some(script.name.as_str()) == name;
        }
    }

    fn removal_impact(&self, account: AccountId) -> fluxmail_proto::AccountRemovalImpact {
        fluxmail_proto::AccountRemovalImpact {
            account,
            local: Default::default(),
            unsent: 0,
            server_held: u64::from(self.strands.get()),
            returned: 0,
            unconfirmed: 0,
            unfinished: 0,
            operations: u64::from(self.queued.get()),
            private_keys: 0,
            signing_keys: u64::from(self.key.borrow().is_some()),
            local_rules: false,
            version: fluxmail_proto::Bytes(vec![1, 2, 3]),
        }
    }

    fn queued_ids(&self) -> Vec<OutboxId> {
        (1..=self.queued.get())
            .map(|id| OutboxId::new(i64::from(id)))
            .collect()
    }

    fn query(&self, query: Query) -> Result<Response, Failure> {
        let lacks = || Err(Failure::new(FailureKind::Unsupported, "not offered"));
        let is_jmap = matches!(
            self.accounts.borrow().first().map(|a| &a.settings),
            Some(Some(ServerSettings::Jmap(_)))
        );
        let is_gone = matches!(
            self.accounts.borrow().first().map(|a| &a.settings),
            Some(Some(ServerSettings::Jmap(jmap))) if jmap.account_id.as_deref() == Some("gone")
        );
        Ok(match query {
            Query::Accounts => Response::Accounts(self.accounts.borrow().clone()),
            Query::AccountRemovalImpact(id) => {
                Response::AccountRemovalImpact(self.removal_impact(id))
            }
            Query::OutgoingServerChange {
                account: ACCOUNT, ..
            } => Response::OutgoingServerChange(self.queued_ids()),
            Query::Mailboxes => Response::Mailboxes(self.mailboxes()),
            Query::SyncStates => Response::SyncStates(Vec::new()),
            Query::Outbox => Response::Outbox(Vec::new()),
            Query::SenderLogos => Response::SenderLogos(Vec::new()),
            Query::SiteIcons => Response::SiteIcons(Vec::new()),
            Query::Tags => Response::Tags(Vec::new()),
            Query::SavedSearches => Response::SavedSearches(Vec::new()),
            Query::ReplyReminders => Response::ReplyReminders(Vec::new()),
            Query::PendingOperations => Response::PendingOperations(Vec::new()),
            Query::SenderPolicies => Response::SenderPolicies(Default::default()),
            Query::ScreenedSenders => Response::ScreenedSenders(Vec::new()),
            Query::Keys => Response::Keys(Vec::new()),
            Query::LocalMailCoverage(fluxmail_proto::SearchScope::Account(ACCOUNT)) => {
                Response::LocalMailCoverage(fluxmail_proto::LocalMailCoverage {
                    last_sync: Some(1_800_000_000),
                    messages: if self.more_history.get() { 7 } else { 57 },
                    originals: 2,
                    indexed: 4,
                    incomplete_folders: u64::from(self.more_history.get()),
                    ..Default::default()
                })
            }
            Query::LocalMailCoverage(_) => Response::LocalMailCoverage(Default::default()),
            Query::ServerSettings { .. } => Response::ServerSettings(vec![imap(Auth::Password)]),
            Query::Identities if self.unidentified.replace(false) => {
                return Err(Failure::new(FailureKind::Internal, "cannot list"));
            }
            Query::Identities => Response::Identities(vec![Identity {
                id: IdentityId::new(1),
                account: ACCOUNT,
                name: String::new(),
                address: address(),
                reply_to: None,
                signature: String::new(),
                signature_html: None,
                is_default: true,
                remote_id: None,
                signature_position: SignaturePosition::Below,
            }]),
            Query::ReceiptPolicy { .. } => Response::ReceiptPolicy(self.receipts.get()),
            Query::DkimKey { .. } => Response::DkimKey(self.key.borrow().clone()),
            Query::DkimPublication { .. } => {
                self.lookups.set(self.lookups.get() + 1);
                Response::DkimPublication(match self.lookups.get() {
                    1 => DkimPublication::Missing,
                    2 => DkimPublication::Different,
                    3 => return Err(Failure::new(FailureKind::RateLimited, "no answer")),
                    _ => DkimPublication::Published,
                })
            }
            Query::DiscoverOAuth { issuer } => {
                self.log.borrow_mut().push(format!("discover {issuer}"));
                if issuer != "https://login.example.net" {
                    return Err(Failure::new(FailureKind::NotFound, "no metadata"));
                }
                Response::DiscoverOAuth(organization())
            }
            _ if self.bare.get() => return lacks(),
            Query::SieveScripts { .. } if is_gone => {
                return Err(Failure::new(FailureKind::MailboxUnavailable, "gone"));
            }
            Query::SieveScripts { .. } => Response::SieveScripts(self.scripts.borrow().clone()),
            Query::Rules { .. } => Response::Rules(self.rules()),
            Query::MailboxAcl { .. } => Response::MailboxAcl(self.people.borrow().clone()),
            Query::MailboxAclRights { .. } => Response::MailboxAclRights(AclRights {
                required: String::new(),
                optional: ["l", "r", "s", "w", "i", "p", "k", "x", "te", "a", "0"]
                    .map(str::to_owned)
                    .to_vec(),
            }),
            Query::Quota { .. } => Response::Quota(self.quota_root().quotas),
            Query::QuotaRoots { .. } => Response::QuotaRoots(vec![self.quota_root()]),
            Query::SharingPrincipals { .. } if is_jmap && self.nameless.get() => {
                return Err(Failure::new(FailureKind::Unavailable, "no answer"));
            }
            Query::SharingPrincipals { .. } if is_jmap && self.lonely.get() => {
                Response::SharingPrincipals(Vec::new())
            }
            Query::SharingPrincipals { .. } if is_jmap => {
                Response::SharingPrincipals(vec![SharingPrincipal {
                    id: "p7".to_owned(),
                    kind: PrincipalKind::Individual,
                    name: "Grace".to_owned(),
                    email: Some("grace@example.net".to_owned()),
                }])
            }
            Query::StrandedOutgoing { .. } if is_gone && self.strands.get() => {
                Response::Outbox(vec![OutboxItem {
                    id: OutboxId::new(7),
                    compose: fluxmail_proto::ComposeId(1),
                    account: ACCOUNT,
                    kind: OutboxKind::Send,
                    subject: "Quarterly report".to_owned(),
                    to: Vec::new(),
                    queued_at: 0,
                    state: OutboxState::Queued,
                    undo: None,
                    scheduled: None,
                    accepted: false,
                    partial: false,
                    invitation_reply: None,
                    undelivered: Vec::new(),
                }])
            }
            Query::StrandedOutgoing { .. } => Response::Outbox(Vec::new()),
            Query::JmapOpenedAccount { account: ACCOUNT } if is_jmap => {
                if self.fail_opened.take() {
                    return Err(Failure::new(
                        FailureKind::Internal,
                        "failed to read https://jmap.example.net/session",
                    ));
                }
                Response::JmapOpenedAccount(self.opened.get().map(str::to_owned))
            }
            Query::JmapAccounts { .. } if is_jmap => Response::JmapAccounts(vec![
                JmapAccount {
                    id: "own".to_owned(),
                    name: "Ann".to_owned(),
                    is_personal: true,
                    is_read_only: false,
                },
                JmapAccount {
                    id: "team".to_owned(),
                    name: "Support".to_owned(),
                    is_personal: false,
                    is_read_only: true,
                },
            ]),
            _ => return lacks(),
        })
    }

    fn execute(&self, command: Command) -> Result<(), Failure> {
        if self.refuses.take() {
            return Err(Failure::new(FailureKind::PermissionDenied, "refused"));
        }
        let kind = match &command {
            Command::ActivateSieveScript { name: Some(_), .. } => Some("run"),
            Command::RenameSieveScript { .. } => Some("rename"),
            Command::DeleteSieveScript { .. } => Some("delete"),
            _ => None,
        };
        if kind.is_some() && kind == self.refuses_to.get() {
            self.refuses_to.set(None);
            return Err(Failure::new(FailureKind::PermissionDenied, "refused"));
        }
        let log = |entry: String| self.log.borrow_mut().push(entry);
        match command {
            Command::AddAccount(_) => {
                let account = self.add(None);
                self.publish(&Event::AccountAdded(account));
            }
            Command::UpdateAccount { display_name, .. } => {
                log(format!("name {display_name}"));
                self.update(|account| account.display_name = display_name);
            }
            Command::OpenMailbox {
                id,
                settings,
                secret,
                abandon,
            } => {
                if self.strands.get() && abandon != [OutboxId::new(7)] {
                    return Err(Failure::new(
                        FailureKind::MailboxInUse { waiting: 1 },
                        "in use",
                    ));
                }
                return self.execute(Command::ConfigureAccount {
                    id,
                    settings,
                    secret,
                });
            }
            Command::ConfigureAccountChecked {
                id: ACCOUNT,
                previous,
                settings,
                expected,
                ..
            } => {
                if expected != self.queued_ids()
                    || self
                        .accounts
                        .borrow()
                        .first()
                        .and_then(|a| a.settings.as_ref())
                        != Some(previous.as_ref())
                {
                    return Err(Failure::new(FailureKind::Conflict, "different queue"));
                }
                log(format!("reviewed {} items", expected.len()));
                self.update(|account| account.settings = Some(settings));
            }
            Command::ConfigureAccount {
                settings, secret, ..
            } => {
                if secret.as_deref() == Some("wrong") {
                    return Err(Failure::new(FailureKind::Unauthenticated, "refused"));
                }
                let mailbox = match &settings {
                    ServerSettings::Jmap(jmap) => jmap.account_id.clone(),
                    _ => None,
                };
                if self.queued.get() > 0 {
                    return Err(Failure::new(
                        FailureKind::MailboxInUse {
                            waiting: self.queued.get(),
                        },
                        "in use",
                    ));
                }
                log(match settings.auth() {
                    Auth::OAuth2(OAuthProvider::Custom(custom)) => {
                        format!("configure client {} secret {secret:?}", custom.client_id)
                    }
                    _ => format!("configure mailbox {mailbox:?} secret {secret:?}"),
                });
                self.update(|account| account.settings = Some(settings));
            }
            Command::FetchOlder { mailbox, count } => {
                log(format!("history {} {count}", mailbox.get()));
                self.more_history.set(false);
                self.publish(&Event::MailboxesChanged {
                    account: ACCOUNT,
                    mailboxes: self.mailboxes(),
                });
            }
            Command::RemoveAccountChecked { id, expected }
                if self.removal_impact(id) != expected =>
            {
                return Err(Failure::new(FailureKind::Conflict, "new local work"));
            }
            Command::RemoveAccount { id } | Command::RemoveAccountChecked { id, .. } => {
                log("remove account".to_owned());
                self.accounts.borrow_mut().clear();
                self.provider.take();
                self.publish(&Event::AccountRemoved { id });
            }
            Command::Authorize { provider, .. } => {
                self.provider.replace(Some(provider.clone()));
                self.publish(&Event::AuthorizationRequested {
                    account: ACCOUNT,
                    provider,
                    url: "https://login.example.net/page".to_owned(),
                });
            }
            Command::AuthorizeWithDeviceCode { provider, .. } => {
                self.provider.replace(Some(provider.clone()));
                self.codes.set(self.codes.get() + 1);
                // The first code is already over when it arrives.
                let first = self.codes.get() == 1;
                self.publish(&Event::DeviceCodeIssued {
                    account: ACCOUNT,
                    provider,
                    user_code: format!("CODE-{}", self.codes.get()),
                    verification_uri: "https://login.example.net/device".to_owned(),
                    expires_at: if first { 0 } else { 32_503_680_000 },
                });
            }
            Command::CancelAuthorization { .. } => {
                log("cancel sign-in".to_owned());
                self.provider.take();
            }
            Command::CompleteAuthorization { redirect_url, .. } => {
                if !redirect_url.contains("code=") {
                    return Err(Failure::new(FailureKind::InvalidInput, "no code"));
                }
                self.answer_sign_in(true);
            }
            Command::SetReceiptPolicy { account, policy } => {
                self.receipts.set(policy);
                self.publish(&Event::ReceiptPolicyChanged { account, policy });
            }
            Command::PutSieveScript { mut script, .. } => {
                if script.content.contains("bogus") {
                    return Err(Failure::new(
                        FailureKind::PermissionDenied,
                        "line 1: unknown command",
                    ));
                }
                log(format!("put {} {}", script.name, script.content));
                let name = script.name.clone();
                let active = script.active;
                {
                    let mut scripts = self.scripts.borrow_mut();
                    // Storing a script does not stop it.
                    script.active = scripts
                        .iter()
                        .any(|known| known.name == name && known.active);
                    scripts.retain(|known| known.name != name);
                    scripts.push(script);
                }
                if active {
                    self.activate(Some(&name));
                }
                self.scripts_changed();
                self.publish(&Event::SieveWarnings {
                    account: ACCOUNT,
                    script: name,
                    warnings: vec!["keep is implied".to_owned()],
                });
            }
            Command::ActivateSieveScript { name, .. } => {
                log(format!("run {name:?}"));
                self.activate(name.as_deref());
                self.scripts_changed();
            }
            Command::RenameSieveScript { from, to, .. } => {
                log(format!("rename {from} {to}"));
                for script in self.scripts.borrow_mut().iter_mut() {
                    if script.name == from {
                        script.name.clone_from(&to);
                    }
                }
                self.scripts_changed();
            }
            Command::DeleteSieveScript { name, .. } => {
                let runs = |script: &SieveScript| script.active && script.name == name;
                if self.scripts.borrow().iter().any(runs) {
                    return Err(Failure::new(FailureKind::PermissionDenied, "it runs"));
                }
                log(format!("delete {name}"));
                self.scripts
                    .borrow_mut()
                    .retain(|script| script.name != name);
                self.scripts_changed();
            }
            Command::SetMailboxAcl {
                mailbox,
                identifier,
                rights,
                ..
            } => {
                log(format!("share {} {identifier} {rights}", mailbox.get()));
                let mut people = self.people.borrow_mut();
                let had = people
                    .iter()
                    .find(|entry| entry.identifier == identifier)
                    .map_or_else(String::new, |entry| entry.rights.clone());
                let rights = if let Some(more) = rights.strip_prefix('+') {
                    had + more
                } else if let Some(less) = rights.strip_prefix('-') {
                    had.chars().filter(|right| !less.contains(*right)).collect()
                } else {
                    rights
                };
                let others = people
                    .iter()
                    .find(|entry| entry.identifier == identifier)
                    .map_or_else(Vec::new, |entry| entry.others.clone());
                people.retain(|entry| entry.identifier != identifier);
                people.push(AclEntry {
                    identifier,
                    rights,
                    others,
                });
            }
            Command::DeleteMailboxAcl { identifier, .. } => {
                log(format!("unshare {identifier}"));
                self.people
                    .borrow_mut()
                    .retain(|entry| entry.identifier != identifier);
            }
            Command::SetQuota { limits, .. } => {
                log(format!(
                    "limits {:?}",
                    limits.iter().map(|limit| limit.limit).collect::<Vec<_>>()
                ));
                self.limits.replace(limits);
            }
            Command::SetDkimKey {
                identity,
                domain,
                selector,
                source,
            } => {
                let algorithm = match source {
                    DkimKeySource::Generate(algorithm) => algorithm,
                    DkimKeySource::Import { private_key } => {
                        log(format!("import {private_key}"));
                        DkimAlgorithm::Rsa
                    }
                };
                self.key.replace(Some(DkimKeyConfig {
                    identity,
                    record_name: format!("{selector}._domainkey.{domain}"),
                    record_value: format!("v=DKIM1; k={algorithm:?}"),
                    domain,
                    selector,
                    algorithm,
                }));
            }
            Command::RemoveDkimKey { .. } => {
                log("remove key".to_owned());
                self.key.take();
            }
            Command::HoldDownloads { hold, .. } => log(format!("hold downloads {hold}")),
            _ => {}
        }
        Ok(())
    }
}

struct Connection(Rc<Server>);

impl Backend for Connection {
    fn request(&self, query: Query) -> BoxFuture<Result<Response, Failure>> {
        let held = self.0.holding.get()
            && matches!(
                query,
                Query::DiscoverOAuth { .. } | Query::AccountRemovalImpact(_)
            );
        let answer = self.0.query(query);
        if !held {
            return Box::pin(ready(answer));
        }
        let (sender, released) = async_channel::bounded::<()>(1);
        self.0.held.borrow_mut().push(sender);
        Box::pin(async move {
            released.recv().await.ok();
            answer
        })
    }

    fn send(&self, command: Command) -> BoxFuture<Result<(), Failure>> {
        if self.0.holding.get()
            && let Command::FetchOlder { mailbox, count } = &command
        {
            self.0
                .log
                .borrow_mut()
                .push(format!("waiting for history {} {count}", mailbox.get()));
            let (sender, released) = async_channel::bounded::<()>(1);
            self.0.held.borrow_mut().push(sender);
            return Box::pin(async move {
                released.recv().await.ok();
                Err(Failure::new(FailureKind::Unavailable, "history timed out"))
            });
        }
        let held = self.0.holding.get()
            && matches!(
                command,
                Command::DeleteMailboxAcl { .. } | Command::HoldDownloads { hold: false, .. }
            );
        let answer = self.0.execute(command);
        if !held {
            return Box::pin(ready(answer));
        }
        let (sender, released) = async_channel::bounded::<()>(1);
        self.0.held.borrow_mut().push(sender);
        Box::pin(async move {
            released.recv().await.ok();
            answer
        })
    }

    fn subscribe(&self) -> Receiver<Event> {
        let (sender, events) = async_channel::unbounded();
        self.0.subscribers.borrow_mut().push(sender);
        events
    }
}

fn open() -> BoxFuture<Result<SharedBackend, Failure>> {
    let backend: SharedBackend = Rc::new(Connection(server()));
    Box::pin(ready(Ok(backend)))
}

fn app() -> impl IntoElement {
    let store = Store::start(open);
    let prefs = Preferences::load();
    let nav = Nav::new();
    provide_context(store);
    provide_context(prefs);
    provide_context(nav);
    provide_context(crate::extensions::Extensions::new());
    ui::appearance::apply(prefs);
    store.forget_colors_of_removed_accounts(prefs);
    on_host_event("approve", |_| server().answer_sign_in(true));
    on_host_event("decline", |_| server().answer_sign_in(false));
    on_host_event("refuse", |_| server().refuses.set(true));
    on_host_event("opened-team", |_| server().opened.set(Some("team")));
    on_host_event("opened-gone", |_| {
        server().opened.set(Some("private-delegate-id"))
    });
    on_host_event("opened-failed", |_| server().fail_opened.set(true));
    on_host_event("other-mailbox", |_| {
        server().update(|account| account.settings = Some(jmap(Some("team"))));
    });
    on_host_event("queue", |count| {
        let count = count.as_u64().and_then(|count| count.try_into().ok());
        server().queued.set(count.unwrap());
    });
    on_host_event("hold", |_| server().holding.set(true));
    // The mailbox list asks for the same folder again and then for that
    // of a second account while the first request is still on the wire.
    on_host_event("other-history", move |_| {
        let mut account = store.accounts().into_iter().next().unwrap();
        account.id = AccountId::new(2);
        account.address = EmailAddress::parse("ben@example.net").unwrap();
        let mut folder = store.managed_folder(MailboxId::new(2)).unwrap();
        folder.id = MailboxId::new(3);
        folder.account = account.id;
        store.apply(Event::AccountAdded(account));
        store.apply(Event::MailboxesChanged {
            account: folder.account,
            mailboxes: vec![folder],
        });
        for id in [2, 3] {
            store.fetch_older(MailboxId::new(id), 50, |_| {});
        }
    });
    on_host_event("release", |_| {
        server().holding.set(false);
        server().held.take();
    });
    let residency = Residency::start(store, prefs, nav);
    on_host_event("show", move |_| residency.show());
    for (event, kind) in [
        ("refuse-run", "run"),
        ("refuse-rename", "rename"),
        ("refuse-delete", "delete"),
    ] {
        on_host_event(event, move |_| server().refuses_to.set(Some(kind)));
    }
    for event in [
        "others-share",
        "others-write",
        "others-unnamed",
        "others-limit",
        "others-run",
    ] {
        on_host_event(event, move |_| server().changed_elsewhere(event));
    }
    on_host_event("names", |_| server().nameless.set(false));
    on_host_event("nobody", |_| server().lonely.set(true));
    on_host_event("folders", |_| {
        let server = server();
        server.folderless.set(false);
        server.publish(&Event::MailboxesChanged {
            account: ACCOUNT,
            mailboxes: server.mailboxes(),
        });
    });
    on_host_event("move", |_| {
        let server = server();
        server.bare.set(false);
        server.update(|account| {
            if let Some(ServerSettings::Imap(imap)) = &mut account.settings {
                imap.incoming.host = "new.example.net".to_owned();
            }
        });
    });
    let log = signal(Vec::<String>::new());
    on_host_event("log", move |_| log.set(server().log.borrow().clone()));
    app_window()
        .id("main")
        .attributes(ui::appearance::window_attributes(prefs))
        .on_close_press(move |reason| residency.close_main_window(reason))
        .content(move || {
            residency.bind_main_window(crate::current_window());
            content(store, prefs, nav, log)
        })
}

fn content(
    store: Store,
    prefs: Preferences,
    nav: Nav,
    log: Signal<Vec<String>>,
) -> impl IntoElement {
    view()
        .flex_1()
        .child(dynamic(move || {
            view().children(log.get().into_iter().map(text).collect::<Vec<_>>())
        }))
        .child(text(move || {
            format!("color {:?}", prefs.account_color(ACCOUNT))
        }))
        .child(
            ui::button(ui::Variant::Outline, "Start adding")
                .on_press(move || nav.open_add_account(AddStep::Choose)),
        )
        .child(scroll().flex_1().child(pages::accounts_settings_surface()))
        .child(pages::add_account_dialog())
        .child(ui::notification_layer(store.notifications(), None))
}

#[component]
fn NoAccount() -> impl IntoElement {
    app()
}

#[component]
fn FullServer() -> impl IntoElement {
    let server = server();
    server.add(Some(imap(Auth::Password)));
    server.scripts.replace(vec![SieveScript {
        name: "vendor".to_owned(),
        active: true,
        content: "keep;".to_owned(),
    }]);
    server.people.replace(vec![
        AclEntry {
            identifier: "bob".to_owned(),
            rights: "lr0".to_owned(),
            others: Vec::new(),
        },
        AclEntry {
            identifier: address().to_string(),
            rights: "lrswipkxtea".to_owned(),
            others: Vec::new(),
        },
        AclEntry {
            identifier: "-eve".to_owned(),
            rights: "r".to_owned(),
            others: Vec::new(),
        },
    ]);
    server.limits.replace(vec![QuotaLimit {
        resource: QuotaResource::Storage,
        limit: 10 * 1024 * 1024,
    }]);
    app()
}

#[component]
fn BareServer() -> impl IntoElement {
    server().bare.set(true);
    server().add(Some(imap(Auth::Password)));
    app()
}

#[component]
fn JmapServer() -> impl IntoElement {
    server().add(Some(jmap(None)));
    app()
}

#[component]
fn JmapServerOnTeam() -> impl IntoElement {
    server().add(Some(jmap(Some("team"))));
    app()
}

#[component]
fn JmapServerWithoutTheMailbox() -> impl IntoElement {
    server().add(Some(jmap(Some("gone"))));
    app()
}

#[component]
fn JmapServerWithStrandedMail() -> impl IntoElement {
    server().strands.set(true);
    server().add(Some(jmap(Some("gone"))));
    app()
}

#[component]
fn UnidentifiedServer() -> impl IntoElement {
    server().unidentified.set(true);
    server().add(Some(imap(Auth::Password)));
    app()
}

#[component]
fn NamelessServer() -> impl IntoElement {
    server().nameless.set(true);
    server().add(Some(jmap(None)));
    app()
}

#[component]
fn HistoryServer() -> impl IntoElement {
    server().more_history.set(true);
    server().add(Some(imap(Auth::Password)));
    app()
}

#[component]
fn FolderlessServer() -> impl IntoElement {
    server().folderless.set(true);
    server().add(Some(imap(Auth::Password)));
    app()
}

#[component]
fn OAuthServer() -> impl IntoElement {
    server().add(Some(imap(Auth::OAuth2(OAuthProvider::Microsoft))));
    app()
}

type Outcome = Result<(), String>;

fn start(root: Root, desktop: bool) -> Headless {
    let mut config = EngineConfig::new(root.translations(crate::i18n::translations()));
    if desktop {
        config.viewport = Size::new(px(1200.0), px(850.0));
        config.environment.os = Os::MacOs;
        config.environment.idiom = Idiom::Desktop;
    } else {
        config.environment.os = Os::Android;
        config.environment.idiom = Idiom::Phone;
    }
    Headless::start(config).unwrap()
}

fn send(app: &mut Headless, event: &str) -> Outcome {
    app.send_host_event(event, JsonValue::Null)
}

fn logged(app: &mut Headless, entry: &str) -> Outcome {
    send(app, "log")?;
    app.wait_for(entry)
}

fn answer(app: &mut Headless, button: &'static str) {
    app.on_dialog(move |_| DialogAnswer::Press(button.to_owned()));
}

/// Picks a tool from the desktops' menu.
fn open_tool(app: &mut Headless, name: &str) -> Outcome {
    pick(app, &format!("role:menuitem[{name}]"))
}

/// Picks a tool from the list of phones and tablets.
fn tap_tool(app: &mut Headless, name: &str) -> Outcome {
    pick(app, &format!("role:button[{name}]"))
}

fn pick(app: &mut Headless, tool: &str) -> Outcome {
    app.wait_for(TOOLS)?;
    app.press(TOOLS)?;
    app.wait_for(tool)?;
    app.press(tool)
}

fn same<T: PartialEq + std::fmt::Debug>(found: T, wanted: T) -> Outcome {
    if found == wanted {
        Ok(())
    } else {
        Err(format!("found {found:?}, wanted {wanted:?}"))
    }
}

fn absent(app: &mut Headless, selector: &str) -> Outcome {
    match app.screen().count(selector)? {
        0 => Ok(()),
        count => Err(format!("`{selector}` shows {count} times")),
    }
}

fn retype(app: &mut Headless, field: &str, text: &str) -> Outcome {
    app.clear(field)?;
    app.type_text(field, text)
}

#[test]
fn local_counts_and_older_mail_follow_the_chosen_folder() -> Outcome {
    for desktop in [true, false] {
        let mut app = start(Root::of::<HistoryServer>(), desktop);
        let open = if desktop {
            "role:button[Local mail and sync history]"
        } else {
            "role:button[Local mail and sync history for ann@example.net]"
        };
        app.wait_for(open)?;
        app.press(open)?;
        app.wait_for("text:/Last successful sync/")?;
        app.wait_for("text:/Local copies in this scope: 7/")?;
        let fetch = "role:button[Load up to 50 older messages from Team]";
        app.wait_for(fetch)?;
        absent(
            &mut app,
            "role:button[Load up to 50 older messages from Inbox]",
        )?;
        app.press(fetch)?;
        app.wait_for("text:/Local copies in this scope: 57/")?;
        app.wait_for_gone(fetch, GONE)?;
        app.wait_for("text:/No folders reported older mail/")?;
        app.press_key("escape")?;
        app.wait_for_gone("text:/Last successful sync/", GONE)?;
        logged(&mut app, "history 2 50")?;
    }
    Ok(())
}

#[test]
fn a_history_read_survives_reopening_and_can_be_retried_after_timeout() -> Outcome {
    const OPEN: &str = "role:button[Local mail and sync history]";
    const FETCH: &str = "role:button[Load up to 50 older messages from Team]";
    let mut app = start(Root::of::<HistoryServer>(), true);
    app.wait_for(OPEN)?;
    send(&mut app, "hold")?;
    app.press(OPEN)?;
    app.wait_for(FETCH)?;
    app.press(FETCH)?;
    app.wait_until("waiting for the server", GONE, |s| {
        s.enabled(FETCH) == Ok(false)
    })?;
    app.press_key("escape")?;
    app.wait_for_gone(FETCH, GONE)?;
    app.press(OPEN)?;
    app.wait_for(FETCH)?;
    same(app.screen().enabled(FETCH)?, false)?;
    app.press_key("escape")?;
    app.wait_for_gone(FETCH, GONE)?;
    send(&mut app, "release")?;
    app.wait_for("Couldn’t download older messages")?;
    app.wait_for("ann@example.net · Team")?;
    app.press("role:button[Dismiss notification]")?;
    app.press(OPEN)?;
    app.wait_for(FETCH)?;
    same(app.screen().enabled(FETCH)?, true)?;
    app.press(FETCH)?;
    app.wait_for("text:/Local copies in this scope: 57/")?;
    app.wait_for_gone(FETCH, GONE)
}

#[test]
fn a_pending_history_read_blocks_duplicates_but_not_another_account() -> Outcome {
    const OPEN: &str = "role:button[Local mail and sync history for ann@example.net]";
    const FETCH: &str = "role:button[Load up to 50 older messages from Team]";
    let mut app = start(Root::of::<HistoryServer>(), false);
    app.wait_for(OPEN)?;
    send(&mut app, "hold")?;
    app.press(OPEN)?;
    app.wait_for(FETCH)?;
    app.press(FETCH)?;
    app.press_key("escape")?;
    app.wait_for_gone(FETCH, GONE)?;
    logged(&mut app, "waiting for history 2 50")?;
    send(&mut app, "other-history")?;
    app.wait_for("role:button[Local mail and sync history for ben@example.net]")?;
    logged(&mut app, "waiting for history 3 50")?;
    same(times(&mut app, "waiting for history 2 50")?, 1)?;
    send(&mut app, "release")?;
    app.wait_for("ann@example.net · Team")
}

#[test]
fn identities_that_could_not_be_listed_are_asked_for_again() -> Outcome {
    let mut app = start(Root::of::<UnidentifiedServer>(), true);
    open_tool(&mut app, "Mail signing (DKIM)")?;
    app.wait_for("Couldn’t load identities")?;
    app.press("role:button[Try again]")?;
    app.wait_for_gone("Couldn’t load identities", GONE)?;
    app.wait_for_gone("Loading identities…", GONE)
}

#[test]
fn a_server_without_the_features_offers_only_signing() -> Outcome {
    for (desktop, role) in [(true, "menuitem"), (false, "button")] {
        let mut app = start(Root::of::<BareServer>(), desktop);
        app.wait_for(TOOLS)?;
        app.press(TOOLS)?;
        app.wait_for(&format!("role:{role}[Mail signing (DKIM)]"))?;
        app.wait_for_gone("Checking what this server offers…", GONE)?;
        for hidden in [
            "Filter scripts",
            "Folder sharing",
            "Storage limits",
            "Mailbox to open",
        ] {
            absent(&mut app, &format!("role:{role}[{hidden}]"))?;
        }
    }
    Ok(())
}

#[test]
fn features_are_asked_again_once_folders_arrive_or_the_server_changes() -> Outcome {
    const SHARING: &str = "role:menuitem[Folder sharing]";
    const LATER: &str = "Folder sharing shows once this account’s folders have loaded.";
    let mut app = start(Root::of::<FolderlessServer>(), true);
    app.wait_for(TOOLS)?;
    app.press(TOOLS)?;
    app.wait_for(LATER)?;
    app.wait_for("role:menuitem[Filter scripts]")?;
    absent(&mut app, SHARING)?;
    send(&mut app, "folders")?;
    app.wait_for(SHARING)?;
    absent(&mut app, LATER)?;

    let mut app = start(Root::of::<BareServer>(), true);
    app.wait_for(TOOLS)?;
    app.press(TOOLS)?;
    app.wait_for("role:menuitem[Mail signing (DKIM)]")?;
    app.wait_for_gone("Checking what this server offers…", GONE)?;
    absent(&mut app, SHARING)?;
    send(&mut app, "move")?;
    app.wait_for(SHARING)?;
    app.wait_for("role:menuitem[Filter scripts]")?;
    app.wait_for("role:menuitem[Storage limits]")
}

const NAME: &str = "label:Script name";
const SOURCE: &str = "id:sieve-editor >> label:Script";
const SAVE: &str = "role:button[Check and save]";
const DELETE: &str = "role:button[Delete script]";
const RUN: &str = "role:switch[Run this script]";
const BLOCKS_RULES: &str = "Rules and auto-replies can’t be edited while this script runs.";

/// How often the server was asked for `entry`.
fn times(app: &mut Headless, entry: &str) -> Result<usize, String> {
    logged(app, entry)?;
    app.screen().count(entry)
}

fn open_script(app: &mut Headless, row: &str) -> Outcome {
    let row = format!("role:button[{row}]");
    app.wait_for(&row)?;
    app.press(&row)?;
    app.wait_for(SAVE)
}

#[test]
fn a_script_the_server_would_not_start_is_tried_again_from_there() -> Outcome {
    let mut app = start(Root::of::<FullServer>(), true);
    open_tool(&mut app, "Filter scripts")?;
    open_script(&mut app, "New script")?;
    app.type_text(NAME, "mine")?;
    app.type_text(SOURCE, "stop;")?;
    app.press(RUN)?;
    send(&mut app, "refuse-run")?;
    app.press(SAVE)?;
    app.wait_for("The script’s text is saved.")?;
    app.wait_for("The script couldn’t be started.")?;
    app.wait_for(DELETE)?;
    app.press(SAVE)?;
    app.wait_for("role:button[mine · Running]")?;
    same(times(&mut app, "put mine stop;")?, 1)
}

#[test]
fn a_failed_rename_tells_what_was_done_before_it() -> Outcome {
    let mut app = start(Root::of::<FullServer>(), true);
    open_tool(&mut app, "Filter scripts")?;
    open_script(&mut app, "vendor · Running")?;
    retype(&mut app, NAME, "own")?;
    retype(&mut app, SOURCE, "stop;")?;
    app.press(RUN)?;
    send(&mut app, "refuse-rename")?;
    app.press(SAVE)?;
    app.wait_for("The script’s text is saved.")?;
    app.wait_for("The script is stopped.")?;
    app.wait_for("The script couldn’t be renamed.")?;
    app.press(SAVE)?;
    app.wait_for("role:button[own]")?;
    same(times(&mut app, "put vendor stop;")?, 1)?;
    same(times(&mut app, "run None")?, 1)
}

#[test]
fn a_script_changed_elsewhere_is_loaded_or_overwritten_as_chosen() -> Outcome {
    const CHANGED: &str = "This script was changed elsewhere since you opened it.";
    for (button, stored) in [
        ("role:button[Load the server’s version]", false),
        ("role:button[Overwrite with mine]", true),
    ] {
        let mut app = start(Root::of::<FullServer>(), true);
        open_tool(&mut app, "Filter scripts")?;
        open_script(&mut app, "vendor · Running")?;
        retype(&mut app, SOURCE, "stop;")?;
        send(&mut app, "others-write")?;
        app.press(SAVE)?;
        app.wait_for(CHANGED)?;
        send(&mut app, "log")?;
        absent(&mut app, "put vendor stop;")?;
        app.press(button)?;
        if stored {
            app.wait_for("role:button[New script]")?;
            logged(&mut app, "put vendor stop;")?;
        } else {
            app.wait_for_gone(CHANGED, GONE)?;
            app.wait_for(SAVE)?;
            same(app.screen().input_text(SOURCE)?, Some("discard;"))?;
        }
    }
    Ok(())
}

#[test]
fn stopping_a_script_leaves_the_one_started_elsewhere_running() -> Outcome {
    let mut app = start(Root::of::<FullServer>(), true);
    open_tool(&mut app, "Filter scripts")?;
    open_script(&mut app, "vendor · Running")?;
    app.press(RUN)?;
    send(&mut app, "others-run")?;
    app.press(SAVE)?;
    app.wait_for("role:button[theirs · Running]")?;
    send(&mut app, "log")?;
    absent(&mut app, "run None")
}

#[test]
fn starting_a_script_asks_before_it_stops_one_started_elsewhere() -> Outcome {
    let mut app = start(Root::of::<FullServer>(), true);
    open_tool(&mut app, "Filter scripts")?;
    open_script(&mut app, "New script")?;
    app.type_text(NAME, "mine")?;
    app.type_text(SOURCE, "stop;")?;
    app.press(RUN)?;
    send(&mut app, "others-run")?;
    app.press(SAVE)?;
    app.wait_for("Which script runs was changed elsewhere since you opened this one.")?;
    send(&mut app, "log")?;
    absent(&mut app, "put mine stop;")?;
    app.press("role:button[Overwrite with mine]")?;
    app.wait_for("role:button[mine · Running]")
}

#[test]
fn a_running_script_that_cannot_be_deleted_runs_on() -> Outcome {
    let mut app = start(Root::of::<FullServer>(), true);
    open_tool(&mut app, "Filter scripts")?;
    open_script(&mut app, "vendor · Running")?;
    send(&mut app, "refuse-delete")?;
    answer(&mut app, "Delete script");
    app.press(DELETE)?;
    app.wait_for("The script couldn’t be deleted. It is running again.")?;
    app.press(BACK)?;
    app.wait_for("role:button[vendor · Running]")?;
    open_script(&mut app, "vendor · Running")?;
    app.press(DELETE)?;
    app.wait_for("No scripts yet.")
}

#[test]
fn a_script_that_only_begins_like_fluxmails_blocks_the_rules() -> Outcome {
    let mut app = start(Root::of::<FullServer>(), true);
    open_tool(&mut app, "Filter scripts")?;
    open_script(&mut app, "vendor · Running")?;
    retype(&mut app, SOURCE, "# FluxMail rules\n")?;
    app.press(SAVE)?;
    app.wait_for("role:button[New script]")?;
    absent(&mut app, BLOCKS_RULES)?;
    open_script(&mut app, "vendor · Running")?;
    retype(&mut app, SOURCE, "# FluxMail rules\nstop;")?;
    app.press(SAVE)?;
    app.wait_for(BLOCKS_RULES)
}

#[test]
fn a_script_is_checked_stored_renamed_and_deleted() -> Outcome {
    let mut app = start(Root::of::<FullServer>(), true);
    open_tool(&mut app, "Filter scripts")?;
    app.wait_for("role:button[vendor · Running]")?;
    app.wait_for(BLOCKS_RULES)?;

    app.press("role:button[New script]")?;
    app.wait_for(SAVE)?;
    app.press(SAVE)?;
    app.wait_for("Give the script a name.")?;
    app.type_text(NAME, "vendor")?;
    app.press(SAVE)?;
    app.wait_for("Another script already has this name.")?;
    retype(&mut app, NAME, "mine")?;
    app.type_text(SOURCE, "bogus;")?;
    app.press(SAVE)?;
    app.wait_for("The server stopped at line 1. Nothing was saved.")?;
    retype(&mut app, SOURCE, "stop;")?;
    app.press("role:switch[Run this script]")?;
    app.press(SAVE)?;
    app.wait_for("role:button[mine · Running]")?;
    app.wait_for("role:button[vendor]")?;
    app.wait_for("Saved. The server warns:\nkeep is implied")?;
    logged(&mut app, "put mine stop;")?;

    app.press("role:button[mine · Running]")?;
    app.wait_for(SAVE)?;
    retype(&mut app, NAME, "own")?;
    app.press("role:switch[Run this script]")?;
    app.press(SAVE)?;
    app.wait_for("role:button[own]")?;
    logged(&mut app, "run None")?;
    logged(&mut app, "rename mine own")?;

    app.press("role:button[own]")?;
    app.wait_for(DELETE)?;
    answer(&mut app, "Cancel");
    app.press(DELETE)?;
    app.wait_for(DELETE)?;
    answer(&mut app, "Delete script");
    app.press(DELETE)?;
    app.wait_for_gone("role:button[own]", GONE)?;
    app.wait_for("role:button[vendor]")?;
    logged(&mut app, "delete own")
}

#[test]
fn an_unsaved_script_is_only_left_once_agreed() -> Outcome {
    let mut app = start(Root::of::<FullServer>(), false);
    tap_tool(&mut app, "Filter scripts")?;
    app.wait_for("role:button[New script]")?;
    app.press("role:button[New script]")?;
    app.wait_for("label:Script name")?;
    app.type_text("label:Script name", "draft")?;
    answer(&mut app, "Cancel");
    app.press(BACK)?;
    same(app.screen().input_text("label:Script name")?, Some("draft"))?;
    answer(&mut app, "Discard changes");
    app.press(BACK)?;
    app.wait_for("role:button[New script]")
}

#[test]
fn a_folder_is_shared_changed_and_taken_back() -> Outcome {
    const SHARE: &str = "role:button[Share]";
    let mut app = start(Root::of::<FullServer>(), true);
    open_tool(&mut app, "Folder sharing")?;
    app.wait_for("role:button[bob · Can view]")?;
    app.wait_for("role:button[eve · Blocked]")?;

    app.press("role:button[Folder: Inbox]")?;
    app.press("role:menuitemradio[Team]")?;
    app.wait_for("role:button[Folder: Team]")?;
    app.wait_for("role:button[Add person]")?;
    app.press("role:button[Add person]")?;
    app.wait_for("label:User name")?;
    app.press("role:button[Continue]")?;
    app.wait_for("Enter a user name.")?;
    app.type_text("label:User name", "carol")?;
    app.press("role:button[Continue]")?;
    app.wait_for("role:radio[Custom]")?;
    app.press("role:radio[Custom]")?;
    app.wait_for("role:switch[Read mail]")?;
    app.press("role:switch[Mark as read]")?;
    send(&mut app, "refuse")?;
    app.press(SHARE)?;
    app.wait_for(ALERT)?;
    app.press(SHARE)?;
    app.wait_for("role:button[/^carol/]")?;
    logged(&mut app, "text:/^share 2 carol /")?;

    app.press("role:button[/^bob/]")?;
    app.wait_for("role:button[Remove access]")?;
    answer(&mut app, "Cancel");
    app.press("role:button[Remove access]")?;
    app.wait_for("role:button[Remove access]")?;
    answer(&mut app, "Remove access");
    app.press("role:button[Remove access]")?;
    app.wait_for_gone("role:button[/^bob/]", GONE)?;
    logged(&mut app, "unshare bob")
}

#[test]
fn the_folder_stays_while_someones_access_to_it_is_removed() -> Outcome {
    const FOLDER: &str = "role:button[Folder: Inbox]";
    const ADD: &str = "role:button[Add person]";
    let mut app = start(Root::of::<FullServer>(), true);
    open_tool(&mut app, "Folder sharing")?;
    app.wait_for("role:button[eve · Blocked]")?;
    same(app.screen().enabled(FOLDER)?, true)?;
    send(&mut app, "hold")?;
    answer(&mut app, "Remove access");
    app.press("role:button[eve · Blocked]")?;
    logged(&mut app, "unshare -eve")?;
    same(app.screen().enabled(FOLDER)?, false)?;
    same(app.screen().enabled(ADD)?, false)?;
    send(&mut app, "release")?;
    app.wait_for_gone("role:button[eve · Blocked]", GONE)?;
    app.wait_for(ADD)?;
    same(app.screen().enabled(FOLDER)?, true)
}

const SAVE_ACCESS: &str = "role:button[Save]";

fn open_person(app: &mut Headless, row: &str) -> Outcome {
    let row = format!("role:button[{row}]");
    app.wait_for(&row)?;
    app.press(&row)?;
    app.wait_for("role:radio[Can manage]")
}

#[test]
fn rights_without_a_name_here_are_told_and_kept() -> Outcome {
    const UNKNOWN: &str = "Other rights, kept as they are: 0.";
    let mut app = start(Root::of::<FullServer>(), true);
    open_tool(&mut app, "Folder sharing")?;
    open_person(&mut app, "bob · Can view")?;
    app.wait_for(UNKNOWN)?;
    app.press("role:radio[Can edit]")?;
    app.wait_for("text:bob: Can view → Can edit")?;
    app.press(SAVE_ACCESS)?;
    open_person(&mut app, "bob · Can edit")?;
    app.wait_for(UNKNOWN)?;
    logged(&mut app, "share 1 bob +swite")
}

#[test]
fn someone_with_only_rights_without_a_letter_is_listed_and_told() -> Outcome {
    const UNKNOWN: &str = "Other rights, kept as they are: mayRename, x:pin.";
    let mut app = start(Root::of::<FullServer>(), true);
    app.wait_for(TOOLS)?;
    send(&mut app, "others-unnamed")?;
    open_tool(&mut app, "Folder sharing")?;
    open_person(&mut app, "zoe · Custom")?;
    app.wait_for(UNKNOWN)?;
    app.press("role:radio[Can view]")?;
    app.press(SAVE_ACCESS)?;
    open_person(&mut app, "zoe · Can view")?;
    app.wait_for(UNKNOWN)?;
    logged(&mut app, "share 1 zoe +lrs")
}

#[test]
fn access_changed_elsewhere_is_shown_and_confirmed_again() -> Outcome {
    let mut app = start(Root::of::<FullServer>(), true);
    open_tool(&mut app, "Folder sharing")?;
    open_person(&mut app, "bob · Can view")?;
    app.press("role:radio[Can manage]")?;
    app.wait_for("text:bob: Can view → Can manage")?;
    send(&mut app, "others-share")?;
    app.press(SAVE_ACCESS)?;
    app.wait_for(
        "Someone else changed this person’s access meanwhile. Check it, then confirm again.",
    )?;
    app.wait_for("text:bob: Can edit → Can manage")?;
    send(&mut app, "log")?;
    absent(&mut app, "text:/^share /")?;
    app.press(SAVE_ACCESS)?;
    app.wait_for("role:button[bob · Can manage]")?;
    logged(&mut app, "share 1 bob +pkxa")
}

#[test]
fn someone_shared_with_already_opens_with_their_access() -> Outcome {
    let mut app = start(Root::of::<FullServer>(), true);
    open_tool(&mut app, "Folder sharing")?;
    app.wait_for("role:button[Add person]")?;
    app.press("role:button[Add person]")?;
    app.wait_for("label:User name")?;
    app.type_text("label:User name", "Ann@Example.net")?;
    app.press("role:button[Continue]")?;
    app.wait_for("role:button[Remove access]")?;
    app.press("role:radio[Custom]")?;
    app.wait_for("role:switch[Change who has access]")?;
    app.press("role:switch[Send mail to the folder]")?;
    app.wait_for("No longer allowed: Send mail to the folder")?;
    app.press(SAVE_ACCESS)?;
    app.wait_for("role:button[ann@example.net (you) · Custom]")?;
    logged(&mut app, "share 1 ann@example.net -p")
}

#[test]
fn giving_up_ones_own_management_is_confirmed() -> Outcome {
    const OWN: &str = "ann@example.net (you) · Can manage";
    let mut app = start(Root::of::<FullServer>(), true);
    open_tool(&mut app, "Folder sharing")?;
    open_person(&mut app, OWN)?;
    app.press("role:radio[Can view]")?;
    answer(&mut app, "Cancel");
    app.press(SAVE_ACCESS)?;
    app.wait_for("ann@example.net (you): Can manage → Can view")?;
    send(&mut app, "log")?;
    absent(&mut app, "text:/^share /")?;
    answer(&mut app, "Give up managing");
    app.press(SAVE_ACCESS)?;
    app.wait_for("role:button[ann@example.net (you) · Can view]")?;
    logged(&mut app, "share 1 ann@example.net -wipkxtea")
}

#[test]
fn removing_access_warns_of_ones_own_and_stops_at_a_change_elsewhere() -> Outcome {
    const REMOVE: &str = "role:button[Remove access]";
    let mut app = start(Root::of::<FullServer>(), true);
    open_tool(&mut app, "Folder sharing")?;
    open_person(&mut app, "bob · Can view")?;
    send(&mut app, "others-share")?;
    answer(&mut app, "Remove access");
    app.press(REMOVE)?;
    app.wait_for(
        "Someone else changed this person’s access meanwhile. Check it, then confirm again.",
    )?;
    send(&mut app, "log")?;
    absent(&mut app, "unshare bob")?;
    app.press(REMOVE)?;
    app.wait_for_gone(REMOVE, GONE)?;
    logged(&mut app, "unshare bob")?;

    open_person(&mut app, "ann@example.net (you) · Can manage")?;
    app.on_dialog(|dialog| {
        let own = dialog
            .message
            .as_deref()
            .is_some_and(|message| message.starts_with("This is your own access."));
        DialogAnswer::Press(if own { "Remove access" } else { "Cancel" }.to_owned())
    });
    app.press(REMOVE)?;
    app.wait_for_gone(REMOVE, GONE)?;
    logged(&mut app, "unshare ann@example.net")
}

#[test]
fn a_jmap_list_of_people_loads_fails_or_is_empty_but_is_never_typed() -> Outcome {
    let mut app = start(Root::of::<NamelessServer>(), false);
    tap_tool(&mut app, "Folder sharing")?;
    app.wait_for("role:button[Add person]")?;
    app.press("role:button[Add person]")?;
    app.wait_for("Couldn’t load the people on this server")?;
    absent(&mut app, "label:User name")?;
    send(&mut app, "names")?;
    app.press("role:button[Try again]")?;
    app.wait_for("role:button[Grace (grace@example.net)]")?;

    let mut app = start(Root::of::<JmapServer>(), false);
    app.wait_for(TOOLS)?;
    send(&mut app, "nobody")?;
    tap_tool(&mut app, "Folder sharing")?;
    app.wait_for("role:button[Add person]")?;
    app.press("role:button[Add person]")?;
    app.wait_for("This server lists nobody to share with.")?;
    absent(&mut app, "label:User name")
}

#[test]
fn a_jmap_folder_is_shared_with_someone_the_server_lists() -> Outcome {
    let mut app = start(Root::of::<JmapServer>(), false);
    tap_tool(&mut app, "Folder sharing")?;
    app.wait_for("role:button[Add person]")?;
    app.press("role:button[Add person]")?;
    app.wait_for("role:button[Grace (grace@example.net)]")?;
    app.press("role:button[Grace (grace@example.net)]")?;
    app.wait_for("role:radio[Can edit]")?;
    app.press("role:radio[Can edit]")?;
    app.press("role:button[Share]")?;
    app.wait_for("role:button[Grace (grace@example.net) · Can edit]")?;
    logged(&mut app, "text:/^share 1 p7 /")
}

#[test]
fn limits_are_checked_then_saved_together() -> Outcome {
    const STORAGE: &str = "label:Storage (MB)";
    const SAVE: &str = "role:button[Save limits]";
    let mut app = start(Root::of::<FullServer>(), false);
    tap_tool(&mut app, "Storage limits")?;
    app.wait_for(STORAGE)?;
    same(app.screen().input_text(STORAGE)?, Some("10"))?;
    retype(&mut app, STORAGE, "ten")?;
    app.press(SAVE)?;
    app.wait_for("Enter a whole number, or leave the field empty for no limit.")?;
    retype(&mut app, STORAGE, "20")?;
    app.type_text("label:Messages", "500")?;
    send(&mut app, "refuse")?;
    app.press(SAVE)?;
    app.wait_for(ALERT)?;
    app.press(SAVE)?;
    logged(&mut app, "limits [20971520, 500]")?;
    app.wait_for(STORAGE)?;
    same(app.screen().input_text(STORAGE)?, Some("20"))
}

#[test]
fn limits_changed_elsewhere_are_shown_and_saved_only_once_confirmed() -> Outcome {
    const STORAGE: &str = "label:Storage (MB)";
    const MESSAGES: &str = "label:Messages";
    const SAVE: &str = "role:button[Save limits]";
    let mut app = start(Root::of::<FullServer>(), false);
    tap_tool(&mut app, "Storage limits")?;
    app.wait_for(STORAGE)?;
    retype(&mut app, STORAGE, "20")?;
    send(&mut app, "others-limit")?;
    app.press(SAVE)?;
    app.wait_for("Someone else changed these limits meanwhile. Check them, then save again.")?;
    app.wait_for("text:/^The limit on the server is now 40/")?;
    // What was typed stays, beside what the other person set.
    same(app.screen().input_text(STORAGE)?, Some("20"))?;
    same(app.screen().input_text(MESSAGES)?, Some("900"))?;
    send(&mut app, "log")?;
    absent(&mut app, "text:/^limits /")?;
    app.press(SAVE)?;
    logged(&mut app, "limits [20971520, 900]")
}

#[test]
fn a_limit_is_lifted_or_used_up_only_once_agreed_and_can_be_set_again() -> Outcome {
    const STORAGE: &str = "label:Storage (MB)";
    const SAVE: &str = "role:button[Save limits]";
    let mut app = start(Root::of::<FullServer>(), false);
    tap_tool(&mut app, "Storage limits")?;
    app.wait_for(STORAGE)?;
    app.wait_for("Also limited by the server: X-FILES 4/70.")?;
    // 5 MB are used.
    retype(&mut app, STORAGE, "4")?;
    answer(&mut app, "Cancel");
    app.press(SAVE)?;
    send(&mut app, "log")?;
    absent(&mut app, "text:/^limits /")?;
    answer(&mut app, "Save anyway");
    app.press(SAVE)?;
    logged(&mut app, "limits [4194304]")?;

    app.wait_for(STORAGE)?;
    app.clear(STORAGE)?;
    app.press(SAVE)?;
    logged(&mut app, "limits []")?;
    app.wait_for(STORAGE)?;
    app.type_text(STORAGE, "8")?;
    app.press(SAVE)?;
    logged(&mut app, "limits [8388608]")
}

#[test]
fn a_signing_key_is_set_up_copied_replaced_and_deleted() -> Outcome {
    const ENABLE: &str = "role:button[Start signing]";
    const REPLACE: &str = "role:button[Replace key]";
    const REMOVE: &str = "role:button[Stop signing]";
    let mut app = start(Root::of::<FullServer>(), true);
    open_tool(&mut app, "Mail signing (DKIM)")?;
    app.wait_for(ENABLE)?;
    same(
        app.screen().input_text("label:Domain")?,
        Some("example.net"),
    )?;
    send(&mut app, "refuse")?;
    app.press(ENABLE)?;
    app.wait_for(ALERT)?;
    app.press(ENABLE)?;
    app.wait_for("fluxmail._domainkey.example.net")?;
    app.press("role:button[Copy value]")?;
    same(app.screen().clipboard(), Some("v=DKIM1; k=Rsa"))?;
    app.press("role:button[Copy name]")?;
    same(
        app.screen().clipboard(),
        Some("fluxmail._domainkey.example.net"),
    )?;

    app.press(REPLACE)?;
    app.wait_for("role:radio[Existing key]")?;
    app.press("role:radio[Existing key]")?;
    app.wait_for("label:Private key")?;
    app.press(REPLACE)?;
    app.wait_for("Paste the private key first.")?;
    app.type_text("label:Private key", "PEM")?;
    app.press(REPLACE)?;
    app.wait_for("role:button[Copy name]")?;
    // A new key needs a new selector.
    absent(&mut app, "fluxmail._domainkey.example.net")?;
    logged(&mut app, "import PEM")?;

    answer(&mut app, "Cancel");
    app.press(REMOVE)?;
    app.wait_for(REMOVE)?;
    answer(&mut app, "Delete key");
    app.press(REMOVE)?;
    app.wait_for(ENABLE)?;
    logged(&mut app, "remove key")
}

#[test]
fn a_bound_jmap_default_shows_the_verified_name_on_both_layouts_and_retries_a_lookup() -> Outcome {
    for desktop in [true, false] {
        let mut app = start(Root::of::<JmapServer>(), desktop);
        app.wait_for(TOOLS)?;
        send(&mut app, "opened-team")?;
        if desktop {
            send(&mut app, "opened-failed")?;
            open_tool(&mut app, "Mailbox to open")?;
        } else {
            tap_tool(&mut app, "Mailbox to open")?;
        }
        if desktop {
            app.wait_for("Couldn’t check which mailbox this sign-in opened.")?;
            absent(&mut app, "text:/jmap.example.net/")?;
            absent(&mut app, "role:radio[Ann]")?;
            app.press("role:button[Try again]")?;
        }
        app.wait_for("text:/^Current mailbox · Support/")?;
        app.wait_for("text:/keeps this mailbox even if the server changes/")?;
        app.wait_for("role:radio[The server’s default]")?;
        same(
            app.screen().enabled("role:button[Open this mailbox]")?,
            false,
        )?;
        absent(&mut app, "label:API token")?;
        absent(&mut app, "text:/jmap.example.net/")?;
        send(&mut app, "log")?;
        absent(&mut app, "text:/^configure mailbox/")?;
    }
    Ok(())
}

#[test]
fn an_unavailable_bound_jmap_default_names_no_private_id_and_requires_an_explicit_choice() -> Outcome
{
    const SAVE: &str = "role:button[Open this mailbox]";
    let mut app = start(Root::of::<JmapServer>(), true);
    app.wait_for(TOOLS)?;
    send(&mut app, "opened-gone")?;
    open_tool(&mut app, "Mailbox to open")?;
    app.wait_for("text:/^The original default mailbox is unavailable/")?;
    absent(&mut app, "text:/private-delegate-id|jmap.example.net/")?;
    same(app.screen().enabled(SAVE)?, false)?;
    app.press("role:radio[Ann]")?;
    app.type_text("label:API token", "token")?;
    app.answer_dialogs_myself();
    app.press(SAVE)?;
    let question = asked(&mut app)?;
    if !question.contains("Mailbox to open · Ann") || question.contains("private-delegate-id") {
        return Err(format!("unexpected mailbox confirmation {question:?}"));
    }
    app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))?;
    app.wait_for(SAVE)?;
    send(&mut app, "log")?;
    absent(&mut app, "text:/^configure mailbox/")?;
    app.press(SAVE)?;
    asked(&mut app)?;
    app.answer_dialog(DialogAnswer::Press("Switch mailbox".to_owned()))?;
    app.wait_for_gone(SAVE, GONE)?;
    logged(
        &mut app,
        "configure mailbox Some(\"own\") secret Some(\"token\")",
    )
}

#[test]
fn switching_an_explicit_jmap_mailbox_back_to_the_default_requires_confirmation() -> Outcome {
    const SAVE: &str = "role:button[Open this mailbox]";
    let mut app = start(Root::of::<JmapServerOnTeam>(), true);
    app.wait_for(TOOLS)?;
    // Explicit settings already name a destination and need no binding lookup.
    send(&mut app, "opened-failed")?;
    open_tool(&mut app, "Mailbox to open")?;
    app.wait_for("role:radio[The server’s default]")?;
    same(app.screen().enabled(SAVE)?, false)?;
    app.press("role:radio[The server’s default]")?;
    app.wait_for("text:/^FluxMail keeps the first default mailbox/")?;
    app.type_text("label:API token", "token")?;
    app.answer_dialogs_myself();
    app.press(SAVE)?;
    let question = asked(&mut app)?;
    if !question.contains("Mailbox to open · The server’s default") {
        return Err(format!("unexpected mailbox confirmation {question:?}"));
    }
    app.answer_dialog(DialogAnswer::Press("Switch mailbox".to_owned()))?;
    app.wait_for_gone(SAVE, GONE)?;
    logged(&mut app, "configure mailbox None secret Some(\"token\")")
}

#[test]
fn a_new_jmap_binding_or_different_sign_in_invalidates_a_pending_mailbox_confirmation() -> Outcome {
    const SAVE: &str = "role:button[Open this mailbox]";
    for event in ["opened-team", "other-mailbox"] {
        let mut app = start(Root::of::<JmapServer>(), true);
        open_tool(&mut app, "Mailbox to open")?;
        app.wait_for("text:/^FluxMail keeps the first default mailbox/")?;
        app.press("role:radio[Ann]")?;
        app.type_text("label:API token", "token")?;
        app.answer_dialogs_myself();
        app.press(SAVE)?;
        asked(&mut app)?;
        send(&mut app, event)?;
        app.answer_dialog(DialogAnswer::Press("Switch mailbox".to_owned()))?;
        app.wait_for("text:/^The mailbox or sign-in settings changed/")?;
        send(&mut app, "log")?;
        absent(&mut app, "text:/^configure mailbox/")?;
    }
    Ok(())
}

#[test]
fn a_shared_jmap_mailbox_is_opened_with_the_token_again() -> Outcome {
    const SAVE: &str = "role:button[Open this mailbox]";
    let mut app = start(Root::of::<JmapServer>(), true);
    answer(&mut app, "Switch mailbox");
    open_tool(&mut app, "Mailbox to open")?;
    app.wait_for("role:radio[Support · Shared with you, read only]")?;
    app.press("role:radio[Support · Shared with you, read only]")?;
    app.wait_for("label:API token")?;
    app.press(SAVE)?;
    app.wait_for("Enter it again to switch mailboxes.")?;
    app.type_text("label:API token", "wrong")?;
    app.press(SAVE)?;
    app.wait_for(ALERT)?;
    retype(&mut app, "label:API token", "token")?;
    app.press(SAVE)?;
    app.wait_for_gone(SAVE, GONE)?;
    logged(
        &mut app,
        "configure mailbox Some(\"team\") secret Some(\"token\")",
    )
}

#[test]
fn another_mailbox_is_only_opened_once_agreed_and_with_nothing_waiting() -> Outcome {
    const SAVE: &str = "role:button[Open this mailbox]";
    let mut app = start(Root::of::<JmapServer>(), true);
    open_tool(&mut app, "Mailbox to open")?;
    app.wait_for("role:radio[Support · Shared with you, read only]")?;
    app.press("role:radio[Support · Shared with you, read only]")?;
    app.type_text("label:API token", "token")?;
    app.answer_dialogs_myself();
    app.press(SAVE)?;
    let asked = asked(&mut app)?;
    for told in [
        "Mailbox to open · Support · Shared with you, read only",
        "removes its copy of this account’s mail from this device and downloads the mailbox you chose",
        "Mail on the server and folders kept only on this device stay",
        "Snoozes, reply reminders, tags, follow-ups, receipts and one-click request history return",
        "once you reopen the current mailbox and download the matching mail",
        "Its reminders stay silent until then",
        "Automatic cleanup and alert settings of its folders are reset",
        "If the current mailbox is no longer available, changes that haven’t synced are lost",
    ] {
        if !asked.contains(told) {
            return Err(format!("does not say {told:?}: {asked}"));
        }
    }
    if asked.contains("may send them") {
        return Err(format!("warns of mail nobody holds: {asked}"));
    }
    app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))?;
    app.wait_for(SAVE)?;
    send(&mut app, "log")?;
    absent(&mut app, "text:/^configure mailbox/")?;

    answer(&mut app, "Switch mailbox");
    for (count, told) in [
        (1, "text:/^1 unsent message or unsynced change still/"),
        (3, "text:/^3 unsent messages or unsynced changes still/"),
    ] {
        app.send_host_event("queue", JsonValue::from(count))?;
        app.press(SAVE)?;
        app.wait_for(told)?;
    }
    send(&mut app, "log")?;
    absent(&mut app, "text:/^configure mailbox/")?;
    app.send_host_event("queue", JsonValue::from(0))?;
    app.press(SAVE)?;
    app.wait_for_gone(SAVE, GONE)?;
    logged(
        &mut app,
        "configure mailbox Some(\"team\") secret Some(\"token\")",
    )
}

#[test]
fn an_account_whose_mailbox_is_gone_keeps_its_tools_and_opens_another() -> Outcome {
    const SAVE: &str = "role:button[Open this mailbox]";
    let mut app = start(Root::of::<JmapServerWithoutTheMailbox>(), true);
    answer(&mut app, "Switch mailbox");
    open_tool(&mut app, "Filter scripts")?;
    app.wait_for("text:/^The mailbox this account uses is no longer available to you/")?;
    absent(&mut app, "This server doesn’t offer this.")?;
    app.press_key("Escape")?;
    open_tool(&mut app, "Mailbox to open")?;
    app.wait_for(
        "The mailbox this account used is no longer available to you. Choose another one.",
    )?;
    app.press("role:radio[Ann]")?;
    app.type_text("label:API token", "token")?;
    app.press(SAVE)?;
    app.wait_for_gone(SAVE, GONE)?;
    logged(
        &mut app,
        "configure mailbox Some(\"own\") secret Some(\"token\")",
    )
}

/// Waits for a question and returns what it says.
fn asked(app: &mut Headless) -> Result<String, String> {
    const TICK: Duration = Duration::from_millis(10);
    let mut waited = Duration::ZERO;
    while waited < GONE {
        if let Some(question) = app.pending_dialog() {
            return Ok(format!("{question:?}"));
        }
        app.wait(TICK)?;
        waited += TICK;
    }
    Err("nothing was asked".to_owned())
}

#[test]
fn changing_the_sending_server_checks_the_queue_again_after_confirmation() -> Outcome {
    const OPEN: &str = "role:button[Server settings]";
    const SAVE: &str = "role:button[Save settings]";
    for desktop in [true, false] {
        let mut app = start(Root::of::<FullServer>(), desktop);
        app.wait_for(OPEN)?;
        app.press(OPEN)?;
        app.wait_for("label:Outgoing host")?;
        retype(&mut app, "label:Outgoing host", "new.example.net")?;
        retype(&mut app, "label:Username", "private-login")?;
        app.type_text("label:Password", "private-password")?;
        app.send_host_event("queue", JsonValue::from(2))?;
        app.answer_dialogs_myself();
        app.press(SAVE)?;
        let prompt = asked(&mut app)?;
        if !prompt.contains("new.example.net") || !prompt.contains("(2)") {
            return Err("the review must name the new host and both affected items".into());
        }
        for private in ["private-login", "private-password", "ann@example.net"] {
            if prompt.contains(private) {
                return Err("the review exposed a private account detail".into());
            }
        }
        app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))?;
        app.wait_for(SAVE)?;
        send(&mut app, "log")?;
        absent(&mut app, "text:/^reviewed /")?;
        same(
            app.screen().input_text("label:Outgoing host")?,
            Some("new.example.net"),
        )?;

        app.press(SAVE)?;
        asked(&mut app)?;
        app.send_host_event("queue", JsonValue::from(3))?;
        app.answer_dialog(DialogAnswer::Press("Use new settings".to_owned()))?;
        let prompt = asked(&mut app)?;
        if !prompt.contains("Outbox changed") || !prompt.contains("(3)") {
            return Err("the updated review must cover all three items".into());
        }
        app.answer_dialog(DialogAnswer::Press("Use new settings".to_owned()))?;
        app.wait_for_gone(SAVE, GONE)?;
        logged(&mut app, "reviewed 3 items")?;
        absent(&mut app, "reviewed 2 items")?;
    }
    Ok(())
}

#[test]
fn mail_the_server_of_a_gone_mailbox_holds_is_named_before_it_is_dropped() -> Outcome {
    const SAVE: &str = "role:button[Open this mailbox]";
    let mut app = start(Root::of::<JmapServerWithStrandedMail>(), true);
    open_tool(&mut app, "Mailbox to open")?;
    app.wait_for("role:radio[Ann]")?;
    app.press("role:radio[Ann]")?;
    app.wait_for("label:API token")?;
    app.type_text("label:API token", "token")?;
    app.answer_dialogs_myself();
    app.press(SAVE)?;
    let question = asked(&mut app)?;
    for told in ["may send them", "Quarterly report"] {
        if !question.contains(told) {
            return Err(format!("does not say {told:?}: {question}"));
        }
    }
    app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))?;
    app.wait_for(SAVE)?;
    send(&mut app, "log")?;
    absent(&mut app, "text:/^configure mailbox/")?;

    app.press(SAVE)?;
    asked(&mut app)?;
    app.answer_dialog(DialogAnswer::Press("Switch mailbox".to_owned()))?;
    app.wait_for_gone(SAVE, GONE)?;
    logged(
        &mut app,
        "configure mailbox Some(\"own\") secret Some(\"token\")",
    )
}

#[test]
fn a_dkim_record_is_looked_up_until_it_is_in_place() -> Outcome {
    const CHECK: &str = "role:button[Check the record]";
    let mut app = start(Root::of::<FullServer>(), true);
    open_tool(&mut app, "Mail signing (DKIM)")?;
    app.wait_for("role:button[Start signing]")?;
    app.press("role:button[Start signing]")?;
    for found in [
        "text:/^The record can’t be found yet/",
        "text:/^There is a record under this name, but/",
        ALERT,
        "The record is in place; receivers can verify your signature.",
    ] {
        app.wait_for(CHECK)?;
        app.press(CHECK)?;
        app.wait_for(found)?;
    }
    absent(&mut app, ALERT)
}

#[test]
fn a_pasted_private_key_is_only_lost_once_agreed_and_not_kept() -> Outcome {
    const REPLACE: &str = "role:button[Replace key]";
    const IMPORT: &str = "role:radio[Existing key]";
    const KEY: &str = "label:Private key";
    const CANCEL: &str = "role:button[Cancel]";
    let mut app = start(Root::of::<FullServer>(), true);
    open_tool(&mut app, "Mail signing (DKIM)")?;
    app.wait_for("role:button[Start signing]")?;
    app.press("role:button[Start signing]")?;
    app.wait_for(REPLACE)?;
    app.press(REPLACE)?;
    app.wait_for(IMPORT)?;
    app.press(IMPORT)?;
    app.type_text(KEY, "PEM")?;

    app.press("role:radio[RSA]")?;
    app.wait_for_gone(KEY, GONE)?;
    app.press(IMPORT)?;
    app.wait_for(KEY)?;
    same(app.screen().input_text(KEY)?, Some(""))?;

    app.type_text(KEY, "PEM")?;
    answer(&mut app, "Cancel");
    app.press(CANCEL)?;
    same(app.screen().input_text(KEY)?, Some("PEM"))?;
    answer(&mut app, "Discard changes");
    app.press(CANCEL)?;
    app.wait_for("role:button[Copy name]")?;
    app.press(REPLACE)?;
    app.wait_for(IMPORT)?;
    app.press(IMPORT)?;
    app.wait_for(KEY)?;
    same(app.screen().input_text(KEY)?, Some(""))
}

#[test]
fn closing_the_main_window_ends_a_waiting_sign_in() -> Outcome {
    let mut app = start(Root::of::<OAuthServer>(), true);
    app.wait_for(REAUTHORIZE)?;
    app.press(REAUTHORIZE)?;
    app.wait_for("id:sign-in-step")?;
    app.press_window_close("main")?;
    send(&mut app, "approve")?;
    send(&mut app, "show")?;
    app.wait_for(REAUTHORIZE)?;
    absent(&mut app, "id:sign-in-step")?;
    logged(&mut app, "cancel sign-in")?;
    absent(&mut app, "Couldn’t reauthorize account")
}

#[test]
fn read_receipts_follow_the_choice_and_report_a_refusal() -> Outcome {
    const RECEIPTS: &str = "role:button[Read receipts for ann@example.net]";
    for desktop in [true, false] {
        let mut app = start(Root::of::<FullServer>(), desktop);
        app.wait_for("Ask each time")?;
        app.press(RECEIPTS)?;
        app.press("role:menuitemradio[Never send]")?;
        app.wait_for("Never send")?;
        send(&mut app, "refuse")?;
        app.press(RECEIPTS)?;
        app.press("role:menuitemradio[Always send]")?;
        app.wait_for("Couldn’t change read receipts")?;
        app.wait_for("Never send")?;
    }
    Ok(())
}

#[test]
fn a_name_and_color_are_kept_until_the_account_goes() -> Outcome {
    const EDIT: &str = "role:button[Edit the name and color of ann@example.net]";
    const NAME: &str = "label:Display name";
    const SAVE: &str = "role:button[Save]";
    for desktop in [true, false] {
        let mut app = start(Root::of::<FullServer>(), desktop);
        app.wait_for(EDIT)?;
        app.press(EDIT)?;
        app.wait_for(NAME)?;
        app.type_text(NAME, "Ann")?;
        app.press("role:switch[Mark with a color]")?;
        app.wait_for("role:radio[Green]")?;
        app.press("role:radio[Green]")?;
        send(&mut app, "refuse")?;
        app.press(SAVE)?;
        app.wait_for(ALERT)?;
        app.wait_for("color None")?;
        app.press(SAVE)?;
        app.wait_for_gone(NAME, GONE)?;
        app.wait_for(&format!("color {:?}", Some(KeywordHue::Green)))?;
        logged(&mut app, "name Ann")?;

        app.press(EDIT)?;
        app.type_text(NAME, "!")?;
        answer(&mut app, "Discard changes");
        app.press("role:button[Cancel]")?;
        app.wait_for_gone(NAME, GONE)?;

        // The question comes once the engine has said what would be lost.
        let asked = app.screen().dialogs().len();
        app.answer_dialogs_myself();
        app.press("role:button[/^Remove /]")?;
        app.wait_until("the question", GONE, move |screen| {
            screen.dialogs().len() > asked
        })?;
        let remove = app
            .pending_dialog()
            .and_then(|dialog| dialog.buttons.last())
            .unwrap()
            .text
            .to_string();
        app.answer_dialog(DialogAnswer::Press(remove))?;
        app.wait_for("color None")?;
    }
    Ok(())
}

#[test]
fn pressing_remove_again_before_the_question_shows_asks_once() -> Outcome {
    const REMOVE: &str = "role:button[/^Remove /]";
    for desktop in [true, false] {
        let mut app = start(Root::of::<FullServer>(), desktop);
        app.wait_for(REMOVE)?;
        app.answer_dialogs_myself();
        send(&mut app, "hold")?;
        app.press(REMOVE)?;
        same(app.screen().enabled(REMOVE)?, false)?;
        same(app.press(REMOVE).is_err(), true)?;
        same(app.screen().dialogs().len(), 0)?;
        send(&mut app, "release")?;
        app.wait_until("the question", GONE, |screen| !screen.dialogs().is_empty())?;
        send(&mut app, "hold")?;
        app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))?;
        same(app.screen().dialogs().len(), 1)?;

        // A second review must wait for the first to release downloads.
        logged(&mut app, "hold downloads false")?;
        same(app.screen().enabled(REMOVE)?, false)?;
        send(&mut app, "release")?;
        app.wait_until("ready to remove again", GONE, |screen| {
            screen.enabled(REMOVE) == Ok(true)
        })?;
        app.press(REMOVE)?;
        app.wait_until("the question", GONE, |screen| screen.dialogs().len() == 2)?;
        app.answer_dialog(DialogAnswer::Press("Remove".to_owned()))?;
        app.wait_for_gone(REMOVE, GONE)?;
    }
    Ok(())
}

#[test]
fn downloads_wait_only_while_removal_is_being_asked_about() -> Outcome {
    const REMOVE: &str = "role:button[/^Remove /]";
    for (desktop, leave) in [(true, "Cancel"), (false, "Cancel"), (true, "close")] {
        let mut app = start(Root::of::<FullServer>(), desktop);
        app.wait_for(REMOVE)?;
        app.answer_dialogs_myself();
        app.press(REMOVE)?;
        app.wait_until("the question", GONE, |screen| !screen.dialogs().is_empty())?;
        logged(&mut app, "hold downloads true")?;
        absent(&mut app, "hold downloads false")?;
        if leave == "close" {
            // Hidden to the menu bar with the question still open, then
            // shown again to read the log.
            app.press_window_close("main")?;
            send(&mut app, "show")?;
        } else {
            app.answer_dialog(DialogAnswer::Press(leave.to_owned()))?;
        }
        logged(&mut app, "hold downloads false")?;
    }
    Ok(())
}

#[test]
fn removal_stops_if_the_queue_changes_while_the_question_is_open() -> Outcome {
    const REMOVE: &str = "role:button[/^Remove /]";
    for desktop in [true, false] {
        let mut app = start(Root::of::<FullServer>(), desktop);
        app.wait_for(REMOVE)?;
        app.answer_dialogs_myself();
        app.press(REMOVE)?;
        app.wait_until("the first review", GONE, |screen| {
            !screen.dialogs().is_empty()
        })?;
        app.send_host_event("queue", JsonValue::from(3))?;
        app.answer_dialog(DialogAnswer::Press("Remove".to_owned()))?;
        app.wait_for("The account’s data changed. Nothing was removed. Review it again before removing the account.")?;
        logged(&mut app, "hold downloads false")?;
        absent(&mut app, "remove account")?;
        app.press("role:button[Dismiss notification]")?;
        app.press(REMOVE)?;
        app.wait_until("the updated review", GONE, |screen| {
            screen.dialogs().len() == 2
        })?;
        let text = app
            .pending_dialog()
            .and_then(|dialog| dialog.message.as_deref())
            .ok_or("missing updated account removal review")?;
        if !text.contains("Pending operations (3)") {
            return Err(format!("missing pending operations in the review: {text}"));
        }
        app.answer_dialog(DialogAnswer::Press("Remove".to_owned()))?;
        app.wait_for_gone(REMOVE, GONE)?;
    }
    Ok(())
}

#[test]
fn a_code_signs_in_from_another_device() -> Outcome {
    for desktop in [true, false] {
        let mut app = start(Root::of::<OAuthServer>(), desktop);
        app.wait_for(REAUTHORIZE)?;
        app.press(REAUTHORIZE)?;
        app.wait_for(USE_CODE)?;
        app.press(USE_CODE)?;
        app.wait_for("CODE-1")?;
        app.wait_for("This code has expired.")?;
        app.press("role:button[Get a new code]")?;
        app.wait_for("CODE-2")?;
        app.press("role:button[Copy code]")?;
        same(app.screen().clipboard(), Some("CODE-2"))?;
        app.press("role:button[Open page]")?;
        same(
            app.screen().opened_urls().last().map(String::as_str),
            Some("https://login.example.net/device"),
        )?;
        app.press("role:button[Use the browser on this device]")?;
        app.wait_for(USE_CODE)?;
        app.press(USE_CODE)?;
        app.wait_for("CODE-3")?;
        send(&mut app, "approve")?;
        app.wait_for_gone("id:sign-in-step", GONE)?;
        absent(&mut app, "Couldn’t reauthorize account")?;

        app.press(REAUTHORIZE)?;
        app.wait_for(USE_CODE)?;
        app.press("role:button[Cancel sign-in]")?;
        app.wait_for_gone("id:sign-in-step", GONE)?;
        absent(&mut app, "Couldn’t reauthorize account")?;
    }
    Ok(())
}

#[test]
fn the_pages_address_finishes_a_stuck_sign_in() -> Outcome {
    const FINISH: &str = "role:button[Finish signing in]";
    const PAGE: &str = "label:Page address";
    let mut app = start(Root::of::<OAuthServer>(), true);
    app.wait_for(REAUTHORIZE)?;
    app.press(REAUTHORIZE)?;
    app.wait_for("role:button[/didn’t return to FluxMail/]")?;
    app.press("role:button[/didn’t return to FluxMail/]")?;
    app.wait_for(FINISH)?;
    app.press(FINISH)?;
    app.wait_for("Paste the page’s address first.")?;
    app.type_text(PAGE, "http://127.0.0.1/?error")?;
    app.press(FINISH)?;
    app.wait_for(ALERT)?;
    retype(&mut app, PAGE, "http://127.0.0.1/?code=abc")?;
    app.press(FINISH)?;
    app.wait_for_gone("id:sign-in-step", GONE)
}

/// Fills in the organization's sign-in for a new account.
fn organization_form(app: &mut Headless) -> Outcome {
    app.wait_for("Start adding")?;
    app.press("Start adding")?;
    app.press("role:button[Other email]")?;
    app.type_text("label:Email address", "ann@example.net")?;
    app.press("role:button[Continue]")?;
    app.wait_for("role:button[Sign in through your organization]")?;
    app.press("role:button[Sign in through your organization]")?;
    app.wait_for("label:Sign-in server")?;
    app.type_text("label:Sign-in server", "login.example.net")?;
    app.type_text("label:Client ID", "fluxmail")
}

#[test]
fn a_lookup_that_ends_while_discarding_is_asked_starts_no_sign_in() -> Outcome {
    const ADD: &str = "role:button[Add]";
    for discards in [true, false] {
        let mut app = start(Root::of::<NoAccount>(), false);
        organization_form(&mut app)?;
        send(&mut app, "hold")?;
        app.answer_dialogs_myself();
        app.press(ADD)?;
        app.press("role:button[Close]")?;
        app.pending_dialog().ok_or("nothing was asked")?;
        send(&mut app, "release")?;
        app.pending_dialog().ok_or("the question is gone")?;
        let button = if discards { "Discard setup" } else { "Cancel" };
        app.answer_dialog(DialogAnswer::Press(button.to_owned()))?;
        if discards {
            app.wait_for_gone("Add an account", GONE)?;
        } else {
            app.wait_for(ADD)?;
            absent(&mut app, "id:sign-in-step")?;
        }
        same(app.screen().opened_urls().len(), 0)?;
        send(&mut app, "approve")?;
        send(&mut app, "log")?;
        absent(&mut app, "text:/^configure client/")?;
        if !discards {
            app.press(ADD)?;
            app.wait_for("id:sign-in-step")?;
        }
    }
    Ok(())
}

#[test]
fn an_organizations_form_names_its_servers_and_forgets_the_secret_left_behind() -> Outcome {
    const SECRET: &str = "label:Client secret";
    let mut app = start(Root::of::<NoAccount>(), true);
    organization_form(&mut app)?;
    app.wait_for("You sign in at")?;
    app.wait_for("login.example.net")?;
    app.wait_for("text:/imap\\.example\\.net/")?;
    app.type_text(SECRET, "hidden")?;
    app.press("role:button[Use a password instead]")?;
    app.wait_for("label:Password")?;
    app.type_text("label:Password", "typed")?;
    app.press("role:button[Sign in through your organization]")?;
    app.wait_for(SECRET)?;
    same(app.screen().input_text(SECRET)?, Some(""))?;
    app.press("role:button[Use a password instead]")?;
    app.wait_for("label:Password")?;
    same(app.screen().input_text("label:Password")?, Some(""))
}

#[test]
fn text_for_machines_is_never_corrected_by_the_keyboard() -> Outcome {
    let inputs = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = std::sync::Arc::clone(&inputs);
    let mut app = start(Root::of::<NoAccount>(), false);
    app.observe(move |_, batch| {
        for item in &batch.items {
            if let nsh_core::MountItem::Input { config, .. } = item {
                seen.lock().unwrap().push((
                    config.placeholder.clone(),
                    config.auto_correct,
                    config.auto_capitalize,
                ));
            }
        }
    });
    organization_form(&mut app)?;
    let inputs = inputs.lock().unwrap();
    let server: Vec<_> = inputs
        .iter()
        .filter(|(placeholder, ..)| placeholder == "login.example.com")
        .collect();
    if server.is_empty() {
        return Err(format!(
            "the sign-in server's field is not among {inputs:?}"
        ));
    }
    for (_, corrects, capitalizes) in server {
        same(*corrects, false)?;
        same(*capitalizes, AutoCapitalize::None)?;
    }
    Ok(())
}

#[test]
fn an_organizations_sign_in_server_adds_an_account() -> Outcome {
    const ADD: &str = "role:button[Add]";
    const SERVER: &str = "label:Sign-in server";
    let mut app = start(Root::of::<NoAccount>(), false);
    app.wait_for("Start adding")?;
    app.press("Start adding")?;
    app.press("role:button[Other email]")?;
    app.type_text("label:Email address", "ann@example.net")?;
    app.press("role:button[Continue]")?;
    app.wait_for("role:button[Sign in through your organization]")?;
    app.press("role:button[Sign in through your organization]")?;
    app.wait_for(SERVER)?;
    app.press(ADD)?;
    app.wait_for("Enter the sign-in server’s address, starting with https://.")?;
    app.type_text(SERVER, "nowhere.example.net")?;
    app.press(ADD)?;
    app.wait_for(ALERT)?;
    retype(&mut app, SERVER, "login.example.net")?;
    app.press(ADD)?;
    app.wait_for("This server needs a client ID. Ask your administrator for one.")?;
    app.type_text("label:Client ID", "fluxmail")?;
    app.press(ADD)?;
    app.wait_for("id:sign-in-step")?;
    // This server hands out no codes.
    absent(&mut app, USE_CODE)?;
    app.press("role:button[Cancel]")?;
    app.wait_for_gone("id:sign-in-step", GONE)?;
    logged(&mut app, "remove account")?;

    app.press(ADD)?;
    app.wait_for("id:sign-in-step")?;
    send(&mut app, "approve")?;
    app.wait_for_gone("Add an account", GONE)?;
    logged(&mut app, "configure client fluxmail secret None")
}

#[test]
fn escape_closes_a_tool_opened_from_the_menu() -> Outcome {
    let mut app = start(Root::of::<FullServer>(), true);
    open_tool(&mut app, "Storage limits")?;
    app.wait_for("role:button[Save limits]")?;
    app.press_key("Escape")?;
    app.wait_for_gone("role:button[Save limits]", GONE)?;
    // Nothing is left over the account: no list of tools in between.
    absent(&mut app, "role:button[Mail signing (DKIM)]")?;
    app.wait_for(TOOLS)
}
