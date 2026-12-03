//! The network behind the checks: DNS lookups over the public
//! DNS-over-HTTPS service discovery uses, and HTTPS downloads. Both sit
//! behind traits so tests answer from memory.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use fluxmail_engine::{RemoteError, RemoteErrorKind};
use fluxmail_net::Network;
use serde::Deserialize;
use ureq::Agent;

const ENDPOINT: &str = "https://cloudflare-dns.com/dns-query";
const A: u16 = 1;
const CNAME: u16 = 5;
const PTR: u16 = 12;
const MX: u16 = 15;
const TXT: u16 = 16;
const AAAA: u16 = 28;
const MAX_REPLY_BYTES: u64 = 64 * 1024;
const DNS_TIMEOUT: Duration = Duration::from_secs(2);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_DOWNLOAD_REDIRECTS: u32 = 3;

/// Looks up DNS records. Every name consists of DNS labels (letters, digits,
/// `-`, `_`) and dots only. A name without records of the type asked for,
/// `NXDOMAIN` included, gives an empty list; a lookup that failed is an
/// error.
pub trait Dns: Send + Sync {
    /// The TXT records at `name`, each as one string (the character-strings
    /// of one record joined).
    fn txt(&self, name: &str) -> Result<Vec<String>, RemoteError>;

    /// The IPv4 addresses (A records) at `name`.
    fn a(&self, name: &str) -> Result<Vec<Ipv4Addr>, RemoteError>;

    /// The IPv6 addresses (AAAA records) at `name`.
    fn aaaa(&self, name: &str) -> Result<Vec<Ipv6Addr>, RemoteError>;

    /// The mail exchangers (MX records) of `name`, most preferred first,
    /// without the trailing dot. A null MX (RFC 7505) is an empty name.
    fn mx(&self, name: &str) -> Result<Vec<String>, RemoteError>;

    /// The names the reverse zone gives for `ip` (PTR records), without the
    /// trailing dot.
    fn ptr(&self, ip: IpAddr) -> Result<Vec<String>, RemoteError>;

    /// Whether `name` exists: `false` only for `NXDOMAIN`. A name that has
    /// no record of the type asked for, or only names below it, exists
    /// (RFC 8020).
    fn exists(&self, name: &str) -> Result<bool, RemoteError>;
}

/// The name of the reverse zone entry for `ip` (RFC 1035 section 3.5, RFC
/// 3596 section 2.5), with the trailing dot.
pub fn reverse_name(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, d] = ip.octets();
            format!("{d}.{c}.{b}.{a}.in-addr.arpa.")
        }
        IpAddr::V6(ip) => {
            let mut name = String::with_capacity(73);
            for byte in ip.octets().iter().rev() {
                name.push_str(&format!("{:x}.{:x}.", byte & 0x0f, byte >> 4));
            }
            name.push_str("ip6.arpa.");
            name
        }
    }
}

/// Downloads documents over HTTPS.
pub trait Https: Send + Sync {
    /// The body at `url`, at most `limit` bytes. A document larger than
    /// that, a status that says the document does not exist and a redirect
    /// to anything but HTTPS are [`RemoteErrorKind::Protocol`]; a server
    /// that cannot be reached or that fails is [`RemoteErrorKind::Unreachable`].
    fn get(&self, url: &str, limit: usize) -> Result<Vec<u8>, RemoteError>;
}

/// Downloads what says whether a certificate was revoked: certificate
/// revocation lists and OCSP responses. Both live at `http://` URLs as
/// often as at `https://` ones, so they cannot go through [`Https`]; what
/// comes back is checked against the certificate's issuer, so the transport
/// need not be trusted.
pub trait RevocationSource: Send + Sync {
    /// The revocation list at `url`, at most `limit` bytes.
    fn crl(&self, url: &str, limit: usize) -> Result<Vec<u8>, RemoteError>;

    /// The answer of the OCSP responder at `url` to the DER OCSP `request`,
    /// at most `limit` bytes.
    fn ocsp(&self, url: &str, request: &[u8], limit: usize) -> Result<Vec<u8>, RemoteError>;
}

