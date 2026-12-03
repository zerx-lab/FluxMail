//! A look at the certificates a server presents, without trusting them: what
//! a person judges a certificate by when no authority vouches for it.
//!
//! The connection runs only as far as the TLS handshake. Each protocol
//! moves a plain connection to TLS its own way, so the dialog up to that
//! point is spelled out here for the four that do (IMAP, POP3, SMTP and
//! ManageSieve).

use std::io::{self, Read, Write};
use std::net::SocketAddr;

use crate::{ConnectError, Network, Timeouts, Transport};

/// The longest line of a server's answer read before TLS.
const LINE_LIMIT: usize = 8 * 1024;
/// How many lines of answers (a greeting, a capability list) are read before
/// the server counts as not answering.
const LINES_LIMIT: usize = 64;

/// How a server gets from a plain connection to TLS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Upgrade {
    /// TLS from the first byte.
    Implicit,
    /// IMAP `STARTTLS` (RFC 3501).
    Imap,
    /// POP3 `STLS` (RFC 2595).
    Pop3,
    /// SMTP `STARTTLS` (RFC 3207).
    Smtp,
    /// ManageSieve `STARTTLS` (RFC 5804).
    ManageSieve,
}

impl Network {
    /// Connects to `host:port`, upgrades to TLS the way `upgrade` says and
    /// returns the certificates the server presents, its own first. The
    /// chain is not checked: the connection ends after the handshake and
    /// carries no mail.
    pub fn peer_certificates(
        &self,
        host: &str,
        port: u16,
        upgrade: Upgrade,
        timeouts: Timeouts,
    ) -> Result<Vec<Vec<u8>>, ConnectError> {
        let tcp = self.connect(host, port, timeouts)?;
        let config = self.inspector()?;
        let mut transport = if upgrade == Upgrade::Implicit {
            Transport::tls(&config, host, tcp)?
        } else {
            let mut transport = Transport::plain(tcp);
            switch_to_tls(&mut transport, upgrade).map_err(|error| ConnectError::NoTls {
                host: host.to_owned(),
                reason: error.to_string(),
            })?;
            transport.start_tls(&config, host)?;
            transport
        };
        let presented = transport
            .handshake()
            .map(|()| transport.peer_certificates());
        transport.close();
        presented?.ok_or_else(|| ConnectError::NoTls {
            host: host.to_owned(),
            reason: "the server presented no certificate".to_owned(),
        })
    }
}

/// Runs the plain-text dialog up to the server's agreement to start TLS. A
/// refusal is an error of kind `InvalidData` saying what the server said.
fn switch_to_tls(transport: &mut Transport, upgrade: Upgrade) -> io::Result<()> {
    match upgrade {
        Upgrade::Implicit => Ok(()),
        Upgrade::Imap => {
            let greeting = line(transport)?;
            expect(starts(&greeting, "* OK"), &greeting)?;
            send(transport, "a1 STARTTLS")?;
            // Untagged lines may come first.
            for _ in 0..LINES_LIMIT {
                let answer = line(transport)?;
                if let Some(status) = answer.strip_prefix("a1 ") {
                    return expect(starts(status, "OK"), &answer);
                }
            }
            Err(silent())
        }
        Upgrade::Pop3 => {
            let greeting = line(transport)?;
            expect(starts(&greeting, "+OK"), &greeting)?;
            send(transport, "STLS")?;
            let answer = line(transport)?;
            expect(starts(&answer, "+OK"), &answer)
        }
        Upgrade::Smtp => {
            let (code, text) = smtp_reply(transport)?;
            expect(code == 220, &text)?;
            let name = match transport.socket().local_addr()? {
                SocketAddr::V4(address) => format!("[{}]", address.ip()),
                SocketAddr::V6(address) => format!("[IPv6:{}]", address.ip()),
            };
            send(transport, &format!("EHLO {name}"))?;
            let (code, text) = smtp_reply(transport)?;
            expect(code == 250, &text)?;
            send(transport, "STARTTLS")?;
            let (code, text) = smtp_reply(transport)?;
            expect(code == 220, &text)
        }
        Upgrade::ManageSieve => {
            // The greeting is a capability list that ends with `OK`.
            sieve_answer(transport)?;
            send(transport, "STARTTLS")?;
            sieve_answer(transport)
        }
    }
}

