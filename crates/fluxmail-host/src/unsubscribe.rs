//! The native transport for one-click unsubscribe (RFC 8058).

use std::{
    io::ErrorKind,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use fluxmail_engine::UnsubscribeHttp;
use fluxmail_mailauth::Dns;
use fluxmail_net::{
    Allow, ConnectError, Network,
    http::{DirectResolver, restricted_agent, restricted_agent_with_resolver},
};
use fluxmail_proto::UnsubscribeError;
use ureq::{
    Agent, Error,
    http::{Uri, uri::Scheme},
};
use url::{Host, Url};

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
///
/// A local proxy that maps every name to `198.18.0.0/15` (Fake-IP) gets a
/// second check through the engine's DNS-over-HTTPS resolver. Only when the
/// system lookup consists of that slice and public addresses is the name
/// looked up again, and only public answers are dialed, locked to that
/// lookup. The request host, TLS name and Host header stay those of the URL,
/// and a failed check never retries the POST.
pub(super) struct OneClickHttp {
    network: Network,
    dns: Arc<dyn Dns>,
}

impl OneClickHttp {
    pub(super) fn new(network: Network, dns: Arc<dyn Dns>) -> Self {
        Self { network, dns }
    }
}

impl UnsubscribeHttp for OneClickHttp {
    fn post_one_click(&self, url: &str) -> Result<(), UnsubscribeError> {
        let endpoint = match endpoint(url, true) {
            Ok(endpoint) => endpoint,
            Err(reason) => {
                log::warn!("one-click unsubscribe blocked: {reason}");
                return Err(UnsubscribeError::Blocked);
            }
        };
        let dns = Arc::clone(&self.dns);
        let resolver: Arc<DirectResolver> =
            Arc::new(move |host, port, timeout| resolve_direct(&*dns, host, port, timeout));
        send_post(
            &self.network,
            endpoint.uri,
            &endpoint.host,
            Arc::new(is_public_ip),
            Some(resolver),
        )
    }

    fn allows_url(&self, url: &str) -> bool {
        match endpoint(url, false) {
            Ok(_) => true,
            Err(reason) => {
                log::debug!("unsubscribe link blocked: {reason}");
                false
            }
        }
    }
}

struct Endpoint {
    uri: Uri,
    /// Canonical, validated host for diagnostics: never a path or query.
    host: String,
}

fn send_post(
    network: &Network,
    uri: Uri,
    host: &str,
    allow: Arc<Allow>,
    resolver: Option<Arc<DirectResolver>>,
) -> Result<(), UnsubscribeError> {
    let config = Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(REQUEST_TIMEOUT));
    // A new agent per request cannot attach cookies from another one, even
    // if a dependency enables ureq's cookie jar through feature unification.
    let agent = match resolver {
        Some(resolver) => restricted_agent_with_resolver(network, allow, resolver, config),
        None => restricted_agent(network, allow, config),
    };
    let response = agent
        .post(uri)
        .header("content-type", "application/x-www-form-urlencoded")
        .send(FORM)
        .map_err(|error| {
            let (failure, reason) = transport_failure(&error);
            // The URL can carry an opaque recipient token. Log and report
            // only the validated host, a static reason and the status.
            log::warn!("one-click unsubscribe to {host} failed: {reason}");
            failure
        })?;
    let status = response.status().as_u16();
    if response.status().is_success() {
        log::debug!("one-click unsubscribe to {host} succeeded: HTTP {status}");
        Ok(())
    } else {
        log::warn!("one-click unsubscribe to {host} rejected: HTTP {status}");
        Err(UnsubscribeError::Rejected)
    }
}

