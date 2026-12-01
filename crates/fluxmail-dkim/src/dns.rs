//! Blocking TXT lookup over the same public DoH service as discovery.

use std::time::Duration;

use fluxmail_engine::{RemoteError, RemoteErrorKind};
use serde::Deserialize;
use ureq::Agent;

const ENDPOINT: &str = "https://cloudflare-dns.com/dns-query";
const TXT: u16 = 16;
const CNAME: u16 = 5;
const MAX_REPLY_BYTES: u64 = 64 * 1024;

pub(crate) struct Dns {
    agent: Agent,
}

impl Dns {
    pub(crate) fn new() -> Self {
        let config = Agent::config_builder()
            .https_only(true)
            .timeout_global(Some(Duration::from_secs(2)))
            .max_redirects(0)
            .build();
        Self {
            agent: Agent::new_with_config(config),
        }
    }

    pub(crate) fn txt(&self, name: &str) -> Result<Vec<String>, RemoteError> {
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
        format!("DKIM DNS lookup failed: {error}"),
    )
}

fn malformed() -> RemoteError {
    RemoteError::new(RemoteErrorKind::Protocol, "invalid DKIM DNS reply")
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
                format!("DKIM DNS lookup returned status {status}"),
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
                        let second = bytes.next()?;
                        let third = bytes.next()?;
                        if !second.is_ascii_digit() || !third.is_ascii_digit() {
                            return None;
                        }
                        let octet = u16::from(first - b'0') * 100
                            + u16::from(second - b'0') * 10
                            + u16::from(third - b'0');
                        output.push(u8::try_from(octet).ok()?);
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
}
