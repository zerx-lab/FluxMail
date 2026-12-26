//! A retention batch runs on the store executor. Only its initiating list
//! sees progress and owns the cancellation lease; dropping the list releases
//! the lease even if the backend hasn't answered yet.
use std::collections::VecDeque;

use fluxmail_proto::{Attachment, AttachmentRef, Failure, FailureKind, MessageId, Query, Response};
use nsh_core::prelude::*;

use super::{RetentionLease, Store};

type Files = VecDeque<(MessageId, u64, Attachment)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Problem {
    Full,
    Stale,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Idle,
    Running,
    Stopping,
    Error(Problem),
    Finished,
}

/// Dismissing the list drops pending files and the timer immediately. A
/// Begin already dispatched is still observed by the store's lease broker.
#[derive(Default)]
struct Session {
    id: u64,
    worker: Option<Spawned<()>>,
}

impl Session {
    fn reset(&mut self) -> u64 {
        self.id = self.id.wrapping_add(1);
        if let Some(worker) = self.worker.take() {
            worker.cancel();
        }
        self.id
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.reset();
    }
}

#[derive(Clone, Copy)]
pub(crate) struct RetentionTask {
    store: Store,
    session: Stored<Session>,
    lease: Stored<Option<RetentionLease>>,
    failed: Stored<Files>,
    committed: Stored<VecDeque<(AttachmentRef, bool)>>,
    phase: Signal<Phase>,
    keep: Signal<bool>,
    name: Signal<String>,
    progress: Signal<(usize, usize)>,
}

impl Store {
    pub(crate) fn retention_task(self) -> RetentionTask {
        RetentionTask {
            store: self,
            session: stored(Session::default()),
            lease: stored(None),
            failed: stored(Files::new()),
            committed: stored(VecDeque::new()),
            phase: signal(Phase::Idle),
            keep: signal(true),
            name: signal(String::new()),
            progress: signal((0, 0)),
        }
    }
}

impl RetentionTask {
    pub(crate) fn phase(self) -> Phase {
        self.phase.get()
    }

    /// Whether the batch has the list. One told to stop has not: the file on
    /// its way settles, or is given up, behind it.
    pub(crate) fn busy(self) -> bool {
        matches!(self.phase(), Phase::Running | Phase::Error(_))
    }

    pub(crate) fn keeping(self) -> bool {
        self.keep.get()
    }

    pub(crate) fn name(self) -> String {
        self.name.get()
    }

    pub(crate) fn progress(self) -> (usize, usize) {
        self.progress.get()
    }

    /// Reactive effects may coalesce several commits into one turn.
    pub(crate) fn next_commit(self) -> Option<(AttachmentRef, bool)> {
        self.progress.with(|_| ());
        self.committed.with(VecDeque::pop_front)
    }

    pub(crate) fn start(self, files: Vec<(MessageId, u64, Attachment)>, keep: bool) {
        if files.is_empty() || untracked(|| self.busy()) {
            return;
        }
        batch(|| {
            self.keep.set(keep);
            self.progress.set((0, files.len()));
            self.launch(files.into());
        });
    }

    pub(crate) fn retry(self) {
        if matches!(self.phase.get_untracked(), Phase::Error(_)) {
            self.launch(self.failed.replace(Files::new()));
        }
    }

    pub(crate) fn stop(self) {
        match self.phase.get_untracked() {
            Phase::Running => {
                self.phase.set(Phase::Stopping);
                self.lease.replace(None);
            }
            Phase::Error(_) => {
                self.failed.replace(Files::new());
                self.name.set(String::new());
                self.phase.set(Phase::Idle);
            }
            _ => {}
        }
    }

    /// Account changes can reuse the same mounted list. Do not wait for the
    /// previous account's reply or let its timer clear a newer completion.
    pub(crate) fn dismiss(self) {
        self.session.with(Session::reset);
        self.lease.replace(None);
        self.failed.replace(Files::new());
        self.committed.replace(VecDeque::new());
        self.name.set(String::new());
        self.phase.set(Phase::Idle);
    }

    fn launch(self, files: Files) {
        let session = self.session.with(Session::reset);
        self.phase.set(Phase::Running);
        let worker = self.store.owner.run(|| spawn(self.process(session, files)));
        self.session.with(|current| current.worker = Some(worker));
    }

    fn current(self, session: u64) -> bool {
        self.session.try_with(|current| current.id == session) == Some(true)
    }

