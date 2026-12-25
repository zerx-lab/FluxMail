//! Setting up accounts, from a terminal or for an agent. The [`Person`] gives
//! the password either way: it never passes through the agent.

use std::{
    error::Error,
    io::{self, IsTerminal, Write},
};

use clap::{Args, Subcommand};
use fluxmail_proto::{
    Account, AccountId, Auth, Command as Change, EmailAddress, Endpoint, Event, Failure,
    FailureKind, ImapSettings, NewAccount, OAuthProvider, Pop3Retention, Pop3Settings, Query,
    Response, Security, ServerSettings, SyncState,
};

use crate::ipc::{Client, Events, unavailable};

/// How often a refused password may be typed again.
const TRIES: u32 = 3;

/// Whoever the account belongs to.
pub(crate) trait Person {
    /// Has them sign in at the provider's page.
    fn browse(&mut self, url: &str) -> Result<(), Failure>;
    /// Has them enter `code` at the provider's page, on any device.
    fn enter_code(&mut self, code: &str, url: &str) -> Result<(), Failure>;
    fn secret(&mut self, wanted: &Wanted<'_>) -> Result<String, Failure>;
    /// The engine's next event while they are at the provider's page; `None`
    /// once the engine is gone. Fails when the setup is called off: the
    /// engine announces nothing about a sign-in that was canceled.
    fn event(&mut self, events: &mut Events) -> Result<Option<Event>, Failure> {
        Ok(events.next_blocking())
    }
}

/// What a secret is needed for.
pub(crate) struct Wanted<'a> {
    pub(crate) address: &'a EmailAddress,
    pub(crate) settings: &'a ServerSettings,
    /// The servers were named by whoever asked for the setup, not looked up.
    pub(crate) given: bool,
    /// Why the server did not take the last one.
    pub(crate) refused: Option<&'a Failure>,
}

/// The person at the terminal.
pub(crate) struct Terminal;

impl Person for Terminal {
    fn browse(&mut self, url: &str) -> Result<(), Failure> {
        show(&format!(
            "Sign in in the browser. If none opens, go to:\n{url}"
        ))?;
        open_browser(url);
        Ok(())
    }

    fn enter_code(&mut self, code: &str, url: &str) -> Result<(), Failure> {
        show(&format!("Enter the code {code} at {url}"))
    }

    fn secret(&mut self, wanted: &Wanted<'_>) -> Result<String, Failure> {
        if let Some(refused) = wanted.refused {
            show(&format!("The server refused it: {refused}"))?;
        } else if let Some(Guidance { en, url, .. }) = guidance(wanted.settings) {
            show(&format!("{en} {url}"))?;
        }
        ask_secret(if wanted.settings.auth() == Auth::Token {
            "API token: "
        } else {
            "Password or app password: "
        })
        .map_err(|error| unavailable(format!("cannot read the password: {error}")))
    }
}

pub(crate) fn open_browser(url: &str) {
    if let Err(error) = open::that_detached(url) {
        log::warn!("no browser opened: {error}");
    }
}

#[derive(Subcommand)]
pub(crate) enum Command {
    /// Add an account and sign it in
    Add(Add),
    /// List the accounts and how their last sync went
    List,
    /// Sign an account in again, with a new password or a new grant
    Login {
        address: String,
        /// Sign in with a code entered on any device (Microsoft)
        #[arg(long)]
        device_code: bool,
    },
    /// Remove an account, its local mail and its credentials
    Remove { address: String },
}

#[derive(Args, Default)]
pub(crate) struct Add {
    /// The mail address; asked for when left out
    pub(crate) address: Option<String>,
    /// The sender name recipients see
    #[arg(long, default_value = "")]
    pub(crate) name: String,
    /// Sign in with an app password over IMAP where the provider would
    /// otherwise use its web sign-in, such as Gmail
    #[arg(long, conflicts_with_all = ["incoming", "device_code"])]
    pub(crate) app_password: bool,
    /// The IMAP server as HOST[:PORT], instead of looking the servers up.
    /// Port 143 uses STARTTLS, any other TLS
    #[arg(
        long,
        value_name = "HOST[:PORT]",
        requires = "smtp",
        group = "incoming"
    )]
    pub(crate) imap: Option<String>,
    /// The POP3 server as HOST[:PORT], for a mailbox without IMAP: only the
    /// inbox is seen. Port 110 uses STARTTLS, any other TLS
    #[arg(
        long,
        value_name = "HOST[:PORT]",
        requires = "smtp",
        group = "incoming"
    )]
    pub(crate) pop3: Option<String>,
    /// The SMTP server as HOST[:PORT]. Ports 25 and 587 use STARTTLS, any
    /// other TLS
    #[arg(long, value_name = "HOST[:PORT]", requires = "incoming")]
    pub(crate) smtp: Option<String>,
    /// The login name, when it is not the address
    #[arg(long, requires = "incoming")]
    pub(crate) username: Option<String>,
    /// Sign in with a code entered on any device (Microsoft)
    #[arg(long)]
    pub(crate) device_code: bool,
}