fn transport_failure(error: &Error) -> (UnsubscribeError, &'static str) {
    if let Some(connect) = fluxmail_net::http::connect_error(error) {
        return match connect {
            ConnectError::Forbidden { .. } => (UnsubscribeError::Blocked, "destination blocked"),
            ConnectError::Recheck { .. } => {
                (UnsubscribeError::Resolution, "DNS verification failed")
            }
            _ => (UnsubscribeError::Unreachable, "transport failed"),
        };
    }
    match error {
        Error::Io(error) if error.kind() == ErrorKind::PermissionDenied => {
            (UnsubscribeError::Blocked, "destination blocked")
        }
        Error::RequireHttpsOnly(_) | Error::BadUri(_) => (UnsubscribeError::Blocked, "unsafe URL"),
        Error::Timeout(_) => (UnsubscribeError::Unreachable, "timed out"),
        _ => (UnsubscribeError::Unreachable, "transport failed"),
    }
}

fn endpoint(url: &str, https_only: bool) -> Result<Endpoint, &'static str> {
    if url.is_empty()
        || url
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
        || url.contains('\\')
    {
        return Err("invalid URL");
    }
    let parsed = Url::parse(url).map_err(|_| "invalid URL")?;
    let scheme = parsed.scheme();
    let expected = match scheme {
        "https" => Scheme::HTTPS,
        "http" if !https_only => Scheme::HTTP,
        "http" => return Err("HTTPS is required"),
        _ => return Err("unsupported URL scheme"),
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("URL has userinfo");
    }
    let uri: Uri = url.parse().map_err(|_| "invalid URL")?;
    let authority = uri.authority().ok_or("URL has no host")?;
    if authority.as_str().contains('@') || uri.scheme() != Some(&expected) {
        return Err("ambiguous URL");
    }
    let uri_host = uri.host().ok_or("URL has no host")?;
    let unbracketed = uri_host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(uri_host);
    if unbracketed.is_empty() {
        return Err("URL has no host");
    }
    let host = match parsed.host().ok_or("URL has no host")? {
        Host::Ipv4(ip) => {
            if unbracketed != ip.to_string() {
                return Err("ambiguous IPv4 host");
            }
            if !is_public_ip(IpAddr::V4(ip)) {
                return Err("destination is not public");
            }
            ip.to_string()
        }
        Host::Ipv6(ip) => {
            let uri_ip: Ipv6Addr = unbracketed.parse().map_err(|_| "ambiguous IPv6 host")?;
            if uri_ip != ip {
                return Err("ambiguous IPv6 host");
            }
            if !is_public_ip(IpAddr::V6(ip)) {
                return Err("destination is not public");
            }
            ip.to_string()
        }
        Host::Domain(domain) => {
            let name = dns_query_name(domain).ok_or("invalid host name")?;
            if is_local_name(&name) || is_common_local_name(&name) {
                return Err("local host name");
            }
            if !unbracketed
                .strip_suffix('.')
                .unwrap_or(unbracketed)
                .eq_ignore_ascii_case(&name)
            {
                return Err("ambiguous host name");
            }
            name
        }
    };
    Ok(Endpoint { uri, host })
}

/// A host name safe to pass to the DNS resolver: lowercase DNS labels
/// (`letters`, digits and `-`), one trailing dot allowed, at least one dot.
fn dns_query_name(host: &str) -> Option<String> {
    let host = host.strip_suffix('.').unwrap_or(host);
    if host.is_empty()
        || host.len() > 253
        || !host.contains('.')
        || host
            .rsplit('.')
            .next()
            .is_some_and(|label| label.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return None;
    }
    host.split('.')
        .all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
        .then(|| host.to_ascii_lowercase())
}

/// Chooses direct addresses before dialing: locks the dial to addresses
/// already checked, and rechecks Fake-IP system answers through DNS.
pub(super) fn resolve_direct(
    dns: &dyn Dns,
    host: &str,
    port: u16,
    timeout: Duration,
) -> Result<Vec<SocketAddr>, ConnectError> {
    // `endpoint` already validated the authority. The network resolver
    // returns address literals unchanged without a lookup.
    let system = fluxmail_net::resolve_system(host, port, timeout)?;
    recheck_addresses(dns, host, port, system, is_public_ip)
}

