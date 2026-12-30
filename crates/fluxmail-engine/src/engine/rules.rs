//! Filter rules and the automatic reply.
//!
//! Who keeps them depends on the account (see [`host`], the one place that
//! decides):
//!
//! * a JMAP, Graph or Gmail account's server runs them itself; its worker
//!   asks the server ([`Request::Rules`] and the like), folders named by the
//!   server's ids;
//! * an IMAP or POP3 account with a ManageSieve server has one Sieve script
//!   FluxMail writes (see [`script`]), folders named as Sieve names them;
//! * any other account has nobody to run rules: the engine keeps them and
//!   runs them itself on this device (see [`local`]), folders named by
//!   [`MailboxId`] directly.
//!
//! The rules the person sees name folders by [`MailboxId`]; the host's name
//! for a folder is mapped to and from it through storage ([`Folders`]),
//! never while a server call is in flight.

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use fluxmail_proto::{
    AccountId, Event, IdentityId, MailboxId, MailboxRole, Rule, RuleAction, RuleHost, RuleSet,
    ServerSettings, SieveScript, Vacation,
};

use super::Engine;
use super::sieve::{list, store};
use crate::driver::{Reply, Request};
use crate::{
    Error, RemoteError, RemoteErrorKind, ServerRule, SieveSession, Storage, StoreFeatures, ops,
};
use script::{Naming, Refusal, SCRIPT_NAME, Script};

pub(crate) mod local;
pub mod script;
#[cfg(test)]
mod tests;

/// Who keeps an account's rules and automatic reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Host {
    /// The account's server, through its worker.
    Server,
    /// A Sieve script on the account's ManageSieve server.
    Sieve,
    /// The engine, on this device, for an account whose server has no
    /// rules and no ManageSieve server (see [`local`]).
    Local,
}

/// Picks the host for an account's filter rules. Every rule operation goes
/// through here, so that a new host is one more arm and one more
/// implementation. `features` is what the account's store server offered
/// when the engine last saw it, if it has: a store that runs no rules
/// leaves them to the engine, which runs them on this device.
fn host(settings: &ServerSettings, features: Option<StoreFeatures>) -> Host {
    match settings {
        ServerSettings::Jmap(_) | ServerSettings::Graph(_) | ServerSettings::Gmail(_) => {
            if features.is_some_and(|features| !features.rules) {
                Host::Local
            } else {
                Host::Server
            }
        }
        ServerSettings::Imap(_) | ServerSettings::Pop3(_) if settings.sieve().is_some() => {
            Host::Sieve
        }
        ServerSettings::Imap(_) | ServerSettings::Pop3(_) => Host::Local,
    }
}

/// Picks the host for an account's automatic reply: as [`host`], except that
/// a store that sends no automatic replies leaves them to the engine
/// whatever it does with rules.
fn vacation_host(settings: &ServerSettings, features: Option<StoreFeatures>) -> Host {
    match settings {
        ServerSettings::Jmap(_) | ServerSettings::Graph(_) | ServerSettings::Gmail(_) => {
            if features.is_some_and(|features| !features.vacation) {
                Host::Local
            } else {
                Host::Server
            }
        }
        ServerSettings::Imap(_) | ServerSettings::Pop3(_) => host(settings, features),
    }
}

impl Engine {
    /// The account's rules and who runs them. A server without rules reads
    /// as no rules that cannot be changed.
    pub(super) fn rules(&self, account: AccountId) -> Result<RuleSet, Error> {
        match self.rule_host(account, host)? {
            Host::Server => self.server_rules(account),
            Host::Sieve => self.sieve_rules(account),
            Host::Local => self.local_rule_set(account),
        }
    }

    /// Whether this device runs the account's rules.
    pub(super) fn runs_rules_here(&self, account: AccountId) -> Result<bool, Error> {
        Ok(self.rule_host(account, host)? == Host::Local)
    }

