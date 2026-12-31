mod discovery;
mod publish;

use super::{
    CryptoError, KeyLookup, KeyMaterial, KeyQuery, Lookup, Protect, ProtectFile, Unprotected,
    render_copies, render_draft,
};
use crate::compose::{self, Outgoing};
use crate::testing::{Fixture, manual_sync, person};
use crate::{
    Authority, AutocryptHeader, AutocryptSetupKey, CertificateUsage, Crypto, DirectoryRecord,
    Engine, Error, Fetch, Generate, NewKey, NewMessage, Revocation, Revoke, SecretExport,
    SecretSlot, Secrets, Storage,
};
use fluxmail_proto::{
    AccountId, AutocryptPreference, Bytes, Command, CryptoScheme, Directory, DirectoryEntry,
    DirectoryId, DirectoryLogin, Event, KeyGeneration, KeyId, KeyImport, KeyInfo, KeyOrigin,
    KeyRevocationReason, KeyVerification, MailboxRole, MessageId, MessageSecurity, NewDirectory,
    Protection, Query, Response, SecretKeyFormat, Security, SmimeTrust, TrustedCertificate,
};

const PRIVATE: &str = "test private key";
const CLEAR: &[u8] = b"Content-Type: multipart/mixed; boundary=box\r\n\r\n--box\r\nContent-Type: multipart/alternative; boundary=alt\r\n\r\n--alt\r\nContent-Type: text/plain\r\n\r\nclear text\r\n--alt\r\nContent-Type: text/calendar; method=REQUEST\r\n\r\nBEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:1@example.com\r\nDTSTART:20260708T100000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n--alt--\r\n--box\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=test.bin\r\nContent-Transfer-Encoding: base64\r\n\r\nAAEC\r\n--box--\r\n";
const SEALED: &[u8] =
    b"Content-Type: application/pkcs7-mime; smime-type=enveloped-data\r\n\r\nciphertext\r\n";

/// `loopback` seals mail that carries protected headers by labelling it,
/// and opens it again: see `header_protection`.
struct CryptoBox {
    loopback: bool,
}

fn key(address: &str, scheme: CryptoScheme, secret: bool) -> KeyMaterial {
    KeyMaterial {
        scheme,
        fingerprint: address.to_ascii_uppercase(),
        addresses: vec![address.to_owned()],
        names: Vec::new(),
        created: 1,
        expires: None,
        revoked: false,
        public: address.as_bytes().to_vec(),
        secret: secret.then(|| PRIVATE.to_owned()),
    }
}

/// The address a fake public key was made for, without what the fake
/// lifecycle operations append.
fn base_address(public: &[u8]) -> String {
    let text = String::from_utf8_lossy(public);
    text.split('+').next().unwrap_or_default().to_owned()
}

/// The fingerprint of the key pair made for `address`, which the certificate
/// issued for it names.
fn pair_fingerprint(address: &str) -> String {
    format!("PAIR-{}", address.to_ascii_uppercase())
}

/// What the authority sends back for the pair made for `address`.
fn certificate_for(address: &str) -> Vec<u8> {
    format!("cert:{}", pair_fingerprint(address)).into_bytes()
}

impl Crypto for CryptoBox {
    fn import(
        &self,
        raw: &[u8],
        passphrase: Option<&str>,
    ) -> Result<Vec<KeyMaterial>, CryptoError> {
        if let Some(pair) = raw.strip_prefix(b"cert:PAIR-") {
            let address = std::str::from_utf8(pair).unwrap().to_ascii_lowercase();
            let mut certificate = key(&address, CryptoScheme::Smime, false);
            certificate.fingerprint = format!("CERT-{}", address.to_ascii_uppercase());
            certificate.public = raw.to_vec();
            return Ok(vec![certificate]);
        }
        let address = std::str::from_utf8(raw).unwrap();
        let mut material = key(address, CryptoScheme::Smime, passphrase.is_some());
        // A certificate for `expired-` somebody ended long ago.
        if address.starts_with("expired-") {
            material.expires = Some(2);
        }
        Ok(vec![material])
    }

    fn generate(&self, request: &Generate<'_>) -> Result<KeyMaterial, CryptoError> {
        let mut made = key(request.address, request.scheme, true);
        made.names = vec![request.name.to_owned()];
        if request.scheme == CryptoScheme::Smime {
            // A key pair that awaits its certificate.
            made.fingerprint = pair_fingerprint(request.address);
            made.public = b"spki".to_vec();
        }
        Ok(made)
    }

    fn seal(&self, _: CryptoScheme, secret: &str, passphrase: &str) -> Result<String, CryptoError> {
        Ok(format!("sealed:{passphrase}:{secret}"))
    }

    fn unseal(
        &self,
        _: CryptoScheme,
        secret: &str,
        passphrase: &str,
    ) -> Result<String, CryptoError> {
        secret
            .strip_prefix("sealed:")
            .and_then(|rest| rest.strip_prefix(passphrase))
            .and_then(|rest| rest.strip_prefix(':'))
            .map(str::to_owned)
            .ok_or(CryptoError::WrongPassphrase)
    }

    fn export_secret(
        &self,
        scheme: CryptoScheme,
        _: &[u8],
        secret: &str,
        passphrase: &str,
    ) -> Result<SecretExport, CryptoError> {
        Ok(SecretExport {
            format: match scheme {
                CryptoScheme::OpenPgp => SecretKeyFormat::OpenPgpArmor,
                CryptoScheme::Smime => SecretKeyFormat::Pkcs12,
            },
            data: format!("{passphrase}:{secret}").into_bytes(),
        })
    }

    fn certificate_request(
        &self,
        name: &str,
        address: &str,
        secret: &str,
    ) -> Result<String, CryptoError> {
        Ok(format!("csr:{name}:{address}:{secret}"))
    }

    fn certificate_binding(&self, public: &[u8]) -> Result<Option<String>, CryptoError> {
        Ok(public
            .strip_prefix(b"cert:")
            .map(|pair| String::from_utf8_lossy(pair).into_owned()))
    }

    /// A certificate does both, unless its bytes say `signs` or `receives`.
    fn certificate_usage(&self, public: &[u8]) -> Result<CertificateUsage, CryptoError> {
        let text = String::from_utf8_lossy(public);
        Ok(CertificateUsage {
            sign: !text.contains("receives"),
            encrypt: !text.contains("signs"),
        })
    }

    /// An authority vouches for a certificate whose bytes say `issued`, for
    /// the address it names and no other spelling of it.
    fn certificate_trusted(
        &self,
        public: &[u8],
        address: &str,
        _: &dyn KeyLookup,
    ) -> Result<bool, CryptoError> {
        Ok(String::from_utf8_lossy(public).contains("issued") && base_address(public) == address)
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Scripted crypto adapter must reject a mismatch as a test failure, even when the caller expects a crypto error"
    )]
    fn protect(&self, request: &Protect<'_>) -> Result<Vec<u8>, CryptoError> {
        if self.loopback
            && let Some(sealed) = header_protection::seal(request)
        {
            return Ok(sealed);
        }
        if let Some(sealed) = publish::seal(request) {
            return Ok(sealed);
        }
        assert!(matches!(
            request.scheme,
            CryptoScheme::OpenPgp | CryptoScheme::Smime
        ));
        if let Some(signer) = request.sign {
            // The engine hands over the unprotected secret part.
            assert_eq!(signer.secret.as_deref(), Some(PRIVATE));
        }
        if request.scheme == CryptoScheme::Smime && !request.hidden_to.is_empty() {
            return Err(CryptoError::Unsupported("hiding a recipient".into()));
        }
        if !request.encrypt_to.is_empty() && request.scheme == CryptoScheme::OpenPgp {
            let mut recipients = [request.encrypt_to, request.hidden_to].concat();
            recipients.sort_unstable();
            assert_eq!(
                recipients,
                [b"ada@example.com".as_slice(), b"bob@example.com".as_slice()]
            );
        }
        let body = if request.inline { "inline" } else { "opaque" };
        let names = |keys: &[&[u8]]| String::from_utf8_lossy(&keys.join(&b' ')).into_owned();
        let signer: Vec<&[u8]> = request
            .sign
            .iter()
            .map(|key| key.public.as_slice())
            .collect();
        Ok(format!(
            "X-Keys: to [{}] hidden [{}] by [{}]\r\nContent-Type: multipart/encrypted; protocol=\"application/pgp-encrypted\"; boundary=crypto\r\n\r\n{body}\r\n",
            names(request.encrypt_to),
            names(request.hidden_to),
            names(&signer),
        )
        .into_bytes())
    }

    fn protect_file(&self, request: &ProtectFile<'_>) -> Result<Vec<u8>, CryptoError> {
        let mut sealed = b"sealed:".to_vec();
        sealed.extend_from_slice(request.data);
        Ok(sealed)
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
        if self.loopback
            && let Some(opened) = header_protection::open(raw)
        {
            return Ok(Some(opened));
        }
        if let Some(opened) = publish::open(raw) {
            return Ok(Some(opened));
        }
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

    /// What a directory serves is lines written `key:FINGERPRINT:ADDRESS,ADDRESS`,
    /// one OpenPGP key each, with a user id per address; `FINGERPRINT@TIME`
    /// is one that expires then. Like the real reader, this one keeps the
    /// keys that name `address`, cut down to it.
    fn discovered_keys(&self, data: &[u8], address: &str) -> Result<Vec<KeyMaterial>, CryptoError> {
        let keys: Vec<(&str, Vec<&str>)> = std::str::from_utf8(data)
            .map_err(|_| CryptoError::Malformed("no OpenPGP public key found".into()))?
            .lines()
            .filter_map(|line| line.strip_prefix("key:")?.split_once(':'))
            .map(|(fingerprint, addresses)| (fingerprint, addresses.split(',').collect()))
            .collect();
        if keys.is_empty() {
            return Err(CryptoError::Malformed("no OpenPGP public key found".into()));
        }
        Ok(keys
            .into_iter()
            .filter(|(_, addresses)| addresses.contains(&address))
            .map(|(fingerprint, _)| {
                let mut found = key(address, CryptoScheme::OpenPgp, false);
                let (fingerprint, expires) = match fingerprint.split_once('@') {
                    Some((fingerprint, time)) => (fingerprint, time.parse().ok()),
                    None => (fingerprint, None),
                };
                found.fingerprint = fingerprint.to_owned();
                found.expires = expires;
                found.names = vec![format!("<{address}>")];
                found
            })
            .collect())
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

    fn autocrypt_setup_seal(&self, _: &str, _: bool, _: &str) -> Result<String, CryptoError> {
        Err(CryptoError::Unsupported("Setup Messages".into()))
    }

    fn autocrypt_setup_open(&self, _: &str, _: &str) -> Result<AutocryptSetupKey, CryptoError> {
        Err(CryptoError::Unsupported("Setup Messages".into()))
    }

    fn export(&self, _: CryptoScheme, public: &[u8]) -> Result<String, CryptoError> {
        Ok(String::from_utf8(public.to_vec()).unwrap())
    }

    /// One authority per line written `ca:NAME`.
    fn authorities(&self, data: &[u8]) -> Result<Vec<Authority>, CryptoError> {
        std::str::from_utf8(data)
            .unwrap()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| match line.strip_prefix("ca:") {
                Some(name) => Ok(crate::testing::authority(name)),
                None => Err(CryptoError::Unusable(format!(
                    "{line} is not a certificate authority's certificate"
                ))),
            })
            .collect()
    }

    /// The key, revoked: its public part and its secret part get a
    /// `+revoked` suffix.
    fn revoke(
        &self,
        public: &[u8],
        secret: &str,
        _: &Revoke<'_>,
    ) -> Result<KeyMaterial, CryptoError> {
        let mut made = key(&base_address(public), CryptoScheme::OpenPgp, true);
        made.public = [public, b"+revoked"].concat();
        made.secret = Some(format!("{secret}+revoked"));
        made.revoked = true;
        Ok(made)
    }

    /// The key with an expiry of `days` days after the epoch (the crypto
    /// has no clock here), its parts suffixed `+expiry`.
    fn set_expiry(
        &self,
        public: &[u8],
        secret: &str,
        days: Option<u32>,
    ) -> Result<KeyMaterial, CryptoError> {
        let mut made = key(&base_address(public), CryptoScheme::OpenPgp, true);
        made.public = [public, b"+expiry"].concat();
        made.secret = Some(format!("{secret}+expiry"));
        made.expires = days.map(|days| i64::from(days) * 86_400);
        Ok(made)
    }

    /// The stored secret part with what the public key's signatures say
    /// appended, so that the test sees it carried over under the protection.
    fn update_secret(&self, secret: &str, public: &[u8]) -> Result<String, CryptoError> {
        Ok(format!("{secret}|{}", String::from_utf8_lossy(public)))
    }

    /// A key never changes here.
    fn renew(&self, held: &[u8], _: &[u8]) -> Result<KeyMaterial, CryptoError> {
        Ok(key(&base_address(held), CryptoScheme::OpenPgp, false))
    }

    fn revocation_certificate(&self, public: &[u8]) -> Result<String, CryptoError> {
        Ok(format!("revocation of {}", String::from_utf8_lossy(public)))
    }

    /// A certificate whose bytes say `revoked` is revoked; one that says
    /// `unreachable` cannot be asked about.
    fn certificate_revocation(
        &self,
        public: &[u8],
        _: &dyn KeyLookup,
    ) -> Result<Revocation, CryptoError> {
        let text = String::from_utf8_lossy(public);
        Ok(if text.contains("revoked") {
            Revocation::Revoked("was revoked by its issuer".to_owned())
        } else if text.contains("unreachable") {
            Revocation::Unknown("the responder cannot be reached".to_owned())
        } else {
            Revocation::Good
        })
    }
}