/// Reads ManageSieve lines up to the one that says how the command went.
fn sieve_answer(transport: &mut Transport) -> io::Result<()> {
    for _ in 0..LINES_LIMIT {
        let answer = line(transport)?;
        if starts(&answer, "OK") {
            return Ok(());
        }
        if starts(&answer, "NO") || starts(&answer, "BYE") {
            return Err(refused(&answer));
        }
    }
    Err(silent())
}

/// One SMTP reply, which may span lines (RFC 5321 section 4.2.1): its code
/// and the text of its last line.
fn smtp_reply(transport: &mut Transport) -> io::Result<(u16, String)> {
    for _ in 0..LINES_LIMIT {
        let text = line(transport)?;
        let code = text
            .get(..3)
            .and_then(|digits| digits.parse().ok())
            .ok_or_else(|| refused(&text))?;
        match text.as_bytes().get(3) {
            Some(b'-') => {}
            None | Some(b' ') => return Ok((code, text)),
            Some(_) => return Err(refused(&text)),
        }
    }
    Err(silent())
}

/// Whether `line` starts with the word `word`, in any case.
fn starts(line: &str, word: &str) -> bool {
    line.get(..word.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(word))
        && line
            .get(word.len()..)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
}

fn expect(agreed: bool, answer: &str) -> io::Result<()> {
    if agreed { Ok(()) } else { Err(refused(answer)) }
}

fn refused(answer: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("the server answered {answer:?}"),
    )
}

fn silent() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "the server never answered")
}

fn send(transport: &mut Transport, command: &str) -> io::Result<()> {
    transport.write_all(command.as_bytes())?;
    transport.write_all(b"\r\n")?;
    transport.flush()
}

