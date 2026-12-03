//! Reading X.509 certificates for display and pinning: fingerprints, names,
//! validity, and the digest RFC 5929 binds channels to.

use std::net::{Ipv4Addr, Ipv6Addr};

use ring::digest;
use rustls::RootCertStore;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use x509_cert::Certificate;
use x509_cert::der::{Decode, Encode};
use x509_cert::ext::pkix::SubjectAltName;
use x509_cert::ext::pkix::name::GeneralName;

/// Why a certificate could not be read.
#[derive(Debug, thiserror::Error)]
pub enum CertificateError {
    #[error("not a valid X.509 certificate: {0}")]
    Malformed(String),
    #[error("no certificate found in the PEM text")]
    NoCertificate,
    #[error("the certificate cannot serve as a trust anchor: {0}")]
    NotAnAnchor(String),
}

/// What a person needs to recognize a certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertificateDetails {
    /// SHA-256 of the DER encoding; uppercase hex.
    pub sha256: String,
    /// SHA-256 of the DER `SubjectPublicKeyInfo`; uppercase hex.
    pub spki_sha256: String,
    /// The subject, in RFC 4514 form.
    pub subject: String,
    pub issuer: String,
    /// Seconds since the Unix epoch.
    pub not_before: i64,
    pub not_after: i64,
    /// DNS names, addresses and e-mail addresses from the subject
    /// alternative names.
    pub names: Vec<String>,
}

/// SHA-256 of a DER encoding.
pub fn sha256(der: &[u8]) -> [u8; 32] {
    let mut out = [0; 32];
    out.copy_from_slice(digest::digest(&digest::SHA256, der).as_ref());
    out
}

/// SHA-256 of the DER `SubjectPublicKeyInfo` of the certificate `der`: what
/// stays the same when a certificate is renewed with the same key.
pub fn spki_sha256(der: &[u8]) -> Option<[u8; 32]> {
    let certificate = Certificate::from_der(der).ok()?;
    let info = certificate
        .tbs_certificate
        .subject_public_key_info
        .to_der()
        .ok()?;
    Some(sha256(&info))
}

/// Uppercase hex without separators.
pub fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        for nibble in [byte >> 4, byte & 15] {
            text.push(
                char::from_digit(u32::from(nibble), 16)
                    .map_or('0', |digit| digit.to_ascii_uppercase()),
            );
        }
    }
    text
}

/// Reads a SHA-256 fingerprint written as 64 hex digits, in either case,
/// with optional `:` or space separators between bytes.
pub fn parse_sha256(text: &str) -> Option<[u8; 32]> {
    let digits: Vec<u8> = text
        .bytes()
        .filter(|byte| !matches!(byte, b':' | b' '))
        .map(|byte| {
            char::from(byte)
                .to_digit(16)
                .and_then(|v| u8::try_from(v).ok())
        })
        .collect::<Option<_>>()?;
    if digits.len() != 64 {
        return None;
    }
    let mut out = [0; 32];
    let (pairs, _) = digits.as_chunks::<2>();
    for (slot, [high, low]) in out.iter_mut().zip(pairs) {
        *slot = high << 4 | low;
    }
    Some(out)
}

/// Describes the certificate encoded as `der`.
pub fn describe(der: &[u8]) -> Result<CertificateDetails, CertificateError> {
    let certificate = Certificate::from_der(der)
        .map_err(|error| CertificateError::Malformed(error.to_string()))?;
    let tbs = &certificate.tbs_certificate;
    let seconds = |time: &x509_cert::time::Time| {
        i64::try_from(time.to_unix_duration().as_secs()).unwrap_or(i64::MAX)
    };
    let mut names = Vec::new();
    if let Ok(Some((_, SubjectAltName(general)))) = tbs.get::<SubjectAltName>() {
        for name in general {
            match name {
                GeneralName::DnsName(name) => names.push(name.to_string()),
                GeneralName::Rfc822Name(name) => names.push(name.to_string()),
                GeneralName::IpAddress(octets) => match octets.as_bytes() {
                    &[a, b, c, d] => names.push(Ipv4Addr::new(a, b, c, d).to_string()),
                    bytes => {
                        if let Ok(octets) = <[u8; 16]>::try_from(bytes) {
                            names.push(Ipv6Addr::from(octets).to_string());
                        }
                    }
                },
                _ => {}
            }
        }
    }
    Ok(CertificateDetails {
        sha256: hex(&sha256(der)),
        spki_sha256: spki_sha256(der)
            .map(|digest| hex(&digest))
            .unwrap_or_default(),
        subject: tbs.subject.to_string(),
        issuer: tbs.issuer.to_string(),
        not_before: seconds(&tbs.validity.not_before),
        not_after: seconds(&tbs.validity.not_after),
        names,
    })
}

/// The certificates of PEM text, each as DER, in order. Other PEM blocks
/// (keys) are skipped.
pub fn from_pem(pem: &str) -> Result<Vec<Vec<u8>>, CertificateError> {
    let certificates: Vec<Vec<u8>> = CertificateDer::pem_slice_iter(pem.as_bytes())
        .map(|found| {
            found
                .map(|der| der.as_ref().to_vec())
                .map_err(|error| CertificateError::Malformed(error.to_string()))
        })
        .collect::<Result<_, _>>()?;
    if certificates.is_empty() {
        return Err(CertificateError::NoCertificate);
    }
    Ok(certificates)
}

/// Checks that `der` can be a trust anchor: the verifier accepts servers
/// whose chain ends at it.
pub fn check_anchor(der: &[u8]) -> Result<(), CertificateError> {
    RootCertStore::empty()
        .add(CertificateDer::from(der.to_vec()))
        .map_err(|error| CertificateError::NotAnAnchor(error.to_string()))
}

