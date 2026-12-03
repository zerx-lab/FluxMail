//! A small HTTP/1.1 server on loopback for the fake JMAP server: keep-alive,
//! `Content-Length` bodies, and one kind of endless streaming response.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

/// How long a connection may stay silent before the server drops it: a
/// test that hangs fails instead.
const PATIENCE: Duration = Duration::from_secs(30);

/// One request, as far as the fake server cares.
pub(super) struct Request {
    pub(super) method: String,
    pub(super) path: String,
    pub(super) query: String,
    headers: Vec<(String, String)>,
    pub(super) body: Vec<u8>,
}

impl Request {
    /// The value of header `name` (compared case-insensitively).
    pub(super) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// What the server answers.
pub(super) enum Response {
    /// A complete answer.
    Full {
        status: u16,
        headers: Vec<(String, String)>,
        content_type: &'static str,
        body: Vec<u8>,
    },
    /// `200` with the headers of an event stream; the closure writes the
    /// body for as long as it likes, and the connection closes after it.
    Stream(Box<dyn FnOnce(&mut TcpStream) + Send>),
    /// `101 Switching Protocols` with the headers of a WebSocket handshake
    /// answer; the closure owns the connection from then on.
    Upgrade {
        headers: Vec<(String, String)>,
        then: Box<dyn FnOnce(TcpStream) + Send>,
    },
}

impl Response {
    pub(super) fn json(status: u16, body: &serde_json::Value) -> Self {
        Self::Full {
            status,
            headers: Vec::new(),
            content_type: "application/json",
            body: body.to_string().into_bytes(),
        }
    }

    pub(super) fn status(status: u16) -> Self {
        Self::Full {
            status,
            headers: Vec::new(),
            content_type: "text/plain",
            body: Vec::new(),
        }
    }
}

pub(super) trait Handler: Send + Sync + 'static {
    fn handle(&self, request: Request) -> Response;
}

/// Accepts connections until `stop` is set and a last connection wakes the
/// loop; every connection gets a thread.
pub(super) fn serve(listener: TcpListener, stop: Arc<AtomicBool>, handler: Arc<dyn Handler>) {
    thread::spawn(move || {
        for stream in listener.incoming() {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            let Ok(stream) = stream else { continue };
            let handler = Arc::clone(&handler);
            thread::spawn(move || connection(stream, handler.as_ref()));
        }
    });
}

fn connection(stream: TcpStream, handler: &dyn Handler) {
    drop(stream.set_read_timeout(Some(PATIENCE)));
    drop(stream.set_nodelay(true));
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    while let Some(request) = read_request(&mut reader) {
        match handler.handle(request) {
            Response::Full {
                status,
                headers,
                content_type,
                body,
            } => {
                let mut head = format!(
                    "HTTP/1.1 {status} {}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n",
                    reason(status),
                    body.len()
                );
                for (name, value) in headers {
                    head.push_str(&format!("{name}: {value}\r\n"));
                }
                head.push_str("\r\n");
                if writer.write_all(head.as_bytes()).is_err() || writer.write_all(&body).is_err() {
                    return;
                }
            }
            Response::Stream(body) => {
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                            Cache-Control: no-cache\r\nConnection: close\r\n\r\n";
                if writer.write_all(head.as_bytes()).is_ok() {
                    body(&mut writer);
                }
                return;
            }
            Response::Upgrade { headers, then } => {
                let mut head = String::from(
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n",
                );
                for (name, value) in headers {
                    head.push_str(&format!("{name}: {value}\r\n"));
                }
                head.push_str("\r\n");
                if writer.write_all(head.as_bytes()).is_ok() && writer.flush().is_ok() {
                    then(writer);
                }
                return;
            }
        }
    }
}

fn read_request(reader: &mut BufReader<TcpStream>) -> Option<Request> {
    let mut line = String::new();
    if reader.read_line(&mut line).ok()? == 0 {
        return None;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_owned();
    let target = parts.next()?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let (path, query) = (path.to_owned(), query.to_owned());
    let mut headers = Vec::new();
    let mut length = 0usize;
    loop {
        line.clear();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let text = line.trim_end();
        if text.is_empty() {
            break;
        }
        let (name, value) = text.split_once(':')?;
        if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse().ok()?;
        }
        headers.push((name.to_owned(), value.trim().to_owned()));
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some(Request {
        method,
        path,
        query,
        headers,
        body,
    })
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        206 => "Partial Content",
        301 => "Moved Permanently",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        413 => "Payload Too Large",
        416 => "Range Not Satisfiable",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Status",
    }
}
