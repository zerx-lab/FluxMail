use std::error::Error as StdError;

use fluxmail_proto::{EmailAddress, ServerSettings};

/// Finds the servers an address most likely uses.
pub trait Discovery: Send + Sync {
    /// The candidate settings for `address`, best first: a known provider's,
    /// else what its domain publishes. Several entries mean the address can
    /// be set up in more than one way (Microsoft 365: Graph, then IMAP).
    /// Empty when nothing is known. May block on the network.
    fn discover(&self, address: &EmailAddress) -> Result<Vec<ServerSettings>, DiscoveryError>;
}

/// Why discovery could not answer (the network, not a lack of settings).
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct DiscoveryError(Box<dyn StdError + Send + Sync>);

impl DiscoveryError {
    pub fn new(error: impl Into<Box<dyn StdError + Send + Sync>>) -> Self {
        Self(error.into())
    }
}
