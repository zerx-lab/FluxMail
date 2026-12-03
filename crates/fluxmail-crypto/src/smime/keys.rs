//! The algorithms S/MIME uses: hashes, RSA and ECDSA keys with ECDH on the
//! same curves, and the object identifiers that name them in CMS and X.509.

use der::asn1::ObjectIdentifier;
use der::{Decode, Encode};
use ed25519_dalek::Verifier;
use fluxmail_engine::CryptoError;
use fluxmail_proto::KeyAlgorithm;
use p256::ecdsa::signature::hazmat::{PrehashSigner, PrehashVerifier, RandomizedPrehashSigner};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use pkcs8::{DecodePrivateKey, EncodePrivateKey, PrivateKeyInfo};
use rand::RngCore;
use rand::rngs::OsRng;
use rsa::pkcs1::RsaPssParams;
use rsa::pkcs8::DecodePublicKey;
use rsa::traits::PublicKeyParts;
use rsa::{Pkcs1v15Sign, Pss, RsaPrivateKey, RsaPublicKey};
use sha2::Digest;
use spki::{AlgorithmIdentifierOwned, SubjectPublicKeyInfoOwned};

// `p521::ecdsa` wraps the generic types without PKCS #8 or comparison, which
// the key types here need; the generic ones are what P-256 and P-384 are.
type P521Signing = ecdsa::SigningKey<p521::NistP521>;
type P521Verifying = ecdsa::VerifyingKey<p521::NistP521>;

pub(crate) const ID_DATA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.7.1");
pub(crate) const ID_SIGNED_DATA: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.7.2");
pub(crate) const ID_ENVELOPED_DATA: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.7.3");
pub(crate) const ID_AUTH_ENVELOPED_DATA: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.16.1.23");
pub(crate) const ID_CONTENT_TYPE: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.3");
pub(crate) const ID_MESSAGE_DIGEST: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.4");
pub(crate) const ID_SIGNING_TIME: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.5");
pub(crate) const ID_SMIME_CAPABILITIES: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.15");
pub(crate) const ID_EMAIL_ADDRESS: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.1");
pub(crate) const ID_COMMON_NAME: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.3");

pub(crate) const RSA_ENCRYPTION: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.1");
pub(crate) const RSAES_OAEP: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.7");
pub(crate) const EC_PUBLIC_KEY: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.10045.2.1");
pub(crate) const SECP256R1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.3.1.7");
pub(crate) const SECP384R1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.132.0.34");
pub(crate) const SECP521R1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.132.0.35");
pub(crate) const ED25519: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.101.112");
pub(crate) const RSASSA_PSS: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.10");
const MGF1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.8");
const ECDSA_WITH_SHA1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.1");
pub(crate) const ECDSA_WITH_SHA256: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.2");
pub(crate) const ECDSA_WITH_SHA384: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.3");
pub(crate) const ECDSA_WITH_SHA512: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.4");
/// `shaXWithRSAEncryption` and the hash each names.
const RSA_WITH_HASH: [(&str, Hash); 4] = [
    ("1.2.840.113549.1.1.5", Hash::Sha1),
    ("1.2.840.113549.1.1.11", Hash::Sha256),
    ("1.2.840.113549.1.1.12", Hash::Sha384),
    ("1.2.840.113549.1.1.13", Hash::Sha512),
];
/// Fixed iteration count of the PBKDF2 that protects a sealed private key
/// (OWASP's figure for HMAC-SHA-256).
const SEAL_ITERATIONS: u32 = 600_000;

pub(crate) const AES128_CBC: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.1.2");
pub(crate) const AES192_CBC: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.1.22");
pub(crate) const AES256_CBC: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.1.42");
pub(crate) const AES128_GCM: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.1.6");
pub(crate) const AES256_GCM: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.1.46");

/// The digest of a signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hash {
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

impl Hash {
    pub fn from_oid(oid: &ObjectIdentifier) -> Option<Self> {
        [Self::Sha1, Self::Sha256, Self::Sha384, Self::Sha512]
            .into_iter()
            .find(|digest| digest.oid() == *oid)
    }

    pub fn oid(self) -> ObjectIdentifier {
        match self {
            Self::Sha1 => ObjectIdentifier::new_unwrap("1.3.14.3.2.26"),
            Self::Sha256 => ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.1"),
            Self::Sha384 => ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.2"),
            Self::Sha512 => ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.3"),
        }
    }

