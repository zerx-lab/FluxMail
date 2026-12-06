use fluxmail_engine::RemoteError;
use serde::de::DeserializeOwned;
use serde_json::Value;
use ureq::http::{Method, Uri};

use crate::http::{Http, protocol};
use crate::quota;

const SIMPLE_LIMIT: usize = 5_000_000;
const CHUNK: usize = 1024 * 1024;

pub(crate) fn upload<T: DeserializeOwned>(
    http: &Http,
    method: Method,
    path: &str,
    metadata: &Value,
    raw: &[u8],
) -> Result<Option<T>, RemoteError> {
    let metadata = metadata.to_string();
    // `path` may carry the method's own query parameters.
    let cost = quota::cost(&method, path);
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let path = format!("/upload/gmail/v1/users/me{path}");
    let target = |kind: &str| {
        if query.is_empty() {
            format!("{path}?uploadType={kind}")
        } else {
            format!("{path}?{query}&uploadType={kind}")
        }
    };
    let response = if raw.len() <= SIMPLE_LIMIT {
        let mut boundary = String::from("fluxmail_gmail_upload");
        while raw
            .windows(boundary.len())
            .any(|window| window == boundary.as_bytes())
        {
            boundary.push('x');
        }
        let head = format!(
            "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{metadata}\r\n--{boundary}\r\nContent-Type: message/rfc822\r\n\r\n"
        );
        let tail = format!("\r\n--{boundary}--\r\n");
        let mut body = Vec::with_capacity(head.len() + raw.len() + tail.len());
        body.extend_from_slice(head.as_bytes());
        body.extend_from_slice(raw);
        body.extend_from_slice(tail.as_bytes());
        http.send_upload(
            method,
            &http.endpoint(&target("multipart"))?,
            &[(
                "Content-Type",
                &format!("multipart/related; boundary={boundary}"),
            )],
            &body,
            cost,
        )?
    } else {
        let endpoint = http.endpoint(&target("resumable"))?;
        let response = http.send_upload(
            method,
            &endpoint,
            &[
                ("Content-Type", "application/json; charset=UTF-8"),
                ("X-Upload-Content-Type", "message/rfc822"),
                ("X-Upload-Content-Length", &raw.len().to_string()),
            ],
            metadata.as_bytes(),
            cost,
        )?;
        if response.status().as_u16() == 404 {
            return Ok(None);
        }
        let response = Http::success(response)?;
        let location = response
            .headers()
            .get("location")
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| protocol("Gmail did not return an upload session URI"))?;
        let base: Uri = endpoint
            .parse()
            .map_err(|_| protocol("invalid Gmail upload endpoint"))?;
        let session = if location.starts_with('/') && !location.starts_with("//") {
            http.endpoint(location)?
        } else {
            location.to_owned()
        };
        let uri: Uri = session
            .parse()
            .map_err(|_| protocol("invalid Gmail upload session URI"))?;
        if uri.scheme() != base.scheme() || uri.authority() != base.authority() {
            return Err(protocol("Gmail upload session changed origin"));
        }
        let mut offset = 0;
        let mut queried = false;
        loop {
            let end = (offset + CHUNK).min(raw.len());
            let chunk = raw
                .get(offset..end)
                .ok_or_else(|| protocol("invalid Gmail upload range"))?;
            let range = format!("bytes {offset}-{}/{}", end - 1, raw.len());
            let send = http.send_upload(
                Method::PUT,
                &session,
                &[
                    ("Content-Type", "message/rfc822"),
                    ("Content-Range", &range),
                ],
                chunk,
                cost,
            );
            let interrupted = match &send {
                Ok(response) => {
                    matches!(response.status().as_u16(), 408 | 500 | 502 | 503 | 504)
                        && !response.headers().contains_key("retry-after")
                }
                Err(error) => error.kind == fluxmail_engine::RemoteErrorKind::Unreachable,
            };
            let response = if interrupted && !queried {
                queried = true;
                http.send_upload(
                    Method::PUT,
                    &session,
                    &[("Content-Range", &format!("bytes */{}", raw.len()))],
                    &[],
                    cost,
                )?
            } else {
                send?
            };
            if response.status().as_u16() != 308 {
                if response.status().is_success() && end != raw.len() {
                    return Err(protocol("Gmail completed an incomplete upload"));
                }
                return Http::decode(response).map(Some);
            }
            let next = match response.headers().get("range") {
                Some(value) => value
                    .to_str()
                    .ok()
                    .and_then(|value| value.strip_prefix("bytes=0-"))
                    .and_then(|value| value.parse::<usize>().ok())
                    .and_then(|last| last.checked_add(1)),
                None => Some(0),
            }
            .filter(|next| *next >= offset && *next <= end && *next < raw.len())
            .ok_or_else(|| protocol("Gmail returned an invalid upload range"))?;
            if next == offset && !interrupted {
                return Err(protocol("Gmail did not acknowledge upload progress"));
            }
            if next > offset {
                queried = false;
            }
            offset = next;
        }
    };
    if response.status().as_u16() == 404 {
        return Ok(None);
    }
    Http::decode(response).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{serve_wire, wire};
    use serde_json::json;

    #[test]
    fn large_message_resumes_at_the_acknowledged_offset() {
        let length = SIMPLE_LIMIT + 1;
        let session = "/session?upload_id=1";
        let mut steps = vec![
            wire(
                "POST",
                "/upload/gmail/v1/users/me/messages/send?uploadType=resumable",
                200,
                "Location: /session?upload_id=1\r\n",
                String::new(),
                move |headers, body| {
                    let headers = headers.to_ascii_lowercase();
                    assert!(headers.contains("x-upload-content-type: message/rfc822"));
                    assert!(headers.contains(&format!("x-upload-content-length: {length}")));
                    assert_eq!(body, b"{}");
                },
            ),
            wire(
                "PUT",
                session,
                503,
                "",
                String::new(),
                move |headers, body| {
                    assert!(
                        headers
                            .to_ascii_lowercase()
                            .contains(&format!("content-range: bytes 0-{}/{length}", CHUNK - 1))
                    );
                    assert_eq!(body.len(), CHUNK);
                },
            ),
            wire(
                "PUT",
                session,
                308,
                &format!("Range: bytes=0-{}\r\n", CHUNK / 2 - 1),
                String::new(),
                move |headers, body| {
                    assert!(
                        headers
                            .to_ascii_lowercase()
                            .contains(&format!("content-range: bytes */{length}"))
                    );
                    assert!(body.is_empty());
                },
            ),
        ];
        for offset in (CHUNK / 2..length).step_by(CHUNK) {
            let end = (offset + CHUNK).min(length);
            let last = end == length;
            let headers = if last {
                "Content-Type: application/json\r\n".to_owned()
            } else {
                format!("Range: bytes=0-{}\r\n", end - 1)
            };
            steps.push(wire(
                "PUT",
                session,
                if last { 200 } else { 308 },
                &headers,
                if last {
                    json!({"id":"sent"}).to_string()
                } else {
                    String::new()
                },
                move |headers, body| {
                    assert!(headers.to_ascii_lowercase().contains(&format!(
                        "content-range: bytes {offset}-{}/{length}",
                        end - 1
                    )));
                    assert_eq!(body.len(), end - offset);
                    assert_eq!(body[0], u8::try_from(offset / (CHUNK / 2)).unwrap());
                },
            ));
        }
        let raw: Vec<u8> = (0..length)
            .map(|index| u8::try_from(index / (CHUNK / 2)).unwrap())
            .collect();
        let (http, server) = serve_wire(steps);
        assert_eq!(
            upload::<Value>(&http, Method::POST, "/messages/send", &json!({}), &raw).unwrap(),
            Some(json!({"id":"sent"}))
        );
        server.join().unwrap();
    }
}
