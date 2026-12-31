//! The attachment center over a scripted engine: slow downloads, mail that
//! arrives in the middle, and the keyboard's place among rebuilt rows.

use std::{
    cell::RefCell,
    future::ready,
    path::Path,
    rc::Rc,
    sync::Mutex,
    time::{Duration, SystemTime},
};

use fluxmail_proto::{
    Attachment, AttachmentChange, AttachmentFinding, AttachmentGroup, AttachmentLocation,
    AttachmentMatch, AttachmentProgress, AttachmentResults, AttachmentRiskLevel,
    AttachmentSecurityReport, AttachmentThreatKind, Bytes, GmailSettings, PartId, ServerSettings,
};
use nsh_core::{
    Command as HostCommand,
    element::desktop::window as app_window,
    platform::{Idiom, Os},
};
use nsh_engine::{Clock, EngineConfig, Root};
use nsh_testing::{DialogAnswer, Headless};
use tempfile::tempdir;

use super::*;
use crate::{
    backend::Backend,
    extensions::{
        AttachmentInspectionInput, AttachmentSecurityInspectorRegistration, ExtensionId, Extensions,
    },
    nav::{Nav, Tab},
    pages, ui,
};

const ACCOUNT: AccountId = AccountId::new(1);
const GONE: Duration = Duration::from_secs(3);
/// How long a file whose name starts with `slow` downloads.
const DOWNLOAD: Duration = Duration::from_millis(900);
/// How long the engine looks for a query.
const SEARCH: Duration = Duration::from_millis(400);
const CENTER: &str = "role:tab[Attachment Center]";
const PROGRESS: &str = "id:attachment-save-progress";
const UNRESOLVED: &str =
    "Attachment details unavailable for 1 message, such as encrypted or not yet downloaded mail";
const SCOPE: &str = "Synced mail · Excludes spam, trash and snoozed messages";
const SCANNING: &str = "Finding attachments · Results are still loading";

/// What a file holds, so a test can tell whose bytes were written.
fn content(name: &str) -> Vec<u8> {
    format!("Contents of {name}").into_bytes()
}

#[derive(Default)]
struct Catalog {
    /// Messages by id, newest first, with the names of their files.
    messages: Vec<(i64, Vec<String>)>,
    revision: u64,
    /// Messages whose files only a download tells, newest first.
    undescribed: Vec<(i64, Vec<String>)>,
    cached: Vec<(i64, String)>,
    offline: bool,
    modern: bool,
    /// Downloads from this message belong to a different account and
    /// require the entire shared cache.
    other_account_message: Option<i64>,
    results: usize,
    scans: usize,
    /// How long the engine takes over a page of the scan.
    scan_time: Duration,
    delay_next_page: bool,
    delay_validation: bool,
    replaced: Option<i64>,
    fail_results: bool,
    /// Mail arrives after this many more answers, between two pages.
    arrivals: Vec<usize>,
}

thread_local! {
    static CATALOG: RefCell<Catalog> = RefCell::default();
}

impl Catalog {
    fn generation(&self, message: i64) -> u64 {
        1 + u64::from(self.replaced == Some(message))
    }

    fn file(&self, message: i64, index: usize, name: &str) -> Attachment {
        let part = index.to_string();
        let cached = self.cached.contains(&(message, part.clone()));
        Attachment {
            part: PartId(part),
            name: Some(name.to_owned()),
            mime_type: "text/plain".into(),
            // The server's estimate, until the part itself is here.
            size: if cached {
                content(name).len().try_into().unwrap()
            } else {
                9
            },
            content_id: None,
            inline: false,
            location: if cached {
                AttachmentLocation::Cached
            } else {
                AttachmentLocation::Remote
            },
        }
    }

    fn arrive(&mut self) {
        self.revision += 1;
        let id = 1000 + i64::try_from(self.revision).unwrap();
        self.messages.insert(0, (id, vec![format!("new-{id}.txt")]));
    }

    fn page(
        &mut self,
        filter: &fluxmail_proto::AttachmentFilter,
        offset: u32,
        limit: u32,
    ) -> AttachmentResults {
        self.results += 1;
        if let Some(left) = self.arrivals.first_mut() {
            if *left == 0 {
                self.arrivals.remove(0);
                self.arrive();
            } else {
                *left -= 1;
            }
        }
        let hits: Vec<_> = self
            .messages
            .iter()
            .filter_map(|(id, names)| {
                if filter.message.is_some_and(|message| message.get() != *id) {
                    return None;
                }
                let account = if self.other_account_message == Some(*id) {
                    AccountId::new(2)
                } else {
                    ACCOUNT
                };
                if filter.account.is_some_and(|wanted| account != wanted) {
                    return None;
                }
                let attachments: Vec<_> = names
                    .iter()
                    .enumerate()
                    .map(|(index, name)| self.file(*id, index, name))
                    .collect();
                let matched: Vec<_> = attachments
                    .iter()
                    .filter(|file| file.name.as_ref().unwrap().contains(&filter.query))
                    .map(|file| file.part.clone())
                    .collect();
                (!matched.is_empty()).then(|| AttachmentMatch {
                    generation: self.generation(*id),
                    group: AttachmentGroup {
                        message: serde_json::from_value(serde_json::json!({
                            "id": id, "account": account, "mailbox": 1, "thread": id,
                            "subject": format!("Letter {id}"), "to": [], "cc": [], "date": id,
                            "flags": fluxmail_proto::MessageFlags::default(), "keywords": [],
                            "size": 42
                        }))
                        .unwrap(),
                        attachments,
                    },
                    matched,
                    retained: Vec::new(),
                    sent: false,
                })
            })
            .collect();
        let mut hits = hits;
        if filter.message.is_none() && filter.account.is_none_or(|wanted| wanted == ACCOUNT) {
            hits.extend(OLD_MAIL.with_borrow(|old| old.listed(self, &filter.query)));
        }
        let end = offset + limit;
        AttachmentResults {
            total: u32::try_from(hits.iter().map(|hit| hit.matched.len()).sum::<usize>()).unwrap(),
            next: (hits.len() > end as usize).then_some(end),
            groups: hits
                .into_iter()
                .skip(offset as usize)
                .take(limit as usize)
                .collect(),
            revision: self.revision
                + OLD_MAIL.with_borrow(|old| {
                    u64::from(old.done) + u64::try_from(old.opened.len()).unwrap()
                }),
            ..Default::default()
        }
    }
}

const OLD_BATCH: Duration = Duration::from_millis(400);
/// The old message its server has no more, and the id others get when stored.
const OLD_GONE: i64 = 2;
const OLD_STORED: i64 = 500;

/// Old mail of the account: a hundred messages a batch, one with a file.
#[derive(Default)]
struct OldMail {
    batches: u32,
    done: u32,
    /// How many of the next batches fail, as when the connection is lost.
    failures: u32,
    /// Those that were opened: stored now, or found to be gone.
    opened: Vec<i64>,
    /// Storing one takes as long as a download.
    slow: bool,
}

impl OldMail {
    fn progress(&self) -> fluxmail_proto::ArchiveProgress {
        fluxmail_proto::ArchiveProgress {
            state: if self.done < self.batches {
                fluxmail_proto::ArchiveState::Partial
            } else {
                fluxmail_proto::ArchiveState::Complete
            },
            examined: self.done * 100,
            total: self.batches * 100,
            found: self.done,
            ..Default::default()
        }
    }

    fn listed(&self, catalog: &Catalog, query: &str) -> Vec<AttachmentMatch> {
        (1..=i64::from(self.done))
            .filter(|id| !self.opened.contains(id))
            .map(|id| {
                let name = format!("old-{id}.txt");
                // Numbered otherwise than once it is stored.
                let file = Attachment {
                    part: PartId("listed".to_owned()),
                    ..catalog.file(-id, 0, &name)
                };
                old_letter(fluxmail_proto::ArchivedId(id).stand_in(), id, file)
            })
            .filter(|hit| {
                let file = hit.group.attachments.first().unwrap();
                file.name.as_ref().unwrap().contains(query)
            })
            .collect()
    }

    /// Stores the message, unless its server has it no more.
    fn open(&mut self, id: i64) -> Option<AttachmentMatch> {
        self.opened.push(id);
        if id == OLD_GONE {
            return None;
        }
        let name = format!("old-{id}.txt");
        let stored = OLD_STORED + id;
        CATALOG.with_borrow_mut(|catalog| {
            catalog.messages.push((stored, vec![name.clone()]));
            catalog.revision += 1;
            Some(old_letter(
                MessageId::new(stored),
                id,
                catalog.file(stored, 0, &name),
            ))
        })
    }
}

fn old_letter(id: MessageId, number: i64, file: Attachment) -> AttachmentMatch {
    AttachmentMatch {
        generation: 1,
        matched: vec![file.part.clone()],
        group: AttachmentGroup {
            message: serde_json::from_value(serde_json::json!({
                "id": id, "account": ACCOUNT, "mailbox": 1, "thread": id,
                "subject": format!("Old letter {number}"), "to": [], "cc": [], "date": -number,
                "flags": fluxmail_proto::MessageFlags::default(), "keywords": [],
                "size": 42
            }))
            .unwrap(),
            attachments: vec![file],
        },
        retained: Vec::new(),
        sent: false,
    }
}

thread_local! {
    static OLD_MAIL: std::cell::RefCell<OldMail> = std::cell::RefCell::default();
}

struct Scripted {
    events: Receiver<Event>,
    sender: Sender<Event>,
}

