//! Network settings: the proxy, the certificate authorities and the pins
//! every connection uses, and a look at a server's certificates.

use fluxmail_proto::{
    AccountId, CertificateInfo, CertificatePin, Endpoint, Event, NetworkSettings, NewProxy,
    NewProxyRoute, PinKind, Proxy, ProxyKind, ProxyLogin, ProxyMode, ProxyRoute, RevocationPolicy,
    ServerProtocol,
};

use super::Engine;
use super::trust::fingerprint;
use crate::driver::credentials::{check_server, check_username};
use crate::shared::Shared;
use crate::{Error, NetworkConfig, NetworkOptions, SecretSlot, StoredNetwork};

impl Engine {
    pub(super) fn network_settings(&self) -> Result<NetworkSettings, Error> {
        Ok(settings(self.shared.lock()?.network()?))
    }

    pub(super) fn server_certificate(
        &self,
        protocol: ServerProtocol,
        endpoint: &Endpoint,
        account: Option<AccountId>,
    ) -> Result<Vec<CertificateInfo>, Error> {
        check_server(&endpoint.host, endpoint.port)?;
        if let Some(id) = account
            && self.shared.lock()?.account(id)?.is_none()
        {
            return Err(Error::AccountNotFound(id));
        }
        let _scope = account.map(|id| self.shared.network.enter(id));
        Ok(self
            .shared
            .network
            .server_certificates(protocol, endpoint)?)
    }

    pub(super) fn set_proxy(&self, proxy: Option<NewProxy>) -> Result<(), Error> {
        let shared = &self.shared;
        let stored = proxy.as_ref().map(stored_proxy).transpose()?;
        let _serial = shared.network_changes.lock().map_err(|_| Error::Poisoned)?;
        keep_with_password(
            shared,
            SecretSlot::ProxyPassword,
            proxy.as_ref().and_then(secret_login),
            || {
                shared
                    .lock()
                    .and_then(|mut storage| Ok(storage.set_proxy(stored.as_ref())?))
            },
        )?;
        apply_and_announce(shared)
    }

    pub(super) fn set_proxy_mode(&self, mode: ProxyMode) -> Result<(), Error> {
        self.change_options(|options| options.mode = mode)
    }

    pub(super) fn set_proxy_bypass(&self, rules: Vec<String>) -> Result<(), Error> {
        let rules: Vec<String> = rules.iter().map(|rule| rule.trim().to_owned()).collect();
        self.shared
            .network
            .check_bypass(&rules)
            .map_err(Error::InvalidBypass)?;
        self.change_options(|options| options.bypass = rules)
    }

    pub(super) fn set_revocation_policy(&self, policy: RevocationPolicy) -> Result<(), Error> {
        self.change_options(|options| options.revocation = policy)
    }

    pub(super) fn set_account_proxy(
        &self,
        account: AccountId,
        route: Option<NewProxyRoute>,
    ) -> Result<(), Error> {
        let shared = &self.shared;
        let stored = match &route {
            None => None,
            Some(NewProxyRoute::Direct) => Some(ProxyRoute::Direct),
            Some(NewProxyRoute::System) => Some(ProxyRoute::System),
            Some(NewProxyRoute::Proxy(proxy)) => Some(ProxyRoute::Proxy(stored_proxy(proxy)?)),
        };
        let login = match &route {
            Some(NewProxyRoute::Proxy(proxy)) => secret_login(proxy),
            _ => None,
        };
        let _serial = shared.network_changes.lock().map_err(|_| Error::Poisoned)?;
        if shared.lock()?.account(account)?.is_none() {
            return Err(Error::AccountNotFound(account));
        }
        keep_with_password(
            shared,
            SecretSlot::AccountProxyPassword(account),
            login,
            || {
                shared.lock().and_then(|mut storage| {
                    Ok(storage.set_account_proxy(account, stored.as_ref())?)
                })
            },
        )?;
        apply_and_announce(shared)
    }

    /// Changes the options kept besides the proxy and publishes the result.
    fn change_options(&self, change: impl FnOnce(&mut NetworkOptions)) -> Result<(), Error> {
        let shared = &self.shared;
        let _serial = shared.network_changes.lock().map_err(|_| Error::Poisoned)?;
        {
            let mut storage = shared.lock()?;
            let mut options = storage.network()?.options;
            let before = options.clone();
            change(&mut options);
            if options != before {
                storage.set_network_options(&options)?;
            }
        }
        apply_and_announce(shared)
    }