/// The one place this crate builds an HTTP client, through `network`'s
/// proxy, trusted authorities and pins. `https_only` refuses plain HTTP,
/// even across redirects.
fn agent(network: &Network, timeout: Duration, redirects: u32, https_only: bool) -> Agent {
    let config = Agent::config_builder()
        .https_only(https_only)
        .timeout_global(Some(timeout))
        .max_redirects(redirects);
    fluxmail_net::http::agent(network, None, config)
}

/// TXT lookups through a public DNS-over-HTTPS resolver.
pub struct DohResolver {
    agent: Agent,
}

impl DohResolver {
    /// A resolver whose connections run through `network`.
    pub fn new(network: &Network) -> Self {
        Self {
            agent: agent(network, DNS_TIMEOUT, 0, true),
        }
    }
}

impl DohResolver {
    /// The records of type `kind` at `name`, as the resolver's JSON data
    /// strings; `None` for `NXDOMAIN`.
    fn query(&self, name: &str, kind: u16) -> Result<Option<Vec<String>>, RemoteError> {
        // `name` was assembled from DNS labels, so it has no URI delimiters.
        let url = format!("{ENDPOINT}?type={kind}&name={name}");
        let mut response = self
            .agent
            .get(&url)
            .header("Accept", "application/dns-json")
            .call()
            .map_err(unreachable)?;
        let data = response
            .body_mut()
            .with_config()
            .limit(MAX_REPLY_BYTES)
            .read_to_vec()
            .map_err(unreachable)?;
        answer(name, kind, &data)
    }

    fn records(&self, name: &str, kind: u16) -> Result<Vec<String>, RemoteError> {
        Ok(self.query(name, kind)?.unwrap_or_default())
    }
}

impl Dns for DohResolver {
    fn txt(&self, name: &str) -> Result<Vec<String>, RemoteError> {
        self.records(name, TXT)?
            .iter()
            .map(|data| text(data).ok_or_else(malformed))
            .collect()
    }

    fn a(&self, name: &str) -> Result<Vec<Ipv4Addr>, RemoteError> {
        self.records(name, A)?
            .iter()
            .map(|data| data.trim().parse().map_err(|_| malformed()))
            .collect()
    }

    fn aaaa(&self, name: &str) -> Result<Vec<Ipv6Addr>, RemoteError> {
        self.records(name, AAAA)?
            .iter()
            .map(|data| data.trim().parse().map_err(|_| malformed()))
            .collect()
    }

    fn mx(&self, name: &str) -> Result<Vec<String>, RemoteError> {
        let mut exchangers = Vec::new();
        for data in self.records(name, MX)? {
            let (preference, host) = data.trim().split_once(' ').ok_or_else(malformed)?;
            let preference: u16 = preference.parse().map_err(|_| malformed())?;
            exchangers.push((preference, host.trim().trim_end_matches('.').to_owned()));
        }
        exchangers.sort_by_key(|(preference, _)| *preference);
        Ok(exchangers.into_iter().map(|(_, host)| host).collect())
    }

    fn ptr(&self, ip: IpAddr) -> Result<Vec<String>, RemoteError> {
        Ok(self
            .records(&reverse_name(ip), PTR)?
            .into_iter()
            .map(|data| data.trim().trim_end_matches('.').to_owned())
            .collect())
    }

    fn exists(&self, name: &str) -> Result<bool, RemoteError> {
        Ok(self.query(name, A)?.is_some())
    }
}

fn unreachable(error: ureq::Error) -> RemoteError {
    RemoteError::new(
        RemoteErrorKind::Unreachable,
        format!("DNS lookup failed: {error}"),
    )
}

fn malformed() -> RemoteError {
    RemoteError::new(RemoteErrorKind::Protocol, "invalid DNS reply")
}

/// Downloads through `ureq`.
pub struct HttpsClient {
    agent: Agent,
}

impl HttpsClient {
    /// A client whose connections run through `network`.
    pub fn new(network: &Network) -> Self {
        Self {
            agent: agent(network, DOWNLOAD_TIMEOUT, MAX_DOWNLOAD_REDIRECTS, true),
        }
    }
}

