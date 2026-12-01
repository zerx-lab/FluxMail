use std::time::Duration;

use crate::{Connector, Discovery, Secrets, Storage};

/// What an [`Engine`](crate::Engine) is built from: the host chooses each.
pub struct Services {
    pub storage: Box<dyn Storage>,
    pub secrets: Box<dyn Secrets>,
    pub connector: Box<dyn Connector>,
    pub discovery: Box<dyn Discovery>,
}

/// How an [`Engine`](crate::Engine) syncs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineOptions {
    /// The pause between an account's syncs, and before retrying a failed
    /// one.
    pub poll_interval: Duration,
    /// How many of a mailbox's newest messages the first sync fetches, and
    /// how far back later syncs follow flags and deletions.
    pub sync_window: u32,
    /// The longest a body fetch waits for its account's sync worker.
    pub fetch_timeout: Duration,
    /// Whether an account whose server offers IDLE keeps a second
    /// connection waiting on its inbox, syncing it as soon as mail arrives.
    pub idle: bool,
    /// How long one IDLE wait lasts before it is renewed; servers drop idle
    /// connections after 30 minutes.
    pub idle_timeout: Duration,
    /// On servers without CONDSTORE a mailbox whose status did not change is
    /// skipped, which misses flags changed elsewhere other than `\Seen`:
    /// every this many rounds, such mailboxes have their flags compared
    /// anyway.
    pub flag_check_rounds: u32,
}

impl Default for EngineOptions {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_secs(120),
            sync_window: 200,
            fetch_timeout: Duration::from_secs(60),
            idle: true,
            idle_timeout: Duration::from_secs(600),
            flag_check_rounds: 15,
        }
    }
}
