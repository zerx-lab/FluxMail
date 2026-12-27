//! Asking whether a server's certificate was revoked, with what the
//! certificates themselves point to: the OCSP response the server staples
//! and the certificate revocation lists (RFC 5280 CRL distribution points)
//! its chain names.
//!
//! The rules:
//!
//! * The chain must verify first, without revocation data. Only then are
//!   the URLs in it fetched: those of the leaf, and of the certificates sent
//!   with it that a trust anchor vouches for. A server sends whatever it
//!   likes besides, so it cannot make the client fetch addresses of its
//!   choosing with a certificate nobody vouches for.
//! * Revoked is final: the connection is refused.
//! * Not knowing is not: a list that cannot be fetched or read is logged
//!   and the connection goes on. A failed fetch is not retried for a while,
//!   so an unreachable list server does not delay every connection.
//! * Fetching a list is itself a connection of this crate, but its network
//!   does not check revocation: no fetch can start another.
//! * A list is kept until its `nextUpdate` and fetched again after.

use std::collections::HashMap;
use std::fmt;
use std::io::Read;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::ServerCertVerifier;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, CertificateRevocationListDer, ServerName, UnixTime};
use rustls::{CertificateError, Error, RootCertStore};
use x509_cert::Certificate;
use x509_cert::crl::CertificateList;
use x509_cert::der::{Decode, Encode};
use x509_cert::ext::pkix::name::{DistributionPointName, GeneralName};
use x509_cert::ext::pkix::{BasicConstraints, CrlDistributionPoints, KeyUsage};

use crate::http;
use crate::network::WeakNetwork;
use crate::ocsp::{self, Stapled};

/// The largest list that is read.
const MAX_CRL_BYTES: u64 = 8 * 1024 * 1024;

/// How long fetching one list may take, all told.
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

/// After a list could not be fetched or read, how long before trying again.
const RETRY_AFTER: i64 = 10 * 60;

/// The most lists one handshake fetches.
const MAX_LISTS_PER_HANDSHAKE: usize = 8;

/// How many list sets keep a built verifier.
const MAX_BUILT: usize = 32;

/// How a list is downloaded; tests and the network layer supply their own.
pub(crate) trait Fetch: Send + Sync + fmt::Debug {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, String>;
}

/// Downloads lists over plain HTTP through the [`Network`] it was made for
/// (so through its proxy), without checking revocation itself.
#[derive(Debug)]
pub(crate) struct HttpFetch {
    network: WeakNetwork,
}

impl HttpFetch {
    pub(crate) fn new(network: WeakNetwork) -> Self {
        Self { network }
    }
}

impl Fetch for HttpFetch {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
        let network = self
            .network
            .upgrade()
            .ok_or_else(|| "the network is gone".to_owned())?
            .without_revocation();
        let config = ureq::Agent::config_builder()
            .https_only(false)
            .max_redirects(3)
            .timeout_global(Some(FETCH_TIMEOUT));
        let agent = http::agent(&network, None, config);
        let mut response = agent.get(url).call().map_err(|error| error.to_string())?;
        let mut body = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(MAX_CRL_BYTES + 1)
            .read_to_end(&mut body)
            .map_err(|error| error.to_string())?;
        if u64::try_from(body.len()).unwrap_or(u64::MAX) > MAX_CRL_BYTES {
            return Err(format!("the list is over {MAX_CRL_BYTES} bytes"));
        }
        Ok(body)
    }
}

/// A list kept until its `nextUpdate`.
struct Entry {
    der: Arc<[u8]>,
    next_update: i64,
    /// Which fetch it came from; a verifier built from it is valid only
    /// for this fetch.
    generation: u64,
}

#[derive(Default)]
struct Inner {
    entries: HashMap<String, Entry>,
    /// URL to the time (Unix seconds) the next attempt may happen.
    failures: HashMap<String, i64>,
    /// Verifiers by the lists they were built from.
    built: HashMap<Vec<(String, u64)>, Arc<WebPkiServerVerifier>>,
    generation: u64,
}

/// The revocation lists fetched so far. Clones of a [`Network`] share one.
#[derive(Default)]
pub(crate) struct CrlStore {
    inner: Mutex<Inner>,
}

impl fmt::Debug for CrlStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CrlStore").finish_non_exhaustive()
    }
}

