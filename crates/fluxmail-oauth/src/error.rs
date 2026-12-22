//! Turning what a provider says into an [`AuthError`].

use fluxmail_engine::{AuthError, AuthErrorKind};

/// What an OAuth 2.0 `error` code (RFC 6749 sections 4.1.2.1 and 5.2, plus the
/// codes the providers add) means for the account.
pub(crate) fn kind_of(code: &str) -> AuthErrorKind {
    match code {
        // Only a device code expires before its sign-in (RFC 8628 section 3.5).
        "expired_token" => AuthErrorKind::Expired,
        // The person said no (`authorization_declined` is Microsoft's word
        // for it), or the provider wants them to sign in again.
        "access_denied"
        | "authorization_declined"
        | "invalid_grant"
        | "interaction_required"
        | "consent_required"
        | "login_required"
        | "account_selection_required" => AuthErrorKind::Denied,
        // The app's own registration is wrong.
        "invalid_client" | "unauthorized_client" | "redirect_uri_mismatch" => {
            AuthErrorKind::NotConfigured
        }
        "server_error" | "temporarily_unavailable" => AuthErrorKind::Unreachable,
        _ => AuthErrorKind::Invalid,
    }
}

/// The error for an `error` code and its optional description. Providers
/// append trace ids and timestamps on further lines; the first line says it.
pub(crate) fn from_code(code: &str, description: Option<&str>) -> AuthError {
    let message = match description.and_then(|text| text.lines().next()) {
        Some(line) if !line.trim().is_empty() => format!("{code}: {}", line.trim()),
        _ => code.to_owned(),
    };
    AuthError::new(kind_of(code), message)
}

/// A malformed message or answer.
pub(crate) fn invalid(message: impl Into<String>) -> AuthError {
    AuthError::new(AuthErrorKind::Invalid, message)
}

/// Prefixes the provider's name, so a log line says whose answer it is.
pub(crate) fn from_provider(name: &str, error: AuthError) -> AuthError {
    AuthError {
        message: format!("{name}: {}", error.message),
        ..error
    }
}
