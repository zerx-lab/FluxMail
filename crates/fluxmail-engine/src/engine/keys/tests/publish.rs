use std::sync::{Arc, Mutex};

use async_channel::Receiver;
use fluxmail_proto::{
    AccountSync, AddressVerification, Command, CryptoScheme, EmailAddress, Endpoint, Event,
    KeyGeneration, KeyId, KeyOrigin, KeyPublication, KeyPublicationState, KeyPublishTarget,
    Keyserver, KeyserverProtocol, MailboxRole, MessageFlags, MessageId, MessageScope,
    MessageSecurity, Query, Response, Signature, SignatureStatus, SyncState, VerificationStatus,
};

use super::super::wks::provider_key;
use super::{CryptoBox, Fixture, engine, generate_with};
use crate::testing::manual_sync;
use crate::{
    CryptoError, Engine, Envelope, Error, Login, NewKey, Protect, RemoteError, SecretSlot, Secrets,
    Storage, Submission, SubmissionFeatures, Submitter, Unprotected,
};

const VKS: &str = "https://keys.openpgp.org";
const UPLOAD: &str = "https://keys.openpgp.org/vks/v1/upload";
const VERIFY: &str = "https://keys.openpgp.org/vks/v1/request-verify";
const HKP: &str = "https://keys.example.org";
const HKP_ADD: &str = "https://keys.example.org/pks/add";

fn publications(engine: &Engine) -> Vec<KeyPublication> {
    let Response::KeyPublications(list) = engine.query(Query::KeyPublications).unwrap() else {
        panic!("wrong response")
    };
    list
}

fn servers(engine: &Engine) -> Vec<Keyserver> {
    let Response::Keyservers(list) = engine.query(Query::Keyservers).unwrap() else {
        panic!("wrong response")
    };
    list
}

fn hkp(url: &str) -> Keyserver {
    Keyserver {
        url: url.to_owned(),
        protocol: KeyserverProtocol::Hkp,
    }
}

fn vks(url: &str) -> Keyserver {
    Keyserver {
        url: url.to_owned(),
        protocol: KeyserverProtocol::Vks,
    }
}

fn publish(engine: &Engine, key: KeyId, url: &str) -> Result<(), Error> {
    engine.execute(Command::PublishKey {
        key,
        target: KeyPublishTarget::Keyserver {
            url: url.to_owned(),
        },
    })
}

#[test]
fn a_key_is_uploaded_to_a_verifying_keyserver_and_each_address_is_asked_to_verify() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    let key = generate_with(&engine, account, KeyGeneration::default());
    fx.certificates.serve(
        UPLOAD,
        br#"{"key_fpr":"X","status":{"ada@example.com":"unpublished"},"token":"tok"}"#,
    );
    fx.certificates.serve(
        VERIFY,
        br#"{"key_fpr":"X","status":{"ada@example.com":"pending"},"token":"tok"}"#,
    );
    let events = engine.subscribe();

    publish(&engine, key.id, VKS).unwrap();

    assert_eq!(
        fx.certificates.posted(),
        [
            (
                UPLOAD.to_owned(),
                br#"{"keytext":"ada@example.com"}"#.to_vec()
            ),
            (
                VERIFY.to_owned(),
                br#"{"token":"tok","addresses":["ada@example.com"]}"#.to_vec()
            ),
        ]
    );
    let published = publications(&engine);
    assert_eq!(published.len(), 1);
    let first = published.first().unwrap();
    assert_eq!(first.key, key.id);
    assert_eq!(
        first.target,
        KeyPublishTarget::Keyserver {
            url: VKS.to_owned()
        }
    );
    assert_eq!(
        first.state,
        KeyPublicationState::Uploaded {
            token: "tok".to_owned(),
            addresses: vec![AddressVerification {
                address: "ada@example.com".to_owned(),
                status: VerificationStatus::Pending,
            }],
        }
    );
    assert!(matches!(
        events.try_recv(),
        Ok(Event::KeyPublicationsChanged(list)) if list == published
    ));
}

