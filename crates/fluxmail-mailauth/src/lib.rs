//! Mail authentication for FluxMail.
//!
//! - DKIM (RFC 6376; `rsa-sha256`, `ed25519-sha256` per RFC 8463): checking
//!   the signatures of a received message and signing outgoing mail.
//! - ARC (RFC 8617): validating the chain of a received message.
//! - `Authentication-Results` (RFC 8601): what the account's own receiving
//!   server reports, believed only under the rule in [`results`].
//! - DMARC (RFC 9989, with the DNS Tree Walk, `np`, `psd` and `t`),
//!   evaluated here from the DKIM results and SPF.
//! - SPF (RFC 7208), evaluated here only when the receiving server reports
//!   no SPF result of its own: the connecting address comes from the
//!   `Received` field the account's border server wrote (see [`received`]).
//! - BIMI: the sender's logo and its mark certificate.
//! - The RFC 8058 one-click unsubscribe gate.
//!
//! The crate implements the engine's [`MailAuth`] and [`ListVerifier`]
//! traits. Its own HTTP and DNS access sit behind [`Dns`], [`Https`] and
//! [`RevocationSource`] so tests answer from memory; the defaults are a
//! DNS-over-HTTPS resolver, an HTTPS-only client and a client for the plain
//! HTTP that revocation data is often served over.
//!
//! The crate was written instead of using `mail-auth`: that crate brings
//! an async runtime into the engine's blocking threads, resolves DNS
//! through its own resolver rather than the DoH one discovery uses, and
//! does not offer the engine's trust rule for `Authentication-Results`.

mod arc;
mod bimi;
mod canon;
mod dkim;
mod dmarc;
mod list;
mod net;
mod received;
mod results;
mod spf;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use fluxmail_engine::{
    Clock, DkimSigner, ListVerifier, MailAuth, MailAuthError, NewDkimKey, RemoteError,
};
use fluxmail_proto::{
    ArcResult, AuthVerdict, DkimKeySource, DkimPublication, DmarcAlignment, DmarcPsd, DmarcResult,
    MarkCertificate, MessageAuthentication, ReportedAuthentication, SenderLogo,
};

pub use bimi::BimiRoots;
pub use net::{Dns, DohResolver, Https, HttpsClient, RevocationClient, RevocationSource};

use bimi::{Evidence, Failure, Logo};
use canon::Message;
use dkim::Keys;

/// How long a domain's logo stays cached.
const LOGO_TTL: u64 = 3600;
/// How many domains' logos the cache holds.
const LOGO_CACHE: usize = 256;

type LogoKey = (String, String);

struct Cached {
    expires: u64,
    logo: Result<Logo, bimi::Refused>,
}

/// Verifies received mail and signs outgoing mail.
pub struct Authenticator {
    clock: Arc<dyn Clock>,
    dns: Arc<dyn Dns>,
    https: Arc<dyn Https>,
    revocation: Arc<dyn RevocationSource>,
    roots: BimiRoots,
    logos: Mutex<HashMap<LogoKey, Cached>>,
}

impl Authenticator {
    /// An authenticator that looks names up through `dns`, downloads
    /// through `https`, asks `revocation` whether a mark certificate was
    /// revoked and trusts the official BIMI mark roots.
    pub fn new(
        clock: Arc<dyn Clock>,
        dns: Arc<dyn Dns>,
        https: Arc<dyn Https>,
        revocation: Arc<dyn RevocationSource>,
    ) -> Self {
        Self {
            clock,
            dns,
            https,
            revocation,
            roots: BimiRoots::official(),
            logos: Mutex::new(HashMap::new()),
        }
    }

    /// Trusts `roots` for mark certificates instead of the official ones.
    #[must_use]
    pub fn with_bimi_roots(mut self, roots: BimiRoots) -> Self {
        self.roots = roots;
        self
    }

    fn now(&self) -> u64 {
        u64::try_from(self.clock.now()).unwrap_or_default()
    }

    fn logo(&self, request: &bimi::Request, now: u64) -> Result<Logo, Failure> {
        let key = (request.author.clone(), request.selector.clone());
        {
            let cache = self.logos.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(hit) = cache.get(&key).filter(|hit| hit.expires > now) {
                return hit.logo.clone().map_err(Failure::Refused);
            }
        }
        let outcome = bimi::discover(
            &*self.dns,
            &*self.https,
            &*self.revocation,
            &self.roots,
            request,
            now,
        );
        // A lookup that may succeed later is not remembered.
        let remembered = match &outcome {
            Ok(logo) => Some(Ok(logo.clone())),
            Err(Failure::Refused(refused)) => Some(Err(refused.clone())),
            Err(Failure::Retry(_)) => None,
        };
        if let Some(logo) = remembered {
            let mut cache = self.logos.lock().unwrap_or_else(PoisonError::into_inner);
            if cache.len() >= LOGO_CACHE {
                cache.retain(|_, entry| entry.expires > now);
            }
            if cache.len() >= LOGO_CACHE
                && let Some(oldest) = cache
                    .iter()
                    .min_by_key(|(_, entry)| entry.expires)
                    .map(|(key, _)| key.clone())
            {
                cache.remove(&oldest);
            }
            cache.insert(
                key,
                Cached {
                    expires: now.saturating_add(LOGO_TTL),
                    logo,
                },
            );
        }
        outcome
    }
}

impl MailAuth for Authenticator {
    fn reported_authentication(
        &self,
        raw: &[u8],
        receiving: &[String],
    ) -> Vec<ReportedAuthentication> {
        Message::parse(raw)
            .map(|message| {
                let block = received::block(&message, receiving, &received::unconfirmed);
                results::trusted(&block, receiving)
            })
            .unwrap_or_default()
    }

