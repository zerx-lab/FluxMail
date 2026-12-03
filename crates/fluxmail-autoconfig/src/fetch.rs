use std::time::Duration;

use fluxmail_net::Network;
use ureq::{Agent, Error, RequestBuilder, ResponseExt};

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

/// One HTTP request: a GET, or a POST when it has a body. The URL is HTTPS,
/// except for a plain `http://` GET, which never follows a redirect: it
/// only reads where the server points.
pub(crate) struct Request<'a> {
    pub(crate) url: &'a str,
    /// The `Accept` header, when the server needs one to answer in JSON.
    pub(crate) accept: Option<&'a str>,
    /// Follow redirects. When off, a redirect comes back as the response.
    pub(crate) follow_redirects: bool,
    /// What a POST sends.
    pub(crate) body: Option<Body<'a>>,
}

/// The body of a POST.
#[derive(Clone, Copy)]
pub(crate) struct Body<'a> {
    pub(crate) content_type: &'a str,
    pub(crate) text: &'a str,
}

impl<'a> Request<'a> {
    /// A plain GET that follows redirects.
    pub(crate) fn get(url: &'a str) -> Self {
        Self {
            url,
            accept: None,
            follow_redirects: true,
            body: None,
        }
    }

    /// A POST of `body` that follows no redirect: where one leads is the
    /// caller's decision.
    pub(crate) fn post(url: &'a str, body: Body<'a>) -> Self {
        Self {
            url,
            accept: None,
            follow_redirects: false,
            body: Some(body),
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
    /// The `Location` header as sent: where a redirect that was not
    /// followed points.
    pub(crate) location: Option<String>,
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

/// HTTPS over `ureq`, whose connections run through the shared [`Network`]:
/// the proxy, the trusted certificate authorities and the pins.
pub(crate) struct Https {
    agent: Agent,
}

impl Https {
    /// `timeout` bounds each request as a whole, redirects included.
    pub(crate) fn new(network: &Network, timeout: Duration) -> Self {
        let config = Agent::config_builder()
            .timeout_global(Some(timeout))
            // A document fetched over a downgraded redirect could be forged
            // by anyone on the path, and it decides where a password goes.
            .https_only(true)
            .max_redirects(MAX_REDIRECTS)
            .http_status_as_error(false);
        Self {
            agent: fluxmail_net::http::agent(network, None, config),
        }
    }
}

/// Applies what `request` asks of the builder: the `Accept` header, and
/// the redirect and scheme rules. A plain `http://` request is allowed
/// through the agent's HTTPS-only rule, and so never follows a redirect.
fn prepare<B>(mut builder: RequestBuilder<B>, request: &Request<'_>) -> RequestBuilder<B> {
    if let Some(accept) = request.accept {
        builder = builder.header("Accept", accept);
    }
    let plain = request.url.starts_with("http://");
    if plain || !request.follow_redirects {
        let mut config = builder
            .config()
            .max_redirects(0)
            .max_redirects_will_error(false);
        if plain {
            config = config.https_only(false);
        }
        builder = config.build();
    }
    builder
}

impl Fetch for Https {
    fn send(&self, request: &Request<'_>) -> Result<Option<Response>, Unreachable> {
        let called = match request.body {
            Some(body) => prepare(
                self.agent
                    .post(request.url)
                    .header("Content-Type", body.content_type),
                request,
            )
            .send(body.text),
            None => prepare(self.agent.get(request.url), request).call(),
        };
        let mut response = match called {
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
        let location = response
            .headers()
            .get("location")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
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
            location,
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
