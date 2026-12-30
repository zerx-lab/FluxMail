//! Publishing the person's own public keys: the keyservers the person
//! chose, and a key's way to one of them or, by mail, to the Web Key
//! Directory of an address's domain (see [`wks`](super::wks)).
//!
//! Only the public part leaves the engine: it is what [`Crypto::export`]
//! makes of a key's public bytes, and a key is refused unless it is one of
//! the person's own that names an address of its own account.

use std::collections::BTreeMap;

use fluxmail_proto::{
    AccountId, AddressVerification, CryptoScheme, Event, KeyId, KeyPublication,
    KeyPublicationState, KeyPublishTarget, Keyserver, KeyserverProtocol, VerificationStatus,
};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};

use super::{Engine, discovery, wks};
use crate::shared::Shared;
use crate::{CertificateFetcher, CryptoError, Error, HeldKey, RemoteError, RemoteErrorKind};

/// What a Verifying Keyserver is sent to hold a key.
#[derive(Serialize)]
struct Upload<'a> {
    keytext: &'a str,
}

/// What a Verifying Keyserver is asked to mail the owner of an address.
#[derive(Serialize)]
struct Verify<'a> {
    token: &'a str,
    addresses: &'a [String],
}

/// What a Verifying Keyserver answers to an upload and to a request to
/// verify: the token that names the upload, and what each address of the
/// key is.
#[derive(Deserialize)]
struct Answer {
    token: String,
    #[serde(default)]
    status: BTreeMap<String, String>,
}

impl Answer {
    /// What the server says of `address`; `None` when it does not name it.
    /// A status this build does not know counts as not listed, which is
    /// what it asks of the person anyway.
    fn status_of(&self, address: &str) -> Option<VerificationStatus> {
        self.status
            .iter()
            .find(|(known, _)| known.eq_ignore_ascii_case(address))
            .map(|(_, status)| match status.as_str() {
                "published" => VerificationStatus::Published,
                "pending" => VerificationStatus::Pending,
                "revoked" => VerificationStatus::Revoked,
                _ => VerificationStatus::Unpublished,
            })
    }
}

impl Engine {
    /// The keyservers keys are looked up on and published to.
    pub(in crate::engine) fn keyservers(&self) -> Result<Vec<Keyserver>, Error> {
        discovery::keyservers(&self.shared)
    }

    /// Keeps `servers` as the person's list. A URL that is not `https`, has a
    /// path, a query or userinfo, or is listed twice is refused, and nothing
    /// changes.
    pub(in crate::engine) fn set_keyservers(&self, servers: Vec<Keyserver>) -> Result<(), Error> {
        let mut checked: Vec<Keyserver> = Vec::with_capacity(servers.len());
        for server in servers {
            let url = normalized_url(&server.url)?;
            if checked.iter().any(|known| known.url == url) {
                return Err(Error::InvalidKeyserver(format!("{url} is listed twice")));
            }
            checked.push(Keyserver {
                url,
                protocol: server.protocol,
            });
        }
        let mut storage = self.shared.lock()?;
        storage.set_keyservers(&checked)?;
        storage.publish(Event::KeyserversChanged(checked));
        Ok(())
    }

    /// Every key the person published and how far each came.
    pub(in crate::engine) fn key_publications(&self) -> Result<Vec<KeyPublication>, Error> {
        Ok(self.shared.lock()?.key_publications()?)
    }