fn engine(fx: &Fixture) -> Engine {
    let mut services = fx.services();
    services.crypto = Box::new(CryptoBox { loopback: false });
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
    // Nothing shows the event of an encrypted message, so its calendar is a
    // file.
    assert!(body.invitation.is_none());
    let [file, calendar] = body.attachments.as_slice() else {
        panic!("{:?}", body.attachments)
    };
    assert_eq!(calendar.name.as_deref(), Some("invite.ics"));
    let fetch = |part: &fluxmail_proto::PartId| {
        let Response::Attachment(bytes) = engine
            .query(Query::Attachment {
                message: id,
                part: part.clone(),
                range: None,
            })
            .unwrap()
        else {
            panic!("wrong response")
        };
        bytes.0
    };
    assert_eq!(fetch(&file.part), [0, 1, 2]);
    assert!(fetch(&calendar.part).starts_with(b"BEGIN:VCALENDAR"));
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
fn autocrypt_ignores_forged_addresses_and_keeps_a_key_after_unprotected_mail() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    engine
        .execute(Command::GenerateKey {
            account,
            options: KeyGeneration::default(),
        })
        .unwrap();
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
        priority: None,
        sensitivity: None,
        headers: Vec::new(),
        calendar: None,
    };
    let choice = Some(Protection {
        scheme: CryptoScheme::OpenPgp,
        sign: false,
        encrypt: true,
        inline: false,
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
    // The key is out of date, which the recommendation says; the person
    // may still choose to encrypt with it.
    assert!(render().is_ok());
}

fn keys_of(engine: &Engine) -> Vec<KeyInfo> {
    let Response::Keys(keys) = engine.query(Query::Keys).unwrap() else {
        panic!("wrong response")
    };
    keys
}

fn generate_with(engine: &Engine, account: AccountId, options: KeyGeneration) -> KeyInfo {
    engine
        .execute(Command::GenerateKey { account, options })
        .unwrap();
    keys_of(engine).pop().unwrap()
}

fn passphrase(text: &str) -> KeyGeneration {
    KeyGeneration {
        passphrase: Some(text.to_owned()),
        ..KeyGeneration::default()
    }
}

fn plain_outgoing() -> Outgoing<'static> {
    Outgoing {
        from: person(None, "ada@example.com"),
        reply_to: None,
        to: vec![],
        cc: vec![],
        bcc: vec![],
        subject: "signed".into(),
        text: Some("plaintext".into()),
        html: None,
        files: vec![],
        reply: None,
        date: 1,
        message_id: "456@example.com".into(),
        request_receipt: false,
        autocrypt: None,
        priority: None,
        sensitivity: None,
        headers: Vec::new(),
        calendar: None,
    }
}

const SIGN_ONLY: Protection = Protection {
    scheme: CryptoScheme::OpenPgp,
    sign: true,
    encrypt: false,
    inline: false,
};

#[test]
fn a_key_generated_with_a_passphrase_is_sealed_and_works_only_while_unlocked() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    let key = generate_with(&engine, account, passphrase("pw"));
    assert!(key.protected && key.secret && !key.pending);
    assert_eq!(key.account, Some(account));
    assert_eq!(key.origin, KeyOrigin::Generated);
    assert_eq!(
        fx.secrets
            .get(SecretSlot::PrivateKey(key.id))
            .unwrap()
            .as_deref(),
        Some("sealed:pw:test private key")
    );

    let outgoing = plain_outgoing();
    let sign = || render_outgoing(&engine.shared, account, &outgoing, Some(SIGN_ONLY), false);
    let lookup = Lookup {
        shared: &engine.shared,
        account: Some(account),
    };
    assert!(matches!(
        sign(),
        Err(Error::Crypto(CryptoError::PassphraseRequired))
    ));
    assert!(lookup.own(CryptoScheme::OpenPgp).unwrap().is_empty());

    let wrong = engine.execute(Command::UnlockKey {
        id: key.id,
        passphrase: "other".into(),
    });
    assert!(matches!(
        wrong,
        Err(Error::Crypto(CryptoError::WrongPassphrase))
    ));
    assert!(sign().is_err());

    engine
        .execute(Command::UnlockKey {
            id: key.id,
            passphrase: "pw".into(),
        })
        .unwrap();
    assert!(
        String::from_utf8(sign().unwrap())
            .unwrap()
            .contains("opaque")
    );
    let own = lookup.own(CryptoScheme::OpenPgp).unwrap();
    assert_eq!(own.len(), 1);
    assert_eq!(own[0].secret.as_deref(), Some(PRIVATE));
    // The secret store keeps only the sealed form.
    assert_eq!(
        fx.secrets
            .get(SecretSlot::PrivateKey(key.id))
            .unwrap()
            .as_deref(),
        Some("sealed:pw:test private key")
    );

    engine.execute(Command::LockKey { id: key.id }).unwrap();
    assert!(sign().is_err());
    assert!(lookup.own(CryptoScheme::OpenPgp).unwrap().is_empty());

    engine
        .execute(Command::UnlockKey {
            id: key.id,
            passphrase: "pw".into(),
        })
        .unwrap();
    engine.execute(Command::RemoveKey { id: key.id }).unwrap();
    assert!(engine.shared.unlocked.lock().unwrap().is_empty());
}

fn keys_changed(events: &async_channel::Receiver<Event>) -> Vec<KeyInfo> {
    let mut last = None;
    while let Ok(event) = events.try_recv() {
        if let Event::KeysChanged(keys) = event {
            last = Some(keys);
        }
    }
    last.expect("the engine announced the keys")
}

fn secret_of(fx: &Fixture, id: KeyId) -> Option<String> {
    fx.secrets.get(SecretSlot::PrivateKey(id)).unwrap()
}

#[test]
fn a_failed_metadata_write_restores_the_old_secret_or_removes_the_new_slot() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    let id = KeyId::new(1);
    let slot = SecretSlot::PrivateKey(id);
    for before in [None, Some("previous".to_owned())] {
        fx.secrets.set(slot, "replacement").unwrap();
        let result = super::finish_key_write::<()>(
            &engine.shared,
            slot,
            before.clone(),
            Err(Error::Poisoned),
            Error::KeyNotFound(id),
        );
        assert!(matches!(result, Err(Error::Poisoned)));
        assert_eq!(secret_of(&fx, id), before);
        fx.secrets.set(slot, "replacement").unwrap();
        let missing = super::finish_key_write::<()>(
            &engine.shared,
            slot,
            before.clone(),
            Ok(None),
            Error::KeyNotFound(id),
        );
        assert!(matches!(missing, Err(Error::KeyNotFound(key)) if key == id));
        assert_eq!(secret_of(&fx, id), before);
    }
}

fn revoke_command(id: KeyId) -> Command {
    Command::RevokeKey {
        id,
        reason: KeyRevocationReason::Superseded,
        description: "a newer key".to_owned(),
    }
}

#[test]
fn a_revoked_key_is_kept_revoked_and_neither_signs_nor_receives() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    let key = generate_with(&engine, account, KeyGeneration::default());
    assert!(!key.revoked);
    let sign = || {
        render_outgoing(
            &engine.shared,
            account,
            &plain_outgoing(),
            Some(SIGN_ONLY),
            false,
        )
    };
    assert!(sign().is_ok());
    // A key that is not revoked has no revocation certificate.
    let error = engine
        .query(Query::RevocationCertificate { id: key.id })
        .unwrap_err();
    assert!(
        matches!(error, Error::Crypto(CryptoError::Unusable(_))),
        "{error:?}"
    );

    let events = engine.subscribe();
    engine.execute(revoke_command(key.id)).unwrap();
    let announced = keys_changed(&events);
    assert!(
        announced
            .iter()
            .any(|info| info.id == key.id && info.revoked)
    );
    let revoked = keys_of(&engine).pop().unwrap();
    assert!(revoked.revoked);
    assert_eq!(revoked.account, Some(account));
    assert_eq!(revoked.origin, KeyOrigin::Generated);
    // The secret part follows the public one.
    assert_eq!(
        secret_of(&fx, key.id).as_deref(),
        Some("test private key+revoked")
    );
    // The key no longer signs.
    let error = sign().unwrap_err();
    assert!(
        matches!(error, Error::Crypto(CryptoError::Unusable(_))),
        "{error:?}"
    );
    // Nor can it be revoked again, nor dated.
    let error = engine.execute(revoke_command(key.id)).unwrap_err();
    assert!(
        matches!(error, Error::Crypto(CryptoError::Unusable(_))),
        "{error:?}"
    );
    let error = engine
        .execute(Command::SetKeyExpiry {
            id: key.id,
            expires_in_days: Some(30),
        })
        .unwrap_err();
    assert!(
        matches!(error, Error::Crypto(CryptoError::Unusable(_))),
        "{error:?}"
    );
    // Its certificate is the crypto library's, for the stored public key.
    let Response::RevocationCertificate(certificate) = engine
        .query(Query::RevocationCertificate { id: key.id })
        .unwrap()
    else {
        panic!("wrong response")
    };
    assert_eq!(certificate, "revocation of ada@example.com+revoked");
}