    /// Replaces the account's rules; nothing changes when the host refuses
    /// any of them.
    pub(super) fn set_rules(&self, account: AccountId, rules: Vec<Rule>) -> Result<(), Error> {
        match self.rule_host(account, host)? {
            Host::Server => self.set_server_rules(account, rules),
            Host::Sieve => self.set_sieve_rules(account, rules),
            Host::Local => self.set_local_rules(account, rules),
        }
    }

    pub(super) fn vacation(&self, account: AccountId) -> Result<Vacation, Error> {
        match self.rule_host(account, vacation_host)? {
            Host::Server => self.shared.ask(account, Request::Vacation)?.vacation(),
            Host::Sieve => self.sieve_vacation(account),
            Host::Local => self.local_vacation(account),
        }
    }

    pub(super) fn set_vacation(&self, account: AccountId, vacation: Vacation) -> Result<(), Error> {
        match self.rule_host(account, vacation_host)? {
            Host::Server => {
                let vacation = self
                    .shared
                    .ask(account, Request::SetVacation(vacation))?
                    .vacation()?;
                self.shared
                    .lock()?
                    .publish(Event::VacationChanged { account, vacation });
                Ok(())
            }
            Host::Sieve => self.set_sieve_vacation(account, vacation),
            Host::Local => self.set_local_vacation(account, vacation),
        }
    }

    fn rule_host(
        &self,
        account: AccountId,
        pick: fn(&ServerSettings, Option<StoreFeatures>) -> Host,
    ) -> Result<Host, Error> {
        let settings = self
            .shared
            .lock()?
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?
            .settings
            .ok_or(Error::AccountNotConfigured(account))?;
        Ok(pick(
            &settings,
            self.shared.submissions.store_features(account),
        ))
    }

    /// The account's folders as the host names them.
    fn folders(&self, account: AccountId, name: fn(&str) -> String) -> Result<Folders, Error> {
        Folders::of(&*self.shared.lock()?, account, name)
    }

    // ----------------------------------------------------- the server's own

    fn server_rules(&self, account: AccountId) -> Result<RuleSet, Error> {
        let rules = match self
            .shared
            .ask(account, Request::Rules)
            .and_then(Reply::rules)
        {
            Ok(rules) => rules,
            Err(error) if is_unsupported(&error) => return Ok(none_yet()),
            Err(error) => return Err(error),
        };
        Ok(RuleSet {
            host: RuleHost::Server,
            rules: self.folders(account, server_name)?.mailbox_rules(rules)?,
            editable: true,
        })
    }

    fn set_server_rules(&self, account: AccountId, rules: Vec<Rule>) -> Result<(), Error> {
        let rules = self.folders(account, server_name)?.host_rules(rules)?;
        let stored = self
            .shared
            .ask(account, Request::SetRules(rules))?
            .rules()?;
        let storage = self.shared.lock()?;
        let rules = Folders::of(&*storage, account, server_name)?.mailbox_rules(stored)?;
        storage.publish(Event::RulesChanged {
            account,
            rules: RuleSet {
                host: RuleHost::Server,
                rules,
                editable: true,
            },
        });
        Ok(())
    }

    // -------------------------------------------------------- a Sieve script

    fn sieve_rules(&self, account: AccountId) -> Result<RuleSet, Error> {
        let folders = self.folders(account, sieve_name)?;
        let info = folders.script_account();
        let managed = self.with_sieve(account, |session| find_managed(session, &info))?;
        let (rules, editable) = match managed.state {
            State::Foreign => (Vec::new(), false),
            State::Empty => (Vec::new(), true),
            State::Ours(script) => (folders.mailbox_rules(script.rules)?, true),
        };
        Ok(RuleSet {
            host: RuleHost::Sieve,
            rules,
            editable,
        })
    }