    /// The `micalg` parameter of `multipart/signed` (RFC 8551 section 3.4.3.2).
    pub fn micalg(self) -> &'static str {
        match self {
            Self::Sha1 => "sha-1",
            Self::Sha256 => "sha-256",
            Self::Sha384 => "sha-384",
            Self::Sha512 => "sha-512",
        }
    }

    pub fn hash(self, data: &[u8]) -> Vec<u8> {
        match self {
            Self::Sha1 => sha1::Sha1::digest(data).to_vec(),
            Self::Sha256 => sha2::Sha256::digest(data).to_vec(),
            Self::Sha384 => sha2::Sha384::digest(data).to_vec(),
            Self::Sha512 => sha2::Sha512::digest(data).to_vec(),
        }
    }

    fn pss(self, salt: usize) -> Pss {
        match self {
            Self::Sha1 => Pss::new_with_salt::<sha1::Sha1>(salt),
            Self::Sha256 => Pss::new_with_salt::<sha2::Sha256>(salt),
            Self::Sha384 => Pss::new_with_salt::<sha2::Sha384>(salt),
            Self::Sha512 => Pss::new_with_salt::<sha2::Sha512>(salt),
        }
    }

    fn pkcs1v15(self) -> Pkcs1v15Sign {
        match self {
            Self::Sha1 => Pkcs1v15Sign::new::<sha1::Sha1>(),
            Self::Sha256 => Pkcs1v15Sign::new::<sha2::Sha256>(),
            Self::Sha384 => Pkcs1v15Sign::new::<sha2::Sha384>(),
            Self::Sha512 => Pkcs1v15Sign::new::<sha2::Sha512>(),
        }
    }
}

/// A public key a certificate can hold and this build can use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PublicKey {
    Rsa(RsaPublicKey),
    P256(p256::ecdsa::VerifyingKey),
    P384(p384::ecdsa::VerifyingKey),
    P521(P521Verifying),
    /// Signing only: CMS has no key agreement with Ed25519 (RFC 8419).
    Ed25519(ed25519_dalek::VerifyingKey),
}

/// How a signature is made over a message: what the `SignerInfo` (or a
/// certificate, CRL or OCSP response) names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Method {
    /// RSASSA-PKCS1-v1_5 over the digest.
    Pkcs1(Hash),
    /// RSASSA-PSS with MGF1 of the same digest (RFC 4056).
    Pss { hash: Hash, salt: usize },
    /// ECDSA over the digest, the signature a DER `ECDSA-Sig-Value`.
    Ecdsa(Hash),
    /// Pure Ed25519 (RFC 8419).
    Ed25519,
}

impl Method {
    /// What `algorithm` says; `digest` is the `SignerInfo`'s digest, which
    /// `rsaEncryption` and `id-ecPublicKey` leave to it. What this build
    /// does not check is [`CryptoError::Unsupported`], named.
    pub fn of(algorithm: &AlgorithmIdentifierOwned, digest: Hash) -> Result<Self, CryptoError> {
        let oid = algorithm.oid;
        let unsupported = |what: String| CryptoError::Unsupported(what);
        if oid == RSA_ENCRYPTION {
            return Ok(Self::Pkcs1(digest));
        }
        if let Some((_, hash)) = RSA_WITH_HASH
            .iter()
            .find(|(candidate, _)| ObjectIdentifier::new_unwrap(candidate) == oid)
        {
            return Ok(Self::Pkcs1(*hash));
        }
        if oid == EC_PUBLIC_KEY {
            return Ok(Self::Ecdsa(digest));
        }
        for (candidate, hash) in [
            (ECDSA_WITH_SHA1, Hash::Sha1),
            (ECDSA_WITH_SHA256, Hash::Sha256),
            (ECDSA_WITH_SHA384, Hash::Sha384),
            (ECDSA_WITH_SHA512, Hash::Sha512),
        ] {
            if oid == candidate {
                return Ok(Self::Ecdsa(hash));
            }
        }
        if oid == ED25519 {
            return Ok(Self::Ed25519);
        }
        if oid != RSASSA_PSS {
            return Err(unsupported(format!("signature algorithm {oid}")));
        }
        let params: RsaPssParams<'_> = match &algorithm.parameters {
            Some(parameters) => parameters.decode_as().map_err(malformed)?,
            None => RsaPssParams::default(),
        };
        let hash = Hash::from_oid(&params.hash.oid).ok_or_else(|| {
            unsupported(format!("RSASSA-PSS with the digest {}", params.hash.oid))
        })?;
        let mask_hash = params
            .mask_gen
            .parameters
            .as_ref()
            .and_then(|inner| Hash::from_oid(&inner.oid));
        if params.mask_gen.oid != MGF1 || mask_hash != Some(hash) {
            return Err(unsupported(
                "RSASSA-PSS with a mask generation function other than MGF1 over the same digest"
                    .into(),
            ));
        }
        Ok(Self::Pss {
            hash,
            salt: usize::from(params.salt_len),
        })
    }
}