pub(crate) fn run(
    client: &Client,
    command: Command,
    person: &mut dyn Person,
) -> Result<(), Box<dyn Error>> {
    match command {
        Command::Add(add) => {
            let address = match &add.address {
                Some(address) => address.clone(),
                None => {
                    write!(io::stdout(), "Mail address: ")?;
                    io::stdout().flush()?;
                    read_line()?
                }
            };
            let address = EmailAddress::parse(address.trim())?;
            say(&self::add(client, &add, &address, person)?)
        }
        Command::List => list(client),
        Command::Login {
            address,
            device_code,
        } => {
            let address = EmailAddress::parse(&address)?;
            say(&sign_in_again(client, &address, device_code, person)?)
        }
        Command::Remove { address } => {
            let account = find(client, &address)?;
            client.execute(Change::RemoveAccount { id: account.id })?;
            say(&format!("Removed {address}."))
        }
    }
}

fn say(line: &str) -> Result<(), Box<dyn Error>> {
    writeln!(io::stdout(), "{line}")?;
    Ok(())
}

pub(crate) fn accounts(client: &Client) -> Result<Vec<Account>, Failure> {
    match client.query(Query::Accounts)? {
        Response::Accounts(accounts) => Ok(accounts),
        _ => Err(unavailable("the engine did not list the accounts")),
    }
}

pub(crate) fn named(accounts: Vec<Account>, address: &str) -> Option<Account> {
    accounts
        .into_iter()
        .find(|account| account.address.as_str().eq_ignore_ascii_case(address))
}

fn find(client: &Client, address: &str) -> Result<Account, Box<dyn Error>> {
    named(accounts(client)?, address).ok_or_else(|| format!("there is no account {address}").into())
}

fn list(client: &Client) -> Result<(), Box<dyn Error>> {
    let accounts = accounts(client)?;
    if accounts.is_empty() {
        return say("No accounts. Add one with `fluxmail-mcp account add ADDRESS`.");
    }
    let states = match client.query(Query::SyncStates)? {
        Response::SyncStates(states) => states,
        _ => Vec::new(),
    };
    for account in accounts {
        let state = states
            .iter()
            .find(|state| state.account == account.id)
            .map_or_else(String::new, |state| describe(&state.state));
        let protocol = account.settings.as_ref().map_or("-", protocol);
        say(&format!("{}\t{protocol}\t{state}", account.address))?;
    }
    Ok(())
}

pub(crate) fn protocol(settings: &ServerSettings) -> &'static str {
    match settings {
        ServerSettings::Imap(_) => "imap",
        ServerSettings::Pop3(_) => "pop3",
        ServerSettings::Jmap(_) => "jmap",
        ServerSettings::Graph(_) => "graph",
        ServerSettings::Gmail(_) => "gmail",
    }
}

pub(crate) fn describe(state: &SyncState) -> String {
    match state {
        SyncState::NotConfigured => "not signed in".to_owned(),
        SyncState::Syncing => "syncing".to_owned(),
        SyncState::Idle => "up to date".to_owned(),
        SyncState::Failed(failure) => format!("failed: {failure}"),
    }
}

/// Reads `HOST[:PORT]`; `starttls` are the ports that begin in the clear.
fn endpoint(text: &str, port: u16, starttls: &[u16]) -> Result<Endpoint, String> {
    let (host, port) = match text.rsplit_once(':') {
        Some((host, given)) => (
            host,
            given
                .parse()
                .map_err(|_| format!("{given} is not a port number"))?,
        ),
        None => (text, port),
    };
    if host.is_empty() {
        return Err(format!("{text} names no server"));
    }
    Ok(Endpoint {
        host: host.to_owned(),
        port,
        security: if starttls.contains(&port) {
            Security::StartTls
        } else {
            Security::Tls
        },
    })
}

