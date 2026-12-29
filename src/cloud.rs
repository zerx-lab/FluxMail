//! FluxMail's service over HTTP, with this device's token in the system
//! keychain.

use std::sync::Arc;

use fluxmail_host::Keychain;
use fluxmail_proto::Bytes;
use nsh_core::{
    platform::{HttpCache, HttpRequest},
    prelude::{blocking, fetch},
};
use serde_json::{Value, json};

use crate::{
    backend::{BoxFuture, KEYCHAIN_SERVICE},
    store::{
        CloudAccount, CloudFailure, CloudSource, Credentials, Entry, LOCAL_CLOUD, SharedCopy,
        Usage, this_version,
    },
};

/// Where the token is filed. The service on this machine refuses the token of
/// the real one, and a refused token is dropped.
const TOKEN_SERVICE: &str = if LOCAL_CLOUD {
    "FluxMail Local"
} else {
    KEYCHAIN_SERVICE
};

#[derive(Clone)]
pub(crate) struct Hosted {
    url: &'static str,
    keychain: Arc<Keychain>,
}

impl Hosted {
    pub(crate) fn new(url: &'static str) -> Self {
        Self {
            url,
            keychain: Arc::new(Keychain::system(TOKEN_SERVICE)),
        }
    }

    async fn token(&self) -> Result<Option<String>, CloudFailure> {
        let keychain = Arc::clone(&self.keychain);
        off_thread(move || keychain.cloud_token()).await
    }

    async fn keep(&self, token: Option<String>) -> Result<(), CloudFailure> {
        let keychain = Arc::clone(&self.keychain);
        off_thread(move || keychain.set_cloud_token(token.as_deref())).await
    }

