//! Reaching a server through a SOCKS4/4a, SOCKS5 (RFC 1928, with RFC 1929
//! user name and password), HTTP CONNECT or HTTPS (CONNECT inside TLS to
//! the proxy) proxy. The proxy resolves the server's name itself, so no
//! lookup of it leaks to the local network.

use std::fmt;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv6Addr};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::ConnectError;

/// How the client talks to the proxy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProxyKind {
    /// SOCKS version 5.
    Socks5,
    /// An HTTP proxy asked to open a tunnel with `CONNECT`.
    HttpConnect,
    /// SOCKS version 4, or 4a for a host name (the proxy resolves it). A
    /// user name is sent as the user id; there is no password.
    Socks4,
    /// An HTTP proxy reached over TLS (verified like any server), then
    /// asked to open a tunnel with `CONNECT`.
    Https,
}

/// A user name and password for the proxy.
#[derive(Clone, PartialEq, Eq)]
pub struct ProxyCredentials {
    pub username: String,
    pub password: String,
}

// Never print the password: logs and panics must not leak it.
impl fmt::Debug for ProxyCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyCredentials")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// The proxy every connection goes through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proxy {
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
    pub credentials: Option<ProxyCredentials>,
}

impl Proxy {
    pub(crate) fn label(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    pub(crate) fn failed(&self, reason: impl Into<String>) -> ConnectError {
        ConnectError::Proxy {
            proxy: self.label(),
            reason: reason.into(),
        }
    }
}

/// Asks the proxy, already connected on `tcp`, to open a tunnel to
/// `host:port`. On success `tcp` carries the server's bytes, starting
/// with nothing the proxy added. An [`Https`](ProxyKind::Https) proxy is
/// spoken to with `CONNECT` like an HTTP one; `tcp` is then the TLS
/// session with the proxy.
pub(crate) fn tunnel(
    tcp: &mut (impl Read + Write),
    proxy: &Proxy,
    host: &str,
    port: u16,
) -> Result<(), ConnectError> {
    match proxy.kind {
        ProxyKind::Socks4 => socks4(tcp, proxy, host, port),
        ProxyKind::Socks5 => socks5(tcp, proxy, host, port),
        ProxyKind::HttpConnect | ProxyKind::Https => http_connect(tcp, proxy, host, port),
    }
}

fn io_failure(proxy: &Proxy) -> impl Fn(std::io::Error) -> ConnectError + '_ {
    move |error| proxy.failed(format!("the exchange failed: {error}"))
}

