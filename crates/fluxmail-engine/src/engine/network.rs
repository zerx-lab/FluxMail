//! Network settings: the proxy, the certificate authorities and the pins
//! every connection uses, and a look at a server's certificates.

use fluxmail_proto::{
    CertificateInfo, CertificatePin, Endpoint, Event, NetworkSettings, NewProxy, Proxy, ProxyLogin,
    ServerProtocol,
};

use super::Engine;
use crate::driver::credentials::{check_server, check_username};
use crate::shared::Shared;
use crate::{Error, NetworkConfig, SecretSlot, StoredNetwork};

impl Engine {
    pub(super) fn network_settings(&self) -> Result<NetworkSettings, Error> {
        Ok(settings(self.shared.lock()?.network()?))
    }

    pub(super) fn server_certificate(
        &self,
        protocol: ServerProtocol,
        endpoint: &Endpoint,
    ) -> Result<Vec<CertificateInfo>, Error> {
        check_server(&endpoint.host, endpoint.port)?;
        Ok(self
            .shared
            .network
            .server_certificates(protocol, endpoint)?)
    }

    pub(super) fn set_proxy(&self, proxy: Option<NewProxy>) -> Result<(), Error> {
        let shared = &self.shared;
        let stored = proxy.as_ref().map(stored_proxy).transpose()?;
        let _serial = shared.network_changes.lock().map_err(|_| Error::Poisoned)?;
        // The password goes in first: settings without it would fail every
        // connection, and a failed change puts the old one back.
        let slot = SecretSlot::ProxyPassword;
        let previous = shared.secrets.get(slot)?;
        match proxy.as_ref().and_then(|proxy| proxy.login.as_ref()) {
            Some(login) => shared.secrets.set(slot, &login.password)?,
            None => shared.secrets.delete(slot)?,
        }
        let kept = shared
            .lock()
            .and_then(|mut storage| Ok(storage.set_proxy(stored.as_ref())?));
        if let Err(error) = kept {
            let restored = match previous {
                Some(previous) => shared.secrets.set(slot, &previous),
                None => shared.secrets.delete(slot),
            };
            if let Err(restore) = restored {
                log::warn!("cannot restore the proxy password: {restore}");
            }
            return Err(error);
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
        let shared = &self.shared;
        let host = pin_host(host);
        check_server(&host, port)?;
        let pin = CertificatePin {
            host,
            port,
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
    let password = match &stored.proxy {
        Some(Proxy {
            username: Some(_), ..
        }) => shared.secrets.get(SecretSlot::ProxyPassword)?,
        _ => None,
    };
    let proxy = stored.proxy.as_ref().map(|proxy| NewProxy {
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
                    "the proxy has a login name but its password is not in the secret store"
                );
                None
            }
            (None, _) => None,
        },
    });
    shared.network.apply(&NetworkConfig {
        proxy,
        authorities: stored
            .authorities
            .iter()
            .map(|authority| authority.der.clone())
            .collect(),
        pins: stored.pins.clone(),
    });
    Ok(settings(stored))
}

fn settings(stored: StoredNetwork) -> NetworkSettings {
    NetworkSettings {
        proxy: stored.proxy,
        authorities: stored
            .authorities
            .into_iter()
            .map(|authority| authority.info)
            .collect(),
        pins: stored.pins,
    }
}

/// The proxy as stored (its password lives in the secret store), after the
/// checks that settings need before a connection is tried.
fn stored_proxy(proxy: &NewProxy) -> Result<Proxy, Error> {
    check_server(&proxy.host, proxy.port)?;
    if let Some(login) = &proxy.login {
        check_username(&login.username)?;
        if login.password.is_empty() {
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

/// A SHA-256 as 64 hexadecimal digits, which may be separated by colons or
/// spaces, in any case; uppercase without separators.
fn fingerprint(text: &str) -> Result<String, Error> {
    let digits: String = text
        .chars()
        .filter(|ch| !matches!(ch, ':' | ' '))
        .map(|ch| ch.to_ascii_uppercase())
        .collect();
    if digits.len() == 64 && digits.chars().all(|ch| ch.is_ascii_hexdigit()) {
        Ok(digits)
    } else {
        Err(Error::InvalidFingerprint)
    }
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