/// Sender side of an ephemeral-static ECDH agreement: the fresh key's
/// public point and the secret it shares with the recipient.
pub(crate) struct Agreement {
    /// The curve both keys are on.
    pub curve: ObjectIdentifier,
    /// The ephemeral public key, SEC1 uncompressed (an `ECPoint`).
    pub point: Vec<u8>,
    /// The shared secret `Z`: the x coordinate of the shared point.
    pub secret: Vec<u8>,
}

impl PublicKey {
    pub fn from_spki(spki: &SubjectPublicKeyInfoOwned) -> Result<Self, CryptoError> {
        let unsupported = |what: &str| CryptoError::Unsupported(format!("{what} public keys"));
        let oid = spki.algorithm.oid;
        if oid == RSA_ENCRYPTION {
            let der = spki.to_der().map_err(malformed)?;
            return RsaPublicKey::from_public_key_der(&der)
                .map(Self::Rsa)
                .map_err(malformed);
        }
        if oid == ED25519 {
            let bytes: [u8; 32] = spki
                .subject_public_key
                .raw_bytes()
                .try_into()
                .map_err(|_| CryptoError::Malformed("an Ed25519 key is 32 bytes".into()))?;
            return ed25519_dalek::VerifyingKey::from_bytes(&bytes)
                .map(Self::Ed25519)
                .map_err(malformed);
        }
        if oid != EC_PUBLIC_KEY {
            return Err(unsupported(&oid.to_string()));
        }
        let curve = spki
            .algorithm
            .parameters
            .as_ref()
            .and_then(|parameters| parameters.decode_as::<ObjectIdentifier>().ok());
        let point = spki.subject_public_key.raw_bytes();
        match curve {
            Some(curve) if curve == SECP256R1 => p256::ecdsa::VerifyingKey::from_sec1_bytes(point)
                .map(Self::P256)
                .map_err(malformed),
            Some(curve) if curve == SECP384R1 => p384::ecdsa::VerifyingKey::from_sec1_bytes(point)
                .map(Self::P384)
                .map_err(malformed),
            Some(curve) if curve == SECP521R1 => P521Verifying::from_sec1_bytes(point)
                .map(Self::P521)
                .map_err(malformed),
            Some(curve) => Err(unsupported(&format!("elliptic curve {curve}"))),
            None => Err(unsupported("elliptic curve without a named curve")),
        }
    }

    /// Agrees a secret with this EC key using a fresh ephemeral key (RFC
    /// 5753 section 3.1.1). `None` for RSA.
    pub fn ecdh_ephemeral(&self) -> Option<Agreement> {
        match self {
            Self::Rsa(_) | Self::Ed25519(_) => None,
            Self::P256(key) => {
                let ephemeral = p256::ecdh::EphemeralSecret::random(&mut OsRng);
                let secret = ephemeral.diffie_hellman(&p256::PublicKey::from(key));
                Some(Agreement {
                    curve: SECP256R1,
                    point: ephemeral
                        .public_key()
                        .to_encoded_point(false)
                        .as_bytes()
                        .to_vec(),
                    secret: secret.raw_secret_bytes().to_vec(),
                })
            }
            Self::P384(key) => {
                let ephemeral = p384::ecdh::EphemeralSecret::random(&mut OsRng);
                let secret = ephemeral.diffie_hellman(&p384::PublicKey::from(key));
                Some(Agreement {
                    curve: SECP384R1,
                    point: ephemeral
                        .public_key()
                        .to_encoded_point(false)
                        .as_bytes()
                        .to_vec(),
                    secret: secret.raw_secret_bytes().to_vec(),
                })
            }
            Self::P521(key) => {
                let ephemeral = p521::ecdh::EphemeralSecret::random(&mut OsRng);
                let secret = ephemeral.diffie_hellman(&p521::PublicKey::from(key));
                Some(Agreement {
                    curve: SECP521R1,
                    point: ephemeral
                        .public_key()
                        .to_encoded_point(false)
                        .as_bytes()
                        .to_vec(),
                    secret: secret.raw_secret_bytes().to_vec(),
                })
            }
        }
    }