    /// Publishes the public part of the key `id` to `target`.
    pub(in crate::engine) fn publish_key(
        &self,
        id: KeyId,
        target: KeyPublishTarget,
    ) -> Result<(), Error> {
        let own = self.publishable(id)?;
        // The server or directory is reached through the account's own proxy.
        let _scope = self.shared.network.enter(own.account);
        let (target, state) = match target {
            KeyPublishTarget::Keyserver { url } => {
                let server = configured(&self.shared, &url)?;
                let armored = self
                    .shared
                    .crypto
                    .export(CryptoScheme::OpenPgp, &own.key.public)?;
                let fetcher = &*self.shared.certificates;
                let state = match server.protocol {
                    KeyserverProtocol::Vks => {
                        upload_to_vks(fetcher, &server.url, &armored, &own.addresses)?
                    }
                    KeyserverProtocol::Hkp => submit_to_hkp(fetcher, &server.url, &armored)?,
                };
                (KeyPublishTarget::Keyserver { url: server.url }, state)
            }
            KeyPublishTarget::WebKeyDirectory { address } => {
                if !own
                    .addresses
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(address.as_str()))
                {
                    return Err(CryptoError::Unusable(format!(
                        "{address} is not an address of the key's account",
                        address = address.as_str()
                    ))
                    .into());
                }
                let submission = wks::submit(&self.shared, own.account, &own.key, &address)?;
                (
                    KeyPublishTarget::WebKeyDirectory { address },
                    KeyPublicationState::AwaitingConfirmation { submission },
                )
            }
        };
        set_publication(&self.shared, id, target, state)
    }

    /// The key `id` if it may be published: an OpenPGP key of the person's
    /// own, with its secret part, that belongs to an account.
    fn publishable(&self, id: KeyId) -> Result<Publishable, Error> {
        let storage = self.shared.lock()?;
        let key = storage.key(id)?.ok_or(Error::KeyNotFound(id))?;
        if key.info.scheme != CryptoScheme::OpenPgp {
            return Err(CryptoError::Unsupported("publishing an S/MIME certificate".into()).into());
        }
        if !key.info.secret || key.info.pending {
            return Err(CryptoError::Unusable(
                "only a key of your own can be published: this one has no secret part".into(),
            )
            .into());
        }
        let account = key
            .info
            .account
            .ok_or_else(|| CryptoError::Unusable("the key belongs to no account".into()))?;
        let row = storage
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?;
        let mut own = vec![row.address.as_str().to_lowercase()];
        own.extend(
            storage
                .identities(Some(account))?
                .into_iter()
                .map(|identity| identity.address.as_str().to_lowercase()),
        );
        let mut addresses: Vec<String> = Vec::new();
        for address in &key.info.addresses {
            let address = address.to_lowercase();
            if own.contains(&address) && !addresses.contains(&address) {
                addresses.push(address);
            }
        }
        if addresses.is_empty() {
            return Err(CryptoError::Unusable(
                "none of the key's addresses belongs to its account".into(),
            )
            .into());
        }
        Ok(Publishable {
            key,
            account,
            addresses,
        })
    }
}

/// A key that may be published.
struct Publishable {
    key: HeldKey,
    account: AccountId,
    /// The key's addresses that belong to its account, lowercase.
    addresses: Vec<String>,
}

/// Keeps how far publishing `key` to `target` came and tells subscribers.
pub(super) fn set_publication(
    shared: &Shared,
    key: KeyId,
    target: KeyPublishTarget,
    state: KeyPublicationState,
) -> Result<(), Error> {
    let mut storage = shared.lock()?;
    storage.put_key_publication(&KeyPublication {
        key,
        target,
        state,
        updated: shared.clock.now(),
    })?;
    storage.publish(Event::KeyPublicationsChanged(storage.key_publications()?));
    Ok(())
}

/// `url` as the keyserver list keeps it: `https://host` or
/// `https://host:port`, the host in lowercase, no trailing slash.
fn normalized_url(url: &str) -> Result<String, Error> {
    let invalid = |why: &str| Error::InvalidKeyserver(format!("{url:?} {why}"));
    let (scheme, rest) = url
        .trim()
        .split_once("://")
        .ok_or_else(|| invalid("is not an https URL"))?;
    if !scheme.eq_ignore_ascii_case("https") {
        return Err(invalid(
            "is not an https URL: keyservers are spoken to over TLS only",
        ));
    }
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    if authority.contains(['/', '?', '#', '@']) {
        return Err(invalid("has a path, a query or userinfo"));
    }
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    let plain_label =
        |label: &str| !label.is_empty() && !label.starts_with('-') && !label.ends_with('-');
    if !discovery::is_plain_domain(host) || !host.split('.').all(plain_label) {
        return Err(invalid("has no valid host name"));
    }
    let port = port
        .map(|digits| {
            Some(digits)
                .filter(|digits| digits.bytes().all(|byte| byte.is_ascii_digit()))
                .and_then(|digits| digits.parse::<u16>().ok())
                .filter(|port| *port != 0)
                .ok_or_else(|| invalid("has no valid port"))
        })
        .transpose()?;
    Ok(match port {
        Some(port) => format!("https://{}:{port}", host.to_ascii_lowercase()),
        None => format!("https://{}", host.to_ascii_lowercase()),
    })
}

