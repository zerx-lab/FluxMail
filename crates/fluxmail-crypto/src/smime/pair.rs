//! S/MIME key pairs: generating one that awaits its certificate, the PKCS #10
//! request (RFC 2986) a certificate authority issues the certificate from,
//! protecting the private key with a passphrase, and the PKCS #12 backup.

use der::asn1::{
    Any, BitString, Ia5StringRef, ObjectIdentifier, OctetString, SetOfVec, Utf8StringRef,
};
use der::{Decode, Encode};
use fluxmail_engine::{CryptoError, Generate, KeyMaterial, SecretExport};
use fluxmail_proto::{CryptoScheme, KeyAlgorithm, OpenPgpVersion, SecretKeyFormat};
use sha2::Digest;
use spki::{AlgorithmIdentifierOwned, SubjectPublicKeyInfoOwned};
use x509_cert::attr::{Attribute, AttributeTypeAndValue, Attributes};
use x509_cert::ext::Extension;
use x509_cert::ext::pkix::SubjectAltName;
use x509_cert::ext::pkix::name::GeneralName;
use x509_cert::name::{Name, RdnSequence, RelativeDistinguishedName};
use x509_cert::request::{CertReq, CertReqInfo, ExtensionReq, Version};

use super::cert::{hex_upper, parse_chain, parse_private, parse_sealed, pem, secret_pem};
use super::keys::{ID_COMMON_NAME, ID_EMAIL_ADDRESS, PrivateKey};

const ID_CE_SUBJECT_ALT_NAME: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.17");
const SHA256_WITH_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.11");
/// Iterations of the key derivations that protect a PKCS #12 file.
const P12_ITERATIONS: u32 = 100_000;

/// A key pair for `request`, created now: `public` is the DER
/// `SubjectPublicKeyInfo`, the fingerprint its SHA-256, so that
/// [`binding`] recognises the certificate issued for it.
pub(crate) fn generate(request: &Generate<'_>, now: i64) -> Result<KeyMaterial, CryptoError> {
    let (name, address) = crate::check_identity(request.name, request.address)?;
    if request.expires_in_days.is_some() {
        return Err(CryptoError::Unsupported(
            "an expiry for an S/MIME key pair: the certificate authority sets the validity".into(),
        ));
    }
    if request.version == OpenPgpVersion::V6 {
        return Err(CryptoError::Unsupported(
            "OpenPGP version 6 for an S/MIME key pair".into(),
        ));
    }
    let key = PrivateKey::generate(request.algorithm.unwrap_or(KeyAlgorithm::Rsa3072))?;
    let spki = key.spki_der()?;
    Ok(KeyMaterial {
        scheme: CryptoScheme::Smime,
        fingerprint: hex_upper(&sha2::Sha256::digest(&spki)),
        addresses: vec![address.to_lowercase()],
        names: if name.is_empty() {
            Vec::new()
        } else {
            vec![name.to_owned()]
        },
        created: now,
        expires: None,
        revoked: false,
        public: spki,
        secret: Some(secret_pem(&key)?),
    })
}

/// For a certificate (or a chain, the end-entity certificate first), the
/// fingerprint [`generate`] gave the key pair it is for; `None` when
/// `public` is not a certificate.
pub(crate) fn binding(public: &[u8]) -> Result<Option<String>, CryptoError> {
    let Ok(chain) = parse_chain(public) else {
        return Ok(None);
    };
    let Some(leaf) = chain.first() else {
        return Ok(None);
    };
    let spki = leaf
        .parsed
        .tbs_certificate
        .subject_public_key_info
        .to_der()
        .map_err(malformed)?;
    Ok(Some(hex_upper(&sha2::Sha256::digest(&spki))))
}

