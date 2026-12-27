//! Chains of S/MIME signer certificates: finding the certificates that vouch
//! for a signer and deciding whether they end at an authority somebody
//! trusts (RFC 5280 section 6, with the S/MIME rules of RFC 8550 section
//! 4.4).
//!
//! A chain is built from the certificates a message carries, the ones the
//! engine stores and, when those do not reach an authority, the ones the
//! certificates point to (authority information access, fetched by the
//! caller). It is valid when every certificate was within its validity at
//! the time of the signature, every signature on the way verifies with the
//! next certificate's key (or an authority's), every certificate above the
//! signer's is a certificate authority that may sign certificates for email
//! and respects its path length and name constraints, and the signer's
//! certificate may sign email for the sender's address.

use std::collections::HashSet;

use const_oid::ObjectIdentifier;
use const_oid::db::rfc5280::{
    ANY_EXTENDED_KEY_USAGE, ID_CE_AUTHORITY_KEY_IDENTIFIER, ID_CE_BASIC_CONSTRAINTS,
    ID_CE_CERTIFICATE_POLICIES, ID_CE_CRL_DISTRIBUTION_POINTS, ID_CE_EXT_KEY_USAGE,
    ID_CE_FRESHEST_CRL, ID_CE_ISSUER_ALT_NAME, ID_CE_KEY_USAGE, ID_CE_NAME_CONSTRAINTS,
    ID_CE_SUBJECT_ALT_NAME, ID_CE_SUBJECT_DIRECTORY_ATTRIBUTES, ID_CE_SUBJECT_KEY_IDENTIFIER,
    ID_KP_EMAIL_PROTECTION, ID_PE_AUTHORITY_INFO_ACCESS,
};
use der::Decode;
use der::asn1::BitString;
use fluxmail_engine::CryptoError;
use spki::{AlgorithmIdentifierOwned, SubjectPublicKeyInfoOwned};
use x509_cert::Version;
use x509_cert::ext::Extension;
use x509_cert::ext::pkix::name::GeneralName;
use x509_cert::ext::pkix::{
    AuthorityInfoAccessSyntax, BasicConstraints, ExtendedKeyUsage, KeyUsage, NameConstraints,
};

use super::cert::Cert;
use super::keys::{Hash, Method, PublicKey};

/// How deep a chain may go, the signer's certificate not counted.
const DEPTH_LIMIT: usize = 6;

/// How many possible issuers a search checks. Certificates that all seem to
/// have issued one another, which a message can carry at will, give more
/// paths than could ever be walked.
const SEARCH_LIMIT: usize = 128;

/// `id-ad-caIssuers`, RFC 5280 section 4.2.2.1.
const AD_CA_ISSUERS: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.48.2");

/// What a certificate may name: the extensions this module reads or that
/// are fine to ignore. A critical extension outside the list makes the
/// certificate unusable (RFC 5280 section 4.2).
const KNOWN_EXTENSIONS: [ObjectIdentifier; 13] = [
    ID_CE_AUTHORITY_KEY_IDENTIFIER,
    ID_CE_BASIC_CONSTRAINTS,
    ID_CE_CERTIFICATE_POLICIES,
    ID_CE_CRL_DISTRIBUTION_POINTS,
    ID_CE_EXT_KEY_USAGE,
    ID_CE_FRESHEST_CRL,
    ID_CE_ISSUER_ALT_NAME,
    ID_CE_KEY_USAGE,
    ID_CE_NAME_CONSTRAINTS,
    ID_CE_SUBJECT_ALT_NAME,
    ID_CE_SUBJECT_DIRECTORY_ATTRIBUTES,
    ID_CE_SUBJECT_KEY_IDENTIFIER,
    ID_PE_AUTHORITY_INFO_ACCESS,
];

