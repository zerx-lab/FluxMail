//! OAuth client registrations supplied by the native host.

use std::{
    borrow::Cow,
    env, fs,
    io::ErrorKind,
    num::NonZeroU16,
    path::Path,
    sync::{Arc, LazyLock},
};

use fluxmail_engine::{
    AuthError, Authorizer, ClientRegistration, PendingDevice, PendingGrant, Refreshed, SystemClock,
    TokenPurpose,
};
use fluxmail_net::Network;
use fluxmail_oauth::{ClientConfig, OAuthAuthorizer, OAuthClients, Redirect};
use fluxmail_proto::{CustomOAuth, OAuthProvider};
use serde::Deserialize;
use serde_json::{Map, Value};

const CLIENTS_ENV: &str = "FLUXMAIL_OAUTH_CLIENTS";

/// The registration baked into this build: the value `FLUXMAIL_OAUTH_CLIENTS`
/// had when it was compiled. A release build is configured this way, as it
/// has no environment of the person's making and no `oauth.local.json`.
/// (`option_env!` takes a literal; this is `CLIENTS_ENV`.)
const EMBEDDED_CLIENTS: Option<&str> = option_env!("FLUXMAIL_OAUTH_CLIENTS");

/// Opens OAuth configuration and transport when an account first needs them.
pub(super) struct NativeAuthorizer(
    LazyLock<OAuthAuthorizer, Box<dyn FnOnce() -> OAuthAuthorizer + Send>>,
);

impl NativeAuthorizer {
    /// Creates an authorizer that has yet to load its client registrations.
    /// Its token requests go through `network`.
    pub(super) fn new(network: Network) -> Self {
        Self(LazyLock::new(Box::new(move || {
            OAuthAuthorizer::new(load_clients(), &network, Arc::new(SystemClock))
        })))
    }
}

impl Authorizer for NativeAuthorizer {
    fn begin(
        &self,
        provider: &OAuthProvider,
        purpose: TokenPurpose,
        login_hint: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        self.0.begin(provider, purpose, login_hint)
    }

    fn begin_device(
        &self,
        provider: &OAuthProvider,
        purpose: TokenPurpose,
    ) -> Result<Box<dyn PendingDevice>, AuthError> {
        self.0.begin_device(provider, purpose)
    }

    fn refresh(
        &self,
        provider: &OAuthProvider,
        purpose: TokenPurpose,
        refresh_token: &str,
    ) -> Result<Refreshed, AuthError> {
        self.0.refresh(provider, purpose, refresh_token)
    }

    fn revoke(&self, provider: &OAuthProvider, refresh_token: &str) -> Result<(), AuthError> {
        self.0.revoke(provider, refresh_token)
    }

    fn discover(&self, issuer: &str) -> Result<CustomOAuth, AuthError> {
        self.0.discover(issuer)
    }

    fn register_client(&self, provider: &CustomOAuth) -> Result<ClientRegistration, AuthError> {
        self.0.register_client(provider)
    }
}

/// Loads the registrations: the runtime environment first, then the one
/// compiled into the build and, in developer builds only, the ignored local
/// file.
fn load_clients() -> OAuthClients {
    let local_file = cfg!(debug_assertions).then_some(Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../oauth.local.json"
    )));
    load_from(env::var(CLIENTS_ENV), EMBEDDED_CLIENTS, local_file)
}

fn load_from(
    environment: Result<String, env::VarError>,
    embedded: Option<&str>,
    local_file: Option<&Path>,
) -> OAuthClients {
    let source = match environment {
        Ok(source) => Cow::Owned(source),
        Err(env::VarError::NotPresent) => {
            // A build made with the variable set but empty is a build made
            // without registrations, not one that disables the local file.
            if let Some(source) = embedded.filter(|source| !source.trim().is_empty()) {
                Cow::Borrowed(source)
            } else {
                let Some(file) = local_file else {
                    return OAuthClients::default();
                };
                match fs::read_to_string(file) {
                    Ok(source) => Cow::Owned(source),
                    Err(error) => {
                        if error.kind() != ErrorKind::NotFound {
                            log::warn!("Could not read oauth.local.json");
                        }
                        return OAuthClients::default();
                    }
                }
            }
        }
        Err(env::VarError::NotUnicode(_)) => {
            log::warn!("{CLIENTS_ENV} must contain UTF-8 JSON");
            return OAuthClients::default();
        }
    };

    parse(&source).unwrap_or_else(|_| {
        log::warn!("OAuth client configuration must be a JSON object");
        OAuthClients::default()
    })
}

#[derive(Deserialize)]
struct Registration {
    client_id: String,
    client_secret: Option<String>,
    /// An address the app catches itself: a private-use scheme or a claimed
    /// `https` address. The provider's console has it on record.
    redirect_uri: Option<String>,
    /// The one port the loopback listener may use, for a provider that
    /// matches the registered redirect address exactly, port included.
    loopback_port: Option<NonZeroU16>,
}