    async fn process(self, session: u64, mut files: Files) {
        while self.current(session) && self.phase.get_untracked() == Phase::Running {
            let Some((message, generation, file)) = files.front() else {
                break;
            };
            self.name
                .set(file.name.as_ref().unwrap_or(&file.mime_type).clone());
            let lease = self.store.begin_retention().await;
            if !self.current(session) || self.phase.get_untracked() == Phase::Stopping {
                break;
            }
            let Ok(lease) = lease else {
                self.failed.replace(files);
                self.phase.set(Phase::Error(Problem::Failed));
                return;
            };
            let operation = lease.operation();
            self.lease.replace(Some(lease));
            let retained = self.keep.get_untracked();
            let result = self
                .store
                .query_raw(Query::SetAttachmentRetained {
                    source: AttachmentRef {
                        message: *message,
                        generation: *generation,
                        part: file.part.clone(),
                    },
                    retained,
                    operation,
                })
                .await;
            if !self.current(session) {
                return;
            }
            if let Some(lease) = self.lease.replace(None)
                && result.is_ok()
            {
                lease.finish();
            }
            match settle(
                &mut files,
                result,
                self.phase.get_untracked() == Phase::Stopping,
            ) {
                Ok(Some(source)) => {
                    self.committed
                        .with(|changes| changes.push_back((source, retained)));
                    self.progress.update(|p| p.0 += 1);
                }
                Ok(None) => break,
                Err(error) => {
                    self.failed.replace(files);
                    self.phase.set(Phase::Error(error));
                    return;
                }
            }
        }
        if self.current(session) {
            drop(files);
            self.name.set(String::new());
            self.phase.set(Phase::Finished);
            timer(std::time::Duration::from_secs(4)).await;
            if self.current(session) {
                self.phase.set(Phase::Idle);
            }
        }
    }
}

/// A commit that beat cancellation still counts. Only success consumes the
/// front file: retry must resume there, not redo already committed changes.
fn settle(
    files: &mut Files,
    reply: Result<Response, Failure>,
    stopping: bool,
) -> Result<Option<AttachmentRef>, Problem> {
    match reply {
        Ok(Response::SetAttachmentRetained) => {
            Ok(files
                .pop_front()
                .map(|(message, generation, file)| AttachmentRef {
                    message,
                    generation,
                    part: file.part,
                }))
        }
        _ if stopping => Ok(None),
        Ok(Response::AttachmentStorageFull) => Err(Problem::Full),
        Err(f) if matches!(f.kind, FailureKind::NotFound | FailureKind::Conflict) => {
            Err(Problem::Stale)
        }
        _ => Err(Problem::Failed),
    }
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::{AttachmentLocation, PartId};

    use super::*;

    fn queue() -> Files {
        ["first", "next"]
            .into_iter()
            .map(|part| {
                (
                    MessageId::new(7),
                    3,
                    Attachment {
                        part: PartId(part.into()),
                        name: None,
                        mime_type: "text/plain".into(),
                        size: 1,
                        content_id: None,
                        inline: false,
                        location: AttachmentLocation::Remote,
                    },
                )
            })
            .collect()
    }

    #[test]
    fn retention_commit_wins_race_but_cancel_never_marks_the_next_file() {
        let mut files = queue();
        let committed = settle(&mut files, Ok(Response::SetAttachmentRetained), true)
            .unwrap()
            .unwrap();
        assert_eq!(committed.message, MessageId::new(7));
        assert_eq!(committed.generation, 3);
        assert_eq!(committed.part.0, "first");
        assert_eq!(
            settle(&mut files, Ok(Response::AttachmentRetentionCanceled), true),
            Ok(None)
        );
        assert_eq!(files.front().unwrap().2.part.0, "next");
    }

    #[test]
    fn retention_retry_resumes_on_failed_file_without_replaying_commit() {
        let mut files = queue();
        let first = settle(&mut files, Ok(Response::SetAttachmentRetained), false)
            .unwrap()
            .unwrap();
        assert_eq!(first.part.0, "first");
        assert_eq!(
            settle(&mut files, Ok(Response::AttachmentStorageFull), false),
            Err(Problem::Full)
        );
        let committed = settle(&mut files, Ok(Response::SetAttachmentRetained), false)
            .unwrap()
            .unwrap();
        assert_eq!(committed.part.0, "next");
        assert!(files.is_empty());
    }
}
