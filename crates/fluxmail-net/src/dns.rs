//! Name resolution with a deadline. The system resolver blocks without a
//! timeout of its own, so the lookup runs on a worker thread the caller
//! stops waiting for.

use std::io;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use crate::ConnectError;

/// The addresses of `host`, resolver order. An address literal needs no
/// lookup. A lookup that outlasts `timeout` fails with
/// [`ConnectError::ResolveTimeout`]; its thread ends when the system
/// resolver gives up.
pub(crate) fn resolve(
    host: &str,
    port: u16,
    timeout: Duration,
) -> Result<Vec<SocketAddr>, ConnectError> {
    resolve_with(host, port, timeout, |host, port| {
        Ok((host, port).to_socket_addrs()?.collect())
    })
}

/// The address a host is written as, if it is one (IPv6 with or without
/// brackets).
pub(crate) fn literal(host: &str) -> Option<IpAddr> {
    host.strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host)
        .parse()
        .ok()
}

fn resolve_with(
    host: &str,
    port: u16,
    timeout: Duration,
    lookup: impl FnOnce(&str, u16) -> io::Result<Vec<SocketAddr>> + Send + 'static,
) -> Result<Vec<SocketAddr>, ConnectError> {
    if let Some(ip) = literal(host) {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let failed = |source| ConnectError::Resolve {
        host: host.to_owned(),
        source,
    };
    let (sender, receiver) = mpsc::channel();
    let name = host.to_owned();
    std::thread::Builder::new()
        .name("fluxmail-resolve".to_owned())
        .spawn(move || {
            // The caller may have stopped waiting.
            drop(sender.send(lookup(&name, port)));
        })
        .map_err(failed)?;
    match receiver.recv_timeout(timeout) {
        Ok(Ok(addresses)) if addresses.is_empty() => Err(ConnectError::NoAddress {
            host: host.to_owned(),
        }),
        Ok(result) => result.map_err(failed),
        Err(RecvTimeoutError::Timeout) => Err(ConnectError::ResolveTimeout {
            host: host.to_owned(),
            timeout,
        }),
        Err(RecvTimeoutError::Disconnected) => Err(failed(io::Error::other(
            "the resolver thread ended without an answer",
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    #[test]
    fn address_literals_are_not_looked_up() {
        let addresses = resolve("192.0.2.7", 993, Duration::from_millis(1)).unwrap();
        assert_eq!(
            addresses,
            vec![SocketAddr::new(Ipv4Addr::new(192, 0, 2, 7).into(), 993)]
        );
        let addresses = resolve("[::1]", 25, Duration::from_millis(1)).unwrap();
        assert_eq!(
            addresses,
            vec![SocketAddr::new(IpAddr::V6("::1".parse().unwrap()), 25)]
        );
    }

    #[test]
    fn a_lookup_that_never_answers_times_out() {
        let (release, blocked) = mpsc::channel::<()>();
        let error = resolve_with(
            "slow.example",
            143,
            Duration::from_millis(50),
            move |_, _| {
                // Blocks until the test drops `release`.
                blocked.recv().ok();
                Ok(Vec::new())
            },
        )
        .unwrap_err();
        assert!(
            matches!(&error, ConnectError::ResolveTimeout { host, .. } if host == "slow.example"),
            "{error:?}"
        );
        drop(release);
    }

    #[test]
    fn a_lookup_failure_names_the_host() {
        let error = resolve_with("nowhere.example", 143, Duration::from_secs(5), |_, _| {
            Err(io::Error::other("no such host"))
        })
        .unwrap_err();
        assert!(matches!(&error, ConnectError::Resolve { host, .. } if host == "nowhere.example"));
        let error = resolve_with("empty.example", 143, Duration::from_secs(5), |_, _| {
            Ok(Vec::new())
        })
        .unwrap_err();
        assert!(matches!(error, ConnectError::NoAddress { .. }));
    }
}
