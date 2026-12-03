//! The session against a fake JMAP server (`fake.rs`) on loopback HTTP.

mod blobs;
mod connect;
mod contacts;
mod delta;
mod fake;
mod folders;
mod identities;
mod limits;
mod listing;
mod mutate;
mod push;
mod receipts;
mod replace;
mod rules;
mod scripts;
mod server;
mod sharing;
mod snippets;
mod submit;
mod vacation;
mod web_socket;

use fluxmail_engine::{Credential, Login, RemoteError, StoreConnector, StoreSession};

use crate::JmapConnector;
use fake::{Fake, Mail, USER};

fn login() -> Login<'static> {
    Login {
        username: USER,
        credential: Credential::Password("hunter2"),
    }
}

/// A signed-in session on `fake`.
fn connect(fake: &Fake) -> Box<dyn StoreSession> {
    JmapConnector::plain_http()
        .connect(&fake.session_url(), &login())
        .expect("sign in")
}

/// The error of a sign-in that must fail.
fn refused(endpoint: &str, login: &Login<'_>) -> RemoteError {
    JmapConnector::plain_http()
        .connect(endpoint, login)
        .err()
        .expect("sign-in should fail")
}

/// Adds `count` emails to the inbox, subjects `m1`, `m2`, …, each newer
/// than the one before; their ids, oldest first.
fn seed(fake: &Fake, count: usize) -> Vec<String> {
    fake.with(|model| {
        (1..=count)
            .map(|n| model.add_email(&["Inbox"], Mail::new(&format!("m{n}"))))
            .collect()
    })
}

fn inbox(fake: &Fake) -> String {
    fake.with(|model| model.mailbox("Inbox"))
}

fn subjects(items: &[fluxmail_engine::RemoteItem]) -> Vec<&str> {
    items.iter().map(|item| item.subject.as_str()).collect()
}
