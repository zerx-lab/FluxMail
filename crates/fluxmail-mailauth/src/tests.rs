use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use fluxmail_engine::RemoteErrorKind;
use fluxmail_proto::{DkimAlgorithm, DmarcPolicy, DmarcPsd, SpfIdentity, SpfVerdict};
use rcgen::{
    BasicConstraints, CertificateParams, CertificateRevocationListParams, CrlDistributionPoint,
    CustomExtension, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyIdMethod,
    KeyPair, KeyUsagePurpose, RevocationReason, RevokedCertParams, SerialNumber, date_time_ymd,
};
use ring::signature::{Ed25519KeyPair, KeyPair as _};
use sha2::{Digest, Sha256};

use super::*;
use crate::bimi::{EvidenceRefused, Refused};

const NOW: i64 = 1_800_000_000;
const BODY: &str = "Hello\r\n";

struct At(i64);

impl Clock for At {
    fn now(&self) -> i64 {
        self.0
    }
}

/// DNS answering from memory. Names are compared without case and without
/// the trailing dot.
#[derive(Default)]
pub(crate) struct Zone(Mutex<Records>);

#[derive(Default)]
struct Records {
    txt: HashMap<String, Vec<String>>,
    addresses: HashMap<String, Vec<IpAddr>>,
    exchangers: HashMap<String, Vec<(u16, String)>>,
    /// By reverse zone name.
    pointers: HashMap<String, Vec<String>>,
    aliases: HashMap<String, String>,
    /// Names that exist without any record.
    present: HashSet<String>,
    /// Names whose queries time out; the flag says TXT queries do too.
    broken: HashMap<String, bool>,
    asked: Vec<String>,
}

fn key(name: &str) -> String {
    name.trim_end_matches('.').to_ascii_lowercase()
}

impl Zone {
    pub(crate) fn put(&self, name: &str, record: &str) {
        self.0
            .lock()
            .unwrap()
            .txt
            .entry(key(name))
            .or_default()
            .push(record.to_owned());
    }

    /// Forgets the TXT records at `name`.
    pub(crate) fn remove(&self, name: &str) {
        self.0.lock().unwrap().txt.remove(&key(name));
    }

    pub(crate) fn address(&self, name: &str, ip: &str) {
        self.0
            .lock()
            .unwrap()
            .addresses
            .entry(key(name))
            .or_default()
            .push(ip.parse().unwrap());
    }

    pub(crate) fn exchanger(&self, name: &str, preference: u16, host: &str) {
        self.0
            .lock()
            .unwrap()
            .exchangers
            .entry(key(name))
            .or_default()
            .push((preference, host.to_owned()));
    }

    /// A reverse record at the reverse zone name `reverse`.
    pub(crate) fn pointer_at(&self, reverse: &str, host: &str) {
        self.0
            .lock()
            .unwrap()
            .pointers
            .entry(key(reverse))
            .or_default()
            .push(host.to_owned());
    }

    pub(crate) fn alias(&self, name: &str, target: &str) {
        self.0
            .lock()
            .unwrap()
            .aliases
            .insert(key(name), key(target));
    }

    /// `name` exists but has no record.
    pub(crate) fn declare(&self, name: &str) {
        self.0.lock().unwrap().present.insert(key(name));
    }

    /// Queries for `name` time out; `with_txt` includes the TXT ones.
    pub(crate) fn time_out(&self, name: &str, with_txt: bool) {
        self.0.lock().unwrap().broken.insert(key(name), with_txt);
    }

    /// Every query for `name` times out.
    pub(crate) fn break_name(&self, name: &str) {
        self.time_out(name, true);
    }

    pub(crate) fn clear(&self) {
        *self.0.lock().unwrap() = Records::default();
    }

    /// The names asked for so far, in order, as `kind name`.
    pub(crate) fn asked(&self) -> Vec<String> {
        self.0.lock().unwrap().asked.clone()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Txt,
    Address,
    Exchanger,
    Pointer,
    Exists,
}

impl Records {
    /// Follows aliases to the name that holds the records; a loop or a timeout
    /// is an error.
    fn resolve(&mut self, name: &str, kind: Kind) -> Result<String, RemoteError> {
        let mut name = key(name);
        self.asked.push(format!(
            "{} {name}",
            match kind {
                Kind::Txt => "txt",
                Kind::Address => "address",
                Kind::Exchanger => "mx",
                Kind::Pointer => "ptr",
                Kind::Exists => "exists",
            }
        ));
        for _ in 0..8 {
            if let Some(with_txt) = self.broken.get(&name)
                && (*with_txt || kind != Kind::Txt)
            {
                return Err(RemoteError::new(
                    RemoteErrorKind::Unreachable,
                    "DNS timeout",
                ));
            }
            match self.aliases.get(&name) {
                Some(target) if kind != Kind::Pointer => name.clone_from(target),
                _ => return Ok(name),
            }
        }
        Err(RemoteError::new(RemoteErrorKind::Unreachable, "CNAME loop"))
    }
}

impl Dns for Zone {
    fn txt(&self, name: &str) -> Result<Vec<String>, RemoteError> {
        let mut zone = self.0.lock().unwrap();
        let name = zone.resolve(name, Kind::Txt)?;
        Ok(zone.txt.get(&name).cloned().unwrap_or_default())
    }

    fn a(&self, name: &str) -> Result<Vec<Ipv4Addr>, RemoteError> {
        let mut zone = self.0.lock().unwrap();
        let name = zone.resolve(name, Kind::Address)?;
        Ok(zone
            .addresses
            .get(&name)
            .into_iter()
            .flatten()
            .filter_map(|ip| match ip {
                IpAddr::V4(ip) => Some(*ip),
                IpAddr::V6(_) => None,
            })
            .collect())
    }

    fn aaaa(&self, name: &str) -> Result<Vec<Ipv6Addr>, RemoteError> {
        let mut zone = self.0.lock().unwrap();
        let name = zone.resolve(name, Kind::Address)?;
        Ok(zone
            .addresses
            .get(&name)
            .into_iter()
            .flatten()
            .filter_map(|ip| match ip {
                IpAddr::V6(ip) => Some(*ip),
                IpAddr::V4(_) => None,
            })
            .collect())
    }

    fn mx(&self, name: &str) -> Result<Vec<String>, RemoteError> {
        let mut zone = self.0.lock().unwrap();
        let name = zone.resolve(name, Kind::Exchanger)?;
        let mut exchangers = zone.exchangers.get(&name).cloned().unwrap_or_default();
        exchangers.sort_by_key(|(preference, _)| *preference);
        Ok(exchangers.into_iter().map(|(_, host)| host).collect())
    }

    fn ptr(&self, ip: IpAddr) -> Result<Vec<String>, RemoteError> {
        let mut zone = self.0.lock().unwrap();
        let name = zone.resolve(&crate::net::reverse_name(ip), Kind::Pointer)?;
        Ok(zone.pointers.get(&name).cloned().unwrap_or_default())
    }

    fn exists(&self, name: &str) -> Result<bool, RemoteError> {
        let mut zone = self.0.lock().unwrap();
        let name = zone.resolve(name, Kind::Exists)?;
        let below = format!(".{name}");
        let names = zone
            .txt
            .keys()
            .chain(zone.addresses.keys())
            .chain(zone.exchangers.keys())
            .chain(zone.pointers.keys())
            .chain(zone.aliases.keys())
            .chain(zone.present.iter());
        Ok(names
            .into_iter()
            .any(|owner| *owner == name || owner.ends_with(&below)))
    }
}

/// HTTPS answering from memory; it records what was asked.
#[derive(Default)]
struct Web {
    documents: Mutex<HashMap<String, Result<Vec<u8>, RemoteErrorKind>>>,
    asked: Mutex<Vec<(String, usize)>>,
}

impl Web {
    fn put(&self, url: &str, body: &[u8]) {
        self.documents
            .lock()
            .unwrap()
            .insert(url.to_owned(), Ok(body.to_vec()));
    }

    fn fail(&self, url: &str, kind: RemoteErrorKind) {
        self.documents
            .lock()
            .unwrap()
            .insert(url.to_owned(), Err(kind));
    }

    fn requests(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
}

impl Https for Web {
    fn get(&self, url: &str, limit: usize) -> Result<Vec<u8>, RemoteError> {
        self.asked.lock().unwrap().push((url.to_owned(), limit));
        match self.documents.lock().unwrap().get(url) {
            Some(Ok(body)) => Ok(body.clone()),
            Some(Err(kind)) => Err(RemoteError::new(*kind, "download failed")),
            None => Err(RemoteError::new(RemoteErrorKind::Protocol, "no such file")),
        }
    }
}

/// Revocation data answering from memory; it records what was asked, and
/// what an OCSP request held.
#[derive(Default)]
struct Revoker {
    lists: Mutex<HashMap<String, Vec<u8>>>,
    answers: Mutex<HashMap<String, Vec<u8>>>,
    asked: Mutex<Vec<String>>,
    requests: Mutex<Vec<Vec<u8>>>,
}

impl Revoker {
    fn list(&self, url: &str, der: &[u8]) {
        self.lists
            .lock()
            .unwrap()
            .insert(url.to_owned(), der.to_vec());
    }