/// Splits concatenated DER certificates.
pub fn split_der(mut data: &[u8]) -> Result<Vec<&[u8]>, CertificateError> {
    let malformed = || CertificateError::Malformed("truncated DER certificate".to_owned());
    let mut certificates = Vec::new();
    while !data.is_empty() {
        let length = der_length(data).ok_or_else(malformed)?;
        let (one, rest) = data.split_at_checked(length).ok_or_else(malformed)?;
        certificates.push(one);
        data = rest;
    }
    Ok(certificates)
}

/// The size of the DER `SEQUENCE` at the start of `data`, header included.
fn der_length(data: &[u8]) -> Option<usize> {
    if *data.first()? != 0x30 {
        return None;
    }
    let first = *data.get(1)?;
    if first < 0x80 {
        return Some(2 + usize::from(first));
    }
    let count = usize::from(first & 0x7f);
    if count == 0 || count > 4 {
        return None;
    }
    let mut length = 0usize;
    for byte in data.get(2..2 + count)? {
        length = length.checked_mul(256)?.checked_add(usize::from(*byte))?;
    }
    length.checked_add(2 + count)
}

/// The data `tls-server-end-point` channel binding signs (RFC 5929 section
/// 4.1): the certificate hashed with the hash of its own signature
/// algorithm, SHA-256 where that is MD5 or SHA-1. `None` for signature
/// algorithms without a hash of their own (Ed25519, RSASSA-PSS).
pub(crate) fn end_point_digest(der: &[u8]) -> Option<Vec<u8>> {
    let certificate = Certificate::from_der(der).ok()?;
    let algorithm = match certificate.signature_algorithm.oid.to_string().as_str() {
        // md5WithRSA, sha1WithRSA, ecdsa-with-SHA1, sha224WithRSA, ecdsa-with-SHA224,
        // sha256WithRSA, ecdsa-with-SHA256
        "1.2.840.113549.1.1.4"
        | "1.2.840.113549.1.1.5"
        | "1.2.840.10045.4.1"
        | "1.2.840.113549.1.1.14"
        | "1.2.840.10045.4.3.1"
        | "1.2.840.113549.1.1.11"
        | "1.2.840.10045.4.3.2" => &digest::SHA256,
        "1.2.840.113549.1.1.12" | "1.2.840.10045.4.3.3" => &digest::SHA384,
        "1.2.840.113549.1.1.13" | "1.2.840.10045.4.3.4" => &digest::SHA512,
        _ => return None,
    };
    Some(digest::digest(algorithm, der).as_ref().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issued(names: &[&str]) -> Vec<u8> {
        rcgen::generate_simple_self_signed(
            names
                .iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>(),
        )
        .unwrap()
        .cert
        .der()
        .to_vec()
    }

    #[test]
    fn describes_names_validity_and_fingerprint() {
        let der = issued(&["mail.example.test", "127.0.0.1"]);
        let details = describe(&der).unwrap();
        assert_eq!(details.sha256, hex(&sha256(&der)));
        assert_eq!(details.sha256.len(), 64);
        assert_eq!(details.names, vec!["mail.example.test", "127.0.0.1"]);
        assert!(details.not_before < details.not_after);
        assert_eq!(details.subject, details.issuer, "self-signed");
    }

    #[test]
    fn fingerprints_parse_in_the_usual_spellings() {
        let der = issued(&["a.test"]);
        let digest = sha256(&der);
        let upper = hex(&digest);
        assert_eq!(parse_sha256(&upper), Some(digest));
        assert_eq!(parse_sha256(&upper.to_lowercase()), Some(digest));
        let coloned: Vec<String> = upper
            .as_bytes()
            .chunks(2)
            .map(|pair| String::from_utf8_lossy(pair).into_owned())
            .collect();
        assert_eq!(parse_sha256(&coloned.join(":")), Some(digest));
        assert_eq!(parse_sha256("ABCD"), None);
        assert_eq!(parse_sha256(&"Z".repeat(64)), None);
    }

    #[test]
    fn pem_bundles_split_into_der_and_garbage_is_refused() {
        let first = rcgen::generate_simple_self_signed(vec!["a.test".to_owned()]).unwrap();
        let second = rcgen::generate_simple_self_signed(vec!["b.test".to_owned()]).unwrap();
        let bundle = format!("{}\n{}", first.cert.pem(), second.cert.pem());
        let found = from_pem(&bundle).unwrap();
        assert_eq!(
            found,
            vec![first.cert.der().to_vec(), second.cert.der().to_vec()]
        );
        assert!(matches!(
            from_pem("hello"),
            Err(CertificateError::NoCertificate)
        ));
        assert!(describe(b"hello").is_err());
    }

    #[test]
    fn concatenated_der_splits_and_truncation_is_refused() {
        let one = issued(&["a.test"]);
        let two = issued(&["b.test"]);
        let joined = [one.clone(), two.clone()].concat();
        assert_eq!(
            split_der(&joined).unwrap(),
            vec![one.as_slice(), two.as_slice()]
        );
        assert!(split_der(&joined[..joined.len() - 1]).is_err());
        assert!(split_der(b"\x01\x02").is_err());
    }

    #[test]
    fn a_self_signed_certificate_is_a_usable_anchor() {
        check_anchor(&issued(&["a.test"])).unwrap();
        assert!(check_anchor(b"junk").is_err());
    }

    #[test]
    fn end_point_digest_uses_the_signature_hash() {
        // rcgen signs with ECDSA P-256 and SHA-256 by default.
        let der = issued(&["a.test"]);
        assert_eq!(end_point_digest(&der), Some(sha256(&der).to_vec()));
    }
}
