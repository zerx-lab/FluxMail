//! Key agreement recipients of CMS enveloped data: ephemeral-static ECDH on
//! P-256 and P-384, the ANSI X9.63 key derivation and AES key wrap (RFC 5753,
//! RFC 8418, RFC 3394).
//!
//! Sending writes one `KeyAgreeRecipientInfo` per recipient, each with its
//! own ephemeral key and random user keying material: P-256 recipients get
//! `dhSinglePass-stdDH-sha256kdf-scheme`, P-384 recipients `-sha384kdf-`,
//! both wrapping the content key with AES-256 (`id-aes256-wrap`). Receiving
//! reads every SHA-1, SHA-2 and AES-wrap variant of RFC 5753, the
//! `cofactorDH` schemes too: on these curves the cofactor is 1, so they
//! compute what `stdDH` does. Static-static agreement, where the sender is
//! named by certificate, is not supported.

use aes_kw::{KekAes128, KekAes192, KekAes256};
use cms::cert::IssuerAndSerialNumber;
use cms::content_info::CmsVersion;
use cms::enveloped_data::{OriginatorIdentifierOrKey, OriginatorPublicKey};
use der::asn1::{Any, BitString, ObjectIdentifier, OctetString};
use der::{Encode, Sequence};
use fluxmail_engine::CryptoError;
use rand::RngCore;
use rand::rngs::OsRng;
use sha2::Digest;
use spki::AlgorithmIdentifierOwned;

use super::cert::Cert;
use super::keys::{EC_PUBLIC_KEY, PrivateKey, PublicKey, SECP384R1, SECP521R1};
use super::recipient::{
    KeyAgreeRecipientIdentifier, KeyAgreeRecipientInfo, RecipientEncryptedKey, RecipientInfo,
};

const AES128_WRAP: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.1.5");
const AES192_WRAP: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.1.25");
const AES256_WRAP: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.1.45");

/// Bytes of user keying material in each recipient entry written.
const UKM_LEN: usize = 64;

/// The hash of a key derivation function, named by the agreement scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kdf {
    Sha1,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
}

impl Kdf {
    const ALL: [Self; 5] = [
        Self::Sha1,
        Self::Sha224,
        Self::Sha256,
        Self::Sha384,
        Self::Sha512,
    ];

    /// `dhSinglePass-stdDH-shaNkdf-scheme`.
    fn std_dh(self) -> ObjectIdentifier {
        ObjectIdentifier::new_unwrap(match self {
            Self::Sha1 => "1.3.133.16.840.63.0.2",
            Self::Sha224 => "1.3.132.1.11.0",
            Self::Sha256 => "1.3.132.1.11.1",
            Self::Sha384 => "1.3.132.1.11.2",
            Self::Sha512 => "1.3.132.1.11.3",
        })
    }

    /// `dhSinglePass-cofactorDH-shaNkdf-scheme`.
    fn cofactor_dh(self) -> ObjectIdentifier {
        ObjectIdentifier::new_unwrap(match self {
            Self::Sha1 => "1.3.133.16.840.63.0.3",
            Self::Sha224 => "1.3.132.1.14.0",
            Self::Sha256 => "1.3.132.1.14.1",
            Self::Sha384 => "1.3.132.1.14.2",
            Self::Sha512 => "1.3.132.1.14.3",
        })
    }

    fn from_scheme(oid: &ObjectIdentifier) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kdf| kdf.std_dh() == *oid || kdf.cofactor_dh() == *oid)
    }

    fn digest(self, parts: &[&[u8]]) -> Vec<u8> {
        match self {
            Self::Sha1 => digest_of::<sha1::Sha1>(parts),
            Self::Sha224 => digest_of::<sha2::Sha224>(parts),
            Self::Sha256 => digest_of::<sha2::Sha256>(parts),
            Self::Sha384 => digest_of::<sha2::Sha384>(parts),
            Self::Sha512 => digest_of::<sha2::Sha512>(parts),
        }
    }
}

fn digest_of<D: Digest>(parts: &[&[u8]]) -> Vec<u8> {
    let mut digest = D::new();
    for part in parts {
        digest.update(part);
    }
    digest.finalize().to_vec()
}

/// An AES key wrap algorithm (RFC 3394).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wrap {
    Aes128,
    Aes192,
    Aes256,
}

impl Wrap {
    fn from_oid(oid: &ObjectIdentifier) -> Option<Self> {
        [Self::Aes128, Self::Aes192, Self::Aes256]
            .into_iter()
            .find(|wrap| wrap.oid() == *oid)
    }

    fn oid(self) -> ObjectIdentifier {
        match self {
            Self::Aes128 => AES128_WRAP,
            Self::Aes192 => AES192_WRAP,
            Self::Aes256 => AES256_WRAP,
        }
    }

    /// The length of the key-encryption key, in bytes.
    fn key_len(self) -> usize {
        match self {
            Self::Aes128 => 16,
            Self::Aes192 => 24,
            Self::Aes256 => 32,
        }
    }

