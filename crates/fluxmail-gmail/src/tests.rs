use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    thread::{self, JoinHandle},
    time::Duration,
};

use super::{Http, Session};
use fluxmail_engine::{RemoteError, RemoteErrorKind};
use fluxmail_net::Network;
use serde_json::{Value, json};

pub(crate) fn serve(steps: Vec<(&str, &str, u16, Value)>) -> (Http, JoinHandle<()>) {
    serve_checked(
        steps
            .into_iter()
            .map(|(method, path, status, reply)| (method, path, None, status, reply))
            .collect(),
    )
}

type Step<'a> = (&'a str, &'a str, Option<Value>, u16, Value);

/// Scripted loopback endpoint. `expected` checks the JSON request body when supplied.
pub(crate) fn serve_checked(steps: Vec<Step<'_>>) -> (Http, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let http = Http::new(
        &Network::new(),
        &format!("http://{}", listener.local_addr().unwrap()),
        "test-token",
        false,
    );
    let steps: Vec<_> = steps
        .into_iter()
        .map(|(method, path, expected, status, reply)| {
            (format!("{method} {path} HTTP/1.1"), expected, status, reply)
        })
        .collect();
    let server = thread::spawn(move || {
        for (request, expected, status, reply) in steps {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line.trim_end(), request);
            let mut authorized = false;
            let mut length = 0;
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("authorization") {
                        authorized = value.trim() == "Bearer test-token";
                    }
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap();
                    }
                }
            }
            assert!(authorized);
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            if let Some(expected) = expected {
                assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), expected);
            }
            let payload = if status == 204 {
                String::new()
            } else {
                reply.to_string()
            };
            write!(socket, "HTTP/1.1 {status} Reply\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}", payload.len()).unwrap();
        }
    });
    (http, server)
}

#[test]
fn consent_for_another_mailbox_cannot_attach_its_mail_to_this_account() {
    let (http, server) = serve(vec![(
        "GET",
        "/profile?fields=emailAddress",
        200,
        json!({"emailAddress":"bob@example.org"}),
    )]);
    assert_eq!(
        Session::open(http, "ada@example.org").err().unwrap().kind,
        RemoteErrorKind::Rejected
    );
    server.join().unwrap();
}

#[test]
fn legacy_googlemail_domain_matches_google_profile() {
    let (http, server) = serve(vec![(
        "GET",
        "/profile?fields=emailAddress",
        200,
        json!({"emailAddress":"Ada@gmail.com"}),
    )]);
    Session::open(http, "ada@googlemail.com").unwrap();
    server.join().unwrap();
}

#[test]
fn refused_token_and_google_per_user_rate_limit_have_different_recovery_paths() {
    for (status, reason, expected) in [
        (401, "authError", RemoteErrorKind::Rejected),
        (403, "userRateLimitExceeded", RemoteErrorKind::Unreachable),
        (403, "insufficientPermissions", RemoteErrorKind::Protocol),
    ] {
        let (http, server) = serve(vec![(
            "GET",
            "/profile?fields=emailAddress",
            status,
            json!({"error":{"errors":[{"reason":reason}]}}),
        )]);
        assert_eq!(
            Session::open(http, "ada@example.org").err().unwrap().kind,
            expected
        );
        server.join().unwrap();
    }
}

/// The error of a session opened against an endpoint that answers its one
/// request with `status`, a Google error for `reason` and these headers.
fn open_throttled(status: u16, reason: &str, headers: &[(&str, &str)]) -> RemoteError {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let http = Http::new(
        &Network::new(),
        &format!("http://{}", listener.local_addr().unwrap()),
        "test-token",
        false,
    );
    let extra: String = headers
        .iter()
        .map(|(name, value)| format!("{name}: {value}\r\n"))
        .collect();
    let body = json!({"error":{"errors":[{"reason":reason}]}}).to_string();
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(&mut socket);
        let mut line = String::new();
        while line != "\r\n" {
            line.clear();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
        }
        write!(
            socket,
            "HTTP/1.1 {status} Reply\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    let error = Session::open(http, "ada@example.org").err().unwrap();
    server.join().unwrap();
    error
}

#[test]
fn a_throttled_answer_carries_the_wait_it_asked_for() {
    for (status, reason) in [
        (429, "rateLimitExceeded"),
        (403, "userRateLimitExceeded"),
        (503, "backendError"),
    ] {
        let error = open_throttled(status, reason, &[("Retry-After", "17")]);
        assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{status}");
        assert_eq!(error.retry_after, Some(Duration::from_secs(17)), "{status}");
    }
}

#[test]
fn a_retry_date_counts_from_the_date_of_the_answer() {
    let error = open_throttled(
        429,
        "rateLimitExceeded",
        &[
            ("Date", "Sun, 06 Nov 1994 08:49:37 GMT"),
            ("Retry-After", "Sun, 06 Nov 1994 08:51:07 GMT"),
        ],
    );
    assert_eq!(error.retry_after, Some(Duration::from_secs(90)));

    let undated = open_throttled(
        429,
        "rateLimitExceeded",
        &[("Retry-After", "Sun, 06 Nov 1994 08:51:07 GMT")],
    );
    assert_eq!(undated.retry_after, None);
}

#[test]
fn only_a_throttle_carries_a_wait() {
    assert_eq!(
        open_throttled(429, "rateLimitExceeded", &[]).retry_after,
        None
    );
    let refused = open_throttled(403, "insufficientPermissions", &[("Retry-After", "17")]);
    assert_eq!(refused.kind, RemoteErrorKind::Protocol);
    assert_eq!(refused.retry_after, None);
}
