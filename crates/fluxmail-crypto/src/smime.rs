//! S/MIME 4.0 (RFC 8551) over the RustCrypto CMS and X.509 types.
//!
//! Signing is detached (`multipart/signed`, `application/pkcs7-signature`);
//! encrypting is `application/pkcs7-mime` enveloped data to RSA certificates
//! (key transport) and to P-256 and P-384 certificates (ECDH key agreement,
//! RFC 5753), and a message that is both is signed first, then enveloped.
//! Receiving also reads opaque signed data and AES-GCM authenticated
//! enveloped data.
//!
//! Certificate chains are not validated against a trust store: the engine
//! pins certificates per address, and a signature checked by a certificate it
//! holds for the sender is the only one reported as valid.

mod agree;
pub(crate) mod cert;
mod enveloped;
mod keys;
mod pair;
mod recipient;
mod signed;

use cms::content_info::ContentInfo;
use der::Decode;
use fluxmail_engine::{
    CryptoError, KeyLookup, KeyMaterial, KeyQuery, Protect, StoredKey, Unprotected,
};
use fluxmail_proto::{CryptoScheme, MessageSecurity, Signature, SignatureStatus};

use self::cert::{Cert, Usage, chain_of, check_usable, material, parse_chain, parse_private};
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
    // The sent copy stays readable to its sender: her certificate is a
    // recipient too, and must be able to receive like any other.
    if let Some(leaf) = signer.as_ref().and_then(|signer| signer.chain.first())
        && !recipients.is_empty()
        && !recipients.iter().any(|known| known.der == leaf.der)
    {
        recipients.push(leaf.clone());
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
            let data = signed::parse(&der)?;
            // What was signed, to the byte, or with the line endings or the
            // trailing blanks a relay changed put back.
            let mut candidates: Vec<Vec<u8>> = vec![(*content).to_vec()];
            for variant in [mime::crlf(content), mime::canonicalize(content)] {
                if !candidates.contains(&variant) {
                    candidates.push(variant);
                }
            }
            let candidates: Vec<&[u8]> = candidates.iter().map(Vec::as_slice).collect();
            let (signature, learned) = judge(&data, &candidates, sender, keys, now)?;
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
            let kind = ContentInfo::from_der(&der)
                .map_err(|error| CryptoError::Malformed(error.to_string()))?
                .content_type;
            if kind == ID_ENVELOPED_DATA || kind == ID_AUTH_ENVELOPED_DATA {
                return decrypt(&der, keys).map(Some);
            }
            if kind == ID_SIGNED_DATA {
                let data = signed::parse(&der)?;
                let Some(content) = signed::content(&data) else {
                    // Certificates only (RFC 8551 section 3.7): no message.
                    return Ok(None);
                };
                let (signature, learned) = judge(&data, &[&content], sender, keys, now)?;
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
    if chosen >= results.len() {
        return Ok((
            Signature {
                status: SignatureStatus::UnknownKey,
                signer: None,
                fingerprint: None,
                note: None,
            },
            None,
        ));
    }
    let result = results.swap_remove(chosen);
    let Signed::Checked {
        cert,
        check,
        signed_at,
    } = result
    else {
        return Ok((
            Signature {
                status: SignatureStatus::UnknownKey,
                signer: None,
                fingerprint: None,
                note: None,
            },
            None,
        ));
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
            let held_for_sender = held.iter().any(|known| known.der == cert.der);
            let when = signed_at.unwrap_or(now);
            let in_validity = summary.created <= when && when <= summary.expires;
            if held_for_sender && in_validity {
                SignatureStatus::Valid
            } else {
                SignatureStatus::Untrusted
            }
        }
    };
    let learned = if verified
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

pub(crate) use self::cert::{export, import};
pub(crate) use self::pair::{
    binding, export as export_secret, generate, request as certificate_request, seal, unseal,
};
