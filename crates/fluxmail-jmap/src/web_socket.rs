//! Push over a WebSocket (RFC 8887).
//!
//! The server advertises `urn:ietf:params:jmap:websocket` with
//! `supportsPush`; the client opens the `jmap` sub-protocol on that URL,
//! signs in with the same credential as the API, and enables push with a
//! `WebSocketPushEnable` message. The server then sends `StateChange`
//! objects. A reader thread owns the socket and turns those into the same
//! [`Frame`]s the EventSource reader sends, so waits do not tell the two
//! apart.
//!
//! The socket is dialed through the [`Network`](fluxmail_net::Network) the
//! session runs on (proxy, custom authorities, pins), and is registered with
//! the session's [`Http`] so that an interruption or shutdown cuts it.

use std::io::{self, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::Duration;

use fluxmail_engine::{RemoteError, RemoteErrorKind};
use fluxmail_net::{Link, Timeouts, Transport};
use serde_json::{Map, Value, json};
use tungstenite::client::client;
use tungstenite::http::Uri;
use tungstenite::{Bytes, ClientRequestBuilder, Error, HandshakeError, Message, WebSocket};

use crate::api::protocol;
use crate::http::{Http, interrupted, status_error};
use crate::push::{Frame, Push, Resume, StateChange, TYPES};

/// The sub-protocol RFC 8887 §3 names.
const SUB_PROTOCOL: &str = "jmap";
/// How long a TCP and TLS connect may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long the socket may stay silent before the client pings.
const PING_EVERY: Duration = Duration::from_secs(30);
/// Pings that went unanswered before the connection counts as dead.
const MISSED_PINGS: u32 = 3;
/// The `WebSocketPushEnable` message (RFC 8887 §4.3.5): the types whose
/// changes the client hears of, and the push state to resume from.
fn enable(push_state: Option<&str>) -> String {
    let mut message = Map::new();
    message.insert("@type".to_owned(), "WebSocketPushEnable".into());
    message.insert("dataTypes".to_owned(), json!(TYPES));
    if let Some(state) = push_state {
        message.insert("pushState".to_owned(), state.into());
    }
    Value::Object(message).to_string()
}

/// Connects to the WebSocket endpoint at `url` and starts its reader.
pub(crate) fn open(
    http: &Http,
    url: &str,
    account: &str,
    resume: &Arc<Resume>,
) -> Result<Push, RemoteError> {
    let uri: Uri = url
        .parse()
        .map_err(|_| protocol(format!("the server sent a malformed WebSocket URL ({url})")))?;
    let secure = match uri.scheme_str() {
        Some("wss") => true,
        Some("ws") if !http.https_only() => false,
        _ => {
            return Err(protocol(format!(
                "the server sent a WebSocket URL that is not wss ({url})"
            )));
        }
    };
    let host = uri
        .host()
        .ok_or_else(|| protocol(format!("the WebSocket URL has no host ({url})")))?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let port = uri.port_u16().unwrap_or(if secure { 443 } else { 80 });
    let socket = http
        .network()
        .connect(
            &host,
            port,
            Timeouts::default().with(CONNECT_TIMEOUT, PING_EVERY),
        )
        .map_err(unreachable_error)?;
    let link = Arc::new(Link::new(&socket).map_err(|error| unreachable_error(error.to_string()))?);
    http.register_link(Arc::clone(&link));
    let transport = if secure {
        let config = http
            .network()
            .tls(&host, port, http.client_identity())
            .map_err(unreachable_error)?;
        Transport::tls(&config, &host, socket).map_err(unreachable_error)?
    } else {
        Transport::plain(socket)
    };
    let mut request = ClientRequestBuilder::new(uri).with_sub_protocol(SUB_PROTOCOL);
    if let Some(auth) = http.authorization().and_then(|value| value.to_str().ok()) {
        request = request.with_header("Authorization", auth);
    }
    let (mut socket, _) = client(request, transport).map_err(|error| {
        if http.interrupted() {
            interrupted()
        } else {
            handshake_error(error)
        }
    })?;
    socket
        .send(Message::text(enable(resume.push_state().as_deref())))
        .map_err(|error| unreachable_error(error.to_string()))?;
    let (sender, events) = mpsc::channel();
    let heard = Arc::new(AtomicBool::new(false));
    let reader_heard = Arc::clone(&heard);
    let account = account.to_owned();
    let reader_resume = Arc::clone(resume);
    thread::Builder::new()
        .name("fluxmail-jmap-websocket".to_owned())
        .spawn(move || read_messages(socket, &account, &sender, &reader_heard, &reader_resume))
        .map_err(|error| unreachable_error(format!("cannot start the push reader: {error}")))?;
    Ok(Push::new(events, heard))
}

fn unreachable_error(error: impl ToString) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Unreachable, error.to_string())
}

