//! Finds an account's CardDAV server. Candidate URLs come from the injected
//! discovery service; each is probed by signing in and listing address
//! books, with the credentials the person gave or the account's own login
//! and mail password.

use fluxmail_proto::{AccountId, CardDavSettings, ServerSettings};

use super::Engine;
use crate::{Credential, Error, Login, RemoteErrorKind};

impl Engine {
    /// Enables CardDAV (`Query::DiscoverCardDav`): tries every candidate
    /// URL in order and returns the first that signs in and lists its
    /// address books. `username` and `password` win over the account's
    /// login and mail password. An account with no mail password (OAuth,
    /// token or certificate) and no explicit password yields `None`. When
    /// no candidate works but one refused the login, the refusal is the
    /// answer instead of `None`.
    pub(in crate::engine) fn discover_card_dav(
        &self,
        account: AccountId,
        username: Option<String>,
        password: Option<String>,
    ) -> Result<Option<CardDavSettings>, Error> {
        let account = {
            let storage = self.shared.lock()?;
            storage
                .account(account)?
                .ok_or(Error::AccountNotFound(account))?
        };
        // The lookups and the probes, which sign in with the mail password,
        // go the account's way through the network: its proxy and all.
        let _scope = self.shared.network.enter(account.id);
        let given_username = username
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty());
        let login = given_username
            .clone()
            .unwrap_or_else(|| super::sync::account_login(&account));
        let password = match password.filter(|value| !value.is_empty()) {
            Some(password) => password,
            None => match super::sync::mail_password(&self.shared, &account)? {
                Some(password) => password,
                None => return Ok(None),
            },
        };
        let mail_host = account.settings.as_ref().and_then(mail_host);
        let candidates = self
            .shared
            .discovery
            .card_dav_urls(&account.address, mail_host.as_deref())?;
        let mut rejection = None;
        let mut answered_other = false;
        for url in candidates {
            let result = match self.shared.addressbook.connect(
                &url,
                &Login {
                    username: &login,
                    credential: Credential::Password(&password),
                },
            ) {
                Ok(mut session) => session.address_books().map(|_| ()),
                Err(error) => Err(error),
            };
            match result {
                Ok(()) => {
                    return Ok(Some(CardDavSettings {
                        url,
                        username: given_username.clone(),
                    }));
                }
                Err(error) if error.kind == RemoteErrorKind::Rejected => {
                    rejection.get_or_insert(error);
                }
                Err(error) => {
                    if !matches!(
                        error.kind,
                        RemoteErrorKind::Unreachable | RemoteErrorKind::UntrustedCertificate
                    ) {
                        answered_other = true;
                    }
                }
            }
        }
        match rejection {
            Some(error) if !answered_other => Err(Error::Remote(error)),
            _ => Ok(None),
        }
    }
}