/// The keyserver of the person's list that `url` names.
fn configured(shared: &Shared, url: &str) -> Result<Keyserver, Error> {
    let url = normalized_url(url)?;
    discovery::keyservers(shared)?
        .into_iter()
        .find(|server| server.url == url)
        .ok_or_else(|| {
            Error::InvalidKeyserver(format!("{url} is not one of the keyservers of the list"))
        })
}

fn post_json(
    fetcher: &dyn CertificateFetcher,
    url: &str,
    body: &impl Serialize,
) -> Result<Vec<u8>, Error> {
    let body = serde_json::to_vec(body)
        .map_err(|error| RemoteError::new(RemoteErrorKind::InvalidInput, error.to_string()))?;
    Ok(fetcher.post(url, "application/json", &body)?)
}

fn answer(body: &[u8]) -> Result<Answer, RemoteError> {
    serde_json::from_slice(body).map_err(|error| {
        RemoteError::new(
            RemoteErrorKind::Protocol,
            format!("the keyserver's answer is not what a Verifying Keyserver sends: {error}"),
        )
    })
}

/// Sends `armored` to a Verifying Keyserver (`POST /vks/v1/upload`), then
/// asks it to mail the owner of each of `addresses` it lists as not
/// published (`POST /vks/v1/request-verify`). Its token and what it says of
/// each address come back.
fn upload_to_vks(
    fetcher: &dyn CertificateFetcher,
    base: &str,
    armored: &str,
    addresses: &[String],
) -> Result<KeyPublicationState, Error> {
    let uploaded = answer(&post_json(
        fetcher,
        &format!("{base}/vks/v1/upload"),
        &Upload { keytext: armored },
    )?)?;
    let unpublished: Vec<String> = addresses
        .iter()
        .filter(|address| uploaded.status_of(address) == Some(VerificationStatus::Unpublished))
        .cloned()
        .collect();
    let token = uploaded.token.clone();
    let latest = if unpublished.is_empty() {
        uploaded
    } else {
        answer(&post_json(
            fetcher,
            &format!("{base}/vks/v1/request-verify"),
            &Verify {
                token: &token,
                addresses: &unpublished,
            },
        )?)?
    };
    Ok(KeyPublicationState::Uploaded {
        token,
        addresses: addresses
            .iter()
            .map(|address| AddressVerification {
                address: address.clone(),
                status: latest
                    .status_of(address)
                    .unwrap_or(VerificationStatus::Unpublished),
            })
            .collect(),
    })
}

/// Sends `armored` to an HKP server (`POST /pks/add`, the key as the form
/// field `keytext`). HKP answers nothing the engine could ask again.
fn submit_to_hkp(
    fetcher: &dyn CertificateFetcher,
    base: &str,
    armored: &str,
) -> Result<KeyPublicationState, Error> {
    let body = format!("keytext={}", utf8_percent_encode(armored, NON_ALPHANUMERIC));
    fetcher.post(
        &format!("{base}/pks/add"),
        "application/x-www-form-urlencoded",
        body.as_bytes(),
    )?;
    Ok(KeyPublicationState::Submitted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_keyserver_url_is_kept_as_https_with_a_lowercase_host_and_no_slash() {
        for (given, kept) in [
            ("https://keys.openpgp.org", "https://keys.openpgp.org"),
            ("HTTPS://Keys.Example.ORG/", "https://keys.example.org"),
            (
                " https://keys.example.org:11371 ",
                "https://keys.example.org:11371",
            ),
            (
                "https://keys.example.org:0443",
                "https://keys.example.org:443",
            ),
        ] {
            assert_eq!(normalized_url(given).unwrap(), kept, "{given}");
        }
    }

    #[test]
    fn a_keyserver_url_that_is_not_a_bare_https_host_is_refused() {
        for given in [
            "http://keys.example.org",
            "hkp://keys.example.org",
            "keys.example.org",
            "https://keys.example.org/pks",
            "https://keys.example.org/?x=1",
            "https://user@keys.example.org",
            "https://",
            "https://keys..example.org",
            "https://-keys.example.org",
            "https://keys.example.org:",
            "https://keys.example.org:0",
            "https://keys.example.org:+443",
            "https://keys.example.org:65536",
            "https://[::1]",
        ] {
            assert!(
                matches!(normalized_url(given), Err(Error::InvalidKeyserver(_))),
                "{given}"
            );
        }
    }
}
