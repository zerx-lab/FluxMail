//! The native transport for what a certificate points to: an issuer
//! certificate (AIA `caIssuers`), an OCSP responder and a revocation list's
//! distribution point.

use std::{io::ErrorKind, sync::Arc, time::Duration};

use fluxmail_engine::{CertificateFetcher, HttpAnswer, RemoteError, RemoteErrorKind};
use fluxmail_mailauth::Dns;
use fluxmail_net::{
    Network,
    http::{DirectResolver, restricted_agent, restricted_agent_with_resolver},
};
use ureq::{
    Agent, Error, ResponseExt,
    http::{Uri, uri::Scheme},
};

use super::unsubscribe::{is_local_name, is_public_ip, resolve_direct};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// CAs often redirect a distribution point to a mirror, and a company's home
/// page may be four hops away; each hop is dialed through the same address
/// check as the first.
const MAX_REDIRECTS: u32 = 5;
/// Large CAs' revocation lists run to megabytes; an issuer certificate or an
/// OCSP response is kilobytes.
const MAX_BODY: u64 = 8 * 1024 * 1024;

/// Fetches over HTTP or HTTPS without credentials or cookies, over the
/// engine's shared network (its proxy, trusted authorities and pins).
///
/// The URLs come from certificates anyone can make, so they may point inside
/// the reader's own network. A direct connection dials only public
/// addresses, and exactly the ones that were checked, on every redirect hop.
/// Through a proxy, the proxy resolves the name, so only a URL that is
/// itself an address can be checked: what a name reaches is up to the proxy
/// the person chose. A body past eight megabytes is refused.
///
/// A local proxy that maps every name to `198.18.0.0/15` (Fake-IP) gets the
/// same second check through DNS-over-HTTPS as one-click unsubscribe; see
/// [`OneClickHttp`](super::unsubscribe::OneClickHttp).
pub(super) struct HttpCertificates {
    network: Network,
    resolver: Arc<DirectResolver>,
}

impl HttpCertificates {
    pub(super) fn new(network: Network, dns: Arc<dyn Dns>) -> Self {
        let resolver: Arc<DirectResolver> =
            Arc::new(move |host, port, timeout| resolve_direct(&*dns, host, port, timeout));
        Self { network, resolver }
    }
}

/// What is sent: nothing more than a GET, or a POST of `body` as
/// `content_type`.
enum Request<'a> {
    Get,
    Post {
        content_type: &'a str,
        body: &'a [u8],
    },
}

impl CertificateFetcher for HttpCertificates {
    fn fetch(&self, url: &str) -> Result<HttpAnswer, RemoteError> {
        fetch(
            &self.network,
            public_endpoint(url)?,
            &Request::Get,
            Arc::new(is_public_ip),
            Some(Arc::clone(&self.resolver)),
            MAX_BODY,
        )
    }

    fn post(&self, url: &str, content_type: &str, body: &[u8]) -> Result<Vec<u8>, RemoteError> {
        fetch(
            &self.network,
            public_endpoint(url)?,
            &Request::Post { content_type, body },
            Arc::new(is_public_ip),
            Some(Arc::clone(&self.resolver)),
            MAX_BODY,
        )?
        .into_body()
    }
}

fn fetch(
    network: &Network,
    uri: Uri,
    request: &Request<'_>,
    allow: Arc<fluxmail_net::Allow>,
    resolver: Option<Arc<DirectResolver>>,
    limit: u64,
) -> Result<HttpAnswer, RemoteError> {
    let config = Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(MAX_REDIRECTS)
        .timeout_global(Some(REQUEST_TIMEOUT));
    // A new agent per request cannot carry cookies from another one, even if
    // a dependency enables ureq's cookie jar through feature unification.
    let agent = match resolver {
        Some(resolver) => restricted_agent_with_resolver(network, allow, resolver, config),
        None => restricted_agent(network, allow, config),
    };
    let mut response = match request {
        Request::Get => agent.get(uri).call(),
        Request::Post { content_type, body } => agent
            .post(uri)
            .header("content-type", *content_type)
            .send(*body),
    }
    .map_err(failed)?;
    let status = response.status();
    let body = if status.is_client_error() || status.is_server_error() {
        Vec::new()
    } else {
        response
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(failed)?
    };
    Ok(HttpAnswer {
        url: response.get_uri().to_string(),
        status: status.as_u16(),
        body,
    })
}

