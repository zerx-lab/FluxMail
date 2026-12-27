use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fluxmail_proto::{
    AccountId, AutocryptPreference, Bytes, Command, CryptoScheme, EmailAddress,
    EncryptionRecommendation, Endpoint, Failure, FailureKind, InvitationMethod, KeyGeneration,
    KeyId, KeyImport, KeyInfo, KeyOrigin, KeyRevocationReason, MailboxRole, MessageId, Protection,
    Query, Response,
};

use super::super::tests::render_outgoing;
use super::AUTOCRYPT_FRESHNESS;
use crate::compose::{Calendar, File, Outgoing};
use crate::testing::{Fixture, MemorySecrets, ScriptedPgp, manual_sync, person};
use crate::{
    AutocryptPeer, Crypto, CryptoError, Engine, Error, Login, NewKey, NewMessage, RemoteError,
    RemoteErrorKind, SecretSlot, Secrets, SecretsError, Storage, Submission, Submitter,
};

const NOW: i64 = 1_764_547_200;
const DAY: i64 = 24 * 60 * 60;
const CODE: &str = "1742-0185-6197-1303-7016-8412-3581-4441-0597";
const ENCRYPTED: &[u8] = b"MIME-Version: 1.0\r\nContent-Type: multipart/encrypted; protocol=\"application/pgp-encrypted\"; boundary=x\r\n\r\n--x--\r\n";

use EncryptionRecommendation::{Available, Disable, Discourage, Encrypt};

/// A submission server that cannot be reached, so queued mail stays queued.
struct Down;

impl Submitter for Down {
    fn connect(&self, _: &Endpoint, _: &Login<'_>) -> Result<Box<dyn Submission>, RemoteError> {
        Err(RemoteError::new(
            RemoteErrorKind::Unsupported,
            "test: no submission server",
        ))
    }
}

fn start(fx: &Fixture) -> (Engine, ScriptedPgp) {
    let pgp = ScriptedPgp::default();
    let mut services = fx.services();
    services.crypto = Box::new(pgp.clone());
    services.submitter = Box::new(Down);
    (Engine::new(services, manual_sync(10)), pgp)
}

fn generate(engine: &Engine, account: AccountId) -> KeyInfo {
    engine
        .execute(Command::GenerateKey {
            account,
            options: KeyGeneration::default(),
        })
        .unwrap();
    let Response::Keys(mut keys) = engine.query(Query::Keys).unwrap() else {
        panic!("wrong response")
    };
    keys.pop().unwrap()
}

fn key_of(fx: &Fixture, address: &str, origin: KeyOrigin, expires: Option<i64>) -> KeyId {
    let scheme = if matches!(origin, KeyOrigin::Directory | KeyOrigin::Signature) {
        CryptoScheme::Smime
    } else {
        CryptoScheme::OpenPgp
    };
    fx.storage
        .clone()
        .put_key(NewKey {
            scheme,
            fingerprint: format!("{}-{origin:?}-{expires:?}", address.to_ascii_uppercase()),
            addresses: vec![address.to_owned()],
            names: Vec::new(),
            secret: false,
            account: None,
            created: 1,
            expires,
            origin,
            protected: false,
            pending: false,
            revoked: false,
            public: address.as_bytes().to_vec(),
        })
        .unwrap()
        .info
        .id
}

/// A peer whose Autocrypt key arrived `age` seconds before the newest
/// message seen from it, that message being a day old.
fn autocrypt_peer(
    fx: &Fixture,
    account: AccountId,
    address: &str,
    age: i64,
    prefer_encrypt: bool,
    expires: Option<i64>,
) {
    let key = key_of(fx, address, KeyOrigin::Autocrypt, expires);
    fx.storage
        .clone()
        .put_autocrypt_peer(&AutocryptPeer {
            account,
            address: address.to_owned(),
            key: Some(key),
            last_seen: NOW - DAY,
            autocrypt_timestamp: NOW - DAY - age,
            prefer_encrypt,
            gossip_key: None,
            gossip_timestamp: 0,
        })
        .unwrap();
}

fn gossip_peer(fx: &Fixture, account: AccountId, address: &str) {
    let key = key_of(fx, address, KeyOrigin::Autocrypt, None);
    fx.storage
        .clone()
        .put_autocrypt_peer(&AutocryptPeer {
            account,
            address: address.to_owned(),
            key: None,
            last_seen: 0,
            autocrypt_timestamp: i64::MIN,
            prefer_encrypt: false,
            gossip_key: Some(key),
            gossip_timestamp: NOW - DAY,
        })
        .unwrap();
}

fn recommend(
    engine: &Engine,
    account: AccountId,
    to: &[&str],
    reply_to: Option<MessageId>,
) -> EncryptionRecommendation {
    let recipients = to
        .iter()
        .map(|address| EmailAddress::parse(address).unwrap())
        .collect();
    let Response::EncryptionRecommendation(found) = engine
        .query(Query::EncryptionRecommendation {
            account,
            recipients,
            reply_to,
        })
        .unwrap()
    else {
        panic!("wrong response")
    };
    found
}

static MAILBOXES: AtomicUsize = AtomicUsize::new(0);

fn seed(fx: &Fixture, account: AccountId, raw: &[u8]) -> MessageId {
    let mut storage = fx.storage.clone();
    let name = format!("Box{}", MAILBOXES.fetch_add(1, Ordering::Relaxed));
    let mailbox = storage
        .create_local_mailbox(account, vec![name], MailboxRole::Other)
        .unwrap();
    storage
        .insert_messages(
            mailbox.mailbox.id,
            vec![NewMessage {
                raw: Some(raw.to_vec()),
                ..NewMessage::default()
            }],
        )
        .unwrap()
        .added
        .first()
        .unwrap()
        .id
}

fn read(engine: &Engine, id: MessageId) {
    let Response::MessageBody(_) = engine.query(Query::MessageBody { id }).unwrap() else {
        panic!("wrong response")
    };
}

fn peer_of(fx: &Fixture, account: AccountId, address: &str) -> Option<AutocryptPeer> {
    fx.storage.autocrypt_peer(account, address).unwrap()
}

#[test]
fn a_message_that_is_slow_to_open_holds_up_no_other() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let (engine, pgp) = start(&fx);
    pgp.opens_as(b"Content-Type: text/plain\r\n\r\nhi\r\n");
    let slow = seed(
        &fx,
        account,
        &[b"From: bob@example.org\r\n".as_slice(), ENCRYPTED].concat(),
    );
    let other = seed(
        &fx,
        account,
        b"From: carol@example.org\r\nAutocrypt: addr=carol@example.org; \
          keydata=carol@example.org\r\n\r\nhi\r\n",
    );
    let wait = Duration::from_secs(10);
    let (began, release) = pgp.hold_next_open();
    let (reads, was_read) = channel();
    let engine = &engine;
    std::thread::scope(|scope| {
        scope.spawn(move || read(engine, slow));
        began.recv_timeout(wait).unwrap();
        scope.spawn(move || {
            read(engine, other);
            reads.send(()).ok();
        });
        let outcome = was_read.recv_timeout(wait);
        release.send(()).ok();
        assert!(outcome.is_ok(), "the other message waited");
    });
}

