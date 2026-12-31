//! An import is an editor transaction. Only the final, revalidated batch can
//! change the editor; until then this panel owns all staged copies.
mod dialog;
mod inspection;

use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

use fluxmail_proto::{
    AccountId, Attachment, AttachmentContent, AttachmentRef, FailureKind, MessageId, NewAttachment,
    PartId, Query, Response,
};
use nsh_core::prelude::*;

use crate::{
    attachment_security::PolicyDecision,
    extensions::{Extensions, ensure_extensions},
    mail_security::sanitize_filename,
    nav::{ComposeRequest, Nav, ensure_nav},
    store::{ComposeSender, StagedFile, Store, use_store},
};

pub(crate) use inspection::{inspect, inspect_staged};

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Imported {
    pub file: NewAttachment,
    pub lease: StagedFile,
    pub source_address: SharedString,
}

pub(crate) type SourceCheck =
    Rc<dyn Fn(MessageId) -> std::pin::Pin<Box<dyn Future<Output = bool>>>>;

#[derive(Clone, Copy)]
pub(crate) struct ImportTarget {
    pub sender: Stored<ComposeSender>,
    pub existing: Stored<Vec<(MessageId, PartId)>>,
    /// Recheck local workflow constraints before reading and committing.
    pub check: Option<Stored<SourceCheck>>,
    pub accept: Stored<Rc<dyn Fn(Vec<Imported>) -> bool>>,
    pub close: Stored<Rc<dyn Fn()>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Closed,
    Preparing,
    Confirm,
    Fetching,
    // The remaining count changes when a failed file is removed.
    Review(usize),
    Risk,
    Committing,
    Error(Problem),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Problem {
    Duplicate,
    SourceChanged,
    Denied,
    Fetch,
    Stage,
    Blocked,
    Sender,
    Session,
    Lookup,
}

impl Problem {
    fn retryable(self) -> bool {
        matches!(self, Self::Fetch | Self::Stage | Self::Lookup)
    }