/// The account's mail server host, whose domain is checked for CardDAV
/// when it differs from the address's.
fn mail_host(settings: &ServerSettings) -> Option<String> {
    match settings {
        ServerSettings::Imap(imap) => Some(imap.incoming.host.clone()),
        ServerSettings::Pop3(pop3) => Some(pop3.incoming.host.clone()),
        ServerSettings::Jmap(jmap) => jmap
            .session_url
            .parse::<http::Uri>()
            .ok()
            .and_then(|uri| uri.host().map(str::to_owned)),
        ServerSettings::Graph(_) | ServerSettings::Gmail(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::{CardDavSettings, GraphSettings, Query, Response, ServerSettings};

    use crate::engine::rig::{Rig, server};
    use crate::testing::{FakeDiscovery, PASSWORD, manual_sync};
    use crate::{Engine, Error, RemoteErrorKind, Storage};

    fn rig_with_candidates(urls: &[&str]) -> Rig {
        let mut fx = server();
        fx.discovery =
            FakeDiscovery::for_card_dav(urls.iter().map(|url| (*url).to_owned()).collect());
        fx.addressbook.require_login("ada@example.com", PASSWORD);
        Rig::new(fx)
    }

    fn discover(
        rig: &Rig,
        username: Option<&str>,
        password: Option<&str>,
    ) -> Result<Option<CardDavSettings>, Error> {
        let response = rig.engine.query(Query::DiscoverCardDav {
            account: rig.account,
            username: username.map(str::to_owned),
            password: password.map(str::to_owned),
        })?;
        match response {
            Response::DiscoverCardDav(settings) => Ok(settings),
            _ => Err(Error::InvalidContact(
                "not a CardDAV discovery response".to_owned(),
            )),
        }
    }

    #[test]
    fn card_dav_preset_hit_returns_its_url_and_signs_in_with_the_mail_password() {
        let url = "https://carddav.address.yahoo.com";
        let rig = rig_with_candidates(&[url, "https://example.com"]);
        let found = discover(&rig, None, None).unwrap();
        assert_eq!(
            found,
            Some(CardDavSettings {
                url: url.to_owned(),
                username: None,
            })
        );
        assert_eq!(
            rig.fx.addressbook.sessions(),
            [(url.to_owned(), "ada@example.com".to_owned())]
        );
    }

    /// The probes sign in with a password: outside the account's scope they
    /// would pass its proxy by.
    #[test]
    fn card_dav_discovery_runs_in_the_accounts_network_scope() {
        let mut fx = server();
        fx.discovery = FakeDiscovery::for_card_dav(vec!["https://carddav.example.com".to_owned()]);
        // An account without settings has no sync thread, which would enter
        // the scope itself.
        let account = fx.account("ada@example.com").id;
        let engine = Engine::new(fx.services(), manual_sync(10));
        engine
            .query(Query::DiscoverCardDav {
                account,
                username: None,
                password: Some(PASSWORD.to_owned()),
            })
            .unwrap();
        assert_eq!(fx.network.entered(), [account]);
    }

    #[test]
    fn card_dav_srv_hit_wins_when_the_earlier_candidate_does_not_answer() {
        let preset = "https://carddav.example.com";
        let srv = "https://dav.example.org:8443/dav/";
        let mut fx = server();
        fx.discovery = FakeDiscovery::for_card_dav(vec![preset.to_owned(), srv.to_owned()]);
        fx.addressbook
            .fail_url(preset, RemoteErrorKind::Unreachable, "no route");
        fx.addressbook.require_login("ada@example.com", PASSWORD);
        let rig = Rig::new(fx);
        let found = discover(&rig, None, None).unwrap();
        assert_eq!(
            found,
            Some(CardDavSettings {
                url: srv.to_owned(),
                username: None,
            })
        );
        assert_eq!(
            rig.fx.addressbook.sessions(),
            [(srv.to_owned(), "ada@example.com".to_owned())]
        );
    }

    #[test]
    fn card_dav_explicit_credentials_win_and_are_kept_in_the_answer() {
        let url = "https://carddav.example.com";
        let mut fx = server();
        fx.discovery = FakeDiscovery::for_card_dav(vec![url.to_owned()]);
        fx.addressbook
            .require_login("dav@example.com", "dav password");
        let rig = Rig::new(fx);
        let found = discover(&rig, Some("dav@example.com"), Some("dav password")).unwrap();
        assert_eq!(
            found,
            Some(CardDavSettings {
                url: url.to_owned(),
                username: Some("dav@example.com".to_owned()),
            })
        );
    }

    #[test]
    fn card_dav_every_candidate_failing_returns_none() {
        let mut fx = server();
        fx.discovery = FakeDiscovery::for_card_dav(vec![
            "https://one.example.com".to_owned(),
            "https://two.example.com".to_owned(),
        ]);
        fx.addressbook.fail_url(
            "https://one.example.com",
            RemoteErrorKind::Unreachable,
            "down",
        );
        fx.addressbook.fail_url(
            "https://two.example.com",
            RemoteErrorKind::Protocol,
            "not CardDAV",
        );
        let rig = Rig::new(fx);
        assert_eq!(discover(&rig, None, None).unwrap(), None);
    }

    #[test]
    fn card_dav_refused_login_surfaces_as_authentication_failure() {
        let mut fx = server();
        fx.discovery = FakeDiscovery::for_card_dav(vec![
            "https://one.example.com".to_owned(),
            "https://two.example.com".to_owned(),
        ]);
        fx.addressbook.fail_url(
            "https://one.example.com",
            RemoteErrorKind::Unreachable,
            "down",
        );
        fx.addressbook
            .require_login("ada@example.com", "another password");
        let rig = Rig::new(fx);
        let refused = discover(&rig, None, None);
        assert!(
            matches!(&refused, Err(Error::Remote(error)) if error.kind == RemoteErrorKind::Rejected),
            "{refused:?}"
        );
    }

    #[test]
    fn card_dav_oauth_account_without_a_password_is_not_probed() {
        let mut fx = server();
        fx.discovery = FakeDiscovery::for_card_dav(vec!["https://carddav.example.com".to_owned()]);
        let mut rig = Rig::new(fx);
        rig.fx
            .storage
            .set_account_settings(
                rig.account,
                &ServerSettings::Graph(GraphSettings::default()),
            )
            .unwrap();
        assert_eq!(discover(&rig, None, None).unwrap(), None);
        assert!(rig.fx.addressbook.sessions().is_empty());
        // Giving a password lets discovery try.
        rig.fx
            .addressbook
            .require_login("ada@example.com", "dav secret");
        let found = discover(&rig, None, Some("dav secret")).unwrap();
        assert_eq!(
            found.map(|settings| settings.url),
            Some("https://carddav.example.com".to_owned())
        );
    }

    #[test]
    fn card_dav_missing_account_is_reported() {
        let rig = rig_with_candidates(&[]);
        let response = rig.engine.query(Query::DiscoverCardDav {
            account: fluxmail_proto::AccountId::new(9999),
            username: None,
            password: None,
        });
        assert!(matches!(response, Err(Error::AccountNotFound(_))));
    }
}
