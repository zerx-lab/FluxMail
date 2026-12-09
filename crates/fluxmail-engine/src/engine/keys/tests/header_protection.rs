//! RFC 9788 header protection from sending to reading, through a crypto
//! stand-in that seals an entity by labelling it and opens it again.

use fluxmail_proto::{
    AccountId, Bytes, Command, CryptoScheme, Event, KeyGeneration, KeyImport, MailboxRole,
    MessageBody, MessageId, MessageSecurity, Protection, Query, Response, Signature,
    SignatureStatus,
};

use super::{CryptoBox, Fixture, generate_with, manual_sync, plain_outgoing};
use crate::compose::{Outgoing, Reply};
use crate::testing::person;
use crate::{Engine, NewMessage, Protect, Storage, Unprotected, parse};

use super::render_outgoing;

/// What the stand-in makes of a [`Protect`] request for an entity that
/// carries protected headers (it has an `hp` parameter): the outer entity
/// of the kind the standard names, whose body is the label `loopback:` with
/// whether it is encrypted and how it is signed, then the entity as it was.
pub(super) fn seal(request: &Protect<'_>) -> Option<Vec<u8>> {
    if !request.entity.windows(4).any(|window| window == b"hp=\"") {
        return None;
    }
    Some(wrap(
        request.scheme,
        !request.encrypt_to.is_empty(),
        request.sign.is_some().then_some("valid"),
        request.entity,
    ))
}

/// The outer entity [`seal`] makes; tests write it by hand for payloads
/// that [`seal`] would not make.
pub(super) fn wrap(
    scheme: CryptoScheme,
    encrypted: bool,
    signature: Option<&str>,
    entity: &[u8],
) -> Vec<u8> {
    let kind = match (scheme, encrypted) {
        (CryptoScheme::OpenPgp, true) => {
            "multipart/encrypted; protocol=\"application/pgp-encrypted\"; boundary=crypto"
        }
        (CryptoScheme::Smime, true) => "application/pkcs7-mime; smime-type=enveloped-data",
        (CryptoScheme::OpenPgp, false) => {
            "multipart/signed; protocol=\"application/pgp-signature\"; boundary=crypto"
        }
        (CryptoScheme::Smime, false) => {
            "multipart/signed; protocol=\"application/pkcs7-signature\"; boundary=crypto"
        }
    };
    let mut out = format!(
        "Content-Type: {kind}\r\n\r\nloopback:{}:{}\r\n",
        u8::from(encrypted),
        signature.unwrap_or("none")
    )
    .into_bytes();
    out.extend_from_slice(entity);
    out
}

/// What the stand-in finds in a message [`wrap`] made.
pub(super) fn open(raw: &[u8]) -> Option<Unprotected> {
    let split = raw.windows(4).position(|window| window == b"\r\n\r\n")?;
    let body = raw
        .get(split.checked_add(4)?..)?
        .strip_prefix(b"loopback:")?;
    let line = body.windows(2).position(|window| window == b"\r\n")?;
    let label = std::str::from_utf8(body.get(..line)?).ok()?;
    let (encrypted, signature) = label.split_once(':')?;
    let encrypted = encrypted == "1";
    Some(Unprotected {
        security: MessageSecurity {
            scheme: if String::from_utf8_lossy(raw).contains("pkcs7") {
                CryptoScheme::Smime
            } else {
                CryptoScheme::OpenPgp
            },
            encrypted,
            decrypted: encrypted,
            signature: match signature {
                "valid" => Some(SignatureStatus::Valid),
                "invalid" => Some(SignatureStatus::Invalid),
                _ => None,
            }
            .map(|status| Signature {
                status,
                signer: None,
                fingerprint: None,
                note: None,
            }),
        },
        entity: Some(body.get(line.checked_add(2)?..)?.to_vec()),
        learned: None,
    })
}

/// An engine whose crypto is the loopback stand-in.
fn loopback_engine(fx: &Fixture) -> Engine {
    let mut services = fx.services();
    services.crypto = Box::new(CryptoBox { loopback: true });
    Engine::new(services, manual_sync(10))
}

const BOB_AUTOCRYPT: &[u8] =
    b"From: bob@example.com\r\nDate: 1 Jan 2025 00:00:00 +0000\r\nAutocrypt: bob@example.com\r\n\r\nhello\r\n";

/// An engine whose account `ada@example.com` has an OpenPGP key and knows
/// bob's from an `Autocrypt` header.
fn pgp(fx: &Fixture, account: AccountId) -> Engine {
    let engine = loopback_engine(fx);
    generate_with(&engine, account, KeyGeneration::default());
    crate::engine::keys::received_headers(&engine.shared, account, BOB_AUTOCRYPT).unwrap();
    engine
}

/// An engine whose account has an S/MIME certificate and key, and knows
/// bob's certificate.
fn smime(fx: &Fixture, account: AccountId) -> Engine {
    let engine = loopback_engine(fx);
    for (owner, address, passphrase) in [
        (Some(account), "ada@example.com", Some("pw")),
        (None, "bob@example.com", None),
    ] {
        engine
            .execute(Command::ImportKey(KeyImport {
                account: owner,
                data: Bytes(address.as_bytes().to_vec()),
                passphrase: passphrase.map(Into::into),
            }))
            .unwrap();
    }
    engine
}

