//! The recipient entries of CMS enveloped data, with the one thing the `cms`
//! crate gets wrong put right.
//!
//! In `cms` 0.2 `KeyAgreeRecipientIdentifier::RKeyId` is declared a
//! primitive `[0]`, but a `RecipientKeyIdentifier` is a SEQUENCE, so the
//! implicit tag is constructed (RFC 5652 section 6.2.2) and a message that
//! names a key agreement recipient by key identifier does not decode at all.
//! The types here are the `cms` ones with that corrected, and the types
//! that contain them: the recipient set and the enveloped data.

use std::cmp::Ordering;

use cms::cert::IssuerAndSerialNumber;
use cms::content_info::CmsVersion;
use cms::enveloped_data::{
    EncryptedContentInfo, EncryptedKey, KekRecipientInfo, KeyTransRecipientInfo,
    OriginatorIdentifierOrKey, OriginatorInfo, OtherRecipientInfo, PasswordRecipientInfo,
    RecipientKeyIdentifier, UserKeyingMaterial,
};
use der::asn1::SetOfVec;
use der::{Choice, DerOrd, Encode, Sequence, ValueOrd};
use spki::AlgorithmIdentifierOwned;
use x509_cert::attr::Attributes;

/// `EnvelopedData` (RFC 5652 section 6.1).
#[derive(Clone, Debug, Eq, PartialEq, Sequence)]
pub(crate) struct EnvelopedData {
    pub version: CmsVersion,
    #[asn1(
        context_specific = "0",
        tag_mode = "IMPLICIT",
        constructed = "true",
        optional = "true"
    )]
    pub originator_info: Option<OriginatorInfo>,
    pub recip_infos: SetOfVec<RecipientInfo>,
    pub encrypted_content: EncryptedContentInfo,
    #[asn1(
        context_specific = "1",
        tag_mode = "IMPLICIT",
        constructed = "true",
        optional = "true"
    )]
    pub unprotected_attrs: Option<Attributes>,
}

/// `RecipientInfo` (RFC 5652 section 6.2).
#[derive(Clone, Debug, Eq, PartialEq, Choice)]
pub(crate) enum RecipientInfo {
    Ktri(KeyTransRecipientInfo),
    #[asn1(context_specific = "1", tag_mode = "IMPLICIT", constructed = "true")]
    Kari(KeyAgreeRecipientInfo),
    #[asn1(context_specific = "2", tag_mode = "IMPLICIT", constructed = "true")]
    Kekri(KekRecipientInfo),
    #[asn1(context_specific = "3", tag_mode = "IMPLICIT", constructed = "true")]
    Pwri(PasswordRecipientInfo),
    #[asn1(context_specific = "4", tag_mode = "IMPLICIT", constructed = "true")]
    Ori(OtherRecipientInfo),
}

impl ValueOrd for RecipientInfo {
    fn value_cmp(&self, other: &Self) -> der::Result<Ordering> {
        self.to_der()?.der_cmp(&other.to_der()?)
    }
}

/// `KeyAgreeRecipientInfo` (RFC 5652 section 6.2.2).
#[derive(Clone, Debug, Eq, PartialEq, Sequence)]
pub(crate) struct KeyAgreeRecipientInfo {
    pub version: CmsVersion,
    #[asn1(context_specific = "0", tag_mode = "EXPLICIT")]
    pub originator: OriginatorIdentifierOrKey,
    #[asn1(context_specific = "1", tag_mode = "EXPLICIT", optional = "true")]
    pub ukm: Option<UserKeyingMaterial>,
    pub key_enc_alg: AlgorithmIdentifierOwned,
    pub recipient_enc_keys: Vec<RecipientEncryptedKey>,
}

/// `RecipientEncryptedKey` (RFC 5652 section 6.2.2).
#[derive(Clone, Debug, Eq, PartialEq, Sequence)]
pub(crate) struct RecipientEncryptedKey {
    pub rid: KeyAgreeRecipientIdentifier,
    pub enc_key: EncryptedKey,
}

/// `KeyAgreeRecipientIdentifier` (RFC 5652 section 6.2.2).
#[derive(Clone, Debug, Eq, PartialEq, Choice)]
pub(crate) enum KeyAgreeRecipientIdentifier {
    IssuerAndSerialNumber(IssuerAndSerialNumber),
    #[asn1(context_specific = "0", tag_mode = "IMPLICIT", constructed = "true")]
    RKeyId(RecipientKeyIdentifier),
}