fn parse(source: &str) -> serde_json::Result<OAuthClients> {
    // Decode each provider separately so a missing or malformed registration
    // cannot disable another provider. Descriptions and future fields are ignored.
    let mut providers: Map<String, Value> = serde_json::from_str(source)?;
    let microsoft = providers.remove("microsoft");
    let microsoft_tenant = microsoft
        .as_ref()
        .and_then(|value| value.get("tenant"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|tenant| !tenant.is_empty())
        .map(str::to_owned);
    let microsoft = registration(microsoft, false);
    Ok(OAuthClients {
        google: registration(providers.remove("google"), true),
        yahoo: registration(providers.remove("yahoo"), true),
        // AOL's console issues a secret like Yahoo's. Yandex and Fastmail
        // accept a code exchange with PKCE alone, so theirs is optional.
        aol: registration(providers.remove("aol"), true),
        yandex: registration(providers.remove("yandex"), false),
        fastmail: registration(providers.remove("fastmail"), false),
        microsoft_tenant: microsoft.as_ref().and(microsoft_tenant),
        microsoft,
    })
}

fn registration(value: Option<Value>, requires_secret: bool) -> Option<ClientConfig> {
    let Registration {
        client_id,
        client_secret,
        redirect_uri,
        loopback_port,
    } = serde_json::from_value(value?).ok()?;
    let client_secret = client_secret.filter(|secret| !secret.trim().is_empty());
    if client_id.trim().is_empty() || (requires_secret && client_secret.is_none()) {
        return None;
    }
    let redirect_uri = redirect_uri
        .map(|uri| uri.trim().to_owned())
        .filter(|uri| !uri.is_empty());
    // An address and a port ask for two different redirects: neither is
    // guessed.
    let redirect = match (redirect_uri, loopback_port) {
        (None, None) => Redirect::Loopback,
        (Some(uri), None) => Redirect::Uri(uri),
        (None, Some(port)) => Redirect::LoopbackPort(port),
        (Some(_), Some(_)) => return None,
    };
    Some(ClientConfig {
        client_id,
        client_secret,
        redirect,
    })
}

#[cfg(test)]
mod tests {
    use fluxmail_engine::AuthErrorKind;

    use super::*;

    #[test]
    fn servers_are_looked_up_and_clients_registered_by_the_real_authorizer() {
        let authorizer = NativeAuthorizer::new(Network::new());
        // Both are refused before a request is made, but not as unsupported.
        let error = authorizer.discover("http://id.example.org").unwrap_err();
        assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
        let provider: CustomOAuth = serde_json::from_value(serde_json::json!({
            "authorization_endpoint": "https://id.example.org/authorize",
            "token_endpoint": "https://id.example.org/token",
            "client_id": "",
            "scopes": [],
        }))
        .unwrap();
        let error = authorizer.register_client(&provider).err().unwrap();
        assert_eq!(error.kind, AuthErrorKind::NotConfigured, "{error}");
    }

    #[test]
    fn local_config_loads_the_registered_provider_and_ignores_extra_fields() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("oauth.local.json");
        fs::write(
            &file,
            r#"{
                "google": {
                    "client_id": "fake-google-id",
                    "client_secret": "fake-google-secret",
                    "extra": {"ignored": true}
                },
                "microsoft": {"missing": "No registration"},
                "yahoo": {"missing": "No registration"},
                "extra_provider": {"client_id": "future-id"}
            }"#,
        )
        .unwrap();
        let clients = load_from(Err(env::VarError::NotPresent), None, Some(&file));
        let google = clients.google.unwrap();
        assert_eq!(google.client_id, "fake-google-id");
        assert_eq!(google.client_secret.as_deref(), Some("fake-google-secret"));
        assert_eq!(google.redirect, Redirect::Loopback);
        assert!(clients.microsoft.is_none());
        assert!(clients.yahoo.is_none());
    }

    #[test]
    fn environment_wins_and_bad_registrations_only_disable_their_provider() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("oauth.local.json");
        fs::write(
            &file,
            r#"{"yahoo": {"client_id": "file-id", "client_secret": "file-secret"}}"#,
        )
        .unwrap();
        let clients = load_from(
            Ok(r#"{
                "google": {"client_id": ["wrong type"], "client_secret": "unused"},
                "microsoft": {"client_id": "env-id", "tenant": "organizations"},
                "yahoo": {"client_id": "incomplete-without-secret"}
            }"#
            .to_owned()),
            None,
            Some(&file),
        );
        let microsoft = clients.microsoft.unwrap();
        assert_eq!(microsoft.client_id, "env-id");
        assert!(microsoft.client_secret.is_none());
        assert_eq!(clients.microsoft_tenant.as_deref(), Some("organizations"));
        assert!(clients.google.is_none());
        assert!(clients.yahoo.is_none());
    }

    #[test]
    fn absent_sources_disable_oauth() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("oauth.local.json");
        assert_eq!(
            load_from(Err(env::VarError::NotPresent), None, Some(&file)),
            OAuthClients::default()
        );
        assert_eq!(
            load_from(Err(env::VarError::NotPresent), None, None),
            OAuthClients::default()
        );
    }

    const EMBEDDED: &str = r#"{"microsoft": {"client_id": "embedded-id"}}"#;

    #[test]
    fn the_embedded_registration_comes_after_the_environment_and_before_the_local_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("oauth.local.json");
        fs::write(
            &file,
            r#"{"yahoo": {"client_id": "file-id", "client_secret": "file-secret"}}"#,
        )
        .unwrap();

        // Embedded over the local file: the file is not even merged in.
        let clients = load_from(Err(env::VarError::NotPresent), Some(EMBEDDED), Some(&file));
        assert_eq!(clients.microsoft.unwrap().client_id, "embedded-id");
        assert!(clients.yahoo.is_none());

        // The environment over the embedded registration.
        let clients = load_from(
            Ok(r#"{"microsoft": {"client_id": "env-id"}}"#.to_owned()),
            Some(EMBEDDED),
            Some(&file),
        );
        assert_eq!(clients.microsoft.unwrap().client_id, "env-id");

        // A release build has no local file.
        let clients = load_from(Err(env::VarError::NotPresent), Some(EMBEDDED), None);
        assert_eq!(clients.microsoft.unwrap().client_id, "embedded-id");
    }

    #[test]
    fn a_blank_embedded_registration_falls_through_to_the_local_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("oauth.local.json");
        fs::write(&file, r#"{"microsoft": {"client_id": "file-id"}}"#).unwrap();
        for blank in ["", "  \n"] {
            let clients = load_from(Err(env::VarError::NotPresent), Some(blank), Some(&file));
            assert_eq!(clients.microsoft.unwrap().client_id, "file-id");
        }
        assert_eq!(
            load_from(Err(env::VarError::NotPresent), Some(" "), None),
            OAuthClients::default()
        );
    }

    #[test]
    fn a_registration_declares_a_custom_redirect_or_a_fixed_loopback_port() {
        let clients = parse(
            r#"{
                "google": {
                    "client_id": "g",
                    "client_secret": "s",
                    "redirect_uri": "  com.example.fluxmail:/oauth2redirect "
                },
                "microsoft": {"client_id": "m", "loopback_port": 53682},
                "yahoo": {"client_id": "y", "client_secret": "s", "redirect_uri": "  "}
            }"#,
        )
        .unwrap();
        assert_eq!(
            clients.google.unwrap().redirect,
            Redirect::Uri("com.example.fluxmail:/oauth2redirect".to_owned())
        );
        assert_eq!(
            clients.microsoft.unwrap().redirect,
            Redirect::LoopbackPort(NonZeroU16::new(53682).unwrap())
        );
        // A blank address declares nothing.
        assert_eq!(clients.yahoo.unwrap().redirect, Redirect::Loopback);
    }

    #[test]
    fn an_address_with_a_port_or_a_port_out_of_range_disables_only_that_provider() {
        for bad in [
            r#""redirect_uri": "app:/cb", "loopback_port": 8080"#,
            r#""loopback_port": 0"#,
            r#""loopback_port": 70000"#,
            r#""loopback_port": "8080""#,
            r#""redirect_uri": 7"#,
        ] {
            let clients = parse(&format!(
                r#"{{"microsoft": {{"client_id": "m", {bad}}}, "google": {{"client_id": "g", "client_secret": "s"}}}}"#
            ))
            .unwrap();
            assert!(clients.microsoft.is_none(), "{bad}");
            assert!(clients.google.is_some(), "{bad}");
            assert!(clients.microsoft_tenant.is_none(), "{bad}");
        }
    }

    #[test]
    fn aol_yandex_and_fastmail_have_registrations_of_their_own() {
        let clients = parse(
            r#"{
                "yahoo": {"client_id": "yahoo-id", "client_secret": "yahoo-secret"},
                "aol": {"client_id": "aol-id", "client_secret": "aol-secret"},
                "yandex": {"client_id": "yandex-id"},
                "fastmail": {"client_id": "fastmail-id"}
            }"#,
        )
        .unwrap();
        assert_eq!(clients.yahoo.unwrap().client_id, "yahoo-id");
        let aol = clients.aol.unwrap();
        assert_eq!(aol.client_id, "aol-id");
        assert_eq!(aol.client_secret.as_deref(), Some("aol-secret"));
        let yandex = clients.yandex.unwrap();
        assert_eq!(yandex.client_id, "yandex-id");
        assert!(yandex.client_secret.is_none());
        assert_eq!(clients.fastmail.unwrap().client_id, "fastmail-id");

        let clients = parse(r#"{"aol": {"client_id": "aol-id"}}"#).unwrap();
        assert!(clients.aol.is_none(), "AOL needs its secret");
    }
}