    fn answer(&self, url: &str, der: &[u8]) {
        self.answers
            .lock()
            .unwrap()
            .insert(url.to_owned(), der.to_vec());
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

/// What a responder that is down gives.
fn down() -> RemoteError {
    RemoteError::new(RemoteErrorKind::Unreachable, "the responder is down")
}

impl RevocationSource for Revoker {
    fn crl(&self, url: &str, _limit: usize) -> Result<Vec<u8>, RemoteError> {
        self.asked.lock().unwrap().push(format!("crl {url}"));
        self.lists
            .lock()
            .unwrap()
            .get(url)
            .cloned()
            .ok_or_else(down)
    }

    fn ocsp(&self, url: &str, request: &[u8], _limit: usize) -> Result<Vec<u8>, RemoteError> {
        self.asked.lock().unwrap().push(format!("ocsp {url}"));
        self.requests.lock().unwrap().push(request.to_vec());
        self.answers
            .lock()
            .unwrap()
            .get(url)
            .cloned()
            .ok_or_else(down)
    }
}

struct World {
    zone: Arc<Zone>,
    web: Arc<Web>,
    revocation: Arc<Revoker>,
    auth: Authenticator,
}

fn world() -> World {
    let zone = Arc::new(Zone::default());
    let web = Arc::new(Web::default());
    let revocation = Arc::new(Revoker::default());
    let auth = Authenticator::new(
        Arc::new(At(NOW)),
        zone.clone(),
        web.clone(),
        revocation.clone(),
    );
    World {
        zone,
        web,
        revocation,
        auth,
    }
}

/// The hosts of the account's receiving infrastructure.
fn receiving() -> Vec<String> {
    vec!["imap.recv.test".to_owned()]
}

fn mail(extra: &str, from: &str, body: &str) -> Vec<u8> {
    format!(
        "{extra}From: {from}\r\nTo: ada@recv.test\r\nSubject: Hello\r\nDate: Tue, 01 Dec 2026 10:00:00 +0000\r\nMessage-ID: <1@example.test>\r\nMIME-Version: 1.0\r\nContent-Type: text/plain\r\n\r\n{body}"
    )
    .into_bytes()
}

fn text(raw: &[u8]) -> String {
    String::from_utf8(raw.to_vec()).unwrap()
}

/// Generates a key for `algorithm`, publishes its record and signs `raw`
/// with it.
fn sign(w: &World, raw: &[u8], domain: &str, selector: &str, algorithm: DkimAlgorithm) -> Vec<u8> {
    let key = w
        .auth
        .create_dkim_key(&DkimKeySource::Generate(algorithm))
        .unwrap();
    w.zone
        .put(&format!("{selector}._domainkey.{domain}."), &key.record);
    w.auth
        .dkim_sign(
            raw,
            &DkimSigner {
                domain,
                selector,
                algorithm,
                private_key: &key.private_key,
            },
        )
        .unwrap()
}

fn check(w: &World, raw: &[u8]) -> MessageAuthentication {
    w.auth.authenticate(raw, &receiving(), None)
}

// ---------------------------------------------------------------- DKIM

fn round_trip(algorithm: DkimAlgorithm, name: &str) {
    let w = world();
    w.zone.put("_dmarc.example.test.", "v=DMARC1; p=reject");
    let signed = sign(
        &w,
        &mail("", "Ada <ada@example.test>", BODY),
        "example.test",
        "mail",
        algorithm,
    );
    let result = check(&w, &signed);
    let [signature] = result.dkim.as_slice() else {
        panic!("expected one signature, got {:?}", result.dkim);
    };
    assert_eq!(signature.result, AuthVerdict::Pass, "{signature:?}");
    assert_eq!(signature.algorithm, name);
    assert_eq!(signature.domain, "example.test");
    assert_eq!(signature.selector, "mail");
    for covered in [
        "from",
        "to",
        "subject",
        "date",
        "message-id",
        "mime-version",
        "content-type",
    ] {
        assert!(
            signature.signed_headers.iter().any(|name| name == covered),
            "{covered} is not covered: {:?}",
            signature.signed_headers
        );
    }
    assert!(
        !signature
            .signed_headers
            .iter()
            .any(|name| name == "x-other")
    );
    assert_eq!(result.dmarc.result, AuthVerdict::Pass);
    assert!(result.dmarc.dkim_aligned);
}

#[test]
fn an_ed25519_signature_round_trips() {
    round_trip(DkimAlgorithm::Ed25519, "ed25519-sha256");
}

#[test]
fn an_rsa_signature_round_trips() {
    round_trip(DkimAlgorithm::Rsa, "rsa-sha256");
}

#[test]
fn from_is_signed_once_more_than_it_occurs() {
    let w = world();
    let signed = text(&sign(
        &w,
        &mail("", "ada@example.test", BODY),
        "example.test",
        "mail",
        DkimAlgorithm::Ed25519,
    ));
    let field: String = signed
        .split("\r\n")
        .take_while(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("")
        .replace(' ', "");
    let covered = field
        .split(';')
        .find_map(|tag| tag.strip_prefix("h="))
        .unwrap();
    assert_eq!(covered.matches("from").count(), 2, "{covered}");
    assert!(covered.starts_with("from:from:"), "{covered}");
}

#[test]
fn a_changed_body_fails_the_body_hash() {
    let w = world();
    let signed = text(&sign(
        &w,
        &mail("", "ada@example.test", BODY),
        "example.test",
        "mail",
        DkimAlgorithm::Ed25519,
    ));
    let tampered = signed.replace("Hello", "Hellp");
    let result = check(&w, tampered.as_bytes());
    let [signature] = result.dkim.as_slice() else {
        panic!("expected one signature");
    };
    assert_eq!(signature.result, AuthVerdict::Fail);
    assert!(signature.reason.as_deref().unwrap().contains("body hash"));
}

#[test]
fn a_changed_signed_header_fails_the_signature() {
    let w = world();
    let signed = text(&sign(
        &w,
        &mail("", "ada@example.test", BODY),
        "example.test",
        "mail",
        DkimAlgorithm::Ed25519,
    ));
    let tampered = signed.replace("Subject: Hello", "Subject: Hallo");
    let result = check(&w, tampered.as_bytes());
    assert_eq!(result.dkim[0].result, AuthVerdict::Fail);
    assert!(
        result.dkim[0]
            .reason
            .as_deref()
            .unwrap()
            .contains("did not verify")
    );
}

#[test]
fn a_second_from_header_added_after_signing_breaks_the_signature() {
    let w = world();
    let signed = text(&sign(
        &w,
        &mail("", "ada@example.test", BODY),
        "example.test",
        "mail",
        DkimAlgorithm::Ed25519,
    ));
    let forged = format!("From: boss@example.test\r\n{signed}");
    let result = check(&w, forged.as_bytes());
    assert_eq!(result.dkim[0].result, AuthVerdict::Fail);
}

#[test]
fn an_unpublished_key_is_a_permanent_error() {
    let w = world();
    let signed = sign(
        &w,
        &mail("", "ada@example.test", BODY),
        "example.test",
        "mail",
        DkimAlgorithm::Ed25519,
    );
    w.zone.clear();
    assert_eq!(check(&w, &signed).dkim[0].result, AuthVerdict::PermError);
}

#[test]
fn a_failed_key_lookup_is_a_temporary_error_not_a_verdict() {
    let w = world();
    let signed = sign(
        &w,
        &mail("", "ada@example.test", BODY),
        "example.test",
        "mail",
        DkimAlgorithm::Ed25519,
    );
    w.zone.break_name("mail._domainkey.example.test.");
    assert_eq!(check(&w, &signed).dkim[0].result, AuthVerdict::TempError);
}

#[test]
fn a_message_without_a_signature_has_no_results() {
    let w = world();
    let result = check(&w, &mail("", "ada@example.test", BODY));
    assert!(result.dkim.is_empty());
    assert_eq!(result.arc.result, AuthVerdict::None);
    assert_eq!(result.dmarc.result, AuthVerdict::None);
}

#[test]
fn an_imported_key_publishes_the_record_it_was_generated_with() {
    let w = world();
    let made = w
        .auth
        .create_dkim_key(&DkimKeySource::Generate(DkimAlgorithm::Ed25519))
        .unwrap();
    assert!(made.private_key.contains("BEGIN PRIVATE KEY"));
    assert!(made.record.starts_with("v=DKIM1; k=ed25519; p="));
    let imported = w
        .auth
        .create_dkim_key(&DkimKeySource::Import {
            private_key: made.private_key.clone(),
        })
        .unwrap();
    assert_eq!(imported.algorithm, DkimAlgorithm::Ed25519);
    assert_eq!(imported.record, made.record);
}

#[test]
fn a_dkim_record_counts_as_published_only_with_the_identitys_own_key() {
    let w = world();
    let record = |algorithm| {
        w.auth
            .create_dkim_key(&DkimKeySource::Generate(algorithm))
            .unwrap()
            .record
    };
    let own = record(DkimAlgorithm::Ed25519);
    let name = "mail._domainkey.example.test";
    let check = || w.auth.dkim_publication(name, &own);
    assert_eq!(check(), Ok(DkimPublication::Missing));

    // DNS hosts keep the text but not always its spacing.
    let respaced = own.replace("; ", ";").replace("p=", "p= ");
    w.zone.put(name, &respaced);
    assert_eq!(check(), Ok(DkimPublication::Published));

    // Receivers refuse a name with two records.
    w.zone.put(name, &own);
    assert_eq!(check(), Ok(DkimPublication::Different));

    for other in [
        record(DkimAlgorithm::Ed25519),
        "v=DKIM1; k=ed25519; p=".to_owned(),
        own.replace("; ", " "),
    ] {
        w.zone.remove(name);
        w.zone.put(name, &other);
        assert_eq!(check(), Ok(DkimPublication::Different), "{other}");
    }

    w.zone.break_name(name);
    assert_eq!(check().unwrap_err().kind, RemoteErrorKind::Unreachable);
}

#[test]
fn a_key_that_is_not_a_private_key_is_refused() {
    let w = world();
    let error = w
        .auth
        .create_dkim_key(&DkimKeySource::Import {
            private_key: "not a key".to_owned(),
        })
        .err()
        .unwrap();
    assert!(matches!(error, MailAuthError::Invalid(_)), "{error}");
}

#[test]
fn signing_refuses_a_domain_that_is_not_a_dns_name() {
    let w = world();
    let key = w
        .auth
        .create_dkim_key(&DkimKeySource::Generate(DkimAlgorithm::Ed25519))
        .unwrap();
    let error = w
        .auth
        .dkim_sign(
            &mail("", "ada@example.test", BODY),
            &DkimSigner {
                domain: "bad domain;x=1",
                selector: "mail",
                algorithm: DkimAlgorithm::Ed25519,
                private_key: &key.private_key,
            },
        )
        .err()
        .unwrap();
    assert!(matches!(error, MailAuthError::Invalid(_)), "{error}");
}

// ------------------------------------------------- hand-signed fixtures

fn ed_key() -> Ed25519KeyPair {
    Ed25519KeyPair::from_seed_unchecked(&[23; 32]).unwrap()
}

fn ed_record() -> String {
    format!(
        "v=DKIM1; k=ed25519; p={}",
        STANDARD.encode(ed_key().public_key().as_ref())
    )
}

/// `name: <tags>b=<signature>` over `covered` (canonical lines) followed by
/// the field itself with an empty `b=`.
fn sign_field(name: &str, tags: &str, covered: &str) -> String {
    let unsigned = format!("{tags}b=");
    let data = format!("{covered}{}:{unsigned}", name.to_ascii_lowercase());
    let signature = ed_key().sign(&Sha256::digest(data.as_bytes()));
    format!(
        "{name}: {unsigned}{}\r\n",
        STANDARD.encode(signature.as_ref())
    )
}

/// A field in relaxed canonical form, as the header hash takes it.
fn canon(field: &str) -> String {
    let (name, value) = field.trim_end().split_once(':').unwrap();
    format!("{}:{}\r\n", name.to_ascii_lowercase(), value.trim())
}

fn body_hash(body: &str) -> String {
    STANDARD.encode(Sha256::digest(body.as_bytes()))
}

/// A message with one hand-made DKIM signature by `domain` covering `h`.
fn dkim_signed(
    extra: &str,
    domain: &str,
    from: &str,
    h: &[&str],
    values: &[(&str, &str)],
    body: &str,
) -> Vec<u8> {
    let lookup = |name: &str| {
        values
            .iter()
            .find(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
            .map(|(_, value)| *value)
            .unwrap()
    };
    let covered: String = h
        .iter()
        .map(|name| canon(&format!("{name}:{}", lookup(name))))
        .collect();
    let tags = format!(
        "v=1; a=ed25519-sha256; c=relaxed/relaxed; d={domain}; s=fixed; t={NOW}; h={}; bh={}; ",
        h.join(":"),
        body_hash(body)
    );
    let signature = sign_field("DKIM-Signature", &tags, &covered);
    let headers: String = values
        .iter()
        .map(|(name, value)| format!("{name}: {value}\r\n"))
        .collect();
    let _ = from;
    format!("{signature}{extra}{headers}\r\n{body}").into_bytes()
}

// ----------------------------------------------------------------- ARC

fn arc_headers() -> String {
    "From: sender@example.test\r\nTo: ada@recv.test\r\nSubject: Hi\r\n".to_owned()
}

fn arc_covered() -> String {
    "from:sender@example.test\r\nto:ada@recv.test\r\nsubject:Hi\r\n".to_owned()
}

/// A message sealed by `sets` ARC instances, all by the same fixed key.
fn arc_message(sets: u32, body: &str) -> String {
    let mut chain = String::new();
    let mut seals = String::new();
    let mut previous = String::new();
    for instance in 1..=sets {
        let results = format!(
            "ARC-Authentication-Results: i={instance}; mx.relay.test; spf=pass smtp.mailfrom=example.test\r\n"
        );
        let message_signature = sign_field(
            "ARC-Message-Signature",
            &format!(
                "i={instance}; a=ed25519-sha256; c=relaxed/relaxed; d=relay.test; s=arc; t={NOW}; h=from:to:subject; bh={}; ",
                body_hash(body)
            ),
            &arc_covered(),
        );
        let cv = if instance == 1 { "none" } else { "pass" };
        let covered = format!("{previous}{}{}", canon(&results), canon(&message_signature));
        let seal = sign_field(
            "ARC-Seal",
            &format!("i={instance}; a=ed25519-sha256; t={NOW}; cv={cv}; d=relay.test; s=arc; "),
            &covered,
        );
        previous = format!("{covered}{}", canon(&seal));
        // Newer sets go on top.
        chain = format!("{seal}{message_signature}{results}{chain}");
        seals.clear();
    }
    format!("{chain}{}\r\n{body}", arc_headers())
}

fn arc_world() -> World {
    let w = world();
    w.zone.put("arc._domainkey.relay.test.", &ed_record());
    w
}

#[test]
fn a_valid_arc_chain_passes() {
    let w = arc_world();
    for sets in [1, 2] {
        let result = check(&w, arc_message(sets, BODY).as_bytes());
        assert_eq!(result.arc.result, AuthVerdict::Pass, "{:?}", result.arc);
        assert_eq!(result.arc.instances, sets);
        assert_eq!(result.arc.sealers, vec!["relay.test"; sets as usize]);
        assert_eq!(result.arc.failed_instance, None);
    }
}

#[test]
fn a_body_changed_after_sealing_breaks_the_chain() {
    let w = arc_world();
    let sealed = arc_message(1, BODY).replace("Hello", "Hellp");
    let result = check(&w, sealed.as_bytes());
    assert_eq!(result.arc.result, AuthVerdict::Fail);
    assert_eq!(result.arc.failed_instance, Some(1));
    assert!(result.arc.reason.as_deref().unwrap().contains("body hash"));
}

#[test]
fn an_arc_results_field_changed_after_sealing_breaks_the_seal() {
    let w = arc_world();
    let sealed = arc_message(1, BODY).replace("spf=pass", "spf=fail");
    let result = check(&w, sealed.as_bytes());
    assert_eq!(result.arc.result, AuthVerdict::Fail);
    assert_eq!(result.arc.failed_instance, Some(1));
}

#[test]
fn a_seal_that_recorded_a_failed_chain_fails_the_chain() {
    let w = arc_world();
    let sealed = arc_message(1, BODY).replace("cv=none", "cv=fail");
    let result = check(&w, sealed.as_bytes());
    assert_eq!(result.arc.result, AuthVerdict::Fail);
}

#[test]
fn the_first_seal_may_not_claim_a_passing_chain() {
    let w = arc_world();
    let sealed = arc_message(1, BODY).replace("cv=none", "cv=pass");
    assert_eq!(check(&w, sealed.as_bytes()).arc.result, AuthVerdict::Fail);
}

#[test]
fn a_chain_with_a_missing_set_fails() {
    let w = arc_world();
    let sealed = arc_message(2, BODY);
    // Drop the first set's seal.
    let without: String = sealed
        .split_inclusive("\r\n")
        .filter(|line| !(line.starts_with("ARC-Seal: i=1;")))
        .collect();
    let result = check(&w, without.as_bytes());
    assert_eq!(result.arc.result, AuthVerdict::Fail);
}

#[test]
fn an_arc_key_that_cannot_be_looked_up_is_a_temporary_error() {
    let w = arc_world();
    w.zone.break_name("arc._domainkey.relay.test.");
    let result = check(&w, arc_message(1, BODY).as_bytes());
    assert_eq!(result.arc.result, AuthVerdict::TempError);
}

// ------------------------------------------- Authentication-Results

const REPORT: &str = "Authentication-Results: mx.recv.test; spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test header.s=s1; dmarc=pass header.from=example.test\r\n";
const OWN_HOP: &str =
    "Received: by mx.recv.test with ESMTP id 7; Tue, 01 Dec 2026 10:00:01 +0000\r\n";
const UPSTREAM_HOP: &str = "Received: from relay.example.test by mx.upstream.test with SMTP; Tue, 01 Dec 2026 10:00:00 +0000\r\n";

#[test]
fn the_receiving_servers_report_is_read() {
    let w = world();
    let raw = mail(
        &format!("{REPORT}{OWN_HOP}{UPSTREAM_HOP}"),
        "ada@example.test",
        BODY,
    );
    let result = check(&w, &raw);
    let [report] = result.reported.as_slice() else {
        panic!("expected one report: {:?}", result.reported);
    };
    assert_eq!(report.authserv_id, "mx.recv.test");
    let spf = report.spf.as_ref().unwrap();
    assert_eq!(spf.result, SpfVerdict::Pass);
    assert_eq!(spf.domain.as_deref(), Some("example.test"));
    assert_eq!(report.dkim.len(), 1);
    assert_eq!(report.dkim[0].result, AuthVerdict::Pass);
    assert_eq!(report.dkim[0].domain.as_deref(), Some("example.test"));
    assert_eq!(report.dkim[0].selector.as_deref(), Some("s1"));
    assert_eq!(report.dmarc, Some(AuthVerdict::Pass));
}

#[test]
fn a_report_written_upstream_of_the_receiving_server_is_ignored() {
    let w = world();
    // The forged field sits below a hop that another server wrote.
    let raw = mail(
        &format!("{OWN_HOP}{UPSTREAM_HOP}{REPORT}"),
        "ada@example.test",
        BODY,
    );
    assert!(check(&w, &raw).reported.is_empty());
}

#[test]
fn a_report_that_names_a_foreign_authserv_id_is_ignored() {
    let w = world();
    let forged = REPORT.replace("mx.recv.test", "mx.evil.test");
    let raw = mail(
        &format!("{forged}{OWN_HOP}{UPSTREAM_HOP}"),
        "ada@example.test",
        BODY,
    );
    assert!(check(&w, &raw).reported.is_empty());
}

#[test]
fn a_report_with_no_receiving_hop_above_it_is_ignored() {
    let w = world();
    let raw = mail(&format!("{UPSTREAM_HOP}{REPORT}"), "ada@example.test", BODY);
    assert!(check(&w, &raw).reported.is_empty());
}

#[test]
fn an_internal_hop_does_not_end_the_receiving_block() {
    let w = world();
    let internal = "Received: by 10.0.0.5 with SMTP id 3; Tue, 01 Dec 2026 10:00:02 +0000\r\n";
    let raw = mail(
        &format!("{REPORT}{internal}{OWN_HOP}{UPSTREAM_HOP}"),
        "ada@example.test",
        BODY,
    );
    assert_eq!(check(&w, &raw).reported.len(), 1);
}

#[test]
fn a_forged_report_above_the_receiving_block_cannot_beat_the_servers_own() {
    let w = world();
    // Two fields claim the server's name; the topmost is the one it wrote.
    let forged = REPORT.replace("spf=pass", "spf=fail");
    let raw = mail(
        &format!("{REPORT}{forged}{OWN_HOP}{UPSTREAM_HOP}"),
        "ada@example.test",
        BODY,
    );
    let result = check(&w, &raw);
    assert_eq!(result.reported.len(), 1);
    assert_eq!(
        result.reported[0].spf.as_ref().unwrap().result,
        SpfVerdict::Pass
    );
}

/// What an attacker who connects to the border server directly puts at the
/// top of the message, where the next field above is the server's own.
fn forged_report(authserv_id: &str) -> String {
    format!(
        "Authentication-Results: {authserv_id}; spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass\r\n"
    )
}

#[test]
fn nothing_the_sender_writes_below_the_border_becomes_a_pass() {
    let own_pass = "Received: from mail.example.test (mail.example.test [198.51.100.9])\r\n\tby mx.recv.test with ESMTP id 1; Tue, 01 Dec 2026 09:00:00 +0000\r\n";
    // The client says the name of a host of the infrastructure.
    let posing = "Received: from mx2.recv.test (unknown [192.0.2.5])\r\n\tby mx.recv.test with ESMTP id 7; Tue, 01 Dec 2026 10:00:01 +0000\r\n";
    let servers_fail =
        "Authentication-Results: mx.recv.test; spf=fail smtp.mailfrom=example.test\r\n";
    for id in ["mx.recv.test", "other.recv.test", "recv.test"] {
        let forged = forged_report(id);
        for headers in [
            format!("{OWN_HOP}{forged}"),
            format!("{OWN_HOP}{forged}{own_pass}"),
            format!("{RETURN_PATH}{BORDER_HOP}{forged}"),
            format!("{RETURN_PATH}{BORDER_HOP}{forged}{own_pass}"),
            format!("{RETURN_PATH}{posing}{forged}{own_pass}"),
            format!("{servers_fail}{RETURN_PATH}{BORDER_HOP}{forged}{own_pass}"),
            // No field of the infrastructure at all.
            forged.clone(),
            format!("{forged}{UPSTREAM_HOP}"),
        ] {
            // Only 198.51.100.9 may send for the domain.
            let w = spf_world("v=spf1 ip4:198.51.100.9 -all");
            let raw = mail(&headers, "ada@example.test", BODY);
            let result = check(&w, &raw);
            assert_eq!(result.dmarc.result, AuthVerdict::Fail, "{headers}");
            let seen: Vec<_> = result
                .reported
                .iter()
                .filter_map(|report| report.spf.as_ref())
                .map(|spf| spf.result)
                .collect();
            assert!(!seen.contains(&SpfVerdict::Pass), "{headers}");
            assert_eq!(
                w.auth.reported_authentication(&raw, &receiving()),
                result.reported,
                "{headers}"
            );
        }
    }
}

#[test]
fn the_topmost_report_with_an_spf_result_decides() {
    let w = spf_world("v=spf1 +all");
    let border_fail =
        "Authentication-Results: mx.recv.test; spf=fail smtp.mailfrom=example.test\r\n";
    let raw = mail(
        &format!(
            "Authentication-Results: filter.recv.test; dkim=none\r\n{border_fail}{}{RETURN_PATH}{BORDER_HOP}",
            forged_report("other.recv.test")
        ),
        "ada@example.test",
        BODY,
    );
    let result = check(&w, &raw);
    assert_eq!(result.reported.len(), 3);
    assert_eq!(result.dmarc.result, AuthVerdict::Fail);
}

/// The header block each provider writes on a message that `192.0.2.5` sent
/// for `bounce@example.test`, down to its border server's last field.
const GMAIL: &str = "Delivered-To: ann@gmail.com\r\nReceived: by 2002:a05:6402:1a4f:b0:5d0:1234:5678 with SMTP id s15csp1;\r\n        Tue, 01 Dec 2026 02:00:02 -0800 (PST)\r\nX-Received: by 2002:a17:906:4c1:b0:a9a:1:2 with SMTP id v1;\r\n        Tue, 01 Dec 2026 02:00:01 -0800 (PST)\r\nReturn-Path: <bounce@example.test>\r\nReceived: from relay.example.test (relay.example.test. [192.0.2.5])\r\n        by mx.google.com with ESMTPS id a1si1.1.2026.12.01.02.00.01\r\n        for <ann@gmail.com>;\r\n        Tue, 01 Dec 2026 02:00:01 -0800 (PST)\r\nReceived-SPF: pass (google.com: domain of bounce@example.test designates 192.0.2.5 as permitted sender) client-ip=192.0.2.5;\r\nAuthentication-Results: mx.google.com;\r\n       spf=pass (google.com: domain of bounce@example.test designates 192.0.2.5 as permitted sender) smtp.mailfrom=bounce@example.test;\r\n       dmarc=pass (p=REJECT sp=REJECT dis=NONE) header.from=example.test\r\n";
const FASTMAIL: &str = "Return-Path: <bounce@example.test>\r\nReceived: from compute1.internal (compute1.nyi.internal [10.202.2.41])\r\n\t by sloti1n01 (Cyrus 3.9.0-alpha0) with LMTPA;\r\n\t Tue, 01 Dec 2026 05:00:03 -0500\r\nReceived: from mx1 ([10.202.2.200])\r\n  by compute1.internal (MEProxy); Tue, 01 Dec 2026 05:00:02 -0500\r\nReceived: from mx1.messagingengine.com (localhost [127.0.0.1])\r\n    by mx1.messagingengine.com (Authentication Milter) with ESMTP\r\n    id 1.2; Tue, 01 Dec 2026 05:00:02 -0500\r\nAuthentication-Results: mx1.messagingengine.com;\r\n    dkim=none (no signatures found);\r\n    dmarc=pass policy.published-domain-policy=reject header.from=example.test;\r\n    spf=pass smtp.mailfrom=bounce@example.test smtp.helo=relay.example.test\r\nReceived: from relay.example.test (relay.example.test [192.0.2.5])\r\n\tby mx1.messagingengine.com (Postfix) with ESMTPS id 3\r\n\tfor <ann@fastmail.com>; Tue, 01 Dec 2026 05:00:01 -0500 (EST)\r\n";
/// Exchange Online writes a report without an `authserv-id`, which names
/// nobody: only a check made here, from its border hop, can tell.
const OUTLOOK: &str = "Received: from AM0PR05MB1111.eurprd05.prod.outlook.com (::1) by\r\n VI1PR05MB2222.eurprd05.prod.outlook.com with HTTPS; Tue, 1 Dec 2026 10:00:03 +0000\r\nReceived: from DB8PR04CA0011.eurprd04.prod.outlook.com (2603:10a6:10:110::21)\r\n by AM0PR05MB1111.eurprd05.prod.outlook.com (2603:10a6:208:fb::14) with\r\n Microsoft SMTP Server (version=TLS1_2) id 15.20.1; Tue, 1 Dec 2026 10:00:02 +0000\r\nReceived: from DB5EUR02FT011.eop-EUR02.prod.protection.outlook.com\r\n (2603:10a6:10:110:cafe::3a) by DB8PR04CA0011.outlook.office365.com\r\n (2603:10a6:10:110::21) with Microsoft SMTP Server id 15.20.1 via Frontend\r\n Transport; Tue, 1 Dec 2026 10:00:02 +0000\r\nAuthentication-Results: spf=pass (sender IP is 192.0.2.5)\r\n smtp.mailfrom=example.test; dkim=none; dmarc=pass header.from=example.test\r\nReceived: from relay.example.test (192.0.2.5) by\r\n DB5EUR02FT011.mail.protection.outlook.com (10.13.58.70) with Microsoft SMTP\r\n Server id 15.20.1 via Frontend Transport; Tue, 1 Dec 2026 10:00:01 +0000\r\n";

fn hosts(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn the_reports_gmail_and_fastmail_write_are_read_where_they_write_them() {
    for (block, receiving, id) in [
        (GMAIL, hosts(&["gmail.com", "google.com"]), "mx.google.com"),
        (
            FASTMAIL,
            hosts(&["fastmail.com", "messagingengine.com"]),
            "mx1.messagingengine.com",
        ),
    ] {
        // Neither the zone nor the sender's own fields matter: the server's
        // report does.
        let w = spf_world("v=spf1 -all");
        let raw = mail(
            &format!("{block}{}", forged_report("a.google.com")),
            "ada@example.test",
            BODY,
        );
        let result = w.auth.authenticate(&raw, &receiving, None);
        let ids: Vec<_> = result
            .reported
            .iter()
            .map(|report| report.authserv_id.as_str())
            .collect();
        assert_eq!(ids, [id]);
        assert_eq!(result.dmarc.result, AuthVerdict::Pass, "{id}");
        assert_eq!(result.spf, None);
        // When the server says fail, no field below it says otherwise.
        let failed = text(&raw).replacen("spf=pass", "spf=fail", 1);
        let result = w.auth.authenticate(failed.as_bytes(), &receiving, None);
        assert_eq!(result.dmarc.result, AuthVerdict::Fail, "{id}");
    }
}

#[test]
fn only_gmails_border_server_reports_below_its_own_hop() {
    let w = spf_world("v=spf1 -all");
    let receiving = hosts(&["gmail.com", "google.com"]);
    for block in [
        // Gmail's own report was taken away, and the sender's names another
        // host of Google.
        format!(
            "{}{}",
            GMAIL.split("Received-SPF").next().unwrap(),
            forged_report("smtp.google.com")
        ),
        // Another server of Google took the message.
        GMAIL.replace("by mx.google.com with", "by smtp.google.com with"),
    ] {
        let raw = mail(&block, "ada@example.test", BODY);
        let result = w.auth.authenticate(&raw, &receiving, None);
        assert!(result.reported.is_empty(), "{:?}", result.reported);
        assert_eq!(result.dmarc.result, AuthVerdict::Fail);
    }
}

#[test]
fn exchange_online_mail_is_checked_from_the_hop_that_took_it_in() {
    let receiving = hosts(&["outlook.com", "office365.com", "microsoft.com"]);
    let block = format!("{RETURN_PATH}{OUTLOOK}");
    let forged = "Received: from mail.example.test (198.51.100.9) by\r\n DB5EUR02FT011.mail.protection.outlook.com (10.13.58.70) with Microsoft SMTP\r\n Server id 15.20.1; Tue, 1 Dec 2026 09:00:00 +0000\r\n";
    let raw = mail(
        &format!("{block}{}{forged}", forged_report("mx.outlook.com")),
        "ada@example.test",
        BODY,
    );
    for (record, verdict) in [
        ("v=spf1 ip4:192.0.2.5 -all", AuthVerdict::Pass),
        ("v=spf1 ip4:198.51.100.9 -all", AuthVerdict::Fail),
    ] {
        let w = spf_world(record);
        let result = w.auth.authenticate(&raw, &receiving, None);
        assert!(result.reported.is_empty(), "{:?}", result.reported);
        assert_eq!(
            result.spf.unwrap().client_ip,
            "192.0.2.5".parse::<IpAddr>().unwrap()
        );
        assert_eq!(result.dmarc.result, verdict, "{record}");
    }
}

// --------------------------------------------------------------- DMARC

#[test]
fn trusted_spf_alone_aligns_with_the_from_domain() {
    let w = world();
    w.zone
        .put("_dmarc.example.test.", "v=DMARC1; p=quarantine; pct=100");
    let raw = mail(
        &format!("{REPORT}{OWN_HOP}"),
        "Ada <ada@example.test>",
        BODY,
    );
    let result = check(&w, &raw);
    assert_eq!(result.dmarc.result, AuthVerdict::Pass);
    assert!(result.dmarc.spf_aligned);
    assert!(!result.dmarc.dkim_aligned);
    assert_eq!(result.dmarc.policy, Some(DmarcPolicy::Quarantine));
    assert_eq!(result.dmarc.percent, Some(100));
    assert_eq!(result.dmarc.from_domain.as_deref(), Some("example.test"));
}

#[test]
fn spf_from_an_untrusted_report_does_not_count() {
    let w = world();
    w.zone.put("_dmarc.example.test.", "v=DMARC1; p=reject");
    let raw = mail(
        &format!("{OWN_HOP}{UPSTREAM_HOP}{REPORT}"),
        "ada@example.test",
        BODY,
    );
    let result = check(&w, &raw);
    assert_eq!(result.dmarc.result, AuthVerdict::Fail);
    assert!(!result.dmarc.spf_aligned);
}

#[test]
fn spf_for_another_domain_does_not_align() {
    let w = world();
    w.zone.put("_dmarc.example.test.", "v=DMARC1; p=reject");
    let report = REPORT.replace(
        "smtp.mailfrom=example.test",
        "smtp.mailfrom=bounce.other.test",
    );
    let raw = mail(&format!("{report}{OWN_HOP}"), "ada@example.test", BODY);
    assert_eq!(check(&w, &raw).dmarc.result, AuthVerdict::Fail);
}

#[test]
fn a_signature_by_an_unrelated_domain_passes_dkim_but_fails_dmarc() {
    let w = world();
    w.zone.put("_dmarc.example.test.", "v=DMARC1; p=reject");
    let signed = sign(
        &w,
        &mail("", "ada@example.test", BODY),
        "other.test",
        "mail",
        DkimAlgorithm::Ed25519,
    );
    let result = check(&w, &signed);
    assert_eq!(result.dkim[0].result, AuthVerdict::Pass);
    assert_eq!(result.dmarc.result, AuthVerdict::Fail);
    assert!(!result.dmarc.dkim_aligned);
}

#[test]
fn relaxed_alignment_accepts_a_signing_subdomain_and_strict_does_not() {
    for (record, expected, aligned) in [
        ("v=DMARC1; p=reject", AuthVerdict::Pass, true),
        ("v=DMARC1; p=reject; adkim=r", AuthVerdict::Pass, true),
        ("v=DMARC1; p=reject; adkim=s", AuthVerdict::Fail, false),
    ] {
        let w = world();
        w.zone.put("_dmarc.example.test.", record);
        let signed = sign(
            &w,
            &mail("", "ada@example.test", BODY),
            "mail.example.test",
            "mail",
            DkimAlgorithm::Ed25519,
        );
        let result = check(&w, &signed);
        assert_eq!(result.dmarc.result, expected, "{record}");
        assert_eq!(result.dmarc.dkim_aligned, aligned, "{record}");
    }
}

#[test]
fn a_failing_signature_does_not_align() {
    let w = world();
    w.zone.put("_dmarc.example.test.", "v=DMARC1; p=reject");
    let signed = text(&sign(
        &w,
        &mail("", "ada@example.test", BODY),
        "example.test",
        "mail",
        DkimAlgorithm::Ed25519,
    ))
    .replace("Hello", "Hellp");
    let result = check(&w, signed.as_bytes());
    assert_eq!(result.dmarc.result, AuthVerdict::Fail);
}

/// Signs `raw` for `example.test`, its `From` field and the first `length`
/// octets of its body, and appends `tail`.
fn sign_first(w: &World, raw: &[u8], length: usize, tail: &str) -> Vec<u8> {
    let key = w
        .auth
        .create_dkim_key(&DkimKeySource::Generate(DkimAlgorithm::Ed25519))
        .unwrap();
    w.zone.put("part._domainkey.example.test.", &key.record);
    let body = crate::canon::Message::parse(raw).unwrap().body;
    let hash = crate::canon::body_hash(
        body,
        crate::canon::Canonicalization::Relaxed,
        Some(length as u64),
    )
    .unwrap();
    let field = format!(
        "DKIM-Signature: v=1; a=ed25519-sha256; c=relaxed/relaxed; d=example.test; s=part; h=from; l={length}; bh={}; b=",
        STANDARD.encode(hash)
    );
    let mut candidate = format!("{field}\r\n").into_bytes();
    candidate.extend_from_slice(raw);
    let candidate = crate::canon::Message::parse(&candidate).unwrap();
    let end = candidate.headers[0].value.len();
    let digest = crate::canon::header_hash(
        &candidate.headers,
        0,
        &["from"],
        crate::canon::Canonicalization::Relaxed,
        end..end,
    );
    let (_, pkcs8) = der::pem::decode_vec(key.private_key.trim().as_bytes()).unwrap();
    let signature = Ed25519KeyPair::from_pkcs8_maybe_unchecked(&pkcs8)
        .unwrap()
        .sign(&digest);
    let mut signed = format!("{field}{}\r\n", STANDARD.encode(signature)).into_bytes();
    signed.extend_from_slice(raw);
    signed.extend_from_slice(tail.as_bytes());
    signed
}

#[test]
fn text_added_after_the_signed_length_is_told_apart_from_a_whole_signature() {
    let raw = mail("", "ada@example.test", BODY);
    // Blank lines at the end are not part of the canonical body. The bare
    // line feed makes the added text impossible to canonicalize.
    for (tail, unsigned) in [
        ("", false),
        ("\r\n\r\n", false),
        ("Pay here instead.\r\n", true),
        ("Pay here instead.\n", true),
    ] {
        let w = world();
        w.zone.put("_dmarc.example.test.", "v=DMARC1; p=reject");
        let result = check(&w, &sign_first(&w, &raw, BODY.len(), tail));
        assert_eq!(result.dkim[0].result, AuthVerdict::Pass, "{tail:?}");
        assert!(result.dkim[0].body_length_limited);
        assert_eq!(result.dkim[0].unsigned_tail, unsigned, "{tail:?}");
        assert_eq!(result.dmarc.result, AuthVerdict::Pass);
        assert_eq!(result.dmarc.unsigned_tail, unsigned, "{tail:?}");
    }
}

#[test]
fn a_second_proof_makes_up_for_an_unsigned_tail() {
    // The domain also signed the whole message, below the partial signature.
    let w = world();
    w.zone.put("_dmarc.example.test.", "v=DMARC1; p=reject");
    let long = mail("", "ada@example.test", "Hello\r\nAnd more.\r\n");
    let whole = sign(&w, &long, "example.test", "mail", DkimAlgorithm::Ed25519);
    let result = check(&w, &sign_first(&w, &whole, BODY.len(), ""));
    assert!(result.dkim[0].unsigned_tail);
    assert!(!result.dkim[1].unsigned_tail);
    assert!(!result.dmarc.unsigned_tail);

    // The server saw the message come from the domain itself.
    let w = world();
    w.zone.put("_dmarc.example.test.", "v=DMARC1; p=reject");
    let raw = mail(&format!("{REPORT}{OWN_HOP}"), "ada@example.test", BODY);
    let result = check(&w, &sign_first(&w, &raw, BODY.len(), "And more.\r\n"));
    assert!(result.dkim[0].unsigned_tail);
    assert!(result.dmarc.spf_aligned);
    assert!(!result.dmarc.unsigned_tail);
}

#[test]
fn an_unanswered_check_of_the_authors_domain_is_no_dmarc_failure() {
    for (signer, expected) in [
        ("example.test", AuthVerdict::TempError),
        // Its answer could not have helped.
        ("other.test", AuthVerdict::Fail),
    ] {
        let w = world();
        w.zone.put("_dmarc.example.test.", "v=DMARC1; p=reject");
        let signed = sign(
            &w,
            &mail("", "ada@example.test", BODY),
            signer,
            "mail",
            DkimAlgorithm::Ed25519,
        );
        w.zone.break_name(&format!("mail._domainkey.{signer}."));
        let result = check(&w, &signed);
        assert_eq!(result.dkim[0].result, AuthVerdict::TempError);
        assert_eq!(result.dmarc.result, expected, "{signer}");
    }
}

#[test]
fn a_forger_whose_own_dns_fails_does_not_hide_a_dmarc_failure() {
    let forged = |w: &World, top: &str| {
        w.zone.put("_dmarc.example.test.", "v=DMARC1; p=reject");
        w.zone.break_name("_dmarc.attacker.test.");
        mail(top, "ada@example.test", BODY)
    };
    for (key_answers, signature) in [(true, AuthVerdict::Pass), (false, AuthVerdict::TempError)] {
        let w = world();
        let raw = forged(&w, "");
        let signed = sign(&w, &raw, "attacker.test", "mail", DkimAlgorithm::Ed25519);
        if !key_answers {
            w.zone.break_name("mail._domainkey.attacker.test.");
        }
        let result = check(&w, &signed);
        assert_eq!(result.dkim[0].result, signature);
        assert_eq!(result.dmarc.result, AuthVerdict::Fail, "{signature:?}");
        assert_eq!(result.dmarc.effective_policy, Some(DmarcPolicy::Reject));
    }

    let w = world();
    let report = "Authentication-Results: mx.recv.test; spf=pass smtp.mailfrom=attacker.test; dmarc=fail header.from=example.test\r\n";
    let result = check(&w, &forged(&w, &format!("{report}{OWN_HOP}")));
    assert_eq!(
        result.reported[0].spf.as_ref().unwrap().result,
        SpfVerdict::Pass
    );
    assert_eq!(result.dmarc.result, AuthVerdict::Fail);
}

#[test]
fn an_unanswered_lookup_below_the_authors_organization_stays_open() {
    let w = world();
    w.zone.put("_dmarc.example.test.", "v=DMARC1; p=reject");
    w.zone.break_name("_dmarc.mail.example.test.");
    let signed = sign(
        &w,
        &mail("", "ada@example.test", BODY),
        "mail.example.test",
        "mail",
        DkimAlgorithm::Ed25519,
    );
    let result = check(&w, &signed);
    assert_eq!(result.dmarc.result, AuthVerdict::TempError);
    assert_eq!(result.dmarc.effective_policy, Some(DmarcPolicy::Reject));
}

#[test]
fn piled_up_signatures_do_not_hide_a_dmarc_failure() {
    let w = world();
    w.zone.put("_dmarc.example.test.", "v=DMARC1; p=reject");
    let mut raw = mail("", "ada@example.test", BODY);
    for selector in 0..=crate::dkim::MAX_LOOKUPS {
        let domain = if selector == 0 {
            "example.test"
        } else {
            "other.test"
        };
        raw = sign(
            &w,
            &raw,
            domain,
            &format!("s{selector}"),
            DkimAlgorithm::Ed25519,
        );
    }
    w.zone.remove("s0._domainkey.example.test.");
    let result = check(&w, &raw);
    assert_eq!(
        result.dkim.last().unwrap().result,
        AuthVerdict::Neutral,
        "the lookup limit is reached before the author's signature"
    );
    assert_eq!(result.dmarc.result, AuthVerdict::Fail);
}

#[test]
fn a_report_names_the_author_its_dmarc_verdict_is_about() {
    let w = world();
    for (named, expected) in [
        (" header.from=Example.TEST.", Some("example.test")),
        (" header.from=ada@example.test", Some("example.test")),
        ("", None),
    ] {
        let report = REPORT.replace(" header.from=example.test", named);
        let raw = mail(&format!("{report}{OWN_HOP}"), "ada@example.test", BODY);
        let result = check(&w, &raw);
        assert_eq!(result.reported[0].dmarc, Some(AuthVerdict::Pass));
        assert_eq!(result.reported[0].dmarc_domain.as_deref(), expected);
    }
}

#[test]
fn only_a_message_no_server_received_never_arrived() {
    let submitted = "Received: from [192.0.2.7] by smtp.gmail.com with ESMTPSA id 1; Tue, 01 Dec 2026 10:00:00 +0000\r\n";
    let delivered = "Received: from mail.example.test (mail.example.test [198.51.100.9]) by mx.google.com with ESMTPS id 2; Tue, 01 Dec 2026 10:00:01 +0000\r\n";
    let gmail = hosts(&["google.com", "gmail.com"]);
    let own = receiving();
    let w = world();
    for (block, receiving, arrived) in [
        (String::new(), &own, false),
        (OWN_HOP.to_owned(), &own, true),
        // Unknown hosts prove nothing about whose copy it is.
        (UPSTREAM_HOP.to_owned(), &own, true),
        (submitted.to_owned(), &own, true),
        (submitted.to_owned(), &gmail, false),
        (format!("{delivered}{submitted}"), &gmail, true),
    ] {
        let raw = mail(&block, "ada@recv.test", BODY);
        assert_eq!(
            w.auth.authenticate(&raw, receiving, None).arrived,
            arrived,
            "{block}"
        );
    }
}

#[test]
fn a_subdomain_author_uses_the_organizational_record() {
    let w = world();
    w.zone.put(
        "_dmarc.example.test.",
        "v=DMARC1; p=none; sp=reject; adkim=s; pct=50",
    );
    let signed = sign(
        &w,
        &mail("", "ada@news.example.test", BODY),
        "news.example.test",
        "mail",
        DkimAlgorithm::Ed25519,
    );
    let result = check(&w, &signed);
    assert_eq!(result.dmarc.record_domain.as_deref(), Some("example.test"));
    assert_eq!(
        result.dmarc.from_domain.as_deref(),
        Some("news.example.test")
    );
    assert_eq!(result.dmarc.policy, Some(DmarcPolicy::None));
    assert_eq!(result.dmarc.subdomain_policy, Some(DmarcPolicy::Reject));
    assert_eq!(result.dmarc.percent, Some(50));
    assert_eq!(result.dmarc.dkim_alignment, DmarcAlignment::Strict);
    assert_eq!(result.dmarc.result, AuthVerdict::Pass);
}

#[test]
fn a_domain_without_a_record_has_no_dmarc_result() {
    let w = world();
    let signed = sign(
        &w,
        &mail("", "ada@example.test", BODY),
        "example.test",
        "mail",
        DkimAlgorithm::Ed25519,
    );
    let result = check(&w, &signed);
    assert_eq!(result.dmarc.result, AuthVerdict::None);
    assert!(
        result
            .dmarc
            .reason
            .as_deref()
            .unwrap()
            .contains("no DMARC record")
    );
}

#[test]
fn a_failed_dmarc_lookup_is_a_temporary_error() {
    let w = world();
    w.zone.break_name("_dmarc.example.test.");
    let result = check(&w, &mail("", "ada@example.test", BODY));
    assert_eq!(result.dmarc.result, AuthVerdict::TempError);
}

#[test]
fn several_dmarc_records_or_a_record_without_a_policy_are_not_enforced() {
    let w = world();
    w.zone.put("_dmarc.example.test.", "v=DMARC1; p=reject");
    w.zone.put("_dmarc.example.test.", "v=DMARC1; p=none");
    let result = check(&w, &mail("", "ada@example.test", BODY));
    assert_eq!(result.dmarc.result, AuthVerdict::None);
    assert!(result.dmarc.reason.as_deref().unwrap().contains("several"));

    let w = world();
    w.zone.put("_dmarc.example.test.", "v=DMARC1; adkim=s");
    assert_eq!(
        check(&w, &mail("", "ada@example.test", BODY)).dmarc.result,
        AuthVerdict::PermError
    );
}

#[test]
fn a_message_with_two_authors_has_no_dmarc_result() {
    let w = world();
    w.zone.put("_dmarc.example.test.", "v=DMARC1; p=reject");
    let result = check(&w, &mail("", "ada@example.test, bob@example.org", BODY));
    assert_eq!(result.dmarc.result, AuthVerdict::None);
    assert_eq!(result.dmarc.from_domain, None);
    assert!(!result.dmarc.several_from);

    let two_fields = mail("From: bob@example.org\r\n", "ada@example.test", BODY);
    let result = check(&w, &two_fields);
    assert_eq!(result.dmarc.from_domain, None);
    assert!(result.dmarc.several_from);
}

#[test]
fn a_signature_vouches_only_for_the_author_the_reader_shows() {
    let w = world();
    w.zone.put("_dmarc.example.test.", "v=DMARC1; p=reject");
    // As bytes the author is ada@example.test. In GBK 0x81 0x5C is one
    // character, not a backslash that escapes the quote after it: the author
    // shown is the bank.
    let mut raw = b"From: \"\x81\\\" <ceo@bank.test> (\" <ada@example.test>\r\n\
        Content-Type: text/plain; charset=gbk\r\n\r\n"
        .to_vec();
    raw.extend_from_slice(BODY.as_bytes());
    let signed = sign(&w, &raw, "example.test", "mail", DkimAlgorithm::Ed25519);
    let result = check(&w, &signed);
    assert_eq!(result.dkim[0].result, AuthVerdict::Pass);
    assert_eq!(result.dmarc.result, AuthVerdict::None);
    assert_eq!(result.dmarc.from_domain, None);
}

#[test]
fn an_unreadable_message_gets_an_empty_result() {
    let w = world();
    let result = w
        .auth
        .authenticate(b"no header block at all", &receiving(), None);
    assert!(result.dkim.is_empty());
    assert_eq!(result.dmarc.result, AuthVerdict::None);
}

// ---------------------------------------------------- DMARC tree walk

fn dmarc_of(w: &World, author: &str) -> DmarcResult {
    check(w, &mail("", &format!("ada@{author}"), BODY)).dmarc
}

#[test]
fn a_name_with_more_than_eight_labels_costs_eight_queries() {
    let w = world();
    let author = "a.b.c.d.e.f.g.h.i.j.example.test";
    dmarc_of(&w, author);
    let queried: Vec<String> = w
        .zone
        .asked()
        .into_iter()
        .filter_map(|asked| asked.strip_prefix("txt _dmarc.").map(str::to_owned))
        .collect();
    assert_eq!(
        queried,
        [
            "a.b.c.d.e.f.g.h.i.j.example.test",
            "f.g.h.i.j.example.test",
            "g.h.i.j.example.test",
            "h.i.j.example.test",
            "i.j.example.test",
            "j.example.test",
            "example.test",
            "test",
        ]
    );
}

#[test]
fn a_public_suffix_record_governs_the_names_below_it() {
    let w = world();
    w.zone.put(
        "_dmarc.test.",
        "v=DMARC1; p=reject; psd=y; rua=mailto:r@nic.test",
    );
    let signed = sign(
        &w,
        &mail("", "ada@a.mail.example.test", BODY),
        "example.test",
        "mail",
        DkimAlgorithm::Ed25519,
    );
    let result = check(&w, &signed).dmarc;
    // The organizational domain is the name one label below the suffix.
    assert_eq!(
        result.organizational_domain.as_deref(),
        Some("example.test")
    );
    assert_eq!(result.record_domain.as_deref(), Some("test"));
    assert_eq!(result.psd, DmarcPsd::Public);
    assert_eq!(result.effective_policy, Some(DmarcPolicy::Reject));
    assert!(result.dkim_aligned);
    assert_eq!(result.result, AuthVerdict::Pass);
}

#[test]
fn a_record_with_psd_n_is_its_own_organizational_domain() {
    let w = world();
    w.zone.put("_dmarc.example.test.", "v=DMARC1; p=reject");
    w.zone
        .put("_dmarc.mail.example.test.", "v=DMARC1; p=none; psd=n");
    let signed = sign(
        &w,
        &mail("", "ada@a.mail.example.test", BODY),
        "example.test",
        "mail",
        DkimAlgorithm::Ed25519,
    );
    let result = check(&w, &signed).dmarc;
    assert_eq!(
        result.organizational_domain.as_deref(),
        Some("mail.example.test")
    );
    assert_eq!(result.record_domain.as_deref(), Some("mail.example.test"));
    assert_eq!(result.effective_policy, Some(DmarcPolicy::None));
    // `example.test` is another organization: relaxed alignment fails.
    assert!(!result.dkim_aligned);
    assert_eq!(result.result, AuthVerdict::Fail);
}

#[test]
fn the_shortest_record_is_the_organizational_domain_without_psd_tags() {
    let w = world();
    w.zone.put("_dmarc.example.test.", "v=DMARC1; p=reject");
    w.zone.put("_dmarc.mail.example.test.", "v=DMARC1; p=none");
    let result = dmarc_of(&w, "a.mail.example.test");
    assert_eq!(
        result.organizational_domain.as_deref(),
        Some("example.test")
    );
    // The record nearest to the author governs it, though.
    assert_eq!(result.record_domain.as_deref(), Some("example.test"));
    assert_eq!(result.effective_policy, Some(DmarcPolicy::Reject));
}

#[test]
fn several_records_at_one_name_are_discarded_and_the_walk_goes_on() {
    let w = world();
    w.zone.put("_dmarc.news.example.test.", "v=DMARC1; p=none");
    w.zone.put("_dmarc.news.example.test.", "v=DMARC1; p=none");
    w.zone.put("_dmarc.example.test.", "v=DMARC1; p=quarantine");
    let result = dmarc_of(&w, "news.example.test");
    assert_eq!(result.record_domain.as_deref(), Some("example.test"));
    assert_eq!(result.effective_policy, Some(DmarcPolicy::Quarantine));
}

#[test]
fn the_policy_for_a_subdomain_depends_on_whether_it_exists() {
    let w = world();
    w.zone.put(
        "_dmarc.example.test.",
        "v=DMARC1; p=none; sp=quarantine; np=reject",
    );
    w.zone.declare("real.example.test.");
    for (author, expected) in [
        ("example.test", DmarcPolicy::None),
        ("real.example.test", DmarcPolicy::Quarantine),
        ("ghost.example.test", DmarcPolicy::Reject),
    ] {
        let result = dmarc_of(&w, author);
        assert_eq!(result.effective_policy, Some(expected), "{author}");
        assert_eq!(result.policy, Some(DmarcPolicy::None));
        assert_eq!(result.subdomain_policy, Some(DmarcPolicy::Quarantine));
        assert_eq!(
            result.non_existent_subdomain_policy,
            Some(DmarcPolicy::Reject)
        );
    }
}

#[test]
fn without_np_a_missing_subdomain_gets_sp_then_p() {
    for (record, expected) in [
        ("v=DMARC1; p=reject; sp=none", DmarcPolicy::None),
        ("v=DMARC1; p=reject", DmarcPolicy::Reject),
    ] {
        let w = world();
        w.zone.put("_dmarc.example.test.", record);
        let result = dmarc_of(&w, "ghost.example.test");
        assert_eq!(result.effective_policy, Some(expected), "{record}");
        // Without `np` the existence of the name is not even asked.
        assert!(
            !w.zone
                .asked()
                .iter()
                .any(|asked| asked.starts_with("exists ")),
            "{record}"
        );
    }
}

#[test]
fn a_lookup_that_fails_while_asking_whether_a_subdomain_exists_is_temporary() {
    let w = world();
    w.zone
        .put("_dmarc.example.test.", "v=DMARC1; p=none; np=reject");
    w.zone.break_name("ghost.example.test.");
    let result = dmarc_of(&w, "ghost.example.test");
    assert_eq!(result.result, AuthVerdict::TempError);
}

#[test]
fn the_test_flag_asks_for_a_policy_one_level_milder() {
    for (record, expected) in [
        ("v=DMARC1; p=reject; t=y", DmarcPolicy::Quarantine),
        ("v=DMARC1; p=quarantine; t=y", DmarcPolicy::None),
        ("v=DMARC1; p=none; t=y", DmarcPolicy::None),
        ("v=DMARC1; p=reject; t=n", DmarcPolicy::Reject),
    ] {
        let w = world();
        w.zone.put("_dmarc.example.test.", record);
        let result = dmarc_of(&w, "example.test");
        assert_eq!(result.effective_policy, Some(expected), "{record}");
        assert_eq!(result.testing, record.ends_with("t=y"), "{record}");
    }
}

#[test]
fn an_unusable_policy_with_a_reporting_uri_counts_as_none() {
    for (record, usable) in [
        ("v=DMARC1; p=bogus; rua=mailto:r@example.test", true),
        (
            "v=DMARC1; p=reject; np=bogus; rua=mailto:r@example.test",
            true,
        ),
        ("v=DMARC1; p=reject; sp=bogus", false),
        ("v=DMARC1; p=bogus; rua=nonsense", false),
    ] {
        let w = world();
        w.zone.put("_dmarc.example.test.", record);
        let result = dmarc_of(&w, "example.test");
        if usable {
            assert_eq!(result.effective_policy, Some(DmarcPolicy::None), "{record}");
            assert_eq!(result.result, AuthVerdict::Fail, "{record}");
        } else {
            assert_eq!(result.result, AuthVerdict::PermError, "{record}");
            assert_eq!(result.effective_policy, None, "{record}");
        }
    }
}

// ------------------------------------------------------------------ SPF

const BORDER_HOP: &str = "Received: from relay.example.test (relay.example.test [192.0.2.5])\r\n\tby mx.recv.test with ESMTP id 7; Tue, 01 Dec 2026 10:00:01 +0000\r\n";
const RETURN_PATH: &str = "Return-Path: <bounce@example.test>\r\n";

fn spf_world(record: &str) -> World {
    let w = world();
    w.zone.put("example.test.", record);
    w.zone.put("_dmarc.example.test.", "v=DMARC1; p=reject");
    w
}

#[test]
fn spf_is_evaluated_from_the_received_chain_and_feeds_dmarc() {
    let w = spf_world("v=spf1 ip4:192.0.2.0/24 -all");
    let raw = mail(
        &format!("{RETURN_PATH}{BORDER_HOP}"),
        "ada@example.test",
        BODY,
    );
    let result = check(&w, &raw);
    let spf = result.spf.unwrap();
    assert_eq!(spf.result, SpfVerdict::Pass);
    assert_eq!(spf.identity, SpfIdentity::MailFrom);
    assert_eq!(spf.domain, "example.test");
    assert_eq!(spf.client_ip, "192.0.2.5".parse::<IpAddr>().unwrap());
    assert_eq!(spf.helo.as_deref(), Some("relay.example.test"));
    assert!(result.reported.is_empty());
    assert!(result.dmarc.spf_aligned);
    assert_eq!(result.dmarc.result, AuthVerdict::Pass);
}

#[test]
fn a_failing_check_does_not_align() {
    let w = spf_world("v=spf1 ip4:203.0.113.0/24 -all");
    let raw = mail(
        &format!("{RETURN_PATH}{BORDER_HOP}"),
        "ada@example.test",
        BODY,
    );
    let result = check(&w, &raw);
    assert_eq!(result.spf.unwrap().result, SpfVerdict::Fail);
    assert!(!result.dmarc.spf_aligned);
    assert_eq!(result.dmarc.result, AuthVerdict::Fail);
}

#[test]
fn a_pass_for_an_unaligned_domain_does_not_align() {
    let w = spf_world("v=spf1 -all");
    w.zone
        .put("bounce.other.test.", "v=spf1 ip4:192.0.2.5 -all");
    let raw = mail(
        &format!("Return-Path: <ada@bounce.other.test>\r\n{BORDER_HOP}"),
        "ada@example.test",
        BODY,
    );
    let result = check(&w, &raw);
    assert_eq!(result.spf.unwrap().result, SpfVerdict::Pass);
    assert!(!result.dmarc.spf_aligned);
    assert_eq!(result.dmarc.result, AuthVerdict::Fail);
}

#[test]
fn the_servers_own_report_replaces_the_check_made_here() {
    let w = spf_world("v=spf1 -all");
    let raw = mail(
        &format!("{REPORT}{RETURN_PATH}{BORDER_HOP}"),
        "ada@example.test",
        BODY,
    );
    let result = check(&w, &raw);
    assert_eq!(result.spf, None);
    // The report says pass although the record would fail: the report counts.
    assert!(result.dmarc.spf_aligned);
    assert!(
        !w.zone
            .asked()
            .iter()
            .any(|asked| asked == "txt example.test"),
        "the SPF record was fetched"
    );
}

#[test]
fn a_null_return_path_checks_the_helo_name() {
    let w = spf_world("v=spf1 -all");
    w.zone
        .put("relay.example.test.", "v=spf1 ip4:192.0.2.5 -all");
    let raw = mail(
        &format!("Return-Path: <>\r\n{BORDER_HOP}"),
        "ada@example.test",
        BODY,
    );
    let result = check(&w, &raw);
    let spf = result.spf.unwrap();
    assert_eq!(spf.identity, SpfIdentity::Helo);
    assert_eq!(spf.domain, "relay.example.test");
    assert_eq!(spf.result, SpfVerdict::Pass);
}

#[test]
fn no_border_hop_or_no_return_path_means_no_check() {
    let w = spf_world("v=spf1 +all");
    for headers in [
        // A hop without a `from` clause.
        format!("{RETURN_PATH}{OWN_HOP}"),
        // No envelope sender recorded.
        BORDER_HOP.to_owned(),
        // The border hop belongs to another server.
        format!("{RETURN_PATH}{UPSTREAM_HOP}"),
    ] {
        let result = check(&w, &mail(&headers, "ada@example.test", BODY));
        assert_eq!(result.spf, None, "{headers}");
    }
}

#[test]
fn a_dns_failure_makes_the_check_a_temporary_error_that_does_not_align() {
    let w = spf_world("v=spf1 -all");
    w.zone.break_name("example.test.");
    let raw = mail(
        &format!("{RETURN_PATH}{BORDER_HOP}"),
        "ada@example.test",
        BODY,
    );
    let result = check(&w, &raw);
    assert_eq!(result.spf.unwrap().result, SpfVerdict::TempError);
    assert!(!result.dmarc.spf_aligned);
}

// ---------------------------------------------------------- one-click

const LIST_VALUES: &[(&str, &str)] = &[
    ("From", "sender@example.test"),
    ("List-Unsubscribe", "<https://example.test/u>"),
    ("List-Unsubscribe-Post", "List-Unsubscribe=One-Click"),
];

fn permits(zone: &Arc<Zone>, raw: &[u8]) -> Result<bool, RemoteError> {
    permits_arrived(zone, raw, None)
}

fn permits_arrived(
    zone: &Arc<Zone>,
    raw: &[u8],
    arrived_at: Option<i64>,
) -> Result<bool, RemoteError> {
    DkimListVerifier::new(Arc::new(At(NOW)), zone.clone()).permits_one_click(
        raw,
        &receiving(),
        arrived_at,
    )
}

#[test]
fn a_signature_counts_as_of_the_time_the_message_was_received() {
    // Signed a week before NOW and valid for that week only.
    let signed = NOW - 604_800;
    let h = ["from", "list-unsubscribe", "list-unsubscribe-post"];
    let covered: String = h
        .iter()
        .zip(LIST_VALUES)
        .map(|(name, (_, value))| canon(&format!("{name}:{value}")))
        .collect();
    let bh = body_hash(BODY);
    let signature = sign_field(
        "DKIM-Signature",
        &format!(
            "v=1; a=ed25519-sha256; c=relaxed/relaxed; d=example.test; s=fixed; t={signed}; x={}; h={}; bh={bh}; ",
            NOW - 1,
            h.join(":"),
        ),
        &covered,
    );
    let arc_signature = sign_field(
        "ARC-Message-Signature",
        &format!(
            "i=1; a=ed25519-sha256; c=relaxed/relaxed; d=example.test; s=fixed; t={signed}; x={}; h=from; bh={bh}; ",
            NOW - 1,
        ),
        &canon("From: sender@example.test"),
    );
    let arc_results = "ARC-Authentication-Results: i=1; mx.relay.test; spf=pass\r\n";
    let seal = sign_field(
        "ARC-Seal",
        "i=1; a=ed25519-sha256; cv=none; d=example.test; s=fixed; ",
        &format!("{}{}", canon(arc_results), canon(&arc_signature)),
    );
    let headers: String = LIST_VALUES
        .iter()
        .map(|(name, value)| format!("{name}: {value}\r\n"))
        .collect();
    let w = world();
    w.zone.put("fixed._domainkey.example.test.", &ed_record());
    let hop = |by: &str, date: &str| {
        format!(
            "Received: from relay.example.test (relay.example.test [192.0.2.5])\r\n\tby {by} with ESMTP; {date}\r\n"
        )
    };
    // NOW is Fri, 15 Jan 2027 08:00:00 UTC.
    let (in_time, late) = (
        "Sat, 09 Jan 2027 08:00:00 +0000",
        "Fri, 15 Jan 2027 08:00:00 +0000",
    );
    for (received, valid) in [
        (hop("mx.recv.test", in_time), true),
        (hop("mx.recv.test", late), false),
        // What the sender claims about the time does not count.
        (
            format!(
                "{}{}",
                hop("mx.recv.test", late),
                hop("mx.recv.test", in_time)
            ),
            false,
        ),
        (hop("mx.upstream.test", in_time), false),
        (String::new(), false),
    ] {
        let raw =
            format!("{received}{seal}{arc_signature}{arc_results}{signature}{headers}\r\n{BODY}");
        let expected = if valid {
            AuthVerdict::Pass
        } else {
            AuthVerdict::Fail
        };
        let result = check(&w, raw.as_bytes());
        assert_eq!(
            result.dkim[0].result, expected,
            "{received}: {:?}",
            result.dkim
        );
        assert_eq!(result.arc.result, expected, "{received}: {:?}", result.arc);
        assert_eq!(
            permits(&w.zone, raw.as_bytes()).unwrap(),
            valid,
            "{received}"
        );
    }
    // The account's server knows when the message arrived where no field of
    // a host known to be its own says so; such a field still comes first.
    let week = 604_800;
    for (received, arrived_at, valid) in [
        (hop("mx22 (Coremail)", late), NOW - week + 60, true),
        (hop("mx.hoster.test", late), NOW - week + 60, true),
        (hop("mx.hoster.test", late), NOW, false),
        (hop("mx.recv.test", late), NOW - week + 60, false),
        // A mailbox moved between servers may say a time before the
        // signature was made.
        (String::new(), NOW - 2 * week, true),
    ] {
        let raw =
            format!("{received}{seal}{arc_signature}{arc_results}{signature}{headers}\r\n{BODY}");
        let raw = raw.as_bytes();
        let expected = if valid {
            AuthVerdict::Pass
        } else {
            AuthVerdict::Fail
        };
        let result = w.auth.authenticate(raw, &receiving(), Some(arrived_at));
        assert_eq!(result.dkim[0].result, expected, "{received} {arrived_at}");
        assert_eq!(result.arc.result, expected, "{received} {arrived_at}");
        assert_eq!(
            permits_arrived(&w.zone, raw, Some(arrived_at)).unwrap(),
            valid,
            "{received} {arrived_at}"
        );
    }
}

#[test]
fn one_click_needs_one_signature_over_from_and_both_list_headers() {
    let zone = Arc::new(Zone::default());
    zone.put("fixed._domainkey.example.test.", &ed_record());
    let covering = dkim_signed(
        "",
        "example.test",
        "",
        &["from", "list-unsubscribe", "list-unsubscribe-post"],
        LIST_VALUES,
        BODY,
    );
    assert!(permits(&zone, &covering).unwrap());
    for missing in [
        &["from", "list-unsubscribe"][..],
        &["list-unsubscribe", "list-unsubscribe-post"][..],
    ] {
        let partial = dkim_signed("", "example.test", "", missing, LIST_VALUES, BODY);
        assert!(!permits(&zone, &partial).unwrap());
    }
}

#[test]
fn one_click_is_not_granted_by_a_forged_authentication_results_field() {
    let zone = Arc::new(Zone::default());
    let unsigned = format!(
        "Authentication-Results: mx.recv.test; dkim=pass header.d=example.test\r\n{}",
        text(&mail("", "sender@example.test", BODY))
    )
    .replace(
        "Subject: Hello\r\n",
        "Subject: Hello\r\nList-Unsubscribe: <https://example.test/u>\r\nList-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n",
    );
    assert!(!permits(&zone, unsigned.as_bytes()).unwrap());
}

#[test]
fn one_click_cannot_be_decided_while_the_key_lookup_fails() {
    let zone = Arc::new(Zone::default());
    zone.break_name("fixed._domainkey.example.test.");
    let raw = dkim_signed(
        "",
        "example.test",
        "",
        &["from", "list-unsubscribe", "list-unsubscribe-post"],
        LIST_VALUES,
        BODY,
    );
    let error = permits(&zone, &raw).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
}

#[test]
fn a_duplicate_list_header_cannot_stand_in_for_the_signed_one() {
    let zone = Arc::new(Zone::default());
    zone.put("fixed._domainkey.example.test.", &ed_record());
    let raw = dkim_signed(
        "List-Unsubscribe: <https://evil.test/u>\r\n",
        "example.test",
        "",
        &["from", "list-unsubscribe", "list-unsubscribe-post"],
        LIST_VALUES,
        BODY,
    );
    assert!(!permits(&zone, &raw).unwrap());
}

// ---------------------------------------------------------------- BIMI

const SVG: &str = r#"<?xml version="1.0" encoding="UTF-8"?><svg xmlns="http://www.w3.org/2000/svg" version="1.2" baseProfile="tiny-ps" viewBox="0 0 10 10"><title>Example</title><rect width="10" height="10" fill="blue"/></svg>"#;

/// What the app gets of a published logo.
fn copied(svg: &str) -> Vec<u8> {
    fluxmail_engine::drawable_svg(svg).unwrap().into_bytes()
}
const LOGO_URL: &str = "https://logo.example.test/logo.svg";
const EVIDENCE_URL: &str = "https://logo.example.test/mark.pem";
const SHA256_OID: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];

/// A world where `news@example.test` sends mail its receiving server
/// vouches for and the domain publishes a logo with no evidence.
fn bimi_world() -> World {
    let w = world();
    w.zone.put("_dmarc.example.test.", "v=DMARC1; p=reject");
    w.zone.put(
        "default._bimi.example.test.",
        &format!("v=BIMI1; l={LOGO_URL};"),
    );
    w.web.put(LOGO_URL, SVG.as_bytes());
    w
}

fn passing_mail(extra: &str) -> Vec<u8> {
    mail(
        &format!("{REPORT}{OWN_HOP}{extra}"),
        "News <news@example.test>",
        BODY,
    )
}

fn logo(w: &World, raw: &[u8]) -> Result<Option<SenderLogo>, RemoteError> {
    w.auth.sender_logo(raw, &check(w, raw))
}

fn request_refusal(w: &World, raw: &[u8]) -> Refused {
    let message = Message::parse(raw).unwrap();
    bimi::request(&message, &check(w, raw)).unwrap_err()
}

fn discovered(w: &World, raw: &[u8], roots: &BimiRoots) -> Result<bimi::Logo, bimi::Failure> {
    let message = Message::parse(raw).unwrap();
    let request = bimi::request(&message, &check(w, raw)).unwrap();
    bimi::discover(
        &*w.zone,
        &*w.web,
        &*w.revocation,
        roots,
        &request,
        u64::try_from(NOW).unwrap(),
    )
}

fn refused(w: &World, raw: &[u8]) -> Refused {
    match discovered(w, raw, &BimiRoots::from_der(&[]).unwrap()) {
        Err(bimi::Failure::Refused(refused)) => refused,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn a_passing_message_of_a_domain_with_a_logo_gets_it_unverified_without_evidence() {
    let w = bimi_world();
    let found = logo(&w, &passing_mail("")).unwrap().unwrap();
    assert_eq!(found.domain, "example.test");
    assert_eq!(found.selector, "default");
    assert_eq!(found.svg.0, copied(SVG));
    assert!(!found.verified);
    assert_eq!(found.certificate, None);
    let asked = w.web.asked.lock().unwrap().clone();
    assert_eq!(asked, vec![(LOGO_URL.to_owned(), 32 * 1024)]);
}

#[test]
fn the_logo_is_cached_per_domain_and_selector() {
    let w = bimi_world();
    let raw = passing_mail("");
    logo(&w, &raw).unwrap().unwrap();
    logo(&w, &raw).unwrap().unwrap();
    assert_eq!(w.web.requests(), 1);
}

#[test]
fn a_refusal_is_cached_but_a_failed_download_is_retried() {
    let w = bimi_world();
    let raw = passing_mail("");
    w.web.put(LOGO_URL, b"<svg/>");
    assert_eq!(logo(&w, &raw).unwrap(), None);
    assert_eq!(logo(&w, &raw).unwrap(), None);
    assert_eq!(w.web.requests(), 1);

    let w = bimi_world();
    w.web.fail(LOGO_URL, RemoteErrorKind::Unreachable);
    assert!(logo(&w, &raw).is_err());
    w.web.put(LOGO_URL, SVG.as_bytes());
    assert!(logo(&w, &raw).unwrap().is_some());
    assert_eq!(w.web.requests(), 2);
}

#[test]
fn bimi_needs_dmarc_to_pass() {
    let w = bimi_world();
    // The report is forged (below an upstream hop): nothing authenticates.
    let raw = mail(
        &format!("{OWN_HOP}{UPSTREAM_HOP}{REPORT}"),
        "news@example.test",
        BODY,
    );
    assert_eq!(request_refusal(&w, &raw), Refused::DmarcNotPassed);
    assert_eq!(logo(&w, &raw).unwrap(), None);
    assert_eq!(w.web.requests(), 0);
}

#[test]
fn bimi_needs_an_enforcing_policy() {
    for record in [
        "v=DMARC1; p=none",
        "v=DMARC1; p=none; sp=reject",
        "v=DMARC1; p=none; rua=mailto:r@example.test",
    ] {
        let w = bimi_world();
        w.zone.remove("_dmarc.example.test.");
        w.zone.put("_dmarc.example.test.", record);
        assert_eq!(
            request_refusal(&w, &passing_mail("")),
            Refused::PolicyNotEnforcing,
            "{record}"
        );
    }
}

#[test]
fn a_subdomain_policy_decides_for_a_subdomain_author() {
    let w = bimi_world();
    w.zone.remove("_dmarc.example.test.");
    w.zone
        .put("_dmarc.example.test.", "v=DMARC1; p=none; sp=quarantine");
    let report =
        "Authentication-Results: mx.recv.test; spf=pass smtp.mailfrom=news.example.test\r\n";
    let raw = mail(
        &format!("{report}{OWN_HOP}"),
        "news@news.example.test",
        BODY,
    );
    assert!(bimi::request(&Message::parse(&raw).unwrap(), &check(&w, &raw)).is_ok());
    // The author domain's own record is governed by p, not sp.
    let w2 = bimi_world();
    w2.zone.remove("_dmarc.example.test.");
    w2.zone
        .put("_dmarc.example.test.", "v=DMARC1; p=reject; sp=none");
    assert!(
        bimi::request(
            &Message::parse(&passing_mail("")).unwrap(),
            &check(&w2, &passing_mail(""))
        )
        .is_ok()
    );
}

#[test]
fn bimi_needs_the_policy_to_cover_all_mail() {
    for (record, covered) in [
        ("v=DMARC1; p=reject; pct=50", false),
        ("v=DMARC1; p=reject; pct=0", false),
        ("v=DMARC1; p=reject; pct=100", true),
        ("v=DMARC1; p=quarantine", true),
    ] {
        let w = bimi_world();
        w.zone.remove("_dmarc.example.test.");
        w.zone.put("_dmarc.example.test.", record);
        let raw = passing_mail("");
        let outcome = bimi::request(&Message::parse(&raw).unwrap(), &check(&w, &raw));
        if covered {
            assert!(outcome.is_ok(), "{record}");
        } else {
            assert_eq!(
                outcome.unwrap_err(),
                Refused::PartialEnforcement,
                "{record}"
            );
        }
    }
}

#[test]
fn a_domain_without_a_bimi_record_has_no_logo() {
    let w = bimi_world();
    w.zone.remove("default._bimi.example.test.");
    assert_eq!(refused(&w, &passing_mail("")), Refused::NoRecord);
    assert_eq!(logo(&w, &passing_mail("")).unwrap(), None);
}

#[test]
fn several_bimi_records_are_ambiguous() {
    let w = bimi_world();
    w.zone.put(
        "default._bimi.example.test.",
        "v=BIMI1; l=https://other.example.test/l.svg;",
    );
    assert_eq!(refused(&w, &passing_mail("")), Refused::AmbiguousRecords);
}

#[test]
fn records_that_are_not_bimi_are_ignored() {
    let w = bimi_world();
    w.zone.put("default._bimi.example.test.", "v=spf1 -all");
    assert!(logo(&w, &passing_mail("")).unwrap().is_some());
}

#[test]
fn an_empty_location_declines_and_a_missing_one_names_no_logo() {
    let w = bimi_world();
    w.zone.remove("default._bimi.example.test.");
    w.zone.put("default._bimi.example.test.", "v=BIMI1; l=;");
    assert_eq!(refused(&w, &passing_mail("")), Refused::Declined);

    let w = bimi_world();
    w.zone.remove("default._bimi.example.test.");
    w.zone.put(
        "default._bimi.example.test.",
        "v=BIMI1; a=https://logo.example.test/mark.pem;",
    );
    assert_eq!(refused(&w, &passing_mail("")), Refused::NoLocation);
}

#[test]
fn a_logo_location_must_be_an_https_url_with_a_named_host() {
    for location in [
        "http://logo.example.test/logo.svg",
        "ftp://logo.example.test/logo.svg",
        "//logo.example.test/logo.svg",
        "https://127.0.0.1/logo.svg",
        "https://localhost/logo.svg",
        "https://logo.example.test:8443/logo.svg",
        "https:///logo.svg",
    ] {
        let w = bimi_world();
        w.zone.remove("default._bimi.example.test.");
        w.zone.put(
            "default._bimi.example.test.",
            &format!("v=BIMI1; l={location};"),
        );
        assert_eq!(
            refused(&w, &passing_mail("")),
            Refused::BadLocation,
            "{location}"
        );
        assert_eq!(w.web.requests(), 0, "{location}");
    }
}

#[test]
fn a_logo_that_cannot_be_downloaded_is_refused_or_retried() {
    let w = bimi_world();
    w.web.records_clear();
    assert!(matches!(
        refused(&w, &passing_mail("")),
        Refused::LogoUnavailable(_)
    ));

    let w = bimi_world();
    w.web.fail(LOGO_URL, RemoteErrorKind::Unreachable);
    let raw = passing_mail("");
    assert!(matches!(
        discovered(&w, &raw, &BimiRoots::from_der(&[]).unwrap()),
        Err(bimi::Failure::Retry(_))
    ));
}

impl Web {
    fn records_clear(&self) {
        self.documents.lock().unwrap().clear();
    }
}

#[test]
fn a_logo_over_32_kib_is_refused_even_when_compressed_content_inflates_to_it() {
    let w = bimi_world();
    let big = format!("{SVG}{}", " ".repeat(32 * 1024));
    w.web.put(LOGO_URL, big.as_bytes());
    assert_eq!(refused(&w, &passing_mail("")), Refused::LogoTooLarge);

    // 100 KiB of SVG that gzip shrinks far below the cap.
    let w = bimi_world();
    let huge = format!("{SVG}{}", " ".repeat(100 * 1024));
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    std::io::Write::write_all(&mut encoder, huge.as_bytes()).unwrap();
    let compressed = encoder.finish().unwrap();
    assert!(compressed.len() < 32 * 1024);
    w.web.put(LOGO_URL, &compressed);
    assert_eq!(refused(&w, &passing_mail("")), Refused::LogoTooLarge);
}

#[test]
fn a_gzipped_logo_is_inflated() {
    let w = bimi_world();
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    std::io::Write::write_all(&mut encoder, SVG.as_bytes()).unwrap();
    w.web.put(LOGO_URL, &encoder.finish().unwrap());
    let found = logo(&w, &passing_mail("")).unwrap().unwrap();
    assert_eq!(found.svg.0, copied(SVG));
}

#[test]
fn a_logo_that_is_not_svg_tiny_ps_is_refused() {
    let wrap = |inner: &str| {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" version="1.2" baseProfile="tiny-ps">{inner}</svg>"#
        )
    };
    let cases = [
        ("not xml", "this is not xml".to_owned()),
        ("wrong profile", SVG.replace("tiny-ps", "full")),
        (
            "wrong version",
            SVG.replace("version=\"1.2\"", "version=\"1.1\""),
        ),
        ("no title", wrap("<rect width=\"1\" height=\"1\"/>")),
        ("empty title", wrap("<title> </title>")),
        ("script", wrap("<title>x</title><script>alert(1)</script>")),
        (
            "foreignObject",
            wrap("<title>x</title><foreignObject><p>x</p></foreignObject>"),
        ),
        (
            "raster image",
            wrap("<title>x</title><image href=\"data:image/png;base64,AA==\"/>"),
        ),
        (
            "external reference",
            wrap("<title>x</title><use href=\"https://evil.test/a.svg#x\"/>"),
        ),
        (
            "external paint",
            wrap("<title>x</title><rect fill=\"url(https://evil.test/p)\"/>"),
        ),
        (
            "event handler",
            wrap("<title>x</title><rect onload=\"alert(1)\"/>"),
        ),
        (
            "animation",
            wrap("<title>x</title><rect><animate attributeName=\"x\"/></rect>"),
        ),
        (
            "wrong namespace",
            SVG.replace("http://www.w3.org/2000/svg", "http://example.test/svg"),
        ),
        (
            "deep nesting",
            wrap(&format!(
                "<title>x</title>{}{}",
                "<g>".repeat(300),
                "</g>".repeat(300)
            )),
        ),
        (
            "uses that double at every step",
            wrap(&format!(
                "<title>x</title><rect id=\"u0\" width=\"1\" height=\"1\"/>{}",
                (1..20)
                    .map(|at| format!(
                        "<g id=\"u{at}\"><use href=\"#u{0}\"/><use href=\"#u{0}\"/></g>",
                        at - 1
                    ))
                    .collect::<String>()
            )),
        ),
    ];
    for (name, svg) in cases {
        let w = bimi_world();
        w.web.put(LOGO_URL, svg.as_bytes());
        assert!(
            matches!(refused(&w, &passing_mail("")), Refused::BadLogo(_)),
            "{name}"
        );
    }
}

#[test]
fn the_organizational_domains_record_is_the_fallback() {
    let w = world();
    w.zone.put("_dmarc.example.test.", "v=DMARC1; p=reject");
    w.zone.put(
        "default._bimi.example.test.",
        &format!("v=BIMI1; l={LOGO_URL};"),
    );
    w.web.put(LOGO_URL, SVG.as_bytes());
    let report =
        "Authentication-Results: mx.recv.test; spf=pass smtp.mailfrom=news.example.test\r\n";
    let raw = mail(
        &format!("{report}{OWN_HOP}"),
        "news@news.example.test",
        BODY,
    );
    let found = logo(&w, &raw).unwrap().unwrap();
    assert_eq!(found.domain, "example.test");
}

#[test]
fn the_author_domains_own_record_wins_over_the_fallback() {
    let w = world();
    w.zone.put("_dmarc.example.test.", "v=DMARC1; p=reject");
    w.zone.put(
        "default._bimi.example.test.",
        "v=BIMI1; l=https://logo.example.test/parent.svg;",
    );
    w.zone.put(
        "default._bimi.news.example.test.",
        &format!("v=BIMI1; l={LOGO_URL};"),
    );
    w.web.put(LOGO_URL, SVG.as_bytes());
    let report =
        "Authentication-Results: mx.recv.test; spf=pass smtp.mailfrom=news.example.test\r\n";
    let raw = mail(
        &format!("{report}{OWN_HOP}"),
        "news@news.example.test",
        BODY,
    );
    assert_eq!(logo(&w, &raw).unwrap().unwrap().domain, "news.example.test");
}

fn selector_mail(covered: bool) -> Vec<u8> {
    let values = [
        ("From", "news@example.test"),
        ("BIMI-Selector", "v=BIMI1; s=brand"),
    ];
    let h: &[&str] = if covered {
        &["from", "bimi-selector"]
    } else {
        &["from"]
    };
    dkim_signed("", "example.test", "", h, &values, BODY)
}

#[test]
fn a_bimi_selector_is_honored_only_when_a_dkim_signature_covers_it() {
    for (covered, expected) in [(true, "brand"), (false, "default")] {
        let w = bimi_world();
        w.zone.put("fixed._domainkey.example.test.", &ed_record());
        w.zone.put(
            "brand._bimi.example.test.",
            "v=BIMI1; l=https://logo.example.test/brand.svg;",
        );
        w.web
            .put("https://logo.example.test/brand.svg", SVG.as_bytes());
        let found = logo(&w, &selector_mail(covered)).unwrap().unwrap();
        assert_eq!(found.selector, expected, "covered: {covered}");
    }
}

// ------------------------------------------------------------ evidence

fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let length = content.len();
    if length < 0x80 {
        out.push(u8::try_from(length).unwrap());
    } else {
        let bytes: Vec<u8> = length
            .to_be_bytes()
            .into_iter()
            .skip_while(|byte| *byte == 0)
            .collect();
        out.push(0x80 | u8::try_from(bytes.len()).unwrap());
        out.extend(bytes);
    }
    out.extend_from_slice(content);
    out
}

/// The RFC 3709 logotype extension with `embedded` as the data URI and a
/// SHA-256 hash of `hashed`.
fn logotype(embedded: &[u8], hashed: &[u8]) -> Vec<u8> {
    let uri = format!("data:image/svg+xml;base64,{}", STANDARD.encode(embedded));
    let algorithm = der(0x30, &der(0x06, SHA256_OID));
    let pair = der(
        0x30,
        &[algorithm, der(0x04, &Sha256::digest(hashed))].concat(),
    );
    let details = der(
        0x30,
        &[
            der(0x16, b"image/svg+xml"),
            der(0x30, &pair),
            der(0x30, &der(0x16, uri.as_bytes())),
        ]
        .concat(),
    );
    let images = der(0x30, &der(0x30, &details));
    der(0x30, &der(0xA2, &der(0xA0, &images)))
}

/// What a test mark certificate looks like.
struct Mark {
    names: Vec<&'static str>,
    embedded: Vec<u8>,
    hashed: Vec<u8>,
    usage: bool,
    logotype: bool,
    expired: bool,
    /// Where the certificate says its issuer's revocation list is.
    list_url: Option<&'static str>,
    /// Where the certificate says its OCSP responder is.
    ocsp_url: Option<&'static str>,
    /// Whether the issuer's list revokes the certificate.
    revoked: bool,
}

/// The serial number of every test mark certificate.
const MARK_SERIAL: u64 = 4242;

/// DER of an `AuthorityInfoAccessSyntax` with one OCSP responder at `url`.
fn access_description(url: &str) -> Vec<u8> {
    let method = der(0x06, &[0x2B, 0x06, 0x01, 0x05, 0x05, 0x07, 0x30, 0x01]);
    let location = der(0x86, url.as_bytes());
    der(0x30, &der(0x30, &[method, location].concat()))
}

impl Mark {
    fn valid() -> Self {
        Self {
            names: vec!["example.test"],
            embedded: SVG.as_bytes().to_vec(),
            hashed: SVG.as_bytes().to_vec(),
            usage: true,
            logotype: true,
            expired: false,
            list_url: None,
            ocsp_url: None,
            revoked: false,
        }
    }

    /// The root that signs the certificate and the PEM of the certificate.
    fn issue(&self) -> (Vec<u8>, String) {
        let (root, pem, _) = self.issue_with_list();
        (root, pem)
    }

    /// [`Mark::issue`] and the DER of the root's revocation list, which
    /// names the certificate when `revoked`.
    fn issue_with_list(&self) -> (Vec<u8>, String, Vec<u8>) {
        let root_key = KeyPair::generate().unwrap();
        let mut root = CertificateParams::new(Vec::<String>::new()).unwrap();
        root.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        root.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let mut name = DistinguishedName::new();
        name.push(DnType::OrganizationName, "Test Mark Root");
        root.distinguished_name = name;
        root.not_before = date_time_ymd(2020, 1, 1);
        root.not_after = date_time_ymd(2040, 1, 1);
        let root_cert = root.self_signed(&root_key).unwrap();
        let issuer = Issuer::new(root, &root_key);

        let leaf_key = KeyPair::generate().unwrap();
        let mut leaf = CertificateParams::new(
            self.names
                .iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let mut name = DistinguishedName::new();
        name.push(DnType::OrganizationName, "Example Brand Inc.");
        leaf.distinguished_name = name;
        leaf.serial_number = Some(SerialNumber::from(MARK_SERIAL));
        leaf.not_before = date_time_ymd(2026, 1, 1);
        leaf.not_after = if self.expired {
            date_time_ymd(2026, 6, 1)
        } else {
            date_time_ymd(2030, 1, 1)
        };
        if self.usage {
            leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::Other(vec![
                1, 3, 6, 1, 5, 5, 7, 3, 31,
            ])];
        } else {
            leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        }
        let mut extensions = Vec::new();
        if self.logotype {
            extensions.push(CustomExtension::from_oid_content(
                &[1, 3, 6, 1, 5, 5, 7, 1, 12],
                logotype(&self.embedded, &self.hashed),
            ));
        }
        if let Some(url) = self.ocsp_url {
            extensions.push(CustomExtension::from_oid_content(
                &[1, 3, 6, 1, 5, 5, 7, 1, 1],
                access_description(url),
            ));
        }
        leaf.custom_extensions = extensions;
        if let Some(url) = self.list_url {
            leaf.crl_distribution_points = vec![CrlDistributionPoint {
                uris: vec![url.to_owned()],
            }];
        }
        let cert = leaf.signed_by(&leaf_key, &issuer).unwrap();
        let list = CertificateRevocationListParams {
            this_update: date_time_ymd(2026, 1, 1),
            next_update: date_time_ymd(2040, 1, 1),
            crl_number: SerialNumber::from(1u64),
            issuing_distribution_point: None,
            revoked_certs: if self.revoked {
                vec![RevokedCertParams {
                    serial_number: SerialNumber::from(MARK_SERIAL),
                    revocation_time: date_time_ymd(2026, 3, 1),
                    reason_code: Some(RevocationReason::KeyCompromise),
                    invalidity_date: None,
                }]
            } else {
                Vec::new()
            },
            key_identifier_method: KeyIdMethod::Sha256,
        }
        .signed_by(&issuer)
        .unwrap();
        (
            root_cert.der().to_vec(),
            format!(
                "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
                STANDARD.encode(cert.der())
            ),
            list.der().to_vec(),
        )
    }
}

/// A world whose record points at the evidence `mark` issues, and the
/// roots that trust it. The issuer's revocation list is served at the
/// mark's `list_url`, if it has one.
fn evidence_world(mark: &Mark) -> (World, BimiRoots) {
    let w = world();
    w.zone.put("_dmarc.example.test.", "v=DMARC1; p=reject");
    w.zone.put(
        "default._bimi.example.test.",
        &format!("v=BIMI1; l={LOGO_URL}; a={EVIDENCE_URL};"),
    );
    w.web.put(LOGO_URL, SVG.as_bytes());
    let (root, pem, list) = mark.issue_with_list();
    w.web.put(EVIDENCE_URL, pem.as_bytes());
    if let Some(url) = mark.list_url {
        w.revocation.list(url, &list);
    }
    (w, BimiRoots::from_der(&[root]).unwrap())
}

fn evidence_of(mark: &Mark) -> bimi::Evidence {
    let (w, roots) = evidence_world(mark);
    discovered(&w, &passing_mail(""), &roots).unwrap().evidence
}

#[test]
fn a_mark_certificate_that_vouches_for_the_logo_verifies_it() {
    let (w, roots) = evidence_world(&Mark::valid());
    let w = World {
        auth: Authenticator::new(
            Arc::new(At(NOW)),
            w.zone.clone(),
            w.web.clone(),
            w.revocation.clone(),
        )
        .with_bimi_roots(roots),
        ..w
    };
    let found = logo(&w, &passing_mail("")).unwrap().unwrap();
    assert!(found.verified);
    let certificate = found.certificate.unwrap();
    assert_eq!(certificate.subject, "Example Brand Inc.");
    assert_eq!(certificate.issuer, "Test Mark Root");
    assert!(certificate.not_before < NOW && NOW < certificate.not_after);
    let asked = w.web.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[1].0, EVIDENCE_URL);
}

#[test]
fn the_official_roots_do_not_trust_a_test_issuer() {
    let (w, _) = evidence_world(&Mark::valid());
    assert!(!BimiRoots::official().is_empty());
    let found = logo(&w, &passing_mail("")).unwrap().unwrap();
    assert!(!found.verified);
    assert_eq!(found.certificate, None);
    assert!(!found.svg.0.is_empty());
}

#[test]
fn evidence_from_an_issuer_outside_the_roots_is_refused() {
    let (w, _) = evidence_world(&Mark::valid());
    let (other_root, _) = Mark::valid().issue();
    let roots = BimiRoots::from_der(&[other_root]).unwrap();
    assert_eq!(
        discovered(&w, &passing_mail(""), &roots).unwrap().evidence,
        bimi::Evidence::Refused(EvidenceRefused::Chain)
    );
}

#[test]
fn a_certificate_without_the_brand_indicator_usage_is_refused() {
    let mark = Mark {
        usage: false,
        ..Mark::valid()
    };
    assert_eq!(
        evidence_of(&mark),
        bimi::Evidence::Refused(EvidenceRefused::Chain)
    );
}

#[test]
fn an_expired_certificate_is_refused() {
    let mark = Mark {
        expired: true,
        ..Mark::valid()
    };
    assert_eq!(
        evidence_of(&mark),
        bimi::Evidence::Refused(EvidenceRefused::Chain)
    );
}

#[test]
fn a_certificate_for_another_domain_is_refused() {
    let mark = Mark {
        names: vec!["other.test"],
        ..Mark::valid()
    };
    assert_eq!(
        evidence_of(&mark),
        bimi::Evidence::Refused(EvidenceRefused::Domain)
    );
}

#[test]
fn the_selector_form_of_a_certificate_name_must_match_the_selector() {
    let right = Mark {
        names: vec!["default._bimi.example.test"],
        ..Mark::valid()
    };
    assert!(matches!(evidence_of(&right), bimi::Evidence::Valid(_)));
    let wrong = Mark {
        names: vec!["other._bimi.example.test"],
        ..Mark::valid()
    };
    assert_eq!(
        evidence_of(&wrong),
        bimi::Evidence::Refused(EvidenceRefused::Domain)
    );
}

#[test]
fn a_certificate_without_a_logotype_is_refused() {
    let mark = Mark {
        logotype: false,
        ..Mark::valid()
    };
    assert_eq!(
        evidence_of(&mark),
        bimi::Evidence::Refused(EvidenceRefused::NoLogotype)
    );
}

#[test]
fn a_logotype_that_embeds_another_image_is_refused() {
    let other = SVG.replace("Example", "Other");
    let mark = Mark {
        embedded: other.as_bytes().to_vec(),
        hashed: other.as_bytes().to_vec(),
        ..Mark::valid()
    };
    assert_eq!(
        evidence_of(&mark),
        bimi::Evidence::Refused(EvidenceRefused::LogoMismatch)
    );
}

#[test]
fn a_logotype_whose_hash_does_not_match_its_image_is_refused() {
    let mark = Mark {
        hashed: b"something else".to_vec(),
        ..Mark::valid()
    };
    assert_eq!(
        evidence_of(&mark),
        bimi::Evidence::Refused(EvidenceRefused::LogoMismatch)
    );
}

#[test]
fn evidence_that_is_not_a_certificate_or_cannot_be_fetched_is_refused() {
    let (w, roots) = evidence_world(&Mark::valid());
    w.web.put(EVIDENCE_URL, b"not a pem");
    assert_eq!(
        discovered(&w, &passing_mail(""), &roots).unwrap().evidence,
        bimi::Evidence::Refused(EvidenceRefused::NotACertificate)
    );
    w.web.records_remove(EVIDENCE_URL);
    assert_eq!(
        discovered(&w, &passing_mail(""), &roots).unwrap().evidence,
        bimi::Evidence::Refused(EvidenceRefused::NotACertificate)
    );
}

impl Web {
    fn records_remove(&self, url: &str) {
        self.documents.lock().unwrap().remove(url);
    }
}

#[test]
fn an_evidence_location_that_is_not_https_is_refused_without_a_download() {
    let (w, roots) = evidence_world(&Mark::valid());
    w.zone.clear();
    w.zone.put("_dmarc.example.test.", "v=DMARC1; p=reject");
    w.zone.put(
        "default._bimi.example.test.",
        &format!("v=BIMI1; l={LOGO_URL}; a=http://logo.example.test/mark.pem;"),
    );
    assert_eq!(
        discovered(&w, &passing_mail(""), &roots).unwrap().evidence,
        bimi::Evidence::Refused(EvidenceRefused::BadLocation)
    );
    assert_eq!(w.web.requests(), 1);
}

const LIST_URL: &str = "http://crl.example.test/mark.crl";
const OCSP_URL: &str = "http://ocsp.example.test/";

/// What a message of the BIMI world shows of `mark`: the logo, or none.
fn shown(mark: &Mark) -> (World, Option<SenderLogo>) {
    let (w, roots) = evidence_world(mark);
    let w = World {
        auth: Authenticator::new(
            Arc::new(At(NOW)),
            w.zone.clone(),
            w.web.clone(),
            w.revocation.clone(),
        )
        .with_bimi_roots(roots),
        ..w
    };
    let found = logo(&w, &passing_mail("")).unwrap();
    (w, found)
}

#[test]
fn a_mark_certificate_its_issuer_revoked_shows_no_logo() {
    let mark = Mark {
        list_url: Some(LIST_URL),
        revoked: true,
        ..Mark::valid()
    };
    let (w, found) = shown(&mark);
    assert_eq!(found, None);
    assert_eq!(w.revocation.asked(), [format!("crl {LIST_URL}")]);
    let (w, roots) = evidence_world(&mark);
    assert!(matches!(
        discovered(&w, &passing_mail(""), &roots),
        Err(bimi::Failure::Refused(Refused::MarkRevoked))
    ));
}

#[test]
fn a_mark_certificate_the_list_does_not_name_stays_verified() {
    let mark = Mark {
        list_url: Some(LIST_URL),
        ..Mark::valid()
    };
    let (w, found) = shown(&mark);
    assert!(found.unwrap().verified);
    assert_eq!(w.revocation.asked(), [format!("crl {LIST_URL}")]);
}

#[test]
fn revocation_data_that_cannot_be_had_or_used_revokes_nothing() {
    let mark = Mark {
        list_url: Some(LIST_URL),
        revoked: true,
        ..Mark::valid()
    };
    // The list server is down.
    let (w, roots) = evidence_world(&mark);
    w.revocation.lists.lock().unwrap().clear();
    let found = discovered(&w, &passing_mail(""), &roots).unwrap();
    assert!(matches!(found.evidence, bimi::Evidence::Valid(_)));
    // A list another authority signed names the certificate too, but it
    // is nobody's word about this one.
    let (_, _, forged) = mark.issue_with_list();
    w.revocation.list(LIST_URL, &forged);
    let found = discovered(&w, &passing_mail(""), &roots).unwrap();
    assert!(matches!(found.evidence, bimi::Evidence::Valid(_)));
}

#[test]
fn ocsp_is_asked_first_and_an_answer_that_cannot_be_used_falls_back_to_the_list() {
    let mark = Mark {
        list_url: Some(LIST_URL),
        ocsp_url: Some(OCSP_URL),
        revoked: true,
        ..Mark::valid()
    };
    let (w, roots) = evidence_world(&mark);
    w.revocation.answer(OCSP_URL, b"not an OCSP response");
    assert!(matches!(
        discovered(&w, &passing_mail(""), &roots),
        Err(bimi::Failure::Refused(Refused::MarkRevoked))
    ));
    assert_eq!(
        w.revocation.asked(),
        [format!("ocsp {OCSP_URL}"), format!("crl {LIST_URL}")]
    );
    // What was sent is a request that carries this certificate's serial
    // number (4242, an INTEGER of two bytes).
    let requests = w.revocation.requests.lock().unwrap().clone();
    let request = requests.first().unwrap();
    assert_eq!(request.first(), Some(&0x30));
    assert!(
        request
            .windows(4)
            .any(|window| window == [0x02, 0x02, 0x10, 0x92])
    );
}
