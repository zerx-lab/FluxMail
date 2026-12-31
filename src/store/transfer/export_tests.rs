//! Hold the writer between its first progress event and its answer. A stop
//! must reach that writer, even if its successful answer is already in flight.

use std::{fs, future::pending};

use async_channel::{Receiver, Sender};
use fluxmail_proto::{Event, Failure};
use nsh_engine::{EngineConfig, Root};
use nsh_testing::Headless;

use super::*;
use crate::backend::{Backend, BoxFuture};

struct Writer {
    store: Store,
    stops: (Sender<String>, Receiver<String>),
}

impl Backend for Writer {
    fn request(&self, query: Query) -> BoxFuture<Result<Response, Failure>> {
        let (path, exact) = match query {
            Query::ExportArchive {
                path,
                source: ArchiveSource::LocalOnly,
                ..
            } => (path, true),
            Query::ExportMail(ExportRequest {
                path, server: true, ..
            }) => (path, false),
            _ => return Box::pin(pending()),
        };
        fs::write(&path, "new archive").unwrap();
        // A late update for a different path must not replace this counter.
        for (name, done) in [(path.clone(), 1), ("another job".into(), 2)] {
            self.store.apply(Event::ExportProgress(ExportProgress {
                path: name,
                done,
                total: 3,
            }));
        }
        let stops = self.stops.1.clone();
        Box::pin(async move {
            let stopped = stops.recv().await.unwrap();
            if stopped != path {
                return pending().await;
            }
            if exact {
                // A finished writer no longer sees StopExport. The store
                // still discards the staging file on receiving its report.
                Ok(Response::ExportArchive(ExportReport {
                    messages: 3,
                    ..Default::default()
                }))
            } else {
                // A writer that does see the stop removes its own file.
                fs::remove_file(path).unwrap();
                Err(Failure::new(FailureKind::Unavailable, "stopped"))
            }
        })
    }

    fn send(&self, command: Command) -> BoxFuture<Result<(), Failure>> {
        if let Command::StopExport { path } = command {
            self.stops.0.try_send(path).unwrap();
        }
        Box::pin(async { Ok(()) })
    }

    fn subscribe(&self) -> Receiver<Event> {
        async_channel::unbounded().1
    }
}

#[component]
fn ExportProbe() -> impl IntoElement {
    // No initial snapshot is needed. Feed the writer's events directly to
    // the real store, using the same command path as a connected backend.
    let store = Store::start(|| Box::pin(pending()));
    store.backend.replace(Some(Rc::new(Writer {
        store,
        stops: async_channel::unbounded(),
    })));
    on_host_event("archive", move |path| {
        store.export_archive(
            ExportSource::Messages(vec![MessageId::new(3)]),
            ArchiveSource::LocalOnly,
            "Selected".into(),
            PathBuf::from(path.as_str().unwrap()),
        );
    });
    on_host_event("online", move |path| {
        store.export_mail(
            MailExport {
                source: MailSource::Mailbox(MailboxId::new(4)),
                filter: Default::default(),
                format: ArchiveFormat::Mbox,
                server: true,
            },
            "Inbox".into(),
            PathBuf::from(path.as_str().unwrap()),
        );
    });
    on_host_event("stop", move |_| store.stop_export());
    // Reproduce the last, non-interruptible step without racing a real
    // rename against the test harness.
    on_host_event("publishing", move |_| {
        let id = store.transfer().unwrap().id;
        store.update_transfer(id, |now| now.publishing = true);
        store.stop_export();
    });
    text(move || {
        if let Some(now) = store.transfer() {
            if now.stopping {
                return "Stopping".to_owned();
            }
            if now.publishing {
                return "Publishing".to_owned();
            }
            if let Some((done, total)) = now.counted {
                return format!("Progress {done} of {total}");
            }
            return "Starting".to_owned();
        }
        if store.last_transfer().is_some() {
            return "Unexpected result".to_owned();
        }
        store
            .notifications()
            .finished(None)
            .map_or_else(|| "Idle".to_owned(), |(_, message)| message.to_string())
    })
}

fn start(dir: &Path, route: &str) -> (Headless, PathBuf) {
    let mut config = EngineConfig::new(crate::configure_root(Root::of::<ExportProbe>()));
    config.data_dir = Some(dir.join("app"));
    let mut app = Headless::start(config).unwrap();
    app.wait_for("Idle").unwrap();
    let files = dir.join("files");
    fs::create_dir(&files).unwrap();
    let target = files.join("backup.mbox");
    fs::write(&target, "previous archive").unwrap();
    app.send_host_event(route, serde_json::json!(target))
        .unwrap();
    app.wait_for("Progress 1 of 3").unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "previous archive");
    assert_eq!(fs::read_dir(&files).unwrap().count(), 2);
    (app, target)
}

#[test]
fn stopping_either_export_targets_its_staging_path_and_preserves_the_backup() {
    for route in ["archive", "online"] {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, target) = start(dir.path(), route);
        app.send_host_event("stop", nsh_core::JsonValue::Null)
            .unwrap();
        app.wait_for("Export stopped. The unfinished files were removed.")
            .unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "previous archive");
        assert_eq!(fs::read_dir(target.parent().unwrap()).unwrap().count(), 1);
    }
}

#[test]
fn a_late_stop_cannot_cancel_publication() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _) = start(dir.path(), "archive");
    app.send_host_event("publishing", nsh_core::JsonValue::Null)
        .unwrap();
    app.wait_for("Publishing").unwrap();
}