#[test]
fn mail_is_not_encrypted_to_a_revoked_openpgp_key() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    generate_with(&engine, account, KeyGeneration::default());
    let mut storage = fx.storage.clone();
    for (address, revoked) in [
        ("revoked-bob@example.com", true),
        ("bob@example.com", false),
    ] {
        storage
            .put_key(NewKey {
                scheme: CryptoScheme::OpenPgp,
                fingerprint: address.to_ascii_uppercase(),
                addresses: vec![address.to_owned()],
                names: Vec::new(),
                secret: false,
                account: None,
                created: 1,
                expires: None,
                origin: KeyOrigin::Imported,
                protected: false,
                pending: false,
                revoked,
                public: address.as_bytes().to_vec(),
            })
            .unwrap();
    }
    let encrypt = Protection {
        scheme: CryptoScheme::OpenPgp,
        sign: false,
        encrypt: true,
        inline: false,
    };
    let render = |address: &str| {
        let outgoing = Outgoing {
            to: vec![person(None, address)],
            ..plain_outgoing()
        };
        render_outgoing(&engine.shared, account, &outgoing, Some(encrypt), false)
    };
    let error = render("revoked-bob@example.com").unwrap_err();
    assert!(
        matches!(&error, Error::Crypto(CryptoError::Unusable(why))
            if why.contains("revoked-bob@example.com") && why.contains("revoked")),
        "{error:?}"
    );
    render("bob@example.com").unwrap();
}

#[test]
fn revoking_a_protected_key_needs_it_unlocked_and_keeps_it_protected() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    let key = generate_with(&engine, account, passphrase("pw"));
    let error = engine.execute(revoke_command(key.id)).unwrap_err();
    assert!(
        matches!(error, Error::Crypto(CryptoError::PassphraseRequired)),
        "{error:?}"
    );
    assert!(!keys_of(&engine)[0].revoked);

    engine
        .execute(Command::UnlockKey {
            id: key.id,
            passphrase: "pw".into(),
        })
        .unwrap();
    engine.execute(revoke_command(key.id)).unwrap();
    let revoked = keys_of(&engine).pop().unwrap();
    assert!(revoked.revoked && revoked.protected);
    // The store keeps the sealed secret part, brought up to date by the
    // crypto library without the passphrase.
    assert_eq!(
        secret_of(&fx, key.id).as_deref(),
        Some("sealed:pw:test private key|ada@example.com+revoked")
    );
    // The key stays unlocked, with the revoked secret part.
    assert_eq!(
        engine
            .shared
            .unlocked
            .lock()
            .unwrap()
            .get(&key.id)
            .map(String::as_str),
        Some("test private key+revoked")
    );
}

#[test]
fn a_key_is_dated_again_and_only_a_key_of_ones_own() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    let key = generate_with(&engine, account, KeyGeneration::default());
    assert_eq!(key.expires, None);
    let events = engine.subscribe();
    engine
        .execute(Command::SetKeyExpiry {
            id: key.id,
            expires_in_days: Some(30),
        })
        .unwrap();
    assert_eq!(keys_changed(&events)[0].expires, Some(30 * 86_400));
    assert_eq!(keys_of(&engine)[0].expires, Some(30 * 86_400));
    assert_eq!(
        secret_of(&fx, key.id).as_deref(),
        Some("test private key+expiry")
    );
    // Never expiring again.
    engine
        .execute(Command::SetKeyExpiry {
            id: key.id,
            expires_in_days: None,
        })
        .unwrap();
    assert_eq!(keys_of(&engine)[0].expires, None);

    // A correspondent's key has no secret part to date it with.
    engine
        .execute(Command::ImportKey(KeyImport {
            account: None,
            data: Bytes(b"bob@example.com".to_vec()),
            passphrase: None,
        }))
        .unwrap();
    let bob = keys_of(&engine).pop().unwrap();
    for error in [
        engine
            .execute(Command::SetKeyExpiry {
                id: bob.id,
                expires_in_days: Some(1),
            })
            .unwrap_err(),
        engine.execute(revoke_command(bob.id)).unwrap_err(),
    ] {
        assert!(
            matches!(error, Error::Crypto(CryptoError::Unusable(_))),
            "{error:?}"
        );
    }
}

#[test]
fn changing_a_passphrase_seals_the_key_anew_and_the_old_one_stops_working() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    let key = generate_with(&engine, account, KeyGeneration::default());
    let change = |current: Option<&str>, new: Option<&str>| {
        engine.execute(Command::ChangeKeyPassphrase {
            id: key.id,
            current: current.map(Into::into),
            new: new.map(Into::into),
        })
    };
    let unlock = |passphrase: &str| {
        engine.execute(Command::UnlockKey {
            id: key.id,
            passphrase: passphrase.into(),
        })
    };
    let sign = || {
        render_outgoing(
            &engine.shared,
            account,
            &plain_outgoing(),
            Some(SIGN_ONLY),
            false,
        )
    };
    let wrong = |error: Error| matches!(error, Error::Crypto(CryptoError::WrongPassphrase));
    assert!(sign().is_ok());

    // An unprotected key is protected without a current passphrase.
    let events = engine.subscribe();
    change(None, Some("one")).unwrap();
    assert!(
        keys_changed(&events)
            .iter()
            .any(|info| info.id == key.id && info.protected)
    );
    assert_eq!(
        secret_of(&fx, key.id).as_deref(),
        Some("sealed:one:test private key")
    );
    assert!(sign().is_err());
    unlock("one").unwrap();
    assert!(sign().is_ok());

    // The change needs the current passphrase, and an empty one is refused.
    assert!(matches!(
        change(None, Some("two")).unwrap_err(),
        Error::Crypto(CryptoError::PassphraseRequired)
    ));
    assert!(wrong(change(Some("other"), Some("two")).unwrap_err()));
    assert!(matches!(
        change(Some("one"), Some("")).unwrap_err(),
        Error::Crypto(CryptoError::Malformed(_))
    ));
    assert_eq!(
        secret_of(&fx, key.id).as_deref(),
        Some("sealed:one:test private key")
    );

    change(Some("one"), Some("two")).unwrap();
    assert_eq!(
        secret_of(&fx, key.id).as_deref(),
        Some("sealed:two:test private key")
    );
    // The change locks the key; the old passphrase no longer opens it.
    assert!(sign().is_err());
    assert!(wrong(unlock("one").unwrap_err()));
    unlock("two").unwrap();
    assert!(sign().is_ok());

    // Taking the protection off leaves the key as it was.
    change(Some("two"), None).unwrap();
    let plain = keys_of(&engine).pop().unwrap();
    assert!(!plain.protected);
    assert_eq!(secret_of(&fx, key.id).as_deref(), Some(PRIVATE));
    assert!(sign().is_ok());
    // An unprotected key stays unprotected without a new passphrase.
    change(None, None).unwrap();
    assert_eq!(secret_of(&fx, key.id).as_deref(), Some(PRIVATE));
}

#[test]
fn removing_an_account_forgets_the_unlocked_keys_it_owned() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    let key = generate_with(&engine, account, passphrase("pw"));
    engine
        .execute(Command::UnlockKey {
            id: key.id,
            passphrase: "pw".into(),
        })
        .unwrap();
    assert_eq!(engine.shared.unlocked.lock().unwrap().len(), 1);

    engine
        .execute(Command::RemoveAccount { id: account })
        .unwrap();
    assert!(engine.shared.unlocked.lock().unwrap().is_empty());
    assert!(
        fx.secrets
            .get(SecretSlot::PrivateKey(key.id))
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_locked_client_certificate_signs_in_only_once_unlocked() {
    use fluxmail_proto::{Auth, Failure, FailureKind, ImapSettings, ServerSettings, SyncState};

    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    let events = engine.subscribe();
    let certificate = b"leaf certificate".to_vec();
    fx.server.accept_certificate(&certificate);
    let id = fx
        .storage
        .clone()
        .put_key(crate::NewKey {
            scheme: CryptoScheme::Smime,
            fingerprint: "CERT".into(),
            addresses: vec!["ada@example.com".into()],
            names: Vec::new(),
            secret: true,
            account: Some(account),
            created: 1,
            expires: None,
            origin: KeyOrigin::Imported,
            public: certificate,
            protected: true,
            pending: false,
            revoked: false,
        })
        .unwrap()
        .info
        .id;
    fx.secrets
        .set(SecretSlot::PrivateKey(id), "sealed:pw:client key")
        .unwrap();
    let configure = || {
        engine.execute(Command::ConfigureAccount {
            id: account,
            settings: ServerSettings::Imap(ImapSettings {
                auth: Auth::ClientCertificate(id),
                ..crate::testing::imap_settings()
            }),
            secret: None,
        })
    };

    let failure = Failure::from(configure().unwrap_err());
    assert_eq!(failure.kind, FailureKind::Unauthenticated);
    assert!(failure.message.contains("locked"), "{failure:?}");
    assert_eq!(fx.server.connects(), 0);

    engine
        .execute(Command::UnlockKey {
            id,
            passphrase: "pw".into(),
        })
        .unwrap();
    configure().unwrap();
    let synced = loop {
        if let Event::SyncStateChanged(sync) = events.recv_blocking().unwrap()
            && sync.state != SyncState::Syncing
        {
            break sync.state;
        }
    };
    assert_eq!(synced, SyncState::Idle);
    // One login to verify, one by the worker.
    assert_eq!(fx.server.connects(), 2);
}

#[test]
fn unlocking_needs_a_protected_key_and_generating_a_real_passphrase() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    let key = generate_with(&engine, account, KeyGeneration::default());
    assert!(!key.protected);
    let unlock = engine.execute(Command::UnlockKey {
        id: key.id,
        passphrase: "pw".into(),
    });
    assert!(matches!(
        unlock,
        Err(Error::Crypto(CryptoError::Unusable(_)))
    ));
    assert!(engine.shared.unlocked.lock().unwrap().is_empty());
    let empty = engine.execute(Command::GenerateKey {
        account,
        options: passphrase(""),
    });
    assert!(matches!(
        empty,
        Err(Error::Crypto(CryptoError::Malformed(_)))
    ));
    assert_eq!(keys_of(&engine).len(), 1);
    let missing = engine.execute(Command::UnlockKey {
        id: KeyId::new(99),
        passphrase: "pw".into(),
    });
    assert!(matches!(missing, Err(Error::KeyNotFound(_))));
}

