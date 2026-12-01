use std::time::Duration;

use ureq::{Agent, Error};

/// The largest document read; real autoconfig files are a few KiB.
const MAX_BODY: u64 = 1024 * 1024;

/// How many redirects one lookup follows.
const MAX_REDIRECTS: u32 = 3;

/// Where one lookup went wrong: the server could not be reached or the
/// exchange broke (DNS, connect, TLS, timeout), as opposed to it answering
/// that it has nothing.
#[derive(Debug, thiserror::Error)]
#[error("{url}: {reason}")]
pub(crate) struct Unreachable {
    pub(crate) url: String,
    pub(crate) reason: String,
}

/// Downloads documents for discovery.
pub(crate) trait Fetch: Send + Sync {
    /// The body of `url`. `Ok(None)` when the server answered but gave no
    /// usable document: a non-success status, a body over the size cap or not
    /// UTF-8, a refused redirect.
    fn get(&self, url: &str) -> Result<Option<String>, Unreachable>;
}

/// HTTPS over `ureq`, on rustls with the bundled web PKI roots.
pub(crate) struct Https {
    agent: Agent,
}

impl Https {
    /// `timeout` bounds each request as a whole, redirects included.
    pub(crate) fn new(timeout: Duration) -> Self {
        let config = Agent::config_builder()
            .timeout_global(Some(timeout))
            // A document fetched over a downgraded redirect could be forged
            // by anyone on the path, and it decides where a password goes.
            .https_only(true)
            .max_redirects(MAX_REDIRECTS)
            .http_status_as_error(false)
            .build();
        Self {
            agent: Agent::new_with_config(config),
        }
    }
}

impl Fetch for Https {
    fn get(&self, url: &str) -> Result<Option<String>, Unreachable> {
        let mut response = match self.agent.get(url).call() {
            Ok(response) => response,
            Err(error) => return answered_nothing(url, &error),
        };
        if !response.status().is_success() {
            return Ok(None);
        }
        match response
            .body_mut()
            .with_config()
            .limit(MAX_BODY)
            .read_to_vec()
        {
            Ok(bytes) => Ok(String::from_utf8(bytes).ok()),
            Err(error) => answered_nothing(url, &error),
        }
    }
}

/// Maps a failed request: `Ok(None)` when the server did answer but its
/// answer cannot be used, `Err` when the exchange itself failed.
fn answered_nothing(url: &str, error: &Error) -> Result<Option<String>, Unreachable> {
    match error {
        Error::BodyExceedsLimit(_)
        | Error::TooManyRedirects
        | Error::RedirectFailed
        | Error::RequireHttpsOnly(_)
        | Error::BadUri(_)
        | Error::Http(_)
        | Error::Protocol(_) => Ok(None),
        _ => Err(Unreachable {
            url: url.to_owned(),
            reason: error.to_string(),
        }),
    }
}
