//! The in-process engine over a SQLite file in the app's data directory, the
//! system keychain, and the network's IMAP servers.

use std::{path::PathBuf, rc::Rc, sync::Arc};

use async_channel::Receiver;
use fluxmail_autoconfig::Autoconfig;
use fluxmail_engine::{Engine, EngineOptions, Services, SystemClock};
use fluxmail_imap::ImapConnector;
use fluxmail_proto::{Command, Event, Failure, FailureKind, Query, Response};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::prelude::{blocking, data_dir};

use super::{Backend, BoxFuture, SharedBackend, keychain::Keychain};

/// The database's file name inside the app's data directory.
const DATABASE_FILE: &str = "fluxmail.sqlite";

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
        let backend = LocalBackend::open(path).await?;
        Ok(Rc::new(backend) as SharedBackend)
    })
}

/// An [`Engine`] in this process. Its calls block on SQLite, so each runs on
/// a blocking thread and the UI thread only awaits it.
struct LocalBackend {
    engine: Arc<Engine>,
}

impl LocalBackend {
    async fn open(path: PathBuf) -> Result<Self, Failure> {
        let engine = run_blocking(move || {
            let storage = SqliteStorage::open(&path).map_err(Failure::from)?;
            Ok(Engine::new(
                Services {
                    storage: Box::new(storage),
                    secrets: Box::new(Keychain::system()),
                    connector: Box::new(ImapConnector::new()),
                    discovery: Box::new(Autoconfig::new()),
                    clock: Box::new(SystemClock),
                },
                EngineOptions::default(),
            ))
        })
        .await?;
        Ok(Self {
            engine: Arc::new(engine),
        })
    }
}

impl Backend for LocalBackend {
    fn request(&self, query: Query) -> BoxFuture<Result<Response, Failure>> {
        let engine = Arc::clone(&self.engine);
        Box::pin(run_blocking(move || {
            engine.query(query).map_err(Failure::from)
        }))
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
