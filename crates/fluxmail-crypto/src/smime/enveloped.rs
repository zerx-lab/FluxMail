//! CMS `EnvelopedData` and `AuthEnvelopedData` (RFC 5652 section 6, RFC
//! 5083) as S/MIME uses them.
//!
//! Sending: AES-256-CBC for the content, and per recipient what suits the
//! certificate: RSA PKCS #1 v1.5 key transport, which every S/MIME client
//! reads, or ephemeral-static ECDH key agreement for P-256 and P-384
//! certificates (see [`agree`]). AES-GCM `AuthEnvelopedData` is what RFC 8551
//! prefers, but Outlook and many older clients cannot open it; mail that
//! cannot be read is worse than mail encrypted with the older, still sound,
//! CBC construction. Receiving also opens `AuthEnvelopedData` with
//! AES-128-GCM and AES-256-GCM, and RSA-OAEP key transport.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes128Gcm, Aes256Gcm};
use cbc::cipher::block_padding::Pkcs7;
use cbc::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use cms::cert::IssuerAndSerialNumber;
use cms::content_info::{CmsVersion, ContentInfo};
use cms::enveloped_data::{
    EncryptedContentInfo, KeyTransRecipientInfo, OriginatorInfo, RecipientIdentifier,
};
use der::asn1::{Any, OctetString, SetOfVec};
use der::{Decode, Encode, Sequence};
use fluxmail_engine::CryptoError;
use rand::RngCore;
use rand::rngs::OsRng;
use rsa::pkcs1::RsaOaepParams;
use rsa::{Oaep, Pkcs1v15Encrypt, RsaPrivateKey, RsaPublicKey};
use spki::AlgorithmIdentifierOwned;
use x509_cert::attr::Attributes;

use super::agree;
use super::cert::Cert;
use super::keys::{
    AES128_CBC, AES128_GCM, AES192_CBC, AES256_CBC, AES256_GCM, Hash, ID_AUTH_ENVELOPED_DATA,
    ID_DATA, ID_ENVELOPED_DATA, PrivateKey, PublicKey, RSA_ENCRYPTION, RSAES_OAEP,
};
use super::recipient::{EnvelopedData, RecipientInfo};

/// `AuthEnvelopedData` (RFC 5083 section 2.1); the `cms` crate does not
/// define it.
#[derive(Clone, Debug, Eq, PartialEq, Sequence)]
struct AuthEnvelopedData {
    version: CmsVersion,
    #[asn1(
        context_specific = "0",
        tag_mode = "IMPLICIT",
        constructed = "true",
        optional = "true"
    )]
    originator_info: Option<OriginatorInfo>,
    recip_infos: SetOfVec<RecipientInfo>,
    auth_encrypted_content: EncryptedContentInfo,
    #[asn1(
        context_specific = "1",
        tag_mode = "IMPLICIT",
        constructed = "true",
        optional = "true"
    )]
    auth_attrs: Option<Attributes>,
    mac: OctetString,
    #[asn1(
        context_specific = "2",
        tag_mode = "IMPLICIT",
        constructed = "true",
        optional = "true"
    )]
    unauth_attrs: Option<Attributes>,
}

/// `GCMParameters` (RFC 5084 section 3.2).
#[derive(Clone, Debug, Eq, PartialEq, Sequence)]
struct GcmParameters {
    nonce: OctetString,
    #[asn1(default = "default_icv_len")]
    icv_len: u8,
}

fn default_icv_len() -> u8 {
    12
}

/// An own certificate and its private key: what opens a message.
pub(crate) struct Recipient {
    pub cert: Cert,
    pub key: PrivateKey,
}

fn malformed(error: impl std::fmt::Display) -> CryptoError {
    CryptoError::Malformed(error.to_string())
}

fn failed(error: impl std::fmt::Display) -> CryptoError {
    CryptoError::Failed(error.to_string())
}

/// RSA keys below this size do not protect a content key.
const MIN_RSA_BITS: usize = 2048;

/// Encrypts `content` to every certificate in `recipients`.
pub(crate) fn encrypt(content: &[u8], recipients: &[&Cert]) -> Result<Vec<u8>, CryptoError> {
    let mut rng = OsRng;
    let mut key = [0u8; 32];
    let mut iv = [0u8; 16];
    rng.fill_bytes(&mut key);
    rng.fill_bytes(&mut iv);
    let encrypted = cbc::Encryptor::<aes::Aes256>::new(&key.into(), &iv.into())
        .encrypt_padded_vec_mut::<Pkcs7>(content);

    let mut infos = Vec::with_capacity(recipients.len());
    for cert in recipients {
        infos.push(match cert.public_key()? {
            PublicKey::Rsa(public) => transport(&mut rng, cert, &public, &key)?,
            public => agree::wrap(cert, &public, &key)?,
        });
    }
    // RFC 5652 section 6.1: version 2 once a recipient is not a version 0
    // key transport.
    let version = if infos
        .iter()
        .any(|info| matches!(info, RecipientInfo::Kari(_)))
    {
        CmsVersion::V2
    } else {
        CmsVersion::V0
    };
    let iv_parameter =
        Any::encode_from(&OctetString::new(iv.to_vec()).map_err(failed)?).map_err(failed)?;
    let data = EnvelopedData {
        version,
        originator_info: None,
        recip_infos: SetOfVec::try_from(infos).map_err(failed)?,
        encrypted_content: EncryptedContentInfo {
            content_type: ID_DATA,
            content_enc_alg: AlgorithmIdentifierOwned {
                oid: AES256_CBC,
                parameters: Some(iv_parameter),
            },
            encrypted_content: Some(OctetString::new(encrypted).map_err(failed)?),
        },
        unprotected_attrs: None,
    };
    ContentInfo {
        content_type: ID_ENVELOPED_DATA,
        content: Any::encode_from(&data).map_err(failed)?,
    }
    .to_der()
    .map_err(failed)
}

