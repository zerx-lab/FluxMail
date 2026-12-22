//! CMS `SignedData` (RFC 5652 section 5) as S/MIME uses it: building a
//! detached signature and checking detached or opaque ones.

use std::time::Duration;

use cms::cert::{CertificateChoices, IssuerAndSerialNumber};
use cms::content_info::{CmsVersion, ContentInfo};
use cms::signed_data::{
    CertificateSet, EncapsulatedContentInfo, SignedData, SignerIdentifier, SignerInfo, SignerInfos,
};
use der::asn1::{Any, ObjectIdentifier, OctetString, SetOfVec, UtcTime};
use der::{Decode, Encode};
use fluxmail_engine::CryptoError;
use spki::AlgorithmIdentifierOwned;
use x509_cert::attr::Attribute;

use super::ber;
use super::cert::Cert;
use super::keys::{
    AES128_CBC, AES256_CBC, Hash, ID_CONTENT_TYPE, ID_DATA, ID_MESSAGE_DIGEST, ID_SIGNED_DATA,
    ID_SIGNING_TIME, ID_SMIME_CAPABILITIES, Method, PrivateKey,
};

/// The key that signs and the certificates that vouch for it.
pub(crate) struct Signer {
    /// The signer's certificate first, then its chain.
    pub chain: Vec<Cert>,
    pub key: PrivateKey,
}

/// A detached signature.
pub(crate) struct Signature {
    /// The DER of the `ContentInfo`.
    pub der: Vec<u8>,
    pub micalg: &'static str,
}

fn malformed(error: impl std::fmt::Display) -> CryptoError {
    CryptoError::Malformed(error.to_string())
}

fn failed(error: impl std::fmt::Display) -> CryptoError {
    CryptoError::Failed(error.to_string())
}

fn attribute<T: der::Tagged + der::EncodeValue>(
    oid: ObjectIdentifier,
    value: &T,
) -> Result<Attribute, CryptoError> {
    let value = Any::encode_from(value).map_err(failed)?;
    Ok(Attribute {
        oid,
        values: SetOfVec::try_from(vec![value]).map_err(failed)?,
    })
}

/// Signs `content`, which is neither embedded nor altered: the entity as it
/// goes into the first part of `multipart/signed`.
pub(crate) fn sign_detached(
    content: &[u8],
    signer: &Signer,
    now: i64,
) -> Result<Signature, CryptoError> {
    let leaf = signer
        .chain
        .first()
        .ok_or_else(|| CryptoError::Unusable("the signing certificate is missing".into()))?;
    let hash = signer.key.digest();
    let signing_time =
        UtcTime::from_unix_duration(Duration::from_secs(u64::try_from(now).map_err(failed)?))
            .map_err(|_| {
                CryptoError::Failed("the time is outside what a CMS signature can express".into())
            })?;
    let capabilities: Vec<AlgorithmIdentifierOwned> = [AES256_CBC, AES128_CBC]
        .into_iter()
        .map(|oid| AlgorithmIdentifierOwned {
            oid,
            parameters: None,
        })
        .collect();
    let digest = OctetString::new(hash.hash(content)).map_err(failed)?;
    let attributes = SetOfVec::try_from(vec![
        attribute(ID_CONTENT_TYPE, &ID_DATA)?,
        attribute(ID_SIGNING_TIME, &signing_time)?,
        attribute(ID_MESSAGE_DIGEST, &digest)?,
        attribute(ID_SMIME_CAPABILITIES, &capabilities)?,
    ])
    .map_err(failed)?;
    // The signature covers the attributes as a DER `SET OF`, not as the
    // implicitly tagged field they are sent in (RFC 5652 section 5.4).
    let to_sign = attributes.to_der().map_err(failed)?;
    let signature = signer.key.sign(hash, &to_sign)?;

    let digest_algorithm = AlgorithmIdentifierOwned {
        oid: hash.oid(),
        parameters: None,
    };
    let tbs = &leaf.parsed.tbs_certificate;
    let info = SignerInfo {
        version: CmsVersion::V1,
        sid: SignerIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
            issuer: tbs.issuer.clone(),
            serial_number: tbs.serial_number.clone(),
        }),
        digest_alg: digest_algorithm.clone(),
        signed_attrs: Some(attributes),
        signature_algorithm: signer.key.signature_algorithm(hash),
        signature: OctetString::new(signature).map_err(failed)?,
        unsigned_attrs: None,
    };
    let certificates = signer
        .chain
        .iter()
        .map(|cert| CertificateChoices::Certificate(cert.parsed.clone()))
        .collect::<Vec<_>>();
    let data = SignedData {
        version: CmsVersion::V1,
        digest_algorithms: SetOfVec::try_from(vec![digest_algorithm]).map_err(failed)?,
        encap_content_info: EncapsulatedContentInfo {
            econtent_type: ID_DATA,
            econtent: None,
        },
        certificates: Some(CertificateSet(
            SetOfVec::try_from(certificates).map_err(failed)?,
        )),
        crls: None,
        signer_infos: SignerInfos(SetOfVec::try_from(vec![info]).map_err(failed)?),
    };
    let info = ContentInfo {
        content_type: ID_SIGNED_DATA,
        content: Any::encode_from(&data).map_err(failed)?,
    };
    Ok(Signature {
        der: info.to_der().map_err(failed)?,
        micalg: hash.micalg(),
    })
}

/// Reads a `ContentInfo` holding `SignedData`, in BER.
pub(crate) fn parse(data: &[u8]) -> Result<SignedData, CryptoError> {
    decode(&ber::to_der(data)?)
}

