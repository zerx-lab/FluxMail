//! A scripted network for the tests: answers by URL and records what was
//! asked.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::fetch::{Fetch, Request, Response, Unreachable};
use crate::template::percent_encode;

/// The DNS-over-HTTPS resolver the tests point discovery at.
pub(crate) const RESOLVER: &str = "https://dns.example.net/dns-query";

/// The resolver list of a lookup that has just the one.
pub(crate) const RESOLVERS: &[&str] = &[RESOLVER];

/// The URL asking the resolver for `kind` records at `name`.
pub(crate) fn doh(name: &str, kind: &str) -> String {
    doh_at(RESOLVER, name, kind)
}

/// The URL asking the resolver at `base` for `kind` records at `name`.
pub(crate) fn doh_at(base: &str, name: &str, kind: &str) -> String {
    format!("{base}?name={}&type={kind}", percent_encode(name))
}

/// What a scripted URL does when fetched.
#[derive(Clone)]
pub(crate) enum Reply {
    /// 200 with a body.
    Document(String),
    /// Any other answer.
    Status {
        status: u16,
        /// Where a redirect ended; the requested URL when `None`.
        url: Option<String>,
        authenticate: Option<String>,
        body: Option<String>,
    },
    /// A redirect that was not followed: `status` and its `Location`.
    Redirect { status: u16, location: String },
    /// Answered, but unusably.
    Nothing,
    /// The connection failed.
    Unreachable,
}

/// One request as the fetcher saw it.
#[derive(Clone, Debug)]
pub(crate) struct Asked {
    pub(crate) url: String,
    pub(crate) accept: Option<String>,
    pub(crate) follow_redirects: bool,
    /// The body of a POST.
    pub(crate) body: Option<String>,
}

/// Answers from a script and records every request, in order.
#[derive(Clone, Default)]
pub(crate) struct Script {
    replies: Arc<Mutex<HashMap<String, Reply>>>,
    asked: Arc<Mutex<Vec<Asked>>>,
}

impl Script {
    pub(crate) fn reply(self, url: &str, reply: Reply) -> Self {
        self.replies.lock().unwrap().insert(url.to_owned(), reply);
        self
    }

    /// Every URL asked, in order.
    pub(crate) fn asked(&self) -> Vec<String> {
        self.requests().into_iter().map(|asked| asked.url).collect()
    }

    pub(crate) fn requests(&self) -> Vec<Asked> {
        self.asked.lock().unwrap().clone()
    }
}

impl Fetch for Script {
    fn send(&self, request: &Request<'_>) -> Result<Option<Response>, Unreachable> {
        self.asked.lock().unwrap().push(Asked {
            url: request.url.to_owned(),
            accept: request.accept.map(str::to_owned),
            follow_redirects: request.follow_redirects,
            body: request.body.map(|body| body.text.to_owned()),
        });
        let reply = self.replies.lock().unwrap().get(request.url).cloned();
        match reply.unwrap_or(Reply::Unreachable) {
            Reply::Document(body) => Ok(Some(Response {
                status: 200,
                url: request.url.to_owned(),
                authenticate: None,
                location: None,
                body: Some(body),
            })),
            Reply::Status {
                status,
                url,
                authenticate,
                body,
            } => Ok(Some(Response {
                status,
                url: url.unwrap_or_else(|| request.url.to_owned()),
                authenticate,
                location: None,
                body,
            })),
            Reply::Redirect { status, location } => Ok(Some(Response {
                status,
                url: request.url.to_owned(),
                authenticate: None,
                location: Some(location),
                body: None,
            })),
            Reply::Nothing => Ok(None),
            Reply::Unreachable => Err(Unreachable {
                url: request.url.to_owned(),
                reason: "connection refused".to_owned(),
            }),
        }
    }
}