#[test]
fn an_issuer_that_is_slow_to_answer_holds_up_only_the_message_being_written() {
    type Work = fn(&Engine, AccountId);
    let works: [(&str, Work); 3] = [
        ("the recommendation", |engine, account| {
            let found = recommend(engine, account, &["bob@example.org"], None);
            assert_eq!(found, Disable);
        }),
        ("the draft", |engine, account| {
            write_to_bob(engine, account, true);
        }),
        ("the message", |engine, account| {
            write_to_bob(engine, account, false);
        }),
    ];
    for (name, work) in works {
        let fx = Fixture::new();
        let account = fx.account("ada@example.com").id;
        let (engine, pgp) = start(&fx);
        let own = fx
            .storage
            .clone()
            .put_key(NewKey {
                scheme: CryptoScheme::Smime,
                fingerprint: "ADA".to_owned(),
                addresses: vec!["ada@example.com".to_owned()],
                names: Vec::new(),
                secret: true,
                account: Some(account),
                created: 1,
                expires: None,
                origin: KeyOrigin::Imported,
                protected: false,
                pending: false,
                revoked: false,
                public: b"ada@example.com".to_vec(),
            })
            .unwrap();
        fx.secrets
            .set(SecretSlot::PrivateKey(own.info.id), "secret")
            .unwrap();
        key_of(&fx, "bob@example.org", KeyOrigin::Signature, None);
        let other = seed(
            &fx,
            account,
            b"From: carol@example.org\r\nAutocrypt: addr=carol@example.org; \
              keydata=carol@example.org\r\n\r\nhi\r\n",
        );
        let wait = Duration::from_secs(10);
        let (began, release) = pgp.hold_next_trust();
        let (reads, was_read) = channel();
        let engine = &engine;
        std::thread::scope(|scope| {
            scope.spawn(move || work(engine, account));
            began.recv_timeout(wait).unwrap();
            scope.spawn(move || {
                read(engine, other);
                reads.send(()).ok();
            });
            let outcome = was_read.recv_timeout(wait);
            release.send(()).ok();
            assert!(outcome.is_ok(), "{name} held up the other message");
        });
    }
}

/// Encrypts a message to Bob, whose certificate nobody vouches for.
fn write_to_bob(engine: &Engine, account: AccountId, draft: bool) {
    let smime = Protection {
        scheme: CryptoScheme::Smime,
        sign: true,
        encrypt: true,
        inline: false,
    };
    let message = outgoing(&["bob@example.org"], &[], &[]);
    let refused = render_outgoing(&engine.shared, account, &message, Some(smime), draft);
    assert!(
        matches!(&refused, Err(Error::Crypto(CryptoError::Unusable(_)))),
        "{refused:?}"
    );
}

#[test]
fn a_public_copy_of_an_own_key_that_was_revoked_elsewhere_revokes_it() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let (engine, _) = start(&fx);
    let own = generate(&engine, account);
    engine
        .execute(Command::ImportKey(KeyImport {
            account: None,
            data: Bytes(b"ada@example.com+revoked".to_vec()),
            passphrase: None,
        }))
        .unwrap();
    let held = fx.storage.key(own.id).unwrap().unwrap().info;
    assert!(held.revoked && held.secret, "{held:?}");
    assert_eq!(held.account, Some(account));
    assert_eq!(
        fx.secrets
            .get(SecretSlot::PrivateKey(own.id))
            .unwrap()
            .as_deref(),
        Some("secret-key:ada@example.com+revoked")
    );
}

fn generate_protected(engine: &Engine, account: AccountId) -> KeyInfo {
    engine
        .execute(Command::GenerateKey {
            account,
            options: KeyGeneration {
                passphrase: Some("pw".to_owned()),
                ..KeyGeneration::default()
            },
        })
        .unwrap();
    let Response::Keys(mut keys) = engine.query(Query::Keys).unwrap() else {
        panic!("wrong response")
    };
    keys.pop().unwrap()
}

/// Imports a public copy of Ada's key that says it was revoked.
fn import_revoked_copy(engine: &Engine) {
    engine
        .execute(Command::ImportKey(KeyImport {
            account: None,
            data: Bytes(b"ada@example.com+revoked".to_vec()),
            passphrase: None,
        }))
        .unwrap();
}

#[test]
fn a_protected_key_stays_protected_when_a_public_copy_revokes_it() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let (engine, _) = start(&fx);
    let own = generate_protected(&engine, account);
    import_revoked_copy(&engine);
    let held = fx.storage.key(own.id).unwrap().unwrap().info;
    assert!(held.revoked && held.secret && held.protected, "{held:?}");
}

#[test]
fn a_revoked_copy_is_kept_although_the_secret_store_lost_the_secret_part() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let (engine, _) = start(&fx);
    let own = generate(&engine, account);
    fx.secrets.delete(SecretSlot::PrivateKey(own.id)).unwrap();
    import_revoked_copy(&engine);
    let held = fx.storage.key(own.id).unwrap().unwrap().info;
    assert!(held.revoked && held.secret, "{held:?}");
    assert_eq!(held.account, Some(account));
}

/// A secret store that, once armed, says that a write began and waits.
struct HeldSecrets {
    inner: MemorySecrets,
    held: Held,
}

type Held = Arc<Mutex<Option<(Sender<()>, Receiver<()>)>>>;

impl Secrets for HeldSecrets {
    fn get(&self, slot: SecretSlot) -> Result<Option<String>, SecretsError> {
        self.inner.get(slot)
    }

    fn set(&self, slot: SecretSlot, value: &str) -> Result<(), SecretsError> {
        let held = self.held.lock().unwrap().take();
        if let Some((begins, released)) = held {
            begins.send(()).ok();
            released.recv().ok();
        }
        self.inner.set(slot, value)
    }

    fn delete(&self, slot: SecretSlot) -> Result<(), SecretsError> {
        self.inner.delete(slot)
    }
}