/// The ways to reach the account, best first: the servers given, else those
/// discovery finds.
pub(crate) fn candidates(
    client: &Client,
    add: &Add,
    address: &EmailAddress,
) -> Result<Vec<ServerSettings>, Box<dyn Error>> {
    if let (Some(pop3), Some(smtp)) = (&add.pop3, &add.smtp) {
        return Ok(vec![ServerSettings::Pop3(Pop3Settings {
            incoming: endpoint(pop3, 995, &[110])?,
            outgoing: endpoint(smtp, 465, &[25, 587])?,
            username: add
                .username
                .clone()
                .unwrap_or_else(|| address.as_str().to_owned()),
            auth: Auth::Password,
            retention: Pop3Retention::Keep,
            sieve: None,
        })]);
    }
    if let (Some(imap), Some(smtp)) = (&add.imap, &add.smtp) {
        return Ok(vec![ServerSettings::Imap(ImapSettings {
            incoming: endpoint(imap, 993, &[143])?,
            outgoing: endpoint(smtp, 465, &[25, 587])?,
            username: add
                .username
                .clone()
                .unwrap_or_else(|| address.as_str().to_owned()),
            auth: Auth::Password,
            sieve: None,
        })]);
    }
    let found = match client.query(Query::ServerSettings {
        address: address.clone(),
    })? {
        Response::ServerSettings(found) => found,
        _ => Vec::new(),
    };
    if found.is_empty() {
        return Err(format!(
            "no servers are known for {address}; name its IMAP and SMTP servers (imap, smtp)"
        )
        .into());
    }
    if !add.app_password {
        return Ok(found);
    }
    let found: Vec<_> = found
        .into_iter()
        .filter_map(|settings| with_password(settings, address))
        .collect();
    if found.is_empty() {
        return Err(format!("the provider of {address} takes no app password").into());
    }
    Ok(found)
}

/// The same mailbox reached with a password instead of a web sign-in.
fn with_password(settings: ServerSettings, address: &EmailAddress) -> Option<ServerSettings> {
    let tls = |host: &str, port| Endpoint {
        host: host.to_owned(),
        port,
        security: Security::Tls,
    };
    match settings {
        ServerSettings::Imap(imap) => Some(ServerSettings::Imap(ImapSettings {
            auth: Auth::Password,
            ..imap
        })),
        ServerSettings::Pop3(pop3) => Some(ServerSettings::Pop3(Pop3Settings {
            auth: Auth::Password,
            ..pop3
        })),
        // Gmail's own interface takes no password; its IMAP servers do.
        ServerSettings::Gmail(_) => Some(ServerSettings::Imap(ImapSettings {
            incoming: tls("imap.gmail.com", 993),
            outgoing: tls("smtp.gmail.com", 465),
            username: address.as_str().to_owned(),
            auth: Auth::Password,
            sieve: None,
        })),
        ServerSettings::Jmap(_) | ServerSettings::Graph(_) => None,
    }
}

/// Where a secret goes.
pub(crate) fn servers(settings: &ServerSettings) -> Vec<String> {
    let mut servers = match settings {
        ServerSettings::Imap(imap) => vec![&imap.incoming.host, &imap.outgoing.host],
        ServerSettings::Pop3(pop3) => vec![&pop3.incoming.host, &pop3.outgoing.host],
        ServerSettings::Jmap(jmap) => vec![&jmap.session_url],
        ServerSettings::Graph(_) | ServerSettings::Gmail(_) => Vec::new(),
    };
    servers.dedup();
    servers.into_iter().cloned().collect()
}

/// What to enter where a provider refuses its own sign-in password, and where
/// to get it.
#[derive(Clone, Copy)]
pub(crate) struct Guidance {
    pub(crate) en: &'static str,
    pub(crate) zh: &'static str,
    pub(crate) url: &'static str,
}

