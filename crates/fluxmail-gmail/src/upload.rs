use fluxmail_engine::{RemoteError, RemoteErrorKind};
use serde::de::DeserializeOwned;
use serde_json::Value;
use ureq::{
    Body,
    http::{Method, Response, Uri},
};

use crate::http::{Http, protocol};
use crate::quota;

const SIMPLE_LIMIT: usize = 5_000_000;
const CHUNK: usize = 1024 * 1024;

/// The error of a request after which Gmail may have the whole message:
/// whatever went wrong, only [`RemoteErrorKind::Unreachable`] says that the
/// outcome is unknown.
fn unconfirmed(error: RemoteError) -> RemoteError {
    RemoteError {
        kind: RemoteErrorKind::Unreachable,
        ..error
    }
}

/// The error of a request after which Gmail cannot have the whole message.
/// A lost connection there leaves nothing in doubt, so it becomes
/// [`RemoteErrorKind::Deferred`]: nothing was done, and the same message may
/// be tried again.
pub(crate) fn nothing_sent(error: RemoteError) -> RemoteError {
    if error.kind != RemoteErrorKind::Unreachable {
        return error;
    }
    RemoteError {
        kind: RemoteErrorKind::Deferred,
        message: format!("The message did not reach Gmail. {error}"),
        ..error
    }
}

/// What Gmail made of a message it took. An answer that cannot be read does
/// not undo that.
fn taken<T: DeserializeOwned>(response: Response<Body>) -> Result<T, RemoteError> {
    Http::decode(Http::success(response)?).map_err(unconfirmed)
}