fn socks5(
    tcp: &mut (impl Read + Write),
    proxy: &Proxy,
    host: &str,
    port: u16,
) -> Result<(), ConnectError> {
    let io = io_failure(proxy);
    let credentials = proxy.credentials.as_ref();
    // Version 5; no authentication, plus user name and password when we have
    // them.
    let greeting: &[u8] = if credentials.is_some() {
        &[5, 2, 0, 2]
    } else {
        &[5, 1, 0]
    };
    tcp.write_all(greeting).map_err(&io)?;
    let mut choice = [0u8; 2];
    tcp.read_exact(&mut choice).map_err(&io)?;
    let [version, method] = choice;
    if version != 5 {
        return Err(proxy.failed("the proxy does not speak SOCKS5"));
    }
    match (method, credentials) {
        (0, _) => {}
        (2, Some(credentials)) => {
            let user = credentials.username.as_bytes();
            let password = credentials.password.as_bytes();
            let (Ok(user_length), Ok(password_length)) =
                (u8::try_from(user.len()), u8::try_from(password.len()))
            else {
                return Err(proxy.failed("the proxy user name or password is over 255 bytes"));
            };
            let mut request = vec![1, user_length];
            request.extend_from_slice(user);
            request.push(password_length);
            request.extend_from_slice(password);
            tcp.write_all(&request).map_err(&io)?;
            let mut answer = [0u8; 2];
            tcp.read_exact(&mut answer).map_err(&io)?;
            let [_, status] = answer;
            if status != 0 {
                return Err(proxy.failed("the proxy refused the user name or password"));
            }
        }
        (0xff, _) => {
            return Err(proxy.failed("the proxy accepts none of the offered sign-in methods"));
        }
        (other, _) => {
            return Err(proxy.failed(format!("the proxy chose unsupported method {other}")));
        }
    }

    // CONNECT, with the address as a name unless it is a literal.
    let mut request = vec![5, 1, 0];
    let literal = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host);
    match literal.parse::<IpAddr>() {
        Ok(IpAddr::V4(address)) => {
            request.push(1);
            request.extend_from_slice(&address.octets());
        }
        Ok(IpAddr::V6(address)) => {
            request.push(4);
            request.extend_from_slice(&address.octets());
        }
        Err(_) => {
            let name = host.as_bytes();
            let length = u8::try_from(name.len())
                .map_err(|_| proxy.failed("the server name is over 255 bytes"))?;
            request.push(3);
            request.push(length);
            request.extend_from_slice(name);
        }
    }
    request.extend_from_slice(&port.to_be_bytes());
    tcp.write_all(&request).map_err(&io)?;

    let mut header = [0u8; 4];
    tcp.read_exact(&mut header).map_err(&io)?;
    let [version, reply, _, address_type] = header;
    if version != 5 {
        return Err(proxy.failed("the proxy does not speak SOCKS5"));
    }
    if reply != 0 {
        return Err(proxy.failed(match reply {
            1 => "general SOCKS server failure",
            2 => "the proxy's rules do not allow the connection",
            3 => "network unreachable",
            4 => "host unreachable",
            5 => "connection refused by the server",
            6 => "TTL expired",
            7 => "the proxy does not support CONNECT",
            8 => "the proxy does not support the address type",
            _ => "the proxy refused the connection",
        }));
    }
    // The bound address that follows is of no use: read and drop it.
    let remaining = match address_type {
        1 => 4 + 2,
        4 => 16 + 2,
        3 => {
            let mut length = [0u8; 1];
            tcp.read_exact(&mut length).map_err(&io)?;
            let [length] = length;
            usize::from(length) + 2
        }
        _ => return Err(proxy.failed("the proxy answered with an unknown address type")),
    };
    let mut bound = vec![0u8; remaining];
    tcp.read_exact(&mut bound).map_err(&io)?;
    Ok(())
}

/// SOCKS4 (and 4a, which sends a name for the proxy to resolve) CONNECT.
/// The only credential SOCKS4 has is a user id; a password is not sent.
fn socks4(
    tcp: &mut (impl Read + Write),
    proxy: &Proxy,
    host: &str,
    port: u16,
) -> Result<(), ConnectError> {
    let io = io_failure(proxy);
    let mut request = vec![4, 1];
    request.extend_from_slice(&port.to_be_bytes());
    let literal = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host);
    let name = match literal.parse::<IpAddr>() {
        Ok(IpAddr::V4(address)) => {
            request.extend_from_slice(&address.octets());
            None
        }
        Ok(IpAddr::V6(_)) => return Err(proxy.failed("SOCKS4 cannot reach an IPv6 address")),
        Err(_) => {
            if host.is_empty() || host.len() > 255 || host.bytes().any(|byte| byte == 0) {
                return Err(proxy.failed("the server name is empty, over 255 bytes or has a NUL"));
            }
            // 0.0.0.x with x non-zero tells a 4a proxy that a name follows.
            request.extend_from_slice(&[0, 0, 0, 1]);
            Some(host)
        }
    };
    if let Some(credentials) = &proxy.credentials {
        if credentials.username.bytes().any(|byte| byte == 0) {
            return Err(proxy.failed("the proxy user id has a NUL"));
        }
        request.extend_from_slice(credentials.username.as_bytes());
    }
    request.push(0);
    if let Some(name) = name {
        request.extend_from_slice(name.as_bytes());
        request.push(0);
    }
    tcp.write_all(&request).map_err(&io)?;

    let mut reply = [0u8; 8];
    tcp.read_exact(&mut reply).map_err(&io)?;
    let [version, status, ..] = reply;
    if version != 0 {
        return Err(proxy.failed("the proxy does not speak SOCKS4"));
    }
    match status {
        90 => Ok(()),
        91 => Err(proxy.failed("the proxy rejected or failed the request")),
        92 => Err(proxy.failed("the proxy cannot reach the identd of this client")),
        93 => Err(proxy.failed("the identd of this client disagrees with the user id")),
        other => Err(proxy.failed(format!("the proxy answered with unknown status {other}"))),
    }
}

