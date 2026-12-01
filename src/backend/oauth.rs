//! OAuth client registrations supplied by the native host.

use std::{
    env, fs,
    io::ErrorKind,
    path::Path,
    sync::{Arc, LazyLock},
};

use fluxmail_engine::{AuthError, Authorizer, PendingGrant, Refreshed, SystemClock, TokenPurpose};
use fluxmail_oauth::{ClientConfig, OAuthAuthorizer, OAuthClients};
use fluxmail_proto::OAuthProvider;
use serde::Deserialize;
use serde_json::{Map, Value};

const CLIENTS_ENV: &str = "FLUXMAIL_OAUTH_CLIENTS";

/// Opens OAuth configuration and transport when an account first needs them.
pub(super) struct NativeAuthorizer(LazyLock<OAuthAuthorizer>);

impl NativeAuthorizer {
    /// Creates an authorizer that has yet to load its client registrations.
    pub(super) fn new() -> Self {
        Self(LazyLock::new(|| {
            OAuthAuthorizer::new(load_clients(), Arc::new(SystemClock))
        }))
    }
}

impl Authorizer for NativeAuthorizer {
    fn begin(
        &self,
        provider: OAuthProvider,
        purpose: TokenPurpose,
        login_hint: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        self.0.begin(provider, purpose, login_hint)
    }

    fn refresh(
        &self,
        provider: OAuthProvider,
        purpose: TokenPurpose,
        refresh_token: &str,
    ) -> Result<Refreshed, AuthError> {
        self.0.refresh(provider, purpose, refresh_token)
    }
}

/// Loads the deployment configuration or, in developer builds, the ignored local file.
fn load_clients() -> OAuthClients {
    let local_file = cfg!(debug_assertions).then_some(Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/oauth.local.json"
    )));
    load_from(env::var(CLIENTS_ENV), local_file)
}

fn load_from(
    environment: Result<String, env::VarError>,
    local_file: Option<&Path>,
) -> OAuthClients {
    let source = match environment {
        Ok(source) => source,
        Err(env::VarError::NotPresent) => {
            let Some(file) = local_file else {
                return OAuthClients::default();
            };
            match fs::read_to_string(file) {
                Ok(source) => source,
                Err(error) => {
                    if error.kind() != ErrorKind::NotFound {
                        log::warn!("Could not read oauth.local.json");
                    }
                    return OAuthClients::default();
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
        microsoft_tenant: microsoft.as_ref().and(microsoft_tenant),
        microsoft,
    })
}

fn registration(value: Option<Value>, requires_secret: bool) -> Option<ClientConfig> {
    let Registration {
        client_id,
        client_secret,
    } = serde_json::from_value(value?).ok()?;
    let client_secret = client_secret.filter(|secret| !secret.trim().is_empty());
    if client_id.trim().is_empty() || (requires_secret && client_secret.is_none()) {
        return None;
    }
    Some(ClientConfig {
        client_id,
        client_secret,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let clients = load_from(Err(env::VarError::NotPresent), Some(&file));
        let google = clients.google.unwrap();
        assert_eq!(google.client_id, "fake-google-id");
        assert_eq!(google.client_secret.as_deref(), Some("fake-google-secret"));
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
            load_from(Err(env::VarError::NotPresent), Some(&file)),
            OAuthClients::default()
        );
    }
}
