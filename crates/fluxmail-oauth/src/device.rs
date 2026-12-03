//! The device authorization grant (RFC 8628): the person approves the
//! sign-in on another device while the app polls the token endpoint.
//!
//! This module only speaks the protocol. Each poll says how long to wait
//! before the next one (the provider's interval, and 5 seconds more for every
//! `slow_down`); the engine does the waiting.

use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;

use fluxmail_engine::{AuthError, AuthErrorKind, Clock, DeviceCode, DevicePoll, PendingDevice};
use fluxmail_proto::OAuthClientAuth;

use crate::assertion::ClientKey;
use crate::authorizer::{ClientConfig, add_client, grant};
use crate::error::from_provider;
use crate::http::{DeviceReply, Http, Polled};
use crate::id_token;
use crate::identity::{self, Identity};
use crate::provider::assertion_of;

const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// The seconds between polls when the provider names none (RFC 8628
/// section 3.2).
const DEFAULT_INTERVAL: u64 = 5;

/// What every `slow_down` adds to the interval, for that poll and all later
/// ones (RFC 8628 section 3.5).
const SLOW_DOWN: Duration = Duration::from_secs(5);

/// A device sign-in under way.
pub(crate) struct Device {
    /// The provider's name for messages.
    name: Cow<'static, str>,
    /// What the polls present; it is a secret, not for the person's eyes.
    device_code: String,
    code: DeviceCode,
    /// The pause the next poll waits for.
    interval: Duration,
    token_url: String,
    client: ClientConfig,
    client_auth: OAuthClientAuth,
    /// Signs the client's assertions when it proves itself with a private
    /// key.
    client_key: Option<Arc<ClientKey>>,
    /// Where the address of the account that signed in comes from when the
    /// token answer carries no identity token.
    identity: Identity,
    http: Http,
    clock: Arc<dyn Clock>,
}

impl Device {
    /// A sign-in for the codes `issued` just now.
    pub(crate) fn new(
        name: Cow<'static, str>,
        issued: DeviceReply,
        token_url: String,
        client: (ClientConfig, OAuthClientAuth, Option<Arc<ClientKey>>),
        identity: Identity,
        http: Http,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let (client, client_auth, client_key) = client;
        // A provider's interval is a minimum; never poll in a tight loop.
        let interval = Duration::from_secs(
            issued
                .interval
                .and_then(|seconds| u64::try_from(seconds).ok())
                .unwrap_or(DEFAULT_INTERVAL)
                .max(1),
        );
        let code = DeviceCode {
            user_code: issued.user_code,
            verification_uri: issued.verification_uri,
            expires_at: clock.now().saturating_add(issued.lifetime),
            interval,
        };
        Self {
            name,
            device_code: issued.device_code,
            code,
            interval,
            token_url,
            client,
            client_auth,
            client_key,
            identity,
            http,
            clock,
        }
    }

    fn waiting(&self) -> DevicePoll {
        DevicePoll::Pending {
            retry_after: self.interval,
        }
    }
}

impl PendingDevice for Device {
    fn code(&self) -> &DeviceCode {
        &self.code
    }

    fn poll(&mut self) -> Result<DevicePoll, AuthError> {
        if self.clock.now() >= self.code.expires_at {
            return Err(AuthError::new(
                AuthErrorKind::Denied,
                format!(
                    "{}: the device code expired before the sign-in was approved",
                    self.name
                ),
            ));
        }
        let mut form = vec![
            ("grant_type", DEVICE_GRANT),
            ("device_code", self.device_code.as_str()),
        ];
        let assertion = assertion_of(
            self.client_key.as_deref(),
            &self.client.client_id,
            self.clock.as_ref(),
        )
        .map_err(|error| from_provider(&self.name, error))?;
        let basic = add_client(
            &mut form,
            &self.client,
            self.client_auth,
            assertion.as_deref(),
        );
        match self
            .http
            .poll_device(&self.token_url, &form, basic.as_deref())
        {
            Ok(Polled::Tokens(reply)) => {
                // Microsoft's device grant has no account lookup endpoint:
                // the identity token is the only source of the address.
                let email = match reply.id_token.as_deref().and_then(id_token::email) {
                    Some(email) => Some(email),
                    None => identity::lookup(&self.http, &self.identity, &reply.access_token, None)
                        .map_err(|error| from_provider(&self.name, error))?,
                };
                grant(self.clock.as_ref(), reply, email)
                    .map(DevicePoll::Approved)
                    .map_err(|error| from_provider(&self.name, error))
            }
            Ok(Polled::Pending) => Ok(self.waiting()),
            Ok(Polled::SlowDown) => {
                self.interval = self.interval.saturating_add(SLOW_DOWN);
                Ok(self.waiting())
            }
            // A network blip or a provider hiccup must not end a sign-in the
            // person is in the middle of; the code's lifetime bounds the
            // retries.
            Err(error) if error.kind == AuthErrorKind::Unreachable => {
                log::debug!(
                    "{}: a device code poll failed, retrying: {error}",
                    self.name
                );
                Ok(self.waiting())
            }
            Err(error) => Err(from_provider(&self.name, error)),
        }
    }
}
