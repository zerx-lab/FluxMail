//! Source scanning and result paging are independent. A new search cancels
//! old result requests, not the work of resolving pending message metadata.
use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    sync::atomic::{AtomicU64, Ordering},
};

use super::{
    Ask, Center,
    model::{Display, Group, Question, Selection, counterpart},
};
use crate::store::Store;
use fluxmail_proto::{
    AccountId, ArchivedId, Attachment, AttachmentFilter, AttachmentResults, Command, FailureKind,
    MessageId, MessageSummary, Query, Response,
};
use nsh_core::prelude::{Signal, batch, signal, untracked};

pub(super) const PAGE: u32 = 50;

/// How often a pass over all pages starts again because mail arrived or
/// moved meanwhile: its offsets hold for one revision only.
const PASSES: usize = 8;

/// The files of a selection that are still there, and how many are not.
pub(super) type Gathered = (Vec<(MessageId, u64, Attachment)>, usize);

/// One who stores archived messages, told apart from others doing so.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Holder(u64);

impl Holder {
    pub(super) fn fresh() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// The archived messages being stored just now, each under who stores it. The
/// list is not read again while any is held, and each holder lets go of its own
/// only: at its end, or from a cleanup when it is dropped under way. Not on
/// drop, which also runs as the engine ends, where no signal can be touched.
#[derive(Clone, Copy)]
pub(super) struct Opening(Signal<Vec<(Holder, MessageId)>>);

impl Opening {
    pub(super) fn new() -> Self {
        Self(signal(Vec::new()))
    }

    pub(super) fn idle(self) -> bool {
        self.0.with(Vec::is_empty)
    }

    pub(super) fn holds(self, id: MessageId) -> bool {
        self.0.with(|held| held.iter().any(|(_, one)| *one == id))
    }

    /// `holder` stores `id` now, in place of what it held.
    pub(super) fn hold(self, holder: Holder, id: MessageId) {
        self.change(holder, Some(id));
    }

    pub(super) fn release(self, holder: Holder) {
        self.change(holder, None);
    }

    /// Whether the page that shows what is stored is still there.
    fn live(self) -> bool {
        untracked(|| self.0.try_get()).is_some()
    }

    fn change(self, holder: Holder, id: Option<MessageId>) {
        let Some(mut held) = untracked(|| self.0.try_get()) else {
            return;
        };
        let before = held.len();
        held.retain(|(other, _)| *other != holder);
        if id.is_none() && held.len() == before {
            return;
        }
        held.extend(id.map(|id| (holder, id)));
        self.0.try_set(held);
    }
}

async fn page(
    store: Store,
    filter: &AttachmentFilter,
    offset: u32,
) -> Result<AttachmentResults, ()> {
    match store
        .query_raw(Query::AttachmentResults {
            filter: filter.clone(),
            offset,
            limit: PAGE,
        })
        .await
    {
        Ok(Response::AttachmentResults(page)) if page.next.is_none_or(|next| next > offset) => {
            Ok(page)
        }
        _ => Err(()),
    }
}

/// Stores the archived messages among `files`, so that their files can be
/// read. `siblings` are all files of each. One a server has no more counts as
/// missing; `None` when a server cannot be asked at present.
async fn fetch_archived(
    store: Store,
    display: Signal<Display>,
    (opening, holder): (Opening, Holder),
    files: Vec<(MessageId, u64, Attachment)>,
    siblings: &HashMap<MessageId, Vec<Attachment>>,
) -> Option<Gathered> {
    let mut opened = HashMap::new();
    let mut ready = Vec::with_capacity(files.len());
    let mut missing = 0;
    for (id, generation, file) in files {
        let Some(old) = ArchivedId::of(id) else {
            ready.push((id, generation, file));
            continue;
        };
        if let Entry::Vacant(slot) = opened.entry(id) {
            opening.hold(holder, id);
            let hit = store.open_archived(old).await.ok()?;
            // The page may be gone by now.
            if let Some(hit) = &hit
                && opening.live()
            {
                display.update(|d| d.adopt(id, hit.clone()));
            }
            slot.insert(hit);
        }
        let found = opened.get(&id).and_then(Option::as_ref).and_then(|hit| {
            let files = siblings.get(&id)?;
            let index = files.iter().position(|one| one.part == file.part)?;
            let stored = &hit.group.attachments;
            let file = stored.get(counterpart(files, index, stored)?)?;
            Some((hit.group.message.id, hit.generation, file.clone()))
        });
        match found {
            Some(file) => ready.push(file),
            None => missing += 1,
        }
    }
    Some((ready, missing))
}

impl Center {
    /// Resolves what the index still lacks. When a person asks for it, also
    /// asks again about the messages a server refused to describe, and the
    /// accounts it refused to sign in, which scans skip otherwise.
    pub(super) async fn scan(self, account: Option<AccountId>, ask: Option<Ask>) -> Result<(), ()> {
        let download = ask == Some(Ask::Download);
        let retry = download || ask == Some(Ask::Retry);
        let waiting = self.unresolved.get_untracked();
        let mut listed = 0_u32;
        if retry
            && let Err(error) = self
                .store
                .send_raw(Command::RetryAttachments { account })
                .await
        {
            log::warn!(
                "cannot ask again for refused attachments: {}",
                error.message
            );
        }
        let mut before = None;
        // Holds for this scan only: the next one asks accounts that were
        // merely offline again.
        let mut cached_only = if retry {
            Vec::new()
        } else {
            self.store
                .refused_accounts()
                .into_iter()
                .filter(|id| account.is_none_or(|scope| scope == *id))
                .collect()
        };
        let mut unavailable = 0_u32;
        let mut restarted = false;
        let mut pages = 0_u32;
        loop {
            let page = match self
                .store
                .query_raw(Query::RefreshAttachmentIndex {
                    account,
                    before,
                    limit: 100,
                    cached_only: cached_only.clone(),
                    download,
                })
                .await
            {
                Ok(Response::RefreshAttachmentIndex(page)) => page,
                Err(f) if f.kind == FailureKind::NotFound && before.is_some() && !restarted => {
                    restarted = true;
                    before = None;
                    unavailable = 0;
                    continue;
                }
                _ => {
                    self.dirty.set(true);
                    return Err(());
                }
            };
            cached_only = page.cached_only;
            if page.unavailable > 0 && !cached_only.is_empty() {
                self.store.attachments_wait_for_sync(&cached_only);
            }
            unavailable = unavailable.saturating_add(page.unavailable);
            listed = listed.saturating_add(page.listed);
            pages = pages.saturating_add(1);
            // Show the first hits promptly. Coalesce intermediate refreshes
            // rather than repeatedly sorting the growing index for every page.
            // A page of downloads takes longer than that.
            if download || pages.is_power_of_two() || page.next.is_none() {
                self.dirty.set(true);
            }
            if page.next.is_none() {
                // Not before: a part of the count is no news.
                batch(|| {
                    self.unresolved.set(unavailable);
                    self.missed.set(download && unavailable > 0);
                });
                return Ok(());
            }
            if download {
                let done = listed.saturating_add(unavailable);
                self.fetching.set(Some(waiting.saturating_sub(done).max(1)));
            }
            if page.next == before {
                return Err(());
            }
            before = page.next;
        }
    }

