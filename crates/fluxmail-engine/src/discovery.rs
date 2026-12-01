use std::error::Error as StdError;

use fluxmail_proto::{EmailAddress, ServerSettings};

/// Finds the servers an address most likely uses.
pub trait Discovery: Send + Sync {
    /// The settings for `address`: a known provider's, else what its domain
    /// publishes. `Ok(None)` when nothing is known. May block on the
    /// network.
    fn discover(&self, address: &EmailAddress) -> Result<Option<ServerSettings>, DiscoveryError>;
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