impl Scripted {
    fn download(
        &self,
        message: MessageId,
        part: PartId,
        range: Option<(u64, u64)>,
        response: fn(Bytes) -> Response,
    ) -> BoxFuture<Result<Response, Failure>> {
        let id = message.get();
        let name = CATALOG.with_borrow(|catalog| {
            if catalog.offline {
                return None;
            }
            let (_, names) = catalog.messages.iter().find(|(m, _)| *m == id)?;
            names.get(part.0.parse::<usize>().ok()?).cloned()
        });
        let Some(name) = name else {
            return Box::pin(ready(Err(Failure::new(
                FailureKind::Unavailable,
                "offline",
            ))));
        };
        // Like a native worker, finish writing and emitting events even if
        // the task waiting for the answer is cancelled.
        let (tx, rx) = async_channel::bounded(1);
        let events = self.attachment_updates().then(|| self.sender.clone());
        spawn(async move {
            if name.starts_with("slow") {
                timer(DOWNLOAD).await;
            }
            let changed = CATALOG.with_borrow_mut(|catalog| {
                let key = (id, part.0);
                if catalog.cached.contains(&key) {
                    return false;
                }
                if catalog.other_account_message == Some(id) {
                    catalog.cached.clear();
                }
                catalog.cached.push(key);
                catalog.revision += 1;
                true
            });
            if changed && let Some(events) = events {
                drop(events.try_send(Event::AttachmentChanged {
                    change: AttachmentChange::Availability,
                }));
            }
            let mut bytes = content(&name);
            if let Some((offset, length)) = range {
                let start = usize::try_from(offset)
                    .unwrap_or(usize::MAX)
                    .min(bytes.len());
                bytes.drain(..start);
                bytes.truncate(usize::try_from(length).unwrap_or(usize::MAX));
            }
            drop(tx.try_send(response(Bytes(bytes))));
        });
        Box::pin(async move {
            rx.recv()
                .await
                .map_err(|_| Failure::new(FailureKind::Unavailable, "worker stopped"))
        })
    }
}

impl Backend for Scripted {
    fn attachment_updates(&self) -> bool {
        CATALOG.with_borrow(|catalog| catalog.modern)
    }
    fn request(&self, query: Query) -> BoxFuture<Result<Response, Failure>> {
        let refused = || Failure::new(FailureKind::Unavailable, "not scripted");
        match query {
            Query::ValidateAttachments { files } => {
                return Box::pin(async move {
                    if CATALOG
                        .with_borrow_mut(|catalog| std::mem::take(&mut catalog.delay_validation))
                    {
                        timer(DOWNLOAD).await;
                    }
                    Ok(Response::ValidateAttachments(CATALOG.with_borrow(
                        |catalog| {
                            files
                                .iter()
                                .map(|file| {
                                    let message = file.message.get();
                                    catalog.generation(message) == file.generation
                                        && catalog.messages.iter().any(|(id, names)| {
                                            *id == message
                                                && file
                                                    .part
                                                    .0
                                                    .parse::<usize>()
                                                    .is_ok_and(|part| part < names.len())
                                        })
                                })
                                .collect()
                        },
                    )))
                });
            }
            Query::OpenArchived { id } if OLD_MAIL.with_borrow(|old| old.slow) => {
                return Box::pin(async move {
                    timer(DOWNLOAD).await;
                    Ok(Response::OpenArchived(
                        OLD_MAIL.with_borrow_mut(|old| old.open(id.0)),
                    ))
                });
            }
            Query::AttachmentResults {
                filter,
                offset,
                limit,
            } => {
                return Box::pin(async move {
                    if CATALOG.with_borrow(|catalog| catalog.fail_results) {
                        return Err(Failure::new(
                            FailureKind::Unavailable,
                            "results unavailable",
                        ));
                    }
                    if !filter.query.is_empty() {
                        timer(SEARCH).await;
                    }
                    let (page, delay) = CATALOG.with_borrow_mut(|catalog| {
                        (
                            catalog.page(&filter, offset, limit),
                            std::mem::take(&mut catalog.delay_next_page),
                        )
                    });
                    if delay {
                        timer(SEARCH).await;
                    }
                    Ok(Response::AttachmentResults(page))
                });
            }
            Query::IndexedAttachment {
                message,
                part,
                range,
                ..
            } => {
                return self.download(message, part, range, Response::IndexedAttachment);
            }
            Query::Attachment {
                message,
                part,
                range,
            } => {
                return self.download(message, part, range, Response::Attachment);
            }
            Query::ScanAttachmentArchive { .. } => {
                return Box::pin(async move {
                    timer(OLD_BATCH).await;
                    OLD_MAIL.with_borrow_mut(|old| {
                        if old.failures > 0 {
                            old.failures -= 1;
                            return Err(Failure::new(FailureKind::Unavailable, "offline"));
                        }
                        old.done = (old.done + 1).min(old.batches);
                        Ok(Response::ScanAttachmentArchive(old.progress()))
                    })
                });
            }
            // An account the page calls offline is not asked, as in the engine.
            Query::RefreshAttachmentIndex {
                cached_only,
                download,
                ..
            } => {
                let events = self.sender.clone();
                return Box::pin(async move {
                    let time = CATALOG.with_borrow_mut(|catalog| {
                        catalog.scans += 1;
                        catalog.scan_time
                    });
                    if !time.is_zero() {
                        timer(time).await;
                    }
                    let held =
                        !cached_only.is_empty() || CATALOG.with_borrow(|catalog| catalog.offline);
                    // One message a page.
                    if download && !held {
                        let (next, listed) = CATALOG.with_borrow_mut(|catalog| {
                            if catalog.undescribed.is_empty() {
                                return (None, 0);
                            }
                            let message = catalog.undescribed.remove(0);
                            let id = MessageId::new(message.0);
                            catalog.messages.push(message);
                            catalog.revision += 1;
                            ((!catalog.undescribed.is_empty()).then_some(id), 1)
                        });
                        drop(events.try_send(Event::AttachmentIndexChanged));
                        return Ok(Response::RefreshAttachmentIndex(AttachmentProgress {
                            next,
                            listed,
                            ..Default::default()
                        }));
                    }
                    let undescribed = CATALOG.with_borrow(|catalog| catalog.undescribed.len());
                    Ok(Response::RefreshAttachmentIndex(AttachmentProgress {
                        unavailable: u32::try_from(undescribed).unwrap() + u32::from(held),
                        cached_only: if held { vec![ACCOUNT] } else { Vec::new() },
                        ..Default::default()
                    }))
                });
            }
            _ => {}
        }
        Box::pin(ready(match query {
            Query::AttachmentArchive { .. } => {
                Ok(Response::AttachmentArchive(OLD_MAIL.with_borrow(|old| {
                    if old.batches == 0 {
                        Default::default()
                    } else {
                        old.progress()
                    }
                })))
            }
            Query::OpenArchived { id } => Ok(Response::OpenArchived(
                OLD_MAIL.with_borrow_mut(|old| old.open(id.0)),
            )),
            Query::Accounts => Ok(Response::Accounts(vec![Account {
                id: ACCOUNT,
                display_name: "Example".to_owned(),
                address: EmailAddress::parse("reader@example.org").unwrap(),
                settings: Some(ServerSettings::Gmail(GmailSettings::default())),
                sync_interval_secs: None,
            }])),
            Query::Mailboxes => Ok(Response::Mailboxes(Vec::new())),
            Query::SyncStates => Ok(Response::SyncStates(Vec::new())),
            Query::Outbox => Ok(Response::Outbox(Vec::new())),
            Query::Tags => Ok(Response::Tags(Vec::new())),
            Query::SavedSearches => Ok(Response::SavedSearches(Vec::new())),
            Query::Identities => Ok(Response::Identities(Vec::new())),
            Query::SenderLogos => Ok(Response::SenderLogos(Vec::new())),
            Query::SiteIcons => Ok(Response::SiteIcons(Vec::new())),
            Query::ReplyReminders => Ok(Response::ReplyReminders(Vec::new())),
            Query::SenderPolicies => Ok(Response::SenderPolicies(Default::default())),
            Query::ScreenedSenders => Ok(Response::ScreenedSenders(Vec::new())),
            Query::PendingOperations => Ok(Response::PendingOperations(Vec::new())),
            Query::ScopePage(_) => Ok(Response::ScopePage(fluxmail_proto::ScopePage {
                messages: Vec::new(),
                next: None,
                counts: None,
            })),
            Query::Messages { .. } => Ok(Response::Messages(Vec::new())),
            _ => Err(refused()),
        }))
    }

    fn send(&self, command: Command) -> BoxFuture<Result<(), Failure>> {
        if matches!(command, Command::ClearAttachmentArchive { .. }) {
            OLD_MAIL.with_borrow_mut(|old| old.done = 0);
        }
        Box::pin(ready(Ok(())))
    }

    fn subscribe(&self) -> Receiver<Event> {
        self.events.clone()
    }
}