/// A certificate authority a chain may end at: a name and a key, and what the
/// authority is limited to.
#[derive(Debug, Clone)]
pub(crate) struct Anchor {
    /// The DER of the subject name.
    subject: Vec<u8>,
    spki: SubjectPublicKeyInfoOwned,
    constraints: Option<NameConstraints>,
    /// How many certificates may stand between this authority and the
    /// signer's, when the authority says.
    max_path: Option<u8>,
    /// The authority's own certificate, for one a person added.
    cert: Option<Cert>,
}

/// A DER `SEQUENCE` around `content`.
fn sequence(content: &[u8]) -> Vec<u8> {
    let mut out = vec![0x30];
    match u8::try_from(content.len()) {
        Ok(short) if short < 0x80 => out.push(short),
        _ => {
            let bytes = content.len().to_be_bytes();
            let skip = bytes.iter().take_while(|byte| **byte == 0).count();
            let significant = bytes.get(skip..).unwrap_or_default();
            out.push(0x80 | u8::try_from(significant.len()).unwrap_or(0));
            out.extend_from_slice(significant);
        }
    }
    out.extend_from_slice(content);
    out
}

fn malformed(error: impl std::fmt::Display) -> CryptoError {
    CryptoError::Malformed(error.to_string())
}

impl Anchor {
    /// An authority of the web's root list: a subject name without its outer
    /// `SEQUENCE` header, a key and the names it is limited to.
    pub fn from_root(
        subject: &[u8],
        spki: &[u8],
        name_constraints: Option<&[u8]>,
    ) -> Result<Self, CryptoError> {
        Ok(Self {
            subject: sequence(subject),
            spki: SubjectPublicKeyInfoOwned::from_der(spki).map_err(malformed)?,
            constraints: name_constraints
                .map(NameConstraints::from_der)
                .transpose()
                .map_err(malformed)?,
            max_path: None,
            cert: None,
        })
    }

    /// An authority from its certificate: one the person added, or one of the
    /// system's.
    pub fn from_cert(cert: Cert) -> Self {
        let tbs = &cert.parsed.tbs_certificate;
        let constraints = tbs
            .get::<NameConstraints>()
            .ok()
            .flatten()
            .map(|(_, constraints)| constraints);
        let max_path = tbs
            .get::<BasicConstraints>()
            .ok()
            .flatten()
            .and_then(|(_, basic)| basic.path_len_constraint);
        Self {
            subject: cert.subject_der(),
            spki: tbs.subject_public_key_info.clone(),
            constraints,
            max_path,
            cert: Some(cert),
        }
    }

    /// Whether this authority issued `cert`, which names `issuer` (DER) as
    /// its issuer. A person may add a certificate that is no authority's: it
    /// is trusted as itself, and its key vouches for no other (RFC 5280
    /// section 4.2.1.9).
    fn issued(&self, cert: &Cert, issuer: &[u8]) -> bool {
        self.subject == issuer
            && self
                .cert
                .as_ref()
                .is_none_or(|own| may_issue(own) || own.der == cert.der)
            && issued_by(cert, &self.spki)
    }
}

/// Whether the certificate of an added authority is one that issues others: a
/// CA's, or one of X.509 version 1, which has no extension to say so.
fn may_issue(cert: &Cert) -> bool {
    cert.is_ca() || cert.parsed.tbs_certificate.version == Version::V1
}

/// One certificate of a valid chain with the key of the certificate that
/// issued it, which is what its revocation status is asked of.
#[derive(Debug, Clone)]
pub(crate) struct Link {
    pub cert: Cert,
    pub issuer: SubjectPublicKeyInfoOwned,
}