    /// The status and the JSON of the answer.
    async fn call(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> Result<(u16, Value), CloudFailure> {
        let mut request = HttpRequest::new(method, format!("{}/api/client/v1/{path}", self.url))
            .cache(HttpCache::NoStore);
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        if let Some(body) = body {
            request = request
                .header("Content-Type", "application/json")
                .body(body.to_string());
        }
        let response = fetch(request).await.map_err(|error| {
            log::debug!("cloud: {path}: {error}");
            CloudFailure::Unreachable
        })?;
        let answer = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
        Ok((response.status(), answer))
    }

    /// [`call`](Self::call) as the signed-in device, whose token is dropped
    /// once the service refuses it.
    async fn call_signed_in(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<(u16, Value), CloudFailure> {
        let token = self.token().await?.ok_or(CloudFailure::SignedOut)?;
        let answer = self.call(method, path, Some(&token), body).await?;
        if answer.0 == 401 {
            self.keep(None).await?;
            return Err(CloudFailure::SignedOut);
        }
        Ok(answer)
    }
}

impl CloudSource for Hosted {
    fn report(&self, usage: Usage) -> BoxFuture<Result<(), CloudFailure>> {
        let service = self.clone();
        Box::pin(async move {
            let body = serde_json::to_value(usage).map_err(|_| CloudFailure::Invalid)?;
            let (status, _) = service.call("POST", "usage", None, Some(body)).await?;
            accepted(status, CloudFailure::Invalid)
        })
    }

    fn account(&self) -> BoxFuture<Result<Option<CloudAccount>, CloudFailure>> {
        let service = self.clone();
        Box::pin(async move {
            match service.call_signed_in("GET", "account", None).await {
                Ok((200, answer)) => match (text(&answer, "id"), text(&answer, "email")) {
                    (Some(id), Some(email)) => Ok(Some(CloudAccount { id, email })),
                    _ => Err(CloudFailure::Unreachable),
                },
                Ok(_) => Err(CloudFailure::Unreachable),
                Err(CloudFailure::SignedOut) => Ok(None),
                Err(failure) => Err(failure),
            }
        })
    }

    fn enter(&self, entry: Entry, credentials: Credentials) -> BoxFuture<Result<(), CloudFailure>> {
        let service = self.clone();
        Box::pin(async move {
            let path = match entry {
                Entry::SignIn => "session",
                Entry::Register => "register",
            };
            let body = json!({
                "email": credentials.email,
                "password": credentials.password,
                "device": { "platform": std::env::consts::OS, "appVersion": this_version() },
            });
            let (status, answer) = service.call("POST", path, None, Some(body)).await?;
            accepted(status, CloudFailure::Invalid)?;
            let token = text(&answer, "token").ok_or(CloudFailure::Unreachable)?;
            service.keep(Some(token)).await
        })
    }

    fn sign_out(&self) -> BoxFuture<Result<(), CloudFailure>> {
        let service = self.clone();
        Box::pin(async move {
            match service.call_signed_in("DELETE", "session", None).await {
                Ok((status, _)) => accepted(status, CloudFailure::Unreachable)?,
                Err(CloudFailure::SignedOut) => return Ok(()),
                Err(failure) => return Err(failure),
            }
            service.keep(None).await
        })
    }

    fn change_password(
        &self,
        current: String,
        next: String,
    ) -> BoxFuture<Result<(), CloudFailure>> {
        let service = self.clone();
        Box::pin(async move {
            let body = json!({ "current": current, "next": next });
            let (status, _) = service
                .call_signed_in("PUT", "password", Some(body))
                .await?;
            accepted(status, CloudFailure::Password)
        })
    }

    fn change_email(&self, password: String, email: String) -> BoxFuture<Result<(), CloudFailure>> {
        let service = self.clone();
        Box::pin(async move {
            let body = json!({ "password": password, "email": email });
            let (status, _) = service.call_signed_in("PUT", "email", Some(body)).await?;
            accepted(status, CloudFailure::Email)
        })
    }

    fn settings(&self, known: Option<String>) -> BoxFuture<Result<SharedCopy, CloudFailure>> {
        let service = self.clone();
        Box::pin(async move {
            let path = match known {
                // A revision is an id: nothing in it needs escaping.
                Some(known) => format!("settings?known={known}"),
                None => "settings".to_owned(),
            };
            let (status, answer) = service.call_signed_in("GET", &path, None).await?;
            accepted(status, CloudFailure::Unreachable)?;
            // An answer that is none must not read as "no settings there".
            if answer.get("revision").is_none() {
                return Err(CloudFailure::Unreachable);
            }
            Ok(SharedCopy {
                revision: text(&answer, "revision"),
                data: text(&answer, "data").map(|data| Bytes(data.into_bytes())),
            })
        })
    }

    fn set_settings(
        &self,
        base: Option<String>,
        data: Bytes,
    ) -> BoxFuture<Result<Option<String>, CloudFailure>> {
        let service = self.clone();
        Box::pin(async move {
            let data = String::from_utf8(data.0).map_err(|_| CloudFailure::Local)?;
            let body = json!({ "base": base, "data": data });
            let (status, answer) = service
                .call_signed_in("PUT", "settings", Some(body))
                .await?;
            match status {
                409 => return Ok(None),
                413 => return Err(CloudFailure::TooLarge),
                _ => accepted(status, CloudFailure::Local)?,
            }
            text(&answer, "revision")
                .map(Some)
                .ok_or(CloudFailure::Unreachable)
        })
    }

    fn delete_settings(&self) -> BoxFuture<Result<(), CloudFailure>> {
        let service = self.clone();
        Box::pin(async move {
            let (status, _) = service.call_signed_in("DELETE", "settings", None).await?;
            accepted(status, CloudFailure::Unreachable)
        })
    }
}

fn text(answer: &Value, field: &str) -> Option<String> {
    answer.get(field).and_then(Value::as_str).map(str::to_owned)
}

/// `invalid` is what a refused request means where it was made.
fn accepted(status: u16, invalid: CloudFailure) -> Result<(), CloudFailure> {
    Err(match status {
        200 => return Ok(()),
        400 => invalid,
        401 => CloudFailure::Refused,
        409 => CloudFailure::Taken,
        429 => CloudFailure::TooMany,
        _ => CloudFailure::Unreachable,
    })
}

async fn off_thread<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, fluxmail_engine::SecretsError> + Send + 'static,
) -> Result<T, CloudFailure> {
    let result = blocking(work).await.map_err(|error| error.to_string());
    result
        .and_then(|result| result.map_err(|error| error.to_string()))
        .map_err(|error| {
            log::warn!("cloud: keychain: {error}");
            CloudFailure::Keychain
        })
}
