//! What each provider needs: endpoints, scopes and its quirks.
//!
//! Sources: Google's OAuth 2.0 for desktop apps guide, Microsoft identity
//! platform v2.0 (authorization code flow, redirect URI restrictions),
//! Yahoo's OAuth 2.0 guide, its IMAP/SMTP OAuth documentation and OpenID
//! Connect metadata (AOL signs in through the same service with a client
//! registered for AOL), Yandex ID's OAuth documentation (confirmation code,
//! token refresh and revocation, user information), and Fastmail's OAuth
//! guide with its authorization server metadata (RFC 8414); the client ids
//! and scopes Thunderbird for Android ships agree.

use std::borrow::Cow;

use fluxmail_engine::{AuthError, AuthErrorKind, TokenPurpose, is_https_endpoint};
use fluxmail_proto::{CustomOAuth, OAuthClientAuth, OAuthProvider};

use crate::identity::Identity;
use crate::redirect::encode;
use crate::revoke::{Request, Revocation};

/// Full mail access for Gmail and Google Workspace. Gmail's API requires
/// the first scope for permanent deletion. It also covers IMAP, POP and
/// SMTP. The second reads and changes the account's settings (filters,
/// forwarding, auto-reply). The identity token names the account that
/// granted access.
const GOOGLE_SCOPE: &str = "https://mail.google.com/ \
     https://www.googleapis.com/auth/gmail.settings.basic openid email";

/// What a Google grant must carry, as Google lists it in token answers
/// (`openid` and `email` come back under other names).
const GOOGLE_REQUIRED: &[&str] = &[
    "https://mail.google.com/",
    "https://www.googleapis.com/auth/gmail.settings.basic",
];

/// [`GOOGLE_SCOPE`] and Cloud Pub/Sub, which an account that pulls a
/// subscription for Gmail's push notifications needs.
const GOOGLE_PUBSUB_SCOPE: &str = "https://mail.google.com/ \
     https://www.googleapis.com/auth/gmail.settings.basic \
     https://www.googleapis.com/auth/pubsub openid email";

/// What a Google grant for Gmail push must carry.
const GOOGLE_PUBSUB_REQUIRED: &[&str] = &[
    "https://mail.google.com/",
    "https://www.googleapis.com/auth/gmail.settings.basic",
    "https://www.googleapis.com/auth/pubsub",
];

/// Outlook IMAP, POP and SMTP AUTH. All three belong to one resource, so a
/// single access token serves them.
const MICROSOFT_MAIL_SCOPE: &str = "https://outlook.office.com/IMAP.AccessAsUser.All \
     https://outlook.office.com/POP.AccessAsUser.All \
     https://outlook.office.com/SMTP.Send offline_access openid email";

/// Microsoft Graph mail, with the mailbox settings (rules, automatic
/// replies) and the shared and delegated mailboxes. Another resource, so
/// another access token. Entra refuses a refresh that asks for a scope the
/// grant never consented to, so an older grant needs a new sign-in.
const MICROSOFT_GRAPH_SCOPE: &str = "https://graph.microsoft.com/Mail.ReadWrite \
     https://graph.microsoft.com/Mail.ReadWrite.Shared \
     https://graph.microsoft.com/Mail.Send \
     https://graph.microsoft.com/Mail.Send.Shared \
     https://graph.microsoft.com/MailboxSettings.ReadWrite offline_access openid email";

/// Yahoo and AOL mail (`mail-w` covers IMAP and SMTP; Yahoo must approve the
/// app for it) and the identity token with the account's address, which
/// needs the app's OpenID Connect email permission.
const YAHOO_SCOPE: &str = "mail-w openid email";

/// Yandex Mail: IMAP with full access (`mail:imap_full`, which includes
/// deleting), SMTP, and the account's address (`login:email`) for the user
/// information. Scopes are space-separated.
const YANDEX_SCOPE: &str = "mail:imap_full mail:smtp login:email";

/// Fastmail over JMAP: the protocol itself (`core`, which JMAP asks for
/// along with any other), mail, and sending; then what a signed-in account
/// uses beyond that: the automatic reply, Sieve filter rules, quotas, read
/// receipts and push over a WebSocket. A grant need not carry these: the
/// account then simply lacks the feature.
const FASTMAIL_SCOPE: &str = "urn:ietf:params:jmap:core urn:ietf:params:jmap:mail \
     urn:ietf:params:jmap:submission urn:ietf:params:jmap:vacationresponse \
     urn:ietf:params:jmap:sieve urn:ietf:params:jmap:quota urn:ietf:params:jmap:mdn \
     urn:ietf:params:jmap:websocket";

