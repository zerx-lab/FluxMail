use super::{CryptoError, KeyLookup, KeyMaterial, Protect, Unprotected, render_outgoing};
use crate::compose::Outgoing;
use crate::testing::{Fixture, manual_sync, person};
use crate::{AutocryptHeader, Crypto, Engine, NewMessage, SecretSlot, Secrets, Storage};
use fluxmail_proto::{
    AccountId, Bytes, Command, CryptoScheme, Event, KeyImport, KeyOrigin, MailboxRole, MessageId,
    MessageSecurity, Protection, Query, Response,
};

const PRIVATE: &str = "test private key";
const CLEAR: &[u8] = b"Content-Type: multipart/mixed; boundary=box\r\n\r\n--box\r\nContent-Type: text/plain\r\n\r\nclear text\r\n--box\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=test.bin\r\nContent-Transfer-Encoding: base64\r\n\r\nAAEC\r\n--box--\r\n";
const SEALED: &[u8] =
    b"Content-Type: application/pkcs7-mime; smime-type=enveloped-data\r\n\r\nciphertext\r\n";

struct CryptoBox;

fn key(address: &str, scheme: CryptoScheme, secret: bool) -> KeyMaterial {
    KeyMaterial {
        scheme,
        fingerprint: address.to_ascii_uppercase(),
        addresses: vec![address.to_owned()],
        names: Vec::new(),
        created: 1,
        expires: None,
        public: address.as_bytes().to_vec(),
        secret: secret.then(|| PRIVATE.to_owned()),
    }
}

impl Crypto for CryptoBox {
    fn import(
        &self,
        raw: &[u8],
        passphrase: Option<&str>,
    ) -> Result<Vec<KeyMaterial>, CryptoError> {
        let address = std::str::from_utf8(raw).unwrap();
        Ok(vec![key(
            address,
            CryptoScheme::Smime,
            passphrase.is_some(),
        )])
    }

    fn generate(&self, _: &str, address: &str) -> Result<KeyMaterial, CryptoError> {
        Ok(key(address, CryptoScheme::OpenPgp, true))
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Scripted crypto adapter must reject a mismatch as a test failure, even when the caller expects a crypto error"
    )]
    fn protect(&self, request: &Protect<'_>) -> Result<Vec<u8>, CryptoError> {
        assert_eq!(request.scheme, CryptoScheme::OpenPgp);
        let mut recipients = request.encrypt_to.to_vec();
        recipients.sort_unstable();
        assert_eq!(
            recipients,
            [b"ada@example.com".as_slice(), b"bob@example.com".as_slice()]
        );
        Ok(b"Content-Type: multipart/encrypted; protocol=\"application/pgp-encrypted\"; boundary=crypto\r\n\r\nopaque\r\n".to_vec())
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Scripted crypto adapter asserts which message and sender the engine passes for decryption"
    )]
    fn unprotect(
        &self,
        raw: &[u8],
        sender: Option<&str>,
        keys: &dyn KeyLookup,
    ) -> Result<Option<Unprotected>, CryptoError> {
        assert!(raw.ends_with(SEALED));
        assert_eq!(sender, Some("bob@example.com"));
        let decrypted = keys
            .own(CryptoScheme::Smime)?
            .iter()
            .any(|key| key.secret.as_deref() == Some(PRIVATE));
        Ok(Some(Unprotected {
            security: MessageSecurity {
                scheme: CryptoScheme::Smime,
                encrypted: true,
                decrypted,
                signature: None,
            },
            entity: decrypted.then(|| CLEAR.to_vec()),
            learned: None,
        }))
    }

    fn autocrypt_header(&self, address: &str, _: &[u8], _: bool) -> Result<String, CryptoError> {
        Ok(format!("addr={address}; keydata=cHVibGlj"))
    }

    fn autocrypt_parse(&self, header: &str) -> Result<AutocryptHeader, CryptoError> {
        Ok(AutocryptHeader {
            address: header.to_owned(),
            prefer_encrypt: true,
            key: key(header, CryptoScheme::OpenPgp, false),
        })
    }

    fn export(&self, _: CryptoScheme, public: &[u8]) -> Result<String, CryptoError> {
        Ok(String::from_utf8(public.to_vec()).unwrap())
    }
}

fn engine(fx: &Fixture) -> Engine {
    let mut services = fx.services();
    services.crypto = Box::new(CryptoBox);
    Engine::new(services, manual_sync(10))
}

fn seed(fx: &Fixture, account: AccountId, raw: Vec<u8>) -> MessageId {
    let mut storage = fx.storage.clone();
    let mailbox = storage
        .create_local_mailbox(account, vec!["Inbox".to_owned()], MailboxRole::Inbox)
        .unwrap();
    let inserted = storage
        .insert_messages(
            mailbox.mailbox.id,
            vec![NewMessage {
                raw: Some(raw),
                ..NewMessage::default()
            }],
        )
        .unwrap();
    inserted.added.first().unwrap().id
}