    fn wrap(self, kek: &[u8], key: &[u8]) -> Option<Vec<u8>> {
        match self {
            Self::Aes128 => KekAes128::try_from(kek).ok()?.wrap_vec(key).ok(),
            Self::Aes192 => KekAes192::try_from(kek).ok()?.wrap_vec(key).ok(),
            Self::Aes256 => KekAes256::try_from(kek).ok()?.wrap_vec(key).ok(),
        }
    }

    fn unwrap(self, kek: &[u8], wrapped: &[u8]) -> Option<Vec<u8>> {
        match self {
            Self::Aes128 => KekAes128::try_from(kek).ok()?.unwrap_vec(wrapped).ok(),
            Self::Aes192 => KekAes192::try_from(kek).ok()?.unwrap_vec(wrapped).ok(),
            Self::Aes256 => KekAes256::try_from(kek).ok()?.unwrap_vec(wrapped).ok(),
        }
    }
}

/// `ECC-CMS-SharedInfo` (RFC 5753 section 7.2): what the key derivation
/// binds the secret to.
#[derive(Clone, Debug, Eq, PartialEq, Sequence)]
struct SharedInfo {
    /// The key wrap algorithm, parameters as in the message.
    key_info: AlgorithmIdentifierOwned,
    #[asn1(context_specific = "0", tag_mode = "EXPLICIT", optional = "true")]
    entity_u_info: Option<OctetString>,
    /// The length of the key-encryption key in bits, as 32 bits big-endian.
    #[asn1(context_specific = "2", tag_mode = "EXPLICIT")]
    supp_pub_info: OctetString,
}

fn shared_info(
    wrap: &AlgorithmIdentifierOwned,
    ukm: Option<&OctetString>,
    key_len: usize,
) -> Option<Vec<u8>> {
    let bits = u32::try_from(key_len.checked_mul(8)?).ok()?;
    SharedInfo {
        key_info: wrap.clone(),
        entity_u_info: ukm.cloned(),
        supp_pub_info: OctetString::new(bits.to_be_bytes().to_vec()).ok()?,
    }
    .to_der()
    .ok()
}

/// The key-encryption key: `len` bytes of the ANSI X9.63 KDF (SEC 1 section
/// 3.6.1) over the shared secret and `shared_info`.
fn derive(kdf: Kdf, secret: &[u8], shared_info: &[u8], len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut counter = 1u32;
    while out.len() < len {
        out.extend_from_slice(&kdf.digest(&[secret, &counter.to_be_bytes(), shared_info]));
        counter = counter.saturating_add(1);
    }
    out.truncate(len);
    out
}

fn failed(error: impl std::fmt::Display) -> CryptoError {
    CryptoError::Failed(error.to_string())
}

/// A `KeyAgreeRecipientInfo` that hands `key` to the owner of `cert`,
/// whose key `public` is an elliptic curve key.
pub(crate) fn wrap(
    cert: &Cert,
    public: &PublicKey,
    key: &[u8],
) -> Result<RecipientInfo, CryptoError> {
    let agreement = public.ecdh_ephemeral().ok_or_else(|| {
        CryptoError::Unusable(format!(
            "the certificate {} holds no elliptic curve key",
            cert.fingerprint()
        ))
    })?;
    // The KDF digest grows with the curve (RFC 5753 section 7.2.1).
    let kdf = if agreement.curve == SECP521R1 {
        Kdf::Sha512
    } else if agreement.curve == SECP384R1 {
        Kdf::Sha384
    } else {
        Kdf::Sha256
    };
    let wrap = Wrap::Aes256;
    let wrap_algorithm = AlgorithmIdentifierOwned {
        oid: wrap.oid(),
        parameters: None,
    };
    let mut ukm = [0u8; UKM_LEN];
    OsRng.fill_bytes(&mut ukm);
    let ukm = OctetString::new(ukm.to_vec()).map_err(failed)?;
    let info = shared_info(&wrap_algorithm, Some(&ukm), wrap.key_len())
        .ok_or_else(|| failed("the key derivation input cannot be encoded"))?;
    let kek = derive(kdf, &agreement.secret, &info, wrap.key_len());
    let wrapped = wrap
        .wrap(&kek, key)
        .ok_or_else(|| failed("the content key cannot be wrapped"))?;

    let tbs = &cert.parsed.tbs_certificate;
    Ok(RecipientInfo::Kari(KeyAgreeRecipientInfo {
        version: CmsVersion::V3,
        originator: OriginatorIdentifierOrKey::OriginatorKey(OriginatorPublicKey {
            algorithm: AlgorithmIdentifierOwned {
                oid: EC_PUBLIC_KEY,
                parameters: Some(Any::encode_from(&agreement.curve).map_err(failed)?),
            },
            public_key: BitString::from_bytes(&agreement.point).map_err(failed)?,
        }),
        ukm: Some(ukm),
        key_enc_alg: AlgorithmIdentifierOwned {
            oid: kdf.std_dh(),
            parameters: Some(Any::encode_from(&wrap_algorithm).map_err(failed)?),
        },
        recipient_enc_keys: vec![RecipientEncryptedKey {
            rid: KeyAgreeRecipientIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
                issuer: tbs.issuer.clone(),
                serial_number: tbs.serial_number.clone(),
            }),
            enc_key: OctetString::new(wrapped).map_err(failed)?,
        }],
    }))
}