/// What a Fastmail grant must carry, as its token answers list it.
const FASTMAIL_REQUIRED: &[&str] = &[
    "urn:ietf:params:jmap:core",
    "urn:ietf:params:jmap:mail",
    "urn:ietf:params:jmap:submission",
];

/// What a Yandex grant must carry; Yandex lists scopes in a token answer
/// only when it granted fewer than were asked.
const YANDEX_REQUIRED: &[&str] = &["mail:imap_full", "mail:smtp", "login:email"];

/// Asks Google for a refresh token on every sign-in, not only the first one
/// the account ever made.
const GOOGLE_AUTHORIZE_PARAMS: &[(&str, &str)] =
    &[("access_type", "offline"), ("prompt", "consent")];

/// The device name Yandex shows people on its access control page for a
/// token issued to a device.
pub(crate) const DEVICE_NAME: &str = "FluxMail";

/// How to talk to one provider for one purpose.
pub(crate) struct Spec {
    /// Where the person is sent to sign in.
    pub(crate) authorize_url: String,
    /// Where codes and refresh tokens are traded for access tokens.
    pub(crate) token_url: String,
    /// Space-separated, as the authorization request wants it; empty for a
    /// custom provider whose scopes are not known.
    pub(crate) scope: Cow<'static, str>,
    /// Parameters the authorization request carries besides the standard ones.
    pub(crate) authorize_params: &'static [(&'static str, &'static str)],
    /// The host of the loopback redirect address the provider has on record
    /// for installed apps; the port is the listener's.
    pub(crate) redirect_host: &'static str,
    /// Whether token requests name the scope. Microsoft picks the resource an
    /// access token is for by it, and one refresh token serves several.
    pub(crate) token_scope: bool,
    /// What the `redirect_uri` of a refresh request is, for providers that
    /// insist on one (Yahoo: `oob`, there being no browser on a refresh).
    pub(crate) refresh_redirect: Option<&'static str>,
    /// The scopes a grant must carry for the app's features, as the provider
    /// spells them in a token answer. A grant that lacks one (made before
    /// the scope was needed, or trimmed by the person) needs a new sign-in.
    /// Empty where the provider refuses such a grant itself (Microsoft) or
    /// does not list scopes.
    pub(crate) required_scopes: &'static [&'static str],
    /// Whether a sign-in names a device. Yandex revokes only the tokens
    /// issued for one.
    pub(crate) device_tokens: bool,
    /// Where the address of the account that signed in comes from.
    pub(crate) identity: Identity,
    /// How a removed account's grant is given back; `None` where the
    /// provider has no endpoint for it.
    pub(crate) revocation: Option<Revocation>,
    /// How a client with a secret proves it at the token, device and
    /// revocation endpoints.
    pub(crate) client_auth: OAuthClientAuth,
}

impl Spec {
    /// The first of the required scopes that `granted` (the space-separated
    /// scopes of a token answer) lacks.
    pub(crate) fn missing_scope(&self, granted: &str) -> Option<&'static str> {
        self.required_scopes
            .iter()
            .copied()
            .find(|required| !granted.split_whitespace().any(|scope| scope == *required))
    }
}

/// The provider's name for messages: for a custom one, its issuer, else the
/// address of its token endpoint.
pub(crate) fn name(provider: &OAuthProvider) -> Cow<'static, str> {
    Cow::Borrowed(match provider {
        OAuthProvider::Google => "Google",
        OAuthProvider::Microsoft => "Microsoft",
        OAuthProvider::Yahoo => "Yahoo",
        OAuthProvider::Aol => "AOL",
        OAuthProvider::Yandex => "Yandex",
        OAuthProvider::Fastmail => "Fastmail",
        OAuthProvider::Custom(custom) => {
            return Cow::Owned(
                custom
                    .issuer
                    .as_deref()
                    .unwrap_or(&custom.token_endpoint)
                    .to_owned(),
            );
        }
    })
}

