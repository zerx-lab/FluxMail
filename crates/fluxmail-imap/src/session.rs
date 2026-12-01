//! A logged-in IMAP connection as the engine's [`MailSession`].

use std::ops::RangeInclusive;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::Duration;

use fluxmail_engine::{
    IdleOutcome, Interrupt, MailSession, MailboxStatus, RemoteError, RemoteErrorKind,
    RemoteMailbox, RemoteMessage, SelectedMailbox, SessionFeatures, Uid,
};
use fluxmail_proto::MessageFlags;
use imap::extensions::idle::WaitOutcome;
use imap::types::UnsolicitedResponse;

use crate::error::{from_imap, no_connection, protocol};
use crate::login::{Extensions, has_capability};
use crate::transport::{Link, Wire};
use crate::{mailbox, message, store};

type Imap = imap::Session<Wire>;

/// Sent after login to servers that advertise `ID` (RFC 2971). NetEase's
/// (163, 126, yeah) answer `SELECT` with "Unsafe Login" until the client
/// has said who it is.
const IDENTIFY: &str = concat!(
    "ID (\"name\" \"FluxMail\" \"version\" \"",
    env!("CARGO_PKG_VERSION"),
    "\")"
);

/// The longest an IDLE lasts. RFC 2177 has clients end it and start again
/// at least every 29 minutes: a server may drop one that stays silent
/// longer. An engine that asks for more gets this.
const MAX_IDLE: Duration = Duration::from_secs(29 * 60);

/// Sockets refuse a read timeout of zero.
const MIN_IDLE: Duration = Duration::from_millis(1);

/// A session the engine drives. Every method is a few commands; none
/// retries, and one that returns [`RemoteErrorKind::Unreachable`] means the
/// connection is gone.
pub(crate) struct ImapSession {
    imap: Imap,
    link: Arc<Link>,
    extensions: Extensions,
    /// The mailbox the server has selected for this connection. `None`
    /// before the first select and after any failure: the server may then
    /// have none selected either.
    selected: Option<Selected>,
}

/// What the session knows of its selected mailbox.
struct Selected {
    /// The name as the server lists it.
    remote: String,
    /// The UIDVALIDITY that `SELECT` reported for it.
    uid_validity: u32,
    /// Messages in it, which anchors "the newest N". Starts as the count
    /// `SELECT` reported and follows the `EXISTS` and `EXPUNGE` answers
    /// that arrive with later commands; `None` when an answer that may have
    /// changed it was not read (the end of an IDLE).
    exists: Option<u32>,
}

impl ImapSession {
    pub(crate) fn new(imap: Imap, link: Arc<Link>) -> Self {
        Self {
            imap,
            link,
            extensions: Extensions::default(),
            selected: None,
        }
    }

    /// Learns what the server offers, then tells it who the client is when
    /// it asks to know. A server that refuses is not an error: only a lost
    /// connection is.
    pub(crate) fn introduce(&mut self) -> Result<(), RemoteError> {
        let capabilities = self.run(|imap| imap.capabilities())?;
        self.extensions = Extensions::of(&capabilities);
        if !has_capability(&capabilities, "ID") {
            return Ok(());
        }
        match self.run(|imap| imap.run_command_and_check_ok(IDENTIFY)) {
            Err(error) if error.kind == RemoteErrorKind::Protocol => Ok(()),
            outcome => outcome,
        }
    }

    /// Fails at once once another thread has interrupted the session.
    fn check_open(&self) -> Result<(), RemoteError> {
        if self.link.interrupted() {
            return Err(interrupted());
        }
        Ok(())
    }

    /// Runs `command` on the connection and maps its failure; a failure
    /// also forgets the selected mailbox.
    ///
    /// The `imap` crate panics on a few answers it does not expect (the
    /// first line of an IDLE that is not a continuation, for one). A server
    /// must not be able to kill the sync thread, so a panic ends the
    /// session like a lost connection instead.
    fn run<R>(
        &mut self,
        command: impl FnOnce(&mut Imap) -> imap::Result<R>,
    ) -> Result<R, RemoteError> {
        self.check_open()?;
        let outcome = catch_unwind(AssertUnwindSafe(|| command(&mut self.imap)));
        self.absorb_unsolicited();
        let outcome = match outcome {
            Ok(result) => result.map_err(from_imap),
            Err(_) => {
                // The client's state is unknown; the connection is not worth
                // a LOGOUT.
                self.link.fail();
                Err(no_connection(
                    "the IMAP client failed on an answer from the server",
                ))
            }
        };
        outcome.map_err(|error| {
            self.selected = None;
            if self.link.interrupted() {
                interrupted()
            } else {
                error
            }
        })
    }