impl CrlStore {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The lists at `urls` that are current at `now`, fetching those that
    /// are missing or out of date. Each is named by its URL and the number
    /// of the fetch it came from.
    fn current(&self, urls: &[String], now: i64, fetcher: &dyn Fetch) -> Vec<(String, u64)> {
        let mut found = Vec::new();
        for url in urls.iter().take(MAX_LISTS_PER_HANDSHAKE) {
            {
                let mut inner = self.lock();
                match inner.entries.get(url) {
                    Some(entry) if entry.next_update > now => {
                        found.push((url.clone(), entry.generation));
                        continue;
                    }
                    Some(_) => {
                        inner.entries.remove(url);
                    }
                    None => {}
                }
                if inner.failures.get(url).is_some_and(|retry| *retry > now) {
                    continue;
                }
            }
            // The lock is free while the network is used.
            match fetch_one(url, fetcher, now) {
                Ok((der, next_update)) => {
                    let mut inner = self.lock();
                    inner.generation += 1;
                    let generation = inner.generation;
                    inner.failures.remove(url);
                    inner.entries.insert(
                        url.clone(),
                        Entry {
                            der,
                            next_update,
                            generation,
                        },
                    );
                    found.push((url.clone(), generation));
                }
                Err(why) => {
                    log::warn!("revocation list {url} unusable, continuing without it: {why}");
                    self.lock().failures.insert(url.clone(), now + RETRY_AFTER);
                }
            }
        }
        found.sort();
        found
    }

    /// The verifier for the lists `keys`, built with `build` unless one was
    /// built before from exactly these fetches. `None` when a list left
    /// since `keys` was made.
    fn verifier(
        &self,
        keys: &[(String, u64)],
        build: impl FnOnce(
            Vec<CertificateRevocationListDer<'static>>,
        ) -> Result<Arc<WebPkiServerVerifier>, String>,
    ) -> Option<Result<Arc<WebPkiServerVerifier>, String>> {
        let lists = {
            let inner = self.lock();
            if let Some(built) = inner.built.get(keys) {
                return Some(Ok(Arc::clone(built)));
            }
            keys.iter()
                .map(|(url, generation)| {
                    inner
                        .entries
                        .get(url)
                        .filter(|entry| entry.generation == *generation)
                        .map(|entry| CertificateRevocationListDer::from(entry.der.to_vec()))
                })
                .collect::<Option<Vec<_>>>()?
        };
        let built = build(lists);
        if let Ok(verifier) = &built {
            let mut inner = self.lock();
            if inner.built.len() >= MAX_BUILT {
                inner.built.clear();
            }
            inner.built.insert(keys.to_vec(), Arc::clone(verifier));
        }
        Some(built)
    }

    /// Forgets `keys`' lists: the verifier could not use them.
    fn discard(&self, keys: &[(String, u64)], now: i64) {
        let mut inner = self.lock();
        for (url, generation) in keys {
            if inner
                .entries
                .get(url)
                .is_some_and(|entry| entry.generation == *generation)
            {
                inner.entries.remove(url);
                inner.failures.insert(url.clone(), now + RETRY_AFTER);
            }
        }
        inner.built.clear();
    }
}

/// Downloads and reads the list at `url`: its bytes and when it expires.
fn fetch_one(url: &str, fetcher: &dyn Fetch, now: i64) -> Result<(Arc<[u8]>, i64), String> {
    let der = fetcher.fetch(url)?;
    let list = CertificateList::from_der(&der)
        .map_err(|error| format!("it is not a revocation list: {error}"))?;
    let next_update = match &list.tbs_cert_list.next_update {
        Some(time) => i64::try_from(time.to_unix_duration().as_secs()).unwrap_or(i64::MAX),
        // RFC 5280 requires nextUpdate; without it, an hour is cautious.
        None => now + 3600,
    };
    if next_update <= now {
        return Err("it is already out of date".to_owned());
    }
    Ok((der.into(), next_update))
}

/// Whether `certificate` may sign other certificates: it is a certificate
/// authority, and its key usage, when it states one, includes doing so.
fn signs_certificates(certificate: &Certificate) -> bool {
    let tbs = &certificate.tbs_certificate;
    let authority = matches!(tbs.get::<BasicConstraints>(), Ok(Some((_, basic))) if basic.ca);
    authority
        && match tbs.get::<KeyUsage>() {
            Ok(Some((_, usage))) => usage.key_cert_sign(),
            Ok(None) => true,
            Err(_) => false,
        }
}

/// The `http://` URLs of the revocation lists a certificate names.
pub(crate) fn list_urls(der: &[u8]) -> Vec<String> {
    let Ok(certificate) = Certificate::from_der(der) else {
        return Vec::new();
    };
    let Ok(Some((_, points))) = certificate.tbs_certificate.get::<CrlDistributionPoints>() else {
        return Vec::new();
    };
    let mut urls = Vec::new();
    for point in points.0 {
        let Some(DistributionPointName::FullName(names)) = point.distribution_point else {
            continue;
        };
        for name in names {
            if let GeneralName::UniformResourceIdentifier(uri) = name {
                let uri = uri.to_string();
                // Only HTTP: a TLS fetch would need its own revocation check.
                if uri
                    .get(..7)
                    .is_some_and(|scheme| scheme.eq_ignore_ascii_case("http://"))
                    && !urls.contains(&uri)
                {
                    urls.push(uri);
                }
            }
        }
    }
    urls
}