/// An RSA PKCS #1 v1.5 key transport of `key` to `cert`.
fn transport(
    rng: &mut OsRng,
    cert: &Cert,
    public: &RsaPublicKey,
    key: &[u8],
) -> Result<RecipientInfo, CryptoError> {
    if super::keys::rsa_bits(public) < MIN_RSA_BITS {
        return Err(CryptoError::Unusable(format!(
            "the RSA key of certificate {} is shorter than {MIN_RSA_BITS} bits",
            cert.fingerprint()
        )));
    }
    let wrapped = public.encrypt(rng, Pkcs1v15Encrypt, key).map_err(failed)?;
    let tbs = &cert.parsed.tbs_certificate;
    Ok(RecipientInfo::Ktri(KeyTransRecipientInfo {
        version: CmsVersion::V0,
        rid: RecipientIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
            issuer: tbs.issuer.clone(),
            serial_number: tbs.serial_number.clone(),
        }),
        key_enc_alg: AlgorithmIdentifierOwned {
            oid: RSA_ENCRYPTION,
            parameters: Some(der::asn1::Null.into()),
        },
        enc_key: OctetString::new(wrapped).map_err(failed)?,
    }))
}

/// Opens an enveloped message with the first of `own` that a recipient
/// entry names and whose key unwraps the content key. `Ok(None)`: none
/// does, or the content cipher is not one this build knows.
pub(crate) fn decrypt(der: &[u8], own: &[Recipient]) -> Result<Option<Vec<u8>>, CryptoError> {
    let info = ContentInfo::from_der(der).map_err(malformed)?;
    if info.content_type == ID_ENVELOPED_DATA {
        let data = info
            .content
            .decode_as::<EnvelopedData>()
            .map_err(malformed)?;
        let content = &data.encrypted_content;
        let Some(key) = content_key(&data.recip_infos, own) else {
            return Ok(None);
        };
        let Some(ciphertext) = &content.encrypted_content else {
            return Err(CryptoError::Malformed(
                "the message has no encrypted content".into(),
            ));
        };
        return Ok(open_cbc(
            &content.content_enc_alg,
            &key,
            ciphertext.as_bytes(),
        ));
    }
    if info.content_type == ID_AUTH_ENVELOPED_DATA {
        let data = info
            .content
            .decode_as::<AuthEnvelopedData>()
            .map_err(malformed)?;
        let content = &data.auth_encrypted_content;
        let Some(key) = content_key(&data.recip_infos, own) else {
            return Ok(None);
        };
        let Some(ciphertext) = &content.encrypted_content else {
            return Err(CryptoError::Malformed(
                "the message has no encrypted content".into(),
            ));
        };
        let aad = match &data.auth_attrs {
            Some(attributes) => attributes.to_der().map_err(malformed)?,
            None => Vec::new(),
        };
        return Ok(open_gcm(
            &content.content_enc_alg,
            &key,
            ciphertext.as_bytes(),
            data.mac.as_bytes(),
            &aad,
        ));
    }
    Err(CryptoError::Malformed("not CMS enveloped data".into()))
}

/// The content-encryption key, unwrapped by an own key.
fn content_key(infos: &SetOfVec<RecipientInfo>, own: &[Recipient]) -> Option<Vec<u8>> {
    own.iter().find_map(|recipient| {
        infos.iter().find_map(|info| match info {
            RecipientInfo::Ktri(info) => transported(recipient, info),
            RecipientInfo::Kari(info) => agree::unwrap(info, &recipient.cert, &recipient.key),
            _ => None,
        })
    })
}

/// The content key from an RSA key transport entry that names `recipient`.
fn transported(recipient: &Recipient, info: &KeyTransRecipientInfo) -> Option<Vec<u8>> {
    let rsa = recipient.key.rsa()?;
    let named = match &info.rid {
        RecipientIdentifier::IssuerAndSerialNumber(id) => {
            recipient.cert.is_issued(&id.issuer, &id.serial_number)
        }
        RecipientIdentifier::SubjectKeyIdentifier(id) => {
            recipient.cert.key_identifier() == id.0.as_bytes()
        }
    };
    if !named {
        return None;
    }
    unwrap_key(rsa, &info.key_enc_alg, info.enc_key.as_bytes())
}

