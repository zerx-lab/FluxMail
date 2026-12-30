//! S/MIME 4.0 (RFC 8551) over the RustCrypto CMS and X.509 types.
//!
//! Signing is detached (`multipart/signed`, `application/pkcs7-signature`);
//! encrypting is `application/pkcs7-mime` enveloped data to RSA certificates
//! (key transport) and to P-256 and P-384 certificates (ECDH key agreement,
//! RFC 5753), and a message that is both is signed first, then enveloped.
//! Receiving also reads opaque signed data and AES-GCM authenticated
//! enveloped data.
//!
//! A signature is valid when the signer's certificate chains to an authority
//! the person or the system trusts (`chain`), or when the person trusted
//! that very certificate for the sender's address, and no issuer on the way
//! revoked it (`revocation`). A certificate learned from a signature is kept
//! for encrypting but trusts nothing by being held.

mod agree;
mod ber;
pub(crate) mod cert;
mod chain;
mod enveloped;
mod keys;
mod pair;
mod recipient;
mod revocation;
mod roots;
mod signed;

use cms::content_info::ContentInfo;
use der::Decode;
use fluxmail_engine::{
    Authority, CertificateUsage, CryptoError, Fetch, KeyLookup, KeyMaterial, KeyQuery, Protect,
    Revocation, StoredKey, Unprotected,
};
use fluxmail_proto::{CertificateInfo, CryptoScheme, MessageSecurity, Signature, SignatureStatus};

use self::cert::{
    Cert, Usage, allows, certificates_in, chain_of, check_usable, material, parse_chain,
    parse_private,
};
use self::chain::{Anchor, Link, Validation};
use self::enveloped::Recipient;
use self::keys::{ID_AUTH_ENVELOPED_DATA, ID_ENVELOPED_DATA, ID_SIGNED_DATA};
use self::signed::{Check, Signed, Signer};
use crate::mime::{self, Entity};

fn load_signer(key: &StoredKey, now: i64) -> Result<Signer, CryptoError> {
    let Some(secret) = key.secret.as_deref() else {
        return Err(CryptoError::Unusable(
            "the signing certificate has no private key".into(),
        ));
    };
    let chain = parse_chain(&key.public)?;
    if let Some(leaf) = chain.first() {
        check_usable(leaf, Usage::Sign, now)?;
    }
    let signer = Signer {
        chain,
        key: parse_private(secret)?,
    };
    let matches = signer
        .chain
        .first()
        .and_then(|leaf| leaf.public_key().ok())
        .is_some_and(|public| public == signer.key.public());
    if !matches {
        return Err(CryptoError::Unusable(
            "the private key does not belong to the signing certificate".into(),
        ));
    }
    Ok(signer)
}

pub(crate) fn protect(request: &Protect<'_>, now: i64) -> Result<Vec<u8>, CryptoError> {
    if request.inline {
        return Err(CryptoError::Unsupported(
            "inline protection is an OpenPGP convention: S/MIME wraps the entity".into(),
        ));
    }
    if !request.hidden_to.is_empty() {
        return Err(CryptoError::Unsupported(
            "hiding a recipient: S/MIME names every certificate a message is encrypted to".into(),
        ));
    }
    let signer = request.sign.map(|key| load_signer(key, now)).transpose()?;
    let mut recipients: Vec<Cert> = Vec::new();
    for public in request.encrypt_to {
        let leaf = parse_chain(public)?
            .into_iter()
            .next()
            .ok_or_else(|| CryptoError::Malformed("no certificate".into()))?;
        if !recipients.iter().any(|known| known.der == leaf.der) {
            recipients.push(leaf);
        }
    }
    for recipient in &recipients {
        check_usable(recipient, Usage::Encrypt, now)?;
    }
    let entity = mime::canonicalize(request.entity);
    match (signer, recipients.is_empty()) {
        (None, true) => Err(CryptoError::Malformed(
            "nothing to do: neither signing nor encrypting".into(),
        )),
        (Some(signer), true) => sign(&entity, &signer, now, true),
        (signer, false) => {
            // Inside an envelope nothing rewrites the signed entity in
            // transit, so it may hold 8-bit text.
            let inner = match &signer {
                Some(signer) => sign(&entity, signer, now, false)?,
                None => entity,
            };
            let refs: Vec<&Cert> = recipients.iter().collect();
            let der = enveloped::encrypt(&inner, &refs)?;
            let mut out = b"Content-Type: application/pkcs7-mime; smime-type=enveloped-data;\r\n name=\"smime.p7m\"\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename=\"smime.p7m\"\r\nContent-Description: S/MIME Encrypted Message\r\n\r\n".to_vec();
            out.extend_from_slice(mime::base64_lines(&der).as_bytes());
            Ok(out)
        }
    }
}