#[component]
fn Fixture() -> impl IntoElement {
    let store = Store::start(|| {
        let (sender, events) = async_channel::unbounded();
        let backend: SharedBackend = Rc::new(Scripted { events, sender });
        Box::pin(ready(Ok(backend)))
    });
    let prefs = Preferences::load();
    let nav = Nav::new();
    provide_context(store);
    provide_context(prefs);
    provide_context(nav);
    let extensions = Extensions::new();
    // Saving a file that an inspector blocks takes a consent.
    extensions
        .register_security_inspector(AttachmentSecurityInspectorRegistration::new(
            ExtensionId::new("test.scanner"),
            "Scanner",
            |input: AttachmentInspectionInput| async move {
                let mut report = AttachmentSecurityReport::default();
                if input.bytes.windows(8).any(|bytes| bytes == b"infected") {
                    report.push(AttachmentFinding {
                        kind: AttachmentThreatKind::MalwareDetected,
                        level: AttachmentRiskLevel::Blocked,
                        detector: "test.scanner".to_owned(),
                        summary: "Infected".to_owned(),
                        detail: None,
                    });
                }
                Ok(report)
            },
        ))
        .leak();
    provide_context(extensions);
    ui::appearance::apply(prefs);
    provide_context(Residency::start(store, prefs, nav));
    provide_context(MailAlerts::start(store, prefs, nav));
    // The catalog lives on the engine's thread, not on the test's.
    on_host_event("mail", move |letters| {
        let messages = serde_json::from_str(letters.as_str().unwrap()).unwrap();
        CATALOG.with_borrow_mut(|catalog| {
            catalog.messages = messages;
            catalog.revision += 1;
        });
        store.apply(Event::AttachmentIndexChanged);
    });
    on_host_event("old-mail", move |batches| {
        let batches = u32::try_from(batches.as_u64().unwrap()).unwrap();
        OLD_MAIL.with_borrow_mut(|old| old.batches = batches);
        spawn(store.load_archive_progress(vec![ACCOUNT]));
    });
    on_host_event("old-mail-slow", move |_| {
        OLD_MAIL.with_borrow_mut(|old| old.slow = true);
    });
    on_host_event("old-mail-failures", move |count| {
        let count = u32::try_from(count.as_u64().unwrap()).unwrap();
        OLD_MAIL.with_borrow_mut(|old| old.failures = count);
    });
    let counts = signal(SharedString::default());
    on_host_event("count-queries", move |_| {
        CATALOG.with_borrow_mut(|catalog| {
            catalog.results = 0;
            catalog.scans = 0;
        });
    });
    on_host_event("report-queries", move |_| {
        counts.set(CATALOG.with_borrow(|catalog| {
            SharedString::from(format!(
                "Result pages: {}, scans: {}",
                catalog.results, catalog.scans
            ))
        }));
    });
    on_host_event("modern", move |_| {
        CATALOG.with_borrow_mut(|catalog| catalog.modern = true)
    });
    on_host_event("fail-results", move |_| {
        CATALOG.with_borrow_mut(|catalog| catalog.fail_results = true);
    });
    on_host_event("install-refresh", move |_| {
        extensions
            .register_slot(
                crate::extensions::SlotId::AttachmentToolbar,
                ExtensionId::new("test.refresh"),
                0,
                move || {
                    let context = crate::extensions::use_attachment_context().unwrap();
                    on_host_event("retry-results", move |_| {
                        CATALOG.with_borrow_mut(|catalog| catalog.fail_results = false);
                        counts.set(
                            if context.request_refresh() {
                                "Dispatched"
                            } else {
                                "Busy"
                            }
                            .into(),
                        );
                    });
                    view()
                },
            )
            .leak();
    });
    on_host_event("delay-results", move |_| {
        CATALOG.with_borrow_mut(|catalog| catalog.delay_next_page = true);
        store.apply(Event::AttachmentChanged {
            change: AttachmentChange::Retention,
        });
    });
    on_host_event("usage", move |_| {
        store.apply(Event::AttachmentChanged {
            change: AttachmentChange::RecentUsage,
        });
    });
    on_host_event("legacy-usage", move |_| {
        store.apply(Event::AttachmentUsageChanged)
    });
    on_host_event("other-account", move |_| {
        nav.select_attachment_account(Some(AccountId::new(2)));
    });
    on_host_event("replace-source", move |_| {
        let mut account = store
            .accounts()
            .into_iter()
            .find(|a| a.id == ACCOUNT)
            .unwrap();
        account.settings = Some(ServerSettings::Graph(fluxmail_proto::GraphSettings {
            mailbox: Some(EmailAddress::parse("delegated@example.org").unwrap()),
        }));
        store.apply(Event::AccountUpdated(account));
    });
    on_host_event("forget-source", move |_| {
        CATALOG.with_borrow_mut(|catalog| {
            catalog.messages.retain(|(message, _)| *message != 1);
            catalog.revision += 1;
        });
        store.apply(Event::AccountRemoved { id: ACCOUNT });
    });
    on_host_event("shared-cache", move |_| {
        store.apply(Event::AccountAdded(Account {
            id: AccountId::new(2),
            display_name: "Other".to_owned(),
            address: EmailAddress::parse("other@example.org").unwrap(),
            settings: Some(ServerSettings::Gmail(GmailSettings::default())),
            sync_interval_secs: None,
        }));
        CATALOG.with_borrow_mut(|catalog| {
            catalog.other_account_message = Some(2);
            catalog.cached.push((1, "0".into()));
            catalog.revision += 1;
        });
        nav.select_attachment_account(Some(ACCOUNT));
    });
    let preview = stored(None);
    on_host_event("start-range", move |indexed| {
        let message = MessageId::new(2);
        let part = PartId("0".into());
        let range = Some((0, 4));
        let query = if indexed.as_bool() == Some(true) {
            Query::IndexedAttachment {
                message,
                part,
                generation: 1,
                range,
            }
        } else {
            Query::Attachment {
                message,
                part,
                range,
            }
        };
        preview.replace(Some(spawn(store.query_raw(query))));
    });
    on_host_event("cancel-range", move |_| {
        preview.replace(None).unwrap().cancel();
    });
    let import = stored(None);
    on_host_event("start-import", move |_| {
        import.replace(Some(spawn(store.fetch_for_compose(
            MessageId::new(1),
            PartId("0".into()),
            Some(1),
        ))));
    });
    on_host_event("cancel-import", move |_| {
        import.replace(None).unwrap().cancel();
    });
    on_host_event("arrive", move |_| CATALOG.with_borrow_mut(Catalog::arrive));
    on_host_event("undescribed", move |letters| {
        let messages = serde_json::from_str(letters.as_str().unwrap()).unwrap();
        CATALOG.with_borrow_mut(|catalog| catalog.undescribed = messages);
        store.apply(Event::AttachmentIndexChanged);
    });
    on_host_event("scan-time", move |millis| {
        let time = Duration::from_millis(millis.as_i64().unwrap().try_into().unwrap());
        CATALOG.with_borrow_mut(|catalog| catalog.scan_time = time);
    });
    on_host_event("body-stored", move |_| {
        CATALOG.with_borrow_mut(|catalog| catalog.revision += 1);
        store.apply(Event::AttachmentIndexChanged);
    });
    on_host_event("arrive-between-pages", move |_| {
        CATALOG.with_borrow_mut(|catalog| catalog.arrivals = vec![1, 1]);
    });
    on_host_event("lose", move |id| {
        let id = id.as_i64().unwrap();
        CATALOG.with_borrow_mut(|catalog| {
            catalog.messages.retain(|(message, _)| *message != id);
            catalog.revision += 1;
        });
    });
    on_host_event("delay-validation", move |_| {
        CATALOG.with_borrow_mut(|catalog| catalog.delay_validation = true);
    });
    // Same message and part numbers, different MIME generation. As when a
    // sync notification has not reached the attachment center yet.
    on_host_event("replace", move |id| {
        let id = id.as_i64().unwrap();
        CATALOG.with_borrow_mut(|catalog| {
            catalog.replaced = Some(id);
            catalog.cached.retain(|(message, _)| *message != id);
            if let Some((_, names)) = catalog
                .messages
                .iter_mut()
                .find(|(message, _)| *message == id)
            {
                *names = vec!["replacement.txt".into()];
            }
            catalog.revision += 1;
        });
    });
    on_host_event("remove", move |id| {
        let id = id.as_i64().unwrap();
        CATALOG.with_borrow_mut(|catalog| {
            catalog.messages.retain(|(message, _)| *message != id);
            catalog.revision += 1;
        });
        store.apply(Event::MessagesRemoved {
            ids: vec![MessageId::new(id)],
        });
    });
    on_host_event("offline", move |_| {
        CATALOG.with_borrow_mut(|catalog| catalog.offline = true);
    });
    on_host_event("online", move |_| {
        CATALOG.with_borrow_mut(|catalog| catalog.offline = false);
    });
    on_host_event("retry-sync", move |_| store.retry_sync(ACCOUNT));
    on_host_event("authorized", move |_| {
        store.apply(Event::AuthorizationCompleted {
            account: ACCOUNT,
            provider: fluxmail_proto::OAuthProvider::Google,
        });
    });
    on_host_event("other-idle", move |_| {
        store.apply(Event::SyncStateChanged(AccountSync {
            account: AccountId::new(2),
            state: SyncState::Idle,
            retry_at: None,
        }));
    });
    on_host_event("sync", move |outcome| {
        let failed = |kind| SyncState::Failed(Failure::new(kind, "scripted"));
        let state = match outcome.as_str().unwrap() {
            "refused" => failed(FailureKind::Unauthenticated),
            "offline" => failed(FailureKind::Unavailable),
            "syncing" => SyncState::Syncing,
            _ => SyncState::Idle,
        };
        store.apply(Event::SyncStateChanged(AccountSync {
            account: ACCOUNT,
            state,
            retry_at: None,
        }));
    });
    on_host_event("hide-center", move |_| nav.activate(Tab::Mail));
    on_host_event("show-center", move |_| nav.activate(Tab::Attachments));
    on_host_event("close-center", move |_| nav.close(Tab::Attachments));
    app_window()
        .id("main")
        .attributes(ui::appearance::window_attributes(prefs))
        .content(move || {
            view()
                .flex_1()
                .child(when(
                    move || store.load() == Load::Ready,
                    move || {
                        if is_desktop() {
                            pages::workbench_surface().into_element()
                        } else {
                            pages::attachment_center_with_picker(nav).into_element()
                        }
                    },
                ))
                .child(when(
                    move || !counts.get().is_empty(),
                    move || ui::caption(move || counts.get()),
                ))
                .child(ui::notification_layer(store.notifications(), None))
        })
}

/// The attachment center over `letters`, each a message's id and files.
fn center(letters: &[(i64, &[&str])]) -> Result<Headless, String> {
    let mut config = EngineConfig {
        viewport: Size::new(px(1400.0), px(800.0)),
        clock: Clock::manual(SystemTime::UNIX_EPOCH),
        ..EngineConfig::new(Root::of::<Fixture>().translations(crate::i18n::translations()))
    };
    config.environment.os = Os::Linux;
    config.environment.idiom = Idiom::Desktop;
    let mut app = Headless::start(config).unwrap();
    app.wait_for(CENTER)?;
    app.send_host_event("mail", serde_json::to_string(letters).unwrap().into())?;
    app.press(CENTER)?;
    app.wait_for("id:attachment-select-all")?;
    app.run_for(Duration::from_millis(500))?;
    Ok(app)
}