fn recheck_addresses(
    dns: &dyn Dns,
    host: &str,
    port: u16,
    system: Vec<SocketAddr>,
    allowed: impl Fn(IpAddr) -> bool,
) -> Result<Vec<SocketAddr>, ConnectError> {
    if host.parse::<IpAddr>().is_ok() {
        // An address literal never falls back through DNS.
        return Ok(system);
    }
    let Some(name) = dns_query_name(host) else {
        return Err(ConnectError::Forbidden {
            host: host.to_owned(),
        });
    };
    if is_local_name(&name) || is_common_local_name(&name) {
        return Err(ConnectError::Forbidden {
            host: host.to_owned(),
        });
    }
    if system.is_empty() {
        return Err(ConnectError::NoAddress {
            host: host.to_owned(),
        });
    }
    let mut has_fake = false;
    for address in &system {
        let ip = address.ip();
        if is_fake_ip(ip) {
            has_fake = true;
        } else if !allowed(ip) {
            log::warn!("direct connection to {name} blocked: non-public system address {ip}");
            return Err(ConnectError::Forbidden { host: name });
        }
    }
    if !has_fake {
        log::debug!("direct connection to {name} resolved to {system:?}");
        return Ok(system);
    }
    log::debug!("direct connection to {name} saw possible Fake-IP {system:?}; checking DNS");
    let ipv4 = dns.a(&name).map_err(|_| {
        log::warn!("direct connection to {name} failed: DNS A lookup failed");
        ConnectError::Recheck {
            host: host.to_owned(),
        }
    })?;
    let ipv6 = dns.aaaa(&name).map_err(|_| {
        log::warn!("direct connection to {name} failed: DNS AAAA lookup failed");
        ConnectError::Recheck {
            host: host.to_owned(),
        }
    })?;
    if ipv4.is_empty() && ipv6.is_empty() {
        log::warn!("direct connection to {name} failed: DNS returned no addresses");
        return Err(ConnectError::Recheck {
            host: host.to_owned(),
        });
    }
    let mut addresses = Vec::with_capacity(ipv4.len().saturating_add(ipv6.len()));
    for ip in ipv4
        .into_iter()
        .map(IpAddr::V4)
        .chain(ipv6.into_iter().map(IpAddr::V6))
    {
        if !allowed(ip) {
            log::warn!("direct connection to {name} blocked: DNS returned non-public address {ip}");
            return Err(ConnectError::Forbidden {
                host: host.to_owned(),
            });
        }
        addresses.push(SocketAddr::new(ip, port));
    }
    log::debug!("direct connection to {name} locked to {addresses:?}");
    Ok(addresses)
}

/// The benchmarking ranges Fake-IP proxies hand out: `198.18.0.0/15` and,
/// for IPv6 (Surge, Clash), `2001:2::/48`.
fn is_fake_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => matches!(ip.octets(), [198, 18 | 19, ..]),
        IpAddr::V6(ip) => matches!(ip.segments(), [0x2001, 0x0002, 0x0000, ..]),
    }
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

