use std::{ops::Range, sync::Arc};

use fluxmail_engine::{RemoteError, RemoteErrorKind, parse_retry_after};
use serde::de::DeserializeOwned;
use ureq::http::Method;

use crate::http::{Http, failure, protocol};

pub(crate) const LIMIT: usize = 25;
pub(crate) const READ_LIMIT: usize = 10;
const BOUNDARY: &str = "fluxmail_gmail_batch";

pub(crate) struct Part {
    pub status: u16,
    body: Result<(Arc<Vec<u8>>, Range<usize>), RemoteError>,
}

impl Part {
    pub(crate) fn success(self) -> Result<(), RemoteError> {
        self.body.map(drop)
    }

    pub(crate) fn optional<T: DeserializeOwned>(self) -> Result<Option<T>, RemoteError> {
        if self.status == 404 {
            return Ok(None);
        }
        let (wire, range) = self.body?;
        let body = wire
            .get(range)
            .ok_or_else(|| invalid("invalid HTTP body range"))?;
        serde_json::from_slice(body)
            .map(Some)
            .map_err(|error| protocol(format!("invalid Gmail batch result: {error}")))
    }
}

fn invalid(detail: &str) -> RemoteError {
    protocol(format!("invalid Gmail batch response: {detail}"))
}

fn boundary(content_type: &str) -> Option<String> {
    let (media, parameters) = content_type.split_once(';')?;
    if !media.trim().eq_ignore_ascii_case("multipart/mixed") {
        return None;
    }
    let mut quoted = false;
    let mut escaped = false;
    let mut boundary = None;
    for parameter in parameters.split(|ch| {
        if escaped {
            escaped = false;
        } else if quoted && ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            quoted = !quoted;
        } else if ch == ';' && !quoted {
            return true;
        }
        false
    }) {
        if parameter.trim().is_empty() {
            continue;
        }
        let (name, value) = parameter.split_once('=')?;
        if name.trim().eq_ignore_ascii_case("boundary") {
            if boundary.is_some() {
                return None;
            }
            boundary = Some(delimiter(value.trim())?);
        }
    }
    if quoted || escaped {
        return None;
    }
    boundary
}

fn delimiter(value: &str) -> Option<String> {
    let quoted = value.starts_with('"');
    let value = if quoted {
        value.strip_prefix('"')?.strip_suffix('"')?
    } else {
        value
    };
    let mut marker = String::with_capacity(2 + value.len().min(70));
    marker.push_str("--");
    let mut bytes = value.bytes();
    while let Some(byte) = bytes.next() {
        let byte = if quoted && byte == b'\\' {
            bytes.next()?
        } else {
            byte
        };
        if marker.len() == 72 || !(byte.is_ascii_alphanumeric() || b"'()+_,-./:=? ".contains(&byte))
        {
            return None;
        }
        marker.push(char::from(byte));
    }
    (marker.len() > 2 && !marker.ends_with(' ')).then_some(marker)
}

fn trim_line_ending(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\r\n")
        .or_else(|| line.strip_suffix(b"\n"))
        .unwrap_or(line)
}

fn take_line<'a>(input: &mut &'a [u8]) -> Option<&'a [u8]> {
    let newline = input.iter().position(|&byte| byte == b'\n')?;
    let (line, rest) = input.split_at_checked(newline + 1)?;
    *input = rest;
    Some(trim_line_ending(line))
}

fn headers<'a, const N: usize>(
    input: &mut &'a [u8],
    names: [&str; N],
) -> Option<[Option<&'a str>; N]> {
    let mut values = [None; N];
    loop {
        let line = take_line(input)?;
        if line.is_empty() {
            return Some(values);
        }
        let mut field = line.splitn(2, |&byte| byte == b':');
        let name = field.next()?;
        let value = field.next()?;
        if name.is_empty()
            || !name
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(byte))
            || value
                .iter()
                .any(|byte| byte.is_ascii_control() && *byte != b'\t')
        {
            return None;
        }
        if let Some((_, slot)) = names
            .iter()
            .zip(&mut values)
            .find(|(key, _)| name.eq_ignore_ascii_case(key.as_bytes()))
        {
            if slot.is_some() {
                return None;
            }
            *slot = Some(std::str::from_utf8(value).ok()?.trim_matches([' ', '\t']));
        }
    }
}

fn response_index(content_id: &str) -> Option<usize> {
    let id = if let Some(id) = content_id.strip_prefix('<') {
        id.strip_suffix('>')?
    } else {
        content_id
    };
    let index = id.strip_prefix("response-")?;
    if index.len() > 1 && index.starts_with('0') {
        return None;
    }
    decimal(index)
}