    fn sieve_vacation(&self, account: AccountId) -> Result<Vacation, Error> {
        let folders = self.folders(account, sieve_name)?;
        let info = folders.script_account();
        let managed = self.with_sieve(account, |session| find_managed(session, &info))?;
        match managed.state {
            State::Foreign => Err(foreign()),
            State::Empty => Ok(Vacation::default()),
            State::Ours(script) => Ok(script.vacation),
        }
    }

    fn set_sieve_rules(&self, account: AccountId, rules: Vec<Rule>) -> Result<(), Error> {
        let _serial = self.shared.serialize_configure();
        let folders = self.folders(account, sieve_name)?;
        let rules = folders.host_rules(rules)?;
        self.save_script(account, &folders, |current| Script {
            rules,
            vacation: current.vacation,
        })
    }

    fn set_sieve_vacation(&self, account: AccountId, vacation: Vacation) -> Result<(), Error> {
        let _serial = self.shared.serialize_configure();
        let folders = self.folders(account, sieve_name)?;
        self.save_script(account, &folders, |current| Script {
            rules: current.rules,
            vacation,
        })
    }

    /// Writes the script `change` makes of the one the account has, and
    /// announces the scripts, rules and reply as they are afterwards. Writes
    /// nothing when the active script is not FluxMail's, or when the server's
    /// Sieve cannot run what `change` made.
    fn save_script(
        &self,
        account: AccountId,
        folders: &Folders,
        change: impl FnOnce(Script) -> Script,
    ) -> Result<(), Error> {
        let account_info = folders.script_account();
        let outcome = self.with_sieve(account, |session| {
            let managed = find_managed(session, &account_info)?;
            let current = match managed.state {
                State::Foreign => return Ok(Outcome::Foreign),
                State::Empty => Script::default(),
                State::Ours(script) => script,
            };
            let content =
                match script::generate(&change(current), session.capabilities(), &account_info) {
                    Ok(content) => content,
                    Err(refusal) => return Ok(Outcome::Refused(refusal)),
                };
            let warnings = store(session, &managed.name, &content)?;
            let activation = session.activate(Some(&managed.name));
            Ok(Outcome::Saved {
                scripts: list(session)?,
                warnings,
                name: managed.name,
                activation,
            })
        })?;
        match outcome {
            Outcome::Foreign => Err(foreign()),
            Outcome::Refused(refusal) => Err(refused(refusal)),
            Outcome::Saved {
                scripts,
                warnings,
                name,
                activation,
            } => {
                self.announce_scripts(account, scripts)?;
                self.announce_warnings(account, &name, warnings)?;
                Ok(activation?)
            }
        }
    }
}

/// The events about rules and the reply that the account's Sieve scripts
/// (all of them, as listed) make: what they hold now, replacing what was
/// known. Nothing for the reply when the active script is not FluxMail's,
/// and none for a JMAP account, whose reply is not in a script.
pub(super) fn sieve_events(
    storage: &dyn Storage,
    account: AccountId,
    scripts: &[SieveScript],
) -> Result<Vec<Event>, Error> {
    let jmap = matches!(
        storage.account(account)?.and_then(|stored| stored.settings),
        Some(ServerSettings::Jmap(_))
    );
    // A JMAP server names folders by id and keeps its identities and the
    // reply apart from the script.
    let (folders, naming) = if jmap {
        (
            Folders::of(storage, account, server_name)?,
            Naming::MailboxId,
        )
    } else {
        (Folders::of(storage, account, sieve_name)?, Naming::Name)
    };
    let info = if jmap {
        script::Account {
            identities: &[],
            folders: &[],
            ..folders.script_account()
        }
    } else {
        folders.script_account()
    };
    let (name, exists) = candidate(
        scripts
            .iter()
            .map(|script| (script.name.as_str(), script.active)),
    );
    let content = scripts
        .iter()
        .find(|script| exists && script.name == name)
        .map(|script| script.content.as_str());
    let state = match content {
        Some(content) => classify(content, &info, naming),
        None => State::Empty,
    };
    let (rules, editable, vacation) = match state {
        State::Foreign => (Vec::new(), false, None),
        State::Empty => (Vec::new(), true, Some(Vacation::default())),
        State::Ours(script) => (
            folders.mailbox_rules(script.rules)?,
            true,
            Some(script.vacation),
        ),
    };
    let mut events = vec![Event::RulesChanged {
        account,
        rules: RuleSet {
            host: if jmap {
                RuleHost::Server
            } else {
                RuleHost::Sieve
            },
            rules,
            editable,
        },
    }];
    if let Some(vacation) = vacation.filter(|_| !jmap) {
        events.push(Event::VacationChanged { account, vacation });
    }
    Ok(events)
}

