use super::{CryptoError, KeyLookup, KeyMaterial, Lookup, Protect, Unprotected, render_outgoing};
use crate::compose::Outgoing;
use crate::testing::{Fixture, manual_sync, person};
use crate::{
    AutocryptHeader, Crypto, Engine, Error, Generate, NewMessage, SecretExport, SecretSlot,
    Secrets, Storage,
};
use fluxmail_proto::{
    AccountId, Bytes, Command, CryptoScheme, Event, KeyGeneration, KeyId, KeyImport, KeyInfo,
    KeyOrigin, MailboxRole, MessageId, MessageSecurity, Protection, Query, Response,
    SecretKeyFormat,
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
        Ok(vec![key(
            address,
            CryptoScheme::Smime,
            passphrase.is_some(),
        )])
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

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Scripted crypto adapter must reject a mismatch as a test failure, even when the caller expects a crypto error"
    )]
    fn protect(&self, request: &Protect<'_>) -> Result<Vec<u8>, CryptoError> {
        assert_eq!(request.scheme, CryptoScheme::OpenPgp);
        if let Some(signer) = request.sign {
            // The engine hands over the unprotected secret part.
            assert_eq!(signer.secret.as_deref(), Some(PRIVATE));
        }
        if !request.encrypt_to.is_empty() {
            let mut recipients = request.encrypt_to.to_vec();
            recipients.sort_unstable();
            assert_eq!(
                recipients,
                [b"ada@example.com".as_slice(), b"bob@example.com".as_slice()]
            );
        }
        let body = if request.inline { "inline" } else { "opaque" };
        Ok(format!("Content-Type: multipart/encrypted; protocol=\"application/pgp-encrypted\"; boundary=crypto\r\n\r\n{body}\r\n").into_bytes())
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
        .query(Query::Attachment {
            message: id,
            part,
            range: None,
        })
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
    assert!(render().is_err());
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
        account,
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

#[test]
fn a_locked_client_certificate_signs_in_only_once_unlocked() {
    use fluxmail_proto::{Auth, Failure, FailureKind, ImapSettings, ServerSettings};

    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let engine = engine(&fx);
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
    assert_eq!(fx.server.connects(), 1);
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
            account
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
