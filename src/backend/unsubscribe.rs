//! The native transport for one-click unsubscribe (RFC 8058).

use std::{io::ErrorKind, net::IpAddr, sync::Arc, time::Duration};

use fluxmail_engine::{RemoteError, RemoteErrorKind, UnsubscribeHttp};
use fluxmail_net::{Network, http::restricted_agent};
use ureq::{
    Agent, Error,
    http::{Uri, uri::Scheme},
};

const FORM: &str = "List-Unsubscribe=One-Click";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Posts the one-click form without carrying credentials or following
/// redirects, over the engine's shared network (its proxy, trusted
/// authorities and pins).
///
/// The URL comes from a message anyone can send, so it may point inside the
/// reader's own network. A direct connection dials only public addresses,
/// and exactly the ones that were checked. Through a proxy, the proxy
/// resolves the name (looking it up here would go around the proxy), so
/// only a URL that is itself an address can be checked: what a name reaches
/// is up to the proxy the person chose.
pub(super) struct OneClickHttp {
    network: Network,
}

impl OneClickHttp {
    pub(super) fn new(network: Network) -> Self {
        Self { network }
    }
}

impl UnsubscribeHttp for OneClickHttp {
    fn post_one_click(&self, url: &str) -> Result<(), RemoteError> {
        let uri = https_endpoint(url)?;
        if uri.host().is_some_and(is_local_name) {
            return Err(unsafe_endpoint());
        }
        post(&self.network, uri, Arc::new(is_public_ip))
    }
}

fn post(network: &Network, uri: Uri, allow: Arc<fluxmail_net::Allow>) -> Result<(), RemoteError> {
    let config = Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(REQUEST_TIMEOUT));
    // A new agent per request cannot attach cookies from another one, even
    // if a dependency enables ureq's cookie jar through feature unification.
    let agent = restricted_agent(network, allow, config);
    let response = agent
        .post(uri)
        .header("content-type", "application/x-www-form-urlencoded")
        .send(FORM)
        .map_err(|error| match error {
            Error::Io(error) if error.kind() == ErrorKind::PermissionDenied => unsafe_endpoint(),
            // The URL can carry an opaque recipient token. Do not include
            // library errors, which may contain the URL, in user-visible failures.
            _ => RemoteError::new(
                RemoteErrorKind::Unreachable,
                "could not reach the one-click unsubscribe endpoint",
            ),
        })?;
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    Err(RemoteError::new(
        RemoteErrorKind::Protocol,
        format!("the unsubscribe endpoint returned HTTP {}", status.as_u16()),
    ))
}

fn https_endpoint(url: &str) -> Result<Uri, RemoteError> {
    let invalid = || {
        RemoteError::new(
            RemoteErrorKind::Protocol,
            "one-click unsubscribe requires an HTTPS URL without userinfo",
        )
    };
    let uri: Uri = url.parse().map_err(|_| invalid())?;
    let authority = uri.authority().ok_or_else(invalid)?;
    if uri.scheme() != Some(&Scheme::HTTPS)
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
        "one-click unsubscribe requires a public network destination",
    )
}

pub(super) fn is_local_name(host: &str) -> bool {
    if host.starts_with('[') {
        return false; // An IPv6 literal is checked as an address.
    }
    let Some((name, suffix)) = host.trim_end_matches('.').rsplit_once('.') else {
        return true; // Single-label names can resolve through a local search suffix.
    };
    ["local", "localhost", "internal"]
        .iter()
        .any(|local| suffix.eq_ignore_ascii_case(local))
        || (suffix.eq_ignore_ascii_case("arpa")
            && name
                .rsplit('.')
                .next()
                .is_some_and(|label| label.eq_ignore_ascii_case("home")))
}