/// The `multipart/signed` entity for `entity`.
fn sign(entity: &[u8], signer: &Signer, now: i64, clear: bool) -> Result<Vec<u8>, CryptoError> {
    if clear && mime::has_8bit(entity) {
        return Err(CryptoError::Malformed(
            "a signed entity must be 7-bit: encode it as quoted-printable or base64".into(),
        ));
    }
    let signature = signed::sign_detached(entity, signer, now)?;
    let encoded = mime::base64_lines(&signature.der);
    let boundary = mime::boundary(&[entity, encoded.as_bytes()]);
    let mut out = Vec::with_capacity(
        entity
            .len()
            .saturating_add(encoded.len())
            .saturating_add(700),
    );
    out.extend_from_slice(
        format!(
            "Content-Type: multipart/signed; protocol=\"application/pkcs7-signature\";\r\n micalg={}; boundary=\"{boundary}\"\r\n\r\n\
             This is a cryptographically signed message in MIME format.\r\n\
             --{boundary}\r\n",
            signature.micalg
        )
        .as_bytes(),
    );
    out.extend_from_slice(entity);
    out.extend_from_slice(
        format!(
            "\r\n--{boundary}\r\n\
             Content-Type: application/pkcs7-signature; name=\"smime.p7s\"\r\n\
             Content-Transfer-Encoding: base64\r\n\
             Content-Disposition: attachment; filename=\"smime.p7s\"\r\n\
             Content-Description: S/MIME Cryptographic Signature\r\n\r\n\
             {encoded}--{boundary}--\r\n"
        )
        .as_bytes(),
    );
    Ok(out)
}

// ---------------------------------------------------------------------
// Receiving
// ---------------------------------------------------------------------