#[test]
fn a_key_locked_while_its_signatures_are_renewed_stays_locked() {
    type Work = fn(&Engine, KeyId);
    let works: [(&str, Work); 2] = [
        ("a public copy", |engine, _| import_revoked_copy(engine)),
        ("a revocation", |engine, id| {
            engine
                .execute(Command::RevokeKey {
                    id,
                    reason: KeyRevocationReason::Superseded,
                    description: String::new(),
                })
                .unwrap();
        }),
    ];
    for (name, work) in works {
        let fx = Fixture::new();
        let account = fx.account("ada@example.com").id;
        let held = Held::default();
        let mut services = fx.services();
        services.crypto = Box::new(ScriptedPgp::default());
        services.secrets = Box::new(HeldSecrets {
            inner: fx.secrets.clone(),
            held: Arc::clone(&held),
        });
        let engine = Engine::new(services, manual_sync(10));
        let own = generate_protected(&engine, account);
        engine
            .execute(Command::UnlockKey {
                id: own.id,
                passphrase: "pw".into(),
            })
            .unwrap();
        let (begins, began) = channel();
        let (release, released) = channel();
        *held.lock().unwrap() = Some((begins, released));
        std::thread::scope(|scope| {
            scope.spawn(|| work(&engine, own.id));
            began.recv_timeout(Duration::from_secs(10)).unwrap();
            engine.execute(Command::LockKey { id: own.id }).unwrap();
            release.send(()).unwrap();
        });
        assert!(engine.shared.unlocked.lock().unwrap().is_empty(), "{name}");
    }
}

#[test]
fn a_verified_key_learned_from_mail_counts_without_a_header_that_advertises_it() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let (engine, _) = start(&fx);
    generate(&engine, account);
    let key = key_of(&fx, "bob@example.org", KeyOrigin::Autocrypt, None);
    let to_bob = || recommend(&engine, account, &["bob@example.org"], None);
    assert_eq!(to_bob(), Disable);
    fx.storage.clone().set_key_verified(key, Some(NOW)).unwrap();
    assert_eq!(to_bob(), Available);
}

#[test]
fn a_peer_announcing_another_key_than_the_verified_one_is_not_encrypted_to_by_default() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let (engine, _) = start(&fx);
    generate(&engine, account);
    engine
        .execute(Command::SetAutocryptPreference {
            account,
            preference: AutocryptPreference::Mutual,
        })
        .unwrap();
    autocrypt_peer(&fx, account, "bob@example.org", 0, true, None);
    let to_bob = || recommend(&engine, account, &["bob@example.org"], None);
    assert_eq!(to_bob(), Encrypt);
    // The person compared an earlier key of Bob's: mail still goes to it.
    let mut storage = fx.storage.clone();
    let compared = storage
        .put_key(NewKey {
            scheme: CryptoScheme::OpenPgp,
            fingerprint: "BOB-COMPARED".to_owned(),
            addresses: vec!["bob@example.org".to_owned()],
            names: Vec::new(),
            secret: false,
            account: None,
            created: 0,
            expires: None,
            origin: KeyOrigin::Autocrypt,
            protected: false,
            pending: false,
            revoked: false,
            public: b"bob-compared".to_vec(),
        })
        .unwrap()
        .info
        .id;
    storage.set_key_verified(compared, Some(NOW)).unwrap();
    assert_eq!(to_bob(), Available);
    // Comparing the one he announces settles it.
    let announced = peer_of(&fx, account, "bob@example.org")
        .and_then(|peer| peer.key)
        .unwrap();
    storage.set_key_verified(announced, Some(NOW)).unwrap();
    assert_eq!(to_bob(), Encrypt);
}

#[test]
fn importing_an_older_copy_of_a_key_does_not_undo_its_revocation() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let (engine, _) = start(&fx);
    let own = generate(&engine, account);
    engine
        .execute(Command::RevokeKey {
            id: own.id,
            reason: KeyRevocationReason::Superseded,
            description: String::new(),
        })
        .unwrap();
    for (account, copy) in [
        (Some(account), "secret-key:ada@example.com"),
        (None, "bob@example.org+revoked"),
        (None, "bob@example.org"),
    ] {
        engine
            .execute(Command::ImportKey(KeyImport {
                account,
                data: Bytes(copy.as_bytes().to_vec()),
                passphrase: None,
            }))
            .unwrap();
    }
    let Response::Keys(keys) = engine.query(Query::Keys).unwrap() else {
        panic!("wrong response")
    };
    assert_eq!(keys.len(), 2);
    assert!(keys.iter().all(|key| key.revoked), "{keys:?}");
    // The secret part says the same, so that a backup of it does too.
    assert_eq!(
        fx.secrets
            .get(SecretSlot::PrivateKey(own.id))
            .unwrap()
            .as_deref(),
        Some("secret-key:ada@example.com+revoked")
    );
}

#[test]
fn a_single_recipients_recommendation_follows_what_the_account_knows_of_the_key() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let (engine, _) = start(&fx);
    generate(&engine, account);

    // (recipient, what the account holds, the account asks for mutual)
    let set_mutual = |mutual| {
        engine
            .execute(Command::SetAutocryptPreference {
                account,
                preference: if mutual {
                    AutocryptPreference::Mutual
                } else {
                    AutocryptPreference::NoPreference
                },
            })
            .unwrap();
    };
    type Hold = fn(&Fixture, AccountId, &str);
    let table: [(&str, Hold, bool, EncryptionRecommendation); 17] = [
        ("nothing", |_, _, _| {}, true, Disable),
        (
            "a current key without a preference",
            |fx, account, who| autocrypt_peer(fx, account, who, 0, false, None),
            true,
            Available,
        ),
        (
            "a current key that wants mutual, for an account that does not",
            |fx, account, who| autocrypt_peer(fx, account, who, 0, true, None),
            false,
            Available,
        ),
        (
            "a current key that wants mutual, for an account that does",
            |fx, account, who| autocrypt_peer(fx, account, who, 0, true, None),
            true,
            Encrypt,
        ),
        (
            "a key exactly 35 days behind the newest mail",
            |fx, account, who| autocrypt_peer(fx, account, who, 35 * DAY, true, None),
            true,
            Encrypt,
        ),
        (
            "a key 35 days and a second behind the newest mail",
            |fx, account, who| autocrypt_peer(fx, account, who, 35 * DAY + 1, false, None),
            true,
            Discourage,
        ),
        (
            "a stale key that wanted mutual",
            |fx, account, who| autocrypt_peer(fx, account, who, 90 * DAY, true, None),
            true,
            Discourage,
        ),
        (
            "a stale key next to an imported one",
            |fx, account, who| {
                autocrypt_peer(fx, account, who, 90 * DAY, true, None);
                key_of(fx, who, KeyOrigin::Imported, None);
            },
            true,
            Available,
        ),
        (
            "a gossip key only",
            |fx, account, who| gossip_peer(fx, account, who),
            true,
            Discourage,
        ),
        (
            "an imported key that nobody advertises",
            |fx, _, who| {
                key_of(fx, who, KeyOrigin::Imported, None);
            },
            true,
            Available,
        ),
        (
            "an S/MIME certificate from a directory",
            |fx, _, who| {
                key_of(fx, who, KeyOrigin::Directory, None);
            },
            true,
            Available,
        ),
        (
            "a certificate that came with a signature and nobody trusts",
            |fx, _, who| {
                key_of(fx, who, KeyOrigin::Signature, None);
            },
            true,
            Disable,
        ),
        (
            "a key found by Web Key Directory",
            |fx, _, who| {
                key_of(fx, who, KeyOrigin::Wkd, None);
            },
            true,
            Available,
        ),
        (
            "an imported key that has expired",
            |fx, _, who| {
                key_of(fx, who, KeyOrigin::Imported, Some(NOW - 1));
            },
            true,
            Disable,
        ),
        (
            "an advertised key that has expired",
            |fx, account, who| autocrypt_peer(fx, account, who, 0, true, Some(NOW - 1)),
            true,
            Disable,
        ),
        (
            "an Autocrypt key that was never stored for anybody",
            |fx, _, who| {
                key_of(fx, who, KeyOrigin::Autocrypt, None);
            },
            true,
            Disable,
        ),
        (
            "an advertised key and a gossip key",
            |fx, account, who| {
                autocrypt_peer(fx, account, who, 0, false, None);
                let gossip = key_of(fx, who, KeyOrigin::Autocrypt, Some(NOW + 10 * DAY));
                let mut peer = fx.storage.autocrypt_peer(account, who).unwrap().unwrap();
                peer.gossip_key = Some(gossip);
                fx.storage.clone().put_autocrypt_peer(&peer).unwrap();
            },
            true,
            Available,
        ),
    ];
    assert_eq!(AUTOCRYPT_FRESHNESS, 35 * DAY);
    for (index, (what, hold, mutual, expected)) in table.into_iter().enumerate() {
        let who = format!("peer{index}@example.org");
        hold(&fx, account, &who);
        set_mutual(mutual);
        assert_eq!(
            recommend(&engine, account, &[&who], None),
            expected,
            "{what}"
        );
    }
}

