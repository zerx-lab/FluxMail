//! What each provider needs: endpoints, scopes and its quirks.
//!
//! Sources: Google's OAuth 2.0 for desktop apps guide, Microsoft identity
//! platform v2.0 (authorization code flow, redirect URI restrictions),
//! Yahoo's OAuth 2.0 guide and its IMAP/SMTP OAuth documentation; the
//! client ids and scopes Thunderbird for Android ships agree.

use fluxmail_engine::{AuthError, AuthErrorKind, TokenPurpose};
use fluxmail_proto::OAuthProvider;

use crate::redirect::encode;

/// Full mail access for Gmail and Google Workspace. Gmail's API requires
/// this scope for permanent deletion. It also covers IMAP, POP and SMTP.
/// The identity token names the account that granted access.
const GOOGLE_SCOPE: &str = "https://mail.google.com/ openid email";

/// Outlook IMAP, POP and SMTP AUTH. All three belong to one resource, so a
/// single access token serves them.
const MICROSOFT_MAIL_SCOPE: &str = "https://outlook.office.com/IMAP.AccessAsUser.All \
     https://outlook.office.com/POP.AccessAsUser.All \
     https://outlook.office.com/SMTP.Send offline_access openid email";

/// Microsoft Graph mail. Another resource, so another access token.
const MICROSOFT_GRAPH_SCOPE: &str = "https://graph.microsoft.com/Mail.ReadWrite \
     https://graph.microsoft.com/Mail.Send \
     https://graph.microsoft.com/MailboxSettings.Read offline_access openid email";

/// Yahoo and AOL mail (`mail-w` covers IMAP and SMTP; Yahoo must approve the
/// app for it) and the identity token with the account's address, which
/// needs the app's OpenID Connect email permission.
const YAHOO_SCOPE: &str = "mail-w openid email";

/// Asks Google for a refresh token on every sign-in, not only the first one
/// the account ever made.
const GOOGLE_AUTHORIZE_PARAMS: &[(&str, &str)] =
    &[("access_type", "offline"), ("prompt", "consent")];

/// How to talk to one provider for one purpose.
pub(crate) struct Spec {
    /// Where the person is sent to sign in.
    pub(crate) authorize_url: String,
    /// Where codes and refresh tokens are traded for access tokens.
    pub(crate) token_url: String,
    /// Space-separated, as the authorization request wants it.
    pub(crate) scope: &'static str,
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
}

/// The provider's name for messages.
pub(crate) fn name(provider: OAuthProvider) -> &'static str {
    match provider {
        OAuthProvider::Google => "Google",
        OAuthProvider::Microsoft => "Microsoft",
        OAuthProvider::Yahoo => "Yahoo",
    }
}

/// The registry entry for `provider` and `purpose`; `tenant` is the Microsoft
/// Entra tenant (`common`, `organizations`, `consumers`, an id or a domain).
pub(crate) fn spec(
    provider: OAuthProvider,
    purpose: TokenPurpose,
    tenant: &str,
) -> Result<Spec, AuthError> {
    match (provider, purpose) {
        (OAuthProvider::Google, TokenPurpose::Mail) => Ok(Spec {
            authorize_url: "https://accounts.google.com/o/oauth2/v2/auth".to_owned(),
            token_url: "https://oauth2.googleapis.com/token".to_owned(),
            scope: GOOGLE_SCOPE,
            authorize_params: GOOGLE_AUTHORIZE_PARAMS,
            // Desktop clients accept any loopback address and port.
            redirect_host: "127.0.0.1",
            token_scope: false,
            refresh_redirect: None,
        }),
        (OAuthProvider::Microsoft, TokenPurpose::Mail) => {
            Ok(microsoft(tenant, MICROSOFT_MAIL_SCOPE))
        }
        (OAuthProvider::Microsoft, TokenPurpose::Graph) => {
            Ok(microsoft(tenant, MICROSOFT_GRAPH_SCOPE))
        }
        (OAuthProvider::Yahoo, TokenPurpose::Mail) => Ok(Spec {
            authorize_url: "https://api.login.yahoo.com/oauth2/request_auth".to_owned(),
            token_url: "https://api.login.yahoo.com/oauth2/get_token".to_owned(),
            scope: YAHOO_SCOPE,
            authorize_params: &[],
            redirect_host: "localhost",
            token_scope: false,
            refresh_redirect: Some("oob"),
        }),
        (OAuthProvider::Google | OAuthProvider::Yahoo, TokenPurpose::Graph) => Err(AuthError::new(
            AuthErrorKind::Invalid,
            format!("{} has no Microsoft Graph access", name(provider)),
        )),
    }
}

fn microsoft(tenant: &str, scope: &'static str) -> Spec {
    let tenant = encode(tenant);
    Spec {
        authorize_url: format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/authorize"),
        token_url: format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token"),
        scope,
        authorize_params: &[],
        // Public clients register `http://localhost`, which Microsoft matches
        // whatever the port; the portal refuses `http://127.0.0.1`.
        redirect_host: "localhost",
        token_scope: true,
        refresh_redirect: None,
    }
}
