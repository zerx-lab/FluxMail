//! The in-process engine over SQLite, the system keychain and native mail transports.

use std::{path::PathBuf, rc::Rc, sync::Arc};

use async_channel::Receiver;
use fluxmail_engine::{Abandon, Engine};
use fluxmail_host::{CloudMailboxes, Keychain};
use fluxmail_proto::{Command, Event, Failure, FailureKind, Query, Response};
use nsh_core::prelude::{blocking, data_dir};

use super::{Backend, BoxFuture, OutboxSubscription, SharedBackend};

/// The database's file name inside the app's data directory.
const DATABASE_FILE: &str = "fluxmail.sqlite";

/// The keychain service the app files its secrets under.
pub(crate) const KEYCHAIN_SERVICE: &str = "FluxMail";

/// Opens the backend of the platform's data directory.
///
/// Call it where the app's ambient data is readable (a component body or a
/// handler); the database itself opens on a blocking thread. A platform
/// without a data directory fails with [`FailureKind::Unavailable`] rather
/// than keeping mail nowhere.
pub(crate) fn open_default() -> BoxFuture<Result<SharedBackend, Failure>> {
    let path = data_dir().map(|dir| dir.join(DATABASE_FILE));
    Box::pin(async move {
        let path = path.ok_or_else(|| {
            Failure::new(
                FailureKind::Unavailable,
                "this device has no data directory for FluxMail",
            )
        })?;
        let secrets = Keychain::system(KEYCHAIN_SERVICE);
        let cloud = crate::cloud::mailboxes();
        let backend = LocalBackend::open(Some(path), secrets, true, cloud).await?;
        Ok(Rc::new(backend) as SharedBackend)
    })
}

/// Opens the backend with an in-memory credential store so integration tests
/// never touch the machine's system keychain, and without looking up servers
/// on the network, so adding an account always asks for them. Falls back to
/// in-memory SQLite when no `data_dir` is configured (such as TSX headless
/// runs).
pub(crate) fn open_ephemeral() -> BoxFuture<Result<SharedBackend, Failure>> {
    let path = data_dir().map(|dir| dir.join(DATABASE_FILE));
    Box::pin(async move {
        let backend = LocalBackend::open(path, Keychain::memory(), false, None).await?;
        Ok(Rc::new(backend) as SharedBackend)
    })
}

/// An [`Engine`] in this process. Its calls block on SQLite, so each runs on
/// a blocking thread and the UI thread only awaits it.
struct LocalBackend {
    engine: Arc<Engine>,
}

impl LocalBackend {
    /// `discover` looks up the servers of new addresses on the network;
    /// `cloud` has the sign-ins shared with other devices.
    async fn open(
        path: Option<PathBuf>,
        secrets: Keychain,
        discover: bool,
        cloud: Option<Arc<CloudMailboxes>>,
    ) -> Result<Self, Failure> {
        let engine =
            run_blocking(move || fluxmail_host::open(path.as_deref(), secrets, discover, cloud))
                .await?;
        Ok(Self {
            engine: Arc::new(engine),
        })
    }
}

/// Gives a query up when the future that waits for its answer is dropped.
struct AbandonOnDrop(Abandon);

impl Drop for AbandonOnDrop {
    fn drop(&mut self) {
        self.0.abandon();
    }
}

impl Backend for LocalBackend {
    fn attachment_updates(&self) -> bool {
        true
    }

    fn request(&self, query: Query) -> BoxFuture<Result<Response, Failure>> {
        let engine = Arc::clone(&self.engine);
        let waiting = AbandonOnDrop(Abandon::default());
        Box::pin(async move {
            let abandon = waiting.0.clone();
            run_blocking(move || engine.query_unless(query, &abandon).map_err(Failure::from)).await
        })
    }

    fn send(&self, command: Command) -> BoxFuture<Result<(), Failure>> {
        let engine = Arc::clone(&self.engine);
        Box::pin(run_blocking(move || {
            engine.execute(command).map_err(Failure::from)
        }))
    }

    fn subscribe(&self) -> Receiver<Event> {
        self.engine.subscribe()
    }

    fn subscribe_with_outbox(&self) -> BoxFuture<Result<OutboxSubscription, Failure>> {
        let engine = Arc::clone(&self.engine);
        Box::pin(run_blocking(move || {
            engine.subscribe_with_outbox().map_err(Failure::from)
        }))
    }
}

/// Runs `work` on a blocking thread. A worker that panicked or was cancelled
/// is the engine's defect, not the caller's: it becomes an internal failure.
async fn run_blocking<R: Send + 'static>(
    work: impl FnOnce() -> Result<R, Failure> + Send + 'static,
) -> Result<R, Failure> {
    blocking(work).await.unwrap_or_else(|error| {
        Err(Failure::new(
            FailureKind::Internal,
            format!("the engine's worker stopped: {error}"),
        ))
    })
}