#[test]
fn a_message_to_several_recipients_is_as_good_as_its_weakest() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let (engine, _) = start(&fx);
    generate(&engine, account);
    engine
        .execute(Command::SetAutocryptPreference {
            account,
            preference: AutocryptPreference::Mutual,
        })
        .unwrap();
    autocrypt_peer(&fx, account, "mutual@example.org", 0, true, None);
    autocrypt_peer(&fx, account, "also-mutual@example.org", 0, true, None);
    autocrypt_peer(&fx, account, "plain@example.org", 0, false, None);
    autocrypt_peer(&fx, account, "stale@example.org", 60 * DAY, true, None);
    gossip_peer(&fx, account, "gossip@example.org");

    let all = |to: &[&str]| recommend(&engine, account, to, None);
    assert_eq!(
        all(&["mutual@example.org", "also-mutual@example.org"]),
        Encrypt
    );
    assert_eq!(all(&["mutual@example.org", "plain@example.org"]), Available);
    assert_eq!(all(&["plain@example.org", "stale@example.org"]), Discourage);
    assert_eq!(
        all(&["mutual@example.org", "gossip@example.org"]),
        Discourage
    );
    assert_eq!(all(&["plain@example.org", "stranger@example.org"]), Disable);
    assert_eq!(
        all(&[
            "stale@example.org",
            "stranger@example.org",
            "plain@example.org"
        ]),
        Disable
    );
    assert_eq!(all(&[]), Disable);
}

#[test]
fn an_account_without_a_key_of_its_own_cannot_encrypt() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let (engine, _) = start(&fx);
    autocrypt_peer(&fx, account, "bob@example.org", 0, true, None);
    assert_eq!(
        recommend(&engine, account, &["bob@example.org"], None),
        Disable
    );
    generate(&engine, account);
    assert_ne!(
        recommend(&engine, account, &["bob@example.org"], None),
        Disable
    );
    assert!(matches!(
        engine.query(Query::EncryptionRecommendation {
            account: AccountId::new(999),
            recipients: Vec::new(),
            reply_to: None,
        }),
        Err(Error::AccountNotFound(_))
    ));
}

#[test]
fn an_answer_to_an_encrypted_message_is_encrypted_unless_a_key_is_doubtful() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let (engine, pgp) = start(&fx);
    generate(&engine, account);
    autocrypt_peer(&fx, account, "bob@example.org", 0, false, None);
    autocrypt_peer(&fx, account, "old@example.org", 60 * DAY, false, None);
    let plain = seed(
        &fx,
        account,
        b"From: bob@example.org\r\nTo: ada@example.com\r\nContent-Type: text/plain\r\n\r\nhi\r\n",
    );
    let sealed = seed(
        &fx,
        account,
        &[
            b"From: bob@example.org\r\nTo: ada@example.com\r\n".as_slice(),
            ENCRYPTED,
        ]
        .concat(),
    );
    pgp.opens_as(b"Content-Type: text/plain\r\n\r\nsecret\r\n");
    let bob = ["bob@example.org"];
    // Mail that was not encrypted does not make its answer encrypted.
    assert_eq!(recommend(&engine, account, &bob, Some(plain)), Available);
    assert_eq!(recommend(&engine, account, &bob, Some(sealed)), Encrypt);
    assert_eq!(recommend(&engine, account, &bob, None), Available);
    assert_eq!(
        recommend(&engine, account, &["old@example.org"], Some(sealed)),
        Discourage
    );
    assert_eq!(
        recommend(&engine, account, &["stranger@example.org"], Some(sealed)),
        Disable
    );
    // Anybody can write a header that announces another key than the one the
    // person verified: it must not send the answer in the clear.
    let carol = key_of(&fx, "carol@example.org", KeyOrigin::Imported, None);
    fx.storage
        .clone()
        .set_key_verified(carol, Some(NOW))
        .unwrap();
    autocrypt_peer(&fx, account, "carol@example.org", 0, true, None);
    assert_eq!(
        recommend(&engine, account, &["carol@example.org"], Some(sealed)),
        Encrypt
    );
    assert!(matches!(
        engine.query(Query::EncryptionRecommendation {
            account,
            recipients: Vec::new(),
            reply_to: Some(MessageId::new(404)),
        }),
        Err(Error::MessageNotFound(_))
    ));
}

fn outgoing(to: &[&str], cc: &[&str], bcc: &[&str]) -> Outgoing<'static> {
    let people = |list: &[&str]| list.iter().map(|address| person(None, address)).collect();
    Outgoing {
        from: person(None, "ada@example.com"),
        reply_to: None,
        to: people(to),
        cc: people(cc),
        bcc: people(bcc),
        subject: "private".into(),
        text: Some("plaintext".into()),
        html: None,
        files: Vec::new(),
        reply: None,
        date: NOW,
        message_id: "1@example.com".into(),
        request_receipt: false,
        autocrypt: None,
        priority: None,
        sensitivity: None,
        headers: Vec::new(),
        calendar: None,
    }
}

