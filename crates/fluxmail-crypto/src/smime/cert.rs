//! X.509 certificates for S/MIME: reading single, concatenated and bundled
//! forms (DER, PEM, PKCS #12), describing them for the key list, and
//! checking they may sign or encrypt.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use der::asn1::{Ia5StringRef, PrintableStringRef, TeletexStringRef, Utf8StringRef};
use der::{Decode, Encode, Header, Reader, SliceReader};
use fluxmail_engine::{CryptoError, KeyMaterial};
use fluxmail_proto::CryptoScheme;
use pkcs8::EncryptedPrivateKeyInfo;
use sha2::Digest;
use x509_cert::Certificate;
use x509_cert::ext::pkix::name::GeneralName;
use x509_cert::ext::pkix::{BasicConstraints, KeyUsage, SubjectAltName, SubjectKeyIdentifier};
use x509_cert::name::Name;
use x509_cert::serial_number::SerialNumber;

use super::keys::{ID_COMMON_NAME, ID_EMAIL_ADDRESS, PrivateKey, PublicKey};

/// How deep a certificate chain may go.
const CHAIN_LIMIT: usize = 8;

/// A certificate with the DER it was read from, so its fingerprint is that
/// of the bytes the issuer signed.
#[derive(Debug, Clone)]
pub(crate) struct Cert {
    pub der: Vec<u8>,
    pub parsed: Certificate,
}

impl Cert {
    pub fn from_der(der: &[u8]) -> Result<Self, CryptoError> {
        Ok(Self {
            der: der.to_vec(),
            parsed: Certificate::from_der(der).map_err(malformed)?,
        })
    }

    /// For a certificate a CMS structure carried: its DER is re-encoded.
    pub fn from_parsed(parsed: Certificate) -> Result<Self, CryptoError> {
        Ok(Self {
            der: parsed.to_der().map_err(malformed)?,
            parsed,
        })
    }

    /// The SHA-256 fingerprint, uppercase hex.
    pub fn fingerprint(&self) -> String {
        hex_upper(&sha2::Sha256::digest(&self.der))
    }

    pub fn public_key(&self) -> Result<PublicKey, CryptoError> {
        PublicKey::from_spki(&self.parsed.tbs_certificate.subject_public_key_info)
    }

    /// The subject key identifier: the extension, or the SHA-1 of the key
    /// (RFC 5280 section 4.2.1.2, method 1).
    pub fn key_identifier(&self) -> Vec<u8> {
        if let Ok(Some((_, SubjectKeyIdentifier(id)))) =
            self.parsed.tbs_certificate.get::<SubjectKeyIdentifier>()
        {
            return id.as_bytes().to_vec();
        }
        let key = self
            .parsed
            .tbs_certificate
            .subject_public_key_info
            .subject_public_key
            .raw_bytes();
        sha1::Sha1::digest(key).to_vec()
    }

    /// Whether the issuer and serial number name this certificate.
    pub fn is_issued(&self, issuer: &Name, serial: &SerialNumber) -> bool {
        let tbs = &self.parsed.tbs_certificate;
        &tbs.issuer == issuer && &tbs.serial_number == serial
    }

    pub fn is_ca(&self) -> bool {
        matches!(
            self.parsed.tbs_certificate.get::<BasicConstraints>(),
            Ok(Some((_, constraints))) if constraints.ca
        )
    }

    pub fn is_self_issued(&self) -> bool {
        self.parsed.tbs_certificate.subject == self.parsed.tbs_certificate.issuer
    }

    /// The DER of the issuer name.
    pub fn issuer_der(&self) -> Vec<u8> {
        self.parsed
            .tbs_certificate
            .issuer
            .to_der()
            .unwrap_or_default()
    }

    /// The DER of the subject name.
    pub fn subject_der(&self) -> Vec<u8> {
        self.parsed
            .tbs_certificate
            .subject
            .to_der()
            .unwrap_or_default()
    }