fn send(app: &mut Headless, event: &str) -> Result<(), String> {
    app.send_host_event(event, nsh_core::JsonValue::Null)
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// Waits until the last thing the app focused is `selector`.
fn focused(app: &mut Headless, selector: &str) -> Result<(), String> {
    app.wait_until(selector, GONE, |screen| {
        let Ok(id) = screen.id(selector) else {
            return false;
        };
        screen
            .commands()
            .iter()
            .rfind(|(_, command)| matches!(command, HostCommand::Focus))
            .is_some_and(|(target, _)| *target == id)
    })
}

fn preview(name: &str) -> String {
    format!("role:button[Preview {name}]")
}

#[test]
fn phone_details_close_when_sync_removes_the_file_but_another_row_remains() {
    let mut config = EngineConfig {
        viewport: Size::new(px(390.0), px(844.0)),
        clock: Clock::manual(SystemTime::UNIX_EPOCH),
        ..EngineConfig::new(Root::of::<Fixture>().translations(crate::i18n::translations()))
    };
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(config).unwrap();
    app.wait_for("id:attachment-select-mode").unwrap();
    app.send_host_event("mail", r#"[[2, ["gone.txt"]], [1, ["kept.txt"]]]"#.into())
        .unwrap();
    app.wait_for("gone.txt").unwrap();
    app.press("id:attachment-select-mode").unwrap();
    app.press("role:button[Details for gone.txt]").unwrap();
    app.wait_for("role:dialog[Details]").unwrap();
    app.send_host_event("remove", 2.into()).unwrap();
    app.wait_for_gone("role:dialog[Details]", GONE).unwrap();
    app.wait_for_gone("gone.txt", GONE).unwrap();
    app.wait_for("kept.txt").unwrap();
}

#[test]
fn a_batch_outlives_the_tab_it_was_started_in() {
    let output = tempdir().unwrap();
    let mut app = center(&[(2, &["slow-plan.txt"]), (1, &["slow-notes.txt"])]).unwrap();
    app.press("id:attachment-select-all").unwrap();
    app.on_open_dialog(vec![output.path().to_owned()]).unwrap();
    app.press("id:attachment-save-selected").unwrap();
    app.wait_for(PROGRESS).unwrap();
    send(&mut app, "close-center").unwrap();
    app.wait_for_gone("id:attachment-center", GONE).unwrap();
    app.wait_for("Saved 2 attachments").unwrap();
    assert_eq!(names(output.path()), ["slow-notes.txt", "slow-plan.txt"]);
}

#[test]
fn a_single_save_outlives_the_tab_it_was_started_in() {
    let output = tempdir().unwrap();
    let path = output.path().join("plan.txt");
    let mut app = center(&[(1, &["slow-plan.txt"])]).unwrap();
    app.on_save_dialog(Some(path.clone())).unwrap();
    app.press("role:button[Save slow-plan.txt]").unwrap();
    send(&mut app, "close-center").unwrap();
    assert!(!path.exists());
    app.wait_for("Saved plan.txt").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), content("slow-plan.txt"));
}

#[test]
fn cancelling_a_batch_keeps_the_files_that_are_done() {
    let output = tempdir().unwrap();
    let mut app = center(&[
        (3, &["first.txt"]),
        (2, &["slow-second.txt"]),
        (1, &["third.txt"]),
    ])
    .unwrap();
    app.press("id:attachment-select-all").unwrap();
    app.on_open_dialog(vec![output.path().to_owned()]).unwrap();
    app.press("id:attachment-save-selected").unwrap();
    app.wait_for("Saved 1 of 3").unwrap();
    app.press("id:attachment-save-cancel").unwrap();
    app.wait_for("Stopping after this file…").unwrap();
    app.wait_for("Stopped. Attachments saved: 2 of 3.").unwrap();
    app.wait_for_gone(PROGRESS, GONE).unwrap();
    // The selection is back in the place the progress had.
    app.wait_for("3 selected").unwrap();
    assert_eq!(names(output.path()), ["first.txt", "slow-second.txt"]);
    app.wait_for("Unsaved files from the last batch · 1")
        .unwrap();
    app.on_open_dialog(Vec::new()).unwrap();
    app.press("id:attachment-retry-save").unwrap();
    app.wait_for("id:attachment-retry-save").unwrap();
    app.on_open_dialog(vec![output.path().to_owned()]).unwrap();
    app.press("id:attachment-retry-save").unwrap();
    app.wait_for("Saved 1 attachment").unwrap();
    app.wait_for_gone("id:attachment-retry-save", GONE).unwrap();
    assert_eq!(
        names(output.path()),
        ["first.txt", "slow-second.txt", "third.txt"]
    );
    app.wait_for("3 selected").unwrap();
}

#[test]
fn retry_skips_files_already_saved_individually_and_new_versions() {
    let output = tempdir().unwrap();
    let mut app = center(&[(3, &["a.txt"]), (2, &["b.txt"]), (1, &["c.txt"])]).unwrap();
    app.press("id:attachment-select-all").unwrap();
    send(&mut app, "offline").unwrap();
    app.on_open_dialog(vec![output.path().to_owned()]).unwrap();
    app.press("id:attachment-save-selected").unwrap();
    app.wait_for("Unsaved files from the last batch · 3")
        .unwrap();
    // The error queue keeps the first failure visible until dismissed.
    app.wait_for("Attachments saved: 0 of 3.").unwrap();
    app.press("role:button[Dismiss notification]").unwrap();
    app.wait_for_gone("Attachments saved: 0 of 3.", GONE)
        .unwrap();
    send(&mut app, "online").unwrap();
    app.on_save_dialog(Some(output.path().join("a.txt")))
        .unwrap();
    app.press("role:button[Save a.txt]").unwrap();
    app.wait_for("Unsaved files from the last batch · 2")
        .unwrap();
    app.send_host_event("replace", 2.into()).unwrap();
    app.on_open_dialog(vec![output.path().to_owned()]).unwrap();
    app.press("id:attachment-retry-save").unwrap();
    app.wait_for("Attachments saved: 1 of 2. No longer available: 1.")
        .unwrap();
    app.wait_for_gone("id:attachment-retry-save", GONE).unwrap();
    assert_eq!(names(output.path()), ["a.txt", "c.txt"]);
}

#[test]
fn account_switch_forgets_the_previous_batch_even_if_it_finishes_late() {
    let output = tempdir().unwrap();
    let mut app = center(&[(2, &["other.txt"]), (1, &["slow-first.txt", "last.txt"])]).unwrap();
    send(&mut app, "shared-cache").unwrap();
    app.wait_for_gone(&preview("other.txt"), GONE).unwrap();
    app.press("id:attachment-select-all").unwrap();
    app.wait_for("2 selected").unwrap();
    app.on_open_dialog(vec![output.path().to_owned()]).unwrap();
    app.press("id:attachment-save-selected").unwrap();
    app.wait_for(PROGRESS).unwrap();
    app.run_for(DOWNLOAD / 3).unwrap();
    app.press("id:attachment-save-cancel").unwrap();
    send(&mut app, "other-account").unwrap();
    app.wait_for(&preview("other.txt")).unwrap();
    app.wait_for("Stopped. Attachments saved: 1 of 2.").unwrap();
    app.wait_for_gone(PROGRESS, GONE).unwrap();
    assert!(!app.shows("Retry unsaved files…"));
    assert_eq!(names(output.path()), ["slow-first.txt"]);
}

#[test]
fn stopping_during_an_approved_group_finishes_only_the_current_file() {
    let output = tempdir().unwrap();
    let mut app = center(&[(1, &["infected-a.txt", "infected-b.txt", "infected-c.txt"])]).unwrap();
    app.answer_dialogs_myself();
    app.press("id:attachment-select-all").unwrap();
    app.on_open_dialog(vec![output.path().to_owned()]).unwrap();
    app.press("id:attachment-save-selected").unwrap();
    app.wait_until("security question", GONE, |screen| {
        !screen.dialogs().is_empty()
    })
    .unwrap();
    send(&mut app, "delay-validation").unwrap();
    app.answer_dialog(DialogAnswer::Press("Save anyway".into()))
        .unwrap();
    app.run_for(DOWNLOAD / 3).unwrap();
    app.press("id:attachment-save-cancel").unwrap();
    app.wait_for("Stopped. Attachments saved: 1 of 3.").unwrap();
    assert_eq!(names(output.path()), ["infected-a.txt"]);
}

#[test]
fn a_group_rechecks_each_original_after_the_security_question() {
    let output = tempdir().unwrap();
    let mut app = center(&[(2, &["infected-a.txt"]), (1, &["infected-b.txt"])]).unwrap();
    app.answer_dialogs_myself();
    app.press("id:attachment-select-all").unwrap();
    app.on_open_dialog(vec![output.path().to_owned()]).unwrap();
    app.press("id:attachment-save-selected").unwrap();
    app.wait_until("security question", GONE, |screen| {
        !screen.dialogs().is_empty()
    })
    .unwrap();
    app.send_host_event("replace", 2.into()).unwrap();
    app.answer_dialog(DialogAnswer::Press("Save anyway".into()))
        .unwrap();
    app.wait_for("Attachments saved: 1 of 2.").unwrap();
    assert_eq!(names(output.path()), ["infected-b.txt"]);
}

#[test]
fn a_cancelled_batch_asks_about_no_more_files() {
    let output = tempdir().unwrap();
    // As many as one question covers. The last one is still on its way.
    let files: Vec<_> = (0..16)
        .map(|i| format!("{}infected-{i}.txt", if i == 15 { "slow-" } else { "" }))
        .collect();
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    let mut app = center(&[(1, &files)]).unwrap();
    app.answer_dialogs_myself();
    app.press("id:attachment-select-all").unwrap();
    app.on_open_dialog(vec![output.path().to_owned()]).unwrap();
    app.press("id:attachment-save-selected").unwrap();
    app.wait_for(PROGRESS).unwrap();
    app.run_for(DOWNLOAD / 3).unwrap();
    app.press("id:attachment-save-cancel").unwrap();
    app.wait_for("Stopped. Attachments saved: 0 of 16.")
        .unwrap();
    assert!(app.pending_dialog().is_none());
    assert!(names(output.path()).is_empty());
}

#[test]
fn a_batch_can_be_followed_and_cancelled_while_nothing_matches() {
    let output = tempdir().unwrap();
    let mut app = center(&[(2, &["slow-plan.txt"]), (1, &["slow-notes.txt"])]).unwrap();
    app.press("id:attachment-select-all").unwrap();
    app.on_open_dialog(vec![output.path().to_owned()]).unwrap();
    app.press("id:attachment-save-selected").unwrap();
    app.wait_for(PROGRESS).unwrap();
    app.type_text("id:attachment-search", "zebra").unwrap();
    app.wait_for("No matching attachments").unwrap();
    app.wait_for(PROGRESS).unwrap();
    app.press("id:attachment-save-cancel").unwrap();
    app.wait_for("Stopped. Attachments saved: 1 of 2.").unwrap();
    app.wait_for_gone(PROGRESS, GONE).unwrap();
    assert_eq!(names(output.path()), ["slow-plan.txt"]);
}