/// Whether `key` made the signature on `signed`, as `algorithm` says.
/// `allow_sha1` accepts SHA-1 signatures: revocation data, not certificates.
pub(crate) fn signature_holds(
    signed: &[u8],
    algorithm: &AlgorithmIdentifierOwned,
    signature: &BitString,
    key: &SubjectPublicKeyInfoOwned,
    allow_sha1: bool,
) -> bool {
    // The digest only matters for `rsaEncryption` and `id-ecPublicKey`,
    // which a certificate, a CRL or a response does not name.
    let Ok(method) = Method::of(algorithm, Hash::Sha256) else {
        return false;
    };
    let uses_sha1 = matches!(
        method,
        Method::Pkcs1(Hash::Sha1)
            | Method::Ecdsa(Hash::Sha1)
            | Method::Pss {
                hash: Hash::Sha1,
                ..
            }
    );
    if uses_sha1 && !allow_sha1 {
        return false;
    }
    PublicKey::from_spki(key).is_ok_and(|key| key.verify(method, signed, signature.raw_bytes()))
}

/// Whether `issuer`'s key made `cert`'s signature.
pub(crate) fn issued_by(cert: &Cert, issuer: &SubjectPublicKeyInfoOwned) -> bool {
    cert.signed_bytes().is_some_and(|signed| {
        signature_holds(
            signed,
            &cert.parsed.signature_algorithm,
            &cert.parsed.signature,
            issuer,
            false,
        )
    })
}

fn extension_ok(cert: &Cert) -> Result<(), String> {
    let Some(extensions) = &cert.parsed.tbs_certificate.extensions else {
        return Ok(());
    };
    match extensions.iter().find(|extension: &&Extension| {
        extension.critical && !KNOWN_EXTENSIONS.contains(&extension.extn_id)
    }) {
        Some(extension) => Err(format!(
            "it has a critical extension this build does not understand ({})",
            extension.extn_id
        )),
        None => Ok(()),
    }
}

fn name_of(cert: &Cert) -> String {
    cert.summary().name
}

/// Whether the certificate may be used for email: no extended key usage, or
/// one that holds `emailProtection` or `anyExtendedKeyUsage` (RFC 8550
/// section 4.4.4).
fn email_eku(cert: &Cert) -> bool {
    match cert.parsed.tbs_certificate.get::<ExtendedKeyUsage>() {
        Ok(Some((_, ExtendedKeyUsage(usages)))) => usages
            .iter()
            .any(|usage| *usage == ID_KP_EMAIL_PROTECTION || *usage == ANY_EXTENDED_KEY_USAGE),
        Ok(None) => true,
        Err(_) => false,
    }
}

/// `what` names the certificate in the reason: "the certificate" for the
/// signer's, an authority's name for the others.
fn valid_at(cert: &Cert, at: i64, what: &str) -> Result<(), String> {
    let summary = cert.summary();
    if summary.created > at {
        return Err(format!(
            "{what} was not valid yet when the message was signed"
        ));
    }
    if summary.expires < at {
        return Err(format!("{what} had expired when the message was signed"));
    }
    Ok(())
}

/// What makes a certificate usable as the signer's, apart from where it
/// comes from.
fn signer_ok(cert: &Cert, at: i64, address: &str) -> Result<(), String> {
    extension_ok(cert)?;
    if cert.is_ca() {
        return Err("the certificate is a certificate authority's, not a person's".into());
    }
    valid_at(cert, at, "the certificate")?;
    if let Ok(Some((_, usage))) = cert.parsed.tbs_certificate.get::<KeyUsage>()
        && !(usage.digital_signature() || usage.non_repudiation())
    {
        return Err("the certificate may not sign".into());
    }
    if !email_eku(cert) {
        return Err(
            "the certificate is not for email: its extended key usage lacks emailProtection".into(),
        );
    }
    let certified = cert.certified_addresses();
    if certified.is_empty() {
        return Err("the certificate names no email address".into());
    }
    if !certified.iter().any(|certified| certified == address) {
        return Err(format!(
            "the certificate is not for {address}, but for {}",
            certified.join(", ")
        ));
    }
    Ok(())
}