/// What an account's active Sieve script is to FluxMail.
enum State {
    /// There is no script that could hold the rules yet (or it is blank).
    Empty,
    /// FluxMail wrote it: the rules and reply it holds.
    Ours(Script),
    /// Somebody else did, or FluxMail's was edited since: it must not be
    /// replaced.
    Foreign,
}

/// The script rules live in and its state.
struct Managed {
    name: String,
    state: State,
}

/// What a `save_script` call found and did on the server.
enum Outcome {
    Foreign,
    Refused(Refusal),
    Saved {
        scripts: Vec<SieveScript>,
        warnings: Vec<String>,
        name: String,
        activation: Result<(), RemoteError>,
    },
}

/// Reads the script FluxMail's rules live in: the active script, else the
/// one called [`SCRIPT_NAME`].
fn find_managed(
    session: &mut dyn SieveSession,
    account: &script::Account<'_>,
) -> Result<Managed, RemoteError> {
    let listing = session.list()?;
    let (name, exists) = candidate(
        listing
            .iter()
            .map(|(name, active)| (name.as_str(), *active)),
    );
    let state = if exists {
        classify(&session.get(&name)?, account, Naming::Name)
    } else {
        State::Empty
    };
    Ok(Managed { name, state })
}

/// The name of the script rules live in, and whether it exists: the active
/// script, else the one called [`SCRIPT_NAME`].
fn candidate<'a>(scripts: impl Iterator<Item = (&'a str, bool)> + Clone) -> (String, bool) {
    if let Some((name, _)) = scripts.clone().find(|(_, active)| *active) {
        return (name.to_owned(), true);
    }
    let exists = scripts.into_iter().any(|(name, _)| name == SCRIPT_NAME);
    (SCRIPT_NAME.to_owned(), exists)
}

fn classify(content: &str, account: &script::Account<'_>, naming: Naming) -> State {
    if content.trim().is_empty() {
        return State::Empty;
    }
    match script::parse_with(content, account, naming) {
        Some(script) => State::Ours(script),
        None => State::Foreign,
    }
}

fn none_yet() -> RuleSet {
    RuleSet {
        host: RuleHost::Unavailable,
        rules: Vec::new(),
        editable: false,
    }
}

fn unsupported(message: &str) -> Error {
    RemoteError::new(RemoteErrorKind::Unsupported, message).into()
}

fn foreign() -> Error {
    unsupported(
        "the account's active Sieve script was not written by FluxMail, and replacing it would lose it: turn it off or delete it first",
    )
}

fn refused(refusal: Refusal) -> Error {
    match refusal {
        Refusal::Unsupported(message) => unsupported(&message),
        Refusal::Invalid(message) => Error::InvalidRule(message),
    }
}

fn is_unsupported(error: &Error) -> bool {
    matches!(error, Error::Remote(remote) if remote.kind == RemoteErrorKind::Unsupported)
}

// ----------------------------------------------------------------- folders

/// The server's id for a folder, which is how a store names it.
fn server_name(remote: &str) -> String {
    remote.to_owned()
}