    /// Loads the rows that answer `question`. The ones on screen stay until
    /// all of the new ones are here, and are replaced in one step.
    pub(super) async fn load(self, question: Question, more: bool) -> Result<(), ()> {
        let filter = question.1.clone();
        let (current, next) = self.display.with_untracked(|d| {
            if d.question.as_ref() == Some(&question) {
                (d.revision, d.next)
            } else {
                (None, None)
            }
        });
        if more && let Some(offset) = next {
            self.depth.replace(offset.saturating_add(PAGE));
            let page = page(self.store, &filter, offset).await?;
            if Some(page.revision) == current {
                self.display.update(|d| {
                    d.next = page.next;
                    d.append(page.groups.into_iter().map(Group::new));
                });
                return Ok(());
            }
        }
        // A changed revision can reorder even the first page. Stage the
        // complete requested prefix and swap once, keeping scroll position.
        let depth = self.depth.get();
        'reload: for _ in 0..PASSES {
            let mut hits = page(self.store, &filter, 0).await?;
            if !more && Some(hits.revision) == current && next.is_none_or(|offset| offset >= depth)
            {
                return Ok(());
            }
            let revision = hits.revision;
            let mut groups = Vec::new();
            loop {
                groups.extend(hits.groups.into_iter().map(Group::new));
                let Some(offset) = hits.next.filter(|&offset| offset < depth) else {
                    break;
                };
                hits = page(self.store, &filter, offset).await?;
                if hits.revision != revision {
                    continue 'reload;
                }
            }
            let mut asked = false;
            self.change_rows(|d| {
                asked = d.ask(question);
                d.revision = Some(revision);
                d.next = hits.next;
                d.total = usize::try_from(hits.total).unwrap_or(usize::MAX);
                d.incomplete = hits.incomplete;
                d.replace(groups);
            });
            if asked {
                self.cursor.to_top();
            }
            return Ok(());
        }
        Err(())
    }