#[test]
fn single_saves_and_a_batch_do_not_wait_for_each_other() {
    let output = tempdir().unwrap();
    let mut app = center(&[
        (3, &["slow-film.txt"]),
        (2, &["note.txt"]),
        (1, &["slow-a.txt", "b.txt"]),
    ])
    .unwrap();
    let film = output.path().join("film.txt");
    let note = output.path().join("note.txt");
    app.on_save_dialog(Some(film.clone())).unwrap();
    app.press("role:button[Save slow-film.txt]").unwrap();
    app.on_save_dialog(Some(note.clone())).unwrap();
    app.press("role:button[Save note.txt]").unwrap();
    app.wait_for("Saved note.txt").unwrap();
    assert_eq!(std::fs::read(&note).unwrap(), content("note.txt"));
    assert!(!film.exists(), "the short file waited for the long one");
    let batch = tempdir().unwrap();
    app.on_open_dialog(vec![batch.path().to_owned()]).unwrap();
    app.press("id:attachment-save-group").unwrap();
    app.wait_for(PROGRESS).unwrap();
    app.wait_for("Saved 2 attachments").unwrap();
    assert_eq!(names(batch.path()), ["b.txt", "slow-a.txt"]);
    assert_eq!(std::fs::read(&film).unwrap(), content("slow-film.txt"));
}

#[test]
fn every_row_keeps_its_actions_in_one_place_and_previews_from_any_column() {
    let mut app = center(&[(2, &["a.txt", "b.txt"]), (1, &["note.txt"])]).unwrap();
    let screen = app.screen();
    let left = |selector: &str| screen.layout(selector).unwrap().unwrap().bounds.left();
    let original = left("id:attachment-original");
    let save = left("id:attachment-save-group");
    assert!(original < save);
    for row in 0..3 {
        assert_eq!(
            left(&format!("id:attachment-original-file >> nth={row}")),
            original
        );
        assert_eq!(left(&format!("id:attachment-save-file >> nth={row}")), save);
    }
    let button = screen.layout(&preview("note.txt")).unwrap().unwrap().bounds;
    let size = screen
        .layout(&format!("{} >> text:/ B$/", preview("note.txt")))
        .unwrap()
        .unwrap()
        .bounds;
    assert!(size.left() > button.left() && size.right() <= button.right());
    // A double click: the first selects the row, the second opens it.
    let column = format!("{} >> text:/ B$/", preview("note.txt"));
    app.press(&column).unwrap();
    app.press(&column).unwrap();
    app.wait_for("Contents of note.txt").unwrap();
}

#[test]
fn saving_over_a_file_replaces_it() {
    let output = tempdir().unwrap();
    let path = output.path().join("note.txt");
    std::fs::write(&path, "An older note that is longer than the new one").unwrap();
    let mut app = center(&[(1, &["note.txt"])]).unwrap();
    app.on_save_dialog(Some(path.clone())).unwrap();
    app.press("role:button[Save note.txt]").unwrap();
    app.wait_for("Saved note.txt").unwrap();
    assert_eq!(names(output.path()), ["note.txt"]);
    assert_eq!(std::fs::read(&path).unwrap(), content("note.txt"));
}

#[test]
fn new_mail_does_not_fail_a_batch_and_lost_files_are_counted() {
    let output = tempdir().unwrap();
    let mut app = center(&[(3, &["a.txt"]), (2, &["slow-b.txt"]), (1, &["c.txt"])]).unwrap();
    app.press("id:attachment-select-all").unwrap();
    app.wait_for("3 selected").unwrap();
    send(&mut app, "arrive").unwrap();
    app.on_open_dialog(vec![output.path().to_owned()]).unwrap();
    app.press("id:attachment-save-selected").unwrap();
    app.wait_for("Saved 1 of 3").unwrap();
    send(&mut app, "arrive").unwrap();
    app.wait_for("Saved 3 attachments").unwrap();
    assert_eq!(names(output.path()), ["a.txt", "c.txt", "slow-b.txt"]);

    let rest = tempdir().unwrap();
    app.send_host_event("lose", 1.into()).unwrap();
    app.on_open_dialog(vec![rest.path().to_owned()]).unwrap();
    app.press("id:attachment-save-selected").unwrap();
    app.wait_for("Attachments saved: 2 of 3. No longer available: 1.")
        .unwrap();
    assert_eq!(names(rest.path()), ["a.txt", "slow-b.txt"]);
    app.wait_for("2 selected").unwrap();
}

#[test]
fn saving_one_selected_message_does_not_page_through_newer_mail() {
    let output = tempdir().unwrap();
    let selected = ["slow-report.txt", "summary.txt"];
    let mut app = center(&[(1004, &selected)]).unwrap();
    app.press("id:attachment-select-all").unwrap();
    app.wait_for("2 selected").unwrap();
    let letters: Vec<_> = (1..=2004)
        .rev()
        .map(|id| {
            let files: &[&str] = if id == 1004 {
                &selected
            } else if id == 2004 {
                &["newest.txt"]
            } else {
                &["other.txt"]
            };
            (id, files)
        })
        .collect();
    app.send_host_event("mail", serde_json::to_string(&letters).unwrap().into())
        .unwrap();
    app.wait_for(&preview("newest.txt")).unwrap();
    app.wait_for("2 selected").unwrap();
    app.run_for(SEARCH).unwrap();
    send(&mut app, "count-queries").unwrap();
    app.on_open_dialog(vec![output.path().to_owned()]).unwrap();
    app.press("id:attachment-save-selected").unwrap();
    app.wait_for(PROGRESS).unwrap();
    app.run_for(DOWNLOAD / 3).unwrap();
    send(&mut app, "report-queries").unwrap();
    app.wait_for("Result pages: 1, scans: 0").unwrap();
    app.wait_for("Saved 2 attachments").unwrap();
    assert_eq!(names(output.path()), selected);
    for name in selected {
        assert_eq!(
            std::fs::read(output.path().join(name)).unwrap(),
            content(name)
        );
    }
}

#[test]
fn passes_over_all_pages_start_again_when_mail_arrives_between_them() {
    let output = tempdir().unwrap();
    let files: Vec<_> = (0..60).map(|i| format!("file-{i}.txt")).collect();
    let files: Vec<[&str; 1]> = files.iter().map(|name| [name.as_str()]).collect();
    let letters: Vec<(i64, &[&str])> = (1..).zip(files.iter().map(|f| f.as_slice())).collect();
    let mut app = center(&letters).unwrap();
    send(&mut app, "arrive-between-pages").unwrap();
    app.press("id:attachment-select-all").unwrap();
    // Mail came twice, and all of it is part of what "all" means now.
    app.wait_for("62 selected").unwrap();
    send(&mut app, "arrive-between-pages").unwrap();
    app.on_open_dialog(vec![output.path().to_owned()]).unwrap();
    app.press("id:attachment-save-selected").unwrap();
    app.wait_for("Saved 62 attachments").unwrap();
    assert_eq!(names(output.path()).len(), 62);
}

#[test]
fn an_applied_attachment_preset_and_its_open_editor_leave_with_the_source() {
    for action in ["other-account", "forget-source", "replace-source"] {
        let mut app = center(&[(1, &["quote.txt", "price.txt"]), (2, &["other.txt"])]).unwrap();
        send(&mut app, "shared-cache").unwrap();
        app.wait_for_gone(&preview("other.txt"), GONE).unwrap();
        app.type_text("id:attachment-search", "quote from:buyer")
            .unwrap();
        app.wait_for_gone(&preview("price.txt"), GONE).unwrap();
        app.press("id:attachment-presets").unwrap();
        app.wait_for("label:Filter name").unwrap();
        app.type_text("label:Filter name", "Private").unwrap();
        app.press("id:attachment-preset-save").unwrap();
        app.wait_for_gone("id:attachment-preset-save", GONE)
            .unwrap();
        app.clear("id:attachment-search").unwrap();
        app.wait_for(&preview("price.txt")).unwrap();
        app.press("id:attachment-presets").unwrap();
        let apply = "role:button[Apply “Private”]";
        app.wait_for(apply).unwrap();
        app.press(apply).unwrap();
        app.wait_for_gone(&preview("price.txt"), GONE).unwrap();
        app.press("id:attachment-filters").unwrap();
        app.wait_for("id:attachment-filter-reset").unwrap();
        send(&mut app, action).unwrap();
        app.wait_for_gone("id:attachment-filter-reset", GONE)
            .unwrap();
        app.wait_for(&preview(if action == "replace-source" {
            "price.txt"
        } else {
            "other.txt"
        }))
        .unwrap();
        app.press("id:attachment-presets").unwrap();
        app.wait_for("id:attachment-preset-save").unwrap();
        assert!(!app.screen().matches(apply).unwrap());
    }
}

#[test]
fn another_account_takes_the_rows_away_while_a_search_term_is_unfinished() {
    let mut app = center(&[(1, &["quote.txt"]), (2, &["other.txt"])]).unwrap();
    send(&mut app, "shared-cache").unwrap();
    app.wait_for_gone(&preview("other.txt"), DOWNLOAD).unwrap();
    app.type_text("id:attachment-search", "from:").unwrap();
    app.run_for(SEARCH).unwrap();
    assert!(app.screen().matches(&preview("quote.txt")).unwrap());
    send(&mut app, "other-account").unwrap();
    app.run_for(SEARCH).unwrap();
    assert!(!app.screen().matches(&preview("quote.txt")).unwrap());
}

#[test]
fn a_search_term_still_being_typed_keeps_the_rows_and_their_selection() {
    let mut app = center(&[(1, &["quote.txt"])]).unwrap();
    app.press("id:attachment-select-file").unwrap();
    app.wait_for("id:attachment-send-selected").unwrap();
    app.type_text("id:attachment-search", "is:").unwrap();
    app.run_for(SEARCH).unwrap();
    assert!(app.screen().matches(&preview("quote.txt")).unwrap());
    assert!(app.screen().matches("id:attachment-send-selected").unwrap());
}

#[test]
fn refreshing_today_after_midnight_explains_an_expired_end_date() {
    let mut app = center(&[(1, &["quote.txt"])]).unwrap();
    let conflict = "Dates don’t overlap the selected period. Choose All time or change the dates.";
    app.press("role:button[Date range: All time]").unwrap();
    app.press("role:menuitemradio[Today]").unwrap();
    app.type_text("id:attachment-search", "before:1970-01-01")
        .unwrap();
    app.run_for(SEARCH).unwrap();
    app.wait_for(&preview("quote.txt")).unwrap();
    assert!(!app.shows(conflict));

    app.fast_forward(Duration::from_secs(86_400)).unwrap();
    app.press("id:attachment-refresh").unwrap();
    app.wait_for(conflict).unwrap();
    app.wait_for_gone(&preview("quote.txt"), GONE).unwrap();

    app.press("role:button[Date range: Today]").unwrap();
    app.press("role:menuitemradio[All time]").unwrap();
    app.wait_for(&preview("quote.txt")).unwrap();
    assert!(!app.shows(conflict));
}

