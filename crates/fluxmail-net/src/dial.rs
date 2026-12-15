//! Opening a TCP connection to a host with several addresses the way RFC
//! 8305 ("Happy Eyeballs") describes: addresses of both families are tried in
//! turn, a new attempt starts when the last one fails or after a short
//! stagger, the first connection to succeed wins and the others are closed.

use std::io;
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use crate::{ConnectError, Timeouts, dns};

/// How long an attempt runs alone before the next one joins it (RFC 8305
/// "Connection Attempt Delay").
const STAGGER: Duration = Duration::from_millis(250);

/// Decides whether a connection may go to an address.
pub type Allow = dyn Fn(IpAddr) -> bool + Send + Sync;

/// Connects to `host:port`, sets the socket's timeouts and disables Nagle's
/// algorithm for small commands. Every address the host resolves to must
/// pass `allow`; the connection goes to exactly the addresses checked.
pub(crate) fn connect(
    host: &str,
    port: u16,
    timeouts: Timeouts,
    allow: &Allow,
) -> Result<TcpStream, ConnectError> {
    let addresses = dns::resolve(host, port, timeouts.resolve)?;
    connect_addresses(host, port, addresses, timeouts, allow)
}

/// Connects to exactly `addresses`, on `port`, after checking every address
/// against `allow`. No name lookup happens here.
pub(crate) fn connect_addresses(
    host: &str,
    port: u16,
    addresses: Vec<SocketAddr>,
    timeouts: Timeouts,
    allow: &Allow,
) -> Result<TcpStream, ConnectError> {
    if addresses.is_empty() {
        return Err(ConnectError::NoAddress {
            host: host.to_owned(),
        });
    }
    let mut addresses = admit(host, addresses, allow)?;
    for address in &mut addresses {
        address.set_port(port);
    }
    let connect_timeout = timeouts.connect;
    let tcp = race(
        interleave(addresses),
        STAGGER,
        Arc::new(move |address| TcpStream::connect_timeout(&address, connect_timeout)),
    )
    .map_err(|source| ConnectError::Dial {
        host: host.to_owned(),
        port,
        source,
    })?;
    tcp.set_read_timeout(Some(timeouts.io))?;
    tcp.set_write_timeout(Some(timeouts.io))?;
    tcp.set_nodelay(true)?;
    Ok(tcp)
}

/// `addresses` when each passes `allow`. One address that does not fails the
/// host: a name that also points somewhere forbidden is not trusted to
/// answer with the harmless address every time.
pub(crate) fn admit(
    host: &str,
    addresses: Vec<SocketAddr>,
    allow: &Allow,
) -> Result<Vec<SocketAddr>, ConnectError> {
    if addresses.iter().all(|address| allow(address.ip())) {
        Ok(addresses)
    } else {
        Err(ConnectError::Forbidden {
            host: host.to_owned(),
        })
    }
}

/// Alternates the address families, starting with the family the resolver
/// listed first (it already ordered them by what the host can reach).
fn interleave(addresses: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let Some(first) = addresses.first().map(SocketAddr::is_ipv6) else {
        return addresses;
    };
    let (preferred, other): (Vec<_>, Vec<_>) = addresses
        .into_iter()
        .partition(|address| address.is_ipv6() == first);
    let mut preferred = preferred.into_iter();
    let mut other = other.into_iter();
    let mut ordered = Vec::new();
    loop {
        match (preferred.next(), other.next()) {
            (None, None) => return ordered,
            (one, two) => ordered.extend(one.into_iter().chain(two)),
        }
    }
}