fn protection(scheme: CryptoScheme, sign: bool, encrypt: bool) -> Protection {
    Protection {
        scheme,
        sign,
        encrypt,
        inline: false,
    }
}

fn mail<'a>() -> Outgoing<'a> {
    Outgoing {
        to: vec![person(None, "bob@example.com")],
        reply_to: Some(person(None, "replies@example.com")),
        subject: "Quarterly plans".to_owned(),
        reply: Some(Reply {
            message_id: "parent@example.org".to_owned(),
            in_reply_to: Vec::new(),
            references: vec!["root@example.org".to_owned()],
        }),
        ..plain_outgoing()
    }
}

/// Stores `raw` as a message of the account's inbox, listed as its outer
/// headers say.
fn receive(fx: &Fixture, account: AccountId, raw: Vec<u8>) -> MessageId {
    let listing = parse::listing(&raw);
    let has_files = parse::has_files(&parse::body(MessageId::new(0), &raw).attachments);
    let mut storage = fx.storage.clone();
    let mailbox = storage
        .create_local_mailbox(account, vec!["Inbox".to_owned()], MailboxRole::Inbox)
        .unwrap();
    let inserted = storage
        .insert_messages(
            mailbox.mailbox.id,
            vec![NewMessage {
                subject: listing.subject,
                from: listing.from,
                raw: Some(raw),
                has_attachments: Some(has_files),
                ..NewMessage::default()
            }],
        )
        .unwrap();
    inserted.added.first().unwrap().id
}

fn read(engine: &Engine, id: MessageId) -> MessageBody {
    let Response::MessageBody(body) = engine.query(Query::MessageBody { id }).unwrap() else {
        panic!("wrong response")
    };
    body
}

fn listed_subject(fx: &Fixture, id: MessageId) -> String {
    fx.storage
        .summaries(&[id])
        .unwrap()
        .first()
        .unwrap()
        .subject
        .clone()
}

/// The subjects of the messages the engine announced as changed.
fn announced(events: &async_channel::Receiver<Event>) -> Vec<String> {
    let mut subjects = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let Event::MessagesUpserted(messages) = event {
            subjects.extend(messages.into_iter().map(|message| message.subject));
        }
    }
    subjects
}

fn round_trip_of_an_encrypted_message(scheme: CryptoScheme, sign: bool) {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = match scheme {
        CryptoScheme::OpenPgp => pgp(&fx, account),
        CryptoScheme::Smime => smime(&fx, account),
    };
    let raw = render_outgoing(
        &engine.shared,
        account,
        &mail(),
        Some(protection(scheme, sign, true)),
        false,
    )
    .unwrap();

    // Outside, the subject is hidden and everything a server routes by stays.
    let outer = parse::listing(&raw);
    assert_eq!(outer.subject, "[...]");
    assert_eq!(outer.from, Some(person(None, "ada@example.com")));
    assert_eq!(outer.to, [person(None, "bob@example.com")]);
    assert_eq!(outer.message_id.as_deref(), Some("456@example.com"));
    let id = receive(&fx, account, raw);
    assert_eq!(listed_subject(&fx, id), "[...]");

    let events = engine.subscribe();
    let body = read(&engine, id);
    let security = body.security.as_ref().unwrap();
    assert!(security.decrypted);
    assert_eq!(security.scheme, scheme);
    assert_eq!(security.signature.is_some(), sign);
    assert_eq!(body.text.as_deref().map(str::trim), Some("plaintext"));
    let protected = body.protected_headers.as_deref().unwrap();
    assert!(protected.encrypted && !protected.from_mismatch);
    assert_eq!(protected.subject.as_deref(), Some("Quarterly plans"));
    assert_eq!(protected.from, Some(person(None, "ada@example.com")));
    assert_eq!(protected.to, [person(None, "bob@example.com")]);
    assert_eq!(protected.reply_to, [person(None, "replies@example.com")]);
    assert_eq!(protected.date, Some(1));
    assert_eq!(protected.message_id.as_deref(), Some("456@example.com"));
    assert_eq!(protected.in_reply_to, ["parent@example.org"]);
    assert_eq!(
        protected.references,
        ["root@example.org", "parent@example.org"]
    );
    assert_eq!(body.reply_to, [person(None, "replies@example.com")]);

    // The listing shows the real subject from now on, announced once.
    assert_eq!(listed_subject(&fx, id), "Quarterly plans");
    assert_eq!(announced(&events), ["Quarterly plans"]);
    read(&engine, id);
    assert!(announced(&events).is_empty());
}

#[test]
fn an_encrypted_pgp_message_hides_its_subject_and_gets_it_back() {
    round_trip_of_an_encrypted_message(CryptoScheme::OpenPgp, false);
    round_trip_of_an_encrypted_message(CryptoScheme::OpenPgp, true);
}