/// The UTF-8 name a Sieve `fileinto` takes for an IMAP folder. IMAP names a
/// folder in modified UTF-7 unless the session enabled `UTF8=ACCEPT`; a name
/// that is not valid modified UTF-7 is already UTF-8.
fn sieve_name(remote: &str) -> String {
    modified_utf7(remote).unwrap_or_else(|| remote.to_owned())
}

/// `name` in modified UTF-7, when that differs from it: what IMAP calls the
/// folder, and what a Sieve takes that reads names that way (Cyrus without
/// `sieve_utf8fileinto`).
fn utf7_name(name: &str) -> Option<String> {
    let direct = |ch: char| matches!(ch, ' '..='~');
    if name.chars().all(|ch| direct(ch) && ch != '&') {
        return None;
    }
    let mut encoded = String::new();
    let mut shifted = Vec::new();
    // The `None` at the end closes a shift the name ends in.
    for ch in name.chars().map(Some).chain([None]) {
        if let Some(ch) = ch
            && !direct(ch)
        {
            for unit in ch.encode_utf16(&mut [0; 2]) {
                shifted.extend_from_slice(&unit.to_be_bytes());
            }
            continue;
        }
        if !shifted.is_empty() {
            encoded.push('&');
            encoded.push_str(&STANDARD_NO_PAD.encode(&shifted).replace('/', ","));
            encoded.push('-');
            shifted.clear();
        }
        match ch {
            Some('&') => encoded.push_str("&-"),
            Some(ch) => encoded.push(ch),
            None => {}
        }
    }
    Some(encoded)
}

/// Decodes IMAP's modified UTF-7 (RFC 3501 section 5.1.3): `&` shifts to
/// base64 of UTF-16 (`,` for `/`) up to `-`, and `&-` is `&`.
fn modified_utf7(name: &str) -> Option<String> {
    let mut decoded = String::with_capacity(name.len());
    let mut rest = name;
    while let Some((plain, tail)) = rest.split_once('&') {
        decoded.push_str(plain);
        let (shifted, after) = tail.split_once('-')?;
        if shifted.is_empty() {
            decoded.push('&');
        } else {
            let bytes = STANDARD_NO_PAD.decode(shifted.replace(',', "/")).ok()?;
            let (pairs, rest) = bytes.as_chunks::<2>();
            if !rest.is_empty() {
                return None;
            }
            let units = pairs.iter().map(|pair| u16::from_be_bytes(*pair));
            for unit in char::decode_utf16(units) {
                decoded.push(unit.ok()?);
            }
        }
        rest = after;
    }
    decoded.push_str(rest);
    Some(decoded)
}

/// An account's folders, by [`MailboxId`] and by the host's name for them.
struct Folders {
    by_id: BTreeMap<MailboxId, String>,
    by_name: BTreeMap<String, MailboxId>,
    /// The trash folder, which `Delete` moves mail to.
    trash: Option<String>,
    /// The account's identities with their addresses.
    identities: Vec<(IdentityId, String)>,
    /// The same folders as a list, for a script to look them up in.
    listing: Vec<(MailboxId, String)>,
}

impl Folders {
    /// The folders mail can be filed in: those a server has and that hold
    /// messages. `name` turns a folder's `remote` into the host's name.
    fn of(
        storage: &dyn Storage,
        account: AccountId,
        name: fn(&str) -> String,
    ) -> Result<Self, Error> {
        let mut folders = Self {
            by_id: BTreeMap::new(),
            by_name: BTreeMap::new(),
            trash: None,
            identities: Vec::new(),
            listing: Vec::new(),
        };
        for stored in storage.mailboxes(Some(account))? {
            if stored.local || ops::is_placeholder(&stored.remote) || !stored.mailbox.selectable {
                continue;
            }
            let name = name(&stored.remote);
            if stored.mailbox.role == MailboxRole::Trash && folders.trash.is_none() {
                folders.trash = Some(name.clone());
            }
            folders.listing.push((stored.mailbox.id, name.clone()));
            folders.by_id.insert(stored.mailbox.id, name.clone());
            folders.by_name.insert(name, stored.mailbox.id);
        }
        folders.identities = storage
            .identities(Some(account))?
            .into_iter()
            .map(|identity| (identity.id, identity.address.as_str().to_owned()))
            .collect();
        Ok(folders)
    }