/// The registry entry for `provider` and `purpose`; `tenant` is the Microsoft
/// Entra tenant (`common`, `organizations`, `consumers`, an id or a domain).
pub(crate) fn spec(
    provider: &OAuthProvider,
    purpose: TokenPurpose,
    tenant: &str,
) -> Result<Spec, AuthError> {
    match (provider, purpose) {
        (OAuthProvider::Google, TokenPurpose::Mail) => Ok(google(GOOGLE_SCOPE, GOOGLE_REQUIRED)),
        (OAuthProvider::Google, TokenPurpose::GmailPubSub) => {
            Ok(google(GOOGLE_PUBSUB_SCOPE, GOOGLE_PUBSUB_REQUIRED))
        }
        (OAuthProvider::Microsoft, TokenPurpose::Mail) => {
            Ok(microsoft(tenant, MICROSOFT_MAIL_SCOPE))
        }
        (OAuthProvider::Microsoft, TokenPurpose::Graph) => {
            Ok(microsoft(tenant, MICROSOFT_GRAPH_SCOPE))
        }
        (OAuthProvider::Yahoo, TokenPurpose::Mail) => Ok(yahoo("api.login.yahoo.com")),
        (OAuthProvider::Aol, TokenPurpose::Mail) => Ok(yahoo("api.login.aol.com")),
        (OAuthProvider::Custom(custom), TokenPurpose::Mail) => custom_spec(provider, custom),
        (OAuthProvider::Yandex, TokenPurpose::Mail) => Ok(Spec {
            authorize_url: "https://oauth.yandex.com/authorize".to_owned(),
            token_url: "https://oauth.yandex.com/token".to_owned(),
            scope: Cow::Borrowed(YANDEX_SCOPE),
            authorize_params: &[],
            // Yandex matches the redirect address exactly, port included, so
            // the address of the loopback listener has to be the registered one.
            redirect_host: "127.0.0.1",
            token_scope: false,
            refresh_redirect: None,
            required_scopes: YANDEX_REQUIRED,
            device_tokens: true,
            identity: Identity::YandexInfo {
                url: "https://login.yandex.ru/info?format=json".to_owned(),
            },
            revocation: Some(Revocation {
                url: "https://oauth.yandex.com/revoke_token".to_owned(),
                request: Request::AccessToken,
            }),
            client_auth: OAuthClientAuth::Post,
        }),
        (OAuthProvider::Fastmail, TokenPurpose::Mail) => Ok(Spec {
            authorize_url: "https://api.fastmail.com/oauth/authorize".to_owned(),
            // One endpoint trades codes and refresh tokens alike.
            token_url: "https://api.fastmail.com/oauth/refresh".to_owned(),
            scope: Cow::Borrowed(FASTMAIL_SCOPE),
            authorize_params: &[],
            // A native client registers `http://localhost/`; any port and
            // any loopback address stand for it.
            redirect_host: "127.0.0.1",
            token_scope: false,
            refresh_redirect: None,
            required_scopes: FASTMAIL_REQUIRED,
            device_tokens: false,
            identity: Identity::JmapSession {
                url: "https://api.fastmail.com/jmap/session".to_owned(),
            },
            revocation: Some(Revocation {
                url: "https://api.fastmail.com/oauth/revoke".to_owned(),
                request: Request::Standard,
            }),
            client_auth: OAuthClientAuth::Post,
        }),
        (
            OAuthProvider::Google
            | OAuthProvider::Yahoo
            | OAuthProvider::Aol
            | OAuthProvider::Yandex
            | OAuthProvider::Fastmail
            | OAuthProvider::Custom(_),
            TokenPurpose::Graph,
        ) => Err(AuthError::new(
            AuthErrorKind::Invalid,
            format!("{} has no Microsoft Graph access", name(provider)),
        )),
        (
            OAuthProvider::Microsoft
            | OAuthProvider::Yahoo
            | OAuthProvider::Aol
            | OAuthProvider::Yandex
            | OAuthProvider::Fastmail
            | OAuthProvider::Custom(_),
            TokenPurpose::GmailPubSub,
        ) => Err(AuthError::new(
            AuthErrorKind::Invalid,
            format!("{} has no Gmail push access", name(provider)),
        )),
    }
}