/// Uploads `raw` to `path`; `None` when nothing is there. Fails with
/// [`RemoteErrorKind::Unreachable`] when Gmail may have taken the message,
/// and with any other kind only when it has not.
pub(crate) fn upload<T: DeserializeOwned>(
    http: &Http,
    method: Method,
    path: &str,
    metadata: &Value,
    raw: &[u8],
) -> Result<Option<T>, RemoteError> {
    let metadata = metadata.to_string();
    // `path` may carry the method's own query parameters. Gmail's quota is
    // per method call: the start of an upload pays for all of its chunks.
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
        );
        let response = response.map_err(nothing_sent)?;
        if response.status().as_u16() == 404 {
            return Ok(None);
        }
        let response = Http::success(response).map_err(nothing_sent)?;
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
            // Gmail has the whole message only once it got the last chunk.
            let last = end == raw.len();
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
                0,
            );
            let interrupted = match &send {
                Ok(response) => {
                    matches!(response.status().as_u16(), 408 | 500 | 502 | 503 | 504)
                        && !response.headers().contains_key("retry-after")
                }
                Err(error) => error.kind == RemoteErrorKind::Unreachable,
            };
            let response = if interrupted && !queried {
                queried = true;
                let status = http
                    .send_upload(
                        Method::PUT,
                        &session,
                        &[("Content-Range", &format!("bytes */{}", raw.len()))],
                        &[],
                        0,
                    )
                    .and_then(|response| {
                        if response.status().as_u16() == 308 {
                            Ok(response)
                        } else {
                            Http::success(response)
                        }
                    });
                status.map_err(if last { unconfirmed } else { nothing_sent })?
            } else if last {
                send?
            } else {
                send.map_err(nothing_sent)?
            };
            if response.status().as_u16() != 308 {
                if last {
                    return taken(response).map(Some);
                }
                Http::success(response).map_err(nothing_sent)?;
                return Err(unconfirmed(protocol(
                    "Gmail completed an incomplete upload",
                )));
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
    taken(response).map(Some)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::quota::{Budget, Priority};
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

    #[test]
    fn an_upload_is_charged_once_however_many_chunks_it_takes() {
        let length = 20 * CHUNK;
        let session = "/session?upload_id=1";
        let mut steps = vec![wire(
            "POST",
            "/upload/gmail/v1/users/me/messages/send?uploadType=resumable",
            200,
            "Location: /session?upload_id=1\r\n",
            String::new(),
            |_, _| {},
        )];
        for end in (CHUNK..length).step_by(CHUNK) {
            steps.push(wire(
                "PUT",
                session,
                308,
                &format!("Range: bytes=0-{}\r\n", end - 1),
                String::new(),
                |_, _| {},
            ));
        }
        steps.push(wire(
            "PUT",
            session,
            200,
            "Content-Type: application/json\r\n",
            json!({"id":"sent"}).to_string(),
            |_, _| {},
        ));
        let (http, server) = serve_wire(steps);
        let budget = Arc::new(Budget::default());
        // What background work may use of a minute's quota.
        budget.admit(4_800, Priority::Foreground).unwrap();
        let http = http.with_budget(Arc::clone(&budget));
        let sent = upload::<Value>(
            &http,
            Method::POST,
            "/messages/send",
            &json!({}),
            &vec![b'x'; length],
        );
        assert_eq!(sent.unwrap(), Some(json!({"id":"sent"})));
        server.join().unwrap();
        // One send of 100 units leaves 1,100 of the 6,000.
        budget.admit(1_100, Priority::Foreground).unwrap();
        assert!(budget.admit(1, Priority::Foreground).is_err());
    }

    /// Uploads a message of several chunks; the server answers the start,
    /// then `answers` in order: from the first chunk on, or with `last` from
    /// the last one on, after 308 for those before.
    fn resumable(last: bool, answers: &[u16]) -> RemoteError {
        let length = SIMPLE_LIMIT + 1;
        let session = "/session?upload_id=1";
        let mut steps = vec![wire(
            "POST",
            "/upload/gmail/v1/users/me/messages/send?uploadType=resumable",
            200,
            "Location: /session?upload_id=1\r\n",
            String::new(),
            |_, _| {},
        )];
        if last {
            for end in (CHUNK..length).step_by(CHUNK) {
                steps.push(wire(
                    "PUT",
                    session,
                    308,
                    &format!("Range: bytes=0-{}\r\n", end - 1),
                    String::new(),
                    |_, _| {},
                ));
            }
        }
        for &status in answers {
            steps.push(wire("PUT", session, status, "", String::new(), |_, _| {}));
        }
        let (http, server) = serve_wire(steps);
        let error = upload::<Value>(
            &http,
            Method::POST,
            "/messages/send",
            &json!({}),
            &vec![b'x'; length],
        )
        .unwrap_err();
        server.join().unwrap();
        error
    }

    #[test]
    fn a_failed_status_query_after_the_last_chunk_leaves_the_outcome_unknown() {
        for status in [429, 404, 503] {
            let error = resumable(true, &[503, status]);
            assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{status}");
        }
    }

    #[test]
    fn throttling_before_the_last_chunk_is_reported_as_such() {
        assert_eq!(resumable(false, &[429]).kind, RemoteErrorKind::RateLimited);
    }

    #[test]
    fn a_failure_before_the_last_chunk_says_that_nothing_was_sent() {
        assert_eq!(
            resumable(false, &[503, 503]).kind,
            RemoteErrorKind::Deferred
        );
        let (http, server) = serve_wire(vec![wire(
            "POST",
            "/upload/gmail/v1/users/me/messages/send?uploadType=resumable",
            503,
            "",
            String::new(),
            |_, _| {},
        )]);
        let error = upload::<Value>(
            &http,
            Method::POST,
            "/messages/send",
            &json!({}),
            &vec![b'x'; SIMPLE_LIMIT + 1],
        )
        .unwrap_err();
        server.join().unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Deferred);
    }

    #[test]
    fn a_success_before_the_last_chunk_leaves_the_outcome_unknown() {
        assert_eq!(resumable(false, &[200]).kind, RemoteErrorKind::Unreachable);
    }

    #[test]
    fn an_unreadable_answer_to_a_taken_message_leaves_the_outcome_unknown() {
        let (http, server) = serve_wire(vec![wire(
            "POST",
            "/upload/gmail/v1/users/me/messages/send?uploadType=multipart",
            200,
            "",
            "not json".to_owned(),
            |_, _| {},
        )]);
        let error =
            upload::<Value>(&http, Method::POST, "/messages/send", &json!({}), b"x").unwrap_err();
        server.join().unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    }
}
