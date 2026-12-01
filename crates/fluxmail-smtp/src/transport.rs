//! Adapts network shutdown to the engine's interruption interface.

use std::net::TcpStream;

use fluxmail_engine::{Interrupt, RemoteError};
use fluxmail_net::Link as SocketLink;

use crate::error::from_io;

/// An interrupt handle shared with the engine.
pub(crate) struct Link(SocketLink);

impl Link {
    pub(crate) fn new(socket: &TcpStream) -> Result<Self, RemoteError> {
        SocketLink::new(socket)
            .map(Self)
            .map_err(|error| from_io(&error))
    }

    pub(crate) fn interrupted(&self) -> bool {
        self.0.interrupted()
    }
}

impl Interrupt for Link {
    fn interrupt(&self) {
        self.0.interrupt();
    }
}
