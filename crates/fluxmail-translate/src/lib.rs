//! External text translation providers for FluxMail.
//!
//! Each provider lives in its own module and runs its HTTP requests through
//! [`fluxmail_net::Network`] so proxy, TLS and certificate settings apply
//! uniformly across the app.

mod google_free;

use fluxmail_engine::{RemoteError, Translator};
use fluxmail_net::Network;
use fluxmail_proto::{TranslationProvider, TranslationRequest, TranslationResult};

/// Dispatches translation requests to the selected [`TranslationProvider`].
#[derive(Clone)]
pub struct TranslatorService {
    network: Network,
}

impl TranslatorService {
    pub fn new(network: Network) -> Self {
        Self { network }
    }
}

impl Translator for TranslatorService {
    fn translate(&self, request: &TranslationRequest) -> Result<TranslationResult, RemoteError> {
        match request.provider {
            TranslationProvider::GoogleFree => google_free::translate(&self.network, request),
        }
    }
}
