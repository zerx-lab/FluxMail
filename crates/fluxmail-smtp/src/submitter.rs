use std::time::Duration;

use fluxmail_engine::{Login, RemoteError, Submission, Submitter};
use fluxmail_net::{Timeouts, TlsConfig};
use fluxmail_proto::Endpoint;

use crate::error::from_connect;
use crate::session;

/// Opens SMTP submission sessions over TLS, with certificates verified
/// against the Mozilla root set and the server's host name.
///
/// Timeouts: 15 seconds to connect to each address of the server, 30
/// seconds for any single read or write, and ten times that for the
/// server's answer to the end of a message. Change them with
/// [`with_timeouts`](Self::with_timeouts).
#[derive(Debug)]
pub struct SmtpSubmitter {
    timeouts: Timeouts,
    tls: TlsConfig,
}

impl SmtpSubmitter {
    pub fn new() -> Self {
        Self {
            timeouts: Timeouts::default(),
            tls: TlsConfig::default(),
        }
    }

    /// Replaces the timeouts: `connect` bounds each connection attempt,
    /// `io` each single read or write (a long upload keeps going while
    /// bytes move). The server gets ten times `io` to answer the end of a
    /// message.
    #[must_use]
    pub fn with_timeouts(mut self, connect: Duration, io: Duration) -> Self {
        self.timeouts = Timeouts { connect, io };
        self
    }

    /// A submitter that trusts `roots` instead of the web's.
    #[cfg(test)]
    pub(crate) fn with_roots(roots: rustls::RootCertStore) -> Self {
        Self {
            timeouts: Timeouts::default(),
            tls: TlsConfig::with_roots(roots),
        }
    }
}

impl Default for SmtpSubmitter {
    fn default() -> Self {
        Self::new()
    }
}

impl Submitter for SmtpSubmitter {
    fn connect(
        &self,
        server: &Endpoint,
        login: &Login<'_>,
    ) -> Result<Box<dyn Submission>, RemoteError> {
        let tcp =
            fluxmail_net::connect(&server.host, server.port, self.timeouts).map_err(from_connect)?;
        let session = session::open(tcp, server, login, &self.tls, self.timeouts)?;
        Ok(Box::new(session))
    }
}