    /// The bytes the issuer signed: the certificate's first element, as it
    /// was encoded.
    pub fn signed_bytes(&self) -> Option<&[u8]> {
        signed_part(&self.der)
    }

    /// The addresses the certificate vouches for: its `rfc822Name`
    /// alternative names or, when it has none, the `emailAddress` of its
    /// subject (RFC 8550 section 4.1). Lowercase.
    pub fn certified_addresses(&self) -> Vec<String> {
        let tbs = &self.parsed.tbs_certificate;
        let mut addresses: Vec<String> = Vec::new();
        if let Ok(Some((_, SubjectAltName(names)))) = tbs.get::<SubjectAltName>() {
            for name in &names {
                if let GeneralName::Rfc822Name(address) = name {
                    addresses.push(address.as_str().trim().to_lowercase());
                }
            }
        }
        if addresses.is_empty() {
            for rdn in &tbs.subject.0 {
                for attribute in rdn.0.iter() {
                    if attribute.oid == ID_EMAIL_ADDRESS
                        && let Some(address) = text(&attribute.value)
                    {
                        addresses.push(address.trim().to_lowercase());
                    }
                }
            }
        }
        addresses
    }

    /// What the key list shows.
    pub fn summary(&self) -> Summary {
        let tbs = &self.parsed.tbs_certificate;
        let mut addresses: Vec<String> = Vec::new();
        let mut add = |address: &str| {
            let address = address.trim().to_lowercase();
            if address.contains('@') && !addresses.contains(&address) {
                addresses.push(address);
            }
        };
        if let Ok(Some((_, SubjectAltName(names)))) = tbs.get::<SubjectAltName>() {
            for name in &names {
                if let GeneralName::Rfc822Name(address) = name {
                    add(address.as_str());
                }
            }
        }
        let mut common_name = None;
        for rdn in &tbs.subject.0 {
            for attribute in rdn.0.iter() {
                if attribute.oid == ID_EMAIL_ADDRESS {
                    if let Some(address) = text(&attribute.value) {
                        add(&address);
                    }
                } else if attribute.oid == ID_COMMON_NAME && common_name.is_none() {
                    common_name = text(&attribute.value);
                }
            }
        }
        let subject = tbs.subject.to_string();
        Summary {
            fingerprint: self.fingerprint(),
            addresses,
            name: common_name.unwrap_or(subject),
            created: seconds(tbs.validity.not_before.to_unix_duration().as_secs()),
            expires: seconds(tbs.validity.not_after.to_unix_duration().as_secs()),
        }
    }
}

pub(crate) struct Summary {
    pub fingerprint: String,
    pub addresses: Vec<String>,
    pub name: String,
    pub created: i64,
    pub expires: i64,
}

/// The first element of the outer `SEQUENCE` of a certificate, CRL or
/// response: the part that is signed, as it was encoded.
pub(crate) fn signed_part(der: &[u8]) -> Option<&[u8]> {
    let mut reader = SliceReader::new(der).ok()?;
    Header::decode(&mut reader).ok()?;
    let start = usize::try_from(reader.position()).ok()?;
    let header = Header::decode(&mut reader).ok()?;
    let end = usize::try_from((reader.position() + header.length).ok()?).ok()?;
    der.get(start..end)
}

fn seconds(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn text(value: &der::asn1::Any) -> Option<String> {
    if let Ok(text) = value.decode_as::<Utf8StringRef<'_>>() {
        return Some(text.as_str().to_owned());
    }
    if let Ok(text) = value.decode_as::<PrintableStringRef<'_>>() {
        return Some(text.as_str().to_owned());
    }
    if let Ok(text) = value.decode_as::<Ia5StringRef<'_>>() {
        return Some(text.as_str().to_owned());
    }
    value
        .decode_as::<TeletexStringRef<'_>>()
        .ok()
        .map(|text| text.as_str().to_owned())
}