    /// Checks `signature` over `message` made by `method`. A key that the
    /// method does not fit (a PSS signature by an EC key) does not verify.
    pub fn verify(&self, method: Method, message: &[u8], signature: &[u8]) -> bool {
        match (self, method) {
            (Self::Rsa(key), Method::Pkcs1(digest)) => key
                .verify(digest.pkcs1v15(), &digest.hash(message), signature)
                .is_ok(),
            (Self::Rsa(key), Method::Pss { hash, salt }) => key
                .verify(hash.pss(salt), &hash.hash(message), signature)
                .is_ok(),
            (Self::P256(key), Method::Ecdsa(digest)) => p256::ecdsa::Signature::from_der(signature)
                .is_ok_and(|signature| {
                    key.verify_prehash(&digest.hash(message), &signature)
                        .is_ok()
                }),
            (Self::P384(key), Method::Ecdsa(digest)) => p384::ecdsa::Signature::from_der(signature)
                .is_ok_and(|signature| {
                    key.verify_prehash(&digest.hash(message), &signature)
                        .is_ok()
                }),
            (Self::P521(key), Method::Ecdsa(digest)) => p521::ecdsa::Signature::from_der(signature)
                .is_ok_and(|signature| {
                    key.verify_prehash(&digest.hash(message), &signature)
                        .is_ok()
                }),
            (Self::Ed25519(key), Method::Ed25519) => {
                ed25519_dalek::Signature::from_slice(signature)
                    .is_ok_and(|signature| key.verify(message, &signature).is_ok())
            }
            _ => false,
        }
    }
}

/// A private key, parsed from PKCS #8.
pub(crate) enum PrivateKey {
    Rsa(RsaPrivateKey),
    P256(p256::ecdsa::SigningKey),
    P384(p384::ecdsa::SigningKey),
    P521(P521Signing),
}

impl PrivateKey {
    /// From unencrypted PKCS #8 DER.
    pub fn from_pkcs8(der: &[u8]) -> Result<Self, CryptoError> {
        let info = PrivateKeyInfo::from_der(der).map_err(malformed)?;
        let oid = info.algorithm.oid;
        if oid == RSA_ENCRYPTION {
            return RsaPrivateKey::from_pkcs8_der(der)
                .map(Self::Rsa)
                .map_err(malformed);
        }
        if oid == ED25519 {
            return Err(CryptoError::Unsupported(
                "Ed25519 private keys (this build checks Ed25519 signatures, it does not make them)".into(),
            ));
        }
        if oid != EC_PUBLIC_KEY {
            return Err(CryptoError::Unsupported(format!("{oid} private keys")));
        }
        let curve = info
            .algorithm
            .parameters
            .and_then(|parameters| parameters.decode_as::<ObjectIdentifier>().ok());
        match curve {
            Some(curve) if curve == SECP256R1 => p256::ecdsa::SigningKey::from_pkcs8_der(der)
                .map(Self::P256)
                .map_err(malformed),
            Some(curve) if curve == SECP384R1 => p384::ecdsa::SigningKey::from_pkcs8_der(der)
                .map(Self::P384)
                .map_err(malformed),
            Some(curve) if curve == SECP521R1 => P521Signing::from_pkcs8_der(der)
                .map(Self::P521)
                .map_err(malformed),
            _ => Err(CryptoError::Unsupported(
                "private keys on elliptic curves other than P-256, P-384 and P-521".into(),
            )),
        }
    }