#[test]
fn a_search_keeps_the_old_rows_until_the_new_ones_are_here() {
    let mut app = center(&[(2, &["plan.txt"]), (1, &["quote.txt"])]).unwrap();
    app.type_text("id:attachment-search", "quote").unwrap();
    app.run_for(SEARCH / 2).unwrap();
    app.wait_for(&preview("plan.txt")).unwrap();
    assert!(app.shows("2 attachments"));
    app.wait_for_gone(&preview("plan.txt"), GONE).unwrap();
    assert!(app.shows("1 attachment"));
    app.wait_for(&preview("quote.txt")).unwrap();
    // No match is an answer too: it stays while the next one is looked up.
    app.type_text("id:attachment-search", "zebra").unwrap();
    app.wait_for("No matching attachments").unwrap();
    app.type_text("id:attachment-search", "s").unwrap();
    app.run_for(SEARCH / 2).unwrap();
    assert!(app.shows("No matching attachments"));
    app.clear("id:attachment-search").unwrap();
    app.wait_for(&preview("plan.txt")).unwrap();
}

#[test]
fn the_keyboard_walks_selects_and_previews() {
    let mut app = center(&[
        (3, &["a.txt"]),
        (2, &["b1.txt", "b2.txt", "b3.txt", "b4.txt", "b5.txt"]),
        (1, &["c.txt"]),
    ])
    .unwrap();
    app.press_key("ctrl+f").unwrap();
    app.press_key("down").unwrap();
    focused(&mut app, &preview("a.txt")).unwrap();
    app.wait_for("1 selected").unwrap();
    // A letter's row stands for all of its files; Left and Right fold it.
    app.press_key("down").unwrap();
    focused(&mut app, "id:attachment-group").unwrap();
    app.wait_for("5 selected").unwrap();
    app.press_key("left").unwrap();
    app.wait_for_gone(&preview("b1.txt"), GONE).unwrap();
    app.press_key("right").unwrap();
    app.wait_for(&preview("b1.txt")).unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("5 selected", GONE).unwrap();
    app.press_key("down").unwrap();
    app.press_key("down").unwrap();
    app.press_key("up").unwrap();
    focused(&mut app, &preview("b1.txt")).unwrap();

    app.press("id:attachment-more").unwrap();
    focused(&mut app, &preview("b4.txt")).unwrap();

    // The download changes the row behind the preview.
    app.press_key("enter").unwrap();
    app.wait_for("Contents of b4.txt").unwrap();
    app.run_for(Duration::from_millis(500)).unwrap();
    app.clear_commands();
    app.press_key("escape").unwrap();
    app.wait_for_gone("Contents of b4.txt", GONE).unwrap();
    focused(&mut app, &preview("b4.txt")).unwrap();
    // The rebuilt row is the one that Space goes to.
    app.press_key("space").unwrap();
    app.wait_for("Contents of b4.txt").unwrap();
    app.clear_commands();
    app.press_key("space").unwrap();
    app.wait_for_gone("Contents of b4.txt", GONE).unwrap();
    focused(&mut app, &preview("b4.txt")).unwrap();
    app.press_key("down").unwrap();
    focused(&mut app, &preview("b5.txt")).unwrap();

    // The focused row's message goes: its neighbour takes over.
    app.press_key("down").unwrap();
    focused(&mut app, &preview("c.txt")).unwrap();
    app.send_host_event("remove", 1.into()).unwrap();
    app.wait_for_gone(&preview("c.txt"), GONE).unwrap();
    focused(&mut app, &preview("b5.txt")).unwrap();
}

#[test]
fn space_forgets_a_file_that_left_with_the_focus() {
    let mut app = center(&[(1, &["a.txt"])]).unwrap();
    app.press_key("ctrl+f").unwrap();
    app.press_key("down").unwrap();
    focused(&mut app, &preview("a.txt")).unwrap();
    // No neighbour is left to take the focus.
    app.send_host_event("remove", 1.into()).unwrap();
    app.wait_for_gone(&preview("a.txt"), GONE).unwrap();
    app.send_host_event("mail", r#"[[2, ["b.txt"]]]"#.into())
        .unwrap();
    app.wait_for(&preview("b.txt")).unwrap();
    app.press_key("ctrl+f").unwrap();
    // Tab through the toolbar, including the saved filters button, and
    // the sortable columns without using Down to set the list cursor.
    for _ in 0..10 {
        app.press_key("tab").unwrap();
    }
    app.press_key("space").unwrap();
    app.wait_for("1 selected").unwrap();
    app.wait_for("role:checkbox[Select b.txt]").unwrap();
}

#[test]
fn the_header_keeps_the_keyboard_through_a_batch() {
    let output = tempdir().unwrap();
    let mut app = center(&[(2, &["slow-plan.txt"]), (1, &["slow-notes.txt"])]).unwrap();
    app.on_open_dialog(vec![output.path().to_owned()]).unwrap();
    app.press_key("ctrl+f").unwrap();
    app.press_key("down").unwrap();
    app.wait_for("1 selected").unwrap();
    app.press_key("down").unwrap();
    app.press_key("shift+up").unwrap();
    app.wait_for("2 selected").unwrap();
    // Checkbox, two columns to sort by, Clear, Save selected.
    for _ in 0..5 {
        app.press_key("shift+tab").unwrap();
    }
    app.press_key("enter").unwrap();
    app.wait_for(PROGRESS).unwrap();
    focused(&mut app, "id:attachment-save-cancel").unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("Stopped. Attachments saved: 1 of 2.").unwrap();
    focused(&mut app, "id:attachment-select-all").unwrap();
    app.press_key("space").unwrap();
    app.wait_for_gone("2 selected", GONE).unwrap();
}

#[test]
fn a_row_keeps_the_keyboard_while_its_file_is_saved() {
    let output = tempdir().unwrap();
    let path = output.path().join("plan.txt");
    let mut app = center(&[(2, &["slow-plan.txt"]), (1, &["b.txt"])]).unwrap();
    app.on_save_dialog(Some(path.clone())).unwrap();
    app.press_key("ctrl+f").unwrap();
    app.press_key("down").unwrap();
    focused(&mut app, &preview("slow-plan.txt")).unwrap();
    // Open original message, Save.
    app.press_key("tab").unwrap();
    app.press_key("tab").unwrap();
    app.press_key("enter").unwrap();
    // Pressed again while it runs, it saves nothing more.
    app.press_key("enter").unwrap();
    app.press_key("down").unwrap();
    focused(&mut app, &preview("b.txt")).unwrap();
    assert!(!path.exists(), "the file was saved before the arrow key");
    app.wait_for("Saved plan.txt").unwrap();
    assert_eq!(names(output.path()), ["plan.txt"]);
}

#[test]
fn a_previewed_file_is_saved_without_a_second_download() {
    let output = tempdir().unwrap();
    let path = output.path().join("copy.txt");
    let mut app = center(&[(1, &["note.txt"])]).unwrap();
    app.wait_for("9 B").unwrap();
    app.press(&preview("note.txt")).unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("Contents of note.txt").unwrap();
    // The row learns the real size from the download.
    app.wait_for("id:attachment-center >> text:20 B").unwrap();
    send(&mut app, "offline").unwrap();
    app.on_save_dialog(Some(path.clone())).unwrap();
    app.press("role:button[Save as…]").unwrap();
    app.wait_for("Saved copy.txt").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), content("note.txt"));
}

#[test]
fn a_replaced_original_cannot_overwrite_a_destination_from_the_preview_cache() {
    let output = tempdir().unwrap();
    let path = output.path().join("copy.txt");
    std::fs::write(&path, b"keep me").unwrap();
    let mut app = center(&[(1, &["note.txt"])]).unwrap();
    app.press(&preview("note.txt")).unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("Contents of note.txt").unwrap();
    app.wait_for("id:attachment-center >> text:20 B").unwrap();
    app.send_host_event("replace", 1.into()).unwrap();
    app.on_save_dialog(Some(path.clone())).unwrap();
    app.press("role:button[Save as…]").unwrap();
    app.wait_for(
        "The original attachment changed or is no longer available. Refresh and select it again.",
    )
    .unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"keep me");
}

#[test]
fn cancelled_import_still_refreshes_an_in_flight_downloads_cache_state() {
    for modern in [false, true] {
        let mut app = center(&[(1, &["slow-file.txt"])]).unwrap();
        if modern {
            send(&mut app, "modern").unwrap();
        }
        app.wait_for("Online only").unwrap();
        send(&mut app, "start-import").unwrap();
        app.run_for(DOWNLOAD / 2).unwrap();
        send(&mut app, "cancel-import").unwrap();
        assert!(!app.shows("Cached"));
        app.wait_for("Cached").unwrap();
        app.wait_for_gone("Online only", GONE).unwrap();
    }
}

#[test]
fn abandoned_legacy_range_refreshes_an_evicted_file_in_another_account() {
    for indexed in [false, true] {
        let mut app = center(&[(2, &["slow-other.txt"]), (1, &["mine.txt"])]).unwrap();
        send(&mut app, "shared-cache").unwrap();
        app.wait_for("Cached").unwrap();
        app.wait_for_gone(&preview("slow-other.txt"), GONE).unwrap();
        app.send_host_event("start-range", indexed.into()).unwrap();
        app.run_for(DOWNLOAD / 2).unwrap();
        send(&mut app, "cancel-range").unwrap();
        assert!(app.shows("Cached"));
        app.wait_for("Online only").unwrap();
        app.wait_for_gone("Cached", GONE).unwrap();
        app.wait_for(&preview("mine.txt")).unwrap();
        assert!(!app.shows("slow-other.txt"));
    }
}