/// What makes a certificate usable as a certificate authority's, between
/// the signer's and an authority.
fn authority_ok(cert: &Cert, at: i64) -> Result<(), String> {
    extension_ok(cert)?;
    let name = format!("the authority {}", name_of(cert));
    valid_at(cert, at, &name)?;
    if !cert.is_ca() {
        return Err(format!("{name} is not a certificate authority"));
    }
    if let Ok(Some((_, usage))) = cert.parsed.tbs_certificate.get::<KeyUsage>()
        && !usage.key_cert_sign()
    {
        return Err(format!("{name} may not sign certificates"));
    }
    if !email_eku(cert) {
        return Err(format!("{name} may not issue certificates for email"));
    }
    Ok(())
}

/// Whether `address` is inside the `rfc822Name` constraint (RFC 5280
/// section 4.2.1.10): a mailbox, a host (every mailbox on it) or a domain
/// with a leading dot (every mailbox on a host below it).
fn constraint_covers(constraint: &str, address: &str) -> bool {
    let constraint = constraint.trim().to_lowercase();
    let Some((_, host)) = address.rsplit_once('@') else {
        return false;
    };
    if constraint.contains('@') {
        constraint == address
    } else if constraint.starts_with('.') {
        host.ends_with(&constraint) && host.len() > constraint.len()
    } else {
        host == constraint
    }
}

fn email_constraints(
    subtrees: &Option<Vec<x509_cert::ext::pkix::constraints::name::GeneralSubtree>>,
) -> Vec<&str> {
    subtrees
        .iter()
        .flatten()
        .filter_map(|subtree| match &subtree.base {
            GeneralName::Rfc822Name(name) => Some(name.as_str()),
            _ => None,
        })
        .collect()
}

/// Whether the authority's name constraints allow `addresses`.
fn constraints_allow(constraints: &NameConstraints, addresses: &[String]) -> Result<(), String> {
    let permitted = email_constraints(&constraints.permitted_subtrees);
    let excluded = email_constraints(&constraints.excluded_subtrees);
    for address in addresses {
        if excluded
            .iter()
            .any(|constraint| constraint_covers(constraint, address))
        {
            return Err(format!(
                "an authority above it may not issue certificates for {address}"
            ));
        }
        if !permitted.is_empty()
            && !permitted
                .iter()
                .any(|constraint| constraint_covers(constraint, address))
        {
            return Err(format!(
                "an authority above it may issue certificates only for other addresses than {address}"
            ));
        }
    }
    Ok(())
}

/// What to build a chain from, and for whom.
pub(crate) struct Validation<'a> {
    /// Certificates that may be intermediates: the message's and the
    /// engine's.
    pub pool: &'a [Cert],
    /// The system's and the web's authorities, and the ones the person added.
    pub anchors: [&'a [Anchor]; 2],
    /// The time the message was signed (or, without a claim, now).
    pub at: i64,
    /// The sender's address, lowercase.
    pub address: &'a str,
}

struct Search<'a, 'b> {
    request: &'a Validation<'a>,
    pool: Vec<Cert>,
    fetched: HashSet<Vec<u8>>,
    more: &'b mut dyn FnMut(&Cert) -> Vec<Cert>,
    /// The most telling reason a candidate chain failed.
    reason: Option<String>,
    /// How many possible issuers may still be checked.
    budget: usize,
}

impl Validation<'_> {
    /// The chain from `signer` to an authority, or why there is none.
    /// `more` fetches the certificates a certificate says its issuer is at;
    /// it is asked only when the pool does not complete a chain.
    pub fn chain(
        &self,
        signer: &Cert,
        more: &mut dyn FnMut(&Cert) -> Vec<Cert>,
    ) -> Result<Vec<Link>, String> {
        signer_ok(signer, self.at, self.address)?;
        // A certificate that is itself one a person added as an authority.
        if let Some(anchor) = self
            .anchors
            .iter()
            .flat_map(|set| set.iter())
            .find(|anchor| {
                anchor
                    .cert
                    .as_ref()
                    .is_some_and(|cert| cert.der == signer.der)
            })
        {
            return Ok(vec![Link {
                cert: signer.clone(),
                issuer: anchor.spki.clone(),
            }]);
        }
        let mut search = Search {
            request: self,
            pool: self.pool.to_vec(),
            fetched: HashSet::new(),
            more,
            reason: None,
            budget: SEARCH_LIMIT,
        };
        let mut certs = vec![signer.clone()];
        search.extend(&mut certs).ok_or_else(|| {
            search.reason.take().unwrap_or_else(|| {
                "no certificate authority you or your system trust issued it".into()
            })
        })
    }
}