impl Https for HttpsClient {
    fn get(&self, url: &str, limit: usize) -> Result<Vec<u8>, RemoteError> {
        let mut response = self.agent.get(url).call().map_err(download_error)?;
        response
            .body_mut()
            .with_config()
            .limit(u64::try_from(limit).unwrap_or(u64::MAX))
            .read_to_vec()
            .map_err(download_error)
    }
}

/// Downloads revocation data through `ureq`.
pub struct RevocationClient {
    agent: Agent,
}

impl RevocationClient {
    /// A client whose connections run through `network`.
    pub fn new(network: &Network) -> Self {
        Self {
            agent: agent(network, DOWNLOAD_TIMEOUT, MAX_DOWNLOAD_REDIRECTS, false),
        }
    }
}

fn read_limited(
    mut response: ureq::http::Response<ureq::Body>,
    limit: usize,
) -> Result<Vec<u8>, RemoteError> {
    response
        .body_mut()
        .with_config()
        .limit(u64::try_from(limit).unwrap_or(u64::MAX))
        .read_to_vec()
        .map_err(download_error)
}

impl RevocationSource for RevocationClient {
    fn crl(&self, url: &str, limit: usize) -> Result<Vec<u8>, RemoteError> {
        read_limited(self.agent.get(url).call().map_err(download_error)?, limit)
    }

    fn ocsp(&self, url: &str, request: &[u8], limit: usize) -> Result<Vec<u8>, RemoteError> {
        let response = self
            .agent
            .post(url)
            .content_type("application/ocsp-request")
            .send(request)
            .map_err(download_error)?;
        read_limited(response, limit)
    }
}

fn download_error(error: ureq::Error) -> RemoteError {
    let kind = match error {
        ureq::Error::StatusCode(400..500)
        | ureq::Error::RequireHttpsOnly(_)
        | ureq::Error::BodyExceedsLimit(_) => RemoteErrorKind::Protocol,
        _ => RemoteErrorKind::Unreachable,
    };
    RemoteError::new(kind, format!("download failed: {error}"))
}

#[derive(Deserialize)]
struct Reply {
    #[serde(rename = "Status")]
    status: u16,
    #[serde(rename = "TC", default)]
    truncated: bool,
    #[serde(rename = "Answer", default)]
    records: Vec<Record>,
}

#[derive(Deserialize)]
struct Record {
    name: String,
    #[serde(rename = "type")]
    kind: u16,
    data: String,
}

/// The `data` of the records of type `kind` at `name`, after the aliases
/// (CNAME) that lead to them; `None` for `NXDOMAIN`.
fn answer(name: &str, kind: u16, data: &[u8]) -> Result<Option<Vec<String>>, RemoteError> {
    let reply: Reply = serde_json::from_slice(data).map_err(|_| malformed())?;
    if reply.truncated {
        return Err(malformed());
    }
    match reply.status {
        0 => {}
        3 => return Ok(None),
        status => {
            return Err(RemoteError::new(
                RemoteErrorKind::Unreachable,
                format!("DNS lookup returned status {status}"),
            ));
        }
    }
    let mut owner = name;
    for _ in 0..=reply.records.len() {
        let at_owner = |record: &&Record| {
            record
                .name
                .trim_end_matches('.')
                .eq_ignore_ascii_case(owner.trim_end_matches('.'))
        };
        let mut aliases = reply
            .records
            .iter()
            .filter(at_owner)
            .filter(|record| record.kind == CNAME);
        if let Some(alias) = aliases.next() {
            if aliases.next().is_some() {
                return Err(malformed());
            }
            owner = &alias.data;
        } else {
            return Ok(Some(
                reply
                    .records
                    .iter()
                    .filter(at_owner)
                    .filter(|record| record.kind == kind)
                    .map(|record| record.data.clone())
                    .collect(),
            ));
        }
    }
    Err(malformed())
}