    pub(super) fn add_trusted_certificate(&self, pem: &str) -> Result<(), Error> {
        let shared = &self.shared;
        let authorities = shared
            .network
            .read_authorities(pem)
            .map_err(Error::InvalidCertificate)?;
        if authorities.is_empty() {
            return Err(Error::InvalidCertificate(
                "the text holds no certificate".to_owned(),
            ));
        }
        let _serial = shared.network_changes.lock().map_err(|_| Error::Poisoned)?;
        {
            let mut storage = shared.lock()?;
            for authority in &authorities {
                storage.put_authority(authority)?;
            }
        }
        apply_and_announce(shared)
    }

    pub(super) fn remove_trusted_certificate(&self, sha256: &str) -> Result<(), Error> {
        let shared = &self.shared;
        let digest = fingerprint(sha256)?;
        let _serial = shared.network_changes.lock().map_err(|_| Error::Poisoned)?;
        if !shared.lock()?.delete_authority(&digest)? {
            return Err(Error::AuthorityNotFound(digest));
        }
        apply_and_announce(shared)
    }

    pub(super) fn pin_certificate(&self, host: &str, port: u16, sha256: &str) -> Result<(), Error> {
        self.pin(host, port, sha256, PinKind::Certificate)
    }

    pub(super) fn pin_public_key(&self, host: &str, port: u16, sha256: &str) -> Result<(), Error> {
        self.pin(host, port, sha256, PinKind::PublicKey)
    }

    fn pin(&self, host: &str, port: u16, sha256: &str, kind: PinKind) -> Result<(), Error> {
        let shared = &self.shared;
        let host = pin_host(host);
        check_server(&host, port)?;
        let pin = CertificatePin {
            host,
            port,
            kind,
            sha256: fingerprint(sha256)?,
        };
        let _serial = shared.network_changes.lock().map_err(|_| Error::Poisoned)?;
        shared.lock()?.put_pin(&pin)?;
        apply_and_announce(shared)
    }

    pub(super) fn unpin_certificate(&self, host: &str, port: u16) -> Result<(), Error> {
        let shared = &self.shared;
        let host = pin_host(host);
        let _serial = shared.network_changes.lock().map_err(|_| Error::Poisoned)?;
        if !shared.lock()?.delete_pin(&host, port)? {
            return Err(Error::PinNotFound { host, port });
        }
        apply_and_announce(shared)
    }

    pub(super) fn remove_pin(&self, host: &str, port: u16, sha256: &str) -> Result<(), Error> {
        let shared = &self.shared;
        let host = pin_host(host);
        let digest = fingerprint(sha256)?;
        let _serial = shared.network_changes.lock().map_err(|_| Error::Poisoned)?;
        if !shared.lock()?.delete_pin_digest(&host, port, &digest)? {
            return Err(Error::PinNotFound { host, port });
        }
        apply_and_announce(shared)
    }
}

/// Keeps the password of a proxy login in `slot` (or forgets it with no
/// login), then runs `keep`; a failure puts the old password back. The
/// password goes in first: settings without it would fail every connection.
fn keep_with_password(
    shared: &Shared,
    slot: SecretSlot,
    login: Option<&ProxyLogin>,
    keep: impl FnOnce() -> Result<(), Error>,
) -> Result<(), Error> {
    let previous = shared.secrets.get(slot)?;
    match login {
        Some(login) => shared.secrets.set(slot, &login.password)?,
        None => shared.secrets.delete(slot)?,
    }
    if let Err(error) = keep() {
        let restored = match previous {
            Some(previous) => shared.secrets.set(slot, &previous),
            None => shared.secrets.delete(slot),
        };
        if let Err(restore) = restored {
            log::warn!("cannot restore the proxy password: {restore}");
        }
        return Err(error);
    }
    Ok(())
}

/// Hands the stored settings to the network layer, as at start-up: the
/// engine's connections follow what was kept before. A failure leaves them
/// direct and system-trusted, and is logged.
pub(crate) fn restore(shared: &Shared) {
    if let Err(error) = apply(shared) {
        log::error!("cannot apply the stored network settings: {error}");
    }
}