/// The content key in `info`, when one of its entries names `cert` and
/// `key` agrees on the secret that unwraps it.
pub(crate) fn unwrap(
    info: &KeyAgreeRecipientInfo,
    cert: &Cert,
    key: &PrivateKey,
) -> Option<Vec<u8>> {
    let OriginatorIdentifierOrKey::OriginatorKey(originator) = &info.originator else {
        return None;
    };
    let kdf = Kdf::from_scheme(&info.key_enc_alg.oid)?;
    let wrap_algorithm = info
        .key_enc_alg
        .parameters
        .as_ref()?
        .decode_as::<AlgorithmIdentifierOwned>()
        .ok()?;
    let wrap = Wrap::from_oid(&wrap_algorithm.oid)?;
    let shared = shared_info(&wrap_algorithm, info.ukm.as_ref(), wrap.key_len())?;
    let secret = key.ecdh(originator.public_key.raw_bytes())?;
    let kek = derive(kdf, &secret, &shared, wrap.key_len());
    info.recipient_enc_keys
        .iter()
        .filter(|entry| names(&entry.rid, cert))
        .find_map(|entry| wrap.unwrap(&kek, entry.enc_key.as_bytes()))
}

fn names(rid: &KeyAgreeRecipientIdentifier, cert: &Cert) -> bool {
    match rid {
        KeyAgreeRecipientIdentifier::IssuerAndSerialNumber(id) => {
            cert.is_issued(&id.issuer, &id.serial_number)
        }
        KeyAgreeRecipientIdentifier::RKeyId(id) => {
            cert.key_identifier() == id.subject_key_identifier.0.as_bytes()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values come from an independent X9.63 implementation (a few
    // lines of Python over hashlib); the OpenSSL fixtures check the whole
    // construction.
    #[test]
    fn the_x963_kdf_matches_an_independent_implementation() {
        let secret = hex_bytes("96c05619d56c328ab95fe84b18264b08725b85e33fd34f08");
        assert_eq!(
            derive(Kdf::Sha1, &secret, &[], 16),
            hex_bytes("00acefcdf40d167b2e0a7bcd464f3efb")
        );
        let info = hex_bytes("3015300b060960864801650304012da206040400000100");
        let secret: Vec<u8> = (0..48).collect();
        assert_eq!(
            derive(Kdf::Sha384, &secret, &info, 32),
            hex_bytes("d10b79dbb76e9ad9cf60b055c65a044bdd211d1d59e353cf3640e051e0c2508e")
        );
        assert_eq!(
            derive(Kdf::Sha256, &[7u8; 32], b"info", 48),
            hex_bytes(
                "4d63f9ea801341d6dbc816bcb1a801c43928e2523b717a179207ffef8a42c3c3\
                 fa9a32d62886d3077b3908a3ca0f3396"
            )
        );
    }

    #[test]
    fn shared_info_encodes_the_wrap_algorithm_and_the_key_length() {
        let wrap = AlgorithmIdentifierOwned {
            oid: AES256_WRAP,
            parameters: None,
        };
        let der = shared_info(&wrap, None, 32).unwrap();
        // SEQUENCE { SEQUENCE { OID aes256-wrap }, [2] { OCTET STRING 00 00 01 00 } }
        assert_eq!(
            der,
            hex_bytes("3015300b060960864801650304012da206040400000100")
        );
    }

    #[test]
    fn the_schemes_of_rfc_5753_name_their_hashes() {
        // x9-63-scheme is 1.3.133.16.840.63.0, secg-scheme 1.3.132.1.
        for (oid, kdf) in [
            ("1.3.133.16.840.63.0.2", Kdf::Sha1),
            ("1.3.132.1.11.0", Kdf::Sha224),
            ("1.3.132.1.11.1", Kdf::Sha256),
            ("1.3.132.1.11.2", Kdf::Sha384),
            ("1.3.132.1.11.3", Kdf::Sha512),
            ("1.3.133.16.840.63.0.3", Kdf::Sha1),
            ("1.3.132.1.14.0", Kdf::Sha224),
            ("1.3.132.1.14.1", Kdf::Sha256),
            ("1.3.132.1.14.2", Kdf::Sha384),
            ("1.3.132.1.14.3", Kdf::Sha512),
        ] {
            let oid = ObjectIdentifier::new_unwrap(oid);
            assert_eq!(Kdf::from_scheme(&oid), Some(kdf), "{oid}");
        }
        // mqvSinglePass-sha256kdf-scheme is not ECDH.
        assert_eq!(
            Kdf::from_scheme(&ObjectIdentifier::new_unwrap("1.3.132.1.15.1")),
            None
        );
    }

    fn hex_bytes(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(text.get(at..at + 2).unwrap(), 16).unwrap())
            .collect()
    }
}