    fn authenticate(
        &self,
        raw: &[u8],
        receiving: &[String],
        arrived_at: Option<i64>,
    ) -> MessageAuthentication {
        let now = self.now();
        let Some(message) = Message::parse(raw) else {
            return unreadable();
        };
        let block = received::block(&message, receiving, &received::unconfirmed);
        let times = block.times(arrived_at, now);
        let mut keys = Keys::new(&*self.dns, dkim::MAX_LOOKUPS);
        let dkim: Vec<_> = dkim::verify(&message, times, &mut keys, |_| true)
            .into_iter()
            .map(|checked| checked.result)
            .collect();
        let arc = arc::validate(&message, times, &mut keys);
        let reported = results::trusted(&block, receiving);
        // The server's own SPF report outranks a check made from the
        // message, which only approximates the connection it saw.
        let spf = if reported.iter().any(|server| server.spf.is_some()) {
            None
        } else {
            spf::message(&message, receiving, &*self.dns, now)
        };
        let shown = fluxmail_engine::parse::from_addresses(raw);
        let dmarc = dmarc::evaluate(&message, &shown, &dkim, &reported, spf.as_ref(), &*self.dns);
        MessageAuthentication {
            dkim,
            arc,
            reported,
            dmarc,
            spf,
            arrived: received::arrived(&message, receiving),
        }
    }

    fn sender_logo(
        &self,
        raw: &[u8],
        authentication: &MessageAuthentication,
    ) -> Result<Option<SenderLogo>, RemoteError> {
        let Some(message) = Message::parse(raw) else {
            return Ok(None);
        };
        let request = match bimi::request(&message, authentication) {
            Ok(request) => request,
            Err(refused) => {
                log::debug!("no sender logo: {refused}");
                return Ok(None);
            }
        };
        match self.logo(&request, self.now()) {
            Ok(logo) => Ok(Some(sender_logo(logo))),
            Err(Failure::Refused(refused)) => {
                log::debug!("no sender logo for {}: {refused}", request.author);
                Ok(None)
            }
            Err(Failure::Retry(error)) => Err(error),
        }
    }

    fn create_dkim_key(&self, source: &DkimKeySource) -> Result<NewDkimKey, MailAuthError> {
        let (algorithm, private_key, record) = match source {
            DkimKeySource::Generate(algorithm) => {
                let (private_key, record) = dkim::new_key(*algorithm)?;
                (*algorithm, private_key, record)
            }
            DkimKeySource::Import { private_key } => dkim::import_key(private_key)?,
        };
        Ok(NewDkimKey {
            algorithm,
            private_key,
            record,
        })
    }

    fn dkim_sign(&self, raw: &[u8], signer: &DkimSigner<'_>) -> Result<Vec<u8>, MailAuthError> {
        dkim::sign(raw, signer, self.now())
    }

    fn dkim_publication(&self, name: &str, record: &str) -> Result<DkimPublication, RemoteError> {
        let records = self.dns.txt(&format!("{name}."))?;
        Ok(dkim::publication(&records, record))
    }
}

fn sender_logo(logo: Logo) -> SenderLogo {
    let certificate: Option<MarkCertificate> = match logo.evidence {
        Evidence::Valid(certificate) => Some(certificate),
        Evidence::Absent => None,
        Evidence::Refused(refused) => {
            log::debug!(
                "the evidence document of {} is refused: {refused}",
                logo.domain
            );
            None
        }
    };
    SenderLogo {
        domain: logo.domain,
        selector: logo.selector,
        svg: logo.svg.into_bytes().into(),
        verified: certificate.is_some(),
        certificate,
    }
}

/// What a message that is not well-formed RFC 5322 gets.
fn unreadable() -> MessageAuthentication {
    let reason = "the message is not well-formed";
    MessageAuthentication {
        dkim: Vec::new(),
        arc: ArcResult {
            result: AuthVerdict::None,
            instances: 0,
            failed_instance: None,
            reason: Some(reason.to_owned()),
            sealers: Vec::new(),
        },
        reported: Vec::new(),
        dmarc: DmarcResult {
            result: AuthVerdict::None,
            reason: Some(reason.to_owned()),
            from_domain: None,
            record_domain: None,
            policy: None,
            subdomain_policy: None,
            non_existent_subdomain_policy: None,
            psd: DmarcPsd::Unspecified,
            testing: false,
            organizational_domain: None,
            effective_policy: None,
            percent: None,
            dkim_alignment: DmarcAlignment::Relaxed,
            spf_alignment: DmarcAlignment::Relaxed,
            dkim_aligned: false,
            spf_aligned: false,
            unsigned_tail: false,
            several_from: false,
        },
        spf: None,
        arrived: true,
    }
}

/// Checks list header coverage against a DKIM public key discovered
/// through DNS.
pub struct DkimListVerifier {
    clock: Arc<dyn Clock>,
    dns: Arc<dyn Dns>,
}

impl DkimListVerifier {
    pub fn new(clock: Arc<dyn Clock>, dns: Arc<dyn Dns>) -> Self {
        Self { clock, dns }
    }
}

impl ListVerifier for DkimListVerifier {
    fn permits_one_click(
        &self,
        raw: &[u8],
        receiving: &[String],
        arrived_at: Option<i64>,
    ) -> Result<bool, RemoteError> {
        list::permits_one_click(
            raw,
            receiving,
            arrived_at,
            u64::try_from(self.clock.now()).unwrap_or_default(),
            &*self.dns,
        )
    }
}

#[cfg(test)]
mod tests;