pub(crate) fn hex_upper(bytes: &[u8]) -> String {
    bytes
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 0x0F])
        .filter_map(|nibble| char::from_digit(u32::from(nibble), 16))
        .map(|digit| digit.to_ascii_uppercase())
        .collect()
}

fn malformed(error: impl std::fmt::Display) -> CryptoError {
    CryptoError::Malformed(error.to_string())
}

/// What a certificate is wanted for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Usage {
    Sign,
    Encrypt,
}

/// Whether the kind of `key`, the one of `cert`, and the certificate's key
/// usage extension (when present) allow `usage`: `digitalSignature` or
/// `nonRepudiation` to sign; to encrypt `keyEncipherment` for an RSA key and
/// `keyAgreement` for an elliptic curve key (RFC 5480 section 3). An Ed25519
/// key only signs.
pub(crate) fn allows(cert: &Cert, key: &PublicKey, usage: Usage) -> bool {
    if usage == Usage::Encrypt && matches!(key, PublicKey::Ed25519(_)) {
        return false;
    }
    let Ok(Some((_, key_usage))) = cert.parsed.tbs_certificate.get::<KeyUsage>() else {
        return true;
    };
    match (usage, key) {
        (Usage::Sign, _) => key_usage.digital_signature() || key_usage.non_repudiation(),
        (Usage::Encrypt, PublicKey::Rsa(_)) => key_usage.key_encipherment(),
        (Usage::Encrypt, _) => key_usage.key_agreement(),
    }
}

/// Whether `cert` may be used for `usage` at `now`: inside its validity
/// period, its key type one this build uses, and [allowed](allows) for it.
pub(crate) fn check_usable(cert: &Cert, usage: Usage, now: i64) -> Result<(), CryptoError> {
    let summary = cert.summary();
    let name = format!("the certificate {} ({})", summary.name, summary.fingerprint);
    if summary.created > now {
        return Err(CryptoError::Unusable(format!("{name} is not valid yet")));
    }
    if summary.expires < now {
        return Err(CryptoError::Unusable(format!("{name} has expired")));
    }
    if !allows(cert, &cert.public_key()?, usage) {
        return Err(CryptoError::Unusable(format!(
            "{name} is not for {}",
            if usage == Usage::Sign {
                "signing"
            } else {
                "encryption"
            }
        )));
    }
    Ok(())
}

/// Splits concatenated DER certificates, the end-entity certificate first.
pub(crate) fn parse_chain(data: &[u8]) -> Result<Vec<Cert>, CryptoError> {
    let mut certs = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let mut reader = SliceReader::new(rest).map_err(malformed)?;
        let header = Header::decode(&mut reader).map_err(malformed)?;
        let total = (reader.position() + header.length).map_err(malformed)?;
        let total = usize::try_from(total).map_err(malformed)?;
        let (one, tail) = rest
            .split_at_checked(total)
            .ok_or_else(|| CryptoError::Malformed("a certificate is cut short".into()))?;
        certs.push(Cert::from_der(one)?);
        rest = tail;
    }
    if certs.is_empty() {
        return Err(CryptoError::Malformed("no certificate".into()));
    }
    Ok(certs)
}

/// The concatenated DER of a chain, as the engine stores it.
pub(crate) fn chain_der(chain: &[Cert]) -> Vec<u8> {
    chain
        .iter()
        .flat_map(|cert| cert.der.iter().copied())
        .collect()
}

/// The certificates of `pool` that issued `leaf`, then those that issued
/// them, up to a self-issued one.
pub(crate) fn chain_of(leaf: &Cert, pool: &[Cert]) -> Vec<Cert> {
    let mut chain: Vec<Cert> = Vec::new();
    let mut current = leaf;
    while chain.len() < CHAIN_LIMIT && !current.is_self_issued() {
        let issuer = &current.parsed.tbs_certificate.issuer;
        let next = pool.iter().find(|candidate| {
            &candidate.parsed.tbs_certificate.subject == issuer
                && candidate.der != leaf.der
                && !chain.iter().any(|known| known.der == candidate.der)
        });
        match next {
            Some(next) => {
                chain.push(next.clone());
                current = chain.last().unwrap_or(leaf);
            }
            None => break,
        }
    }
    chain
}