fn decimal<T: std::str::FromStr>(text: &str) -> Option<T> {
    if !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn status(line: &[u8]) -> Option<u16> {
    let mut fields = line.splitn(3, |&byte| byte == b' ');
    if !matches!(fields.next()?, b"HTTP/1.0" | b"HTTP/1.1") {
        return None;
    }
    let code = std::str::from_utf8(fields.next()?).ok()?;
    let status = decimal(code)?;
    (code.len() == 3 && (200..=599).contains(&status)).then_some(status)
}

fn parse_part(wire: &Arc<Vec<u8>>, range: Range<usize>) -> Result<(usize, Part), RemoteError> {
    let end = range.end;
    let mut input = wire
        .get(range)
        .ok_or_else(|| invalid("invalid part range"))?;
    let [media, id] = headers(&mut input, ["content-type", "content-id"])
        .ok_or_else(|| invalid("invalid MIME headers"))?;
    if !media.is_some_and(|value| {
        let media = value.split_once(';').map_or(value, |(media, _)| media);
        media.trim().eq_ignore_ascii_case("application/http")
    }) {
        return Err(invalid("expected an application/http part"));
    }
    let index = id
        .and_then(response_index)
        .ok_or_else(|| invalid("missing or invalid Content-ID"))?;
    let status = take_line(&mut input)
        .and_then(status)
        .ok_or_else(|| invalid("invalid HTTP status line"))?;
    let [length, transfer, retry_after, date] = headers(
        &mut input,
        ["content-length", "transfer-encoding", "retry-after", "date"],
    )
    .ok_or_else(|| invalid("invalid HTTP headers"))?;
    // For an empty reply the final newline can also terminate the HTTP headers.
    let body = trim_line_ending(input);
    let length = length
        .map(|length| decimal::<usize>(length).ok_or_else(|| invalid("invalid Content-Length")))
        .transpose()?;
    if transfer.is_some()
        || (matches!(status, 204 | 304) && !body.is_empty())
        || (status != 304 && length.is_some_and(|length| length != body.len()))
    {
        return Err(invalid("invalid HTTP body framing"));
    }
    let body = if (200..300).contains(&status) {
        let start = end - input.len();
        Ok((Arc::clone(wire), start..start + body.len()))
    } else {
        let wait = retry_after.and_then(|value| parse_retry_after(value, date));
        Err(failure(status, body, wait))
    };
    Ok((index, Part { status, body }))
}

fn parse(bytes: Vec<u8>, boundary: &str, expected: usize) -> Result<Vec<Part>, RemoteError> {
    let wire = Arc::new(bytes);
    let mut results: Vec<_> = (0..expected).map(|_| None).collect();
    let mut offset = 0;
    let mut part_start = None;
    for line in wire.split_inclusive(|&byte| byte == b'\n') {
        let line_start = offset;
        offset += line.len();
        let Some(suffix) = trim_line_ending(line).strip_prefix(boundary.as_bytes()) else {
            continue;
        };
        let closing = suffix.strip_prefix(b"--");
        if !closing
            .unwrap_or(suffix)
            .iter()
            .all(|&byte| matches!(byte, b' ' | b'\t'))
        {
            continue;
        }
        if let Some(start) = part_start {
            let (index, part) = parse_part(&wire, start..line_start)?;
            let slot = results
                .get_mut(index)
                .ok_or_else(|| invalid("unexpected Content-ID"))?;
            if slot.is_some() {
                return Err(invalid("duplicate Content-ID"));
            }
            *slot = Some(part);
        }
        if closing.is_some() {
            return results
                .into_iter()
                .map(|part| part.ok_or_else(|| invalid("missing response part")))
                .collect();
        }
        part_start = Some(offset);
    }
    Err(invalid("missing closing boundary"))
}

fn observe(http: &Http, parts: &mut [Part]) {
    let Some(error) = parts
        .iter()
        .filter_map(|part| part.body.as_ref().err())
        .filter(|error| error.kind == RemoteErrorKind::RateLimited)
        .max_by_key(|error| error.retry_after)
        .cloned()
    else {
        http.observe_success();
        return;
    };
    let wait = http.observe_batch_error(error, parts.len()).retry_after;
    for part in parts {
        if let Err(error) = &mut part.body
            && error.kind == RemoteErrorKind::RateLimited
        {
            error.retry_after = wait;
        }
    }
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
    let limit = if method == Method::GET {
        READ_LIMIT
    } else {
        LIMIT
    };
    if paths.len() > limit {
        return Err(protocol("too many Gmail batch requests"));
    }
    let mut body = String::new();
    for (index, path) in paths.iter().enumerate() {
        write!(body, "--{BOUNDARY}\r\nContent-Type: application/http\r\nContent-ID: <{index}>\r\n\r\n{method} /gmail/v1/users/me{path} HTTP/1.1\r\n\r\n\r\n")
            .map_err(|error| protocol(error.to_string()))?;
    }
    write!(body, "--{BOUNDARY}--\r\n").map_err(|error| protocol(error.to_string()))?;
    let mut response = http.send_batch(
        &method,
        paths,
        &http.endpoint("/batch/gmail/v1")?,
        &[(
            "Content-Type",
            &format!("multipart/mixed; boundary={BOUNDARY}"),
        )],
        body.as_bytes(),
    )?;
    let boundary = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .and_then(boundary)
        .ok_or_else(|| invalid("missing or invalid multipart boundary"))?;
    let bytes = response
        .body_mut()
        .with_config()
        .limit(128 * 1024 * 1024)
        .read_to_vec()
        .map_err(|error| protocol(format!("cannot read Gmail batch: {error}")))?;
    let mut parts = parse(bytes, &boundary, paths.len())?;
    observe(http, &mut parts);
    Ok(parts)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::{Value, json};

    use super::*;
    use crate::{
        quota::Budget,
        tests::{batch_wire, serve_wire, wire},
    };

    #[test]
    fn gmail_multipart_variants_correlate_by_content_id() {
        let marker =
            boundary(r#"Multipart/Mixed; other="quoted; parameter"; BOUNDARY = "test:reply";"#)
                .unwrap();
        let reply = concat!(
            "This is the MIME preamble.\n",
            "--test:reply-not-a-delimiter\n",
            "--test:reply \t\n",
            "content-type: Application/HTTP; msgtype=response\n",
            "content-id:\tresponse-1\n",
            "\n",
            "HTTP/1.1 204\n",
            "\n",
            "--test:reply\n",
            "Content-Type: application/http\n",
            "Content-ID: <response-0>\n",
            "\n",
            "HTTP/1.1 200 \n",
            "Content-Length: 7\n",
            "Vary: Origin\n",
            "Vary: Referer\n",
            "\n",
            "{\"n\":1}\n",
            "--test:reply--\t\n",
            "MIME epilogue",
        );
        for newline in ["\n", "\r\n"] {
            let mut parts = parse(reply.replace('\n', newline).into_bytes(), &marker, 2)
                .unwrap()
                .into_iter();
            assert_eq!(
                parts.next().unwrap().optional::<Value>().unwrap(),
                Some(json!({"n": 1}))
            );
            let no_content = parts.next().unwrap();
            assert_eq!(no_content.status, 204);
            no_content.success().unwrap();
        }
    }

    fn part(id: &str, http: &str) -> String {
        format!("--reply\r\nContent-Type: application/http\r\nContent-ID: {id}\r\n\r\n{http}")
    }

    #[test]
    fn good_parts_survive_http_and_json_errors_and_share_backoff() {
        let reply = [
            part(
                "<response-1>",
                "HTTP/1.1 429 Too Many Requests\nRetry-After: 3600\n\n{}\n",
            ),
            part("<response-0>", "HTTP/1.1 200 OK\n\n{\"id\":\"good\"}\n"),
            part("<response-2>", "HTTP/1.1 404\n\n"),
            part("<response-3>", "HTTP/1.1 200 OK\n\ninvalid JSON\n"),
            part("<response-4>", "HTTP/1.1 429\nRetry-After: 8\n\n"),
            "--reply--".to_owned(),
        ]
        .concat();
        let (http, server) = serve_wire(vec![wire(
            "POST",
            "/batch/gmail/v1",
            200,
            "Content-Type: multipart/mixed; boundary=\"reply\"\r\n",
            reply,
            |_, _| {},
        )]);
        let budget = Arc::new(Budget::default());
        let http = http.with_budget(Arc::clone(&budget));
        let paths: Vec<_> = (0..5).map(|id| format!("/messages/{id}")).collect();
        let mut parts = request(&http, Method::GET, &paths).unwrap().into_iter();
        assert_eq!(
            parts.next().unwrap().optional::<Value>().unwrap(),
            Some(json!({"id": "good"}))
        );
        let limited = parts.next().unwrap().optional::<Value>().unwrap_err();
        assert_eq!(limited.kind, RemoteErrorKind::RateLimited);
        assert_eq!(limited.retry_after, Some(Duration::from_secs(3600)));
        assert_eq!(parts.next().unwrap().optional::<Value>().unwrap(), None);
        let malformed = parts.next().unwrap().optional::<Value>().unwrap_err();
        assert_eq!(malformed.kind, RemoteErrorKind::Protocol);
        let shorter = parts.next().unwrap().optional::<Value>().unwrap_err();
        assert_eq!(shorter.kind, RemoteErrorKind::RateLimited);
        assert_eq!(shorter.retry_after, limited.retry_after);
        assert_eq!(
            budget
                .admit(5, crate::quota::Priority::Foreground)
                .unwrap_err()
                .kind,
            RemoteErrorKind::RateLimited
        );
        server.join().unwrap();
    }

    #[test]
    fn refuses_ambiguous_and_incomplete_correlation() {
        let ok = "HTTP/1.1 200 OK\r\n\r\n{}\r\n";
        let first = part("<response-0>", ok);
        for (reply, expected) in [
            (format!("{first}{first}--reply--\r\n"), 2),
            (format!("{first}--reply--\r\n"), 2),
            (format!("{}--reply--\r\n", part("<response-1>", ok)), 1),
            (format!("{}--reply--\r\n", part("<response-00>", ok)), 1),
            (format!("{}--reply--\r\n", part("response-", ok)), 1),
            (
                format!(
                    "{}--reply--\r\n",
                    part("<response-0>\r\nContent-ID: <response-0>", ok)
                ),
                1,
            ),
            (
                format!(
                    "{}--reply--\r\n",
                    first.replace("Content-ID: <response-0>\r\n", "")
                ),
                1,
            ),
        ] {
            assert!(parse(reply.into_bytes(), "--reply", expected).is_err());
        }
    }

    #[test]
    fn refuses_truncated_and_malformed_framing() {
        let first = part("<response-0>", "HTTP/1.1 200 OK\r\n\r\n{}\r\n");
        for reply in [
            first.clone(),
            format!("{first}--reply---\r\n"),
            format!(
                "{}--reply--\r\n",
                part("<response-0>", "HTTP/1.1 200 OK\r\n")
            ),
            format!(
                "{}--reply--\r\n",
                part(
                    "<response-0>",
                    "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\n{}\r\n"
                )
            ),
            format!(
                "{}--reply--\r\n",
                part("<response-0>", "BROKEN 200 OK\r\n\r\n{}\r\n")
            ),
            format!(
                "{}--reply--\r\n",
                part("<response-0>", "HTTP/1.1 20 OK\r\n\r\n{}\r\n")
            ),
        ] {
            assert!(parse(reply.into_bytes(), "--reply", 1).is_err());
        }
        for content_type in [
            "text/html; boundary=reply",
            "multipart/mixed; boundary=",
            "multipart/mixed; boundary=\"reply",
            "multipart/mixed; boundary=a; boundary=b",
        ] {
            assert!(boundary(content_type).is_none(), "{content_type:?}");
        }
    }

    #[test]
    fn bounds_read_batches_and_keeps_larger_write_batches() {
        let reads: Vec<_> = (0..=READ_LIMIT)
            .map(|index| format!("/messages/m{index}?format=full"))
            .collect();
        let writes: Vec<_> = (0..=READ_LIMIT)
            .map(|index| format!("/messages/m{index}/trash"))
            .collect();
        let parts: Vec<_> = writes
            .iter()
            .map(|path| (path.as_str(), 200, json!({})))
            .collect();
        let (http, server) = serve_wire(vec![batch_wire("POST", &parts)]);
        assert_eq!(
            request(&http, Method::GET, &reads).err().unwrap().kind,
            RemoteErrorKind::Protocol
        );
        for part in request(&http, Method::POST, &writes).unwrap() {
            part.success().unwrap();
        }
        server.join().unwrap();
    }

    #[test]
    fn rate_limited_batch_halves_adaptive_batch_limit() {
        let paths: Vec<_> = (0..READ_LIMIT)
            .map(|index| format!("/messages/m{index}?format=metadata"))
            .collect();
        let mut parts: Vec<_> = paths
            .iter()
            .map(|path| (path.as_str(), 200, json!({})))
            .collect();
        if let Some(last) = parts.last_mut() {
            last.1 = 429;
            last.2 = json!({
                "error": {
                    "code": 429,
                    "message": "Too many concurrent requests for user.",
                    "errors": [{"reason": "rateLimitExceeded"}]
                }
            });
        }
        let (http, server) = serve_wire(vec![batch_wire("GET", &parts)]);
        let http = http.with_budget(Arc::new(Budget::default()));
        assert_eq!(http.batch_limit(), READ_LIMIT);

        let response = request(&http, Method::GET, &paths).unwrap();
        assert_eq!(
            response.last().unwrap().body.as_ref().err().unwrap().kind,
            RemoteErrorKind::RateLimited
        );
        assert_eq!(http.batch_limit(), (READ_LIMIT / 2).max(1));
        server.join().unwrap();
    }
}