impl Search<'_, '_> {
    fn note(&mut self, reason: String) {
        if self.reason.is_none() {
            self.reason = Some(reason);
        }
    }

    /// Completes the chain whose last certificate is `certs.last()`.
    fn extend(&mut self, certs: &mut Vec<Cert>) -> Option<Vec<Link>> {
        let current = certs.last()?.clone();
        let issuer = current.issuer_der();
        for anchor in self.request.anchors.iter().flat_map(|set| set.iter()) {
            if anchor.issued(&current, &issuer) {
                match self.finish(certs, anchor) {
                    Ok(links) => return Some(links),
                    Err(reason) => self.note(reason),
                }
            }
        }
        if certs.len() > DEPTH_LIMIT {
            self.note("the chain of certificates is too long".into());
            return None;
        }
        if let Some(found) = self.through_pool(certs, &current, &issuer) {
            return Some(found);
        }
        // Nothing in hand reaches an authority: ask where the issuer is,
        // unless no more candidates could be checked anyway.
        if self.budget > 0 && self.fetched.insert(current.der.clone()) {
            let fetched = (self.more)(&current);
            let mut added = false;
            for cert in fetched {
                if !self.pool.iter().any(|known| known.der == cert.der) {
                    self.pool.push(cert);
                    added = true;
                }
            }
            if added {
                return self.through_pool(certs, &current, &issuer);
            }
        }
        None
    }

    fn through_pool(
        &mut self,
        certs: &mut Vec<Cert>,
        current: &Cert,
        issuer: &[u8],
    ) -> Option<Vec<Link>> {
        for index in 0..self.pool.len() {
            let Some(candidate) = self.pool.get(index).filter(|candidate| {
                candidate.subject_der() == issuer
                    && !certs.iter().any(|known| known.der == candidate.der)
            }) else {
                continue;
            };
            let Some(left) = self.budget.checked_sub(1) else {
                // Over anything noted before: the search was not finished.
                self.reason = Some("there are too many certificates to try".into());
                break;
            };
            self.budget = left;
            if !issued_by(
                current,
                &candidate.parsed.tbs_certificate.subject_public_key_info,
            ) {
                continue;
            }
            let candidate = candidate.clone();
            if let Err(reason) = authority_ok(&candidate, self.request.at) {
                self.note(reason);
                continue;
            }
            certs.push(candidate);
            if let Some(found) = self.extend(certs) {
                return Some(found);
            }
            certs.pop();
        }
        None
    }

    /// Checks what only a whole chain shows: path lengths and name
    /// constraints.
    fn finish(&self, certs: &[Cert], anchor: &Anchor) -> Result<Vec<Link>, String> {
        let signer = certs
            .first()
            .ok_or_else(|| "there is no certificate".to_owned())?;
        let addresses = signer.certified_addresses();
        // `certs[i]` for i >= 1 are authorities; the certificates between
        // one and the signer's count against its path length, key
        // rollovers (self-issued) not.
        let mut below = 0usize;
        for (index, cert) in certs.iter().enumerate().skip(1) {
            if let Ok(Some((_, basic))) = cert.parsed.tbs_certificate.get::<BasicConstraints>()
                && let Some(limit) = basic.path_len_constraint
                && below > usize::from(limit)
            {
                return Err(format!(
                    "{} allows fewer certificates below it than the chain has",
                    name_of(cert)
                ));
            }
            if let Ok(Some((_, constraints))) = cert.parsed.tbs_certificate.get::<NameConstraints>()
            {
                constraints_allow(&constraints, &addresses)?;
            }
            if index > 0 && !cert.is_self_issued() {
                below += 1;
            }
        }
        if let Some(limit) = anchor.max_path
            && below > usize::from(limit)
        {
            return Err(
                "the authority allows fewer certificates below it than the chain has".into(),
            );
        }
        if let Some(constraints) = &anchor.constraints {
            constraints_allow(constraints, &addresses)?;
        }
        Ok(certs
            .iter()
            .enumerate()
            .map(|(index, cert)| Link {
                cert: cert.clone(),
                issuer: certs.get(index + 1).map_or_else(
                    || anchor.spki.clone(),
                    |next| next.parsed.tbs_certificate.subject_public_key_info.clone(),
                ),
            })
            .collect())
    }
}