#[test]
fn an_address_a_verifying_keyserver_already_lists_is_not_asked_again() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    let key = generate_with(&engine, account, KeyGeneration::default());
    fx.certificates.serve(
        UPLOAD,
        br#"{"key_fpr":"X","status":{"ada@example.com":"published"},"token":"tok"}"#,
    );

    publish(&engine, key.id, VKS).unwrap();

    assert_eq!(fx.certificates.posted().len(), 1);
    assert!(matches!(
        publications(&engine).first().map(|found| &found.state),
        Some(KeyPublicationState::Uploaded { addresses, .. })
            if addresses.first().map(|address| address.status) == Some(VerificationStatus::Published)
    ));
}

#[test]
fn a_key_is_published_and_its_provider_looked_for_through_the_accounts_route() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    // Added afterwards: no worker of it runs, which would take the route too.
    let account = fx.account("ada@example.com").id;
    let key = generate_with(&engine, account, KeyGeneration::default());
    engine
        .execute(Command::SetKeyservers {
            servers: vec![hkp(HKP)],
        })
        .unwrap();
    fx.certificates.serve(HKP_ADD, b"");
    publish(&engine, key.id, HKP).unwrap();
    assert_eq!(fx.network.entered(), [account]);

    let submission = EmailAddress::parse("key-submission@example.com").unwrap();
    assert!(
        provider_key(&engine.shared, account, &submission)
            .unwrap()
            .is_none()
    );
    assert_eq!(fx.network.entered(), [account, account]);
}

#[test]
fn an_hkp_server_gets_the_key_as_a_form_over_tls() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    let key = generate_with(&engine, account, KeyGeneration::default());
    engine
        .execute(Command::SetKeyservers {
            servers: vec![hkp("https://Keys.Example.org/")],
        })
        .unwrap();
    fx.certificates.serve(HKP_ADD, b"");

    publish(&engine, key.id, "https://keys.example.org/").unwrap();

    assert_eq!(
        fx.certificates.posted(),
        [(HKP_ADD.to_owned(), b"keytext=ada%40example%2Ecom".to_vec())]
    );
    assert_eq!(
        fx.certificates.requests(),
        [format!("POST {HKP_ADD} application/x-www-form-urlencoded")]
    );
    assert_eq!(
        publications(&engine)
            .first()
            .map(|found| found.state.clone()),
        Some(KeyPublicationState::Submitted)
    );
}

#[test]
fn only_a_key_of_the_person_that_names_an_address_of_its_account_is_published() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    let key = |fingerprint: &str, address: &str, secret: bool| {
        fx.storage
            .clone()
            .put_key(NewKey {
                scheme: CryptoScheme::OpenPgp,
                fingerprint: fingerprint.to_owned(),
                addresses: vec![address.to_owned()],
                names: Vec::new(),
                secret,
                account: secret.then_some(account),
                created: 1,
                expires: None,
                origin: KeyOrigin::Imported,
                protected: false,
                pending: false,
                revoked: false,
                public: address.as_bytes().to_vec(),
            })
            .unwrap()
            .info
            .id
    };
    let stranger = key("AAAA1111", "ada@example.com", false);
    let foreign = key("BBBB2222", "mallory@example.org", true);
    let own = key("CCCC3333", "ada@example.com", true);

    let error = publish(&engine, stranger, VKS).unwrap_err();
    assert!(
        matches!(error, Error::Crypto(CryptoError::Unusable(_))),
        "{error:?}"
    );
    let error = publish(&engine, foreign, VKS).unwrap_err();
    assert!(
        matches!(error, Error::Crypto(CryptoError::Unusable(_))),
        "{error:?}"
    );
    let error = publish(&engine, own, "https://elsewhere.example.org").unwrap_err();
    assert!(matches!(error, Error::InvalidKeyserver(_)), "{error:?}");

    assert!(fx.certificates.posted().is_empty());
    assert!(publications(&engine).is_empty());
}

