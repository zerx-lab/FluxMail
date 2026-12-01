use std::fmt;

/// What a connector logs in with: the login name and the secret that proves
/// it. Borrowed from the engine's secret store for the length of one call.
#[derive(Clone, Copy)]
pub struct Login<'a> {
    pub username: &'a str,
    pub credential: Credential<'a>,
}

/// The secret half of a [`Login`].
#[derive(Clone, Copy)]
pub enum Credential<'a> {
    /// A password or app password (SASL PLAIN / LOGIN, HTTP Basic).
    Password(&'a str),
    /// An OAuth 2.0 access token or a static API token (SASL XOAUTH2 /
    /// OAUTHBEARER, HTTP bearer).
    Bearer(&'a str),
}

// Neither type prints its secret: logs and panics must not leak it.
impl fmt::Debug for Login<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Login")
            .field("username", &self.username)
            .field("credential", &self.credential)
            .finish()
    }
}

impl fmt::Debug for Credential<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Password(_) => f.write_str("Password(<redacted>)"),
            Self::Bearer(_) => f.write_str("Bearer(<redacted>)"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_never_shows_the_secret() {
        let password = Login {
            username: "ada@example.com",
            credential: Credential::Password("hunter2"),
        };
        let bearer = Login {
            username: "ada@example.com",
            credential: Credential::Bearer("ya29.token"),
        };
        let shown = format!("{password:?} {bearer:?}");
        assert!(shown.contains("ada@example.com"));
        assert!(!shown.contains("hunter2"));
        assert!(!shown.contains("ya29.token"));
    }
}