    /// From a PKCS #1 `RSAPrivateKey` or SEC1 `ECPrivateKey`, converted to
    /// what [`PrivateKey::to_pkcs8`] returns.
    pub fn from_legacy(der: &[u8]) -> Result<Self, CryptoError> {
        use rsa::pkcs1::DecodeRsaPrivateKey;
        if let Ok(key) = RsaPrivateKey::from_pkcs1_der(der) {
            return Ok(Self::Rsa(key));
        }
        if let Ok(key) = p256::SecretKey::from_sec1_der(der) {
            return Ok(Self::P256(p256::ecdsa::SigningKey::from(key)));
        }
        if let Ok(key) = p384::SecretKey::from_sec1_der(der) {
            return Ok(Self::P384(p384::ecdsa::SigningKey::from(key)));
        }
        p521::SecretKey::from_sec1_der(der)
            .map(|key| Self::P521(P521Signing::from(key)))
            .map_err(|_| CryptoError::Malformed("unreadable RSA or EC private key".into()))
    }

    pub fn to_pkcs8(&self) -> Result<Vec<u8>, CryptoError> {
        let document = match self {
            Self::Rsa(key) => key.to_pkcs8_der(),
            Self::P256(key) => key.to_pkcs8_der(),
            Self::P384(key) => key.to_pkcs8_der(),
            Self::P521(key) => key.to_pkcs8_der(),
        };
        document
            .map(|document| document.as_bytes().to_vec())
            .map_err(malformed)
    }

    pub fn public(&self) -> PublicKey {
        match self {
            Self::Rsa(key) => PublicKey::Rsa(key.to_public_key()),
            Self::P256(key) => PublicKey::P256(*key.verifying_key()),
            Self::P384(key) => PublicKey::P384(*key.verifying_key()),
            Self::P521(key) => PublicKey::P521(*key.verifying_key()),
        }
    }

    /// The digest this key signs with by default.
    pub fn digest(&self) -> Hash {
        match self {
            Self::P384(_) => Hash::Sha384,
            Self::P521(_) => Hash::Sha512,
            _ => Hash::Sha256,
        }
    }

    /// The `signatureAlgorithm` of a `SignerInfo` for this key and `digest`.
    pub fn signature_algorithm(&self, digest: Hash) -> AlgorithmIdentifierOwned {
        match self {
            // `rsaEncryption` is what every S/MIME client accepts (RFC 5754
            // section 3.2); the digest is named in `digestAlgorithm`.
            Self::Rsa(_) => AlgorithmIdentifierOwned {
                oid: RSA_ENCRYPTION,
                parameters: Some(der::asn1::Null.into()),
            },
            Self::P256(_) | Self::P384(_) | Self::P521(_) => AlgorithmIdentifierOwned {
                oid: match digest {
                    Hash::Sha384 => ECDSA_WITH_SHA384,
                    Hash::Sha512 => ECDSA_WITH_SHA512,
                    _ => ECDSA_WITH_SHA256,
                },
                parameters: None,
            },
        }
    }

    /// Signs `message` hashed with `digest`; for ECDSA the signature is DER.
    pub fn sign(&self, digest: Hash, message: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let hash = digest.hash(message);
        let failed = |error: &dyn std::fmt::Display| CryptoError::Failed(error.to_string());
        match self {
            Self::Rsa(key) => key
                .sign_with_rng(&mut OsRng, digest.pkcs1v15(), &hash)
                .map_err(|error| failed(&error)),
            Self::P256(key) => key
                .sign_prehash(&hash)
                .map(|signature: p256::ecdsa::Signature| signature.to_der().as_bytes().to_vec())
                .map_err(|error| failed(&error)),
            Self::P384(key) => key
                .sign_prehash(&hash)
                .map(|signature: p384::ecdsa::Signature| signature.to_der().as_bytes().to_vec())
                .map_err(|error| failed(&error)),
            // The generic ECDSA type has no RFC 6979 nonce for P-521 (it has
            // no default digest), so the curve crate's own signer is used,
            // with a random nonce.
            Self::P521(key) => p521::ecdsa::SigningKey::from(key.clone())
                .sign_prehash_with_rng(&mut OsRng, &hash)
                .map(|signature: p521::ecdsa::Signature| signature.to_der().as_bytes().to_vec())
                .map_err(|error| failed(&error)),
        }
    }