/// Why the opening handshake failed: the server's refusal when it sent an
/// HTTP status, else the transport's error.
fn handshake_error<S>(error: HandshakeError<S>) -> RemoteError
where
    S: tungstenite::handshake::HandshakeRole,
{
    match error {
        HandshakeError::Failure(Error::Http(response)) => {
            status_error(response.status().as_u16(), None, None)
        }
        HandshakeError::Failure(error) => {
            unreachable_error(format!("the WebSocket handshake failed: {error}"))
        }
        HandshakeError::Interrupted(_) => {
            unreachable_error("the WebSocket handshake did not finish")
        }
    }
}

/// Reads messages from `socket` until it ends, sending a [`Frame::State`]
/// for every `StateChange` that concerns `account` and a final
/// [`Frame::End`]. The socket's read timeout is the ping interval: each
/// quiet interval is answered with a ping, and a connection that stays
/// quiet through [`MISSED_PINGS`] of them is dead. Returns early when nobody
/// listens any more.
fn read_messages<S: Read + Write>(
    mut socket: WebSocket<S>,
    account: &str,
    frames: &Sender<Frame>,
    heard: &AtomicBool,
    resume: &Resume,
) {
    let mut missed = 0;
    let reason = loop {
        match socket.read() {
            Ok(Message::Text(text)) => {
                missed = 0;
                heard.store(true, Ordering::SeqCst);
                if state_change(text.as_str(), account, resume)
                    && frames.send(Frame::State).is_err()
                {
                    return;
                }
            }
            Ok(Message::Close(_)) => break "the server closed the connection".to_owned(),
            // Pings are answered by the library; any frame shows the
            // connection alive.
            Ok(_) => {
                missed = 0;
                heard.store(true, Ordering::SeqCst);
            }
            Err(Error::Io(error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                missed += 1;
                if missed >= MISSED_PINGS {
                    break "the server stayed silent".to_owned();
                }
                if let Err(error) = socket.send(Message::Ping(Bytes::new())) {
                    break format!("the connection broke off: {error}");
                }
            }
            Err(Error::ConnectionClosed | Error::AlreadyClosed) => {
                break "the server closed the connection".to_owned();
            }
            Err(error) => break format!("the connection broke off: {error}"),
        }
    };
    drop(frames.send(Frame::End(reason)));
}

/// Whether `text` is a `StateChange` (RFC 8887 §4.3.2, RFC 8620 §7.1) that
/// is news for `account`: the state of one of its types differs from the one
/// heard before. Other messages (responses, errors) are not news.
fn state_change(text: &str, account: &str, resume: &Resume) -> bool {
    StateChange::parse(text).is_some_and(|change| {
        change.kind.as_deref() == Some("StateChange") && resume.news(&change, account)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_state_change_of_the_account_is_news() {
        let resume = Resume::default();
        let change = r#"{"@type":"StateChange","changed":{"A1":{"Email":"s2"}}}"#;
        assert!(!state_change(change, "B2", &resume));
        assert!(state_change(change, "A1", &resume));
        assert!(!state_change(
            r#"{"@type":"Response","methodResponses":[]}"#,
            "A1",
            &resume
        ));
        assert!(!state_change("not json", "A1", &resume));
    }

    #[test]
    fn a_state_heard_again_is_not_news_and_a_new_one_is() {
        let resume = Resume::default();
        let change = |state: &str, push_state: &str| {
            format!(
                r#"{{"@type":"StateChange","changed":{{"A1":{{"Email":"{state}"}}}},"pushState":"{push_state}"}}"#
            )
        };
        assert!(state_change(&change("s1", "p1"), "A1", &resume));
        assert!(!state_change(&change("s1", "p2"), "A1", &resume));
        assert_eq!(resume.push_state().as_deref(), Some("p2"));
        assert!(state_change(&change("s2", "p3"), "A1", &resume));
    }

    #[test]
    fn the_enable_message_names_the_types_and_the_push_state_to_resume_from() {
        let fresh: Value = serde_json::from_str(&enable(None)).unwrap();
        assert_eq!(
            fresh,
            json!({
                "@type": "WebSocketPushEnable",
                "dataTypes": ["Email", "Mailbox", "EmailSubmission", "Identity"]
            })
        );
        let resumed: Value = serde_json::from_str(&enable(Some("p7"))).unwrap();
        assert_eq!(resumed.get("pushState"), Some(&json!("p7")));
    }
}