#[test]
fn slow_batch_refreshes_once_after_the_last_cache_event() {
    let output = tempdir().unwrap();
    let mut app = center(&[(2, &["slow-first.txt"]), (1, &["slow-last.txt"])]).unwrap();
    send(&mut app, "modern").unwrap();
    app.press("id:attachment-select-all").unwrap();
    app.on_open_dialog(vec![output.path().to_owned()]).unwrap();
    app.press("id:attachment-save-selected").unwrap();
    app.wait_for(PROGRESS).unwrap();
    // The selection has already been gathered. Count only automatic reloads.
    send(&mut app, "count-queries").unwrap();
    app.wait_for("Saved 1 of 2").unwrap();
    send(&mut app, "usage").unwrap();
    app.run_for(DOWNLOAD / 3).unwrap();
    send(&mut app, "report-queries").unwrap();
    app.wait_for("Result pages: 0, scans: 0").unwrap();
    app.wait_for("Saved 2 attachments").unwrap();
    app.wait_for_gone("Online only", GONE).unwrap();
    app.wait_for("Cached").unwrap();
    app.run_for(SEARCH).unwrap();
    send(&mut app, "report-queries").unwrap();
    app.wait_for("Result pages: 1, scans: 0").unwrap();
}

#[test]
fn extension_refresh_retries_a_failed_open_but_does_not_interrupt_a_reload() {
    let mut app = center(&[(1, &["note.txt"])]).unwrap();
    send(&mut app, "close-center").unwrap();
    app.wait_for_gone("id:attachment-center", GONE).unwrap();
    send(&mut app, "install-refresh").unwrap();
    send(&mut app, "fail-results").unwrap();
    app.press(CENTER).unwrap();
    app.wait_for("Couldn’t finish loading attachments").unwrap();
    app.run_for(SEARCH).unwrap();
    send(&mut app, "retry-results").unwrap();
    app.wait_for("Dispatched").unwrap();
    app.wait_for("note.txt").unwrap();
    app.run_for(SEARCH).unwrap();
    send(&mut app, "delay-results").unwrap();
    app.run_for(SEARCH / 4).unwrap();
    send(&mut app, "retry-results").unwrap();
    app.wait_for("Busy").unwrap();
}

#[test]
fn hidden_center_catches_up_once_when_reactivated() {
    let mut app = center(&[(1, &["note.txt"])]).unwrap();
    send(&mut app, "hide-center").unwrap();
    app.wait_for_gone("id:attachment-select-all", GONE).unwrap();
    send(&mut app, "count-queries").unwrap();
    for event in ["usage", "legacy-usage", "usage"] {
        send(&mut app, event).unwrap();
        app.run_for(SEARCH).unwrap();
    }
    send(&mut app, "report-queries").unwrap();
    app.wait_for("Result pages: 0, scans: 0").unwrap();
    send(&mut app, "show-center").unwrap();
    app.wait_for("id:attachment-select-all").unwrap();
    app.run_for(SEARCH).unwrap();
    send(&mut app, "report-queries").unwrap();
    app.wait_for("Result pages: 1, scans: 0").unwrap();
}

#[test]
fn changes_during_a_slow_results_read_trigger_one_fresh_page_not_a_scan() {
    let mut app = center(&[(1, &["note.txt"])]).unwrap();
    send(&mut app, "modern").unwrap();
    send(&mut app, "count-queries").unwrap();
    send(&mut app, "delay-results").unwrap();
    app.run_for(SEARCH / 4).unwrap();
    send(&mut app, "start-import").unwrap();
    send(&mut app, "legacy-usage").unwrap();
    send(&mut app, "usage").unwrap();
    app.run_for(SEARCH / 4).unwrap();
    assert!(app.shows("Online only"));
    app.wait_for("Cached").unwrap();
    app.run_for(SEARCH).unwrap();
    send(&mut app, "report-queries").unwrap();
    app.wait_for("Result pages: 2, scans: 0").unwrap();
}

#[test]
fn a_scan_asks_again_an_account_the_last_one_found_offline() {
    let letters: &[(i64, &[&str])] = &[(1, &["note.txt"])];
    let mail = serde_json::to_string(letters).unwrap();
    let mut app = center(letters).unwrap();
    send(&mut app, "offline").unwrap();
    app.send_host_event("mail", mail.clone().into()).unwrap();
    app.wait_for(UNRESOLVED).unwrap();
    send(&mut app, "online").unwrap();
    app.send_host_event("mail", mail.into()).unwrap();
    app.wait_for_gone(UNRESOLVED, GONE).unwrap();
}

/// After older mail was listed, its bodies come in one by one, and each of
/// them starts a scan.
#[test]
fn the_line_under_the_list_is_steady_while_bodies_come_in() {
    let step = Duration::from_millis(25);
    let mut app = center(&[(1, &["note.txt"])]).unwrap();
    app.wait_for(SCOPE).unwrap();
    app.send_host_event("scan-time", 100.into()).unwrap();
    for _ in 0..20 {
        send(&mut app, "body-stored").unwrap();
        for _ in 0..6 {
            app.run_for(step).unwrap();
            assert!(app.shows(SCOPE));
            assert!(!app.shows(SCANNING));
        }
    }
    // One that takes its time is told of, once and without a break.
    app.send_host_event("scan-time", 2000.into()).unwrap();
    send(&mut app, "body-stored").unwrap();
    app.wait_for(SCANNING).unwrap();
    app.send_host_event("scan-time", 100.into()).unwrap();
    app.wait_for_gone(SCANNING, GONE).unwrap();
    app.wait_for(SCOPE).unwrap();
}

#[test]
fn files_of_undescribed_mail_are_fetched_step_by_step_until_stopped() {
    const FETCH: &str = "id:attachment-fetch";
    let left = |count| format!("Downloading messages for attachment details · {count} left");
    let unknown = |count| {
        format!(
            "Attachment details unavailable for {count} messages, such as encrypted or not yet downloaded mail"
        )
    };
    let mut app = center(&[(9, &["note.txt"])]).unwrap();
    let letters: &[(i64, &[&str])] = &[(3, &["c.txt"]), (2, &["b.txt"]), (1, &["a.txt"])];
    app.send_host_event(
        "undescribed",
        serde_json::to_string(letters).unwrap().into(),
    )
    .unwrap();
    app.wait_for(&unknown(3)).unwrap();
    app.send_host_event("scan-time", 900.into()).unwrap();
    app.press(FETCH).unwrap();
    app.wait_for(&left(3)).unwrap();
    app.wait_for(&left(2)).unwrap();
    app.wait_for(&preview("c.txt")).unwrap();

    app.press(FETCH).unwrap();
    app.wait_for(&unknown(2)).unwrap();
    app.run_for(GONE).unwrap();
    assert!(app.shows(&unknown(2)));
    assert!(!app.shows("b.txt"));

    // A server that is away leaves them for another time.
    send(&mut app, "offline").unwrap();
    app.press(FETCH).unwrap();
    app.wait_for("Couldn’t get attachment details for 3 messages")
        .unwrap();
    send(&mut app, "online").unwrap();
    app.press(FETCH).unwrap();
    app.wait_for(&preview("b.txt")).unwrap();
    app.wait_for(&preview("a.txt")).unwrap();
    app.wait_for(SCOPE).unwrap();
    app.wait_for_gone(FETCH, GONE).unwrap();
}

const OLD_SCAN: &str = "id:attachment-older-scan";
const OLD_INTRO: &str = "Synced mail · Older mail has not been checked for attachments";
const OLD_DONE: &str = "All mail checked · Excludes spam, trash and snoozed messages";

#[test]
fn old_mail_is_looked_through_only_when_asked_and_goes_on_after_a_stop() {
    let mut app = center(&[(1, &["note.txt"])]).unwrap();
    app.wait_for(SCOPE).unwrap();
    assert_eq!(app.screen().count(OLD_SCAN).unwrap(), 0);
    app.send_host_event("old-mail", 5.into()).unwrap();
    app.wait_for("Check older mail").unwrap();
    app.run_for(GONE).unwrap();
    assert!(app.shows(OLD_INTRO));

    // What is found joins the list the page shows already.
    app.press(OLD_SCAN).unwrap();
    app.wait_for(&preview("old-1.txt")).unwrap();
    assert_eq!(app.screen().count(&preview("note.txt")).unwrap(), 1);
    app.press(OLD_SCAN).unwrap();
    app.run_for(GONE).unwrap();
    // The batch under way when it was stopped is the last one.
    assert!(app.shows("Continue"));
    assert_eq!(app.screen().count(&preview("old-5.txt")).unwrap(), 0);

    // A connection lost for a moment ends nothing.
    app.send_host_event("old-mail-failures", 1.into()).unwrap();
    app.press(OLD_SCAN).unwrap();
    app.run_for(Duration::from_secs(12)).unwrap();
    app.wait_for(OLD_DONE).unwrap();
    app.wait_for(&preview("old-5.txt")).unwrap();
    app.wait_for_gone(OLD_SCAN, GONE).unwrap();

    app.answer_dialogs_myself();
    app.press("id:attachment-older-clear").unwrap();
    app.answer_dialog(DialogAnswer::Press("Clear".to_owned()))
        .unwrap();
    app.wait_for(OLD_INTRO).unwrap();
    app.wait_for_gone(&preview("old-1.txt"), GONE).unwrap();
    app.wait_for(&preview("note.txt")).unwrap();
}

#[test]
fn a_file_found_in_old_mail_is_read_once_its_message_is_stored() {
    let mut app = center(&[(1, &["note.txt"])]).unwrap();
    app.send_host_event("old-mail", 3.into()).unwrap();
    app.press(OLD_SCAN).unwrap();
    app.wait_for(OLD_DONE).unwrap();
    app.wait_for(&preview("old-3.txt")).unwrap();

    // A double click: the first selects the row, the second opens it.
    app.press(&preview("old-1.txt")).unwrap();
    app.press(&preview("old-1.txt")).unwrap();
    app.wait_for("Contents of old-1.txt").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("Contents of old-1.txt", GONE).unwrap();
    // It is listed once, in the place it had.
    app.run_for(GONE).unwrap();
    assert_eq!(app.screen().count(&preview("old-1.txt")).unwrap(), 1);

    app.press(&preview("old-2.txt")).unwrap();
    app.press(&preview("old-2.txt")).unwrap();
    app.wait_for("This message is no longer on the server")
        .unwrap();
    app.wait_for_gone(&preview("old-2.txt"), GONE).unwrap();
}

#[test]
fn old_files_are_saved_together_with_the_others() {
    let output = tempdir().unwrap();
    let mut app = center(&[(1, &["note.txt"])]).unwrap();
    app.send_host_event("old-mail", 3.into()).unwrap();
    app.press(OLD_SCAN).unwrap();
    app.wait_for(OLD_DONE).unwrap();
    app.wait_for(&preview("old-3.txt")).unwrap();
    app.press("id:attachment-select-all").unwrap();
    app.wait_for("4 selected").unwrap();
    app.on_open_dialog(vec![output.path().to_owned()]).unwrap();
    app.press("id:attachment-save-selected").unwrap();
    app.wait_until("the files to be saved", Duration::from_secs(10), |_| {
        names(output.path()).len() == 3
    })
    .unwrap();
    // The one its server has no more is left out.
    assert_eq!(names(output.path()), ["note.txt", "old-1.txt", "old-3.txt"]);
}

