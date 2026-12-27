//! The IMAP driver: an account's mail over one [`MailSession`].
//!
//! * [`sync`]: rounds that replay the queued operations, push flags and
//!   keywords, and bring stored mailboxes and messages in step with the
//!   server (CONDSTORE, QRESYNC, Gmail thread ids and labels).
//! * [`serve`]: bodies (whole, or text and structure only when the
//!   attachments are heavy), sources, attachments, older mail, server-side
//!   search and quotas.
//! * [`prefetch`]: the bodies of light messages, downloaded ahead of being
//!   asked for, where the server gives no previews.
//! * [`listen`]: the listener, over NOTIFY when the server has it, else
//!   IDLE.
//! * [`structure`]: `BODYSTRUCTURE` as the engine reads and caches it.

use fluxmail_proto::ImapSettings;

pub(super) use export::name as listed_id;

use super::credentials::{self, check_endpoint, check_transport, check_username};
use super::{Between, Driver, Listen, Reply, Request, Scope, Serve};
use crate::shared::{Ctx, Shared};
use crate::{Error, Login, MailSession, RemoteError};

mod archive;
mod export;
pub(crate) mod listen;
mod prefetch;
mod serve;
pub(crate) mod structure;
pub(crate) mod sync;

/// An account's IMAP connection.
struct ImapDriver {
    session: Box<dyn MailSession>,
    progress: sync::Progress,
}

/// Logs in to the account's IMAP server.
pub(super) fn connect(ctx: &Ctx<'_>, imap: &ImapSettings) -> Result<Box<dyn Driver>, Error> {
    let (session, _) = credentials::sign_in(ctx.shared, ctx.account, &imap.auth, |credential| {
        ctx.shared.connector.connect(
            &imap.incoming,
            &Login {
                username: &imap.username,
                credential,
            },
        )
    })?;
    Ok(Box::new(ImapDriver {
        session,
        progress: sync::Progress::default(),
    }))
}

/// See [`super::validate`].
pub(super) fn validate<'a>(
    imap: &'a ImapSettings,
    secret: Option<&'a str>,
) -> Result<Option<&'a str>, Error> {
    for endpoint in [&imap.incoming, &imap.outgoing]
        .into_iter()
        .chain(imap.sieve.iter())
    {
        check_endpoint(endpoint)?;
        check_transport(&imap.auth, endpoint)?;
    }
    check_username(&imap.username)?;
    credentials::kept(&imap.auth, secret)
}

/// See [`super::verify`].
pub(super) fn verify(
    shared: &Shared,
    account: fluxmail_proto::AccountId,
    imap: &ImapSettings,
    supplied: Option<&str>,
) -> Result<(), Error> {
    let secret = credentials::resolve(shared, account, &imap.auth, supplied)?;
    shared
        .connector
        .connect(
            &imap.incoming,
            &Login {
                username: &imap.username,
                credential: secret.credential(),
            },
        )?
        .logout();
    Ok(())
}

impl Serve for ImapDriver {
    fn serve(&mut self, ctx: &Ctx<'_>, request: &Request) -> Result<Reply, Error> {
        serve::answer(&mut *self.session, ctx, request)
    }
}

/// The session of a running round, answering requests.
struct Served<'a>(&'a mut dyn MailSession);

impl Serve for Served<'_> {
    fn serve(&mut self, ctx: &Ctx<'_>, request: &Request) -> Result<Reply, Error> {
        serve::answer(&mut *self.0, ctx, request)
    }
}

impl Driver for ImapDriver {
    fn sync(
        &mut self,
        ctx: &Ctx<'_>,
        scope: &Scope,
        between: &mut Between<'_>,
    ) -> Result<(), Error> {
        sync::sync_account(
            ctx,
            &mut *self.session,
            &mut self.progress,
            scope,
            &mut |session| between(&mut Served(session)),
        )
    }

    fn take_refusal(&mut self) -> Option<RemoteError> {
        self.progress.refusal.take()
    }

    fn prefetch(&mut self, ctx: &Ctx<'_>, between: &mut Between<'_>) -> Result<(), Error> {
        prefetch::run(ctx, &mut *self.session, &mut |session| {
            between(&mut Served(session))
        })
    }

    fn listener(&self) -> Option<Listen> {
        let features = self.session.features();
        (features.notify || features.idle).then_some(listen::listen as Listen)
    }

    fn hang_up(&mut self) {
        self.session.logout();
    }

    fn take_alerts(&mut self) -> Vec<String> {
        self.session.take_alerts()
    }
}