fn google(scope: &'static str, required_scopes: &'static [&'static str]) -> Spec {
    Spec {
        authorize_url: "https://accounts.google.com/o/oauth2/v2/auth".to_owned(),
        token_url: "https://oauth2.googleapis.com/token".to_owned(),
        scope: Cow::Borrowed(scope),
        authorize_params: GOOGLE_AUTHORIZE_PARAMS,
        // Desktop clients accept any loopback address and port.
        redirect_host: "127.0.0.1",
        token_scope: false,
        refresh_redirect: None,
        required_scopes,
        device_tokens: false,
        identity: Identity::IdToken,
        revocation: Some(Revocation {
            url: "https://oauth2.googleapis.com/revoke".to_owned(),
            request: Request::Token,
        }),
        client_auth: OAuthClientAuth::Post,
    }
}

fn microsoft(tenant: &str, scope: &'static str) -> Spec {
    let tenant = encode(tenant);
    Spec {
        authorize_url: format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/authorize"),
        token_url: format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token"),
        scope: Cow::Borrowed(scope),
        authorize_params: &[],
        // Public clients register `http://localhost`, which Microsoft matches
        // whatever the port; the portal refuses `http://127.0.0.1`.
        redirect_host: "localhost",
        token_scope: true,
        refresh_redirect: None,
        // Entra answers a refresh that asks for a scope the grant never
        // consented to with `invalid_grant` or `interaction_required`.
        required_scopes: &[],
        device_tokens: false,
        identity: Identity::IdToken,
        // Entra has no endpoint to revoke the refresh token of a public
        // client: the grant lives until the person removes the app.
        revocation: None,
        client_auth: OAuthClientAuth::Post,
    }
}

/// Yahoo and AOL: one identity service answering at two hosts.
fn yahoo(host: &str) -> Spec {
    Spec {
        authorize_url: format!("https://{host}/oauth2/request_auth"),
        token_url: format!("https://{host}/oauth2/get_token"),
        scope: Cow::Borrowed(YAHOO_SCOPE),
        authorize_params: &[],
        redirect_host: "localhost",
        token_scope: false,
        refresh_redirect: Some("oob"),
        required_scopes: &[],
        device_tokens: false,
        identity: Identity::IdToken,
        revocation: Some(Revocation {
            url: format!("https://{host}/oauth2/revoke"),
            request: Request::Standard,
        }),
        client_auth: OAuthClientAuth::Post,
    }
}

/// A custom provider: its own endpoints and scopes, the authorization code
/// flow with PKCE, and a loopback redirect on `127.0.0.1` (RFC 8252 section
/// 7.3). A refresh token is not tied to a scope, so a refresh names none; the
/// address that signed in comes from the identity token, else from the
/// user information endpoint.
fn custom_spec(provider: &OAuthProvider, custom: &CustomOAuth) -> Result<Spec, AuthError> {
    let not_configured = |message: String| AuthError::new(AuthErrorKind::NotConfigured, message);
    let https = |url: &str, what: &str| {
        if is_https_endpoint(url) {
            Ok(url.to_owned())
        } else {
            Err(not_configured(format!(
                "the {what} of {} is not an https address",
                name(provider)
            )))
        }
    };
    let optional = |url: &Option<String>, what: &str| {
        url.as_deref()
            .filter(|url| !url.is_empty())
            .map(|url| https(url, what))
            .transpose()
    };
    if custom.scopes.iter().any(|scope| {
        scope.is_empty()
            || scope
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control())
    }) {
        return Err(not_configured(format!(
            "a scope of {} is empty or has a space in it",
            name(provider)
        )));
    }
    Ok(Spec {
        authorize_url: https(&custom.authorization_endpoint, "authorization endpoint")?,
        token_url: https(&custom.token_endpoint, "token endpoint")?,
        scope: Cow::Owned(custom.scopes.join(" ")),
        authorize_params: &[],
        redirect_host: "127.0.0.1",
        token_scope: false,
        refresh_redirect: None,
        required_scopes: &[],
        device_tokens: false,
        identity: match optional(&custom.userinfo_endpoint, "user information endpoint")? {
            Some(url) => Identity::UserInfo { url },
            None => Identity::IdToken,
        },
        revocation: optional(&custom.revocation_endpoint, "revocation endpoint")?.map(|url| {
            Revocation {
                url,
                request: Request::Standard,
            }
        }),
        client_auth: custom.client_auth,
    })
}

/// The device authorization endpoint (RFC 8628) of `provider`, when it
/// offers the grant for mail. Google does not: its device flow admits a
/// short list of scopes, none of them Gmail's.
pub(crate) fn device_url(provider: &OAuthProvider, tenant: &str) -> Option<String> {
    match provider {
        OAuthProvider::Microsoft => Some(format!(
            "https://login.microsoftonline.com/{}/oauth2/v2.0/devicecode",
            encode(tenant)
        )),
        // The endpoint the server's metadata names, when it does.
        OAuthProvider::Custom(custom) => custom
            .device_authorization_endpoint
            .clone()
            .filter(|url| !url.is_empty()),
        _ => None,
    }
}
