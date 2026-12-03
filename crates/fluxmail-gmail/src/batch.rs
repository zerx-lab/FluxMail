use fluxmail_engine::{RemoteError, parse_retry_after};
use serde::de::DeserializeOwned;
use ureq::http::Method;

use crate::http::{Http, failure, protocol};

pub(crate) const LIMIT: usize = 100;
const BOUNDARY: &str = "fluxmail_gmail_batch";

pub(crate) struct Part {
    pub status: u16,
    headers: String,
    body: String,
}

impl Part {
    pub(crate) fn success(&self) -> Result<(), RemoteError> {
        if (200..300).contains(&self.status) {
            return Ok(());
        }
        let wait = header(&self.headers, "retry-after")
            .and_then(|value| parse_retry_after(value, header(&self.headers, "date")));
        Err(failure(self.status, self.body.as_bytes(), wait))
    }

    pub(crate) fn optional<T: DeserializeOwned>(self) -> Result<Option<T>, RemoteError> {
        if self.status == 404 {
            return Ok(None);
        }
        self.success()?;
        serde_json::from_str(&self.body)
            .map(Some)
            .map_err(|error| protocol(format!("invalid Gmail batch result: {error}")))
    }
}

fn header<'a>(block: &'a str, name: &str) -> Option<&'a str> {
    block.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

pub(crate) fn request(
    http: &Http,
    method: Method,
    paths: &[String],
) -> Result<Vec<Part>, RemoteError> {
    use std::fmt::Write;

    if paths.is_empty() {
        return Ok(Vec::new());
    }
    if paths.len() > LIMIT {
        return Err(protocol("too many Gmail batch requests"));
    }
    let mut body = String::new();
    for (index, path) in paths.iter().enumerate() {
        write!(body, "--{BOUNDARY}\r\nContent-Type: application/http\r\nContent-ID: <{index}>\r\n\r\n{method} /gmail/v1/users/me{path} HTTP/1.1\r\n\r\n\r\n")
            .map_err(|error| protocol(error.to_string()))?;
    }
    write!(body, "--{BOUNDARY}--\r\n").map_err(|error| protocol(error.to_string()))?;
    let mut response = Http::success(http.send_bytes(
        Method::POST,
        &http.endpoint("/batch/gmail/v1")?,
        &[(
            "Content-Type",
            &format!("multipart/mixed; boundary={BOUNDARY}"),
        )],
        body.as_bytes(),
    )?)?;
    let boundary = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            value.split(';').skip(1).find_map(|parameter| {
                let (name, value) = parameter.trim().split_once('=')?;
                name.eq_ignore_ascii_case("boundary")
                    .then(|| format!("--{}", value.trim().trim_matches('"')))
            })
        })
        .ok_or_else(|| protocol("Gmail batch response has no boundary"))?;
    let bytes = response
        .body_mut()
        .with_config()
        .limit(128 * 1024 * 1024)
        .read_to_vec()
        .map_err(|error| protocol(format!("cannot read Gmail batch: {error}")))?;
    let wire =
        std::str::from_utf8(&bytes).map_err(|_| protocol("Gmail batch response is not UTF-8"))?;
    let invalid = || protocol("invalid Gmail batch response");
    let closing = format!("{boundary}--");
    let mut results: Vec<_> = (0..paths.len()).map(|_| None).collect();
    let mut lines = wire.split_inclusive('\n');
    if lines.next().map(str::trim_end) != Some(boundary.as_str()) {
        return Err(invalid());
    }
    loop {
        let mut part = String::new();
        let last = loop {
            let line = lines.next().ok_or_else(invalid)?;
            match line.trim_end() {
                line if line == closing => break true,
                line if line == boundary => break false,
                _ => part.push_str(line),
            }
        };
        let (mime, inner) = part.split_once("\r\n\r\n").ok_or_else(invalid)?;
        let index = header(mime, "content-id")
            .and_then(|id| id.strip_prefix("<response-"))
            .and_then(|id| id.strip_suffix('>'))
            .and_then(|id| id.parse::<usize>().ok())
            .ok_or_else(invalid)?;
        let (status, inner) = inner.split_once("\r\n").ok_or_else(invalid)?;
        let status = status
            .split_ascii_whitespace()
            .nth(1)
            .and_then(|code| code.parse().ok())
            .ok_or_else(invalid)?;
        let (headers, body) = if let Some(body) = inner.strip_prefix("\r\n") {
            ("", body)
        } else {
            inner.split_once("\r\n\r\n").ok_or_else(invalid)?
        };
        let slot = results
            .get_mut(index)
            .filter(|slot| slot.is_none())
            .ok_or_else(invalid)?;
        *slot = Some(Part {
            status,
            headers: headers.to_owned(),
            body: body.to_owned(),
        });
        if last {
            break;
        }
    }
    results
        .into_iter()
        .map(|part| part.ok_or_else(invalid))
        .collect()
}