/// The PKCS #10 request, PEM, for the key pair `secret` (PEM PKCS #8): the
/// subject names `name` and `address`, and `address` is requested as the
/// `rfc822Name` of the subject alternative name. The request is signed by the
/// key itself, as the standard asks.
pub(crate) fn request(name: &str, address: &str, secret: &str) -> Result<String, CryptoError> {
    let (name, address) = crate::check_identity(name, address)?;
    let key = parse_private(secret)?;
    let address_text = Ia5StringRef::new(address).map_err(|_| {
        CryptoError::Unsupported(
            "S/MIME certificates for an address with non-ASCII characters".into(),
        )
    })?;
    let common_name =
        Utf8StringRef::new(if name.is_empty() { address } else { name }).map_err(malformed)?;
    let subject = RdnSequence(vec![
        relative(
            ID_COMMON_NAME,
            Any::encode_from(&common_name).map_err(malformed)?,
        )?,
        relative(
            ID_EMAIL_ADDRESS,
            Any::encode_from(&address_text).map_err(malformed)?,
        )?,
    ]);
    let alt_name = SubjectAltName(vec![GeneralName::Rfc822Name(
        der::asn1::Ia5String::new(address).map_err(malformed)?,
    )]);
    let extensions = ExtensionReq(vec![Extension {
        extn_id: ID_CE_SUBJECT_ALT_NAME,
        critical: false,
        extn_value: OctetString::new(alt_name.to_der().map_err(malformed)?).map_err(malformed)?,
    }]);
    let attribute = Attribute::try_from(extensions).map_err(malformed)?;
    let info = CertReqInfo {
        version: Version::V1,
        subject: Name::from(subject),
        public_key: SubjectPublicKeyInfoOwned::from_der(&key.spki_der()?).map_err(malformed)?,
        attributes: Attributes::try_from(vec![attribute]).map_err(malformed)?,
    };
    let digest = key.digest();
    let signature = key.sign(digest, &info.to_der().map_err(malformed)?)?;
    let algorithm = match key {
        PrivateKey::Rsa(_) => AlgorithmIdentifierOwned {
            oid: SHA256_WITH_RSA,
            parameters: Some(der::asn1::Null.into()),
        },
        _ => key.signature_algorithm(digest),
    };
    let request = CertReq {
        info,
        algorithm,
        signature: BitString::from_bytes(&signature).map_err(malformed)?,
    };
    Ok(pem(
        "CERTIFICATE REQUEST",
        &request.to_der().map_err(malformed)?,
    ))
}

fn relative(oid: ObjectIdentifier, value: Any) -> Result<RelativeDistinguishedName, CryptoError> {
    let attribute = AttributeTypeAndValue { oid, value };
    Ok(RelativeDistinguishedName(
        SetOfVec::try_from(vec![attribute]).map_err(malformed)?,
    ))
}

/// The private key `secret` (PEM PKCS #8) protected by `passphrase`: a PEM
/// `ENCRYPTED PRIVATE KEY` (PBES2, PBKDF2-HMAC-SHA-256, AES-256-CBC).
pub(crate) fn seal(secret: &str, passphrase: &str) -> Result<String, CryptoError> {
    Ok(pem(
        "ENCRYPTED PRIVATE KEY",
        &parse_private(secret)?.seal(passphrase)?,
    ))
}

/// What [`seal`] made, unprotected again; a wrong passphrase is
/// [`CryptoError::WrongPassphrase`].
pub(crate) fn unseal(secret: &str, passphrase: &str) -> Result<String, CryptoError> {
    secret_pem(&parse_sealed(secret, passphrase)?)
}

/// A PKCS #12 file of the private key `secret` and the certificate chain
/// `public`, protected by `passphrase` (PBES2 with AES-256, HMAC-SHA-256):
/// what OpenSSL 1.1 and later, Windows 10 and later and current browsers
/// import.
pub(crate) fn export(
    public: &[u8],
    secret: &str,
    passphrase: &str,
) -> Result<SecretExport, CryptoError> {
    use p12_keystore::{
        Certificate, EncryptionAlgorithm, KeyStore, KeyStoreEntry, MacAlgorithm, PrivateKeyChain,
    };

    let key = parse_private(secret)?;
    let chain = parse_chain(public).map_err(|_| {
        CryptoError::Unusable("the key has no certificate to export it with".into())
    })?;
    let leaf = chain
        .first()
        .ok_or_else(|| CryptoError::Unusable("the key has no certificate".into()))?;
    if leaf.public_key()? != key.public() {
        return Err(CryptoError::Malformed(
            "the certificate is not for the private key".into(),
        ));
    }
    let certificates = chain
        .iter()
        .map(|cert| Certificate::from_der(&cert.der))
        .collect::<Result<Vec<_>, _>>()
        .map_err(malformed)?;
    let key_id = sha1::Sha1::digest(&leaf.der).to_vec();
    let entry = PrivateKeyChain::new(
        key_id,
        p12_keystore::PrivateKey::from_der(&key.to_pkcs8()?).map_err(malformed)?,
        certificates,
    );
    let mut store = KeyStore::new();
    store.add_entry(&leaf.summary().name, KeyStoreEntry::PrivateKeyChain(entry));
    let data = store
        .writer(passphrase)
        .encryption_algorithm(EncryptionAlgorithm::PbeWithHmacSha256AndAes256)
        .encryption_iterations(P12_ITERATIONS)
        .mac_algorithm(MacAlgorithm::HmacSha256)
        .mac_iterations(P12_ITERATIONS)
        .write()
        .map_err(|error| CryptoError::Failed(error.to_string()))?;
    Ok(SecretExport {
        format: SecretKeyFormat::Pkcs12,
        data,
    })
}