const ENCRYPT: Protection = Protection {
    scheme: CryptoScheme::OpenPgp,
    sign: false,
    encrypt: true,
    inline: false,
};

fn headers_of(entity: &[u8]) -> String {
    let text = String::from_utf8_lossy(entity);
    text.split("\r\n\r\n").next().unwrap_or_default().to_owned()
}

/// The person's verdict stands against whatever arrives later: a newer
/// `Autocrypt` header, or a newer key from a directory.
#[test]
fn mail_goes_to_the_verified_key_although_newer_ones_were_found() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let (engine, pgp) = start(&fx);
    generate(&engine, account);
    let held = |public: &str, address: &str, origin, created, verified: bool| {
        let mut storage = fx.storage.clone();
        let id = storage
            .put_key(NewKey {
                scheme: CryptoScheme::OpenPgp,
                fingerprint: public.to_ascii_uppercase(),
                addresses: vec![address.to_owned()],
                names: Vec::new(),
                secret: false,
                account: None,
                created,
                expires: None,
                origin,
                protected: false,
                pending: false,
                revoked: false,
                public: public.as_bytes().to_vec(),
            })
            .unwrap()
            .info
            .id;
        if verified {
            storage.set_key_verified(id, Some(NOW)).unwrap();
        }
    };
    // Bob's header now gives another key than the one that was compared.
    autocrypt_peer(&fx, account, "bob@example.org", 0, false, None);
    held(
        "bob-compared",
        "bob@example.org",
        KeyOrigin::Autocrypt,
        1,
        true,
    );
    held(
        "carol-compared",
        "carol@example.org",
        KeyOrigin::Wkd,
        1,
        true,
    );
    held("carol-newer", "carol@example.org", KeyOrigin::Wkd, 5, false);

    render_outgoing(
        &engine.shared,
        account,
        &outgoing(&["bob@example.org", "carol@example.org"], &[], &[]),
        Some(ENCRYPT),
        false,
    )
    .unwrap();
    let head = headers_of(&pgp.protected().pop().unwrap());
    assert!(head.contains("keydata=bob-compared"), "{head}");
    assert!(head.contains("keydata=carol-compared"), "{head}");
}

#[test]
fn an_encrypted_message_to_several_people_gossips_the_visible_recipients_keys() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let (engine, pgp) = start(&fx);
    generate(&engine, account);
    for who in ["bob@example.org", "carol@example.org", "dave@example.org"] {
        autocrypt_peer(&fx, account, who, 0, false, None);
    }
    let send = |message: &Outgoing<'_>, protection| {
        render_outgoing(&engine.shared, account, message, Some(protection), false).unwrap();
        pgp.protected().pop().unwrap()
    };

    let entity = send(
        &outgoing(
            &["bob@example.org"],
            &["carol@example.org"],
            &["dave@example.org"],
        ),
        ENCRYPT,
    );
    let head = headers_of(&entity);
    assert!(
        head.contains("Autocrypt-Gossip: addr=bob@example.org; keydata=bob@example.org"),
        "{head}"
    );
    assert!(
        head.contains("Autocrypt-Gossip: addr=carol@example.org; keydata=carol@example.org"),
        "{head}"
    );
    // A blind copy stays blind, and the sender is not gossiped about. The
    // protected headers (RFC 9788) name the sender, so look at gossip only.
    assert!(!head.contains("dave@example.org"), "{head}");
    assert!(!head.contains("addr=ada@example.com"), "{head}");
    assert!(String::from_utf8_lossy(&entity).contains("plaintext"));

    // One recipient has nobody to be told of.
    let alone = send(&outgoing(&["bob@example.org"], &[], &[]), ENCRYPT);
    assert!(!headers_of(&alone).contains("Autocrypt-Gossip"));

    // Mail that is only signed is not encrypted: no keys go with it.
    let signed = send(
        &outgoing(&["bob@example.org", "carol@example.org"], &[], &[]),
        Protection {
            sign: true,
            encrypt: false,
            ..ENCRYPT
        },
    );
    assert!(!headers_of(&signed).contains("Autocrypt-Gossip"));

    // Inline PGP has no header block of its own for them.
    let inline = send(
        &outgoing(&["bob@example.org", "carol@example.org"], &[], &[]),
        Protection {
            inline: true,
            ..ENCRYPT
        },
    );
    assert!(!headers_of(&inline).contains("Autocrypt-Gossip"));
}

#[test]
fn a_key_is_found_however_an_international_domain_is_spelled() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let (engine, pgp) = start(&fx);
    generate(&engine, account);
    let mail = b"From: bob@xn--bcher-kva.example\r\nTo: ada@example.com\r\n\
        Date: Sun, 30 Nov 2025 00:00:00 +0000\r\n\
        Autocrypt: addr=bob@xn--bcher-kva.example; keydata=bob-key\r\n\r\nhi\r\n";
    super::super::received_headers(&engine.shared, account, mail).unwrap();
    key_of(&fx, "eve@b\u{fc}cher.example", KeyOrigin::Imported, None);

    for (who, key) in [
        ("bob@xn--bcher-kva.example", "bob-key"),
        ("bob@b\u{fc}cher.example", "bob-key"),
        ("eve@xn--bcher-kva.example", "eve@b\u{fc}cher.example"),
        ("eve@b\u{fc}cher.example", "eve@b\u{fc}cher.example"),
    ] {
        assert_eq!(
            recommend(&engine, account, &[who], None),
            Available,
            "{who}"
        );
        // Gossip shows which key each was encrypted to.
        autocrypt_peer(&fx, account, "carol@example.org", 0, false, None);
        render_outgoing(
            &engine.shared,
            account,
            &outgoing(&[who, "carol@example.org"], &[], &[]),
            Some(ENCRYPT),
            false,
        )
        .unwrap();
        let head = headers_of(&pgp.protected().pop().unwrap());
        assert!(
            head.contains(&format!("keydata={key}\r\n")),
            "{who}: {head}"
        );
    }
    assert!(peer_of(&fx, account, "bob@b\u{fc}cher.example").is_none());
}

