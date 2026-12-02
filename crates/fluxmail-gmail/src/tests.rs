use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    thread::{self, JoinHandle},
    time::Duration,
};

use super::{Http, Session};
use fluxmail_engine::RemoteErrorKind;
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