#[test]
fn the_keyserver_list_defaults_to_the_verifying_keyserver_and_keeps_its_order() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    assert_eq!(servers(&engine), [vks(VKS)]);
    let events = engine.subscribe();

    engine
        .execute(Command::SetKeyservers {
            servers: vec![hkp(HKP), vks("https://VKS.example.org:8443")],
        })
        .unwrap();

    let expected = vec![hkp(HKP), vks("https://vks.example.org:8443")];
    assert_eq!(servers(&engine), expected);
    assert!(matches!(
        events.try_recv(),
        Ok(Event::KeyserversChanged(list)) if list == expected
    ));
    // An empty list asks no keyserver.
    engine
        .execute(Command::SetKeyservers {
            servers: Vec::new(),
        })
        .unwrap();
    assert!(servers(&engine).is_empty());
}

#[test]
fn a_list_with_a_url_that_is_not_https_or_is_listed_twice_changes_nothing() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    engine
        .execute(Command::SetKeyservers {
            servers: vec![hkp(HKP)],
        })
        .unwrap();

    for servers_given in [
        vec![hkp("http://keys.example.org")],
        vec![hkp(HKP), vks("https://KEYS.example.org/")],
    ] {
        let error = engine
            .execute(Command::SetKeyservers {
                servers: servers_given,
            })
            .unwrap_err();
        assert!(matches!(error, Error::InvalidKeyserver(_)), "{error:?}");
    }

    assert_eq!(servers(&engine), [hkp(HKP)]);
}

const PROVIDER: &str = "key-submission@example.com";
const SUBMISSION_FILE: &str =
    "https://openpgpkey.example.com/.well-known/openpgpkey/example.com/submission-address";
const PROVIDER_KEY: &str = "https://keys.openpgp.org/vks/v1/by-email/key-submission%40example.com";
const NONCE: &str = "f5pscz57zj6fk11wekk8gx4cmrb659a7";

/// What the crypto stand-in makes of a request to protect a Web Key
/// Directory message (it carries a key or a confirmation response): the
/// outer entity of an encrypted message whose body labels the recipients
/// and the signing key, then the entity as it was.
pub(super) fn seal(request: &Protect<'_>) -> Option<Vec<u8>> {
    let text = String::from_utf8_lossy(request.entity);
    if !text.contains("application/pgp-keys") && !text.contains("application/vnd.gnupg.wks") {
        return None;
    }
    let recipients: Vec<String> = request
        .encrypt_to
        .iter()
        .map(|key| String::from_utf8_lossy(key).into_owned())
        .collect();
    let signer = request.sign.map_or_else(
        || "none".to_owned(),
        |key| String::from_utf8_lossy(&key.public).into_owned(),
    );
    let mut out = format!(
        "Content-Type: multipart/encrypted; protocol=\"application/pgp-encrypted\"; boundary=crypto\r\n\r\nwks:to={};signed-by={signer}\r\n",
        recipients.join(",")
    )
    .into_bytes();
    out.extend_from_slice(request.entity);
    Some(out)
}