    /// Sends one raw command and returns the untagged answers that came
    /// before its tagged completion.
    fn command(&mut self, line: &str) -> Result<Vec<u8>, RemoteError> {
        self.run(|imap| imap.run_command_and_read_response(line))
    }

    /// Unsolicited answers (new mail, expunges) tell the sync nothing it
    /// does not read again itself, so they are dropped, except for the
    /// size of the selected mailbox, which `fetch_newest` counts from.
    fn absorb_unsolicited(&mut self) {
        for response in self.imap.take_all_unsolicited() {
            let Some(selected) = &mut self.selected else {
                continue;
            };
            match response {
                UnsolicitedResponse::Exists(count) => selected.exists = Some(count),
                UnsolicitedResponse::Expunge(_) => {
                    selected.exists = selected.exists.map(|count| count.saturating_sub(1));
                }
                _ => {}
            }
        }
    }

    /// Messages in the selected mailbox, asking the server again when
    /// an answer that changed the count went unread.
    fn exists(&mut self) -> Result<u32, RemoteError> {
        match &self.selected {
            None => Err(protocol("no mailbox is selected")),
            Some(Selected {
                exists: Some(exists),
                ..
            }) => Ok(*exists),
            Some(Selected {
                remote,
                exists: None,
                ..
            }) => {
                let remote = remote.clone();
                Ok(self.select(&remote)?.exists)
            }
        }
    }
}

fn interrupted() -> RemoteError {
    no_connection("the session was interrupted")
}

impl MailSession for ImapSession {
    fn features(&self) -> SessionFeatures {
        SessionFeatures {
            condstore: self.extensions.condstore,
            idle: self.extensions.idle,
        }
    }

    fn list(&mut self) -> Result<Vec<RemoteMailbox>, RemoteError> {
        let command = mailbox::list_command(self.extensions);
        let answer = self.command(&command)?;
        mailbox::parse_list(&answer)
    }

    fn status(&mut self, remote: &str) -> Result<MailboxStatus, RemoteError> {
        let command = mailbox::status_command(remote, self.extensions)?;
        let answer = self.command(&command)?;
        mailbox::parse_status(&answer)
    }

    fn select(&mut self, remote: &str) -> Result<SelectedMailbox, RemoteError> {
        self.selected = None;
        let command = mailbox::select_command(remote, self.extensions)?;
        let answer = self.command(&command)?;
        let mailbox = mailbox::parse_select(&answer)?;
        self.selected = Some(Selected {
            remote: remote.to_owned(),
            uid_validity: mailbox.uid_validity,
            exists: Some(mailbox.exists),
        });
        Ok(mailbox)
    }

    fn enter(&mut self, remote: &str) -> Result<u32, RemoteError> {
        self.check_open()?;
        if let Some(selected) = self
            .selected
            .as_ref()
            .filter(|selected| selected.remote == remote)
        {
            return Ok(selected.uid_validity);
        }
        self.select(remote).map(|mailbox| mailbox.uid_validity)
    }

    fn fetch_newest(&mut self, count: u32) -> Result<Vec<RemoteMessage>, RemoteError> {
        self.check_open()?;
        let exists = self.exists()?;
        if count == 0 || exists == 0 {
            return Ok(Vec::new());
        }
        // Sequence numbers run 1..=exists in uid order; `*` also reaches
        // messages that arrived since the select.
        let first = exists.saturating_sub(count) + 1;
        self.run(|imap| {
            let fetches = imap.fetch(format!("{first}:*"), message::ENVELOPE_ITEMS)?;
            Ok(message::envelopes(&fetches, Uid::MIN))
        })
    }

    fn fetch_from(&mut self, from: Uid) -> Result<Vec<RemoteMessage>, RemoteError> {
        self.run(|imap| {
            let fetches = imap.uid_fetch(format!("{from}:*"), message::ENVELOPE_ITEMS)?;
            Ok(message::envelopes(&fetches, from))
        })
    }