/// Runs `dial` for each address in order on its own thread, a new one
/// whenever the newest fails or `stagger` passes without an answer, and
/// returns the first success. The error is the last attempt's. Attempts that
/// finish after a winner was taken drop (close) their result.
fn race<T: Send + 'static>(
    addresses: Vec<SocketAddr>,
    stagger: Duration,
    dial: Arc<dyn Fn(SocketAddr) -> io::Result<T> + Send + Sync>,
) -> io::Result<T> {
    let (results, answers) = mpsc::channel::<io::Result<T>>();
    let mut remaining = addresses.into_iter();
    let mut running = 0usize;
    let mut last_error = None;
    let mut start = true;
    loop {
        if std::mem::take(&mut start)
            && let Some(address) = remaining.next()
        {
            let results = results.clone();
            let dial = Arc::clone(&dial);
            let spawned = std::thread::Builder::new()
                .name("fluxmail-dial".to_owned())
                .spawn(move || drop(results.send(dial(address))));
            match spawned {
                Ok(_) => running += 1,
                Err(error) => {
                    last_error = Some(error);
                    start = true;
                    continue;
                }
            }
        }
        if running == 0 {
            break;
        }
        // Another address waits: give this attempt `stagger`; with none
        // left, wait for the attempts that run (each has its own timeout).
        let answer = if remaining.len() > 0 {
            answers.recv_timeout(stagger)
        } else {
            answers.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        match answer {
            Ok(Ok(connected)) => return Ok(connected),
            Ok(Err(error)) => {
                running -= 1;
                last_error = Some(error);
                start = true;
            }
            Err(RecvTimeoutError::Timeout) => start = true,
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    Err(last_error.unwrap_or_else(|| io::Error::from(io::ErrorKind::AddrNotAvailable)))
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6, TcpListener};

    use super::*;

    fn v4(last: u8) -> SocketAddr {
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, last), 143))
    }

    fn v6(last: u16) -> SocketAddr {
        SocketAddr::V6(SocketAddrV6::new(
            Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, last),
            143,
            0,
            0,
        ))
    }

    #[test]
    fn families_alternate_starting_with_the_resolvers_first() {
        assert_eq!(
            interleave(vec![v6(1), v6(2), v4(1), v4(2), v4(3)]),
            vec![v6(1), v4(1), v6(2), v4(2), v4(3)]
        );
        assert_eq!(
            interleave(vec![v4(1), v6(1), v6(2)]),
            vec![v4(1), v6(1), v6(2)]
        );
        assert!(interleave(Vec::new()).is_empty());
    }

    /// Reports its drop: a connection that lost the race must be closed.
    struct Closing(mpsc::Sender<&'static str>, &'static str);

    impl Drop for Closing {
        fn drop(&mut self) {
            self.0.send(self.1).ok();
        }
    }

    #[test]
    fn a_slow_family_does_not_hold_up_the_working_one() {
        let (release, stalled) = mpsc::channel::<()>();
        let stalled = std::sync::Mutex::new(Some(stalled));
        let (dropped, closed) = mpsc::channel();
        let winner = race(
            vec![v6(1), v4(1)],
            Duration::from_millis(20),
            Arc::new(move |address| {
                if address.is_ipv6() {
                    // The IPv6 route hangs until the test lets go of it.
                    let receiver = stalled.lock().unwrap().take().unwrap();
                    receiver.recv().ok();
                    Ok(Closing(dropped.clone(), "v6"))
                } else {
                    Ok(Closing(dropped.clone(), "v4"))
                }
            }),
        )
        .unwrap();
        assert_eq!(winner.1, "v4");
        assert!(closed.try_recv().is_err());
        // The loser finishes after the race is decided and is closed.
        drop(release);
        assert_eq!(closed.recv_timeout(Duration::from_secs(5)).unwrap(), "v6");
    }

    #[test]
    fn a_refused_attempt_starts_the_next_at_once() {
        // The stagger is an hour: only a failure can start the second address.
        let connected = race(
            vec![v6(1), v4(1)],
            Duration::from_secs(3600),
            Arc::new(|address| {
                if address.is_ipv6() {
                    Err(io::Error::from(io::ErrorKind::ConnectionRefused))
                } else {
                    Ok("v4")
                }
            }),
        )
        .unwrap();
        assert_eq!(connected, "v4");
    }

    #[test]
    fn every_address_failing_reports_the_last_error() {
        let error = race::<()>(
            vec![v6(1), v4(1)],
            Duration::from_millis(5),
            Arc::new(|address| {
                Err(io::Error::other(if address.is_ipv6() {
                    "first"
                } else {
                    "last"
                }))
            }),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "last");
        assert_eq!(
            race::<()>(Vec::new(), Duration::from_millis(5), Arc::new(|_| Ok(())))
                .unwrap_err()
                .kind(),
            io::ErrorKind::AddrNotAvailable
        );
    }

    #[test]
    fn connect_reaches_a_listener_and_sets_timeouts() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let tcp = connect("127.0.0.1", port, Timeouts::default(), &|_| true).unwrap();
        assert_eq!(tcp.read_timeout().unwrap(), Some(Timeouts::default().io));
        assert!(tcp.nodelay().unwrap());
    }

    #[test]
    fn one_forbidden_address_fails_the_whole_host() {
        let loopback = SocketAddr::from((Ipv4Addr::LOCALHOST, 143));
        let allow = |ip: IpAddr| !ip.is_loopback();
        assert_eq!(
            admit("mail.example", vec![v4(1), v6(1)], &allow).unwrap(),
            vec![v4(1), v6(1)]
        );
        let error = admit("mail.example", vec![v4(1), loopback], &allow).unwrap_err();
        assert!(
            matches!(&error, ConnectError::Forbidden { host } if host == "mail.example"),
            "{error:?}"
        );
    }

    #[test]
    fn a_forbidden_destination_is_never_dialed() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let error = connect("127.0.0.1", port, Timeouts::default(), &|_| false).unwrap_err();
        assert!(matches!(error, ConnectError::Forbidden { .. }), "{error:?}");
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn connect_to_a_closed_port_names_the_endpoint() {
        let port = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let error = connect("127.0.0.1", port, Timeouts::default(), &|_| true).unwrap_err();
        assert!(
            matches!(&error, ConnectError::Dial { port: p, .. } if *p == port),
            "{error:?}"
        );
    }
}
