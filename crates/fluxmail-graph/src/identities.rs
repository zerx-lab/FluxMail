//! The addresses the signed-in person may send as: the mailbox's primary
//! address and the `smtp:` entries of its `proxyAddresses`.
//!
//! Graph has no resource of sending identities. The user object has the
//! primary address (`mail`), and `proxyAddresses`, a list of typed addresses
//! (`SMTP:` is the primary one, `smtp:` an alias; `X500:`, `SIP:` and the
//! like are not mail). Reading the user needs the `User.Read` scope; a login
//! without it reads as a server with no identities.
//!
//! A shared mailbox has one identity: its own address. The signed-in
//! person's addresses are not the mailbox's.

use fluxmail_engine::{RemoteError, ServerIdentity};
use fluxmail_proto::EmailAddress;
use serde::Deserialize;

use crate::http::{Http, unsupported, value};
use crate::wire::or_default;

/// What `/me?$select=mail,proxyAddresses,displayName` answers.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct User {
    mail: Option<String>,
    #[serde(default, deserialize_with = "or_default")]
    proxy_addresses: Vec<String>,
    display_name: Option<String>,
}

pub(crate) fn server_identities(http: &Http) -> Result<Vec<ServerIdentity>, RemoteError> {
    if let Some(address) = http.shared_mailbox() {
        return Ok(EmailAddress::parse(address)
            .into_iter()
            .map(|address| identity(address, String::new(), true))
            .collect());
    }
    let reply = http.get(
        &http.under(&format!(
            "?$select={}",
            value("mail,proxyAddresses,displayName")
        )),
        None,
    )?;
    if reply.status == 403 {
        return Err(unsupported(
            "the sign-in does not allow reading the user's addresses (User.Read)",
        ));
    }
    let user: User = reply.ok()?.json()?;
    Ok(identities_of(user))
}

/// The primary address first (`mail`, else the `SMTP:` entry, else the first
/// alias), then the aliases in the order Graph lists them, each address once.
/// An entry that is not an address is left out.
fn identities_of(user: User) -> Vec<ServerIdentity> {
    let name = user.display_name.unwrap_or_default();
    let mut primary = user.mail;
    let mut aliases = Vec::new();
    for entry in &user.proxy_addresses {
        let Some((kind, address)) = entry.split_once(':') else {
            continue;
        };
        if !kind.eq_ignore_ascii_case("smtp") {
            continue;
        }
        if kind == "SMTP" && primary.as_deref().is_none_or(str::is_empty) {
            primary = Some(address.to_owned());
        } else {
            aliases.push(address.to_owned());
        }
    }
    let mut listed: Vec<EmailAddress> = Vec::new();
    for address in primary.into_iter().chain(aliases) {
        let Ok(address) = EmailAddress::parse(address.trim()) else {
            continue;
        };
        if !listed
            .iter()
            .any(|known| known.as_str().eq_ignore_ascii_case(address.as_str()))
        {
            listed.push(address);
        }
    }
    listed
        .into_iter()
        .enumerate()
        .map(|(at, address)| identity(address, name.clone(), at == 0))
        .collect()
}

fn identity(address: EmailAddress, name: String, is_default: bool) -> ServerIdentity {
    ServerIdentity {
        remote_id: address.as_str().to_ascii_lowercase(),
        name,
        address,
        reply_to: None,
        signature: String::new(),
        signature_html: None,
        is_default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(mail: Option<&str>, proxies: &[&str]) -> User {
        User {
            mail: mail.map(str::to_owned),
            proxy_addresses: proxies.iter().map(|entry| (*entry).to_owned()).collect(),
            display_name: Some("Ada".to_owned()),
        }
    }

    fn addresses(identities: &[ServerIdentity]) -> Vec<&str> {
        identities.iter().map(|i| i.address.as_str()).collect()
    }

    #[test]
    fn the_primary_address_leads_and_only_smtp_aliases_follow() {
        let listed = identities_of(user(
            Some("ada@example.com"),
            &[
                "SMTP:ada@example.com",
                "smtp:ada@alias.example.com",
                "x500:/o=Org/cn=ada",
                "SIP:ada@example.com",
                "smtp:ADA@example.com",
                "smtp:not an address",
            ],
        ));
        assert_eq!(
            addresses(&listed),
            ["ada@example.com", "ada@alias.example.com"]
        );
        assert_eq!(
            listed.iter().map(|i| i.is_default).collect::<Vec<_>>(),
            [true, false]
        );
        assert!(listed.iter().all(|i| i.name == "Ada"));
        assert_eq!(listed[1].remote_id, "ada@alias.example.com");
    }

    #[test]
    fn without_a_mail_property_the_upper_case_smtp_entry_is_primary() {
        let listed = identities_of(user(
            None,
            &["smtp:alias@example.com", "SMTP:ada@example.com"],
        ));
        assert_eq!(addresses(&listed), ["ada@example.com", "alias@example.com"]);
        assert!(listed[0].is_default);
    }

    #[test]
    fn a_user_with_no_address_has_no_identity() {
        assert!(identities_of(user(None, &["X500:/o=Org"])).is_empty());
    }
}