fn malformed(error: impl std::fmt::Display) -> CryptoError {
    CryptoError::Malformed(error.to_string())
}

#[cfg(test)]
mod tests {
    use x509_cert::ext::pkix::name::GeneralName;

    use super::*;
    use crate::smime::cert::import;
    use crate::smime::keys::{Hash, Method, PublicKey};

    const ALICE_KEY: &str = include_str!("../../tests/fixtures/smime/alice.key");
    const ALICE_CERT: &str = include_str!("../../tests/fixtures/smime/alice.pem");
    const BOB_CERT: &str = include_str!("../../tests/fixtures/smime/bob.pem");

    fn request_for(algorithm: Option<KeyAlgorithm>) -> Generate<'static> {
        Generate {
            scheme: CryptoScheme::Smime,
            name: "Ada Lovelace",
            address: "Ada@Example.com",
            algorithm,
            expires_in_days: None,
            version: OpenPgpVersion::V4,
        }
    }

    /// The request, parsed, and whether its signature verifies.
    fn parsed(text: &str, method: Method) -> (CertReq, bool) {
        let block = text
            .lines()
            .filter(|line| !line.starts_with("-----"))
            .collect::<String>();
        let der =
            base64::Engine::decode(&base64::engine::general_purpose::STANDARD, block).unwrap();
        let request = CertReq::from_der(&der).unwrap();
        let key = PublicKey::from_spki(&request.info.public_key).unwrap();
        let verified = key.verify(
            method,
            &request.info.to_der().unwrap(),
            request.signature.raw_bytes(),
        );
        (request, verified)
    }

    #[test]
    fn a_generated_pair_awaits_its_certificate_under_its_key_fingerprint() {
        let made = generate(&request_for(Some(KeyAlgorithm::P256)), 1_700_000_000).unwrap();
        assert_eq!(made.scheme, CryptoScheme::Smime);
        assert_eq!(made.addresses, ["ada@example.com"]);
        assert_eq!(made.names, ["Ada Lovelace"]);
        assert_eq!((made.created, made.expires), (1_700_000_000, None));
        let key = parse_private(made.secret.as_deref().unwrap()).unwrap();
        assert_eq!(key.spki_der().unwrap(), made.public);
        assert_eq!(
            made.fingerprint,
            hex_upper(&sha2::Sha256::digest(&made.public))
        );
        // It is a bare public key, not a certificate: no binding.
        assert_eq!(binding(&made.public).unwrap(), None);
    }

    #[test]
    fn what_s_mime_cannot_generate_is_refused_by_name() {
        let curve = generate(&request_for(Some(KeyAlgorithm::Curve25519)), 0);
        assert!(
            matches!(&curve, Err(CryptoError::Unsupported(what)) if what.contains("Curve25519")),
            "{curve:?}"
        );
        let expiring = generate(
            &Generate {
                expires_in_days: Some(30),
                ..request_for(None)
            },
            0,
        );
        assert!(
            matches!(expiring, Err(CryptoError::Unsupported(_))),
            "{expiring:?}"
        );
        let address = generate(
            &Generate {
                address: "no at sign",
                ..request_for(None)
            },
            0,
        );
        assert!(matches!(address, Err(CryptoError::Malformed(_))));
    }

    #[test]
    fn a_request_names_the_person_and_is_signed_by_the_key() {
        let made = generate(&request_for(Some(KeyAlgorithm::P256)), 0).unwrap();
        let text = request(
            "Ada Lovelace",
            "ada@example.com",
            made.secret.as_deref().unwrap(),
        )
        .unwrap();
        assert!(text.starts_with("-----BEGIN CERTIFICATE REQUEST-----\n"));
        let (parsed, verified) = parsed(&text, Method::Ecdsa(Hash::Sha256));
        assert!(verified, "the request's signature does not verify");
        assert_eq!(
            parsed.info.public_key.to_der().unwrap(),
            made.public,
            "the request carries the pair's public key"
        );
        let subject = format!("{}", parsed.info.subject);
        assert!(subject.contains("CN=Ada Lovelace"), "{subject}");
        assert!(subject.contains("EMAIL=ada@example.com"), "{subject}");
        let attribute = parsed.info.attributes.iter().next().unwrap();
        let extensions: Vec<Extension> =
            attribute.values.iter().next().unwrap().decode_as().unwrap();
        assert_eq!(extensions.first().unwrap().extn_id, ID_CE_SUBJECT_ALT_NAME);
        let names =
            SubjectAltName::from_der(extensions.first().unwrap().extn_value.as_bytes()).unwrap();
        assert!(
            matches!(names.0.first(), Some(GeneralName::Rfc822Name(email)) if email.as_str() == "ada@example.com")
        );
    }

    #[test]
    fn an_rsa_request_is_signed_with_sha_256() {
        let text = request("", "alice@example.com", ALICE_KEY).unwrap();
        let (parsed, verified) = parsed(&text, Method::Pkcs1(Hash::Sha256));
        assert!(verified, "the request's signature does not verify");
        assert_eq!(parsed.algorithm.oid, SHA256_WITH_RSA);
        // Without a name the common name is the address.
        assert!(format!("{}", parsed.info.subject).contains("CN=alice@example.com"));
    }

    #[test]
    fn a_certificate_is_bound_to_the_pair_with_its_public_key() {
        let key = parse_private(ALICE_KEY).unwrap();
        let expected = hex_upper(&sha2::Sha256::digest(key.spki_der().unwrap()));
        let held = import(ALICE_CERT.as_bytes(), None).unwrap();
        assert_eq!(binding(&held[0].public).unwrap(), Some(expected.clone()));
        let other = import(BOB_CERT.as_bytes(), None).unwrap();
        assert_ne!(binding(&other[0].public).unwrap(), Some(expected));
        assert_eq!(binding(b"not DER").unwrap(), None);
    }

    #[test]
    fn a_sealed_private_key_opens_only_with_its_passphrase() {
        let sealed = seal(ALICE_KEY, "correct horse").unwrap();
        assert!(sealed.starts_with("-----BEGIN ENCRYPTED PRIVATE KEY-----\n"));
        assert!(!sealed.contains("-----BEGIN PRIVATE KEY"));
        assert!(matches!(
            unseal(&sealed, "battery staple"),
            Err(CryptoError::WrongPassphrase)
        ));
        let opened = unseal(&sealed, "correct horse").unwrap();
        assert_eq!(
            parse_private(&opened).unwrap().to_pkcs8().unwrap(),
            parse_private(ALICE_KEY).unwrap().to_pkcs8().unwrap()
        );
        assert!(matches!(
            unseal(ALICE_KEY, "pw"),
            Err(CryptoError::Malformed(_))
        ));
    }

    #[test]
    fn a_pkcs12_export_imports_again_with_the_passphrase_only() {
        let held = import(format!("{ALICE_CERT}{ALICE_KEY}").as_bytes(), None).unwrap();
        let held = &held[0];
        let secret = held.secret.as_deref().unwrap();
        let backup = export(&held.public, secret, "backup phrase").unwrap();
        assert_eq!(backup.format, SecretKeyFormat::Pkcs12);

        let restored = import(&backup.data, Some("backup phrase")).unwrap();
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].fingerprint, held.fingerprint);
        assert_eq!(restored[0].public, held.public);
        assert_eq!(restored[0].secret.as_deref(), Some(secret));
        assert!(matches!(
            import(&backup.data, Some("wrong")),
            Err(CryptoError::WrongPassphrase)
        ));
        assert!(matches!(
            import(&backup.data, None),
            Err(CryptoError::PassphraseRequired)
        ));
    }

    #[test]
    fn a_pkcs12_export_needs_the_certificate_of_the_key() {
        let made = generate(&request_for(Some(KeyAlgorithm::P256)), 0).unwrap();
        // A pair that awaits its certificate has nothing to export it with.
        assert!(matches!(
            export(&made.public, made.secret.as_deref().unwrap(), "pw"),
            Err(CryptoError::Unusable(_))
        ));
        // Another person's certificate does not fit the key.
        let bob = import(BOB_CERT.as_bytes(), None).unwrap();
        assert!(matches!(
            export(&bob[0].public, ALICE_KEY, "pw"),
            Err(CryptoError::Malformed(_))
        ));
    }
}