/// Why a connection is refused for revocation.
#[derive(Debug)]
pub(crate) enum Refusal {
    /// The certificate was revoked; says by what.
    Revoked(&'static str),
    /// The verifier failed for another reason.
    Other(Error),
}

/// Revocation checking for the connections of one trust configuration.
#[derive(Debug)]
pub(crate) struct Revocation {
    roots: Arc<RootCertStore>,
    provider: Arc<CryptoProvider>,
    store: Arc<CrlStore>,
    fetcher: Arc<dyn Fetch>,
}

impl Revocation {
    pub(crate) fn new(
        roots: Arc<RootCertStore>,
        provider: Arc<CryptoProvider>,
        store: Arc<CrlStore>,
        fetcher: Arc<dyn Fetch>,
    ) -> Self {
        Self {
            roots,
            provider,
            store,
            fetcher,
        }
    }

    /// Checks a chain that already verified. `ocsp` is the stapled
    /// response, empty if there is none.
    pub(crate) fn check(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<(), Refusal> {
        let seconds = i64::try_from(now.as_secs()).unwrap_or(i64::MAX);
        if !ocsp.is_empty() {
            let stapled = ocsp::Issuer::of(end_entity.as_ref(), intermediates, &self.roots.roots)
                .map_or_else(
                    || {
                        Stapled::Unusable(
                            "the issuer is neither sent nor a trust anchor".to_owned(),
                        )
                    },
                    |issuer| {
                        ocsp::check(
                            ocsp,
                            end_entity.as_ref(),
                            &issuer,
                            seconds,
                            &self.provider.signature_verification_algorithms,
                        )
                    },
                );
            match stapled {
                Stapled::Revoked => return Err(Refusal::Revoked("its OCSP response")),
                Stapled::Good => log::debug!("stapled OCSP response: certificate is good"),
                Stapled::Unusable(why) => log::debug!("stapled OCSP response ignored: {why}"),
            }
        }

        let urls = self.named_lists(end_entity, intermediates);
        if urls.is_empty() {
            return Ok(());
        }
        let keys = self.store.current(&urls, seconds, self.fetcher.as_ref());
        if keys.is_empty() {
            return Ok(());
        }
        let build = |lists| {
            WebPkiServerVerifier::builder_with_provider(
                Arc::clone(&self.roots),
                Arc::clone(&self.provider),
            )
            .with_crls(lists)
            .allow_unknown_revocation_status()
            .build()
            .map_err(|error| error.to_string())
        };
        let verifier = match self.store.verifier(&keys, build) {
            Some(Ok(verifier)) => verifier,
            Some(Err(why)) => {
                log::warn!("revocation lists unusable, continuing without them: {why}");
                self.store.discard(&keys, seconds);
                return Ok(());
            }
            // A list expired between fetching and building: the next
            // connection fetches it again.
            None => return Ok(()),
        };
        match verifier.verify_server_cert(end_entity, intermediates, server_name, &[], now) {
            Ok(_) => Ok(()),
            Err(Error::InvalidCertificate(CertificateError::Revoked)) => {
                Err(Refusal::Revoked("a certificate revocation list"))
            }
            Err(Error::InvalidCertRevocationList(why)) => {
                log::warn!("a revocation list was refused, continuing without it: {why:?}");
                self.store.discard(&keys, seconds);
                Ok(())
            }
            Err(other) => Err(Refusal::Other(other)),
        }
    }

    /// The lists a chain that verified names: the leaf's, and those of the
    /// `intermediates` signed by a trust anchor, directly or through other
    /// certificate authorities among them.
    fn named_lists(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
    ) -> Vec<String> {
        let mut urls = list_urls(end_entity.as_ref());
        let algorithms = &self.provider.signature_verification_algorithms;
        let mut waiting: Vec<(Certificate, &[u8])> = intermediates
            .iter()
            .filter_map(|der| Some((Certificate::from_der(der).ok()?, der.as_ref())))
            .collect();
        let mut vouched: Vec<ocsp::Issuer> = Vec::new();
        loop {
            let before = waiting.len();
            waiting.retain(|(certificate, der)| {
                let issuer_name = &certificate.tbs_certificate.issuer;
                let signed = |issuer: &ocsp::Issuer| {
                    &issuer.subject == issuer_name
                        && ocsp::signed_by(certificate, &issuer.key, algorithms)
                };
                let by_anchor = || {
                    let Ok(name) = issuer_name.to_der() else {
                        return false;
                    };
                    let name = ocsp::contents(&name);
                    self.roots
                        .roots
                        .iter()
                        .filter(|anchor| name == Some(anchor.subject.as_ref()))
                        .filter_map(ocsp::Issuer::from_anchor)
                        .any(|anchor| signed(&anchor))
                };
                if !(vouched.iter().any(signed) || by_anchor()) {
                    return true;
                }
                for url in list_urls(der) {
                    if !urls.contains(&url) {
                        urls.push(url);
                    }
                }
                // Whoever holds the key of an ordinary certificate could
                // otherwise sign one that names any list.
                if signs_certificates(certificate) {
                    vouched.extend(ocsp::Issuer::from_certificate(der));
                }
                false
            });
            if waiting.len() == before {
                return urls;
            }
        }
    }
}