pub(crate) fn guidance(settings: &ServerSettings) -> Option<Guidance> {
    let host = match settings {
        ServerSettings::Imap(imap) => &imap.incoming.host,
        ServerSettings::Pop3(pop3) => &pop3.incoming.host,
        ServerSettings::Jmap(_) | ServerSettings::Graph(_) | ServerSettings::Gmail(_) => {
            return None;
        }
    };
    let netease = |url| Guidance {
        en: "NetEase Mail takes an authorization code (授权码), not the sign-in password. Turn \
             on IMAP/SMTP in the settings of the web mail to get one:",
        zh: "网易邮箱要填授权码，不是登录密码。在网页版邮箱的设置里开启 IMAP/SMTP 服务后获取:",
        url,
    };
    match host.as_str() {
        "imap.qq.com" | "pop.qq.com" => Some(Guidance {
            en: "QQ Mail takes an authorization code (授权码), not the QQ password. Turn on \
                 IMAP/SMTP in the settings of the web mail to get one:",
            zh: "QQ 邮箱要填授权码，不是 QQ 密码。在网页版邮箱的设置里开启 IMAP/SMTP 服务后获取:",
            url: "https://mail.qq.com",
        }),
        "imap.163.com" | "pop.163.com" => Some(netease("https://mail.163.com")),
        "imap.126.com" | "pop.126.com" => Some(netease("https://mail.126.com")),
        "imap.yeah.net" | "pop.yeah.net" => Some(netease("https://www.yeah.net")),
        "imap.gmail.com" | "pop.gmail.com" => Some(Guidance {
            en: "Gmail takes an app password, not the Google password. It needs 2-Step \
                 Verification. Make one at:",
            zh: "Gmail 要填应用专用密码，不是 Google 密码，需要先开启两步验证。在这里生成:",
            url: "https://myaccount.google.com/apppasswords",
        }),
        "imap.mail.me.com" => Some(Guidance {
            en: "iCloud takes an app-specific password, not the Apple password. Make one at:",
            zh: "iCloud 要填 App 专用密码，不是 Apple 账户密码。在这里生成:",
            url: "https://account.apple.com",
        }),
        _ => None,
    }
}

/// Sets the account up and says so; undoes everything when that fails, unless
/// another session has set the account up by then.
pub(crate) fn add(
    client: &Client,
    add: &Add,
    address: &EmailAddress,
    person: &mut dyn Person,
) -> Result<String, Box<dyn Error>> {
    let candidates = candidates(client, add, address)?;
    let mut events = client.events()?;
    // A setup that was interrupted left the account without servers.
    let id = match named(accounts(client)?, address.as_str()) {
        Some(account) if account.settings.is_some() => {
            return Err(format!(
                "{address} is already set up; to renew its password, sign it in again"
            )
            .into());
        }
        Some(account) => account.id,
        None => {
            client.execute(Change::AddAccount(NewAccount {
                display_name: add.name.clone(),
                address: address.clone(),
            }))?;
            find(client, address.as_str())?.id
        }
    };
    let login = Login {
        account: id,
        address,
        given: add.smtp.is_some(),
        device_code: add.device_code,
    };
    let mut refused = None;
    for settings in &candidates {
        let Err(failure) = sign_in(client, &mut events, &login, settings, person) else {
            return Ok(format!("Added {address}. Its mail is being downloaded."));
        };
        // This build cannot sign in this way: another may work.
        let passes = matches!(settings.auth(), Auth::OAuth2(_))
            && matches!(
                failure.kind,
                FailureKind::Unavailable | FailureKind::Unsupported
            );
        refused = Some(failure);
        if !passes {
            break;
        }
    }
    // The engine is shared: an account without servers is everybody's to
    // finish, and one that was finished is no longer this setup's to undo.
    match accounts(client).map(|known| named(known, address.as_str())) {
        Ok(Some(account)) if account.settings.is_some() => {
            return Ok(format!(
                "{address} is set up: another session finished it meanwhile."
            ));
        }
        Ok(Some(account)) if account.id == id => {
            for undo in [
                Change::CancelAuthorization { account: id },
                Change::RemoveAccount { id },
            ] {
                if let Err(failure) = client.execute(undo) {
                    log::warn!("cannot undo the setup of {address}: {failure}");
                }
            }
        }
        Ok(_) => {}
        Err(failure) => log::warn!("cannot undo the setup of {address}: {failure}"),
    }
    let hint = if candidates
        .iter()
        .any(|settings| matches!(settings.auth(), Auth::OAuth2(_)))
    {
        "; if the provider issues app passwords, try again with one (--app-password, app_password)"
    } else {
        ""
    };
    Err(match refused {
        Some(failure) => format!("cannot sign {address} in: {failure}{hint}"),
        None => format!("cannot sign {address} in"),
    }
    .into())
}