fn unwrap_key(
    key: &RsaPrivateKey,
    algorithm: &AlgorithmIdentifierOwned,
    wrapped: &[u8],
) -> Option<Vec<u8>> {
    if algorithm.oid == RSA_ENCRYPTION {
        return key.decrypt(Pkcs1v15Encrypt, wrapped).ok();
    }
    if algorithm.oid != RSAES_OAEP {
        return None;
    }
    let parameters = match &algorithm.parameters {
        Some(parameters) => parameters.decode_as::<RsaOaepParams<'_>>().ok()?,
        None => RsaOaepParams::default(),
    };
    // Only the usual shape: one hash for both the label hash and MGF1, and
    // the empty label.
    let hash = Hash::from_oid(&parameters.hash.oid)?;
    let mask = parameters.mask_gen.parameters.as_ref().map(|mask| mask.oid);
    if mask.is_some_and(|oid| oid != parameters.hash.oid) {
        return None;
    }
    let padding = match hash {
        Hash::Sha1 => Oaep::new::<sha1::Sha1>(),
        Hash::Sha256 => Oaep::new::<sha2::Sha256>(),
        Hash::Sha384 => Oaep::new::<sha2::Sha384>(),
        Hash::Sha512 => Oaep::new::<sha2::Sha512>(),
    };
    key.decrypt(padding, wrapped).ok()
}

fn parameter<'a, T: der::Choice<'a> + der::DecodeValue<'a>>(
    algorithm: &'a AlgorithmIdentifierOwned,
) -> Option<T> {
    algorithm.parameters.as_ref()?.decode_as::<T>().ok()
}

fn open_cbc(
    algorithm: &AlgorithmIdentifierOwned,
    key: &[u8],
    ciphertext: &[u8],
) -> Option<Vec<u8>> {
    let iv = parameter::<OctetString>(algorithm)?;
    let iv = iv.as_bytes();
    if algorithm.oid == AES128_CBC {
        cbc::Decryptor::<aes::Aes128>::new_from_slices(key, iv)
            .ok()?
            .decrypt_padded_vec_mut::<Pkcs7>(ciphertext)
            .ok()
    } else if algorithm.oid == AES192_CBC {
        cbc::Decryptor::<aes::Aes192>::new_from_slices(key, iv)
            .ok()?
            .decrypt_padded_vec_mut::<Pkcs7>(ciphertext)
            .ok()
    } else if algorithm.oid == AES256_CBC {
        cbc::Decryptor::<aes::Aes256>::new_from_slices(key, iv)
            .ok()?
            .decrypt_padded_vec_mut::<Pkcs7>(ciphertext)
            .ok()
    } else {
        None
    }
}

/// AES-GCM with the 16-byte tag RFC 8551 requires.
fn open_gcm(
    algorithm: &AlgorithmIdentifierOwned,
    key: &[u8],
    ciphertext: &[u8],
    tag: &[u8],
    aad: &[u8],
) -> Option<Vec<u8>> {
    let parameters = parameter::<GcmParameters>(algorithm)?;
    let nonce = parameters.nonce.as_bytes();
    if nonce.len() != 12 || parameters.icv_len != 16 || tag.len() != 16 {
        return None;
    }
    let mut message = Vec::with_capacity(ciphertext.len().saturating_add(tag.len()));
    message.extend_from_slice(ciphertext);
    message.extend_from_slice(tag);
    let payload = Payload { msg: &message, aad };
    let nonce = aes_gcm::Nonce::clone_from_slice(nonce);
    if algorithm.oid == AES128_GCM {
        Aes128Gcm::new_from_slice(key)
            .ok()?
            .decrypt(&nonce, payload)
            .ok()
    } else if algorithm.oid == AES256_GCM {
        Aes256Gcm::new_from_slice(key)
            .ok()?
            .decrypt(&nonce, payload)
            .ok()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gcm_parameters_default_the_tag_length_to_twelve() {
        // SEQUENCE { OCTET STRING (12 bytes) } without the INTEGER.
        let mut der = vec![0x30, 0x0E, 0x04, 0x0C];
        der.extend_from_slice(&[7; 12]);
        let parameters = GcmParameters::from_der(&der).unwrap();
        assert_eq!(parameters.icv_len, 12);
        assert_eq!(parameters.nonce.as_bytes(), &[7; 12]);
    }

    #[test]
    fn unknown_content_ciphers_are_not_opened() {
        use der::asn1::ObjectIdentifier;
        let algorithm = AlgorithmIdentifierOwned {
            oid: ObjectIdentifier::new_unwrap("1.2.3.4"),
            parameters: Some(Any::encode_from(&OctetString::new(vec![0; 16]).unwrap()).unwrap()),
        };
        assert!(open_cbc(&algorithm, &[0; 32], &[0; 16]).is_none());
    }
}