/// What the stand-in opens: the provider's confirmation request, which
/// `Subject: wks-request` marks (signed by the provider's key, holding a
/// part with the encrypted data), and that encrypted data as the engine
/// hands it over, as text, which opens to the request. What [`seal`] made is
/// encrypted to the provider alone, so its sender cannot open it.
pub(super) fn open(raw: &[u8]) -> Option<Unprotected> {
    let text = String::from_utf8_lossy(raw);
    if text.contains("\r\n\r\nwks:to=") {
        return Some(Unprotected {
            security: MessageSecurity {
                scheme: CryptoScheme::OpenPgp,
                encrypted: true,
                decrypted: false,
                signature: None,
            },
            entity: None,
            learned: None,
        });
    }
    let case = text
        .lines()
        .find_map(|line| line.strip_prefix("X-Case: "))
        .or_else(|| {
            text.split("sealed-")
                .nth(1)
                .and_then(|rest| rest.lines().next())
        })
        .unwrap_or("");
    if text.contains("Subject: wks-request") {
        let (status, fingerprint) = match case {
            "other-signer" => (SignatureStatus::Unverified, Some("DEAD".to_owned())),
            "invalid" => (SignatureStatus::Invalid, Some("B00B".to_owned())),
            _ => (SignatureStatus::Unverified, Some("B00B".to_owned())),
        };
        let signature = (case != "unsigned").then(|| Signature {
            status,
            signer: Some(PROVIDER.to_owned()),
            fingerprint,
            note: None,
        });
        let entity = format!(
            "Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nPlease confirm.\r\n--b\r\nContent-Type: application/vnd.gnupg.wks\r\n\r\n-----BEGIN PGP MESSAGE-----\r\n\r\nsealed-{case}\r\n-----END PGP MESSAGE-----\r\n--b--\r\n"
        );
        return Some(Unprotected {
            security: MessageSecurity {
                scheme: CryptoScheme::OpenPgp,
                encrypted: false,
                decrypted: false,
                signature,
            },
            entity: Some(entity.into_bytes()),
            learned: None,
        });
    }
    if text
        .starts_with("Content-Type: text/plain; charset=utf-8\r\n\r\n-----BEGIN PGP MESSAGE-----")
    {
        let (sender, address, fingerprint) = match case {
            "sender" => ("mallory@example.net", "ada@example.com", "ADA0ADA0"),
            "address" => (PROVIDER, "eve@example.com", "ADA0ADA0"),
            "fingerprint" => (PROVIDER, "ada@example.com", "BEEFBEEF"),
            _ => (PROVIDER, "ada@example.com", "ADA0ADA0"),
        };
        let data = format!(
            "Content-Type: text/plain; charset=utf-8\r\n\r\ntype: confirmation-request\r\nsender: {sender}\r\naddress: {address}\r\nfingerprint: {fingerprint}\r\nnonce: {NONCE}\r\n"
        );
        return Some(Unprotected {
            security: MessageSecurity {
                scheme: CryptoScheme::OpenPgp,
                encrypted: true,
                decrypted: true,
                signature: None,
            },
            entity: Some(data.into_bytes()),
            learned: None,
        });
    }
    None
}

#[derive(Clone, Default)]
pub(super) struct Smtp(Arc<Mutex<Vec<Sent>>>);

type Sent = (Envelope, Vec<u8>);

impl Smtp {
    pub(super) fn sends(&self) -> Vec<(Envelope, String)> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|(envelope, raw)| (envelope.clone(), String::from_utf8_lossy(raw).into_owned()))
            .collect()
    }
}

impl Submitter for Smtp {
    fn connect(&self, _: &Endpoint, _: &Login<'_>) -> Result<Box<dyn Submission>, RemoteError> {
        Ok(Box::new(self.clone()))
    }
}

impl Submission for Smtp {
    fn features(&self) -> SubmissionFeatures {
        SubmissionFeatures::default()
    }

    fn send(&mut self, envelope: &Envelope, raw: &[u8]) -> Result<(), RemoteError> {
        self.0
            .lock()
            .unwrap()
            .push((envelope.clone(), raw.to_vec()));
        Ok(())
    }

    fn interrupter(&self) -> Option<Arc<dyn crate::Interrupt>> {
        None
    }

    fn quit(&mut self) {}
}

pub(super) fn until(events: &Receiver<Event>, predicate: impl Fn(&Event) -> bool) -> Event {
    loop {
        let event = events.recv_blocking().unwrap();
        if predicate(&event) {
            return event;
        }
    }
}

pub(super) fn idle(event: &Event) -> bool {
    matches!(
        event,
        Event::SyncStateChanged(AccountSync {
            state: SyncState::Idle,
            ..
        })
    )
}