/// Signs an account in that is set up already.
pub(crate) fn sign_in_again(
    client: &Client,
    address: &EmailAddress,
    device_code: bool,
    person: &mut dyn Person,
) -> Result<String, Box<dyn Error>> {
    let account = find(client, address.as_str())?;
    let settings = account
        .settings
        .ok_or_else(|| format!("{address} is not set up yet; add it again"))?;
    let login = Login {
        account: account.id,
        address,
        given: false,
        device_code,
    };
    sign_in(client, &mut client.events()?, &login, &settings, person)?;
    Ok(format!("Signed {address} in."))
}

struct Login<'a> {
    account: AccountId,
    address: &'a EmailAddress,
    given: bool,
    device_code: bool,
}

fn sign_in(
    client: &Client,
    events: &mut Events,
    login: &Login<'_>,
    settings: &ServerSettings,
    person: &mut dyn Person,
) -> Result<(), Failure> {
    let auth = settings.auth();
    if let Auth::OAuth2(provider) = &auth {
        authorize(client, events, login, provider, settings, person)?;
    }
    // The engine logs in before it keeps anything.
    let configure = |secret| {
        client.execute(Change::ConfigureAccount {
            id: login.account,
            settings: settings.clone(),
            secret,
        })
    };
    if !auth.takes_secret() {
        return configure(None);
    }
    let mut refused = None;
    let mut tries = 0;
    loop {
        let secret = person.secret(&Wanted {
            address: login.address,
            settings,
            given: login.given,
            refused: refused.as_ref(),
        })?;
        let refusal = match configure(Some(secret)) {
            Err(failure) if failure.kind == FailureKind::Unauthenticated => failure,
            outcome => return outcome,
        };
        tries += 1;
        if tries == TRIES {
            return Err(refusal);
        }
        refused = Some(refusal);
    }
}

fn show(text: &str) -> Result<(), Failure> {
    writeln!(io::stdout(), "{text}")
        .map_err(|error| unavailable(format!("cannot write to the terminal: {error}")))
}

/// Asks without echo on a terminal; reads a line when input is piped.
fn ask_secret(prompt: &str) -> io::Result<String> {
    if io::stdin().is_terminal() {
        rpassword::prompt_password(prompt)
    } else {
        read_line()
    }
}

fn read_line() -> io::Result<String> {
    let mut line = String::new();
    if io::stdin().read_line(&mut line)? == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
}

/// Has the person sign in and waits for the provider's answer.
fn authorize(
    client: &Client,
    events: &mut Events,
    login: &Login<'_>,
    provider: &OAuthProvider,
    settings: &ServerSettings,
    person: &mut dyn Person,
) -> Result<(), Failure> {
    let account = login.account;
    let provider = provider.clone();
    let settings = Some(settings.clone());
    client.execute(if login.device_code {
        Change::AuthorizeWithDeviceCode {
            account,
            provider,
            settings,
        }
    } else {
        Change::Authorize {
            account,
            provider,
            settings,
        }
    })?;
    loop {
        let event = match person.event(events) {
            Ok(Some(event)) => event,
            Ok(None) => return Err(unavailable("the mail engine stopped during the sign-in")),
            Err(called_off) => {
                // It may have begun after whoever called it off canceled it.
                if let Err(failure) = client.execute(Change::CancelAuthorization { account }) {
                    log::warn!("cannot cancel the sign-in of {}: {failure}", login.address);
                }
                return Err(called_off);
            }
        };
        match event {
            Event::AuthorizationRequested {
                account: id, url, ..
            } if id == account => person.browse(&url)?,
            Event::DeviceCodeIssued {
                account: id,
                user_code,
                verification_uri,
                ..
            } if id == account => person.enter_code(&user_code, &verification_uri)?,
            Event::AuthorizationCompleted { account: id, .. } if id == account => return Ok(()),
            Event::AuthorizationFailed {
                account: id,
                failure,
            } if id == account => return Err(failure),
            _ => {}
        }
    }
}