    /// Recipient side of ECDH: the secret this key shares with the sender's
    /// ephemeral `point` (SEC1). `None` for RSA, and when `point` is not a
    /// point of this key's curve.
    pub fn ecdh(&self, point: &[u8]) -> Option<Vec<u8>> {
        match self {
            Self::Rsa(_) => None,
            Self::P256(key) => {
                let peer = p256::PublicKey::from_sec1_bytes(point).ok()?;
                let secret = p256::ecdh::diffie_hellman(key.as_nonzero_scalar(), peer.as_affine());
                Some(secret.raw_secret_bytes().to_vec())
            }
            Self::P384(key) => {
                let peer = p384::PublicKey::from_sec1_bytes(point).ok()?;
                let secret = p384::ecdh::diffie_hellman(key.as_nonzero_scalar(), peer.as_affine());
                Some(secret.raw_secret_bytes().to_vec())
            }
            Self::P521(key) => {
                let peer = p521::PublicKey::from_sec1_bytes(point).ok()?;
                let secret = p521::ecdh::diffie_hellman(key.as_nonzero_scalar(), peer.as_affine());
                Some(secret.raw_secret_bytes().to_vec())
            }
        }
    }

    /// A new key of `algorithm`; a curve of OpenPGP's only is
    /// [`CryptoError::Unsupported`].
    pub fn generate(algorithm: KeyAlgorithm) -> Result<Self, CryptoError> {
        let failed = |error: &dyn std::fmt::Display| CryptoError::Failed(error.to_string());
        match algorithm {
            KeyAlgorithm::Rsa3072 => RsaPrivateKey::new(&mut OsRng, 3072)
                .map(Self::Rsa)
                .map_err(|error| failed(&error)),
            KeyAlgorithm::Rsa4096 => RsaPrivateKey::new(&mut OsRng, 4096)
                .map(Self::Rsa)
                .map_err(|error| failed(&error)),
            KeyAlgorithm::P256 => Ok(Self::P256(p256::ecdsa::SigningKey::random(&mut OsRng))),
            KeyAlgorithm::P384 => Ok(Self::P384(p384::ecdsa::SigningKey::random(&mut OsRng))),
            KeyAlgorithm::P521 => Ok(Self::P521(P521Signing::random(&mut OsRng))),
            KeyAlgorithm::Curve25519 => Err(CryptoError::Unsupported(
                "S/MIME keys on Curve25519: S/MIME encrypts with RSA, P-256, P-384 or P-521".into(),
            )),
        }
    }

    /// The DER `SubjectPublicKeyInfo` of the public key.
    pub fn spki_der(&self) -> Result<Vec<u8>, CryptoError> {
        use spki::EncodePublicKey;
        let document = match self {
            Self::Rsa(key) => key.to_public_key().to_public_key_der(),
            Self::P256(key) => key.verifying_key().to_public_key_der(),
            Self::P384(key) => key.verifying_key().to_public_key_der(),
            Self::P521(key) => key.verifying_key().to_public_key_der(),
        };
        document
            .map(|document| document.as_bytes().to_vec())
            .map_err(malformed)
    }

    /// An `EncryptedPrivateKeyInfo` (PBES2: PBKDF2-HMAC-SHA-256, AES-256-CBC)
    /// of the key, DER.
    pub fn seal(&self, passphrase: &str) -> Result<Vec<u8>, CryptoError> {
        let der = self.to_pkcs8()?;
        let info = PrivateKeyInfo::from_der(&der).map_err(malformed)?;
        let mut salt = [0u8; 16];
        let mut iv = [0u8; 16];
        OsRng.fill_bytes(&mut salt);
        OsRng.fill_bytes(&mut iv);
        let parameters =
            pkcs8::pkcs5::pbes2::Parameters::pbkdf2_sha256_aes256cbc(SEAL_ITERATIONS, &salt, &iv)
                .map_err(|error| CryptoError::Failed(error.to_string()))?;
        info.encrypt_with_params(parameters, passphrase.as_bytes())
            .map(|document| document.as_bytes().to_vec())
            .map_err(|error| CryptoError::Failed(error.to_string()))
    }

    /// Opens an RSA key transport (PKCS #1 v1.5 or OAEP).
    pub fn rsa(&self) -> Option<&RsaPrivateKey> {
        match self {
            Self::Rsa(key) => Some(key),
            _ => None,
        }
    }
}

/// The size of an RSA key in bits.
pub(crate) fn rsa_bits(key: &RsaPublicKey) -> usize {
    key.n().bits()
}

fn malformed(error: impl std::fmt::Display) -> CryptoError {
    CryptoError::Malformed(error.to_string())
}