// DoH JSON represents TXT records in DNS presentation format. Wire
// character-strings within one RDATA concatenate with no separator.
fn text(data: &str) -> Option<String> {
    let mut bytes = data.bytes().peekable();
    let mut output = Vec::with_capacity(data.len());
    while bytes.next_if(u8::is_ascii_whitespace).is_some() {}
    loop {
        if bytes.next()? != b'"' {
            return None;
        }
        loop {
            match bytes.next()? {
                b'"' => break,
                b'\\' => {
                    let first = bytes.next()?;
                    if first.is_ascii_digit() {
                        let second = bytes.next().filter(u8::is_ascii_digit)?;
                        let third = bytes.next().filter(u8::is_ascii_digit)?;
                        let value = u16::from(first - b'0') * 100
                            + u16::from(second - b'0') * 10
                            + u16::from(third - b'0');
                        output.push(u8::try_from(value).ok()?);
                    } else {
                        output.push(first);
                    }
                }
                byte => output.push(byte),
            }
        }
        while bytes.next_if(u8::is_ascii_whitespace).is_some() {}
        if bytes.peek().is_none() {
            return Some(String::from_utf8_lossy(&output).into_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_alias_and_concatenates_one_record_without_other_txt_records() {
        let data = br#"{"Status":0,"Answer":[
            {"name":"selector._domainkey.example.test.","type":5,"data":"rotated.example.test."},
            {"name":"wrong.example.test.","type":16,"data":"\"unrelated\""},
            {"name":"rotated.example.test.","type":16,"data":"\"v=DKIM1; p=ABC\" \"DEF\\061\""}
        ]}"#;
        let records = answer("selector._domainkey.example.test.", TXT, data)
            .unwrap()
            .unwrap();
        let joined: Vec<_> = records.iter().map(|data| text(data).unwrap()).collect();
        assert_eq!(joined, ["v=DKIM1; p=ABCDEF="]);
    }

    #[test]
    fn a_missing_name_has_no_records_and_a_server_failure_is_temporary() {
        assert_eq!(
            answer("none.example.test", A, br#"{"Status":3}"#).unwrap(),
            None
        );
        assert_eq!(
            answer("empty.example.test", A, br#"{"Status":0}"#).unwrap(),
            Some(Vec::new())
        );
        assert_eq!(
            answer("down.example.test", A, br#"{"Status":2}"#)
                .unwrap_err()
                .kind,
            RemoteErrorKind::Unreachable
        );
    }

    #[test]
    fn only_records_of_the_type_asked_for_answer() {
        let data = br#"{"Status":0,"Answer":[
            {"name":"example.test.","type":15,"data":"10 mail.example.test."},
            {"name":"example.test.","type":1,"data":"192.0.2.1"}
        ]}"#;
        assert_eq!(
            answer("example.test.", MX, data).unwrap().unwrap(),
            ["10 mail.example.test."]
        );
        assert_eq!(
            answer("example.test.", A, data).unwrap().unwrap(),
            ["192.0.2.1"]
        );
    }

    #[test]
    fn reverse_names_follow_the_arpa_zones() {
        assert_eq!(
            reverse_name("192.0.2.5".parse().unwrap()),
            "5.2.0.192.in-addr.arpa."
        );
        assert_eq!(
            reverse_name("2001:db8::567:89ab".parse().unwrap()),
            "b.a.9.8.7.6.5.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.8.b.d.0.1.0.0.2.ip6.arpa."
        );
    }

    #[test]
    fn downloads_that_are_final_refusals_differ_from_outages() {
        let kind = |error| download_error(error).kind;
        assert_eq!(
            kind(ureq::Error::StatusCode(404)),
            RemoteErrorKind::Protocol
        );
        assert_eq!(
            kind(ureq::Error::BodyExceedsLimit(10)),
            RemoteErrorKind::Protocol
        );
        assert_eq!(
            kind(ureq::Error::RequireHttpsOnly("http://x".into())),
            RemoteErrorKind::Protocol
        );
        assert_eq!(
            kind(ureq::Error::StatusCode(503)),
            RemoteErrorKind::Unreachable
        );
        assert_eq!(
            kind(ureq::Error::Timeout(ureq::Timeout::Global)),
            RemoteErrorKind::Unreachable
        );
    }
}