#[test]
fn gossip_in_an_encrypted_message_teaches_the_keys_of_its_other_recipients() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let (engine, pgp) = start(&fx);
    generate(&engine, account);
    let raw = |date: &str| {
        [
            format!(
                "From: bob@example.org\r\nTo: ada@example.com, Carol <carol@example.org>\r\nCc: dave@example.org\r\nDate: {date}\r\n"
            )
            .into_bytes(),
            ENCRYPTED.to_vec(),
        ]
        .concat()
    };
    let inner = |carol: &str| {
        format!(
            "Autocrypt-Gossip: addr=carol@example.org;\r\n keydata={carol}\r\nAutocrypt-Gossip: addr=Dave@Example.org; keydata=dave-key\r\nAutocrypt-Gossip: addr=mallory@example.org; keydata=mallory-key\r\nAutocrypt-Gossip: addr=ada@example.com; keydata=ada-forged\r\nAutocrypt-Gossip: nonsense\r\nContent-Type: text/plain\r\n\r\nhello\r\n"
        )
    };

    pgp.opens_as(inner("carol-old").as_bytes());
    let first = seed(&fx, account, &raw("Sat, 29 Nov 2025 00:00:00 +0000"));
    read(&engine, first);
    let carol = peer_of(&fx, account, "carol@example.org").unwrap();
    let old_key = carol.gossip_key.unwrap();
    assert_eq!(carol.gossip_timestamp, 1_764_374_400);
    assert_eq!(carol.key, None);
    assert!(!carol.prefer_encrypt);
    let dave = peer_of(&fx, account, "dave@example.org").unwrap();
    assert!(dave.gossip_key.is_some());
    // Only the people the message went to, and not the account itself.
    assert!(peer_of(&fx, account, "mallory@example.org").is_none());
    assert!(peer_of(&fx, account, "ada@example.com").is_none());
    assert!(peer_of(&fx, account, "bob@example.org").is_none());
    let Response::Keys(keys) = engine.query(Query::Keys).unwrap() else {
        panic!("wrong response")
    };
    assert!(
        keys.iter()
            .any(|key| key.id == old_key && key.origin == KeyOrigin::Autocrypt)
    );
    assert!(
        !keys
            .iter()
            .any(|key| key.addresses.iter().any(|a| a == "mallory@example.org"))
    );

    // The gossip key serves, with misgivings.
    assert_eq!(
        recommend(&engine, account, &["carol@example.org"], None),
        Discourage
    );
    render_outgoing(
        &engine.shared,
        account,
        &outgoing(&["carol@example.org"], &[], &[]),
        Some(ENCRYPT),
        false,
    )
    .unwrap();

    // An older message cannot take the place of a newer one's gossip.
    pgp.opens_as(inner("carol-older").as_bytes());
    let older = seed(&fx, account, &raw("Fri, 28 Nov 2025 00:00:00 +0000"));
    read(&engine, older);
    assert_eq!(
        peer_of(&fx, account, "carol@example.org")
            .unwrap()
            .gossip_key,
        Some(old_key)
    );

    // A newer one does.
    pgp.opens_as(inner("carol-new").as_bytes());
    let newer = seed(&fx, account, &raw("Sun, 30 Nov 2025 00:00:00 +0000"));
    read(&engine, newer);
    let carol = peer_of(&fx, account, "carol@example.org").unwrap();
    assert_ne!(carol.gossip_key, Some(old_key));
    assert_eq!(carol.gossip_timestamp, 1_764_460_800);
}

/// Delivers a message with this date that carries a key ending then.
type Teach<'a> = &'a dyn Fn(&str, i64);

#[test]
fn a_renewed_key_replaces_the_expired_copy_and_an_older_copy_does_not() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let (engine, pgp) = start(&fx);
    generate(&engine, account);
    let (soon, later) = (NOW - DAY, NOW + 365 * DAY);
    let header = |date: &str, ends: i64| {
        let raw = format!(
            "From: bob@example.org\r\nDate: {date}\r\n\
             Autocrypt: addr=bob@example.org; keydata=bob@example.org+until:{ends}\r\n\r\nhi\r\n"
        );
        super::super::received_headers(&engine.shared, account, raw.as_bytes()).unwrap();
    };
    let gossip = |date: &str, ends: i64| {
        pgp.opens_as(
            format!(
                "Autocrypt-Gossip: addr=carol@example.org; keydata=carol@example.org+until:{ends}\r\n\
                 Content-Type: text/plain\r\n\r\nhi\r\n"
            )
            .as_bytes(),
        );
        let raw = [
            format!(
                "From: bob@example.org\r\nTo: ada@example.com, carol@example.org\r\nDate: {date}\r\n"
            )
            .as_bytes(),
            ENCRYPTED,
        ]
        .concat();
        read(&engine, seed(&fx, account, &raw));
    };
    let learned = |peer: &str| {
        let peer = peer_of(&fx, account, peer).unwrap();
        let id = peer.key.or(peer.gossip_key).unwrap();
        fx.storage.key(id).unwrap().unwrap().info
    };
    let teach: [(&str, Teach<'_>); 2] =
        [("bob@example.org", &header), ("carol@example.org", &gossip)];
    for (who, teach) in teach {
        teach("1 Nov 2025 00:00:00 +0000", soon);
        let first = learned(who);
        assert_eq!(first.expires, Some(soon), "{who}");
        assert_eq!(recommend(&engine, account, &[who], None), Disable, "{who}");

        teach("10 Nov 2025 00:00:00 +0000", later);
        let renewed = learned(who);
        assert_eq!(renewed.id, first.id, "{who}");
        assert_eq!(renewed.origin, KeyOrigin::Autocrypt, "{who}");
        assert_eq!(renewed.expires, Some(later), "{who}");
        assert_ne!(recommend(&engine, account, &[who], None), Disable, "{who}");

        // A program that still sends the old copy takes nothing back.
        teach("20 Nov 2025 00:00:00 +0000", soon);
        assert_eq!(learned(who).expires, Some(later), "{who}");
    }
}

#[test]
fn a_received_copy_of_an_own_key_leaves_the_key_and_its_secret_alone() {
    let fx = Fixture::new();
    let ada = fx.account("ada@example.com").id;
    let bob = fx.account("bob@example.org").id;
    let (engine, _) = start(&fx);
    let own = generate(&engine, bob);
    let raw = b"From: bob@example.org\r\nDate: 1 Nov 2025 00:00:00 +0000\r\n\
        Autocrypt: addr=bob@example.org; keydata=bob@example.org+until:9999999999\r\n\r\nhi\r\n";
    super::super::received_headers(&engine.shared, ada, raw).unwrap();
    assert_eq!(
        peer_of(&fx, ada, "bob@example.org").unwrap().key,
        Some(own.id)
    );
    assert_eq!(fx.storage.key(own.id).unwrap().unwrap().info, own);
}

#[test]
fn gossip_outside_an_encrypted_payload_is_not_believed() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let (engine, _) = start(&fx);
    generate(&engine, account);
    let header = "Autocrypt-Gossip: addr=carol@example.org; keydata=carol-key\r\n";
    // In the clear: anybody on the way could have written it.
    let plain = seed(
        &fx,
        account,
        format!("From: bob@example.org\r\nTo: ada@example.com, carol@example.org\r\n{header}Content-Type: text/plain\r\n\r\nhi\r\n").as_bytes(),
    );
    read(&engine, plain);
    assert!(peer_of(&fx, account, "carol@example.org").is_none());
}

