use std::time::Duration;

use ureq::{Agent, Error, ResponseExt};

/// The largest document read; real autoconfig files and JSON answers are a
/// few KiB.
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

/// One HTTPS GET.
pub(crate) struct Request<'a> {
    pub(crate) url: &'a str,
    /// The `Accept` header, when the server needs one to answer in JSON.
    pub(crate) accept: Option<&'a str>,
    /// Follow redirects. When off, a redirect comes back as the response.
    pub(crate) follow_redirects: bool,
}

impl<'a> Request<'a> {
    /// A plain GET that follows redirects.
    pub(crate) fn get(url: &'a str) -> Self {
        Self {
            url,
            accept: None,
            follow_redirects: true,
        }
    }
}

/// What a server answered.
pub(crate) struct Response {
    pub(crate) status: u16,
    /// Where the answer came from, after any redirects.
    pub(crate) url: String,
    /// The `WWW-Authenticate` challenges, joined.
    pub(crate) authenticate: Option<String>,
    /// The body of a success response: `None` for other statuses, a body
    /// over the size cap, or one that is not UTF-8.
    pub(crate) body: Option<String>,
}

/// Downloads documents for discovery.
pub(crate) trait Fetch: Send + Sync {
    /// The server's answer. `Ok(None)` when it answered but not in a way
    /// that can be used: a refused or endless redirect, a malformed
    /// response.
    fn send(&self, request: &Request<'_>) -> Result<Option<Response>, Unreachable>;
}

/// The body of a success response to a plain GET of `url`. `Ok(None)` when
/// the server answered without one.
pub(crate) fn document(fetch: &dyn Fetch, url: &str) -> Result<Option<String>, Unreachable> {
    let response = fetch.send(&Request::get(url))?;
    Ok(response
        .filter(|response| (200..300).contains(&response.status))
        .and_then(|response| response.body))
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
    fn send(&self, request: &Request<'_>) -> Result<Option<Response>, Unreachable> {
        let mut builder = self.agent.get(request.url);
        if let Some(accept) = request.accept {
            builder = builder.header("Accept", accept);
        }
        if !request.follow_redirects {
            builder = builder
                .config()
                .max_redirects(0)
                .max_redirects_will_error(false)
                .build();
        }
        let mut response = match builder.call() {
            Ok(response) => response,
            Err(error) => return answered_nothing(request.url, &error),
        };
        let status = response.status().as_u16();
        let url = response.get_uri().to_string();
        let challenges: Vec<&str> = response
            .headers()
            .get_all("www-authenticate")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .collect();
        let authenticate = (!challenges.is_empty()).then(|| challenges.join(", "));
        let body = if response.status().is_success() {
            match response
                .body_mut()
                .with_config()
                .limit(MAX_BODY)
                .read_to_vec()
            {
                Ok(bytes) => String::from_utf8(bytes).ok(),
                Err(error) => match answered_nothing::<()>(request.url, &error) {
                    Ok(_) => None,
                    Err(failure) => return Err(failure),
                },
            }
        } else {
            None
        };
        Ok(Some(Response {
            status,
            url,
            authenticate,
            body,
        }))
    }
}

/// Maps a failed request: `Ok(None)` when the server did answer but its
/// answer cannot be used, `Err` when the exchange itself failed.
fn answered_nothing<T>(url: &str, error: &Error) -> Result<Option<T>, Unreachable> {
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