/// What the engine stores of a certificate and its chain.
pub(crate) fn material(chain: &[Cert], secret: Option<String>) -> Result<KeyMaterial, CryptoError> {
    let leaf = chain
        .first()
        .ok_or_else(|| CryptoError::Malformed("no certificate".into()))?;
    let summary = leaf.summary();
    Ok(KeyMaterial {
        scheme: CryptoScheme::Smime,
        fingerprint: summary.fingerprint,
        addresses: summary.addresses,
        names: vec![summary.name],
        created: summary.created,
        expires: Some(summary.expires),
        revoked: false,
        public: chain_der(chain),
        secret,
    })
}

// ---------------------------------------------------------------------
// PEM
// ---------------------------------------------------------------------

/// One `-----BEGIN ...-----` block.
struct PemBlock {
    label: String,
    der: Vec<u8>,
    /// A legacy `Proc-Type: 4,ENCRYPTED` block.
    legacy_encrypted: bool,
}

fn pem_blocks(text: &str) -> Result<Vec<PemBlock>, CryptoError> {
    let mut blocks = Vec::new();
    let mut current: Option<(String, String, bool)> = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(label) = line
            .strip_prefix("-----BEGIN ")
            .and_then(|rest| rest.strip_suffix("-----"))
        {
            current = Some((label.to_owned(), String::new(), false));
        } else if line.starts_with("-----END ") {
            if let Some((label, body, legacy_encrypted)) = current.take() {
                let der = STANDARD.decode(body.as_bytes()).map_err(|error| {
                    CryptoError::Malformed(format!("the PEM block {label}: {error}"))
                })?;
                blocks.push(PemBlock {
                    label,
                    der,
                    legacy_encrypted,
                });
            }
        } else if let Some((_, body, legacy_encrypted)) = current.as_mut() {
            if line.contains(':') {
                *legacy_encrypted |= line.contains("ENCRYPTED");
            } else {
                body.push_str(line);
            }
        }
    }
    Ok(blocks)
}