    /// Selects every match, loaded or not.
    pub(super) async fn select_matches(self, question: Question) -> Result<(), ()> {
        'pass: for _ in 0..PASSES {
            let mut selection = Selection::default();
            let mut disclosures = HashMap::new();
            let mut offset = 0;
            let mut revision = None;
            loop {
                let hits = page(self.store, &question.1, offset).await?;
                if *revision.get_or_insert(hits.revision) != hits.revision {
                    continue 'pass;
                }
                self.display.with_untracked(|d| {
                    for hit in hits.groups {
                        let id = hit.group.message.id;
                        let expanded = d.choices.expanded(id);
                        if expanded {
                            disclosures.insert(id, hit.group.attachments.len() - hit.matched.len());
                        }
                        selection.insert_hit(hit, expanded);
                    }
                });
                let Some(next) = hits.next else { break };
                offset = next;
            }
            // The rows under the selection have to answer the same question,
            // of the same mail.
            let differs = || {
                self.display.with_untracked(|d| {
                    d.revision != revision || d.question.as_ref() != Some(&question)
                })
            };
            if differs() {
                self.load(question.clone(), false).await?;
                if differs() {
                    continue;
                }
            }
            self.display.update(|d| {
                d.choices.expanded = disclosures;
                d.set_selection(selection);
            });
            return Ok(());
        }
        Err(())
    }

    /// Finds the selected files again, on every page. It goes by the
    /// selection as it is now and needs nothing of the page after that, so
    /// the page may close. A cancellable operation must release its holder.
    pub(super) fn gather(self, holder: Holder) -> impl Future<Output = Option<Gathered>> + 'static {
        let gathered = self.gather_files(Some(holder), None);
        async move { gathered.await.map(|(files, _)| files) }
    }

    /// The checked rows are still the person's original selection. A retry
    /// asks only for files missing from the last completed batch.
    pub(super) fn retry_save(self) {
        let files = self.actions.unsaved_files();
        if !files.is_empty() {
            let gathered =
                self.gather_files(Some(Holder::fresh()), Some(Selection::for_retry(files)));
            self.actions
                .save_gathered(async move { gathered.await.map(|(files, _)| files) });
        }
    }

    /// Finding and comparing are local only. Return the existing mail
    /// metadata, including archived rows, without opening them on the server.
    pub(super) fn gather_local(
        self,
    ) -> impl Future<Output = Option<(Gathered, HashMap<MessageId, MessageSummary>)>> + 'static
    {
        self.gather_files(None, None)
    }

    fn gather_files(
        self,
        holder: Option<Holder>,
        retry: Option<Selection>,
    ) -> impl Future<Output = Option<(Gathered, HashMap<MessageId, MessageSummary>)>> + 'static
    {
        let (question, wanted, expanded) = self.display.with_untracked(|d| {
            (
                d.question.clone(),
                retry.unwrap_or_else(|| d.choices.selection.clone()),
                d.choices.expanded.keys().copied().collect::<HashSet<_>>(),
            )
        });
        let (store, gone, display, opening) = (self.store, self.gone, self.display, self.opening);
        // The rows stay as they are meanwhile: each message stored would
        // have the list read again, and take its files out of the selection.
        let finish = async move |files, missing, siblings: HashMap<_, _>| {
            if siblings.is_empty() {
                return Some((files, missing));
            }
            let holder = holder?;
            let fetched = fetch_archived(store, display, (opening, holder), files, &siblings).await;
            opening.release(holder);
            fetched.map(|(files, lost)| (files, missing + lost))
        };
        async move {
            let (_, mut filter) = question?;
            if let Some(message) = wanted.one_message()
                && ArchivedId::of(message).is_none()
            {
                filter.message = Some(message);
            }
            'pass: for _ in 0..PASSES {
                let mut left = wanted.clone();
                let mut messages = HashMap::new();
                let mut siblings = HashMap::new();
                let mut files = Vec::with_capacity(wanted.count);
                let mut offset = 0;
                let mut revision = None;
                loop {
                    let hits = page(store, &filter, offset).await.ok()?;
                    let current = *revision.get_or_insert(hits.revision);
                    if current != hits.revision {
                        continue 'pass;
                    }
                    for hit in hits.groups {
                        let id = hit.group.message.id;
                        if left.parts(id, hit.generation).is_none() {
                            continue;
                        }
                        if holder.is_none() {
                            messages.insert(id, hit.group.message);
                        } else if ArchivedId::of(id).is_some() {
                            siblings.insert(id, hit.group.attachments.clone());
                        }
                        // A local-only or recent result can lose one sibling
                        // without losing the message or changing its source.
                        let matched = (!expanded.contains(&id)
                            && hit.matched.len() != hit.group.attachments.len())
                        .then(|| hit.matched.into_iter().collect::<HashSet<_>>());
                        for file in hit.group.attachments {
                            if matched.as_ref().is_none_or(|m| m.contains(&file.part))
                                && left.take(id, hit.generation, &file.part)
                            {
                                files.push((id, hit.generation, file));
                            }
                        }
                    }
                    if left.count == 0 {
                        return Some((finish(files, 0, siblings).await?, messages));
                    }
                    let Some(next) = hits.next else {
                        let missing = left.count;
                        gone.try_set(Some((current, left)));
                        return Some((finish(files, missing, siblings).await?, messages));
                    };
                    offset = next;
                }
            }
            None
        }
    }

    pub(super) fn select_all(self) {
        if self.display.with_untracked(|d| d.next.is_none() || d.all()) {
            self.display.update(Display::select_all_loaded);
        } else {
            self.pending.set(Some(super::Pending::Select));
        }
    }
}