pub(super) fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        // Block non-public IPv4 ranges, including carrier NAT, benchmarking,
        // documentation, multicast, reserved and transition addresses.
        IpAddr::V4(ip) => !matches!(
            ip.octets(),
            [0 | 10 | 127 | 224..=255, ..]
                | [100, 64..=127, ..]
                | [169, 254, ..]
                | [172, 16..=31, ..]
                | [192, 0, 0 | 2, _]
                | [192, 88, 99, _]
                | [192, 168, ..]
                | [198, 18 | 19, ..]
                | [198, 51, 100, _]
                | [203, 0, 113, _]
        ),
        // Allow only global unicast. Exclude special-use space, Teredo, 6to4
        // and documentation ranges inside that allocation.
        IpAddr::V6(ip) => {
            matches!(ip.segments(), [0x2000..=0x3fff, ..])
                && !matches!(
                    ip.segments(),
                    [0x2001, 0..=0x01ff | 0x0db8, ..] | [0x2002, ..] | [0x3fff, 0..=0x0fff, ..]
                )
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::{Ipv4Addr, TcpListener},
        thread,
    };

    use fluxmail_net::{NetworkConfig, Pin, sha256};
    use rustls::{
        ServerConfig, ServerConnection, StreamOwned,
        crypto::ring,
        pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
    };

    use super::*;

    #[test]
    fn rejects_cleartext_userinfo_and_private_destinations() {
        let http = OneClickHttp::new(Network::new());
        for url in [
            "http://example.com/unsubscribe",
            "https://user:password@example.com/unsubscribe",
            "https://@example.com/unsubscribe",
            "https://subdomain.localhost./unsubscribe",
            "https://printer/unsubscribe",
            "https://127.0.0.1/unsubscribe",
            "https://[::1]/unsubscribe",
            "https://10.0.0.1/unsubscribe",
        ] {
            let error = http.post_one_click(url).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Protocol, "{url}");
        }
    }

    #[test]
    fn public_address_policy_blocks_local_networks_and_transition_ranges() {
        for blocked in [
            "0.0.0.0",
            "10.0.0.1",
            "100.100.100.200",
            "169.254.169.254",
            "172.31.0.1",
            "192.168.0.1",
            "203.0.113.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "64:ff9b::a00:1",
            "2001::1",
            "2002:7f00:1::",
            "3fff::1",
            "fc00::1",
            "fe80::1",
            "ff02::1",
        ] {
            assert!(!is_public_ip(blocked.parse().unwrap()), "{blocked}");
        }
        for public in ["93.184.216.34", "2606:4700::1111"] {
            assert!(is_public_ip(public.parse().unwrap()), "{public}");
        }
    }

    #[test]
    fn posts_the_form_and_does_not_follow_a_malicious_redirect() {
        let origin = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let redirect = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let redirect_port = redirect.local_addr().unwrap().port();
        let certified = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
        let certificate = certified.cert.der();
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            certified.signing_key.serialize_der(),
        ));
        let server = ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate.clone()], key)
            .unwrap();
        let origin = thread::spawn(move || {
            let (socket, _) = origin.accept().unwrap();
            let timeout = Some(Duration::from_secs(2));
            socket.set_read_timeout(timeout).unwrap();
            socket.set_write_timeout(timeout).unwrap();
            let tls = ServerConnection::new(Arc::new(server)).unwrap();
            let mut stream = BufReader::new(StreamOwned::new(tls, socket));
            let mut line = String::new();
            stream.read_line(&mut line).unwrap();
            assert_eq!(line, "POST /unsubscribe?token=fixture HTTP/1.1\r\n");
            let mut content_type = false;
            loop {
                line.clear();
                assert_ne!(stream.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                let (name, value) = line.split_once(':').unwrap();
                let name = name.to_ascii_lowercase();
                assert!(!matches!(
                    name.as_str(),
                    "authorization" | "proxy-authorization" | "cookie"
                ));
                if name == "content-type" {
                    assert_eq!(value.trim(), "application/x-www-form-urlencoded");
                    content_type = true;
                }
            }
            assert!(content_type);
            const EXPECTED: &[u8] = b"List-Unsubscribe=One-Click";
            let mut body = [0; EXPECTED.len()];
            stream.read_exact(&mut body).unwrap();
            assert_eq!(&body, EXPECTED);
            write!(
                stream.get_mut(),
                "HTTP/1.1 307 Temporary Redirect\r\n\
                 Location: https://127.0.0.1:{redirect_port}/private\r\n\
                 Content-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
            stream.get_mut().flush().unwrap();
        });

        // Only the fixture reaches loopback, and its certificate is pinned.
        // A redirect would reach the second listener if ureq followed it.
        let network = Network::new();
        network.configure(NetworkConfig {
            pins: vec![Pin {
                host: "localhost".to_owned(),
                port: origin_port,
                sha256: sha256(certificate.as_ref()),
            }],
            ..NetworkConfig::default()
        });
        let uri = format!("https://localhost:{origin_port}/unsubscribe?token=fixture")
            .parse()
            .unwrap();
        let error = post(&network, uri, Arc::new(|ip: IpAddr| ip.is_loopback())).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert_eq!(error.message, "the unsubscribe endpoint returned HTTP 307");
        origin.join().unwrap();
        redirect.set_nonblocking(true).unwrap();
        assert_eq!(redirect.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    }
}