#[test]
fn an_encrypted_smime_message_hides_its_subject_and_gets_it_back() {
    round_trip_of_an_encrypted_message(CryptoScheme::Smime, false);
    round_trip_of_an_encrypted_message(CryptoScheme::Smime, true);
}

#[test]
fn a_signed_message_keeps_its_outer_headers_and_shows_the_signed_ones() {
    for scheme in [CryptoScheme::OpenPgp, CryptoScheme::Smime] {
        let fx = Fixture::new();
        let account = fx.account("ada@example.com").id;
        let engine = match scheme {
            CryptoScheme::OpenPgp => pgp(&fx, account),
            CryptoScheme::Smime => smime(&fx, account),
        };
        let raw = render_outgoing(
            &engine.shared,
            account,
            &mail(),
            Some(protection(scheme, true, false)),
            false,
        )
        .unwrap();
        assert_eq!(parse::listing(&raw).subject, "Quarterly plans");
        let text = String::from_utf8(raw).unwrap();
        assert!(text.contains("hp=\"clear\""), "{text}");
        assert!(!text.contains("HP-Outer"), "{text}");
        // A relay rewrites the subject on the way.
        let tampered = text.replacen("Subject: Quarterly plans", "Subject: Act now", 1);
        assert!(tampered.contains("Subject: Act now"));
        let id = receive(&fx, account, tampered.into_bytes());

        let events = engine.subscribe();
        let body = read(&engine, id);
        let protected = body.protected_headers.as_deref().unwrap();
        assert!(!protected.encrypted);
        assert_eq!(protected.subject.as_deref(), Some("Quarterly plans"));
        assert_eq!(protected.from, Some(person(None, "ada@example.com")));
        // What a signed message may not do is change the listing.
        assert_eq!(listed_subject(&fx, id), "Act now");
        assert!(announced(&events).is_empty());
    }
}

#[test]
fn a_message_of_the_earlier_drafts_is_recognized() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = loopback_engine(&fx);
    let entity = b"Content-Type: text/plain; protected-headers=\"v1\"\r\n\
        Subject: Secret plans\r\n\
        From: bob@example.com\r\n\
        \r\n\
        the words\r\n";
    let mut raw = b"From: bob@example.com\r\nSubject: ...\r\nMIME-Version: 1.0\r\n".to_vec();
    raw.extend(super::header_protection::wrap(
        CryptoScheme::OpenPgp,
        true,
        None,
        entity,
    ));
    let id = receive(&fx, account, raw);
    assert_eq!(listed_subject(&fx, id), "...");
    let body = read(&engine, id);
    let protected = body.protected_headers.as_deref().unwrap();
    assert!(protected.encrypted);
    assert_eq!(protected.subject.as_deref(), Some("Secret plans"));
    assert_eq!(protected.from, Some(person(None, "bob@example.com")));
    assert_eq!(body.text.as_deref().map(str::trim), Some("the words"));
    assert_eq!(listed_subject(&fx, id), "Secret plans");
}

#[test]
fn a_payload_that_speaks_for_another_sender_changes_nothing_it_is_not_entitled_to() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = loopback_engine(&fx);
    let entity = |hp: &str| {
        format!(
            "Content-Type: text/plain; hp=\"{hp}\"\r\nSubject: Wire the money\r\n\
             From: ceo@example.com\r\n\r\nplease\r\n"
        )
        .into_bytes()
    };
    let message = |encrypted: bool, entity: &[u8]| {
        let mut raw = b"From: mallory@example.net\r\nSubject: Hi\r\nMIME-Version: 1.0\r\n".to_vec();
        raw.extend(super::header_protection::wrap(
            CryptoScheme::OpenPgp,
            encrypted,
            (!encrypted).then_some("valid"),
            entity,
        ));
        raw
    };

    let signed = receive(&fx, account, message(false, &entity("clear")));
    let body = read(&engine, signed);
    let protected = body.protected_headers.as_deref().unwrap();
    assert!(protected.from_mismatch);
    assert_eq!(protected.from, None);
    assert_eq!(protected.subject, None);
    assert_eq!(listed_subject(&fx, signed), "Hi");

    let encrypted = receive(&fx, account, message(true, &entity("cipher")));
    let body = read(&engine, encrypted);
    let protected = body.protected_headers.as_deref().unwrap();
    assert!(protected.from_mismatch && protected.encrypted);
    assert_eq!(protected.from, None);
    assert_eq!(protected.subject.as_deref(), Some("Wire the money"));
}

#[test]
fn inline_pgp_has_no_entity_to_protect_and_keeps_its_subject() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = pgp(&fx, account);
    let raw = render_outgoing(
        &engine.shared,
        account,
        &mail(),
        Some(Protection {
            scheme: CryptoScheme::OpenPgp,
            sign: false,
            encrypt: true,
            inline: true,
        }),
        false,
    )
    .unwrap();
    assert_eq!(parse::listing(&raw).subject, "Quarterly plans");
    assert!(!String::from_utf8(raw).unwrap().contains("hp="));
}