#[test]
fn a_generated_key_is_named_after_the_chosen_identity() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    let key = generate_with(&engine, account, KeyGeneration::default());
    assert_eq!(key.addresses, ["ada@example.com"]);
    let unknown = engine.execute(Command::GenerateKey {
        account,
        options: KeyGeneration {
            identity: Some(fluxmail_proto::IdentityId::new(99)),
            ..KeyGeneration::default()
        },
    });
    assert!(matches!(unknown, Err(Error::IdentityNotFound(_))));
}

#[test]
fn a_secret_key_is_exported_under_a_backup_passphrase() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    engine
        .execute(Command::ImportKey(KeyImport {
            account: Some(account),
            data: Bytes(b"ada@example.com".to_vec()),
            passphrase: Some("original".into()),
        }))
        .unwrap();
    engine
        .execute(Command::ImportKey(KeyImport {
            account: None,
            data: Bytes(b"bob@example.com".to_vec()),
            passphrase: None,
        }))
        .unwrap();
    let keys = keys_of(&engine);
    let (own, correspondent) = (&keys[0], &keys[1]);
    let export = |id, passphrase: &str| {
        engine.query(Query::ExportSecretKey {
            id,
            passphrase: passphrase.to_owned(),
        })
    };

    let Response::ExportSecretKey(file) = export(own.id, "backup").unwrap() else {
        panic!("wrong response")
    };
    assert_eq!(file.format, SecretKeyFormat::Pkcs12);
    assert_eq!(file.filename, "ADA@EXAMPLE.COM-secret.p12");
    assert_eq!(file.data.0, b"backup:test private key");
    assert!(matches!(
        export(own.id, ""),
        Err(Error::Crypto(CryptoError::Malformed(_)))
    ));
    assert!(matches!(
        export(correspondent.id, "backup"),
        Err(Error::Crypto(CryptoError::Unusable(_)))
    ));
    assert!(matches!(
        export(KeyId::new(99), "backup"),
        Err(Error::KeyNotFound(_))
    ));
}

#[test]
fn a_protected_secret_key_is_exported_once_unlocked() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    let key = generate_with(&engine, account, passphrase("pw"));
    let export = || {
        engine.query(Query::ExportSecretKey {
            id: key.id,
            passphrase: "backup".into(),
        })
    };
    assert!(matches!(
        export(),
        Err(Error::Crypto(CryptoError::PassphraseRequired))
    ));
    engine
        .execute(Command::UnlockKey {
            id: key.id,
            passphrase: "pw".into(),
        })
        .unwrap();
    let Response::ExportSecretKey(file) = export().unwrap() else {
        panic!("wrong response")
    };
    assert_eq!(file.format, SecretKeyFormat::OpenPgpArmor);
    assert!(file.filename.ends_with("-secret.asc"));
    // The backup holds the key itself, not the store's sealed form.
    assert_eq!(file.data.0, b"backup:test private key");
}

#[test]
fn an_smime_key_pair_awaits_its_certificate_and_keeps_its_id_when_it_arrives() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    let pair = generate_with(
        &engine,
        account,
        KeyGeneration {
            scheme: CryptoScheme::Smime,
            ..passphrase("pw")
        },
    );
    assert!(pair.pending && pair.secret && pair.protected);
    assert_eq!(pair.addresses, ["ada@example.com"]);

    // Nothing to share, sign or receive with yet.
    assert!(matches!(
        engine.query(Query::ExportKey { id: pair.id }),
        Err(Error::Crypto(CryptoError::Unusable(_)))
    ));
    let outgoing = plain_outgoing();
    let smime = Protection {
        scheme: CryptoScheme::Smime,
        ..SIGN_ONLY
    };
    let render = || render_outgoing(&engine.shared, account, &outgoing, Some(smime), false);
    assert!(matches!(
        render(),
        Err(Error::Crypto(CryptoError::Unusable(_)))
    ));
    assert!(
        Lookup {
            shared: &engine.shared,
            account: Some(account),
        }
        .find(
            CryptoScheme::Smime,
            crate::KeyQuery::Fingerprint(&pair.fingerprint)
        )
        .unwrap()
        .is_empty()
    );

    // The request needs the secret part, so the key is unlocked first.
    let request = || engine.query(Query::CertificateRequest { id: pair.id });
    assert!(matches!(
        request(),
        Err(Error::Crypto(CryptoError::PassphraseRequired))
    ));
    engine
        .execute(Command::UnlockKey {
            id: pair.id,
            passphrase: "pw".into(),
        })
        .unwrap();
    let Response::CertificateRequest(text) = request().unwrap() else {
        panic!("wrong response")
    };
    assert_eq!(text, "csr::ada@example.com:test private key");

    // A certificate that names no pair is a key of its own.
    engine
        .execute(Command::ImportKey(KeyImport {
            account: None,
            data: Bytes(certificate_for("someone@example.com")),
            passphrase: None,
        }))
        .unwrap();
    assert_eq!(keys_of(&engine).len(), 2);

    engine
        .execute(Command::ImportKey(KeyImport {
            account: None,
            data: Bytes(certificate_for("ada@example.com")),
            passphrase: None,
        }))
        .unwrap();
    let keys = keys_of(&engine);
    assert_eq!(keys.len(), 2);
    let issued = keys.iter().find(|key| key.id == pair.id).unwrap();
    assert!(!issued.pending && issued.secret && issued.protected);
    assert_eq!(issued.account, Some(account));
    assert_eq!(issued.origin, KeyOrigin::Generated);
    assert_eq!(issued.fingerprint, "CERT-ADA@EXAMPLE.COM");
    assert_eq!(
        fx.secrets
            .get(SecretSlot::PrivateKey(pair.id))
            .unwrap()
            .as_deref(),
        Some("sealed:pw:test private key")
    );
    let Response::ExportKey(public) = engine.query(Query::ExportKey { id: pair.id }).unwrap()
    else {
        panic!("wrong response")
    };
    assert_eq!(public.as_bytes(), certificate_for("ada@example.com"));
    // A certificate request is for a pair that waits, not a certificate.
    assert!(matches!(
        engine.query(Query::CertificateRequest { id: KeyId::new(99) }),
        Err(Error::KeyNotFound(_))
    ));
}

#[test]
fn a_certificate_request_is_for_an_smime_key_only() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    let key = generate_with(&engine, account, KeyGeneration::default());
    assert!(matches!(
        engine.query(Query::CertificateRequest { id: key.id }),
        Err(Error::Crypto(CryptoError::Unsupported(_)))
    ));
}

#[test]
fn inline_protection_reaches_the_crypto_library() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    generate_with(&engine, account, KeyGeneration::default());
    let outgoing = plain_outgoing();
    let inline = Protection {
        inline: true,
        ..SIGN_ONLY
    };
    let render = |choice| render_outgoing(&engine.shared, account, &outgoing, Some(choice), false);
    let text = String::from_utf8(render(inline).unwrap()).unwrap();
    assert!(text.contains("inline") && !text.contains("opaque"));
    let text = String::from_utf8(render(SIGN_ONLY).unwrap()).unwrap();
    assert!(text.contains("opaque"));
}

// ---------------------------------------------------------------------------
// S/MIME trust, directories and what a certificate points to
// ---------------------------------------------------------------------------

fn trust_of(engine: &Engine) -> SmimeTrust {
    let Response::SmimeTrust(trust) = engine.query(Query::SmimeTrust).unwrap() else {
        panic!("wrong response")
    };
    trust
}

fn directories_of(engine: &Engine) -> Vec<Directory> {
    let Response::Directories(directories) = engine.query(Query::Directories).unwrap() else {
        panic!("wrong response")
    };
    directories
}

fn search(engine: &Engine, query: &str) -> Result<Response, Error> {
    engine.query(Query::DirectorySearch {
        query: query.to_owned(),
    })
}

fn found_in(engine: &Engine, query: &str) -> Vec<DirectoryEntry> {
    let Response::DirectorySearch(entries) = search(engine, query).unwrap() else {
        panic!("wrong response")
    };
    entries
}

fn new_directory(host: &str, login: Option<DirectoryLogin>) -> NewDirectory {
    NewDirectory {
        name: format!("Directory at {host}"),
        host: host.to_owned(),
        port: 636,
        security: Security::Tls,
        base_dn: "dc=example,dc=com".to_owned(),
        login,
        client_certificate: None,
        search: fluxmail_proto::DirectorySearch::default(),
    }
}

fn record(name: &str, addresses: &[&str], certificates: &[&str]) -> DirectoryRecord {
    DirectoryRecord {
        name: name.to_owned(),
        addresses: addresses.iter().map(|text| (*text).to_owned()).collect(),
        certificates: certificates
            .iter()
            .map(|text| text.as_bytes().to_vec())
            .collect(),
    }
}

