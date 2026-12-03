use std::time::Duration;

use fluxmail_engine::{Credential, Login, RemoteError, Submission, Submitter, sasl};
use fluxmail_net::{ClientIdentity, Network, Timeouts};
use fluxmail_proto::{Endpoint, Security};

use crate::error::from_connect;
use crate::session;

/// Opens SMTP submission sessions: over TLS from the first byte, upgraded
/// with STARTTLS, or, when the person configured it by hand, unencrypted.
/// The proxy, the trusted certificate authorities and the pins are those of
/// the [`Network`] it is given.
///
/// Timeouts: 10 seconds to resolve the server's name, 15 seconds to connect
/// to each of its addresses, 30 seconds for any single read or write, and
/// ten times that for the server's answer to the end of a message. Change
/// the last two with [`with_timeouts`](Self::with_timeouts).
#[derive(Debug)]
pub struct SmtpSubmitter {
    network: Network,
    timeouts: Timeouts,
    /// Where a SCRAM client nonce comes from.
    nonce: sasl::Nonce<'static>,
}

impl SmtpSubmitter {
    pub fn new(network: Network) -> Self {
        Self {
            network,
            timeouts: Timeouts::default(),
            nonce: sasl::Nonce::Random,
        }
    }

    /// Replaces the timeouts: `connect` bounds each connection attempt,
    /// `io` each single read or write (a long upload keeps going while
    /// bytes move). The server gets ten times `io` to answer the end of a
    /// message.
    #[must_use]
    pub fn with_timeouts(mut self, connect: Duration, io: Duration) -> Self {
        self.timeouts = self.timeouts.with(connect, io);
        self
    }

    /// The same submitter with a fixed SCRAM nonce, for the exchanges of an
    /// RFC's examples.
    #[cfg(test)]
    pub(crate) fn with_nonce(mut self, nonce: &'static str) -> Self {
        self.nonce = sasl::Nonce::Fixed(nonce);
        self
    }
}

impl Submitter for SmtpSubmitter {
    fn connect(
        &self,
        server: &Endpoint,
        login: &Login<'_>,
    ) -> Result<Box<dyn Submission>, RemoteError> {
        login
            .credential
            .require_encryption(server.security != Security::Plain)?;
        let identity = match login.credential {
            Credential::ClientCertificate(certificate) => Some(
                ClientIdentity::from_parts(certificate.certificates, certificate.private_key)
                    .map_err(from_connect)?,
            ),
            Credential::Password(_) | Credential::Bearer(_) | Credential::OAuth { .. } => None,
        };
        let tcp = self
            .network
            .connect(&server.host, server.port, self.timeouts)
            .map_err(from_connect)?;
        let session = session::open(
            tcp,
            server,
            login,
            &self.network,
            identity.as_ref(),
            self.timeouts,
            self.nonce,
        )?;
        Ok(Box::new(session))
    }
}
