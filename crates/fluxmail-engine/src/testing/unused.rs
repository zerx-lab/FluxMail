//! Adapters for services that a test does not exercise. A test must install
//! an explicit fake before exercising any of these service methods.

use std::any::Any;

use fluxmail_proto::{
    AccountId, CertificateInfo, CryptoScheme, Directory, DkimKeySource, EmailAddress, Endpoint,
    MessageAuthentication, OAuthProvider, SenderLogo, ServerProtocol, ServerSettings, SystemProxy,
    TranslationRequest, TranslationResult,
};

use super::engine::{
    AddressBookConnector, AddressBookSession, AuthError, Authority, Authorizer, AutocryptHeader,
    AutocryptSetupKey, CertificateFetcher, CertificateUsage, Connector, Crypto, CryptoError,
    DirectoryAuth, DirectoryConnector, DirectoryQuery, DirectoryRecord, Discovery, DiscoveryError,
    DkimSigner, Generate, HttpAnswer, KeyLookup, KeyMaterial, Login, MailAuth, MailAuthError,
    MailSession, Network, NetworkConfig, NewDkimKey, PendingGrant, PopConnector, PopSession,
    Protect, ProtectFile, Refreshed, RemoteError, Revocation, Revoke, SecretExport, SieveConnector,
    SieveSession, StoreConnector, StoreSession, Submission, Submitter, TokenPurpose, Unprotected,
    UnsubscribeHttp,
};

pub(crate) struct UnusedService;

#[track_caller]
pub(super) fn unexpected(method: &str) -> ! {
    panic!("unexpected call to {method}; install an explicit test adapter")
}

use super::engine::{FileEntry, FileError, FileWriter, Files};

impl Connector for UnusedService {
    fn connect(
        &self,
        _server: &Endpoint,
        _login: &Login<'_>,
    ) -> Result<Box<dyn MailSession>, RemoteError> {
        unexpected("Connector::connect")
    }
}

impl Files for UnusedService {
    fn join(&self, _dir: &str, _name: &str) -> String {
        unexpected("Files::join")
    }

    fn create_dir_all(&self, _path: &str) -> Result<(), FileError> {
        unexpected("Files::create_dir_all")
    }

    fn create(&self, _path: &str) -> Result<Box<dyn FileWriter>, FileError> {
        unexpected("Files::create")
    }

    fn rename(&self, _from: &str, _to: &str) -> Result<(), FileError> {
        unexpected("Files::rename")
    }

    fn list(&self, _dir: &str) -> Result<Vec<FileEntry>, FileError> {
        unexpected("Files::list")
    }

    fn read(&self, _path: &str) -> Result<Vec<u8>, FileError> {
        unexpected("Files::read")
    }
}

impl super::engine::Translator for UnusedService {
    fn translate(&self, _request: &TranslationRequest) -> Result<TranslationResult, RemoteError> {
        unexpected("Translator::translate")
    }
}

impl Discovery for UnusedService {
    fn discover(&self, _address: &EmailAddress) -> Result<Vec<ServerSettings>, DiscoveryError> {
        unexpected("Discovery::discover")
    }

    fn card_dav_urls(
        &self,
        _address: &EmailAddress,
        _mail_host: Option<&str>,
    ) -> Result<Vec<String>, DiscoveryError> {
        unexpected("Discovery::card_dav_urls")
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
        _provider: &OAuthProvider,
        _purpose: TokenPurpose,
        _login_hint: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        unexpected("Authorizer::begin")
    }

    fn refresh(
        &self,
        _provider: &OAuthProvider,
        _purpose: TokenPurpose,
        _refresh_token: &str,
    ) -> Result<Refreshed, AuthError> {
        unexpected("Authorizer::refresh")
    }