/// PEM text of `der` under `label`.
pub(crate) fn pem(label: &str, der: &[u8]) -> String {
    let encoded = STANDARD.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    let mut rest = encoded.as_str();
    while !rest.is_empty() {
        let (line, tail) = rest.split_at_checked(64).unwrap_or((rest, ""));
        out.push_str(line);
        out.push('\n');
        rest = tail;
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

/// The stored form of a private key: PEM PKCS #8.
pub(crate) fn secret_pem(key: &PrivateKey) -> Result<String, CryptoError> {
    Ok(pem("PRIVATE KEY", &key.to_pkcs8()?))
}

/// A private key from its stored form.
pub(crate) fn parse_private(stored: &str) -> Result<PrivateKey, CryptoError> {
    let blocks = pem_blocks(stored)?;
    let block = blocks
        .iter()
        .find(|block| block.label == "PRIVATE KEY")
        .ok_or_else(|| CryptoError::Malformed("no PRIVATE KEY block".into()))?;
    PrivateKey::from_pkcs8(&block.der)
}

/// A private key from its sealed form, a PEM `ENCRYPTED PRIVATE KEY`.
pub(crate) fn parse_sealed(stored: &str, passphrase: &str) -> Result<PrivateKey, CryptoError> {
    let blocks = pem_blocks(stored)?;
    let block = blocks
        .iter()
        .find(|block| block.label == "ENCRYPTED PRIVATE KEY")
        .ok_or_else(|| CryptoError::Malformed("no ENCRYPTED PRIVATE KEY block".into()))?;
    decrypt_private(&block.der, passphrase)
}

fn decrypt_private(der: &[u8], passphrase: &str) -> Result<PrivateKey, CryptoError> {
    let decrypted = EncryptedPrivateKeyInfo::from_der(der)
        .map_err(malformed)?
        .decrypt(passphrase.as_bytes())
        .map_err(|_| CryptoError::WrongPassphrase)?;
    // A wrong passphrase that happens to produce valid padding still fails
    // to parse as a key.
    PrivateKey::from_pkcs8(decrypted.as_bytes()).map_err(|_| CryptoError::WrongPassphrase)
}

/// The PEM of a stored chain, for sharing.
pub(crate) fn export(public: &[u8]) -> Result<String, CryptoError> {
    let mut out = String::new();
    for cert in parse_chain(public)? {
        out.push_str(&pem("CERTIFICATE", &cert.der));
    }
    Ok(out)
}

// ---------------------------------------------------------------------
// Import
// ---------------------------------------------------------------------

/// Certificates and private keys found in one file.
#[derive(Default)]
struct Bundle {
    certs: Vec<Cert>,
    keys: Vec<PrivateKey>,
}

impl Bundle {
    fn add_cert(&mut self, cert: Cert) {
        if !self.certs.iter().any(|known| known.der == cert.der) {
            self.certs.push(cert);
        }
    }
}

/// Reads certificates and keys from PEM, DER or PKCS #12 and returns one
/// entry per end-entity certificate, with its chain and, when the bundle
/// holds it, its private key.
pub(crate) fn import(
    data: &[u8],
    passphrase: Option<&str>,
) -> Result<Vec<KeyMaterial>, CryptoError> {
    let bundle = if data.trim_ascii_start().starts_with(b"-----") {
        read_pem(data, passphrase)?
    } else if let Some(certs) = parse_chain(data).ok().or_else(|| pkcs7_certificates(data)) {
        Bundle {
            certs,
            keys: Vec::new(),
        }
    } else {
        read_pkcs12(data, passphrase)?
    };
    entries(bundle)
}

/// The certificates of a PKCS #7 (CMS `SignedData`) that carries no content,
/// the way a directory stores them (RFC 8551 section 3.7).
fn pkcs7_certificates(data: &[u8]) -> Option<Vec<Cert>> {
    let signed = super::signed::parse(data).ok()?;
    let certs = super::signed::embedded_certs(&signed);
    (!certs.is_empty()).then_some(certs)
}

/// Every certificate in a PEM or DER file, whatever it is (a private key
/// in the file is ignored).
pub(crate) fn certificates_in(data: &[u8]) -> Result<Vec<Cert>, CryptoError> {
    let certs = if data.trim_ascii_start().starts_with(b"-----") {
        read_pem(data, None)?.certs
    } else {
        match parse_chain(data) {
            Ok(certs) => certs,
            Err(error) => pkcs7_certificates(data).ok_or(error)?,
        }
    };
    if certs.is_empty() {
        return Err(CryptoError::Malformed("no certificate".into()));
    }
    Ok(certs)
}

fn read_pem(data: &[u8], passphrase: Option<&str>) -> Result<Bundle, CryptoError> {
    let text = std::str::from_utf8(data).map_err(malformed)?;
    let mut bundle = Bundle::default();
    for block in pem_blocks(text)? {
        if block.legacy_encrypted {
            return Err(CryptoError::Unsupported(
                "OpenSSL's legacy encrypted PEM keys; convert with `openssl pkcs8 -topk8`".into(),
            ));
        }
        match block.label.as_str() {
            "CERTIFICATE" | "X509 CERTIFICATE" => bundle.add_cert(Cert::from_der(&block.der)?),
            "PRIVATE KEY" => bundle.keys.push(PrivateKey::from_pkcs8(&block.der)?),
            "RSA PRIVATE KEY" | "EC PRIVATE KEY" => {
                bundle.keys.push(PrivateKey::from_legacy(&block.der)?);
            }
            "ENCRYPTED PRIVATE KEY" => {
                let passphrase = passphrase.ok_or(CryptoError::PassphraseRequired)?;
                bundle.keys.push(decrypt_private(&block.der, passphrase)?);
            }
            _ => {}
        }
    }
    Ok(bundle)
}

fn read_pkcs12(data: &[u8], passphrase: Option<&str>) -> Result<Bundle, CryptoError> {
    use p12_keystore::Pkcs12Archive;
    use p12_keystore::error::Error as P12Error;

    let archive =
        Pkcs12Archive::from_pkcs12(data, passphrase.unwrap_or("")).map_err(
            |error| match error {
                P12Error::MacError(_) if passphrase.is_none() => CryptoError::PassphraseRequired,
                P12Error::MacError(_) => CryptoError::WrongPassphrase,
                P12Error::UnsupportedEncryptionScheme | P12Error::UnsupportedMacAlgorithm => {
                    CryptoError::Unsupported(error.to_string())
                }
                P12Error::UnpadError | P12Error::Pkcs5Error(_) if passphrase.is_some() => {
                    CryptoError::WrongPassphrase
                }
                other => {
                    CryptoError::Malformed(format!("not a certificate or PKCS #12 file: {other}"))
                }
            },
        )?;
    let mut bundle = Bundle::default();
    for bag in &archive.certs {
        bundle.add_cert(Cert::from_der(bag.cert.as_der())?);
    }
    for bag in &archive.keys {
        bundle.keys.push(PrivateKey::from_pkcs8(bag.key.as_der())?);
    }
    Ok(bundle)
}

fn entries(bundle: Bundle) -> Result<Vec<KeyMaterial>, CryptoError> {
    let Bundle { certs, keys } = bundle;
    if certs.is_empty() {
        return Err(CryptoError::Malformed(if keys.is_empty() {
            "no certificate or private key".into()
        } else {
            "a private key without its certificate".into()
        }));
    }
    let mut leaves: Vec<&Cert> = certs.iter().filter(|cert| !cert.is_ca()).collect();
    if leaves.is_empty() {
        leaves = certs.iter().collect();
    }
    let mut secrets: Vec<Option<String>> = vec![None; leaves.len()];
    for key in &keys {
        let public = key.public();
        let slot = leaves
            .iter()
            .position(|leaf| leaf.public_key().is_ok_and(|candidate| candidate == public))
            .ok_or_else(|| CryptoError::Malformed("a private key matches no certificate".into()))?;
        if let Some(secret) = secrets.get_mut(slot) {
            *secret = Some(secret_pem(key)?);
        }
    }
    leaves
        .into_iter()
        .zip(secrets)
        .map(|(leaf, secret)| {
            let mut chain = vec![leaf.clone()];
            chain.extend(chain_of(leaf, &certs));
            material(&chain, secret)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pem_round_trips_and_wraps_at_64() {
        let der: Vec<u8> = (0..=200).collect();
        let text = pem("CERTIFICATE", &der);
        assert!(
            text.lines()
                .all(|line| line.len() <= 64 || line.starts_with("-----"))
        );
        let blocks = pem_blocks(&text).unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].label, "CERTIFICATE");
        assert_eq!(blocks[0].der, der);
    }

    #[test]
    fn legacy_encrypted_pem_is_recognised() {
        let text = "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,00\n\nAAAA\n-----END RSA PRIVATE KEY-----\n";
        let blocks = pem_blocks(text).unwrap();
        assert!(blocks[0].legacy_encrypted);
        assert!(matches!(
            read_pem(text.as_bytes(), None),
            Err(CryptoError::Unsupported(_))
        ));
    }

    #[test]
    fn hex_is_uppercase_and_padded() {
        assert_eq!(hex_upper(&[0, 15, 255]), "000FFF");
    }
}