/// A center with three old letters found, each of which takes a while to
/// store, below a letter with `files`.
fn slow_old_mail_under(files: &[&str]) -> Headless {
    let mut app = center(&[(1, files)]).unwrap();
    app.send_host_event("old-mail", 3.into()).unwrap();
    app.press(OLD_SCAN).unwrap();
    app.wait_for(OLD_DONE).unwrap();
    app.wait_for(&preview("old-3.txt")).unwrap();
    send(&mut app, "old-mail-slow").unwrap();
    app
}

#[test]
fn an_old_file_previewed_from_its_menu_opens_once_stored() {
    let mut app = slow_old_mail_under(&["note.txt"]);
    app.right_click(&preview("old-1.txt")).unwrap();
    app.press("Preview").unwrap();
    app.wait_for("Contents of old-1.txt").unwrap();
}

#[test]
fn an_old_file_does_not_open_over_a_search_changed_while_it_was_stored() {
    let mut app = slow_old_mail_under(&["note.txt"]);
    app.right_click(&preview("old-1.txt")).unwrap();
    app.press("Preview").unwrap();
    app.type_text("id:attachment-search", "note").unwrap();
    app.run_for(DOWNLOAD * 2).unwrap();
    assert!(!app.shows("Contents of old-1.txt"));
    app.wait_for(&preview("note.txt")).unwrap();
}

#[test]
fn abandoning_the_gathering_of_old_files_lets_others_open() {
    let mut app = slow_old_mail_under(&["note.txt"]);
    app.press("id:attachment-select-all").unwrap();
    app.wait_for("4 selected").unwrap();
    app.press("id:attachment-retain-selected").unwrap();
    app.run_for(Duration::from_millis(100)).unwrap();
    // Choosing one row drops what was gathering all of them.
    app.press(&preview("note.txt")).unwrap();
    app.run_for(GONE).unwrap();
    app.press(&preview("old-3.txt")).unwrap();
    app.press(&preview("old-3.txt")).unwrap();
    app.wait_for("Contents of old-3.txt").unwrap();
}

#[test]
fn a_dropped_gathering_lets_go_of_no_one_elses_hold() {
    let mut app = slow_old_mail_under(&["note.txt"]);
    app.right_click(&preview("old-1.txt")).unwrap();
    app.press("role:menuitem[Preview]").unwrap();
    app.wait_for_gone("role:menuitem[Preview]", GONE).unwrap();
    app.press("id:attachment-select-all").unwrap();
    app.wait_for("4 selected").unwrap();
    app.press("id:attachment-retain-selected").unwrap();
    app.run_for(Duration::from_millis(100)).unwrap();
    // Choosing one row drops the gathering, not what stores the first file.
    app.press(&preview("note.txt")).unwrap();
    app.wait_for("1 selected").unwrap();
    app.right_click(&preview("old-3.txt")).unwrap();
    app.press("role:menuitem[Preview]").unwrap();
    app.wait_for("Contents of old-1.txt").unwrap();
    app.run_for(DOWNLOAD * 2).unwrap();
    assert!(!app.shows("Contents of old-3.txt"));
}

#[test]
fn saving_an_old_file_lets_the_next_one_open() {
    let output = tempdir().unwrap();
    let mut app = slow_old_mail_under(&["note.txt"]);
    app.press(&preview("old-1.txt")).unwrap();
    app.wait_for("1 selected").unwrap();
    app.on_open_dialog(vec![output.path().to_owned()]).unwrap();
    app.press("id:attachment-save-selected").unwrap();
    app.wait_for("Saved 1 attachment").unwrap();
    app.right_click(&preview("old-3.txt")).unwrap();
    app.press("Preview").unwrap();
    app.wait_for("Contents of old-3.txt").unwrap();
}

/// The engine catches a panic of what it drops as it ends, so only the hook
/// tells.
#[test]
fn quitting_while_old_files_are_gathered_touches_no_signal() {
    static PANICS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let next = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let panic = info.to_string();
        if panic.contains("reactive runtime") {
            PANICS.lock().unwrap().push(panic);
        }
        next(info);
    }));
    for button in [
        "id:attachment-retain-selected",
        "id:attachment-save-selected",
    ] {
        let mut app = slow_old_mail_under(&["note.txt"]);
        app.press("id:attachment-select-all").unwrap();
        app.wait_for("4 selected").unwrap();
        app.press(button).unwrap();
        app.run_for(Duration::from_millis(100)).unwrap();
        drop(app);
        let panics = std::mem::take(&mut *PANICS.lock().unwrap());
        assert!(panics.is_empty(), "{button}: {panics:?}");
    }
}

#[test]
fn a_look_through_old_mail_gives_up_after_repeated_failures_and_can_go_on() {
    let mut app = center(&[(1, &["note.txt"])]).unwrap();
    app.send_host_event("old-mail", 1.into()).unwrap();
    app.send_host_event("old-mail-failures", 4.into()).unwrap();
    app.press(OLD_SCAN).unwrap();
    app.run_for(Duration::from_secs(90)).unwrap();
    app.wait_for("Interrupted after 0 messages, 0 with attachments. You can continue")
        .unwrap();
    app.press(OLD_SCAN).unwrap();
    app.wait_for(OLD_DONE).unwrap();
}

#[test]
fn an_account_that_recovers_is_scanned_without_new_mail() {
    let mut app = center(&[(1, &["note.txt"])]).unwrap();
    send(&mut app, "offline").unwrap();
    app.send_host_event("sync", "offline".into()).unwrap();
    app.press("id:attachment-refresh").unwrap();
    app.wait_for(UNRESOLVED).unwrap();
    send(&mut app, "online").unwrap();
    app.send_host_event("sync", "idle".into()).unwrap();
    app.wait_for_gone(UNRESOLVED, GONE).unwrap();
}

#[test]
fn manual_retry_and_authorization_wait_for_the_right_accounts_successful_sync() {
    for (failure, recovery) in [("offline", "retry-sync"), ("refused", "authorized")] {
        let letters: &[(i64, &[&str])] = &[(2, &["other.txt"]), (1, &["mine.txt"])];
        let mut app = center(letters).unwrap();
        send(&mut app, "shared-cache").unwrap();
        app.wait_for_gone(&preview("other.txt"), GONE).unwrap();
        app.send_host_event("sync", failure.into()).unwrap();
        send(&mut app, "offline").unwrap();
        app.send_host_event("mail", serde_json::to_string(letters).unwrap().into())
            .unwrap();
        app.wait_for(UNRESOLVED).unwrap();
        send(&mut app, "online").unwrap();
        send(&mut app, recovery).unwrap();
        app.send_host_event("sync", "syncing".into()).unwrap();
        send(&mut app, "other-idle").unwrap();
        app.run_for(Duration::from_millis(500)).unwrap();
        assert!(app.shows(UNRESOLVED));
        app.send_host_event("sync", "idle".into()).unwrap();
        app.wait_for_gone(UNRESOLVED, GONE).unwrap();
    }
}

#[test]
fn a_failed_manual_retry_does_not_clear_missing_attachment_coverage() {
    let mut app = center(&[(1, &["mine.txt"])]).unwrap();
    app.send_host_event("sync", "offline".into()).unwrap();
    send(&mut app, "offline").unwrap();
    app.press("id:attachment-refresh").unwrap();
    app.wait_for(UNRESOLVED).unwrap();
    send(&mut app, "online").unwrap();
    send(&mut app, "retry-sync").unwrap();
    app.send_host_event("sync", "syncing".into()).unwrap();
    app.send_host_event("sync", "offline".into()).unwrap();
    app.run_for(Duration::from_millis(500)).unwrap();
    assert!(app.shows(UNRESOLVED));
    send(&mut app, "retry-sync").unwrap();
    app.send_host_event("sync", "idle".into()).unwrap();
    app.wait_for_gone(UNRESOLVED, GONE).unwrap();
}

#[test]
fn a_failed_attachment_scan_between_successful_syncs_is_retried_once() {
    let mut app = center(&[(1, &["mine.txt"])]).unwrap();
    send(&mut app, "offline").unwrap();
    app.press("id:attachment-refresh").unwrap();
    app.wait_for(UNRESOLVED).unwrap();
    send(&mut app, "online").unwrap();
    app.send_host_event("sync", "idle".into()).unwrap();
    app.wait_for_gone(UNRESOLVED, GONE).unwrap();
    app.run_for(Duration::from_millis(500)).unwrap();
    send(&mut app, "count-queries").unwrap();
    app.send_host_event("sync", "syncing".into()).unwrap();
    app.send_host_event("sync", "idle".into()).unwrap();
    app.run_for(Duration::from_millis(500)).unwrap();
    send(&mut app, "report-queries").unwrap();
    app.wait_for("Result pages: 0, scans: 0").unwrap();
}

/// The scripted engine resolves everything once it is asked, so the note
/// stays only while no scan asks the account.
#[test]
fn only_a_refresh_asks_an_account_that_refused_the_sign_in() {
    let letters: &[(i64, &[&str])] = &[(1, &["note.txt"])];
    let mail = serde_json::to_string(letters).unwrap();
    let mut app = center(letters).unwrap();
    app.send_host_event("sync", "refused".into()).unwrap();
    for _ in 0..3 {
        app.send_host_event("mail", mail.clone().into()).unwrap();
        app.run_for(Duration::from_millis(500)).unwrap();
        app.wait_for(UNRESOLVED).unwrap();
    }
    app.press("id:attachment-refresh").unwrap();
    app.wait_for_gone(UNRESOLVED, GONE).unwrap();
}

#[test]
fn a_macro_document_is_marked_in_words() {
    let mut app = center(&[(2, &["minutes.docm"]), (1, &["minutes.txt"])]).unwrap();
    app.wait_for("Caution").unwrap();
    app.wait_for("role:button[Preview minutes.docm, caution]")
        .unwrap();
    app.wait_for(&preview("minutes.txt")).unwrap();
    assert_eq!(app.screen().count("Caution").unwrap(), 1);
}