/// Local suffixes common on home and office networks. Kept out of
/// [`is_local_name`] so certificate downloads keep their existing policy.
fn is_common_local_name(name: &str) -> bool {
    name.rsplit('.').next().is_some_and(|suffix| {
        ["localdomain", "lan", "home", "corp", "intranet"]
            .iter()
            .any(|local| suffix.eq_ignore_ascii_case(local))
    })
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
        IpAddr::V6(ip) => match ip.segments() {
            // NAT64 (RFC 6052): what a DNS64 resolver makes of a name that
            // has only IPv4 addresses. The gateway dials the IPv4 address in
            // the last 32 bits, so that is the one to judge.
            [0x0064, 0xff9b, 0, 0, 0, 0, ..] => {
                let [.., a, b, c, d] = ip.octets();
                is_public_ip(IpAddr::V4(Ipv4Addr::new(a, b, c, d)))
            }
            [0x2001, 0..=0x01ff | 0x0db8, ..] | [0x2002, ..] | [0x3fff, 0..=0x0fff, ..] => false,
            [0x2000..=0x3fff, ..] => true,
            _ => false,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::Mutex,
        thread,
    };

    use fluxmail_engine::{RemoteError, RemoteErrorKind};
    use fluxmail_net::{NetworkConfig, Pin, sha256};
    use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair, KeyUsagePurpose};
    use rustls::{
        ServerConfig, ServerConnection, StreamOwned,
        crypto::ring,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    };

    use super::*;

    struct FakeDns {
        a: Result<Vec<Ipv4Addr>, ()>,
        aaaa: Result<Vec<Ipv6Addr>, ()>,
        queries: Mutex<Vec<(&'static str, String)>>,
    }

    impl FakeDns {
        fn new(a: Result<Vec<Ipv4Addr>, ()>, aaaa: Result<Vec<Ipv6Addr>, ()>) -> Arc<Self> {
            Arc::new(Self {
                a,
                aaaa,
                queries: Mutex::new(Vec::new()),
            })
        }

        fn queries(&self) -> Vec<(&'static str, String)> {
            self.queries.lock().unwrap().clone()
        }
    }

    impl Dns for FakeDns {
        fn txt(&self, _: &str) -> Result<Vec<String>, RemoteError> {
            Err(RemoteError::new(RemoteErrorKind::Unreachable, "unused"))
        }

        fn a(&self, name: &str) -> Result<Vec<Ipv4Addr>, RemoteError> {
            self.queries.lock().unwrap().push(("a", name.to_owned()));
            self.a
                .clone()
                .map_err(|()| RemoteError::new(RemoteErrorKind::Unreachable, "lookup failed"))
        }

        fn aaaa(&self, name: &str) -> Result<Vec<Ipv6Addr>, RemoteError> {
            self.queries.lock().unwrap().push(("aaaa", name.to_owned()));
            self.aaaa
                .clone()
                .map_err(|()| RemoteError::new(RemoteErrorKind::Unreachable, "lookup failed"))
        }

        fn mx(&self, _: &str) -> Result<Vec<String>, RemoteError> {
            Ok(Vec::new())
        }

        fn ptr(&self, _: IpAddr) -> Result<Vec<String>, RemoteError> {
            Ok(Vec::new())
        }

        fn exists(&self, _: &str) -> Result<bool, RemoteError> {
            Ok(true)
        }
    }

    fn public_v4() -> Ipv4Addr {
        Ipv4Addr::new(93, 184, 216, 34)
    }

    fn fake_v4() -> Ipv4Addr {
        Ipv4Addr::new(198, 18, 0, 7)
    }

    #[test]
    fn allows_url_allows_public_http_pages_and_blocks_unsafe_destinations() {
        let http = OneClickHttp::new(Network::new(), FakeDns::new(Ok(Vec::new()), Ok(Vec::new())));
        for url in [
            "http://example.com/unsubscribe?token=1",
            "https://example.com/page",
            "https://93.184.216.34/unsubscribe",
            "https://[2606:4700::1111]/unsubscribe",
        ] {
            assert!(http.allows_url(url), "{url}");
        }
        for url in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,<script>",
            "ftp://example.com/unsubscribe",
            "//example.com/unsubscribe",
            "/unsubscribe",
            "http://user@example.com/unsubscribe",
            "https://user:password@example.com/unsubscribe",
            "https://@example.com/unsubscribe",
            "https://printer/unsubscribe",
            "https://subdomain.localhost./unsubscribe",
            "https://printer.local/unsubscribe",
            "https://mail.internal/unsubscribe",
            "https://foo.home.arpa/unsubscribe",
            "https://router.lan/unsubscribe",
            "http://127.0.0.1/unsubscribe",
            "http://10.0.0.1/unsubscribe",
            "http://169.254.169.254/unsubscribe",
            "http://192.168.1.1/unsubscribe",
            "https://[::1]/unsubscribe",
            "https://[::ffff:127.0.0.1]/unsubscribe",
            "http://2130706433/unsubscribe",
            "http://0x7f000001/unsubscribe",
            "http://0177.0.0.1/unsubscribe",
            "http://127.1/unsubscribe",
            "http://0x7f.0.0.1/unsubscribe",
            "https://example.com\\@127.0.0.1/unsubscribe",
            "https://example.com/ path",
            "https://exa\tmple.com/unsubscribe",
            "https://example.com:99999/unsubscribe",
        ] {
            assert!(!http.allows_url(url), "{url}");
        }
    }

    #[test]
    fn post_blocks_unsafe_urls_before_dns_or_connecting() {
        let fake = FakeDns::new(Ok(vec![public_v4()]), Ok(Vec::new()));
        let http = OneClickHttp::new(Network::new(), Arc::clone(&fake) as Arc<dyn Dns>);
        for url in [
            "http://example.com/unsubscribe",
            "https://user:password@example.com/unsubscribe",
            "https://@example.com/unsubscribe",
            "https://subdomain.localhost./unsubscribe",
            "https://printer/unsubscribe",
            "https://127.0.0.1/unsubscribe",
            "https://[::1]/unsubscribe",
            "https://10.0.0.1/unsubscribe",
            "https://2130706433/unsubscribe",
            "https://0x7f000001/unsubscribe",
            "https://0177.0.0.1/unsubscribe",
            "https://127.1/unsubscribe",
            "https://example.com\\@127.0.0.1/unsubscribe",
        ] {
            assert!(
                matches!(http.post_one_click(url), Err(UnsubscribeError::Blocked)),
                "{url}"
            );
        }
        assert!(fake.queries().is_empty());
    }

    #[test]
    fn fake_ip_system_resolution_falls_back_to_locked_public_addresses() {
        let dns = FakeDns::new(
            Ok(vec![public_v4()]),
            Ok(vec![Ipv6Addr::new(0x2606, 0x4700, 0, 0, 0, 0, 0, 0x1111)]),
        );
        let system = vec![
            SocketAddr::new(IpAddr::V4(fake_v4()), 443),
            SocketAddr::new(IpAddr::V4(public_v4()), 443),
        ];
        let addresses =
            recheck_addresses(&*dns, "UnSub.Example.COM.", 443, system, is_public_ip).unwrap();
        assert_eq!(
            addresses,
            vec![
                SocketAddr::new(IpAddr::V4(public_v4()), 443),
                SocketAddr::new(
                    IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0, 0, 0, 0, 0, 0x1111)),
                    443
                ),
            ]
        );
        assert_eq!(
            dns.queries(),
            vec![
                ("a", "unsub.example.com".to_owned()),
                ("aaaa", "unsub.example.com".to_owned()),
            ]
        );
    }

    #[test]
    fn system_resolution_without_fake_ip_is_locked_without_dns() {
        let dns = FakeDns::new(Err(()), Err(()));
        let system = vec![SocketAddr::new(IpAddr::V4(public_v4()), 443)];
        let addresses = recheck_addresses(
            &*dns,
            "unsubscribe.example.com",
            443,
            system.clone(),
            is_public_ip,
        )
        .unwrap();
        assert_eq!(addresses, system);
        assert!(dns.queries().is_empty());
    }

    #[test]
    fn mixed_fake_and_private_system_answers_are_blocked_without_dns() {
        let dns = FakeDns::new(Ok(vec![public_v4()]), Ok(Vec::new()));
        for system in [
            vec![
                SocketAddr::new(IpAddr::V4(fake_v4()), 443),
                SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)), 443),
            ],
            vec![
                SocketAddr::new(IpAddr::V4(fake_v4()), 443),
                SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)), 443),
            ],
        ] {
            assert!(matches!(
                recheck_addresses(&*dns, "example.com", 443, system, is_public_ip),
                Err(ConnectError::Forbidden { .. })
            ));
        }
        assert!(dns.queries().is_empty());
    }

    #[test]
    fn address_literals_never_fall_back_to_dns() {
        let dns = FakeDns::new(Ok(vec![public_v4()]), Ok(Vec::new()));
        for host in ["198.18.0.7", "93.184.216.34", "2606:4700::1111"] {
            let system = vec![SocketAddr::new(IpAddr::V4(fake_v4()), 443)];
            let addresses =
                recheck_addresses(&*dns, host, 443, system.clone(), is_public_ip).unwrap();
            assert_eq!(addresses, system, "{host}");
        }
        let literal = resolve_direct(&*dns, "198.18.0.7", 443, Duration::from_secs(1)).unwrap();
        assert_eq!(literal, vec![SocketAddr::new(IpAddr::V4(fake_v4()), 443)]);
        assert!(dns.queries().is_empty());
    }

    #[test]
    fn invalid_hosts_are_never_passed_to_dns() {
        let dns = FakeDns::new(Ok(vec![public_v4()]), Ok(Vec::new()));
        let long_label = format!("{}.example.com", "a".repeat(64));
        let hosts = [
            "",
            "evil.example/../x",
            "bad host",
            "ex_ample.com",
            "-bad.example.com",
            "bad-.example.com",
            "a..example.com",
            "example.com..",
            "example.com\n",
            "εxample.com",
            "0x7f.0.0.1",
            "127.1",
            "123.456",
            "localhost",
            "printer.local",
            "router.lan",
            long_label.as_str(),
        ];
        for host in hosts {
            let system = vec![SocketAddr::new(IpAddr::V4(fake_v4()), 443)];
            assert!(
                matches!(
                    recheck_addresses(&*dns, host, 443, system, is_public_ip),
                    Err(ConnectError::Forbidden { .. })
                ),
                "{host:?}"
            );
        }
        assert!(dns.queries().is_empty());
    }

    #[test]
    fn dns_lookup_failure_or_empty_answer_is_a_resolution_failure() {
        let system = || vec![SocketAddr::new(IpAddr::V4(fake_v4()), 443)];
        let failed_a = FakeDns::new(Err(()), Ok(Vec::new()));
        assert!(matches!(
            recheck_addresses(&*failed_a, "example.com", 443, system(), is_public_ip),
            Err(ConnectError::Recheck { .. })
        ));
        let failed_aaaa = FakeDns::new(Ok(vec![public_v4()]), Err(()));
        assert!(matches!(
            recheck_addresses(&*failed_aaaa, "example.com", 443, system(), is_public_ip),
            Err(ConnectError::Recheck { .. })
        ));
        let empty = FakeDns::new(Ok(Vec::new()), Ok(Vec::new()));
        assert!(matches!(
            recheck_addresses(&*empty, "example.com", 443, system(), is_public_ip),
            Err(ConnectError::Recheck { .. })
        ));
        assert_eq!(
            empty.queries(),
            vec![
                ("a", "example.com".to_owned()),
                ("aaaa", "example.com".to_owned()),
            ]
        );
    }

    #[test]
    fn dns_answers_with_any_non_public_address_are_blocked() {
        let system = || vec![SocketAddr::new(IpAddr::V4(fake_v4()), 443)];
        let cases = [
            FakeDns::new(
                Ok(vec![public_v4(), Ipv4Addr::new(10, 0, 0, 1)]),
                Ok(Vec::new()),
            ),
            FakeDns::new(
                Ok(vec![public_v4()]),
                Ok(vec![Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1)]),
            ),
            FakeDns::new(Ok(vec![fake_v4()]), Ok(Vec::new())),
            FakeDns::new(Ok(Vec::new()), Ok(vec![Ipv6Addr::LOCALHOST])),
        ];
        for dns in cases {
            assert!(matches!(
                recheck_addresses(&*dns, "example.com", 443, system(), is_public_ip),
                Err(ConnectError::Forbidden { .. })
            ));
        }
    }

    #[test]
    fn transport_failures_keep_blocked_resolution_and_unreachable_distinct() {
        let blocked = Error::Io(std::io::Error::new(
            ErrorKind::PermissionDenied,
            ConnectError::Forbidden {
                host: "example.com".to_owned(),
            },
        ));
        assert!(matches!(
            transport_failure(&blocked),
            (UnsubscribeError::Blocked, _)
        ));
        let resolution = Error::Io(std::io::Error::other(ConnectError::Recheck {
            host: "example.com".to_owned(),
        }));
        assert!(matches!(
            transport_failure(&resolution),
            (UnsubscribeError::Resolution, _)
        ));
        let unreachable = Error::Timeout(ureq::Timeout::Connect);
        assert!(matches!(
            transport_failure(&unreachable),
            (UnsubscribeError::Unreachable, _)
        ));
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
            "198.18.0.1",
            "198.19.255.255",
            "203.0.113.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            // An IPv4 address inside an IPv6 one, in every form there is.
            "::7f00:1",
            "::5db8:d822",
            "::ffff:93.184.216.34",
            "64:ff9b::a00:1",
            "64:ff9b::7f00:1",
            "64:ff9b::a9fe:a9fe",
            "64:ff9b::c612:7",
            "64:ff9b::1:5db8:d822",
            "64:ff9b:1::5db8:d822",
            "2002:5db8:d822::",
            "2001::1",
            "2002:7f00:1::",
            "3fff::1",
            "fc00::1",
            "fe80::1",
            "ff02::1",
        ] {
            assert!(!is_public_ip(blocked.parse().unwrap()), "{blocked}");
        }
        for public in ["93.184.216.34", "2606:4700::1111", "64:ff9b::5db8:d822"] {
            assert!(is_public_ip(public.parse().unwrap()), "{public}");
        }
    }

    #[test]
    fn fake_ip_prefix_is_exactly_the_benchmark_slice() {
        assert!(is_fake_ip("198.18.0.0".parse().unwrap()));
        assert!(is_fake_ip("198.18.255.255".parse().unwrap()));
        assert!(is_fake_ip("198.19.0.0".parse().unwrap()));
        assert!(is_fake_ip("198.19.255.255".parse().unwrap()));
        assert!(!is_fake_ip("198.17.255.255".parse().unwrap()));
        assert!(!is_fake_ip("198.20.0.0".parse().unwrap()));
        assert!(!is_fake_ip("2606:4700::1111".parse().unwrap()));
        assert!(is_fake_ip("2001:2::e0".parse().unwrap()));
        assert!(is_fake_ip("2001:2:0:ffff::1".parse().unwrap()));
        assert!(!is_fake_ip("2001:2:1::1".parse().unwrap()));
        assert!(!is_fake_ip("2001:db8::1".parse().unwrap()));
    }

    #[test]
    fn a_dual_stack_fake_ip_answer_falls_back_to_dns() {
        // Surge and Clash answer both families from the benchmarking ranges.
        let dns = FakeDns::new(Ok(vec![public_v4()]), Ok(Vec::new()));
        let system = vec![
            SocketAddr::new(IpAddr::V6("2001:2::e0".parse().unwrap()), 443),
            SocketAddr::new(IpAddr::V4(fake_v4()), 443),
        ];
        let addresses = recheck_addresses(&*dns, "github.com", 443, system, is_public_ip).unwrap();
        assert_eq!(
            addresses,
            vec![SocketAddr::new(IpAddr::V4(public_v4()), 443)]
        );
    }

    fn issued_leaf(name: &str) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let ca_key = KeyPair::generate().unwrap();
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let ca = ca_params.self_signed(&ca_key).unwrap();
        let issuer = Issuer::new(ca_params, &ca_key);
        let leaf_key = KeyPair::generate().unwrap();
        let leaf = CertificateParams::new(vec![name.to_owned()])
            .unwrap()
            .signed_by(&leaf_key, &issuer)
            .unwrap();
        (
            ca.der().to_vec(),
            leaf.der().to_vec(),
            leaf_key.serialize_der(),
        )
    }

    #[test]
    fn fake_ip_fallback_uses_the_locked_dial_with_the_original_host_once() {
        let host = "unsubscribe.example.test";
        let (ca, leaf, key) = issued_leaf(host);
        let server = ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(leaf)],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key)),
            )
            .unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let tls = ServerConnection::new(Arc::new(server)).unwrap();
            let mut stream = BufReader::new(StreamOwned::new(tls, socket));
            let mut line = String::new();
            stream.read_line(&mut line).unwrap();
            assert_eq!(line, "POST /unsubscribe?token=fixture HTTP/1.1\r\n");
            let mut host_header = None;
            let mut content_type = None;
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
                match name.as_str() {
                    "host" => host_header = Some(value.trim().to_owned()),
                    "content-type" => content_type = Some(value.trim().to_owned()),
                    _ => {}
                }
            }
            let expected_host = format!("{host}:{port}");
            assert_eq!(host_header.as_deref(), Some(expected_host.as_str()));
            assert_eq!(
                content_type.as_deref(),
                Some("application/x-www-form-urlencoded")
            );
            const EXPECTED: &[u8] = b"List-Unsubscribe=One-Click";
            let mut body = [0; EXPECTED.len()];
            stream.read_exact(&mut body).unwrap();
            assert_eq!(&body, EXPECTED);
            write!(
                stream.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            stream.get_mut().flush().unwrap();
        });
        let network = Network::new();
        network.configure(NetworkConfig {
            authorities: vec![ca],
            ..NetworkConfig::default()
        });
        let dns = FakeDns::new(Ok(vec![Ipv4Addr::LOCALHOST]), Ok(Vec::new()));
        let allow: Arc<Allow> = Arc::new(|ip: IpAddr| ip.is_loopback() || is_public_ip(ip));
        let resolver_dns = Arc::clone(&dns);
        let resolver_allow = Arc::clone(&allow);
        let resolver: Arc<DirectResolver> =
            Arc::new(move |host: &str, port: u16, _timeout: Duration| {
                let system = vec![SocketAddr::new(IpAddr::V4(fake_v4()), port)];
                recheck_addresses(&*resolver_dns, host, port, system, &*resolver_allow)
            });
        let uri: Uri = format!("https://{host}:{port}/unsubscribe?token=fixture")
            .parse()
            .unwrap();
        send_post(&network, uri, host, allow, Some(resolver)).unwrap();
        served.join().unwrap();
        assert_eq!(
            dns.queries(),
            vec![("a", host.to_owned()), ("aaaa", host.to_owned()),]
        );
    }

    #[test]
    fn a_failed_fake_ip_recheck_never_sends_the_post() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let dns = FakeDns::new(Err(()), Ok(Vec::new()));
        let resolver: Arc<DirectResolver> =
            Arc::new(move |host: &str, port: u16, _timeout: Duration| {
                let system = vec![SocketAddr::new(IpAddr::V4(fake_v4()), port)];
                recheck_addresses(&*dns, host, port, system, is_public_ip)
            });
        let uri: Uri = format!("https://unsubscribe.example.test:{port}/unsubscribe?token=secret")
            .parse()
            .unwrap();
        let result = send_post(
            &Network::new(),
            uri,
            "unsubscribe.example.test",
            Arc::new(|ip: IpAddr| ip.is_loopback()),
            Some(resolver),
        );
        assert!(matches!(result, Err(UnsubscribeError::Resolution)));
        assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    }

    #[test]
    fn posts_the_form_once_and_does_not_follow_a_malicious_redirect() {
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
        let error = send_post(
            &network,
            uri,
            "localhost",
            Arc::new(|ip: IpAddr| ip.is_loopback()),
            None,
        )
        .unwrap_err();
        assert!(matches!(error, UnsubscribeError::Rejected));
        origin.join().unwrap();
        redirect.set_nonblocking(true).unwrap();
        assert_eq!(redirect.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    }
}