#[test]
fn authorities_and_per_address_trust_are_kept_announced_and_read_by_the_crypto_library() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    let events = engine.subscribe();
    assert_eq!(trust_of(&engine), SmimeTrust::default());

    engine
        .execute(Command::AddSmimeAuthority {
            pem: "ca:Root\nca:Other".into(),
        })
        .unwrap();
    // Adding what is held again changes nothing.
    engine
        .execute(Command::AddSmimeAuthority {
            pem: "ca:Root".into(),
        })
        .unwrap();
    let trust = trust_of(&engine);
    let names: Vec<_> = trust
        .authorities
        .iter()
        .map(|authority| authority.subject.as_str())
        .collect();
    assert_eq!(names, ["CN=Root", "CN=Other"]);
    let Event::SmimeTrustChanged(announced) = events.try_recv().unwrap() else {
        panic!("no trust change")
    };
    assert_eq!(announced.authorities.len(), 2);

    // Text without a certificate is no authority, and neither is one the
    // crypto library cannot read.
    assert!(matches!(
        engine.execute(Command::AddSmimeAuthority { pem: "\n".into() }),
        Err(Error::InvalidCertificate(_))
    ));
    assert!(matches!(
        engine.execute(Command::AddSmimeAuthority {
            pem: "not a certificate".into()
        }),
        Err(Error::Crypto(CryptoError::Unusable(_)))
    ));

    // A certificate is trusted for one address, named by its fingerprint in
    // any notation.
    assert!(matches!(
        engine.execute(Command::TrustSmimeCertificate {
            fingerprint: "ab:cd".into(),
            address: "bob@example.com".into(),
        }),
        Err(Error::InvalidFingerprint)
    ));
    let digits = "AB".repeat(32);
    let (head, tail) = digits.split_at(32);
    let spaced = format!("{} {tail}", head.to_lowercase());
    for address in ["Bob@Example.com ", "bob@example.com", "carol@example.com"] {
        engine
            .execute(Command::TrustSmimeCertificate {
                fingerprint: spaced.clone(),
                address: address.into(),
            })
            .unwrap();
    }
    assert_eq!(
        trust_of(&engine).certificates,
        [
            TrustedCertificate {
                fingerprint: digits.clone(),
                address: "bob@example.com".into(),
            },
            TrustedCertificate {
                fingerprint: digits.clone(),
                address: "carol@example.com".into(),
            },
        ]
    );
    assert!(matches!(
        engine.execute(Command::TrustSmimeCertificate {
            fingerprint: digits.clone(),
            address: "not an address".into(),
        }),
        Err(Error::InvalidDirectory(_))
    ));

    // What the crypto library asks for while it checks a signature.
    let lookup = Lookup::unscoped(&engine.shared);
    let seen = lookup.trust().unwrap();
    assert_eq!(seen.authorities, [b"Root".to_vec(), b"Other".to_vec()]);
    assert_eq!(seen.certificates.len(), 2);

    engine
        .execute(Command::UntrustSmimeCertificate {
            fingerprint: digits.clone(),
            address: "BOB@example.com".into(),
        })
        .unwrap();
    assert_eq!(trust_of(&engine).certificates.len(), 1);
    assert!(matches!(
        engine.execute(Command::UntrustSmimeCertificate {
            fingerprint: digits,
            address: "bob@example.com".into(),
        }),
        Err(Error::TrustNotFound { .. })
    ));

    let root = crate::testing::authority("Root").info.sha256;
    engine
        .execute(Command::RemoveSmimeAuthority {
            sha256: root.to_lowercase(),
        })
        .unwrap();
    assert_eq!(trust_of(&engine).authorities.len(), 1);
    assert!(matches!(
        engine.execute(Command::RemoveSmimeAuthority { sha256: root }),
        Err(Error::AuthorityNotFound(_))
    ));
}

#[test]
fn what_a_certificate_points_to_is_fetched_through_the_host() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    fx.certificates.serve("http://ca.example/ca.cer", b"issuer");
    fx.certificates.serve("http://ca.example/ca.crl", b"list");
    fx.certificates.serve("http://ca.example/ocsp", b"answer");
    let lookup = Lookup::unscoped(&engine.shared);
    assert_eq!(
        lookup
            .fetch(Fetch::Issuer {
                url: "http://ca.example/ca.cer"
            })
            .unwrap(),
        b"issuer"
    );
    assert_eq!(
        lookup
            .fetch(Fetch::Crl {
                url: "http://ca.example/ca.crl"
            })
            .unwrap(),
        b"list"
    );
    assert_eq!(
        lookup
            .fetch(Fetch::Ocsp {
                url: "http://ca.example/ocsp",
                request: b"question"
            })
            .unwrap(),
        b"answer"
    );
    assert!(matches!(
        lookup.fetch(Fetch::Crl {
            url: "http://ca.example/missing"
        }),
        Err(CryptoError::Lookup(_))
    ));
    assert_eq!(
        fx.certificates.requests(),
        [
            "GET http://ca.example/ca.cer",
            "GET http://ca.example/ca.crl",
            "POST http://ca.example/ocsp application/ocsp-request",
            "GET http://ca.example/missing",
        ]
    );
}

#[test]
fn a_directory_is_kept_with_its_bind_password_in_the_secret_store_only() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    let events = engine.subscribe();
    let login = DirectoryLogin {
        dn: "cn=reader,dc=example,dc=com".into(),
        password: "hunter2".into(),
    };
    engine
        .execute(Command::AddDirectory(new_directory(
            "ldap.example.com",
            Some(login.clone()),
        )))
        .unwrap();
    engine
        .execute(Command::AddDirectory(new_directory(
            "open.example.com",
            None,
        )))
        .unwrap();
    let directories = directories_of(&engine);
    assert_eq!(directories.len(), 2);
    let bound = directories.first().unwrap();
    assert_eq!(bound.bind_dn.as_deref(), Some(login.dn.as_str()));
    assert_eq!(directories[1].bind_dn, None);
    assert_eq!(
        fx.secrets
            .get(SecretSlot::DirectoryPassword(bound.id))
            .unwrap()
            .as_deref(),
        Some("hunter2")
    );
    assert!(!format!("{directories:?}").contains("hunter2"));
    let Event::DirectoriesChanged(announced) = events.try_recv().unwrap() else {
        panic!("no directory change")
    };
    assert_eq!(announced.len(), 1);

    // What cannot be searched or bound safely is refused up front.
    let refused = |new: NewDirectory| {
        matches!(
            engine.execute(Command::AddDirectory(new)),
            Err(Error::InvalidDirectory(_) | Error::InvalidHost | Error::InvalidPort)
        )
    };
    assert!(refused(NewDirectory {
        security: Security::Plain,
        ..new_directory("plain.example.com", Some(login.clone()))
    }));
    assert!(refused(NewDirectory {
        name: " ".into(),
        ..new_directory("a.example.com", None)
    }));
    assert!(refused(NewDirectory {
        base_dn: String::new(),
        ..new_directory("b.example.com", None)
    }));
    assert!(matches!(
        engine.execute(Command::AddDirectory(new_directory(
            "c.example.com",
            Some(DirectoryLogin {
                password: String::new(),
                ..login
            })
        ))),
        Err(Error::EmptyPassword)
    ));
    assert_eq!(directories_of(&engine).len(), 2);

    let id = bound.id;
    engine.execute(Command::RemoveDirectory { id }).unwrap();
    assert_eq!(directories_of(&engine).len(), 1);
    assert_eq!(
        fx.secrets.get(SecretSlot::DirectoryPassword(id)).unwrap(),
        None
    );
    assert!(matches!(
        engine.execute(Command::RemoveDirectory { id }),
        Err(Error::DirectoryNotFound(_))
    ));
}

#[test]
fn a_directory_search_lists_people_from_every_directory_that_answers() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    assert!(found_in(&engine, "ada").is_empty());
    let login = DirectoryLogin {
        dn: "cn=reader,dc=example,dc=com".into(),
        password: "hunter2".into(),
    };
    for (host, login) in [
        ("one.example.com", Some(login)),
        ("two.example.com", None),
        ("down.example.com", None),
    ] {
        engine
            .execute(Command::AddDirectory(new_directory(host, login)))
            .unwrap();
    }
    fx.directory.put(
        "one.example.com",
        record(
            "Ada Lovelace",
            &["Ada@Example.com", "ada@work.example"],
            &[],
        ),
    );
    fx.directory.put(
        "one.example.com",
        record("Bob Byron", &["bob@example.com"], &[]),
    );
    fx.directory.put(
        "two.example.com",
        record("Ada L.", &["ada@example.com"], &[]),
    );
    fx.directory.take_down("down.example.com");

    let ids: Vec<DirectoryId> = directories_of(&engine).iter().map(|d| d.id).collect();
    let entries = found_in(&engine, " ada ");
    let listed: Vec<_> = entries
        .iter()
        .map(|entry| (entry.directory, entry.name.as_str(), entry.address.as_str()))
        .collect();
    assert_eq!(
        listed,
        [
            (ids[0], "Ada Lovelace", "ada@example.com"),
            (ids[0], "Ada Lovelace", "ada@work.example"),
            (ids[1], "Ada L.", "ada@example.com"),
        ]
    );
    // The bind password goes to the directory that has a login, no other.
    let searches = fx.directory.searches();
    let one = searches
        .iter()
        .find(|s| s.host == "one.example.com")
        .unwrap();
    assert_eq!(one.password.as_deref(), Some("hunter2"));
    assert_eq!(one.query, "text:ada");
    let two = searches
        .iter()
        .find(|s| s.host == "two.example.com")
        .unwrap();
    assert_eq!(two.password, None);

    // Nothing is asked for an empty query.
    let before = fx.directory.searches().len();
    assert!(found_in(&engine, "  ").is_empty());
    assert_eq!(fx.directory.searches().len(), before);

    // When none answers the person hears why.
    fx.directory.take_down("one.example.com");
    fx.directory.take_down("two.example.com");
    assert!(matches!(search(&engine, "ada"), Err(Error::Remote { .. })));
}

#[test]
fn a_directory_keeps_its_search_settings_and_hands_them_to_the_connector() {
    use fluxmail_proto::DirectorySearch;

    let fx = Fixture::new();
    let engine = engine(&fx);
    // Settings from before there were any read back as the defaults.
    engine
        .execute(Command::AddDirectory(new_directory(
            "plain.example.com",
            None,
        )))
        .unwrap();
    assert_eq!(
        directories_of(&engine)[0].search,
        DirectorySearch::default()
    );

    engine
        .execute(Command::AddDirectory(NewDirectory {
            search: DirectorySearch {
                result_limit: Some(200),
                filter: Some("  (|(cn=*%s*)(proxyAddresses=smtp:%s))  ".to_owned()),
                attributes: vec![
                    " proxyAddresses ".to_owned(),
                    "PROXYADDRESSES".to_owned(),
                    "userCertificate;binary".to_owned(),
                ],
            },
            ..new_directory("custom.example.com", None)
        }))
        .unwrap();
    let custom = directories_of(&engine).remove(1);
    assert_eq!(
        custom.search,
        DirectorySearch {
            result_limit: Some(200),
            filter: Some("(|(cn=*%s*)(proxyAddresses=smtp:%s))".to_owned()),
            attributes: vec![
                "proxyAddresses".to_owned(),
                "userCertificate;binary".to_owned()
            ],
        }
    );

    found_in(&engine, "ada");
    let searches = fx.directory.searches();
    let asked = searches
        .iter()
        .find(|search| search.host == "custom.example.com")
        .unwrap();
    assert_eq!(asked.directory, custom);
}