/// [`parse`] for what is DER already.
pub(crate) fn decode(der: &[u8]) -> Result<SignedData, CryptoError> {
    let info = ContentInfo::from_der(der).map_err(malformed)?;
    if info.content_type != ID_SIGNED_DATA {
        return Err(CryptoError::Malformed("not CMS signed data".into()));
    }
    info.content.decode_as::<SignedData>().map_err(malformed)
}

/// The certificates the signature carries.
pub(crate) fn embedded_certs(data: &SignedData) -> Vec<Cert> {
    let Some(set) = &data.certificates else {
        return Vec::new();
    };
    set.0
        .iter()
        .filter_map(|choice| match choice {
            CertificateChoices::Certificate(cert) => Cert::from_parsed(cert.clone()).ok(),
            CertificateChoices::Other(_) => None,
        })
        .collect()
}

/// The content an opaque signature carries.
pub(crate) fn content(data: &SignedData) -> Option<Vec<u8>> {
    let any = data.encap_content_info.econtent.as_ref()?;
    any.decode_as::<OctetString>()
        .ok()
        .map(|octets| octets.as_bytes().to_vec())
}

/// What checking one signer found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Check {
    /// The signature is valid over the content.
    Verified,
    /// The content or the signature was changed.
    Failed,
    /// An algorithm or key type this build does not check: what it is.
    Unsupported(String),
}

/// One `SignerInfo` and what became of it.
pub(crate) enum Signed {
    /// Neither the signature nor the lookup holds the signer's certificate.
    NoCertificate,
    Checked {
        cert: Box<Cert>,
        check: Check,
        /// The `signingTime` attribute, seconds since the Unix epoch.
        signed_at: Option<i64>,
    },
}

fn names(info: &SignerInfo, cert: &Cert) -> bool {
    match &info.sid {
        SignerIdentifier::IssuerAndSerialNumber(id) => {
            cert.is_issued(&id.issuer, &id.serial_number)
        }
        SignerIdentifier::SubjectKeyIdentifier(id) => cert.key_identifier() == id.0.as_bytes(),
    }
}

/// Checks every signer. `candidates` are the bytes the signed content may
/// have been hashed as (a received entity differs from what was signed in
/// line endings at most); an opaque signature passes its own content.
/// `extra` are certificates to try besides the embedded ones.
pub(crate) fn verify(data: &SignedData, candidates: &[&[u8]], extra: &[Cert]) -> Vec<Signed> {
    let mut pool = embedded_certs(data);
    pool.extend(extra.iter().cloned());
    data.signer_infos
        .0
        .iter()
        .map(|info| match pool.iter().find(|cert| names(info, cert)) {
            Some(cert) => Signed::Checked {
                check: check(data, info, cert, candidates),
                cert: Box::new(cert.clone()),
                signed_at: signing_time(info),
            },
            None => Signed::NoCertificate,
        })
        .collect()
}

/// The time the signer claims to have signed at.
fn signing_time(info: &SignerInfo) -> Option<i64> {
    let attribute = info
        .signed_attrs
        .as_ref()?
        .iter()
        .find(|attribute| attribute.oid == ID_SIGNING_TIME)?;
    let value = attribute.values.iter().next()?;
    let duration = value
        .decode_as::<UtcTime>()
        .map(|time| time.to_unix_duration())
        .or_else(|_| {
            value
                .decode_as::<der::asn1::GeneralizedTime>()
                .map(|time| time.to_unix_duration())
        })
        .ok()?;
    i64::try_from(duration.as_secs()).ok()
}

fn check(data: &SignedData, info: &SignerInfo, cert: &Cert, candidates: &[&[u8]]) -> Check {
    let Some(hash) = Hash::from_oid(&info.digest_alg.oid) else {
        return Check::Unsupported(format!("digest algorithm {}", info.digest_alg.oid));
    };
    let method = match Method::of(&info.signature_algorithm, hash) {
        Ok(method) => method,
        Err(error) => return Check::Unsupported(unsupported_text(&error)),
    };
    let key = match cert.public_key() {
        Ok(key) => key,
        Err(CryptoError::Unsupported(what)) => return Check::Unsupported(what),
        Err(_) => return Check::Failed,
    };
    let signature = info.signature.as_bytes();
    let Some(attributes) = &info.signed_attrs else {
        // Without signed attributes the signature is over the content itself.
        return if candidates
            .iter()
            .any(|content| key.verify(method, content, signature))
        {
            Check::Verified
        } else {
            Check::Failed
        };
    };
    let find = |oid: ObjectIdentifier| attributes.iter().find(|attribute| attribute.oid == oid);
    let declared = find(ID_MESSAGE_DIGEST)
        .and_then(|attribute| attribute.values.iter().next())
        .and_then(|value| value.decode_as::<OctetString>().ok());
    let Some(declared) = declared else {
        return Check::Failed;
    };
    let content_type = find(ID_CONTENT_TYPE)
        .and_then(|attribute| attribute.values.iter().next())
        .and_then(|value| value.decode_as::<ObjectIdentifier>().ok());
    if content_type.is_some_and(|oid| oid != data.encap_content_info.econtent_type) {
        return Check::Failed;
    }
    let digest_matches = candidates
        .iter()
        .any(|content| hash.hash(content) == declared.as_bytes());
    // Signed is the DER of the attributes, however they were sent (RFC 5652
    // section 5.4): reading them sorted the set, writing them gives DER.
    let Ok(signed) = attributes.to_der() else {
        return Check::Failed;
    };
    if digest_matches && key.verify(method, &signed, signature) {
        Check::Verified
    } else {
        Check::Failed
    }
}

/// The reason of an [`CryptoError::Unsupported`], without its prefix.
fn unsupported_text(error: &CryptoError) -> String {
    match error {
        CryptoError::Unsupported(what) => what.clone(),
        other => other.to_string(),
    }
}