#[test]
fn a_setup_message_is_read_with_its_code_and_gives_the_account_its_key_back() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let (engine, pgp) = start(&fx);
    let message = |code: &str, prefer| {
        let sealed = pgp
            .autocrypt_setup_seal("secret-key:ada@example.com", prefer, code)
            .unwrap();
        seed(
            &fx,
            account,
            format!(
                "From: ada@example.com\r\nTo: ada@example.com\r\nSubject: Autocrypt Setup Message\r\nAutocrypt-Setup-Message: v1\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nexplanation\r\n--b\r\nContent-Type: application/autocrypt-setup\r\nContent-Disposition: attachment; filename=\"autocrypt-setup-message.html\"\r\n\r\n<html><body>\r\n<pre>\r\n{sealed}\r\n</pre>\r\n</body></html>\r\n--b--\r\n"
            )
            .as_bytes(),
        )
    };
    let import = |id, code: &str| {
        engine.execute(Command::ImportAutocryptSetupMessage {
            message: id,
            setup_code: code.to_owned(),
        })
    };
    let keys = || {
        let Response::Keys(keys) = engine.query(Query::Keys).unwrap() else {
            panic!("wrong response")
        };
        keys
    };
    let preference = || {
        let Response::AutocryptPreference(found) = engine
            .query(Query::AutocryptPreference { account })
            .unwrap()
        else {
            panic!("wrong response")
        };
        found
    };

    let id = message(CODE, true);
    // A wrong code, and one that is no code, change nothing.
    let wrong = "1742-0185-6197-1303-7016-8412-3581-4441-0000";
    let error = import(id, wrong).unwrap_err();
    assert!(
        matches!(&error, Error::Crypto(CryptoError::WrongPassphrase)),
        "{error}"
    );
    assert_eq!(Failure::from(error).kind, FailureKind::InvalidInput);
    assert!(matches!(
        import(id, "1234"),
        Err(Error::Crypto(CryptoError::Malformed(_)))
    ));
    assert!(keys().is_empty());
    assert_eq!(preference(), AutocryptPreference::NoPreference);

    // The right one, however the person typed it, gives the key.
    import(id, &CODE.replace('-', " ")).unwrap();
    let held = keys();
    let key = held.first().unwrap();
    assert!(key.secret && !key.pending);
    assert_eq!(key.account, Some(account));
    assert_eq!(key.origin, KeyOrigin::Imported);
    assert_eq!(key.addresses, ["ada@example.com"]);
    assert_eq!(
        fx.secrets
            .get(SecretSlot::PrivateKey(key.id))
            .unwrap()
            .as_deref(),
        Some("secret-key:ada@example.com")
    );
    assert_eq!(preference(), AutocryptPreference::Mutual);

    // A key that asked for no preference takes the preference back.
    let calm = message(CODE, false);
    import(calm, CODE).unwrap();
    assert_eq!(preference(), AutocryptPreference::NoPreference);
    assert_eq!(keys().len(), 1);

    // Mail that is no Setup Message is refused as such.
    let other = seed(
        &fx,
        account,
        b"From: bob@example.org\r\nContent-Type: text/plain\r\n\r\nhi\r\n",
    );
    let error = import(other, CODE).unwrap_err();
    assert!(
        matches!(error, Error::Crypto(CryptoError::Malformed(_))),
        "{error}"
    );
    assert!(matches!(
        import(MessageId::new(404), CODE),
        Err(Error::MessageNotFound(_))
    ));
}

#[test]
fn a_setup_message_is_queued_unencrypted_to_the_accounts_own_address_and_opens_with_its_code() {
    let fx = Fixture::new();
    let account = fx.configured_account("ada@example.com").id;
    let (engine, _) = start(&fx);
    let send = |code: &str| {
        engine.execute(Command::SendAutocryptSetupMessage {
            account,
            setup_code: code.to_owned(),
        })
    };
    // No key, nothing to send; a code that is no code, nothing either.
    assert!(matches!(
        send(CODE),
        Err(Error::Crypto(CryptoError::Unusable(_)))
    ));
    let own = generate(&engine, account);
    assert!(matches!(
        send("1234"),
        Err(Error::Crypto(CryptoError::Malformed(_)))
    ));
    assert!(fx.storage.outbox(None).unwrap().is_empty());
    assert!(matches!(
        engine.execute(Command::SendAutocryptSetupMessage {
            account: AccountId::new(999),
            setup_code: CODE.to_owned(),
        }),
        Err(Error::AccountNotFound(_))
    ));

    engine
        .execute(Command::SetAutocryptPreference {
            account,
            preference: AutocryptPreference::Mutual,
        })
        .unwrap();
    send(CODE).unwrap();
    let queued = fx.storage.outbox(None).unwrap();
    let [entry] = queued.as_slice() else {
        panic!("expected one queued message, found {}", queued.len())
    };
    assert_eq!(entry.envelope.recipients, ["ada@example.com"]);
    let raw = fx.storage.outbox_raw(entry.item.id).unwrap().unwrap();
    let text = String::from_utf8_lossy(&raw);
    assert!(text.contains("Autocrypt-Setup-Message: v1\r\n"), "{text}");
    assert!(text.contains("multipart/mixed"), "{text}");
    assert!(text.contains("application/autocrypt-setup"), "{text}");
    assert!(!text.contains("multipart/encrypted"), "{text}");

    // What another device receives opens with the code, and only with it.
    let received = seed(&fx, account, &raw);
    let wrong = engine
        .execute(Command::ImportAutocryptSetupMessage {
            message: received,
            setup_code: "1742-0185-6197-1303-7016-8412-3581-4441-0000".to_owned(),
        })
        .unwrap_err();
    assert!(matches!(wrong, Error::Crypto(CryptoError::WrongPassphrase)));
    // The device forgets the key, as a new one would not have it.
    engine.execute(Command::RemoveKey { id: own.id }).unwrap();
    engine
        .execute(Command::ImportAutocryptSetupMessage {
            message: received,
            setup_code: CODE.to_owned(),
        })
        .unwrap();
    let Response::AutocryptPreference(preference) = engine
        .query(Query::AutocryptPreference { account })
        .unwrap()
    else {
        panic!("wrong response")
    };
    assert_eq!(preference, AutocryptPreference::Mutual);
    let Response::Keys(keys) = engine.query(Query::Keys).unwrap() else {
        panic!("wrong response")
    };
    let [key] = keys.as_slice() else {
        panic!("expected the one key back, found {}", keys.len())
    };
    assert!(key.secret);
    assert_eq!(key.account, Some(account));
}

const INLINE_ENCRYPT: Protection = Protection {
    scheme: CryptoScheme::OpenPgp,
    sign: false,
    encrypt: true,
    inline: true,
};