/// One line without its line break. It is read byte by byte so that nothing
/// past it is buffered: after the server's agreement come TLS records.
fn line(transport: &mut Transport) -> io::Result<String> {
    let mut bytes = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        if transport.read(&mut byte)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the server closed the connection",
            ));
        }
        match byte {
            [b'\n'] => break,
            [other] => bytes.push(other),
        }
        if bytes.len() > LINE_LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the server's answer has no end",
            ));
        }
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::thread::JoinHandle;

    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    use rustls::{ServerConfig, ServerConnection, StreamOwned};

    use super::*;

    /// What a test server writes, each step followed by the line it expects
    /// from the client, if any.
    type Script<'a> = Vec<(&'a str, Option<&'a str>)>;

    /// A listener that plays a plain-text script, then (when `tls`) a TLS
    /// handshake with `config`. `script` is what it writes, each step
    /// followed by the client line it expects, if any. Reports the lines
    /// the client sent.
    fn serve(script: Script, config: Option<ServerConfig>) -> (u16, JoinHandle<Vec<String>>) {
        let script: Vec<(String, Option<String>)> = script
            .into_iter()
            .map(|(write, read)| (write.to_owned(), read.map(str::to_owned)))
            .collect();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut tcp, _) = listener.accept().unwrap();
            let mut seen = Vec::new();
            // Nothing of the TLS handshake arrives before the last step is
            // answered, so the reader holds nothing the handshake needs.
            let mut reader = BufReader::new(tcp.try_clone().unwrap());
            for (write, read) in script {
                tcp.write_all(write.as_bytes()).unwrap();
                if let Some(prefix) = read {
                    let mut command = String::new();
                    reader.read_line(&mut command).unwrap();
                    assert!(command.starts_with(&prefix), "{command:?} for {prefix:?}");
                    seen.push(command.trim_end().to_owned());
                }
            }
            if let Some(config) = config {
                let mut stream =
                    StreamOwned::new(ServerConnection::new(Arc::new(config)).unwrap(), tcp);
                while stream.conn.is_handshaking() {
                    if stream.conn.complete_io(&mut stream.sock).is_err() {
                        break;
                    }
                }
            }
            seen
        });
        (port, handle)
    }

    fn identity() -> (Vec<u8>, ServerConfig) {
        let certified = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
        let der = certified.cert.der().to_vec();
        let config =
            ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![CertificateDer::from(der.clone())],
                    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                        certified.signing_key.serialize_der(),
                    )),
                )
                .unwrap();
        (der, config)
    }

    fn inspect(port: u16, upgrade: Upgrade) -> Result<Vec<Vec<u8>>, ConnectError> {
        Network::new().peer_certificates("127.0.0.1", port, upgrade, Timeouts::default())
    }

    #[test]
    fn each_protocol_is_upgraded_the_way_it_agrees_to() {
        let cases: Vec<(Upgrade, Script, Vec<&str>)> = vec![
            (Upgrade::Implicit, vec![], vec![]),
            (
                Upgrade::Imap,
                vec![
                    ("* OK IMAP ready\r\n", Some("a1 STARTTLS")),
                    ("* CAPABILITY IMAP4rev1\r\na1 OK Begin TLS\r\n", None),
                ],
                vec!["a1 STARTTLS"],
            ),
            (
                Upgrade::Pop3,
                vec![("+OK ready\r\n", Some("STLS")), ("+OK go on\r\n", None)],
                vec!["STLS"],
            ),
            (
                Upgrade::Smtp,
                vec![
                    (
                        "220-mx.test\r\n220 ESMTP ready\r\n",
                        Some("EHLO [127.0.0.1]"),
                    ),
                    ("250-mx.test\r\n250 STARTTLS\r\n", Some("STARTTLS")),
                    ("220 2.0.0 Ready to start TLS\r\n", None),
                ],
                vec!["EHLO [127.0.0.1]", "STARTTLS"],
            ),
            (
                Upgrade::ManageSieve,
                vec![
                    (
                        "\"IMPLEMENTATION\" \"test\"\r\n\"STARTTLS\"\r\nOK\r\n",
                        Some("STARTTLS"),
                    ),
                    ("OK \"Begin TLS negotiation now.\"\r\n", None),
                ],
                vec!["STARTTLS"],
            ),
        ];
        for (upgrade, script, commands) in cases {
            let (der, config) = identity();
            let (port, served) = serve(script, Some(config));
            let chain =
                inspect(port, upgrade).unwrap_or_else(|error| panic!("{upgrade:?}: {error}"));
            assert_eq!(chain, vec![der], "{upgrade:?}");
            assert_eq!(served.join().unwrap(), commands, "{upgrade:?}");
        }
    }

    #[test]
    fn a_server_that_will_not_switch_to_tls_is_named_in_the_error() {
        let cases: Vec<(Upgrade, Script)> = vec![
            (
                Upgrade::Imap,
                vec![
                    ("* OK ready\r\n", Some("a1 STARTTLS")),
                    ("a1 NO no TLS here\r\n", None),
                ],
            ),
            (Upgrade::Imap, vec![("* BYE busy\r\n", None)]),
            (
                Upgrade::Pop3,
                vec![("+OK ready\r\n", Some("STLS")), ("-ERR no\r\n", None)],
            ),
            (
                Upgrade::Smtp,
                vec![
                    ("220 ready\r\n", Some("EHLO")),
                    ("250 mx.test\r\n", Some("STARTTLS")),
                    ("502 5.5.1 not offered\r\n", None),
                ],
            ),
            (
                Upgrade::ManageSieve,
                vec![("OK\r\n", Some("STARTTLS")), ("NO \"no TLS\"\r\n", None)],
            ),
        ];
        for (upgrade, script) in cases {
            let (port, served) = serve(script, None);
            let error = inspect(port, upgrade).unwrap_err();
            assert!(
                matches!(&error, ConnectError::NoTls { host, .. } if host == "127.0.0.1"),
                "{upgrade:?}: {error:?}"
            );
            served.join().unwrap();
        }
    }

    #[test]
    fn a_greeting_that_goes_on_forever_is_given_up_on() {
        let endless = format!("{}\r\n", "x".repeat(LINE_LIMIT + 1));
        let (port, served) = serve(vec![(&endless, None)], None);
        let error = inspect(port, Upgrade::Pop3).unwrap_err();
        assert!(matches!(error, ConnectError::NoTls { .. }), "{error:?}");
        served.join().unwrap();
    }
}