pub(crate) fn unprotect(
    entity: &Entity<'_>,
    sender: Option<&str>,
    keys: &dyn KeyLookup,
    now: i64,
    cache: &Cache,
) -> Result<Option<Unprotected>, CryptoError> {
    let content_type = entity.content_type();
    match content_type.essence.as_str() {
        "multipart/signed" => {
            let protocol = content_type.param("protocol").map(str::to_ascii_lowercase);
            if !matches!(
                protocol.as_deref(),
                Some("application/pkcs7-signature" | "application/x-pkcs7-signature")
            ) {
                return Ok(None);
            }
            let Some(boundary) = content_type.param("boundary") else {
                return Ok(None);
            };
            let parts = mime::multipart_parts(entity.body, boundary);
            let (Some(content), Some(signature)) = (parts.first(), parts.get(1)) else {
                return Ok(None);
            };
            let signature = Entity::split(signature);
            let der = mime::decode_transfer(
                signature.body,
                signature.header("content-transfer-encoding").as_deref(),
            );
            let (signature, learned) = match signed::parse(&der) {
                Ok(data) => {
                    // What was signed, to the byte, or with the line endings
                    // or the trailing blanks a relay changed put back.
                    let mut candidates: Vec<Vec<u8>> = vec![(*content).to_vec()];
                    for variant in [mime::crlf(content), mime::canonicalize(content)] {
                        if !candidates.contains(&variant) {
                            candidates.push(variant);
                        }
                    }
                    let candidates: Vec<&[u8]> = candidates.iter().map(Vec::as_slice).collect();
                    judge(&data, &candidates, sender, keys, now, cache)?
                }
                // The content is there to read whatever became of its
                // signature.
                Err(error) => (
                    Signature {
                        status: SignatureStatus::Invalid,
                        signer: None,
                        fingerprint: None,
                        note: Some(format!("the signature is unreadable: {error}")),
                    },
                    None,
                ),
            };
            Ok(Some(Unprotected {
                security: MessageSecurity {
                    scheme: CryptoScheme::Smime,
                    encrypted: false,
                    decrypted: false,
                    signature: Some(signature),
                },
                entity: Some((*content).to_vec()),
                learned,
            }))
        }
        "application/pkcs7-mime" | "application/x-pkcs7-mime" => {
            let der = mime::decode_transfer(
                entity.body,
                entity.header("content-transfer-encoding").as_deref(),
            );
            let der = ber::to_der(&der)?;
            let kind = ContentInfo::from_der(&der)
                .map_err(|error| CryptoError::Malformed(error.to_string()))?
                .content_type;
            if kind == ID_ENVELOPED_DATA || kind == ID_AUTH_ENVELOPED_DATA {
                return decrypt(&der, keys).map(Some);
            }
            if kind == ID_SIGNED_DATA {
                let data = signed::decode(&der)?;
                let Some(content) = signed::content(&data) else {
                    // Certificates only (RFC 8551 section 3.7): no message.
                    return Ok(None);
                };
                let (signature, learned) = judge(&data, &[&content], sender, keys, now, cache)?;
                return Ok(Some(Unprotected {
                    security: MessageSecurity {
                        scheme: CryptoScheme::Smime,
                        encrypted: false,
                        decrypted: false,
                        signature: Some(signature),
                    },
                    entity: Some(content),
                    learned,
                }));
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

fn decrypt(der: &[u8], keys: &dyn KeyLookup) -> Result<Unprotected, CryptoError> {
    let mut own: Vec<Recipient> = Vec::new();
    for stored in keys.own(CryptoScheme::Smime)? {
        let Some(secret) = stored.secret.as_deref() else {
            continue;
        };
        let loaded =
            parse_chain(&stored.public).and_then(|chain| Ok((chain, parse_private(secret)?)));
        match loaded {
            Ok((chain, key)) => {
                if let Some(cert) = chain.into_iter().next() {
                    own.push(Recipient { cert, key });
                }
            }
            Err(error) => log::warn!("a stored S/MIME key is unreadable: {error}"),
        }
    }
    let plain = if own.is_empty() {
        None
    } else {
        enveloped::decrypt(der, &own)?
    };
    Ok(Unprotected {
        security: MessageSecurity {
            scheme: CryptoScheme::Smime,
            encrypted: true,
            decrypted: plain.is_some(),
            signature: None,
        },
        entity: plain,
        learned: None,
    })
}

/// The certificates the engine holds for the sender, each with its chain.
fn held_for(keys: &dyn KeyLookup, sender: Option<&str>) -> Result<Vec<Cert>, CryptoError> {
    let Some(sender) = sender else {
        return Ok(Vec::new());
    };
    let mut held = Vec::new();
    for stored in keys.find(
        CryptoScheme::Smime,
        KeyQuery::Address(&sender.to_lowercase()),
    )? {
        match parse_chain(&stored.public) {
            Ok(chain) => held.extend(chain),
            Err(error) => log::warn!("a stored S/MIME certificate is unreadable: {error}"),
        }
    }
    Ok(held)
}

/// The verdict on a signature, and the signer's certificate when the engine
/// should learn it.
fn judge(
    data: &cms::signed_data::SignedData,
    candidates: &[&[u8]],
    sender: Option<&str>,
    keys: &dyn KeyLookup,
    now: i64,
    cache: &Cache,
) -> Result<(Signature, Option<KeyMaterial>), CryptoError> {
    let held = held_for(keys, sender)?;
    let mut results = signed::verify(data, candidates, &held);
    // The first signer that checks decides; failing that, the first.
    let chosen = results
        .iter()
        .position(|result| {
            matches!(
                result,
                Signed::Checked {
                    check: Check::Verified,
                    ..
                }
            )
        })
        .unwrap_or(0);
    let unknown = || Signature {
        status: SignatureStatus::UnknownKey,
        signer: None,
        fingerprint: None,
        note: None,
    };
    if chosen >= results.len() {
        return Ok((unknown(), None));
    }
    let result = results.swap_remove(chosen);
    let Signed::Checked {
        cert,
        check,
        signed_at,
    } = result
    else {
        return Ok((unknown(), None));
    };
    let cert = *cert;
    let summary = cert.summary();
    let verified = check == Check::Verified;
    let mut note = None;
    let status = match check {
        Check::Failed => SignatureStatus::Invalid,
        Check::Unsupported(what) => {
            note = Some(what);
            SignatureStatus::Unsupported
        }
        Check::Verified => {
            let mut pool = signed::embedded_certs(data);
            pool.extend(held.iter().cloned());
            let signing = Signing {
                cert: &cert,
                pool: &pool,
                sender,
                // A signer's own claim of when it signed is believed only
                // for the past: a later one would let a certificate that
                // is not valid yet pass.
                at: signed_at.map_or(now, |claimed| claimed.min(now)),
                now,
            };
            let (status, why) = trust_in(&signing, keys, cache)?;
            note = why;
            status
        }
    };
    // Only a certificate for the sender is of use to write back to them.
    let learned = if verified
        && sender.is_some_and(|sender| {
            summary
                .addresses
                .iter()
                .any(|address| address.eq_ignore_ascii_case(sender))
        })
        && !held.iter().any(|known| known.der == cert.der)
        && keys
            .find(
                CryptoScheme::Smime,
                KeyQuery::Fingerprint(&summary.fingerprint),
            )?
            .is_empty()
    {
        let mut pool = signed::embedded_certs(data);
        pool.extend(held);
        let mut chain = vec![cert.clone()];
        chain.extend(chain_of(&cert, &pool));
        Some(material(&chain, None)?)
    } else {
        None
    };
    Ok((
        Signature {
            status,
            signer: Some(summary.name),
            fingerprint: Some(summary.fingerprint),
            note,
        },
        learned,
    ))
}

/// A signature that verified, and what decides whether to trust it.
struct Signing<'a> {
    cert: &'a Cert,
    /// What may stand between the signer's certificate and an authority:
    /// the message's certificates and the engine's.
    pool: &'a [Cert],
    sender: Option<&'a str>,
    /// When the signer says it signed, or now.
    at: i64,
    now: i64,
}

/// Why a certificate is trusted for an address, or that it is not.
enum Trust {
    /// The person trusted that very certificate for the address.
    Person,
    /// It chains to an authority through these; none was asked whether it
    /// revoked the one below.
    Authority(Vec<Link>),
    /// Nothing vouches for it: why.
    Nobody(String),
}

/// Whether `cert` is trusted for `address` (lowercase) at `at`. `pool` holds
/// what may stand between it and an authority. Revocation is not asked for.
fn trust_of(
    cert: &Cert,
    pool: &[Cert],
    address: &str,
    at: i64,
    keys: &dyn KeyLookup,
    cache: &Cache,
    now: i64,
) -> Result<Trust, CryptoError> {
    let trust = keys.trust()?;
    let fingerprint = cert.fingerprint();
    if trust.certificates.iter().any(|trusted| {
        trusted.fingerprint.eq_ignore_ascii_case(&fingerprint)
            && trusted.address.eq_ignore_ascii_case(address)
    }) {
        return Ok(Trust::Person);
    }
    let added = added_authorities(&trust.authorities);
    let validation = Validation {
        pool,
        anchors: [&added, roots::system()],
        at,
        address,
    };
    let mut allowance = Allowance {
        left: ISSUER_FETCHES,
        until: cache.clock.now().saturating_add(ISSUER_SECONDS),
    };
    let links = validation.chain(cert, &mut |cert| {
        issuers_of(cert, keys, cache, now, &mut allowance)
    });
    Ok(links.map_or_else(Trust::Nobody, Trust::Authority))
}

/// Whether the certificate at the head of `public` is trusted for `address`
/// now.
pub(crate) fn certificate_trusted(
    public: &[u8],
    address: &str,
    keys: &dyn KeyLookup,
    now: i64,
    cache: &Cache,
) -> Result<bool, CryptoError> {
    let chain = parse_chain(public)?;
    let (leaf, issuers) = chain
        .split_first()
        .ok_or_else(|| CryptoError::Malformed("no certificate".into()))?;
    let address = address.to_lowercase();
    Ok(
        match trust_of(leaf, issuers, &address, now, keys, cache, now)? {
            Trust::Person | Trust::Authority(_) => true,
            Trust::Nobody(why) => {
                // Without the address: it may be a `Bcc` recipient's.
                log::info!("a certificate held for an address is not trusted: {why}");
                false
            }
        },
    )
}

/// What the certificate at the head of `public` may be used for.
pub(crate) fn certificate_usage(public: &[u8]) -> Result<CertificateUsage, CryptoError> {
    let chain = parse_chain(public)?;
    let leaf = chain
        .first()
        .ok_or_else(|| CryptoError::Malformed("no certificate".into()))?;
    let key = match leaf.public_key() {
        Ok(key) => key,
        // A key of a kind this build does not use serves no purpose here.
        Err(CryptoError::Unsupported(_)) => return Ok(CertificateUsage::default()),
        Err(error) => return Err(error),
    };
    Ok(CertificateUsage {
        sign: allows(leaf, &key, Usage::Sign),
        encrypt: allows(leaf, &key, Usage::Encrypt),
    })
}

/// What a signature that verifies is worth, and why when it is not valid
/// (or what could not be checked when it is). Holding the certificate does
/// not trust it: it is valid when the person trusted that certificate for
/// the sender's address, or when it chains to an authority and no issuer
/// revoked it.
fn trust_in(
    signing: &Signing<'_>,
    keys: &dyn KeyLookup,
    cache: &Cache,
) -> Result<(SignatureStatus, Option<String>), CryptoError> {
    let Some(address) = signing.sender.map(str::to_lowercase) else {
        return Ok((
            SignatureStatus::Untrusted,
            Some("the message names no sender to check the certificate against".into()),
        ));
    };
    let now = signing.now;
    let links = match trust_of(
        signing.cert,
        signing.pool,
        &address,
        signing.at,
        keys,
        cache,
        now,
    )? {
        Trust::Person => {
            return Ok((
                SignatureStatus::Valid,
                Some(format!("you trust this certificate for {address}")),
            ));
        }
        Trust::Authority(links) => links,
        Trust::Nobody(reason) => return Ok((SignatureStatus::Untrusted, Some(reason))),
    };
    Ok(match revocation::check(&links, keys, cache, now) {
        Revocation::Good => (SignatureStatus::Valid, None),
        Revocation::Revoked(why) => (SignatureStatus::Revoked, Some(why)),
        Revocation::Unknown(why) => (SignatureStatus::Valid, Some(why)),
    })
}

/// The authorities a person added, from their DER; one that is unreadable
/// is skipped.
fn added_authorities(added: &[Vec<u8>]) -> Vec<Anchor> {
    added
        .iter()
        .filter_map(|der| match Cert::from_der(der) {
            Ok(cert) => Some(Anchor::from_cert(cert)),
            Err(error) => {
                log::warn!("a stored S/MIME authority is unreadable: {error}");
                None
            }
        })
        .collect()
}

/// How many places a certificate may name its issuer at that are tried.
const ISSUER_URLS: usize = 3;

/// How many certificates an answer is read for.
const ISSUERS_PER_ANSWER: usize = 8;

/// How often one search for a chain asks the network for an issuer, and for
/// how many seconds it goes on asking: the certificates come from strangers,
/// who may name any number of places.
const ISSUER_FETCHES: usize = 8;
const ISSUER_SECONDS: i64 = 30;

/// What one search for a chain may still ask of the network.
struct Allowance {
    left: usize,
    until: i64,
}

impl Allowance {
    /// Takes one request, when there is one left and time for it.
    fn take(&mut self, now: i64) -> bool {
        match self.left.checked_sub(1) {
            Some(left) if now < self.until => {
                self.left = left;
                true
            }
            _ => false,
        }
    }
}

/// The certificates a certificate says its issuer's is at (authority
/// information access), asked of the host's fetcher and kept for a day.
fn issuers_of(
    cert: &Cert,
    keys: &dyn KeyLookup,
    cache: &Cache,
    now: i64,
    allowance: &mut Allowance,
) -> Vec<Cert> {
    let mut found = Vec::new();
    for url in chain::issuer_urls(cert).into_iter().take(ISSUER_URLS) {
        let bytes = match cache.document(&url, now) {
            Some(bytes) => bytes,
            None if !allowance.take(cache.clock.now()) => continue,
            None => match keys.fetch(Fetch::Issuer { url: &url }) {
                Ok(bytes) => {
                    cache.remember_issuer(&url, bytes.clone(), now);
                    bytes
                }
                Err(error) => {
                    log::debug!("cannot fetch the issuer certificate at {url}: {error}");
                    cache.remember_failure(&url, now);
                    continue;
                }
            },
        };
        found.extend(issuer_certificates(&bytes));
        if !found.is_empty() {
            break;
        }
    }
    found
}

/// The certificates an issuer fetch returned: a certificate (DER or PEM),
/// several, or a PKCS #7 holding them (RFC 5280 section 4.2.2.1).
fn issuer_certificates(bytes: &[u8]) -> Vec<Cert> {
    let certs = certificates_in(bytes)
        .ok()
        .or_else(|| {
            signed::parse(bytes)
                .ok()
                .map(|data| signed::embedded_certs(&data))
        })
        .unwrap_or_default();
    certs.into_iter().take(ISSUERS_PER_ANSWER).collect()
}

/// The certificate authorities in `data`, as a person adds them: each a CA
/// certificate, or a self-issued one that is trusted as itself.
pub(crate) fn authorities(data: &[u8]) -> Result<Vec<Authority>, CryptoError> {
    let mut found = Vec::new();
    for cert in certificates_in(data)? {
        let summary = cert.summary();
        if !cert.is_ca() && !cert.is_self_issued() {
            return Err(CryptoError::Unusable(format!(
                "{} ({}) is not a certificate authority's certificate",
                summary.name, summary.fingerprint
            )));
        }
        let tbs = &cert.parsed.tbs_certificate;
        found.push(Authority {
            info: CertificateInfo {
                sha256: summary.fingerprint,
                subject: tbs.subject.to_string(),
                issuer: tbs.issuer.to_string(),
                not_before: summary.created,
                not_after: summary.expires,
                names: summary.addresses,
                public_key_sha256: None,
            },
            der: cert.der,
        });
    }
    Ok(found)
}

/// What the issuers say of the certificate at the head of `public` and of
/// the certificates that vouch for it.
pub(crate) fn certificate_revocation(
    public: &[u8],
    keys: &dyn KeyLookup,
    now: i64,
    cache: &Cache,
) -> Result<Revocation, CryptoError> {
    let chain = parse_chain(public)?;
    let added = added_authorities(&keys.trust()?.authorities);
    let (links, orphans) = chain::issuers(&chain, [&added, roots::system()]);
    let mut verdict = revocation::check(&links, keys, cache, now);
    let missing: Vec<String> = orphans
        .iter()
        .filter(|cert| revocation::has_source(cert))
        .map(|cert| format!("the issuer of {} is not known", cert.summary().name))
        .collect();
    if !missing.is_empty() {
        verdict = match verdict {
            Revocation::Good => Revocation::Unknown(missing.join("; ")),
            Revocation::Unknown(why) => {
                Revocation::Unknown(format!("{why}; {}", missing.join("; ")))
            }
            revoked @ Revocation::Revoked(_) => revoked,
        };
    }
    Ok(verdict)
}

pub(crate) use self::cert::{export, import};
pub(crate) use self::pair::{
    binding, export as export_secret, generate, request as certificate_request, seal, unseal,
};
pub(crate) use self::revocation::Cache;