    fn request(kind: FailureKind) -> Self {
        match kind {
            FailureKind::NotFound | FailureKind::Conflict => Self::SourceChanged,
            FailureKind::PermissionDenied
            | FailureKind::Unsupported
            | FailureKind::InvalidInput => Self::Denied,
            _ => Self::Fetch,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Origin {
    account: AccountId,
    mailbox: u64,
    address: SharedString,
}

impl Origin {
    fn current(&self, store: Store) -> bool {
        // Source mail can be local-only. Sending credentials are not needed
        // to read it, but switching this mailbox retires its old selection.
        store.sender_epoch(self.account) == self.mailbox
    }
}

struct Item {
    source: AttachmentRef,
    name: String,
    spoofed: bool,
    mime_type: String,
    origin: Option<Origin>,
    outcome: Outcome,
}

enum Outcome {
    Pending,
    Failed(Problem),
    Ready { import: Box<Imported>, risk: bool },
}

#[derive(Clone, Copy)]
pub(crate) struct Transfer {
    store: Store,
    nav: Nav,
    extensions: Extensions,
    target: Option<ImportTarget>,
    items: Stored<Vec<Item>>,
    origins: Stored<HashMap<AccountId, Origin>>,
    senders: Stored<Vec<ComposeSender>>,
    selected: Signal<Option<ComposeSender>>,
    phase: Signal<Phase>,
    progress: Signal<(usize, usize, SharedString)>,
}

impl Transfer {
    pub(crate) fn new(target: Option<ImportTarget>) -> Self {
        let transfer = Self {
            store: use_store(),
            nav: ensure_nav(),
            extensions: ensure_extensions(),
            target,
            items: stored(Vec::new()),
            origins: stored(HashMap::new()),
            senders: stored(Vec::new()),
            selected: signal(None),
            phase: signal(Phase::Closed),
            progress: signal((0, 0, SharedString::default())),
        };
        // Mounted at the center, not a transient row or a dialog button. A
        // phase change (including Back) drops the current async operation.
        // Committing can synchronously dismiss the picker and dispose this
        // owner. A resource would still publish its result to disposed state.
        effect(move || {
            let phase = transfer.phase.get();
            if !matches!(
                phase,
                Phase::Preparing | Phase::Fetching | Phase::Committing
            ) {
                return;
            }
            let task = spawn(async move {
                let result = match phase {
                    Phase::Preparing => transfer.prepare().await,
                    Phase::Fetching => transfer.fetch().await,
                    Phase::Committing => transfer.commit().await,
                    _ => Ok(()),
                };
                if let Err(problem) = result {
                    transfer.phase.set(Phase::Error(problem));
                }
            });
            cleanup(move || task.cancel());
        });
        transfer
    }

    pub(crate) fn busy(self) -> bool {
        self.phase.get() != Phase::Closed
    }

    pub(crate) fn start(self, files: Vec<(MessageId, u64, Attachment)>) {
        if self.busy() || files.is_empty() {
            return;
        }
        let mut seen = HashSet::with_capacity(files.len());
        if let Some(target) = self.target {
            target
                .existing
                .with(|refs| seen.extend(refs.iter().cloned()));
        }
        let fallback = nsh_core::t!("mail.reader.attachment_unnamed");
        // Resolve message owners asynchronously against this snapshot.
        // A retry must never capture a new mailbox under an old account id.
        self.origins.replace(
            self.store
                .accounts()
                .into_iter()
                .map(|a| {
                    (
                        a.id,
                        Origin {
                            account: a.id,
                            mailbox: self.store.sender_epoch(a.id),
                            address: a.address.as_str().to_owned().into(),
                        },
                    )
                })
                .collect(),
        );
        self.items.replace(
            files
                .into_iter()
                .map(|(message, generation, file)| {
                    let source = AttachmentRef {
                        message,
                        generation,
                        part: file.part,
                    };
                    let safe = sanitize_filename(file.name.as_deref(), &fallback);
                    let outcome = if seen.insert((message, source.part.clone())) {
                        Outcome::Pending
                    } else {
                        Outcome::Failed(Problem::Duplicate)
                    };
                    Item {
                        source,
                        name: safe.name,
                        spoofed: safe.spoofed,
                        mime_type: file.mime_type,
                        origin: None,
                        outcome,
                    }
                })
                .collect(),
        );
        self.phase.set(Phase::Preparing);
    }

    pub(crate) fn cancel(self) {
        batch(|| {
            self.phase.set(Phase::Closed);
            self.items.replace(Vec::new());
            self.origins.replace(HashMap::new());
            self.senders.replace(Vec::new());
            self.selected.set(None);
            self.progress.set((0, 0, SharedString::default()));
        });
    }

    async fn prepare(self) -> Result<(), Problem> {
        let senders = self
            .store
            .compose_senders()
            .await
            .map_err(|_| Problem::Lookup)?;
        // A picker never falls back to another identity. A new composition
        // offers a default only for the initial, explicit sender choice.
        let sender = if let Some(target) = self.target {
            target.sender.get()
        } else if let Some(previous) = self.selected.get_untracked() {
            previous
        } else {
            let preferred = self.nav.attachment_account(self.store);
            senders
                .iter()
                .find(|s| Some(s.account) == preferred)
                .or_else(|| senders.first())
                .cloned()
                .ok_or(Problem::Sender)?
        };
        if !senders.contains(&sender) {
            return Err(Problem::Sender);
        }
        self.senders.replace(senders);
        self.selected.set(Some(sender.clone()));

        let mut origins = HashMap::new();
        let pending = self.items.with(|items| {
            items
                .iter()
                .filter(|item| matches!(item.outcome, Outcome::Pending))
                .map(|item| item.source.message)
                .collect::<HashSet<_>>()
        });
        for id in pending {
            let origin = match self.store.query_raw(Query::MessageSummary { id }).await {
                Ok(Response::MessageSummary(summary)) if summary.id == id => self
                    .origins
                    .with(|accounts| accounts.get(&summary.account).cloned())
                    .ok_or(Problem::SourceChanged),
                Err(error) => Err(Problem::request(error.kind)),
                _ => Err(Problem::Lookup),
            };
            origins.insert(id, origin);
        }
        let mut pending = false;
        let mut cross_account = false;
        self.items.with(|items| {
            for item in items
                .iter_mut()
                .filter(|item| matches!(item.outcome, Outcome::Pending))
            {
                match origins.get(&item.source.message) {
                    Some(Ok(origin))
                        if origin.current(self.store)
                            && item.origin.as_ref().is_none_or(|old| old == origin) =>
                    {
                        pending = true;
                        cross_account |= origin.account != sender.account;
                        item.origin = Some(origin.clone());
                    }
                    Some(Ok(_)) => item.outcome = Outcome::Failed(Problem::SourceChanged),
                    Some(Err(problem)) => item.outcome = Outcome::Failed(*problem),
                    None => item.outcome = Outcome::Failed(Problem::Lookup),
                }
            }
        });
        if !pending {
            self.review();
        } else if self.target.is_none() || cross_account {
            self.phase.set(Phase::Confirm);
        } else {
            self.phase.set(Phase::Fetching);
        }
        Ok(())
    }

    async fn validate(self, files: Vec<AttachmentRef>) -> Result<Vec<bool>, Problem> {
        let count = files.len();
        let mut rejected = HashSet::new();
        if let Some(check) = self.target.and_then(|target| target.check) {
            let check = check.get();
            let mut seen = HashSet::new();
            for file in &files {
                if seen.insert(file.message) && !check(file.message).await {
                    rejected.insert(file.message);
                }
            }
        }
        let changed: Vec<_> = files
            .iter()
            .enumerate()
            .filter_map(|(i, file)| rejected.contains(&file.message).then_some(i))
            .collect();
        match self
            .store
            .query_raw(Query::ValidateAttachments { files })
            .await
        {
            Ok(Response::ValidateAttachments(mut valid)) if valid.len() == count => {
                for index in changed {
                    if let Some(allowed) = valid.get_mut(index) {
                        *allowed = false;
                    }
                }
                Ok(valid)
            }
            _ => Err(Problem::Lookup),
        }
    }

    fn check_origin(self, origin: &Origin) -> Result<(), Problem> {
        if !self.selected.with_untracked(|sender| {
            sender
                .as_ref()
                .is_some_and(|s| self.store.sender_current(s))
        }) {
            return Err(Problem::Sender);
        }
        if !origin.current(self.store) {
            return Err(Problem::SourceChanged);
        }
        Ok(())
    }

    async fn validate_one(self, source: &AttachmentRef, origin: &Origin) -> Result<(), Problem> {
        self.check_origin(origin)?;
        if self.validate(vec![source.clone()]).await?.first() != Some(&true) {
            return Err(Problem::SourceChanged);
        }
        self.check_origin(origin)
    }

    async fn fetch_one(
        self,
        source: AttachmentRef,
        mut file: NewAttachment,
        origin: Origin,
        spoofed: bool,
    ) -> Result<Outcome, Problem> {
        // IndexedAttachment also serves reader-only parts. Catalog membership
        // must be established independently on both sides of the copy.
        self.validate_one(&source, &origin).await?;
        let bytes = self
            .store
            .fetch_for_compose(source.message, source.part.clone(), Some(source.generation))
            .await
            .map_err(Problem::request)?;
        self.check_origin(&origin)?;
        let (verdict, bytes) = inspect(&file, bytes, Some(self.extensions)).await;
        self.check_origin(&origin)?;
        let risk = match verdict.decision {
            PolicyDecision::Deny => return Err(Problem::Blocked),
            PolicyDecision::Confirm | PolicyDecision::Warn => true,
            // The outgoing filename is already sanitized. Preserve the
            // original name's bidi/control-character warning as well.
            PolicyDecision::Allow => spoofed,
        };
        let lease = self
            .store
            .stage_attachment(bytes, Some(source.clone()))
            .await
            .map_err(|_| Problem::Stage)?;
        self.validate_one(&source, &origin).await?;
        file.content = lease.content();
        Ok(Outcome::Ready {
            import: Box::new(Imported {
                file,
                lease,
                source_address: origin.address,
            }),
            risk,
        })
    }

    async fn fetch(self) -> Result<(), Problem> {
        let indices = self.items.with(|items| {
            items
                .iter()
                .enumerate()
                .filter_map(|(idx, item)| matches!(item.outcome, Outcome::Pending).then_some(idx))
                .collect::<Vec<_>>()
        });
        let total = indices.len();
        for (offset, index) in indices.into_iter().enumerate() {
            let (source, file, origin, spoofed) = self
                .items
                .with(|items| {
                    let item = items.get(index)?;
                    let file = NewAttachment {
                        name: item.name.clone(),
                        mime_type: item.mime_type.clone(),
                        content_id: None,
                        content: AttachmentContent::Part {
                            message: item.source.message,
                            part: item.source.part.clone(),
                        },
                    };
                    Some((
                        item.source.clone(),
                        file,
                        item.origin.clone()?,
                        item.spoofed,
                    ))
                })
                .ok_or(Problem::Session)?;
            self.progress
                .set((offset + 1, total, file.name.clone().into()));
            let outcome = self
                .fetch_one(source, file, origin, spoofed)
                .await
                .unwrap_or_else(Outcome::Failed);
            self.items.with(|items| {
                if let Some(item) = items.get_mut(index) {
                    item.outcome = outcome;
                }
            });
        }
        if self.items.with(|items| {
            items
                .iter()
                .any(|item| matches!(item.outcome, Outcome::Failed(_)))
        }) {
            self.review();
        } else {
            self.accept_ready();
        }
        Ok(())
    }

    fn review(self) {
        let len = self.items.with(|items| items.len());
        if len == 0 {
            self.cancel();
        } else {
            self.phase.set(Phase::Review(len));
        }
    }

    fn retry(self) {
        self.items.with(|items| {
            for item in items {
                if matches!(item.outcome, Outcome::Failed(problem) if problem.retryable()) {
                    item.outcome = Outcome::Pending;
                }
            }
        });
        self.phase.set(Phase::Preparing);
    }

    fn accept_ready(self) {
        let risk = self.items.with(|items| {
            items
                .iter()
                .any(|item| matches!(item.outcome, Outcome::Ready { risk: true, .. }))
        });
        self.phase
            .set(if risk { Phase::Risk } else { Phase::Committing });
    }

    async fn commit(self) -> Result<(), Problem> {
        let sender = self.selected.get_untracked().ok_or(Problem::Sender)?;
        if !self
            .store
            .compose_senders()
            .await
            .map_err(|_| Problem::Lookup)?
            .contains(&sender)
        {
            return Err(Problem::Sender);
        }
        let files = self.items.with(|items| {
            items
                .iter()
                .filter(|item| matches!(item.outcome, Outcome::Ready { .. }))
                .map(|item| item.source.clone())
                .collect::<Vec<_>>()
        });
        if files.is_empty() {
            return Err(Problem::Session);
        }
        let valid = self.validate(files).await?;
        if !self.store.sender_current(&sender) {
            return Err(Problem::Sender);
        }
        let changed = self.items.with(|items| {
            let mut changed = false;
            for (item, current) in items
                .iter_mut()
                .filter(|item| matches!(item.outcome, Outcome::Ready { .. }))
                .zip(valid)
            {
                if !current || item.origin.as_ref().is_none_or(|o| !o.current(self.store)) {
                    item.outcome = Outcome::Failed(Problem::SourceChanged);
                    changed = true;
                }
            }
            changed
        });
        if changed {
            self.review();
            return Ok(());
        }
        let files = self
            .items
            .replace(Vec::new())
            .into_iter()
            .filter_map(|item| match item.outcome {
                Outcome::Ready { import, .. } => Some(*import),
                _ => None,
            })
            .collect::<Vec<_>>();
        if let Some(target) = self.target {
            // Copy the callbacks out of owner-backed storage before an edit
            // or dismissal can synchronously dispose the picker.
            let accept = target.accept.get();
            let close = target.close.get();
            if !accept(files) {
                return Err(Problem::Session);
            }
            self.cancel();
            close();
        } else {
            self.cancel();
            self.nav.open_compose(ComposeRequest::WithAttachments {
                sender,
                files: files.into(),
            });
        }
        Ok(())
    }
}
