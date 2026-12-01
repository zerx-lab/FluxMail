//! Adapters for services that a test does not exercise. A test must install
//! an explicit fake before exercising any of these service methods.

use fluxmail_proto::{CryptoScheme, EmailAddress, Endpoint, OAuthProvider, ServerSettings};

use super::engine::{
    AuthError, Authorizer, AutocryptHeader, Connector, Crypto, CryptoError, Discovery,
    DiscoveryError, KeyLookup, KeyMaterial, Login, MailSession, PendingGrant, PopConnector,
    PopSession, Protect, Refreshed, RemoteError, SieveConnector, SieveSession, StoreConnector,
    StoreSession, Submission, Submitter, TokenPurpose, Unprotected, UnsubscribeHttp,
};

pub(crate) struct UnusedService;

#[track_caller]
pub(super) fn unexpected(method: &str) -> ! {
    panic!("unexpected call to {method}; install an explicit test adapter")
}

impl Connector for UnusedService {
    fn connect(
        &self,
        _server: &Endpoint,
        _login: &Login<'_>,
    ) -> Result<Box<dyn MailSession>, RemoteError> {
        unexpected("Connector::connect")
    }
}

impl Discovery for UnusedService {
    fn discover(&self, _address: &EmailAddress) -> Result<Option<ServerSettings>, DiscoveryError> {
        unexpected("Discovery::discover")
    }
}

impl PopConnector for UnusedService {
    fn connect(
        &self,
        _server: &Endpoint,
        _login: &Login<'_>,
    ) -> Result<Box<dyn PopSession>, RemoteError> {
        unexpected("PopConnector::connect")
    }
}

impl StoreConnector for UnusedService {
    fn connect(
        &self,
        _endpoint: &str,
        _login: &Login<'_>,
    ) -> Result<Box<dyn StoreSession>, RemoteError> {
        unexpected("StoreConnector::connect")
    }
}

impl Submitter for UnusedService {
    fn connect(
        &self,
        _server: &Endpoint,
        _login: &Login<'_>,
    ) -> Result<Box<dyn Submission>, RemoteError> {
        unexpected("Submitter::connect")
    }
}

impl Authorizer for UnusedService {
    fn begin(
        &self,
        _provider: OAuthProvider,
        _purpose: TokenPurpose,
        _login_hint: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        unexpected("Authorizer::begin")
    }

    fn refresh(
        &self,
        _provider: OAuthProvider,
        _purpose: TokenPurpose,
        _refresh_token: &str,
    ) -> Result<Refreshed, AuthError> {
        unexpected("Authorizer::refresh")
    }
}

impl SieveConnector for UnusedService {
    fn connect(
        &self,
        _server: &Endpoint,
        _login: &Login<'_>,
    ) -> Result<Box<dyn SieveSession>, RemoteError> {
        unexpected("SieveConnector::connect")
    }
}

impl Crypto for UnusedService {
    fn import(
        &self,
        _data: &[u8],
        _passphrase: Option<&str>,
    ) -> Result<Vec<KeyMaterial>, CryptoError> {
        unexpected("Crypto::import")
    }

    fn generate(&self, _name: &str, _address: &str) -> Result<KeyMaterial, CryptoError> {
        unexpected("Crypto::generate")
    }

    fn protect(&self, _request: &Protect<'_>) -> Result<Vec<u8>, CryptoError> {
        unexpected("Crypto::protect")
    }

    fn unprotect(
        &self,
        _entity: &[u8],
        _sender: Option<&str>,
        _keys: &dyn KeyLookup,
    ) -> Result<Option<Unprotected>, CryptoError> {
        unexpected("Crypto::unprotect")
    }

    fn autocrypt_header(
        &self,
        _address: &str,
        _public: &[u8],
        _prefer_encrypt: bool,
    ) -> Result<String, CryptoError> {
        unexpected("Crypto::autocrypt_header")
    }

    fn autocrypt_parse(&self, _header: &str) -> Result<AutocryptHeader, CryptoError> {
        unexpected("Crypto::autocrypt_parse")
    }

    fn export(&self, _scheme: CryptoScheme, _public: &[u8]) -> Result<String, CryptoError> {
        unexpected("Crypto::export")
    }
}

impl UnsubscribeHttp for UnusedService {
    fn post_one_click(&self, _url: &str) -> Result<(), RemoteError> {
        unexpected("UnsubscribeHttp::post_one_click")
    }
}

impl super::engine::ListVerifier for UnusedService {
    fn permits_one_click(&self, _raw: &[u8]) -> Result<bool, RemoteError> {
        unexpected("ListVerifier::permits_one_click")
    }
}