#[test]
fn a_key_goes_to_the_submission_address_and_the_confirmation_request_is_answered_once() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Drafts", Some(MailboxRole::Drafts));
    fx.server.add_mailbox("Sent", Some(MailboxRole::Sent));
    let account = fx.configured_account("ada@example.com").id;
    let held = fx
        .storage
        .clone()
        .put_key(NewKey {
            scheme: CryptoScheme::OpenPgp,
            fingerprint: "ADA0ADA0".to_owned(),
            addresses: vec!["ada@example.com".to_owned()],
            names: Vec::new(),
            secret: true,
            account: Some(account),
            created: 1,
            expires: None,
            origin: KeyOrigin::Generated,
            protected: false,
            pending: false,
            revoked: false,
            public: b"ada-key".to_vec(),
        })
        .unwrap();
    fx.secrets
        .clone()
        .set(SecretSlot::PrivateKey(held.info.id), super::PRIVATE)
        .unwrap();
    fx.certificates
        .serve(SUBMISSION_FILE, format!("{PROVIDER}\n").as_bytes());
    fx.certificates
        .serve(PROVIDER_KEY, format!("key:B00B:{PROVIDER}").as_bytes());
    let smtp = Smtp::default();
    let mut services = fx.services();
    services.crypto = Box::new(CryptoBox { loopback: false });
    services.submitter = Box::new(smtp.clone());
    let first_connect = fx.server.hold_next_connect();
    let engine = Engine::new(services, manual_sync(50));
    let events = engine.subscribe();
    first_connect.send(()).unwrap();
    until(&events, idle);

    engine
        .execute(Command::PublishKey {
            key: held.info.id,
            target: KeyPublishTarget::WebKeyDirectory {
                address: EmailAddress::parse("ada@example.com").unwrap(),
            },
        })
        .unwrap();
    until(&events, |event| matches!(event, Event::MessageSent { .. }));

    let sends = smtp.sends();
    assert_eq!(sends.len(), 1);
    let (envelope, raw) = sends.first().unwrap();
    assert_eq!(envelope.from, "ada@example.com");
    assert_eq!(envelope.recipients, [PROVIDER]);
    // The key, public part only, encrypted to the provider's key.
    assert!(
        raw.contains(&format!("wks:to={PROVIDER};signed-by=none")),
        "{raw}"
    );
    assert!(raw.contains("Content-Type: application/pgp-keys"), "{raw}");
    assert!(raw.contains("ada-key\r\n"), "{raw}");
    assert!(!raw.contains(super::PRIVATE), "{raw}");
    assert_eq!(
        publications(&engine)
            .first()
            .map(|found| found.state.clone()),
        Some(KeyPublicationState::AwaitingConfirmation {
            submission: EmailAddress::parse(PROVIDER).unwrap(),
        })
    );

    // The provider's request arrives; opening it answers it.
    let request = format!(
        "From: {PROVIDER}\r\nTo: ada@example.com\r\nSubject: wks-request\r\nMIME-Version: 1.0\r\nContent-Type: multipart/signed; protocol=\"application/pgp-signature\"; micalg=pgp-sha256; boundary=sig\r\n\r\n--sig\r\nContent-Type: text/plain\r\n\r\nsigned\r\n--sig--\r\n"
    );
    fx.server
        .deliver_raw("INBOX", request.as_bytes(), MessageFlags::default());
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    let inbox: MessageId = loop {
        let Response::Messages(items) = engine
            .query(Query::Messages {
                scope: MessageScope::Role(MailboxRole::Inbox),
                before: None,
                limit: 1,
            })
            .unwrap()
        else {
            panic!("wrong response")
        };
        if let Some(item) = items.first() {
            break item.id;
        }
        until(&events, |event| matches!(event, Event::MessagesUpserted(_)));
    };
    while events.try_recv().is_ok() {}
    engine.query(Query::MessageBody { id: inbox }).unwrap();
    until(&events, |event| matches!(event, Event::MessageSent { .. }));

    let sends = smtp.sends();
    assert_eq!(sends.len(), 2);
    let (envelope, raw) = sends.last().unwrap();
    assert_eq!(envelope.from, "ada@example.com");
    assert_eq!(envelope.recipients, [PROVIDER]);
    assert!(
        raw.contains(&format!("wks:to={PROVIDER};signed-by=ada-key")),
        "{raw}"
    );
    assert!(raw.contains("type: confirmation-response"), "{raw}");
    assert!(raw.contains(&format!("nonce: {NONCE}")), "{raw}");
    assert!(raw.contains(&format!("sender: {PROVIDER}")), "{raw}");
    assert_eq!(
        publications(&engine)
            .first()
            .map(|found| found.state.clone()),
        Some(KeyPublicationState::Confirmed)
    );

    // Opened again, the request is not answered a second time.
    engine.query(Query::MessageBody { id: inbox }).unwrap();
    assert_eq!(smtp.sends().len(), 2);
}