/// The longest proxy answer read before giving up.
const MAX_ANSWER: usize = 16 * 1024;

fn http_connect(
    tcp: &mut (impl Read + Write),
    proxy: &Proxy,
    host: &str,
    port: u16,
) -> Result<(), ConnectError> {
    let io = io_failure(proxy);
    let authority = match host.parse::<Ipv6Addr>() {
        Ok(_) => format!("[{host}]:{port}"),
        Err(_) => format!("{host}:{port}"),
    };
    if authority.chars().any(|c| c.is_control() || c == ' ') {
        return Err(proxy.failed("the server name contains spaces or control characters"));
    }
    let mut request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some(credentials) = &proxy.credentials {
        let encoded = STANDARD.encode(format!("{}:{}", credentials.username, credentials.password));
        request.push_str(&format!("Proxy-Authorization: Basic {encoded}\r\n"));
    }
    request.push_str("\r\n");
    tcp.write_all(request.as_bytes()).map_err(&io)?;

    // Byte by byte: whatever follows the blank line belongs to the server
    // (its greeting may already be on the wire) and must stay unread.
    let mut answer = Vec::new();
    let mut byte = [0u8; 1];
    while !answer.ends_with(b"\r\n\r\n") {
        if answer.len() >= MAX_ANSWER {
            return Err(proxy.failed("the proxy's answer is too long"));
        }
        let read = tcp.read(&mut byte).map_err(&io)?;
        if read == 0 {
            return Err(proxy.failed("the proxy closed the connection"));
        }
        answer.extend_from_slice(&byte);
    }
    let text = String::from_utf8_lossy(&answer);
    let status_line = text.lines().next().unwrap_or_default();
    let mut words = status_line.split_whitespace();
    let version = words.next().unwrap_or_default();
    let status = words.next().unwrap_or_default();
    if !version.starts_with("HTTP/1.") {
        return Err(proxy.failed("the proxy does not speak HTTP"));
    }
    match status {
        s if s.starts_with('2') && s.len() == 3 => Ok(()),
        "407" => Err(proxy.failed("the proxy requires a user name and password")),
        _ => Err(proxy.failed(format!("the proxy refused the tunnel: {status_line}"))),
    }
}

#[cfg(test)]
mod tests {
    use std::net::{TcpListener, TcpStream};
    use std::thread::JoinHandle;

    use super::*;

    fn proxy(kind: ProxyKind, port: u16, credentials: Option<(&str, &str)>) -> Proxy {
        Proxy {
            kind,
            host: "127.0.0.1".to_owned(),
            port,
            credentials: credentials.map(|(username, password)| ProxyCredentials {
                username: username.to_owned(),
                password: password.to_owned(),
            }),
        }
    }

