//! What a person decided about S/MIME certificates: the authorities whose
//! certificates they accept, and the single certificates they accept for
//! one address each.

use serde::{Deserialize, Serialize};

use crate::CertificateInfo;

/// A certificate trusted for one address, whatever issued it. The
/// certificate is named by fingerprint, so a different certificate for the
/// same address is not trusted.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TrustedCertificate {
    /// SHA-256 of the certificate's DER encoding; uppercase hex.
    pub fingerprint: String,
    /// The address the signature must come from; lowercase.
    pub address: String,
}

/// The S/MIME trust a person set, on top of the authorities the system and
/// the web already trust.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SmimeTrust {
    /// The certificate authorities the person added, in the order added.
    pub authorities: Vec<CertificateInfo>,
    /// The certificates trusted for an address, in the order added.
    pub certificates: Vec<TrustedCertificate>,
}