#[test]
fn search_settings_no_connector_could_act_on_are_refused() {
    use fluxmail_proto::DirectorySearch;

    let fx = Fixture::new();
    let engine = engine(&fx);
    let refused = |search: DirectorySearch| {
        matches!(
            engine.execute(Command::AddDirectory(NewDirectory {
                search,
                ..new_directory("a.example.com", None)
            })),
            Err(Error::InvalidDirectory(_))
        )
    };
    let filter = |text: &str| DirectorySearch {
        filter: Some(text.to_owned()),
        ..DirectorySearch::default()
    };
    let attribute = |text: &str| DirectorySearch {
        attributes: vec![text.to_owned()],
        ..DirectorySearch::default()
    };
    for limit in [0, 10_001] {
        assert!(refused(DirectorySearch {
            result_limit: Some(limit),
            ..DirectorySearch::default()
        }));
    }
    assert!(refused(filter("(mail=ada)")));
    assert!(refused(filter("mail=%s")));
    assert!(refused(filter("(mail=%s")));
    assert!(refused(filter("(mail=%s))")));
    assert!(refused(filter("(mail=%s)(cn=%s)")));
    assert!(refused(filter(&format!("(cn=%s{})", "a".repeat(600)))));
    assert!(refused(filter("(cn=%s\n)")));
    assert!(refused(attribute("*")));
    assert!(refused(attribute("two words")));
    assert!(refused(attribute("")));
    assert!(refused(DirectorySearch {
        attributes: (0..17).map(|n| format!("attr{n}")).collect(),
        ..DirectorySearch::default()
    }));
    // A filter whose escapes hold parentheses is one group still.
    engine
        .execute(Command::AddDirectory(NewDirectory {
            search: filter("(&(objectClass=person)(!(cn=\\28x\\29))(mail=%s))"),
            ..new_directory("b.example.com", None)
        }))
        .unwrap();
    assert!(directories_of(&engine)[0].search.filter.is_some());
}

/// A certificate with its private key in the key store, for a directory to
/// authenticate with. `secret: false` is one whose private key is not held.
fn client_certificate(fx: &Fixture, account: AccountId, secret: bool) -> KeyId {
    let id = fx
        .storage
        .clone()
        .put_key(NewKey {
            scheme: CryptoScheme::Smime,
            fingerprint: if secret { "HELD" } else { "OTHERS" }.into(),
            addresses: vec!["ada@example.com".into()],
            names: Vec::new(),
            secret,
            account: Some(account),
            created: 1,
            expires: None,
            origin: KeyOrigin::Imported,
            public: b"leaf certificate".to_vec(),
            protected: false,
            pending: false,
            revoked: false,
        })
        .unwrap()
        .info
        .id;
    if secret {
        fx.secrets
            .set(SecretSlot::PrivateKey(id), "client key")
            .unwrap();
    }
    id
}

#[test]
fn a_directory_authenticates_with_a_client_certificate_of_the_key_store() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let key = client_certificate(&fx, account, true);
    let public_only = client_certificate(&fx, account, false);
    let engine = engine(&fx);
    let add = |new: NewDirectory| engine.execute(Command::AddDirectory(new));
    let with_certificate = |host: &str| NewDirectory {
        client_certificate: Some(key),
        ..new_directory(host, None)
    };
    add(with_certificate("cert.example.com")).unwrap();
    assert_eq!(directories_of(&engine)[0].client_certificate, Some(key));

    found_in(&engine, "ada");
    let searches = fx.directory.searches();
    assert_eq!(
        searches[0].certificates.as_deref(),
        Some(b"leaf certificate".as_slice())
    );
    assert_eq!(searches[0].password, None);

    // Not unencrypted, not together with a password, and only a key the
    // store can sign with.
    assert!(matches!(
        add(NewDirectory {
            security: Security::Plain,
            ..with_certificate("plain.example.com")
        }),
        Err(Error::InvalidDirectory(_))
    ));
    assert!(matches!(
        add(NewDirectory {
            login: Some(DirectoryLogin {
                dn: "cn=reader".into(),
                password: "hunter2".into(),
            }),
            ..with_certificate("both.example.com")
        }),
        Err(Error::InvalidDirectory(_))
    ));
    assert!(matches!(
        add(NewDirectory {
            client_certificate: Some(KeyId::new(999)),
            ..new_directory("missing.example.com", None)
        }),
        Err(Error::KeyNotFound(_))
    ));
    assert!(matches!(
        add(NewDirectory {
            client_certificate: Some(public_only),
            ..new_directory("public.example.com", None)
        }),
        Err(Error::Auth(_))
    ));
    assert_eq!(directories_of(&engine).len(), 1);
}

#[test]
fn a_client_certificate_directory_whose_key_is_gone_does_not_search_anonymously() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let key = client_certificate(&fx, account, true);
    let engine = engine(&fx);
    engine
        .execute(Command::AddDirectory(NewDirectory {
            client_certificate: Some(key),
            ..new_directory("cert.example.com", None)
        }))
        .unwrap();
    fx.secrets.delete(SecretSlot::PrivateKey(key)).unwrap();
    assert!(matches!(search(&engine, "ada"), Err(Error::Remote { .. })));
    assert!(fx.directory.searches().is_empty());
}

#[test]
fn only_the_directory_certificate_a_person_chose_is_kept() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    let find = |address: &str| match engine.query(Query::DiscoverCertificates {
        address: address.into(),
    }) {
        Ok(Response::DiscoveredCertificates(found)) => Ok(found),
        Ok(other) => panic!("unexpected {other:?}"),
        Err(error) => Err(error),
    };
    let import = |address: &str, fingerprint: &str| {
        engine.execute(Command::ImportDiscoveredCertificate {
            address: address.into(),
            fingerprint: fingerprint.into(),
        })
    };
    // Nowhere to look.
    assert!(matches!(
        find("bob@example.com"),
        Err(Error::InvalidDirectory(_))
    ));
    engine
        .execute(Command::AddDirectory(new_directory(
            "ldap.example.com",
            None,
        )))
        .unwrap();
    assert!(matches!(
        find("not an address"),
        Err(Error::InvalidDirectory(_))
    ));
    assert_eq!(find("bob@example.com").unwrap(), []);

    for address in [
        "bob@example.com",
        "revoked-carol@example.com",
        "expired-dave@example.com",
        "unreachable-erin@example.com",
    ] {
        fx.directory.put(
            "ldap.example.com",
            record("Someone", &[address], &[address]),
        );
    }
    // An entry that holds a certificate for somebody else.
    fx.directory.put(
        "ldap.example.com",
        record("Mallory", &["frank@example.com"], &["mallory@example.com"]),
    );

    // Looking keeps nothing.
    let events = engine.subscribe();
    let found = find("BOB@example.com").unwrap();
    let [certificate] = &found[..] else {
        panic!("expected one certificate: {found:?}")
    };
    assert_eq!(certificate.fingerprint, "BOB@EXAMPLE.COM");
    assert_eq!(certificate.addresses, ["bob@example.com"]);
    assert!(certificate.encrypted);
    assert!(keys_of(&engine).is_empty());
    assert!(events.try_recv().is_err());

    import("BOB@example.com", &certificate.fingerprint).unwrap();
    let keys = keys_of(&engine);
    let bob = keys.first().unwrap();
    assert_eq!(bob.addresses, ["bob@example.com"]);
    assert_eq!(bob.origin, KeyOrigin::Directory);
    assert!(!bob.secret && !bob.pending);
    assert!(matches!(events.try_recv(), Ok(Event::KeysChanged(_))));
    // A certificate already held is not kept twice, nor announced again.
    import("bob@example.com", &certificate.fingerprint).unwrap();
    assert_eq!(keys_of(&engine).len(), 1);
    assert!(events.try_recv().is_err());

    // Revoked, expired and misaddressed certificates are skipped; one whose
    // revocation cannot be asked is offered.
    for address in [
        "revoked-carol@example.com",
        "expired-dave@example.com",
        "frank@example.com",
    ] {
        assert_eq!(find(address).unwrap(), []);
    }
    assert_eq!(find("unreachable-erin@example.com").unwrap().len(), 1);
    assert_eq!(keys_of(&engine).len(), 1);

    // When the directory is down the failure is the answer.
    fx.directory.take_down("ldap.example.com");
    assert!(matches!(
        find("someone@example.com"),
        Err(Error::Remote { .. })
    ));
}

#[test]
fn a_directory_certificate_swapped_after_it_was_shown_is_refused() {
    const HOST: &str = "ldap.example.com";
    let fx = Fixture::new();
    let engine = engine(&fx);
    engine
        .execute(Command::AddDirectory(new_directory(HOST, None)))
        .unwrap();
    let entry = |certificate: &[u8]| DirectoryRecord {
        name: "Bob".to_owned(),
        addresses: vec!["bob@example.com".to_owned()],
        certificates: vec![certificate.to_vec()],
    };
    fx.directory.put(HOST, entry(b"bob@example.com"));
    let Response::DiscoveredCertificates(shown) = engine
        .query(Query::DiscoverCertificates {
            address: "bob@example.com".into(),
        })
        .unwrap()
    else {
        panic!("no certificates")
    };

    // The same address, another certificate.
    fx.directory.clear(HOST);
    fx.directory
        .put(HOST, entry(&certificate_for("bob@example.com")));
    assert!(matches!(
        engine.execute(Command::ImportDiscoveredCertificate {
            address: "bob@example.com".into(),
            fingerprint: shown[0].fingerprint.clone(),
        }),
        Err(Error::DirectoryCertificateNotFound(_))
    ));
    assert!(keys_of(&engine).is_empty());
}

#[test]
fn a_certificate_is_vouched_for_only_by_a_directory_reached_over_tls() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    let encrypted = || match engine
        .query(Query::DiscoverCertificates {
            address: "bob@example.com".into(),
        })
        .unwrap()
    {
        Response::DiscoveredCertificates(found) => found
            .iter()
            .map(|certificate| certificate.encrypted)
            .collect::<Vec<_>>(),
        other => panic!("unexpected {other:?}"),
    };
    let entry = || record("Bob", &["bob@example.com"], &["bob@example.com"]);
    let mut plain = new_directory("plain.example.com", None);
    plain.security = Security::Plain;
    engine.execute(Command::AddDirectory(plain)).unwrap();
    fx.directory.put("plain.example.com", entry());
    assert_eq!(encrypted(), [false]);

    engine
        .execute(Command::AddDirectory(new_directory(
            "ldap.example.com",
            None,
        )))
        .unwrap();
    fx.directory.put("ldap.example.com", entry());
    assert_eq!(encrypted(), [true]);
}

#[test]
fn mail_is_not_encrypted_to_a_revoked_certificate() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    for (account, address, passphrase) in [
        (Some(account), "ada@example.com", Some("pw")),
        (None, "revoked-bob@example.com", None),
        (None, "unreachable-carol@example.com", None),
        (None, "dave@example.com", None),
    ] {
        engine
            .execute(Command::ImportKey(KeyImport {
                account,
                data: Bytes(address.as_bytes().to_vec()),
                passphrase: passphrase.map(Into::into),
            }))
            .unwrap();
    }
    let smime = Protection {
        scheme: CryptoScheme::Smime,
        sign: false,
        encrypt: true,
        inline: false,
    };
    let render = |address: &str| {
        let outgoing = Outgoing {
            to: vec![person(None, address)],
            ..plain_outgoing()
        };
        render_outgoing(&engine.shared, account, &outgoing, Some(smime), false)
    };
    let error = render("revoked-bob@example.com").unwrap_err();
    assert!(
        matches!(&error, Error::Crypto(CryptoError::Unusable(why))
            if why.contains("revoked-bob@example.com") && why.contains("revoked")),
        "{error:?}"
    );
    // An answer that cannot be had does not stop the mail.
    render("unreachable-carol@example.com").unwrap();
    render("dave@example.com").unwrap();
}