    /// Serves one connection with `script` and returns what it saw.
    fn fake<R: Send + 'static>(
        script: impl FnOnce(TcpStream) -> R + Send + 'static,
    ) -> (u16, JoinHandle<R>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || script(listener.accept().unwrap().0));
        (port, handle)
    }

    fn read_exact(tcp: &mut TcpStream, count: usize) -> Vec<u8> {
        let mut buffer = vec![0; count];
        tcp.read_exact(&mut buffer).unwrap();
        buffer
    }

    #[test]
    fn socks5_with_a_name_resolves_at_the_proxy() {
        let (port, server) = fake(|mut tcp| {
            assert_eq!(read_exact(&mut tcp, 3), [5, 1, 0]);
            tcp.write_all(&[5, 0]).unwrap();
            let head = read_exact(&mut tcp, 5);
            assert_eq!(head, [5, 1, 0, 3, 17]);
            let name = read_exact(&mut tcp, 17);
            let port = read_exact(&mut tcp, 2);
            tcp.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).unwrap();
            // The server's own bytes follow the reply at once.
            tcp.write_all(b"* OK hello\r\n").unwrap();
            (String::from_utf8(name).unwrap(), port)
        });
        let mut tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
        tunnel(
            &mut tcp,
            &proxy(ProxyKind::Socks5, port, None),
            "imap.example.test",
            993,
        )
        .unwrap();
        let mut greeting = [0u8; 12];
        tcp.read_exact(&mut greeting).unwrap();
        assert_eq!(&greeting, b"* OK hello\r\n");
        let (name, port) = server.join().unwrap();
        assert_eq!(name, "imap.example.test");
        assert_eq!(port, 993u16.to_be_bytes());
    }

    #[test]
    fn socks5_authenticates_and_sends_address_literals_as_addresses() {
        let (port, server) = fake(|mut tcp| {
            assert_eq!(read_exact(&mut tcp, 4), [5, 2, 0, 2]);
            tcp.write_all(&[5, 2]).unwrap();
            let auth = read_exact(&mut tcp, 1 + 1 + 3 + 1 + 2);
            tcp.write_all(&[1, 0]).unwrap();
            let request = read_exact(&mut tcp, 4 + 4 + 2);
            tcp.write_all(&[
                5, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ])
            .unwrap();
            (auth, request)
        });
        let mut tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let proxy = proxy(ProxyKind::Socks5, port, Some(("bob", "pw")));
        tunnel(&mut tcp, &proxy, "192.0.2.9", 25).unwrap();
        let (auth, request) = server.join().unwrap();
        assert_eq!(auth, [1, 3, b'b', b'o', b'b', 2, b'p', b'w']);
        assert_eq!(request, [5, 1, 0, 1, 192, 0, 2, 9, 0, 25]);
    }

    #[test]
    fn socks5_failures_say_why() {
        let (port, server) = fake(|mut tcp| {
            read_exact(&mut tcp, 3);
            tcp.write_all(&[5, 0]).unwrap();
            read_exact(&mut tcp, 4 + 1 + 6 + 2);
            tcp.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).unwrap();
        });
        let mut tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let error =
            tunnel(&mut tcp, &proxy(ProxyKind::Socks5, port, None), "a.test", 1).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("connection refused by the server"),
            "{error}"
        );
        server.join().unwrap();

        let (port, server) = fake(|mut tcp| {
            read_exact(&mut tcp, 4);
            tcp.write_all(&[5, 0xff]).unwrap();
        });
        let mut tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let with_login = proxy(ProxyKind::Socks5, port, Some(("a", "b")));
        let error = tunnel(&mut tcp, &with_login, "a.test", 1).unwrap_err();
        assert!(error.to_string().contains("accepts none"), "{error}");
        server.join().unwrap();
    }

    #[test]
    fn http_connect_sends_basic_credentials_and_leaves_the_servers_bytes() {
        let (port, server) = fake(|mut tcp| {
            let mut request = Vec::new();
            let mut byte = [0u8; 1];
            while !request.ends_with(b"\r\n\r\n") {
                tcp.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            tcp.write_all(
                b"HTTP/1.1 200 Connection established\r\nVia: fake\r\n\r\n220 smtp ready\r\n",
            )
            .unwrap();
            String::from_utf8(request).unwrap()
        });
        let mut tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let proxy = proxy(ProxyKind::HttpConnect, port, Some(("bob", "pw")));
        tunnel(&mut tcp, &proxy, "smtp.example.test", 465).unwrap();
        let mut greeting = [0u8; 16];
        tcp.read_exact(&mut greeting).unwrap();
        assert_eq!(&greeting, b"220 smtp ready\r\n");
        let request = server.join().unwrap();
        assert_eq!(
            request,
            "CONNECT smtp.example.test:465 HTTP/1.1\r\nHost: smtp.example.test:465\r\n\
Proxy-Authorization: Basic Ym9iOnB3\r\n\r\n"
        );
    }

    #[test]
    fn http_connect_refusals_are_reported() {
        let (port, server) = fake(|mut tcp| {
            let mut byte = [0u8; 1];
            let mut seen = Vec::new();
            while !seen.ends_with(b"\r\n\r\n") {
                tcp.read_exact(&mut byte).unwrap();
                seen.push(byte[0]);
            }
            tcp.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n")
                .unwrap();
        });
        let mut tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let error = tunnel(
            &mut tcp,
            &proxy(ProxyKind::HttpConnect, port, None),
            "a.test",
            1,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("requires a user name and password"),
            "{error}"
        );
        server.join().unwrap();
    }

    #[test]
    fn socks4a_sends_the_name_for_the_proxy_to_resolve() {
        let (port, server) = fake(|mut tcp| {
            // VN CD DSTPORT DSTIP=0.0.0.1, USERID "bob" NUL, host NUL.
            let request = read_exact(&mut tcp, 2 + 2 + 4 + 4 + 17 + 1);
            tcp.write_all(&[0, 90, 0, 0, 0, 0, 0, 0]).unwrap();
            tcp.write_all(b"220 ready\r\n").unwrap();
            request
        });
        let mut tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let proxy = proxy(ProxyKind::Socks4, port, Some(("bob", "ignored")));
        tunnel(&mut tcp, &proxy, "imap.example.test", 993).unwrap();
        let mut greeting = [0u8; 11];
        tcp.read_exact(&mut greeting).unwrap();
        assert_eq!(&greeting, b"220 ready\r\n");
        let mut expected = vec![4, 1];
        expected.extend_from_slice(&993u16.to_be_bytes());
        expected.extend_from_slice(&[0, 0, 0, 1]);
        expected.extend_from_slice(b"bob\0imap.example.test\0");
        assert_eq!(server.join().unwrap(), expected);
    }

    #[test]
    fn socks4_sends_an_ipv4_literal_as_an_address() {
        let (port, server) = fake(|mut tcp| {
            let request = read_exact(&mut tcp, 2 + 2 + 4 + 1);
            tcp.write_all(&[0, 90, 0, 0, 0, 0, 0, 0]).unwrap();
            request
        });
        let mut tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
        tunnel(
            &mut tcp,
            &proxy(ProxyKind::Socks4, port, None),
            "192.0.2.9",
            25,
        )
        .unwrap();
        assert_eq!(server.join().unwrap(), [4, 1, 0, 25, 192, 0, 2, 9, 0]);
    }

    #[test]
    fn socks4_refusals_and_ipv6_are_reported() {
        let (port, server) = fake(|mut tcp| {
            read_exact(&mut tcp, 2 + 2 + 4 + 1 + 7);
            tcp.write_all(&[0, 91, 0, 0, 0, 0, 0, 0]).unwrap();
        });
        let mut tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let error =
            tunnel(&mut tcp, &proxy(ProxyKind::Socks4, port, None), "a.test", 1).unwrap_err();
        assert!(error.to_string().contains("rejected or failed"), "{error}");
        server.join().unwrap();

        // Nothing is sent for an address SOCKS4 cannot express.
        let (port, server) = fake(|_tcp| ());
        let mut tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let error = tunnel(&mut tcp, &proxy(ProxyKind::Socks4, port, None), "::1", 1).unwrap_err();
        assert!(error.to_string().contains("IPv6"), "{error}");
        server.join().unwrap();
    }

    #[test]
    fn debug_output_never_shows_the_password() {
        let shown = format!(
            "{:?}",
            proxy(ProxyKind::Socks5, 1, Some(("bob", "hunter2")))
        );
        assert!(shown.contains("bob"));
        assert!(!shown.contains("hunter2"));
    }
}