/// A draft with an HTML body and one file, written to Bob.
fn html_with_a_file() -> Outgoing<'static> {
    Outgoing {
        text: None,
        html: Some("<p>Hello <b>Bob</b></p>".into()),
        files: vec![File {
            name: "report.pdf".into(),
            mime_type: "application/pdf".into(),
            content_id: None,
            data: b"PDF",
        }],
        ..outgoing(&["bob@example.org"], &[], &[])
    }
}

/// The attachments of a rendered message with the bytes of each.
fn attachments_of(raw: &[u8]) -> Vec<(String, String, Vec<u8>)> {
    crate::parse::body(MessageId::new(1), raw)
        .attachments
        .into_iter()
        .map(|attachment| {
            let data = crate::parse::part(raw, &attachment.part).unwrap();
            (attachment.name.unwrap(), attachment.mime_type, data)
        })
        .collect()
}

#[test]
fn inline_pgp_encrypts_the_text_of_an_html_draft_and_each_file_on_its_own() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let (engine, pgp) = start(&fx);
    generate(&engine, account);
    autocrypt_peer(&fx, account, "bob@example.org", 0, false, None);

    let raw = render_outgoing(
        &engine.shared,
        account,
        &html_with_a_file(),
        Some(INLINE_ENCRYPT),
        false,
    )
    .unwrap();

    // The crypto layer was given the page's text, not the page.
    let entity = String::from_utf8(pgp.protected().pop().unwrap()).unwrap();
    assert!(entity.starts_with("Content-Type: text/plain"), "{entity}");
    assert!(
        entity.contains("Hello Bob") && !entity.contains("<p>"),
        "{entity}"
    );
    assert_eq!(pgp.protected_files(), [b"PDF".to_vec()]);
    // The file travels as what the crypto layer made of it, under its
    // name with `.pgp`, and nowhere in the clear.
    assert_eq!(
        attachments_of(&raw),
        [(
            "report.pdf.pgp".to_owned(),
            "application/octet-stream".to_owned(),
            b"sealed:PDF".to_vec()
        )]
    );
    assert!(!String::from_utf8_lossy(&raw).contains("<p>"));
}

#[test]
fn inline_pgp_signs_each_file_as_it_is_with_a_detached_signature_beside_it() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let (engine, pgp) = start(&fx);
    generate(&engine, account);

    let raw = render_outgoing(
        &engine.shared,
        account,
        &html_with_a_file(),
        Some(Protection {
            sign: true,
            encrypt: false,
            ..INLINE_ENCRYPT
        }),
        false,
    )
    .unwrap();

    assert_eq!(pgp.protected_files(), [b"PDF".to_vec()]);
    assert_eq!(
        attachments_of(&raw),
        [
            (
                "report.pdf".to_owned(),
                "application/pdf".to_owned(),
                b"PDF".to_vec()
            ),
            (
                "report.pdf.sig".to_owned(),
                "application/pgp-signature".to_owned(),
                b"sealed:PDF".to_vec()
            ),
        ]
    );
}

#[test]
fn inline_pgp_refuses_an_invitation_and_a_message_without_files_stays_a_single_part() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let (engine, pgp) = start(&fx);
    generate(&engine, account);
    autocrypt_peer(&fx, account, "bob@example.org", 0, false, None);

    let invitation = Outgoing {
        calendar: Some(Calendar {
            method: InvitationMethod::Request,
            ics: "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".into(),
        }),
        ..html_with_a_file()
    };
    let refused = render_outgoing(
        &engine.shared,
        account,
        &invitation,
        Some(INLINE_ENCRYPT),
        false,
    );
    assert!(matches!(
        refused,
        Err(Error::Crypto(CryptoError::Unsupported(_)))
    ));
    assert!(pgp.protected_files().is_empty());

    let raw = render_outgoing(
        &engine.shared,
        account,
        &Outgoing {
            files: Vec::new(),
            ..html_with_a_file()
        },
        Some(INLINE_ENCRYPT),
        false,
    )
    .unwrap();
    assert!(attachments_of(&raw).is_empty());
    assert!(pgp.protected_files().is_empty());
}

/// A message from Bob with a text and the attachment `name`.
fn with_an_attachment(name: &str, mime_type: &str) -> Vec<u8> {
    format!(
        "From: bob@example.org\r\nTo: ada@example.com\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=m\r\n\r\n\
         --m\r\nContent-Type: text/plain\r\n\r\nsee attached\r\n\
         --m\r\nContent-Type: {mime_type}; name=\"{name}\"\r\n\
         Content-Disposition: attachment; filename=\"{name}\"\r\n\
         Content-Transfer-Encoding: base64\r\n\r\nQUJD\r\n--m--\r\n"
    )
    .into_bytes()
}

#[test]
fn an_encrypted_attachment_reads_as_the_file_and_says_it_was_decrypted() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let (engine, pgp) = start(&fx);
    pgp.opens_as(
        b"Content-Type: multipart/mixed; boundary=o\r\n\r\n\
          --o\r\nContent-Type: text/plain\r\n\r\nsee attached\r\n\
          --o\r\nContent-Type: application/pdf; name=\"plans.pdf\"\r\n\
          Content-Disposition: attachment; filename=\"plans.pdf\"\r\n\
          Content-Transfer-Encoding: base64\r\n\r\nUERG\r\n--o--\r\n",
    );
    let id = seed(
        &fx,
        account,
        &with_an_attachment("plans.pdf.pgp", "application/octet-stream"),
    );

    let Response::MessageBody(body) = engine.query(Query::MessageBody { id }).unwrap() else {
        panic!("wrong response")
    };
    assert!(body.security.unwrap().decrypted);
    let [file] = body.attachments.as_slice() else {
        panic!("expected the one file")
    };
    assert_eq!(file.name.as_deref(), Some("plans.pdf"));
    assert_eq!(file.mime_type, "application/pdf");
    let Response::Attachment(bytes) = engine
        .query(Query::Attachment {
            message: id,
            part: file.part.clone(),
            range: None,
        })
        .unwrap()
    else {
        panic!("wrong response")
    };
    assert_eq!(bytes.0, b"PDF");
}

#[test]
fn a_public_key_attached_to_a_message_is_not_taken_for_an_encrypted_file() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let (engine, pgp) = start(&fx);
    pgp.opens_as(b"Content-Type: text/plain\r\n\r\nnever shown\r\n");
    let id = seed(
        &fx,
        account,
        &with_an_attachment("OpenPGP_0xABCD.asc", "application/pgp-keys"),
    );

    let Response::MessageBody(body) = engine.query(Query::MessageBody { id }).unwrap() else {
        panic!("wrong response")
    };
    assert_eq!(body.security, None);
    assert_eq!(body.text.as_deref().map(str::trim), Some("see attached"));
}