#[test]
fn a_revoked_certificate_gives_way_to_another_of_the_address() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    certificate(
        &fx,
        "ada@example.com",
        KeyOrigin::Imported,
        1,
        Some(account),
    );
    // The one the person compared, which its issuer revoked since.
    let old = certificate(
        &fx,
        "bob@example.com+revoked",
        KeyOrigin::Signature,
        2,
        None,
    );
    fx.storage
        .clone()
        .set_key_verified(old.id, Some(1))
        .unwrap();
    let new = certificate(&fx, "bob@example.com+issued", KeyOrigin::Signature, 1, None);
    let render = || {
        let outgoing = message_to(&["bob@example.com"], &[]);
        render_outgoing(&engine.shared, account, &outgoing, Some(SMIME), false)
    };
    let sent = String::from_utf8(render().unwrap()).unwrap();
    assert!(sent.contains("bob@example.com+issued"), "{sent}");
    assert!(!sent.contains("bob@example.com+revoked"), "{sent}");
    // With no other left, the mail is refused.
    fx.storage.clone().delete_key(new.id).unwrap();
    let error = render().unwrap_err();
    assert!(
        matches!(&error, Error::Crypto(CryptoError::Unusable(why)) if why.contains("revoked")),
        "{error:?}"
    );
}

#[test]
fn what_an_account_asks_about_certificates_takes_the_accounts_route() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    // Added afterwards: no worker of it runs, which would take the route too.
    let account = fx.account("ada@example.com").id;
    fx.certificates.serve("http://ca.example/ca.crl", b"list");
    let lookup = Lookup {
        shared: &engine.shared,
        account: Some(account),
    };
    lookup
        .fetch(Fetch::Crl {
            url: "http://ca.example/ca.crl",
        })
        .unwrap();
    assert_eq!(fx.network.entered(), [account]);
}

/// The one text of a message: a draft `with_bcc`, else what is sent.
#[expect(
    clippy::panic_in_result_fn,
    reason = "A message that comes in several texts is a mistake of the test, not an error to look at"
)]
pub(super) fn render_outgoing(
    shared: &crate::shared::Shared,
    account: AccountId,
    outgoing: &Outgoing<'_>,
    protection: Option<Protection>,
    with_bcc: bool,
) -> Result<Vec<u8>, Error> {
    if with_bcc {
        return render_draft(shared, account, outgoing, protection, &|_| Ok(None));
    }
    let copies = render_copies(
        shared,
        account,
        outgoing,
        protection,
        &|_| Ok(None),
        &mut compose::Reuse::default(),
    )?;
    assert!(copies.hidden.is_empty());
    Ok(copies.main.raw)
}

/// Holds the S/MIME certificate `public` for the address it starts with,
/// with the private key when it is `account`'s own.
fn certificate(
    fx: &Fixture,
    public: &str,
    origin: KeyOrigin,
    created: i64,
    account: Option<AccountId>,
) -> KeyInfo {
    let held = fx
        .storage
        .clone()
        .put_key(NewKey {
            scheme: CryptoScheme::Smime,
            fingerprint: public.to_ascii_uppercase(),
            addresses: vec![base_address(public.as_bytes())],
            names: Vec::new(),
            secret: account.is_some(),
            account,
            created,
            expires: None,
            origin,
            protected: false,
            pending: false,
            revoked: false,
            public: public.as_bytes().to_vec(),
        })
        .unwrap();
    if account.is_some() {
        fx.secrets
            .set(SecretSlot::PrivateKey(held.info.id), PRIVATE)
            .unwrap();
    }
    held.info
}

const SMIME: Protection = Protection {
    scheme: CryptoScheme::Smime,
    sign: true,
    encrypt: true,
    inline: false,
};

fn message_to(to: &[&str], bcc: &[&str]) -> Outgoing<'static> {
    let people = |addresses: &[&str]| {
        addresses
            .iter()
            .map(|address| person(None, address))
            .collect()
    };
    Outgoing {
        to: people(to),
        bcc: people(bcc),
        ..plain_outgoing()
    }
}

#[test]
fn a_certificate_learned_from_a_signature_never_replaces_a_trusted_one() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    certificate(
        &fx,
        "ada@example.com",
        KeyOrigin::Imported,
        1,
        Some(account),
    );
    let render = || {
        render_outgoing(
            &engine.shared,
            account,
            &message_to(&["bob@example.com"], &[]),
            Some(SMIME),
            false,
        )
        .map(|raw| String::from_utf8(raw).unwrap())
    };
    let refused = || {
        let error = render().unwrap_err();
        assert!(
            matches!(&error, Error::Crypto(CryptoError::Unusable(why))
                if why.contains("bob@example.com")),
            "{error:?}"
        );
    };
    refused();
    // Anyone can make a certificate for bob and sign with it.
    let forged = certificate(&fx, "bob@example.com+forged", KeyOrigin::Signature, 3, None);
    refused();
    // The one an authority issued is used, though the other is newer.
    let issued = certificate(&fx, "bob@example.com+issued", KeyOrigin::Signature, 2, None);
    assert!(
        render()
            .unwrap()
            .contains("to [bob@example.com+issued ada@example.com]")
    );
    // The person's word counts as much as an authority's.
    fx.storage.clone().delete_key(issued.id).unwrap();
    refused();
    engine
        .execute(Command::SetKeyVerified {
            fingerprint: forged.fingerprint,
            verified: true,
        })
        .unwrap();
    assert!(render().unwrap().contains("bob@example.com+forged"));
}

#[test]
fn an_issued_certificate_serves_an_address_written_in_its_own_script() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    certificate(
        &fx,
        "ada@example.com",
        KeyOrigin::Imported,
        1,
        Some(account),
    );
    // A certificate names an international domain in ASCII.
    let issued = "bob@xn--bcher-kva.example+issued";
    certificate(&fx, issued, KeyOrigin::Signature, 2, None);
    let raw = render_outgoing(
        &engine.shared,
        account,
        &message_to(&["bob@b\u{fc}cher.example"], &[]),
        Some(SMIME),
        false,
    )
    .unwrap();
    assert!(String::from_utf8(raw).unwrap().contains(issued));
}

#[test]
fn certificates_are_chosen_by_what_they_may_be_used_for() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    // Whichever of the two is newer.
    for (signs, receives) in [(1, 2), (4, 3)] {
        for (who, own) in [
            ("ada@example.com", Some(account)),
            ("bob@example.com", None),
        ] {
            certificate(
                &fx,
                &format!("{who}+signs{signs}"),
                KeyOrigin::Imported,
                signs,
                own,
            );
            certificate(
                &fx,
                &format!("{who}+receives{receives}"),
                KeyOrigin::Imported,
                receives,
                own,
            );
        }
        let raw = render_outgoing(
            &engine.shared,
            account,
            &message_to(&["bob@example.com"], &[]),
            Some(SMIME),
            false,
        )
        .unwrap();
        let expected = format!(
            "to [bob@example.com+receives{receives} ada@example.com+receives{receives}] \
             hidden [] by [ada@example.com+signs{signs}]"
        );
        let raw = String::from_utf8(raw).unwrap();
        assert!(raw.contains(&expected), "{raw}");
    }
}

#[test]
fn a_sender_who_could_not_read_the_sent_copy_cannot_encrypt() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    certificate(
        &fx,
        "ada@example.com+signs",
        KeyOrigin::Imported,
        1,
        Some(account),
    );
    certificate(&fx, "bob@example.com", KeyOrigin::Imported, 1, None);
    let render = |protection| {
        render_outgoing(
            &engine.shared,
            account,
            &message_to(&["bob@example.com"], &[]),
            Some(protection),
            false,
        )
    };
    let error = render(SMIME).unwrap_err();
    assert!(
        matches!(&error, Error::Crypto(CryptoError::Unusable(why))
            if why.contains("ada@example.com")),
        "{error:?}"
    );
    render(Protection {
        encrypt: false,
        ..SMIME
    })
    .unwrap();
}

#[test]
fn an_smime_message_goes_to_each_bcc_recipient_on_its_own() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    certificate(
        &fx,
        "ada@example.com",
        KeyOrigin::Imported,
        1,
        Some(account),
    );
    for who in ["bob@example.com", "carol@example.com", "dave@example.com"] {
        certificate(&fx, who, KeyOrigin::Imported, 1, None);
    }
    let outgoing = message_to(
        &["bob@example.com"],
        &["carol@example.com", "dave@example.com"],
    );
    let copies = render_copies(
        &engine.shared,
        account,
        &outgoing,
        Some(SMIME),
        &|_| Ok(None),
        &mut compose::Reuse::default(),
    )
    .unwrap();
    let main = String::from_utf8(copies.main.raw).unwrap();
    assert_eq!(copies.main.recipients, ["bob@example.com"]);
    assert!(
        main.contains("to [bob@example.com ada@example.com]"),
        "{main}"
    );
    assert!(!main.contains("carol") && !main.contains("dave"), "{main}");
    assert_eq!(copies.hidden.len(), 2);
    for (copy, who) in copies
        .hidden
        .into_iter()
        .zip(["carol@example.com", "dave@example.com"])
    {
        let raw = String::from_utf8(copy.raw).unwrap();
        assert_eq!(copy.recipients, [who]);
        assert!(raw.contains(&format!("to [{who}]")), "{raw}");
        assert!(!raw.contains("Bcc"), "{raw}");
    }

    // A draft, which goes to nobody, is one text.
    render_draft(&engine.shared, account, &outgoing, Some(SMIME), &|_| {
        Ok(None)
    })
    .unwrap();

    // Only signed, the message names nobody and is one text.
    let sign = Protection {
        encrypt: false,
        ..SMIME
    };
    let copies = render_copies(
        &engine.shared,
        account,
        &outgoing,
        Some(sign),
        &|_| Ok(None),
        &mut compose::Reuse::default(),
    )
    .unwrap();
    assert!(copies.hidden.is_empty());
    assert_eq!(copies.main.recipients.len(), 3);
}

/// An encrypted S/MIME message to Bob, with Carol and Dave in `Bcc`.
fn smime_draft(account: AccountId) -> fluxmail_proto::Draft {
    fluxmail_proto::Draft {
        compose: fluxmail_proto::ComposeId(42),
        account,
        identity: None,
        expected_sender: None,
        expected_mailbox: None,
        to: vec![person(None, "bob@example.com")],
        cc: Vec::new(),
        bcc: vec![
            person(None, "carol@example.com"),
            person(None, "dave@example.com"),
        ],
        subject: "Plans".into(),
        text: Some("See you there".into()),
        html: None,
        attachments: Vec::new(),
        reply_of: None,
        forward_of: None,
        request_receipt: false,
        protection: Some(SMIME),
        dsn: None,
        require_tls: false,
        priority: None,
        sensitivity: None,
        reply_to: None,
        headers: Vec::new(),
        invitation: None,
        deliver_by: None,
    }
}