/// Every certificate of `chain` that has an issuer, with the key of the
/// issuer (the next certificate of the chain or an authority). The second
/// list holds the certificates whose issuer is not found, and the roots,
/// which nobody revokes.
pub(crate) fn issuers(chain: &[Cert], anchors: [&[Anchor]; 2]) -> (Vec<Link>, Vec<Cert>) {
    let mut links = Vec::new();
    let mut orphans = Vec::new();
    for cert in chain {
        let issuer = cert.issuer_der();
        let from_chain = chain.iter().find(|candidate| {
            candidate.der != cert.der
                && candidate.subject_der() == issuer
                && issued_by(
                    cert,
                    &candidate.parsed.tbs_certificate.subject_public_key_info,
                )
        });
        let key = match from_chain {
            Some(candidate) => Some(
                candidate
                    .parsed
                    .tbs_certificate
                    .subject_public_key_info
                    .clone(),
            ),
            None => anchors
                .iter()
                .flat_map(|set| set.iter())
                .find(|anchor| anchor.issued(cert, &issuer))
                .map(|anchor| anchor.spki.clone()),
        };
        match key {
            Some(issuer) => links.push(Link {
                cert: cert.clone(),
                issuer,
            }),
            None => orphans.push(cert.clone()),
        }
    }
    (links, orphans)
}

/// Where the certificate says its issuer's certificate is (authority
/// information access, `caIssuers`): `http` and `https` URLs only.
pub(crate) fn issuer_urls(cert: &Cert) -> Vec<String> {
    let Ok(Some((_, AuthorityInfoAccessSyntax(access)))) = cert
        .parsed
        .tbs_certificate
        .get::<AuthorityInfoAccessSyntax>()
    else {
        return Vec::new();
    };
    access
        .iter()
        .filter(|description| description.access_method == AD_CA_ISSUERS)
        .filter_map(|description| match &description.access_location {
            GeneralName::UniformResourceIdentifier(url) => Some(url.as_str().to_owned()),
            _ => None,
        })
        .filter(|url| is_web_url(url))
        .collect()
}

/// Whether `url` is one the fetcher may be asked for.
pub(crate) fn is_web_url(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_constraint_covers_a_mailbox_a_host_or_a_domain() {
        assert!(constraint_covers("ada@example.com", "ada@example.com"));
        assert!(!constraint_covers("ada@example.com", "bob@example.com"));
        assert!(constraint_covers("example.com", "bob@example.com"));
        assert!(!constraint_covers("example.com", "bob@mail.example.com"));
        assert!(constraint_covers(".example.com", "bob@mail.example.com"));
        assert!(!constraint_covers(".example.com", "bob@example.com"));
        assert!(!constraint_covers(".example.com", "bob@badexample.com"));
    }

    #[test]
    fn sequences_get_short_and_long_lengths() {
        assert_eq!(sequence(&[1, 2]), [0x30, 2, 1, 2]);
        let long = sequence(&[0; 200]);
        assert_eq!(long.get(..3), Some(&[0x30, 0x81, 200][..]));
        let longer = sequence(&[0; 300]);
        assert_eq!(longer.get(..4), Some(&[0x30, 0x82, 1, 44][..]));
    }
}
