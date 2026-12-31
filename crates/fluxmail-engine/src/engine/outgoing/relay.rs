//! The SMTP session of one outbox drain: opened for the first message, kept
//! for the ones that follow, and ended with the drain.
//!
//! A message with more recipients than the server takes in one transaction
//! (`LIMITS`, RFC 9422) goes in several, and a session that has used up its
//! `MAILMAX` is replaced by a new one. A server that states no limit may
//! still refuse the recipients past one (RFC 5321 section 4.5.3.1.10): the
//! drain remembers how many it took and sends in groups of that size.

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
    /// The most recipients the server took in one transaction before it
    /// refused the rest for their number. A new session does not state it.
    learned: Option<u32>,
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
            // Splitting a delivery or retrying a smaller recipient group
            // can open a different session with a different SIZE limit.
            super::deliver::within_limit(raw, kept.features.max_size).map_err(|error| Failed {
                error,
                safe_to_retry: true,
            })?;
            let take = kept.features.group_len(rest);
            let (group, later) = rest.split_at_checked(take).unwrap_or((rest, &[]));
            // A formal update has exactly one confirmed version for all
            // guests. Never send half a cancellation to fit an SMTP limit.
            if !later.is_empty() && rest.len() == envelope.recipients.len() {
                let check = || -> Result<(), Error> {
                    let storage = route.ctx.lock()?;
                    let entry = storage.outbox_entry(id)?.ok_or(Error::OutboxNotFound(id))?;
                    if entry.meeting.is_some_and(|proof| proof.revision.is_some()) {
                        return Err(super::invalid(
                            "the server cannot take all meeting attendees at once",
                        ));
                    }
                    Ok(())
                };
                check().map_err(|error| Failed {
                    error,
                    safe_to_retry: true,
                })?;
            }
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
                    let told = kept.session.features();
                    // The server took nothing, but showed how many
                    // recipients it takes at once: fewer than were asked
                    // for, so each new try is smaller than the last.
                    let fewer = error.kind == RemoteErrorKind::Deferred
                        && told.group_len(rest) < group.len();
                    // A definitive refusal can still leave the connection
                    // unusable (e.g. pipelined DATA accepted despite a
                    // refused recipient, or a failed RSET). The error kind
                    // describes the delivery, not the connection's state.
                    self.close();
                    if fewer {
                        self.learned = told.max_recipients;
                        // A server holds one transaction: the caller keeps a
                        // held message on this device instead.
                        if envelope.hold_until.is_none() {
                            continue;
                        }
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
            let first = rest.len() == envelope.recipients.len();
            narrow(route, id, later, first).map_err(|error| Failed {
                error,
                safe_to_retry: false,
            })?;
            rest = later;
        }
    }

    /// Whether the server has shown that it takes `recipients` only in
    /// several transactions.
    pub(super) fn splits(&self, recipients: &[String]) -> bool {
        self.learned
            .and_then(|most| usize::try_from(most).ok())
            .is_some_and(|most| recipients.len() > most)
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
                let mut features = session.features();
                features.max_recipients = features
                    .max_recipients
                    .into_iter()
                    .chain(self.learned)
                    .min();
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

/// Leaves the entry only the recipients in `later`, so that a new try does
/// not send the message again to those it has already reached.
fn narrow(route: &Route<'_, '_>, id: OutboxId, later: &[String], first: bool) -> Result<(), Error> {
    let mut storage = route.ctx.lock()?;
    storage
        .set_outbox_recipients(id, later)?
        .ok_or(Error::OutboxNotFound(id))?;
    // Even if the remaining groups are refused or discarded, the first
    // group already has the attachments. A retry consumes no links twice.
    if first {
        super::deliver::finish_attachment_send(&mut storage, id);
    }
    Ok(())
}

/// Apple's IMAP preset uses the local part; SMTP requires the full address
/// (https://support.apple.com/102525). Preserve explicit login overrides.
pub(in crate::engine) fn smtp_username<'a>(
    host: &str,
    address: &'a str,
    username: Option<&'a str>,
) -> &'a str {
    let username = username.unwrap_or(address);
    if host.eq_ignore_ascii_case("smtp.mail.me.com")
        && let Some((local, "icloud.com" | "me.com" | "mac.com")) = address.split_once('@')
        && username == local
    {
        return address;
    }
    username
}

fn connect(route: &Route<'_, '_>) -> Result<Box<dyn Submission>, Error> {
    let Route {
        ctx,
        account,
        settings,
        endpoint,
    } = route;
    let username = smtp_username(
        &endpoint.host,
        account.address.as_str(),
        settings.username(),
    );
    let (session, _) =
        credentials::sign_in(ctx.shared, account.id, &settings.auth(), |credential| {
            ctx.shared.submitter.connect(
                endpoint,
                &Login {
                    username,
                    credential,
                },
            )
        })?;
    ctx.shared
        .submissions
        .smtp(account.id, session.features(), ctx.shared.clock.now());
    Ok(session)
}

#[cfg(test)]
mod tests {
    use super::smtp_username;

    #[test]
    fn icloud_submission_expands_only_the_builtin_local_part_login() {
        for address in ["Ann@icloud.com", "Ann@me.com", "Ann@mac.com"] {
            assert_eq!(
                smtp_username("SMTP.mail.me.com", address, Some("Ann")),
                address
            );
            assert_eq!(
                smtp_username("smtp.mail.me.com", address, Some("alias")),
                "alias"
            );
            assert_eq!(
                smtp_username("smtp.example.org", address, Some("Ann")),
                "Ann"
            );
        }
    }
}
