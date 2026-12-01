//! The thread that owns the database connection.
//!
//! A [`Storage`](fluxmail_engine::Storage) must be `Send`, but SeaORM's
//! synchronous `DatabaseConnection` is not: it carries an `Arc<dyn Fn>` metric
//! callback without a `Send` bound. The connection therefore lives on one
//! thread of its own for as long as the storage does, and each storage call
//! is a job the calling thread hands over and waits for. The engine already
//! serializes calls, so nothing queues behind another call; a call costs two
//! thread hand-offs, which is why multi-row operations are single jobs.

use std::io;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

use fluxmail_engine::StorageError;
use rusqlite::Connection;
use sea_orm::{DatabaseConnection, DatabaseConnectionType};

use crate::OpenError;
use crate::migrate::{self, SchemaMode};

type Job = Box<dyn FnOnce(&DatabaseConnection) + Send>;

enum Message {
    Run(Job),
    Stop,
}

/// The connection's thread. Dropping it waits for the thread to close the
/// database, so the file is free again when the drop returns.
#[derive(Debug)]
pub(crate) struct Worker {
    inbox: mpsc::Sender<Message>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for Message {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Run(_) => f.write_str("Run"),
            Self::Stop => f.write_str("Stop"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("the database thread stopped")]
struct Stopped;

impl Worker {
    /// Moves `connection`, already migrated, onto its thread and, in
    /// [`SchemaMode::MigrateThenSync`], syncs the entities there. Returns once
    /// the thread is ready for jobs.
    pub(crate) fn start(connection: Connection, mode: SchemaMode) -> Result<Self, OpenError> {
        let (inbox, jobs) = mpsc::channel::<Message>();
        let (ready, started) = mpsc::sync_channel::<Result<(), OpenError>>(1);
        let thread = thread::Builder::new()
            .name("fluxmail-sqlite".to_owned())
            .spawn(move || {
                let db = DatabaseConnection::from(
                    DatabaseConnectionType::RusqliteSharedConnection(connection.into()),
                );
                let outcome = match mode {
                    SchemaMode::Migrate => Ok(()),
                    SchemaMode::MigrateThenSync => migrate::sync_entities(&db),
                };
                let usable = outcome.is_ok();
                if ready.send(outcome).is_err() || !usable {
                    return;
                }
                while let Ok(Message::Run(job)) = jobs.recv() {
                    job(&db);
                }
            })
            .map_err(OpenError::Thread)?;
        let worker = Self {
            inbox,
            thread: Some(thread),
        };
        match started.recv() {
            Ok(Ok(())) => Ok(worker),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(OpenError::Thread(io::Error::other(Stopped))),
        }
    }

    /// Runs `job` on the connection's thread and returns what it returned.
    pub(crate) fn run<T, F>(&self, job: F) -> Result<T, StorageError>
    where
        T: Send + 'static,
        F: FnOnce(&DatabaseConnection) -> Result<T, StorageError> + Send + 'static,
    {
        let (reply, answer) = mpsc::sync_channel(1);
        let job: Job = Box::new(move |db| {
            if reply.send(job(db)).is_err() {
                log::debug!("a storage caller left before its answer arrived");
            }
        });
        self.inbox
            .send(Message::Run(job))
            .map_err(|_| StorageError::backend(Stopped))?;
        answer.recv().map_err(|_| StorageError::backend(Stopped))?
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // A thread that already stopped has nothing left to tell.
        if self.inbox.send(Message::Stop).is_err() {
            log::debug!("the database thread had stopped before the storage closed");
        }
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            log::warn!("the database thread panicked");
        }
    }
}