#[test]
fn encrypted_body_attachment_and_source_use_the_account_key() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let other = fx.account("other@example.com").id;
    let engine = engine(&fx);
    let events = engine.subscribe();
    let raw = [
        b"From: bob@example.com\r\nCc: team@example.com\r\nMIME-Version: 1.0\r\n".as_slice(),
        SEALED,
    ]
    .concat();
    let id = seed(&fx, account, raw.clone());
    let unrelated = seed(&fx, other, raw.clone());
    engine
        .execute(Command::ImportKey(KeyImport {
            account: Some(account),
            data: Bytes(b"ada@example.com".to_vec()),
            passphrase: Some("passphrase".into()),
        }))
        .unwrap();
    let Event::KeysChanged(keys) = events.try_recv().unwrap() else {
        panic!("no key change")
    };
    let key = keys.first().unwrap();
    assert_eq!(key.account, Some(account));
    assert_eq!(
        fx.secrets
            .get(SecretSlot::PrivateKey(key.id))
            .unwrap()
            .as_deref(),
        Some(PRIVATE)
    );
    let Response::ExportKey(public) = engine.query(Query::ExportKey { id: key.id }).unwrap() else {
        panic!("wrong response")
    };
    assert_eq!(public, "ada@example.com");

    let read = |id| {
        let Response::MessageBody(body) = engine.query(Query::MessageBody { id }).unwrap() else {
            panic!("wrong response")
        };
        body
    };
    let body = read(id);
    assert!(body.security.unwrap().decrypted);
    assert_eq!(body.cc, [person(None, "team@example.com")]);
    assert_eq!(body.text.as_deref().map(str::trim), Some("clear text"));
    let part = body.attachments.first().unwrap().part.clone();
    let Response::Attachment(bytes) = engine
        .query(Query::Attachment { message: id, part })
        .unwrap()
    else {
        panic!("wrong response")
    };
    assert_eq!(bytes.0, [0, 1, 2]);
    let Response::MessageSource(source) = engine.query(Query::MessageSource { id }).unwrap() else {
        panic!("wrong response")
    };
    assert_eq!(source.raw.0, raw);
    assert!(!read(unrelated).security.unwrap().decrypted);
    engine
        .execute(Command::RemoveAccount { id: account })
        .unwrap();
    assert_eq!(
        fx.secrets.get(SecretSlot::PrivateKey(key.id)).unwrap(),
        None
    );
    assert!(fx.storage.key(key.id).unwrap().is_none());
}

#[test]
fn autocrypt_ignores_forged_addresses_and_expires_after_unprotected_mail() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    engine.execute(Command::GenerateKey { account }).unwrap();
    let outgoing = Outgoing {
        from: person(None, "ada@example.com"),
        reply_to: None,
        to: vec![],
        cc: vec![],
        bcc: vec![person(None, "bob@example.com")],
        subject: "private".into(),
        text: Some("plaintext".into()),
        html: None,
        files: vec![],
        reply: None,
        date: 1,
        message_id: "123@example.com".into(),
        request_receipt: false,
        autocrypt: None,
    };
    let choice = Some(Protection {
        scheme: CryptoScheme::OpenPgp,
        sign: false,
        encrypt: true,
    });
    let render = || render_outgoing(&engine.shared, account, &outgoing, choice, false);
    let forged = b"From: attacker@example.com\r\nDate: 1 Jan 2025 00:00:00 +0000\r\nAutocrypt: bob@example.com\r\n\r\nignore\r\n";
    super::received_headers(&engine.shared, account, forged).unwrap();
    assert!(render().is_err());
    let valid = b"From: bob@example.com\r\nDate: 1 Jan 2025 00:00:00 +0000\r\nAutocrypt: bob@example.com\r\n\r\nhello\r\n";
    super::received_headers(&engine.shared, account, valid).unwrap();
    let peer = fx
        .storage
        .autocrypt_peer(account, "bob@example.com")
        .unwrap()
        .unwrap();
    assert!(peer.prefer_encrypt);
    assert_eq!(
        fx.storage
            .key(peer.key.unwrap())
            .unwrap()
            .unwrap()
            .info
            .origin,
        KeyOrigin::Autocrypt
    );
    let raw = String::from_utf8(render().unwrap()).unwrap();
    assert!(raw.contains("Autocrypt: addr=ada@example.com"));
    assert!(raw.contains("opaque"));
    assert!(!raw.contains("plaintext"));
    assert!(!raw.contains("Bcc:"));
    let newer = b"From: bob@example.com\r\nDate: 15 Feb 2025 00:00:00 +0000\r\n\r\nold key\r\n";
    super::received_headers(&engine.shared, account, newer).unwrap();
    assert!(render().is_err());
}