fn apply_and_announce(shared: &Shared) -> Result<(), Error> {
    let settings = apply(shared)?;
    shared
        .lock()?
        .publish(Event::NetworkSettingsChanged(settings));
    Ok(())
}

/// Reads what is stored and the proxy's password (the storage is free while
/// the secret store answers) and makes the network layer use it. The caller
/// holds [`Shared::network_changes`], or is the engine starting.
fn apply(shared: &Shared) -> Result<NetworkSettings, Error> {
    let stored = shared.lock()?.network()?;
    let proxy = match &stored.proxy {
        Some(proxy) => Some(with_password(proxy, || {
            shared.secrets.get(SecretSlot::ProxyPassword)
        })?),
        None => None,
    };
    let mut accounts = Vec::with_capacity(stored.account_proxies.len());
    for entry in &stored.account_proxies {
        let route = match &entry.route {
            ProxyRoute::Direct => NewProxyRoute::Direct,
            ProxyRoute::System => NewProxyRoute::System,
            ProxyRoute::Proxy(proxy) => NewProxyRoute::Proxy(with_password(proxy, || {
                shared
                    .secrets
                    .get(SecretSlot::AccountProxyPassword(entry.account))
            })?),
        };
        accounts.push((entry.account, route));
    }
    shared.network.apply(&NetworkConfig {
        proxy,
        mode: stored.options.mode,
        bypass: stored.options.bypass.clone(),
        accounts,
        authorities: stored
            .authorities
            .iter()
            .map(|authority| authority.der.clone())
            .collect(),
        pins: stored.pins.clone(),
        revocation: stored.options.revocation,
    });
    Ok(settings(stored))
}

/// The stored proxy with its login, when it has one and the secret store
/// has the password (asked only for a proxy that has a login name).
fn with_password(
    proxy: &Proxy,
    password: impl FnOnce() -> Result<Option<String>, crate::SecretsError>,
) -> Result<NewProxy, Error> {
    let password = match &proxy.username {
        Some(_) if proxy.kind == ProxyKind::Socks4 => Some(String::new()),
        Some(_) => password()?,
        None => None,
    };
    Ok(NewProxy {
        kind: proxy.kind,
        host: proxy.host.clone(),
        port: proxy.port,
        login: match (&proxy.username, password) {
            (Some(username), Some(password)) => Some(ProxyLogin {
                username: username.clone(),
                password,
            }),
            (Some(_), None) => {
                log::warn!(
                    "the proxy {}:{} has a login name but its password is not in the secret store",
                    proxy.host,
                    proxy.port
                );
                None
            }
            (None, _) => None,
        },
    })
}

fn settings(stored: StoredNetwork) -> NetworkSettings {
    NetworkSettings {
        proxy: stored.proxy,
        mode: stored.options.mode,
        bypass: stored.options.bypass,
        accounts: stored.account_proxies,
        authorities: stored
            .authorities
            .into_iter()
            .map(|authority| authority.info)
            .collect(),
        pins: stored.pins,
        revocation: stored.options.revocation,
    }
}

/// The login whose password goes to the secret store. SOCKS4 has a user id
/// and no password, so there is nothing of it to keep.
fn secret_login(proxy: &NewProxy) -> Option<&ProxyLogin> {
    proxy
        .login
        .as_ref()
        .filter(|_| proxy.kind != ProxyKind::Socks4)
}

/// The proxy as stored (its password lives in the secret store), after the
/// checks that settings need before a connection is tried.
fn stored_proxy(proxy: &NewProxy) -> Result<Proxy, Error> {
    check_server(&proxy.host, proxy.port)?;
    if let Some(login) = &proxy.login {
        check_username(&login.username)?;
        if login.password.is_empty() && proxy.kind != ProxyKind::Socks4 {
            return Err(Error::EmptyPassword);
        }
    }
    Ok(Proxy {
        kind: proxy.kind,
        host: proxy.host.clone(),
        port: proxy.port,
        username: proxy.login.as_ref().map(|login| login.username.clone()),
    })
}

/// Hosts are case-insensitive, may end in a dot and may be an IPv6 address
/// in brackets.
fn pin_host(host: &str) -> String {
    let host = host.trim();
    let host = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host);
    host.trim_end_matches('.').to_ascii_lowercase()
}

#[cfg(test)]
mod tests;