    fn revoke(&self, _provider: &OAuthProvider, _refresh_token: &str) -> Result<(), AuthError> {
        unexpected("Authorizer::revoke")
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

    fn generate(&self, _request: &Generate<'_>) -> Result<KeyMaterial, CryptoError> {
        unexpected("Crypto::generate")
    }

    fn seal(
        &self,
        _scheme: CryptoScheme,
        _secret: &str,
        _passphrase: &str,
    ) -> Result<String, CryptoError> {
        unexpected("Crypto::seal")
    }

    fn unseal(
        &self,
        _scheme: CryptoScheme,
        _secret: &str,
        _passphrase: &str,
    ) -> Result<String, CryptoError> {
        unexpected("Crypto::unseal")
    }

    fn export_secret(
        &self,
        _scheme: CryptoScheme,
        _public: &[u8],
        _secret: &str,
        _passphrase: &str,
    ) -> Result<SecretExport, CryptoError> {
        unexpected("Crypto::export_secret")
    }

    fn certificate_request(
        &self,
        _name: &str,
        _address: &str,
        _secret: &str,
    ) -> Result<String, CryptoError> {
        unexpected("Crypto::certificate_request")
    }

    fn certificate_binding(&self, _public: &[u8]) -> Result<Option<String>, CryptoError> {
        unexpected("Crypto::certificate_binding")
    }

    fn certificate_usage(&self, _public: &[u8]) -> Result<CertificateUsage, CryptoError> {
        unexpected("Crypto::certificate_usage")
    }

    fn certificate_trusted(
        &self,
        _public: &[u8],
        _address: &str,
        _keys: &dyn KeyLookup,
    ) -> Result<bool, CryptoError> {
        unexpected("Crypto::certificate_trusted")
    }

    fn protect(&self, _request: &Protect<'_>) -> Result<Vec<u8>, CryptoError> {
        unexpected("Crypto::protect")
    }

    fn protect_file(&self, _request: &ProtectFile<'_>) -> Result<Vec<u8>, CryptoError> {
        unexpected("Crypto::protect_file")
    }

    fn unprotect(
        &self,
        _entity: &[u8],
        _sender: Option<&str>,
        _keys: &dyn KeyLookup,
    ) -> Result<Option<Unprotected>, CryptoError> {
        unexpected("Crypto::unprotect")
    }

    fn discovered_keys(
        &self,
        _data: &[u8],
        _address: &str,
    ) -> Result<Vec<KeyMaterial>, CryptoError> {
        unexpected("Crypto::discovered_keys")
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

    fn autocrypt_setup_seal(
        &self,
        _secret: &str,
        _prefer_encrypt: bool,
        _setup_code: &str,
    ) -> Result<String, CryptoError> {
        unexpected("Crypto::autocrypt_setup_seal")
    }

    fn autocrypt_setup_open(
        &self,
        _message: &str,
        _setup_code: &str,
    ) -> Result<AutocryptSetupKey, CryptoError> {
        unexpected("Crypto::autocrypt_setup_open")
    }

    fn export(&self, _scheme: CryptoScheme, _public: &[u8]) -> Result<String, CryptoError> {
        unexpected("Crypto::export")
    }

    fn authorities(&self, _data: &[u8]) -> Result<Vec<Authority>, CryptoError> {
        unexpected("Crypto::authorities")
    }

    fn certificate_revocation(
        &self,
        _public: &[u8],
        _keys: &dyn KeyLookup,
    ) -> Result<Revocation, CryptoError> {
        unexpected("Crypto::certificate_revocation")
    }

    fn revoke(
        &self,
        _public: &[u8],
        _secret: &str,
        _revocation: &Revoke<'_>,
    ) -> Result<KeyMaterial, CryptoError> {
        unexpected("Crypto::revoke")
    }

    fn set_expiry(
        &self,
        _public: &[u8],
        _secret: &str,
        _expires_in_days: Option<u32>,
    ) -> Result<KeyMaterial, CryptoError> {
        unexpected("Crypto::set_expiry")
    }

    fn update_secret(&self, _secret: &str, _public: &[u8]) -> Result<String, CryptoError> {
        unexpected("Crypto::update_secret")
    }

    fn renew(&self, _held: &[u8], _received: &[u8]) -> Result<KeyMaterial, CryptoError> {
        unexpected("Crypto::renew")
    }

    fn revocation_certificate(&self, _public: &[u8]) -> Result<String, CryptoError> {
        unexpected("Crypto::revocation_certificate")
    }
}

impl CertificateFetcher for UnusedService {
    fn fetch(&self, _url: &str) -> Result<HttpAnswer, RemoteError> {
        unexpected("CertificateFetcher::fetch")
    }

    fn post(&self, _url: &str, _content_type: &str, _body: &[u8]) -> Result<Vec<u8>, RemoteError> {
        unexpected("CertificateFetcher::post")
    }
}

impl DirectoryConnector for UnusedService {
    fn search(
        &self,
        _directory: &Directory,
        _auth: DirectoryAuth<'_>,
        _query: &DirectoryQuery<'_>,
    ) -> Result<Vec<DirectoryRecord>, RemoteError> {
        unexpected("DirectoryConnector::search")
    }
}

impl AddressBookConnector for UnusedService {
    fn connect(
        &self,
        _url: &str,
        _login: &Login<'_>,
    ) -> Result<Box<dyn AddressBookSession>, RemoteError> {
        unexpected("AddressBookConnector::connect")
    }
}

impl UnsubscribeHttp for UnusedService {
    fn allows_url(&self, _: &str) -> bool {
        true
    }

    fn post_one_click(&self, _url: &str) -> Result<(), fluxmail_proto::UnsubscribeError> {
        unexpected("UnsubscribeHttp::post_one_click")
    }
}

impl super::engine::ListVerifier for UnusedService {
    fn permits_one_click(
        &self,
        _raw: &[u8],
        _receiving: &[String],
        _arrived_at: Option<i64>,
    ) -> Result<bool, RemoteError> {
        unexpected("ListVerifier::permits_one_click")
    }
}

impl MailAuth for UnusedService {
    fn reported_authentication(
        &self,
        _raw: &[u8],
        _receiving: &[String],
    ) -> Vec<fluxmail_proto::ReportedAuthentication> {
        unexpected("MailAuth::reported_authentication")
    }

    fn authenticate(
        &self,
        _raw: &[u8],
        _receiving: &[String],
        _arrived_at: Option<i64>,
    ) -> MessageAuthentication {
        unexpected("MailAuth::authenticate")
    }

    fn sender_logo(
        &self,
        _raw: &[u8],
        _authentication: &MessageAuthentication,
    ) -> Result<Option<SenderLogo>, RemoteError> {
        unexpected("MailAuth::sender_logo")
    }

    fn create_dkim_key(&self, _source: &DkimKeySource) -> Result<NewDkimKey, MailAuthError> {
        unexpected("MailAuth::create_dkim_key")
    }

    fn dkim_sign(&self, _raw: &[u8], _signer: &DkimSigner<'_>) -> Result<Vec<u8>, MailAuthError> {
        unexpected("MailAuth::dkim_sign")
    }

    fn dkim_publication(
        &self,
        _name: &str,
        _record: &str,
    ) -> Result<fluxmail_proto::DkimPublication, RemoteError> {
        unexpected("MailAuth::dkim_publication")
    }
}

impl Network for UnusedService {
    /// The engine hands over the stored settings whenever it starts, so
    /// this call is expected and has nothing to do.
    fn apply(&self, _config: &NetworkConfig) {}

    fn read_authorities(&self, _pem: &str) -> Result<Vec<Authority>, String> {
        unexpected("Network::read_authorities")
    }

    fn server_certificates(
        &self,
        _protocol: ServerProtocol,
        _endpoint: &Endpoint,
    ) -> Result<Vec<CertificateInfo>, RemoteError> {
        unexpected("Network::server_certificates")
    }

    fn check_bypass(&self, _rules: &[String]) -> Result<(), String> {
        unexpected("Network::check_bypass")
    }

    fn system_proxy(&self) -> SystemProxy {
        unexpected("Network::system_proxy")
    }

    /// Every account's threads enter their scope; there is none to enter.
    fn enter(&self, _account: AccountId) -> Box<dyn Any> {
        Box::new(())
    }
}