    fn fetch_flags(
        &mut self,
        uids: RangeInclusive<Uid>,
        changed_since: Option<u64>,
    ) -> Result<Vec<(Uid, MessageFlags)>, RemoteError> {
        if uids.is_empty() {
            return Ok(Vec::new());
        }
        let set = format!("{}:{}", uids.start(), uids.end());
        let query = match changed_since {
            Some(mod_seq) => format!("(UID FLAGS) (CHANGEDSINCE {mod_seq})"),
            None => String::from("(UID FLAGS)"),
        };
        self.run(|imap| {
            let fetches = imap.uid_fetch(set, query)?;
            Ok(message::flag_states(&fetches, &uids))
        })
    }

    fn search_uids(&mut self, uids: RangeInclusive<Uid>) -> Result<Vec<Uid>, RemoteError> {
        // `lo:hi` with `lo` above `hi` means the same as the other way round
        // in IMAP, which an empty range does not.
        if uids.is_empty() {
            return Ok(Vec::new());
        }
        let query = format!("UID {}:{}", uids.start(), uids.end());
        self.run(|imap| {
            let mut found: Vec<Uid> = imap.uid_search(query)?.into_iter().collect();
            found.sort_unstable();
            Ok(found)
        })
    }

    fn fetch_raw(&mut self, uid: Uid) -> Result<Option<Vec<u8>>, RemoteError> {
        self.run(|imap| {
            let fetches = imap.uid_fetch(uid.to_string(), "BODY.PEEK[]")?;
            Ok(message::raw(&fetches, uid))
        })
    }

    fn store_flags(&mut self, changes: &[(Uid, MessageFlags)]) -> Result<(), RemoteError> {
        for (set, change) in store::commands(changes) {
            self.run(|imap| imap.uid_store(set, change).map(drop))?;
        }
        Ok(())
    }

    fn idle(&mut self, timeout: Duration) -> Result<IdleOutcome, RemoteError> {
        self.check_open()?;
        if !self.extensions.idle {
            return Err(protocol("the server does not offer IDLE"));
        }
        if self.selected.is_none() {
            return Err(protocol("no mailbox is selected"));
        }
        let timeout = timeout.clamp(MIN_IDLE, MAX_IDLE);
        let mut hung_up = false;
        // The handle ends the IDLE when it is dropped at the end of the
        // closure: `DONE`, then the tagged answer, so the next command
        // starts on a clean connection.
        let waited = self
            .run(|imap| {
                let mut idle = imap.idle();
                // The `Wire` enforces `timeout` across servers' keepalive lines;
                // the handle must not restart the IDLE by itself.
                idle.keepalive(false).timeout(timeout);
                idle.wait_while(|response| match response {
                    UnsolicitedResponse::Exists(_)
                    | UnsolicitedResponse::Expunge(_)
                    | UnsolicitedResponse::Fetch { .. }
                    | UnsolicitedResponse::Vanished { .. } => false,
                    UnsolicitedResponse::Bye { .. } => {
                        hung_up = true;
                        false
                    }
                    _ => true,
                })
            })
            .map_err(|error| match error.kind {
                RemoteErrorKind::Unreachable => error,
                // A refused IDLE leaves the client half way through ending a
                // command the server never took: the connection is not worth
                // saving.
                _ => no_connection(format!("IDLE failed: {}", error.message)),
            })?;
        // The handle swallows what goes wrong while it ends the IDLE; the
        // stream saw it.
        if hung_up || self.link.failed() {
            self.selected = None;
            return Err(no_connection("the connection ended while waiting for mail"));
        }
        match waited {
            WaitOutcome::MailboxChanged => {
                // Whatever the server sent while the IDLE ended went unread.
                if let Some(selected) = &mut self.selected {
                    selected.exists = None;
                }
                Ok(IdleOutcome::Changed)
            }
            WaitOutcome::TimedOut => Ok(IdleOutcome::TimedOut),
        }
    }

    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        let link: Arc<dyn Interrupt> = Arc::<Link>::clone(&self.link);
        Some(link)
    }

    fn logout(&mut self) {
        // A link that already failed has nothing to say goodbye to: LOGOUT
        // would only wait out another read timeout.
        if !self.link.interrupted() && !self.link.failed() {
            drop(self.imap.logout());
        }
    }
}