/// The URL as a destination a certificate may point to: HTTP or HTTPS, no
/// userinfo, and no name that is private by convention (`printer`,
/// `x.local`) before any address is looked at.
fn public_endpoint(url: &str) -> Result<Uri, RemoteError> {
    let uri = endpoint(url)?;
    if uri.host().is_some_and(is_local_name) {
        return Err(unsafe_endpoint());
    }
    Ok(uri)
}

fn endpoint(url: &str) -> Result<Uri, RemoteError> {
    let invalid = || {
        RemoteError::new(
            RemoteErrorKind::Protocol,
            "a certificate may only point to an HTTP or HTTPS URL without userinfo",
        )
    };
    let uri: Uri = url.parse().map_err(|_| invalid())?;
    let authority = uri.authority().ok_or_else(invalid)?;
    if !(uri.scheme() == Some(&Scheme::HTTP) || uri.scheme() == Some(&Scheme::HTTPS))
        || authority.as_str().contains('@')
        || authority.host().is_empty()
    {
        return Err(invalid());
    }
    Ok(uri)
}

fn unsafe_endpoint() -> RemoteError {
    RemoteError::new(
        RemoteErrorKind::Protocol,
        "a certificate may only point to a public network destination",
    )
}

fn failed(error: Error) -> RemoteError {
    match error {
        Error::Io(error) if error.kind() == ErrorKind::PermissionDenied => unsafe_endpoint(),
        Error::BodyExceedsLimit(_) => RemoteError::new(
            RemoteErrorKind::Protocol,
            "the server's answer is larger than certificates and revocation lists are",
        ),
        other => RemoteError::new(
            RemoteErrorKind::Unreachable,
            format!("could not fetch from the server: {other}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::{IpAddr, Ipv4Addr, TcpListener},
        thread,
    };

    use super::*;

    /// What `serve_once` saw: the request line, the lower-cased header names
    /// with values, and the body.
    type Seen = (String, Vec<(String, String)>, Vec<u8>);

    fn loopback() -> Arc<fluxmail_net::Allow> {
        Arc::new(|ip: IpAddr| ip.is_loopback())
    }

    /// A resolver that answers nothing: the refusals never look a name up.
    struct NoDns;

    impl Dns for NoDns {
        fn txt(&self, _: &str) -> Result<Vec<String>, RemoteError> {
            Ok(Vec::new())
        }

        fn a(&self, _: &str) -> Result<Vec<std::net::Ipv4Addr>, RemoteError> {
            Ok(Vec::new())
        }

        fn aaaa(&self, _: &str) -> Result<Vec<std::net::Ipv6Addr>, RemoteError> {
            Ok(Vec::new())
        }

        fn mx(&self, _: &str) -> Result<Vec<String>, RemoteError> {
            Ok(Vec::new())
        }

        fn ptr(&self, _: IpAddr) -> Result<Vec<String>, RemoteError> {
            Ok(Vec::new())
        }

        fn exists(&self, _: &str) -> Result<bool, RemoteError> {
            Ok(false)
        }
    }

    /// Serves one request on loopback and reports what it read. `status` may
    /// carry headers after it.
    fn serve_once(
        listener: TcpListener,
        status: impl std::fmt::Display + Send + 'static,
        answer: Vec<u8>,
    ) -> thread::JoinHandle<Seen> {
        thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut stream = BufReader::new(socket);
            let mut line = String::new();
            stream.read_line(&mut line).unwrap();
            let request_line = line.trim_end().to_owned();
            let mut headers = Vec::new();
            loop {
                line.clear();
                assert_ne!(stream.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                let (name, value) = line.split_once(':').unwrap();
                headers.push((name.to_ascii_lowercase(), value.trim().to_owned()));
            }
            let length = headers
                .iter()
                .find(|(name, _)| name == "content-length")
                .map_or(0, |(_, value)| value.parse().unwrap());
            let mut body = vec![0; length];
            stream.read_exact(&mut body).unwrap();
            let socket = stream.get_mut();
            write!(
                socket,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                answer.len()
            )
            .unwrap();
            socket.write_all(&answer).unwrap();
            socket.flush().unwrap();
            (request_line, headers, body)
        })
    }

    #[test]
    fn refuses_other_schemes_userinfo_and_private_destinations_without_connecting() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let fetcher = HttpCertificates::new(Network::new(), Arc::new(NoDns));
        for url in [
            "ftp://ca.example/issuer.cer".to_owned(),
            "file:///etc/passwd".to_owned(),
            "http://user:pw@ca.example/issuer.cer".to_owned(),
            "/issuer.cer".to_owned(),
            "http://printer/issuer.cer".to_owned(),
            "http://ca.localhost./issuer.cer".to_owned(),
            format!("http://127.0.0.1:{port}/issuer.cer"),
            "http://[::1]/issuer.cer".to_owned(),
            "http://10.0.0.1/issuer.cer".to_owned(),
            "http://169.254.169.254/latest/meta-data".to_owned(),
        ] {
            assert_eq!(
                fetcher.get(&url).unwrap_err().kind,
                RemoteErrorKind::Protocol,
                "{url}"
            );
            assert_eq!(
                fetcher
                    .post(&url, "application/ocsp-request", b"x")
                    .unwrap_err()
                    .kind,
                RemoteErrorKind::Protocol,
                "{url}"
            );
        }
        listener.set_nonblocking(true).unwrap();
        assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    }

    #[test]
    fn gets_a_body_without_credentials_or_cookies() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = serve_once(listener, "200 OK", vec![1, 2, 3]);
        let url = format!("http://localhost:{port}/ca/issuer.cer");
        let answer = fetch(
            &Network::new(),
            url.parse().unwrap(),
            &Request::Get,
            loopback(),
            None,
            1024,
        )
        .unwrap();
        assert_eq!(
            answer,
            HttpAnswer {
                url,
                status: 200,
                body: vec![1, 2, 3],
            }
        );
        let (line, headers, _) = server.join().unwrap();
        assert_eq!(line, "GET /ca/issuer.cer HTTP/1.1");
        assert!(!headers.iter().any(|(name, _)| matches!(
            name.as_str(),
            "authorization" | "proxy-authorization" | "cookie"
        )));
    }

    #[test]
    fn posts_the_request_with_its_content_type() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = serve_once(listener, "200 OK", b"answer".to_vec());
        let body = fetch(
            &Network::new(),
            format!("http://localhost:{port}/ocsp").parse().unwrap(),
            &Request::Post {
                content_type: "application/ocsp-request",
                body: &[0x30, 0x00],
            },
            loopback(),
            None,
            1024,
        )
        .unwrap()
        .into_body()
        .unwrap();
        assert_eq!(body, b"answer");
        let (line, headers, sent) = server.join().unwrap();
        assert_eq!(line, "POST /ocsp HTTP/1.1");
        assert!(headers.contains(&(
            "content-type".to_owned(),
            "application/ocsp-request".to_owned()
        )));
        assert_eq!(sent, [0x30, 0x00]);
    }

    #[test]
    fn an_answer_names_where_its_redirects_led() {
        let landed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let url = format!(
            "http://localhost:{}/cn/?from=apex",
            landed.local_addr().unwrap().port()
        );
        let asked = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = asked.local_addr().unwrap().port();
        let servers = [
            serve_once(
                asked,
                format!("301 Moved Permanently\r\nLocation: {url}"),
                Vec::new(),
            ),
            serve_once(landed, "200 OK", b"page".to_vec()),
        ];
        let answer = fetch(
            &Network::new(),
            format!("http://localhost:{port}/").parse().unwrap(),
            &Request::Get,
            loopback(),
            None,
            1024,
        )
        .unwrap();
        assert_eq!(
            answer,
            HttpAnswer {
                url,
                status: 200,
                body: b"page".to_vec(),
            }
        );
        for server in servers {
            server.join().unwrap();
        }
    }

    #[test]
    fn an_answer_over_the_limit_or_an_error_status_is_refused() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = serve_once(listener, "200 OK", vec![0; 64]);
        let error = fetch(
            &Network::new(),
            format!("http://localhost:{port}/big.crl").parse().unwrap(),
            &Request::Get,
            loopback(),
            None,
            16,
        )
        .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol, "{error}");
        server.join().unwrap();

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = serve_once(listener, "404 Not Found", b"no such list".to_vec());
        let answer = fetch(
            &Network::new(),
            format!("http://localhost:{port}/gone.crl").parse().unwrap(),
            &Request::Get,
            loopback(),
            None,
            1024,
        )
        .unwrap();
        assert_eq!((answer.status, answer.body.as_slice()), (404, &b""[..]));
        let error = answer.into_body().unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol, "{error}");
        assert!(error.message.contains("404"), "{error}");
        server.join().unwrap();
    }
}