fn smime_certificates(fx: &Fixture, account: AccountId) {
    certificate(fx, "ada@example.com", KeyOrigin::Imported, 1, Some(account));
    for who in ["bob@example.com", "carol@example.com", "dave@example.com"] {
        certificate(fx, who, KeyOrigin::Imported, 1, None);
    }
}

#[test]
fn a_sent_smime_message_reaches_each_bcc_recipient_without_naming_them_to_others() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Drafts", Some(MailboxRole::Drafts));
    fx.server.add_mailbox("Sent", Some(MailboxRole::Sent));
    let account = fx.configured_account("ada@example.com").id;
    smime_certificates(&fx, account);
    let smtp = publish::Smtp::default();
    let mut services = fx.services();
    // The engine opens the sent copy again.
    services.crypto = Box::new(CryptoBox { loopback: true });
    services.submitter = Box::new(smtp.clone());
    let first_connect = fx.server.hold_next_connect();
    let engine = Engine::new(services, manual_sync(50));
    let events = engine.subscribe();
    first_connect.send(()).unwrap();
    publish::until(&events, publish::idle);

    let Response::StageAttachment(token) = engine
        .query(Query::StageAttachment {
            bytes: Bytes(b"abc".to_vec()),
        })
        .unwrap()
    else {
        panic!("missing attachment token");
    };
    let mut draft = smime_draft(account);
    draft.attachments.push(fluxmail_proto::NewAttachment {
        name: "report.bin".into(),
        mime_type: "application/octet-stream".into(),
        content_id: None,
        content: fluxmail_proto::AttachmentContent::Staged {
            token: token.clone(),
            source: None,
            size: 3,
            expected_sender: None,
            copied_from: None,
        },
    });
    engine
        .execute(Command::SendMessage {
            draft,
            replaces: None,
        })
        .unwrap();
    publish::until(&events, |event| matches!(event, Event::MessageSent { .. }));

    let sends = smtp.sends();
    let to: Vec<_> = sends
        .iter()
        .map(|(envelope, _)| envelope.recipients.join(" "))
        .collect();
    assert_eq!(
        to,
        ["bob@example.com", "carol@example.com", "dave@example.com"]
    );
    for ((_, raw), hidden) in sends
        .iter()
        .zip([&["carol", "dave"][..], &["dave"], &["carol"]])
    {
        let entity = header_protection::open(raw.as_bytes())
            .unwrap()
            .entity
            .unwrap();
        assert_eq!(
            crate::parse::part(&entity, &fluxmail_proto::PartId("2".into())).unwrap(),
            b"abc"
        );
        assert!(!raw.contains(&token));
        for name in hidden {
            assert!(!raw.contains(name), "{raw}");
        }
    }
    assert_eq!(fx.server.uids_of("Sent"), [1]);
}

#[test]
fn an_account_whose_server_cannot_send_copies_apart_refuses_hidden_smime_recipients() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    fx.storage
        .clone()
        .set_account_settings(
            account,
            &fluxmail_proto::ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
        )
        .unwrap();
    smime_certificates(&fx, account);
    let engine = engine(&fx);
    let error = engine
        .execute(Command::SendMessage {
            draft: smime_draft(account),
            replaces: None,
        })
        .unwrap_err();
    assert!(format!("{error:?}").contains("Bcc"), "{error:?}");
    assert!(fx.storage.outbox(None).unwrap().is_empty());
}

#[test]
fn an_openpgp_message_hides_its_bcc_recipients() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    generate_with(&engine, account, KeyGeneration::default());
    let bob = b"From: bob@example.com\r\nDate: 1 Jan 2025 00:00:00 +0000\r\nAutocrypt: bob@example.com\r\n\r\nhello\r\n";
    super::received_headers(&engine.shared, account, bob).unwrap();
    let protection = Protection {
        scheme: CryptoScheme::OpenPgp,
        ..SMIME
    };
    for (to, bcc, expected) in [
        (
            &[][..],
            &["bob@example.com"][..],
            "to [ada@example.com] hidden [bob@example.com]",
        ),
        (
            &["bob@example.com"],
            &[],
            "to [bob@example.com ada@example.com] hidden []",
        ),
    ] {
        let outgoing = message_to(to, bcc);
        let copies = render_copies(
            &engine.shared,
            account,
            &outgoing,
            Some(protection),
            &|_| Ok(None),
            &mut compose::Reuse::default(),
        )
        .unwrap();
        assert!(copies.hidden.is_empty());
        assert_eq!(copies.main.recipients, ["bob@example.com"]);
        let raw = String::from_utf8(copies.main.raw).unwrap();
        assert!(raw.contains(expected), "{raw}");
    }
}

#[test]
fn a_key_is_verified_only_when_the_person_says_so() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    // A key the person generated is theirs from the start.
    let key = generate_with(&engine, account, KeyGeneration::default());
    assert!(key.verification.is_verified());
    let events = engine.subscribe();
    engine
        .execute(Command::SetKeyVerified {
            fingerprint: key.fingerprint.clone(),
            verified: false,
        })
        .unwrap();
    assert_eq!(
        keys_of(&engine).pop().unwrap().verification,
        KeyVerification::Unverified
    );
    assert!(matches!(events.try_recv(), Ok(Event::KeysChanged(_))));
    engine
        .execute(Command::SetKeyVerified {
            fingerprint: key.fingerprint.to_lowercase(),
            verified: true,
        })
        .unwrap();
    assert!(keys_of(&engine).pop().unwrap().verification.is_verified());
    assert!(
        engine
            .execute(Command::SetKeyVerified {
                fingerprint: "NOPE".to_owned(),
                verified: true,
            })
            .is_err()
    );
}

#[test]
fn the_autocrypt_preference_is_kept_per_account() {
    let fx = Fixture::new();
    let ada = fx.account("ada@example.com").id;
    let eve = fx.account("eve@example.com").id;
    let engine = engine(&fx);
    let preference = |account| {
        let Response::AutocryptPreference(preference) = engine
            .query(Query::AutocryptPreference { account })
            .unwrap()
        else {
            panic!("wrong response")
        };
        preference
    };
    assert_eq!(preference(ada), AutocryptPreference::NoPreference);
    engine
        .execute(Command::SetAutocryptPreference {
            account: ada,
            preference: AutocryptPreference::Mutual,
        })
        .unwrap();
    assert_eq!(preference(ada), AutocryptPreference::Mutual);
    assert_eq!(preference(eve), AutocryptPreference::NoPreference);
    assert!(
        engine
            .execute(Command::SetAutocryptPreference {
                account: AccountId::new(999),
                preference: AutocryptPreference::Mutual,
            })
            .is_err()
    );
}

#[test]
fn a_setup_code_is_nine_blocks_of_four_digits() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    let Response::AutocryptSetupCode(first) = engine.query(Query::AutocryptSetupCode).unwrap()
    else {
        panic!("wrong response")
    };
    let Response::AutocryptSetupCode(second) = engine.query(Query::AutocryptSetupCode).unwrap()
    else {
        panic!("wrong response")
    };
    for code in [&first, &second] {
        let blocks: Vec<&str> = code.split('-').collect();
        assert_eq!(blocks.len(), 9, "{code}");
        assert!(
            blocks
                .iter()
                .all(|block| block.len() == 4 && block.bytes().all(|byte| byte.is_ascii_digit()))
        );
    }
    assert_ne!(first, second);
}

#[test]
fn only_keys_the_person_chose_or_confirmed_are_verified_for_signatures() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    let lookup = Lookup::unscoped(&engine.shared);
    let verified = |scheme, fingerprint: &str| lookup.verified(scheme, fingerprint).unwrap();

    // Generated and imported by the person: verified.
    let own = generate_with(&engine, account, KeyGeneration::default());
    assert!(verified(own.scheme, &own.fingerprint));
    engine
        .execute(Command::ImportKey(KeyImport {
            account: None,
            data: Bytes(b"carol@example.com".to_vec()),
            passphrase: None,
        }))
        .unwrap();
    assert!(verified(CryptoScheme::Smime, "CAROL@EXAMPLE.COM"));
    // A key nobody holds is not.
    assert!(!verified(CryptoScheme::OpenPgp, "NOBODY"));

    // Learned from an Autocrypt header: not, until the person confirms it.
    let learned = b"From: bob@example.com\r\nDate: 1 Jan 2025 00:00:00 +0000\r\nAutocrypt: bob@example.com\r\n\r\nhello\r\n";
    super::received_headers(&engine.shared, account, learned).unwrap();
    let peer = fx
        .storage
        .autocrypt_peer(account, "bob@example.com")
        .unwrap()
        .unwrap();
    let bob = fx.storage.key(peer.key.unwrap()).unwrap().unwrap().info;
    assert_eq!(bob.origin, KeyOrigin::Autocrypt);
    assert!(!verified(bob.scheme, &bob.fingerprint));
    // The held key is found for its address, so a signature by it can be
    // judged against the sender.
    let found = lookup
        .find(bob.scheme, KeyQuery::Address("bob@example.com"))
        .unwrap();
    assert_eq!(found.len(), 1);
    engine
        .execute(Command::SetKeyVerified {
            fingerprint: bob.fingerprint.clone(),
            verified: true,
        })
        .unwrap();
    assert!(verified(bob.scheme, &bob.fingerprint));
}

#[test]
fn mail_is_not_encrypted_to_an_expired_certificate() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    for (account, address, passphrase) in [
        (Some(account), "ada@example.com", Some("pw")),
        (None, "expired-erin@example.com", None),
        (None, "frank@example.com", None),
    ] {
        engine
            .execute(Command::ImportKey(KeyImport {
                account,
                data: Bytes(address.as_bytes().to_vec()),
                passphrase: passphrase.map(Into::into),
            }))
            .unwrap();
    }
    let smime = Protection {
        scheme: CryptoScheme::Smime,
        sign: false,
        encrypt: true,
        inline: false,
    };
    let render = |address: &str| {
        let outgoing = Outgoing {
            to: vec![person(None, address)],
            ..plain_outgoing()
        };
        render_outgoing(&engine.shared, account, &outgoing, Some(smime), false)
    };
    let error = render("expired-erin@example.com").unwrap_err();
    assert!(
        matches!(&error, Error::Crypto(CryptoError::Unusable(why))
            if why.contains("expired-erin@example.com") && why.contains("expired")),
        "{error:?}"
    );
    render("frank@example.com").unwrap();
    // No certificate at all stays the ordinary "no suitable key" refusal.
    let error = render("nobody@example.com").unwrap_err();
    assert!(
        matches!(&error, Error::Crypto(CryptoError::Unusable(why)) if why.contains("no suitable key")),
        "{error:?}"
    );
}

mod header_protection;
