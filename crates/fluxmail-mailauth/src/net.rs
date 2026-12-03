//! The network behind the checks: TXT lookups over the public
//! DNS-over-HTTPS service discovery uses, and HTTPS downloads. Both sit
//! behind traits so tests answer from memory.

use std::time::Duration;

use fluxmail_engine::{RemoteError, RemoteErrorKind};
use fluxmail_net::Network;
use serde::Deserialize;
use ureq::Agent;

const ENDPOINT: &str = "https://cloudflare-dns.com/dns-query";
const TXT: u16 = 16;
const CNAME: u16 = 5;
const MAX_REPLY_BYTES: u64 = 64 * 1024;
const DNS_TIMEOUT: Duration = Duration::from_secs(2);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_DOWNLOAD_REDIRECTS: u32 = 3;

/// Looks up TXT records.
pub trait Dns: Send + Sync {
    /// The TXT records at `name`, each as one string (the character-strings
    /// of one record joined). A name without records, `NXDOMAIN` included,
    /// gives an empty list. `name` consists of DNS labels (letters, digits,
    /// `-`, `_`) and dots only.
    fn txt(&self, name: &str) -> Result<Vec<String>, RemoteError>;
}

/// Downloads documents over HTTPS.
pub trait Https: Send + Sync {
    /// The body at `url`, at most `limit` bytes. A document larger than
    /// that, a status that says the document does not exist and a redirect
    /// to anything but HTTPS are [`RemoteErrorKind::Protocol`]; a server
    /// that cannot be reached or that fails is [`RemoteErrorKind::Unreachable`].
    fn get(&self, url: &str, limit: usize) -> Result<Vec<u8>, RemoteError>;
}

/// The one place this crate builds an HTTP client: HTTPS only, even across
/// redirects, through `network`'s proxy, trusted authorities and pins.
fn agent(network: &Network, timeout: Duration, redirects: u32) -> Agent {
    let config = Agent::config_builder()
        .https_only(true)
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
            agent: agent(network, DNS_TIMEOUT, 0),
        }
    }
}

impl Dns for DohResolver {
    fn txt(&self, name: &str) -> Result<Vec<String>, RemoteError> {
        // `name` was assembled from DNS labels, so it has no URI delimiters.
        let url = format!("{ENDPOINT}?type=TXT&name={name}");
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
        answer(name, &data)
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
            agent: agent(network, DOWNLOAD_TIMEOUT, MAX_DOWNLOAD_REDIRECTS),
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

fn answer(name: &str, data: &[u8]) -> Result<Vec<String>, RemoteError> {
    let reply: Reply = serde_json::from_slice(data).map_err(|_| malformed())?;
    if reply.truncated {
        return Err(malformed());
    }
    match reply.status {
        0 => {}
        3 => return Ok(Vec::new()),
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
            return reply
                .records
                .iter()
                .filter(at_owner)
                .filter(|record| record.kind == TXT)
                .map(|record| text(&record.data).ok_or_else(malformed))
                .collect();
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
            return String::from_utf8(output).ok();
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
        assert_eq!(
            answer("selector._domainkey.example.test.", data).unwrap(),
            ["v=DKIM1; p=ABCDEF="]
        );
    }

    #[test]
    fn a_missing_name_has_no_records_and_a_server_failure_is_temporary() {
        assert!(
            answer("none.example.test", br#"{"Status":3}"#)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            answer("down.example.test", br#"{"Status":2}"#)
                .unwrap_err()
                .kind,
            RemoteErrorKind::Unreachable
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