    /// What a script is written and read against about the account.
    fn script_account(&self) -> script::Account<'_> {
        script::Account {
            trash: self.trash.as_deref(),
            identities: &self.identities,
            folders: &self.listing,
        }
    }

    /// `rules` with the host's names for their folders. A folder the account
    /// does not have is [`Error::InvalidRule`].
    fn host_rules(&self, rules: Vec<Rule>) -> Result<Vec<ServerRule>, Error> {
        rules
            .into_iter()
            .map(|rule| {
                map_folders(rule, |id, who| {
                    self.by_id.get(&id).cloned().ok_or_else(|| {
                        Error::InvalidRule(format!(
                            "{who} files mail in mailbox {id}, which the account does not have or cannot file mail in"
                        ))
                    })
                })
            })
            .collect()
    }

    /// `rules` as the host keeps them, with the folders as [`MailboxId`]s. A
    /// folder this device has not synced (yet) cannot be named: the rules
    /// cannot be shown, and showing the rest would have the next change
    /// drop the one left out.
    fn mailbox_rules(&self, rules: Vec<ServerRule>) -> Result<Vec<Rule>, Error> {
        rules
            .into_iter()
            .map(|rule| {
                map_folders(rule, |name, who| {
                    self.by_name.get(&name).copied().ok_or_else(|| {
                        RemoteError::new(
                            RemoteErrorKind::Protocol,
                            format!(
                                "{who} files mail in {name:?}, a folder this device has not synced"
                            ),
                        )
                        .into()
                    })
                })
            })
            .collect()
    }
}

/// `rule` with `folder` applied to every folder it names; `folder` is told
/// which rule asks.
fn map_folders<F, G>(
    rule: Rule<F>,
    mut folder: impl FnMut(F, &str) -> Result<G, Error>,
) -> Result<Rule<G>, Error> {
    let who = if rule.name.is_empty() {
        "a rule".to_owned()
    } else {
        format!("rule {:?}", rule.name)
    };
    let Rule {
        id,
        name,
        enabled,
        all,
        conditions,
        actions,
        stop,
    } = rule;
    let actions = actions
        .into_iter()
        .map(|action| {
            Ok(match action {
                RuleAction::MoveTo(target) => RuleAction::MoveTo(folder(target, &who)?),
                RuleAction::CopyTo(target) => RuleAction::CopyTo(folder(target, &who)?),
                RuleAction::MarkRead => RuleAction::MarkRead,
                RuleAction::Flag => RuleAction::Flag,
                RuleAction::AddKeyword(keyword) => RuleAction::AddKeyword(keyword),
                RuleAction::Delete => RuleAction::Delete,
                RuleAction::Forward(address) => RuleAction::Forward(address),
                RuleAction::Reject(reason) => RuleAction::Reject(reason),
                RuleAction::Ereject(reason) => RuleAction::Ereject(reason),
                RuleAction::Discard => RuleAction::Discard,
                RuleAction::AddHeader { name, value, last } => {
                    RuleAction::AddHeader { name, value, last }
                }
                RuleAction::DeleteHeader { name, value } => {
                    RuleAction::DeleteHeader { name, value }
                }
                RuleAction::Notify { to, message } => RuleAction::Notify { to, message },
                RuleAction::Redirect(address) => RuleAction::Redirect(address),
                RuleAction::ForwardAsAttachment(address) => {
                    RuleAction::ForwardAsAttachment(address)
                }
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Rule {
        id,
        name,
        enabled,
        all,
        conditions,
        actions,
        stop,
    })
}
