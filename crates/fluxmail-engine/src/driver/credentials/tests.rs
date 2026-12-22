use async_channel::Receiver;
use fluxmail_proto::{
    Auth, Command, CryptoScheme, Event, Failure, FailureKind, ImapSettings, KeyId, KeyOrigin,
    MailboxRole, ServerSettings, SyncState,
};

use crate::testing::{Fixture, imap_settings, manual_sync};
use crate::{Engine, Error, NewKey, SecretSlot, Secrets, Storage};

const CERTIFICATES: &[u8] = b"leaf certificate then chain";
const PRIVATE_KEY: &str = "-----BEGIN PRIVATE KEY-----";

fn key(scheme: CryptoScheme, secret: bool) -> NewKey {
    NewKey {
        scheme,
        fingerprint: "AB".repeat(32),
        addresses: vec!["ada@example.com".to_owned()],
        names: Vec::new(),
        secret,
        account: None,
        created: 1,
        expires: None,
        origin: KeyOrigin::Imported,
        public: CERTIFICATES.to_vec(),
        protected: false,
        pending: false,
        revoked: false,
    }
}

fn keep(fx: &Fixture, key: NewKey) -> KeyId {
    let secret = key.secret;
    let id = fx.storage.clone().put_key(key).unwrap().info.id;
    if secret {
        fx.secrets
            .set(SecretSlot::PrivateKey(id), PRIVATE_KEY)
            .unwrap();
    }
    id
}

fn certificate_settings(key: KeyId) -> ServerSettings {
    ServerSettings::Imap(ImapSettings {
        auth: Auth::ClientCertificate(key),
        ..imap_settings()
    })
}

fn configure(
    engine: &Engine,
    id: fluxmail_proto::AccountId,
    settings: ServerSettings,
) -> Result<(), Error> {
    engine.execute(Command::ConfigureAccount {
        id,
        settings,
        secret: None,
    })
}

/// Waits for the end of the worker's first round. The worker logs in on its
/// own thread, so logins can only be counted after it.
fn wait_for_first_sync(events: &Receiver<Event>) {
    loop {
        if let Event::SyncStateChanged(sync) = events.recv_blocking().unwrap()
            && sync.state != SyncState::Syncing
        {
            assert_eq!(sync.state, SyncState::Idle);
            return;
        }
    }
}

#[test]
fn a_certificate_of_the_key_store_signs_an_account_in_and_keeps_no_password() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let id = fx.account("ada@example.com").id;
    let key = keep(&fx, key(CryptoScheme::Smime, true));
    fx.server.accept_certificate(CERTIFICATES);
    let engine = Engine::new(fx.services(), manual_sync(10));
    let events = engine.subscribe();

    configure(&engine, id, certificate_settings(key)).unwrap();
    wait_for_first_sync(&events);

    // One login to verify, one by the worker.
    assert_eq!(fx.server.connects(), 2);
    assert_eq!(fx.secrets.password(id), None);
}

#[test]
fn a_server_that_does_not_know_the_certificate_refuses_it() {
    let fx = Fixture::new();
    let id = fx.account("ada@example.com").id;
    let key = keep(&fx, key(CryptoScheme::Smime, true));
    fx.server.accept_certificate(b"another certificate");
    let engine = Engine::new(fx.services(), manual_sync(10));

    let error = configure(&engine, id, certificate_settings(key)).unwrap_err();

    assert_eq!(Failure::from(error).kind, FailureKind::Unauthenticated);
}

#[test]
fn only_an_smime_certificate_with_its_private_key_can_be_presented() {
    let fx = Fixture::new();
    let id = fx.account("ada@example.com").id;
    fx.server.accept_certificate(CERTIFICATES);
    let engine = Engine::new(fx.services(), manual_sync(10));
    let openpgp = keep(&fx, key(CryptoScheme::OpenPgp, true));
    let public_only = {
        let mut other = key(CryptoScheme::Smime, false);
        other.fingerprint = "CD".repeat(32);
        keep(&fx, other)
    };

    for (why, id_of_key) in [("OpenPGP", openpgp), ("public only", public_only)] {
        let error = configure(&engine, id, certificate_settings(id_of_key)).unwrap_err();
        assert_eq!(
            Failure::from(error).kind,
            FailureKind::InvalidInput,
            "{why}"
        );
    }
    let error = configure(&engine, id, certificate_settings(KeyId::new(99))).unwrap_err();
    assert_eq!(Failure::from(error).kind, FailureKind::NotFound);
    assert_eq!(fx.server.connects(), 0);
}

#[test]
fn a_key_pair_awaiting_its_certificate_cannot_sign_in() {
    let fx = Fixture::new();
    let id = fx.account("ada@example.com").id;
    fx.server.accept_certificate(CERTIFICATES);
    let engine = Engine::new(fx.services(), manual_sync(10));
    let pending = keep(
        &fx,
        NewKey {
            pending: true,
            ..key(CryptoScheme::Smime, true)
        },
    );
    let error = configure(&engine, id, certificate_settings(pending)).unwrap_err();
    assert_eq!(Failure::from(error).kind, FailureKind::InvalidInput);
    assert_eq!(fx.server.connects(), 0);
}

#[test]
fn a_certificate_account_takes_no_secret() {
    let fx = Fixture::new();
    let id = fx.account("ada@example.com").id;
    let key = keep(&fx, key(CryptoScheme::Smime, true));
    let engine = Engine::new(fx.services(), manual_sync(10));

    let error = engine
        .execute(Command::ConfigureAccount {
            id,
            settings: certificate_settings(key),
            secret: Some("password".to_owned()),
        })
        .unwrap_err();

    assert_eq!(Failure::from(error).kind, FailureKind::InvalidInput);
    assert_eq!(fx.server.connects(), 0);
}

#[test]
fn only_a_password_may_cross_an_unencrypted_connection() {
    use fluxmail_proto::{OAuthProvider, Security};

    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let id = fx.account("ada@example.com").id;
    let key = keep(&fx, key(CryptoScheme::Smime, true));
    fx.server.accept_certificate(CERTIFICATES);
    let engine = Engine::new(fx.services(), manual_sync(10));
    let plain = |auth| {
        let mut imap = imap_settings();
        imap.incoming.security = Security::Plain;
        imap.auth = auth;
        ServerSettings::Imap(imap)
    };

    for (why, auth) in [
        ("OAuth 2.0", Auth::OAuth2(OAuthProvider::Google)),
        ("client certificate", Auth::ClientCertificate(key)),
    ] {
        let error = configure(&engine, id, plain(auth)).unwrap_err();
        assert_eq!(
            Failure::from(error).kind,
            FailureKind::InvalidInput,
            "{why}"
        );
    }
    assert_eq!(fx.server.connects(), 0);

    // The same endpoint takes a password: the person chose it by hand.
    let events = engine.subscribe();
    engine
        .execute(Command::ConfigureAccount {
            id,
            settings: plain(Auth::Password),
            secret: Some(crate::testing::PASSWORD.to_owned()),
        })
        .unwrap();
    wait_for_first_sync(&events);
    // One login to verify, one by the worker.
    assert_eq!(fx.server.connects(), 2);
}
