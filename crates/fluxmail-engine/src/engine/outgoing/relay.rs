//! The SMTP session of one outbox drain: opened for the first message, kept
//! for the ones that follow, and ended with the drain.
//!
//! A message with more recipients than the server takes in one transaction
//! (`LIMITS`, RFC 9422) goes in several, and a session that has used up its
//! `MAILMAX` is replaced by a new one.

use fluxmail_proto::{Account, Endpoint, OutboxId, ServerSettings};

use crate::driver::credentials;
use crate::shared::Ctx;
use crate::submit::smtp_retry_safe;
use crate::{Envelope, Error, Login, RemoteError, RemoteErrorKind, Submission, SubmissionFeatures};

/// How long a kept session may sit unused, in seconds, and still be trusted
/// to be open: servers hang up on idle clients after a few minutes, and a
/// message sent into a connection that is gone leaves it unknown whether it
/// arrived.
const IDLE_LIMIT: i64 = 30;

/// Where the messages go.
pub(super) struct Route<'a, 'c> {
    pub(super) ctx: &'a Ctx<'c>,
    pub(super) account: &'a Account,
    pub(super) settings: &'a ServerSettings,
    pub(super) endpoint: &'a Endpoint,
}

/// A failed send, and whether the entry is safe to send again.
pub(super) struct Failed {
    pub(super) error: Error,
    /// Nothing has reached the server that a new try would send twice: the
    /// recipients of the transactions that went through are no longer on the
    /// entry.
    pub(super) safe_to_retry: bool,
}

/// What a drain holds of the account's SMTP server.
#[derive(Default)]
pub(super) struct Relay {
    kept: Option<Kept>,
}

struct Kept {
    session: Box<dyn Submission>,
    /// The settings the session was opened under.
    settings: ServerSettings,
    features: SubmissionFeatures,
    /// The transactions the session has been asked for, `MAILMAX` counts.
    transactions: u32,
    /// When the session was last used, in Unix seconds.
    used_at: i64,
}

impl Kept {
    /// Whether the session can take a message now for `settings`.
    fn fits(&self, settings: &ServerSettings, now: i64) -> bool {
        self.settings == *settings
            && now.saturating_sub(self.used_at) <= IDLE_LIMIT
            && self
                .features
                .max_transactions
                .is_none_or(|most| self.transactions < most)
    }

    fn send(
        &mut self,
        envelope: &Envelope,
        raw: &[u8],
        url: Option<&str>,
    ) -> Result<(), RemoteError> {
        self.transactions = self.transactions.saturating_add(1);
        match url {
            Some(url) => self.session.send_url(envelope, url, raw),
            None => self.session.send(envelope, raw),
        }
    }
}

impl Relay {
    /// What the server offers, connecting when the session kept is not
    /// there, is stale, or has no transactions left.
    pub(super) fn features(&mut self, route: &Route<'_, '_>) -> Result<SubmissionFeatures, Error> {
        self.open(route).map(|kept| kept.features)
    }

    /// Sends `raw` to the recipients of `envelope`, in as many transactions
    /// as the server's limits ask for. After each that is not the last, the
    /// entry `id` keeps only the recipients still to go.
    pub(super) fn send(
        &mut self,
        route: &Route<'_, '_>,
        id: OutboxId,
        envelope: &Envelope,
        raw: &[u8],
    ) -> Result<(), Failed> {
        self.transmit(route, id, envelope, raw, None)
    }

    /// Like [`send`](Self::send), but the server fetches the message from
    /// `url` (`BURL`, RFC 4468) in each transaction, and none of `raw`, the
    /// message the URL names, goes over the wire.
    pub(super) fn send_url(
        &mut self,
        route: &Route<'_, '_>,
        id: OutboxId,
        envelope: &Envelope,
        raw: &[u8],
        url: &str,
    ) -> Result<(), Failed> {
        self.transmit(route, id, envelope, raw, Some(url))
    }

    fn transmit(
        &mut self,
        route: &Route<'_, '_>,
        id: OutboxId,
        envelope: &Envelope,
        raw: &[u8],
        url: Option<&str>,
    ) -> Result<(), Failed> {
        let mut rest = envelope.recipients.as_slice();
        loop {
            let kept = self.open(route).map_err(|error| Failed {
                error,
                safe_to_retry: true,
            })?;
            let take = kept.features.group_len(rest);
            let (group, later) = rest.split_at_checked(take).unwrap_or((rest, &[]));
            let outcome = if group.len() == envelope.recipients.len() {
                kept.send(envelope, raw, url)
            } else {
                let mut part = envelope.clone();
                part.recipients = group.to_vec();
                kept.send(&part, raw, url)
            };
            let now = route.ctx.shared.clock.now();
            match outcome {
                Ok(()) => {
                    if let Some(kept) = &mut self.kept {
                        kept.used_at = now;
                    }
                }
                Err(error) => {
                    if !keeps_session(error.kind) {
                        self.close();
                    }
                    return Err(Failed {
                        safe_to_retry: smtp_retry_safe(error.kind),
                        error: error.into(),
                    });
                }
            }
            if later.is_empty() {
                return Ok(());
            }
            narrow(route, id, later).map_err(|error| Failed {
                error,
                safe_to_retry: false,
            })?;
            rest = later;
        }
    }

    /// Ends the session, if there is one.
    pub(super) fn close(&mut self) {
        if let Some(mut kept) = self.kept.take() {
            kept.session.quit();
        }
    }

    fn open(&mut self, route: &Route<'_, '_>) -> Result<&mut Kept, Error> {
        let now = route.ctx.shared.clock.now();
        if self
            .kept
            .as_ref()
            .is_some_and(|kept| !kept.fits(route.settings, now))
        {
            self.close();
        }
        let kept = match self.kept.take() {
            Some(kept) => kept,
            None => {
                let session = connect(route)?;
                let features = session.features();
                Kept {
                    session,
                    settings: route.settings.clone(),
                    features,
                    transactions: 0,
                    used_at: now,
                }
            }
        };
        Ok(self.kept.insert(kept))
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.close();
    }
}

/// Whether a session stays usable after a failed message of this `kind`
/// (see [`Submission`]).
fn keeps_session(kind: RemoteErrorKind) -> bool {
    matches!(
        kind,
        RemoteErrorKind::Protocol
            | RemoteErrorKind::Unsupported
            | RemoteErrorKind::InvalidInput
            | RemoteErrorKind::Denied
            | RemoteErrorKind::OverQuota
    )
}

/// Leaves the entry only the recipients in `later`, so that a new try does
/// not send the message again to those it has already reached.
fn narrow(route: &Route<'_, '_>, id: OutboxId, later: &[String]) -> Result<(), Error> {
    route
        .ctx
        .lock()?
        .set_outbox_recipients(id, later)?
        .map(|_| ())
        .ok_or(Error::OutboxNotFound(id))
}

fn connect(route: &Route<'_, '_>) -> Result<Box<dyn Submission>, Error> {
    let Route {
        ctx,
        account,
        settings,
        endpoint,
    } = route;
    let secret = credentials::resolve(ctx.shared, account.id, &settings.auth(), None)?;
    let login = Login {
        username: settings.username().unwrap_or(account.address.as_str()),
        credential: secret.credential(),
    };
    let session = ctx.shared.submitter.connect(endpoint, &login)?;
    ctx.shared
        .submissions
        .smtp(account.id, session.features(), ctx.shared.clock.now());
    Ok(session)
}