/// Publishes the account's key through the Web Key Directory, delivers the
/// provider's confirmation request as `case` makes the stand-in read it,
/// and opens it. The sends are the key's, and none else.
fn refused_request(case: &str) {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Drafts", Some(MailboxRole::Drafts));
    fx.server.add_mailbox("Sent", Some(MailboxRole::Sent));
    let account = fx.configured_account("ada@example.com").id;
    let held = fx
        .storage
        .clone()
        .put_key(NewKey {
            scheme: CryptoScheme::OpenPgp,
            fingerprint: "ADA0ADA0".to_owned(),
            addresses: vec!["ada@example.com".to_owned()],
            names: Vec::new(),
            secret: true,
            account: Some(account),
            created: 1,
            expires: None,
            origin: KeyOrigin::Generated,
            protected: false,
            pending: false,
            revoked: false,
            public: b"ada-key".to_vec(),
        })
        .unwrap();
    fx.secrets
        .clone()
        .set(SecretSlot::PrivateKey(held.info.id), super::PRIVATE)
        .unwrap();
    fx.certificates
        .serve(SUBMISSION_FILE, format!("{PROVIDER}\n").as_bytes());
    fx.certificates
        .serve(PROVIDER_KEY, format!("key:B00B:{PROVIDER}").as_bytes());
    let smtp = Smtp::default();
    let mut services = fx.services();
    services.crypto = Box::new(CryptoBox { loopback: false });
    services.submitter = Box::new(smtp.clone());
    let first_connect = fx.server.hold_next_connect();
    let engine = Engine::new(services, manual_sync(50));
    let events = engine.subscribe();
    first_connect.send(()).unwrap();
    until(&events, idle);
    engine
        .execute(Command::PublishKey {
            key: held.info.id,
            target: KeyPublishTarget::WebKeyDirectory {
                address: EmailAddress::parse("ada@example.com").unwrap(),
            },
        })
        .unwrap();
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let awaiting = KeyPublicationState::AwaitingConfirmation {
        submission: EmailAddress::parse(PROVIDER).unwrap(),
    };
    assert_eq!(
        publications(&engine)
            .first()
            .map(|found| found.state.clone()),
        Some(awaiting.clone())
    );

    let request = format!(
        "From: {PROVIDER}\r\nTo: ada@example.com\r\nSubject: wks-request\r\nX-Case: {case}\r\nMIME-Version: 1.0\r\nContent-Type: multipart/signed; protocol=\"application/pgp-signature\"; micalg=pgp-sha256; boundary=sig\r\n\r\n--sig\r\nContent-Type: text/plain\r\n\r\nsigned\r\n--sig--\r\n"
    );
    fx.server
        .deliver_raw("INBOX", request.as_bytes(), MessageFlags::default());
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    let inbox: MessageId = loop {
        let Response::Messages(items) = engine
            .query(Query::Messages {
                scope: MessageScope::Role(MailboxRole::Inbox),
                before: None,
                limit: 1,
            })
            .unwrap()
        else {
            panic!("wrong response")
        };
        if let Some(item) = items.first() {
            break item.id;
        }
        until(&events, |event| matches!(event, Event::MessagesUpserted(_)));
    };
    engine.query(Query::MessageBody { id: inbox }).unwrap();

    // A confirmed publication is the mark of an answer, which is claimed
    // before it is queued.
    assert_eq!(
        publications(&engine)
            .first()
            .map(|found| found.state.clone()),
        Some(awaiting),
        "{case}"
    );
    assert_eq!(smtp.sends().len(), 1, "{case}");
}

#[test]
fn a_wks_request_for_another_fingerprint_is_not_answered() {
    refused_request("fingerprint");
}

#[test]
fn a_wks_request_for_another_address_is_not_answered() {
    refused_request("address");
}

#[test]
fn a_wks_request_naming_another_sender_is_not_answered() {
    refused_request("sender");
}

#[test]
fn a_wks_request_signed_by_another_key_is_not_answered() {
    refused_request("other-signer");
}

#[test]
fn a_wks_request_with_an_invalid_signature_is_not_answered() {
    refused_request("invalid");
}

#[test]
fn an_unsigned_wks_request_is_not_answered() {
    refused_request("unsigned");
}
