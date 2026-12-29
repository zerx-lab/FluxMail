//! Source scanning and result paging are independent. A new search cancels
//! old result requests, not the work of resolving pending message metadata.
use std::collections::{HashMap, HashSet};

use super::{
    Center,
    model::{Display, Group, Question, Selection},
};
use crate::store::Store;
use fluxmail_proto::{
    AccountId, Attachment, AttachmentFilter, AttachmentResults, Command, FailureKind, MessageId,
    MessageSummary, Query, Response,
};

pub(super) const PAGE: u32 = 50;

/// How often a pass over all pages starts again because mail arrived or
/// moved meanwhile: its offsets hold for one revision only.
const PASSES: usize = 8;

/// The files of a selection that are still there, and how many are not.
pub(super) type Gathered = (Vec<(MessageId, u64, Attachment)>, usize);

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

impl Center {
    /// Resolves what the index still lacks. `retry` also asks again about the
    /// messages a server refused to describe, and the accounts it refused to
    /// sign in, which scans skip otherwise.
    pub(super) async fn scan(self, account: Option<AccountId>, retry: bool) -> Result<(), ()> {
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
            self.unresolved.set(unavailable);
            pages = pages.saturating_add(1);
            // Show the first hits promptly. Coalesce intermediate refreshes
            // rather than repeatedly sorting the growing index for every page.
            if pages.is_power_of_two() || page.next.is_none() {
                self.dirty.set(true);
            }
            if page.next.is_none() {
                return Ok(());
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
    /// the page may close. `None` if the files could not be looked up.
    pub(super) fn gather(self) -> impl Future<Output = Option<Gathered>> + 'static {
        let gathered = self.gather_with_messages(false);
        async move { gathered.await.map(|(files, _)| files) }
    }

    /// The checked rows are still the person's original selection. A retry
    /// asks only for files missing from the last completed batch.
    pub(super) fn retry_save(self) {
        let files = self.actions.unsaved_files();
        if !files.is_empty() {
            let gathered = self.gather_files(false, Some(Selection::for_retry(files)));
            self.actions
                .save_gathered(async move { gathered.await.map(|(files, _)| files) });
        }
    }

    pub(super) fn gather_with_messages(
        self,
        include_messages: bool,
    ) -> impl Future<Output = Option<(Gathered, HashMap<MessageId, MessageSummary>)>> + 'static
    {
        self.gather_files(include_messages, None)
    }

    fn gather_files(
        self,
        include_messages: bool,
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
        let (store, gone) = (self.store, self.gone);
        async move {
            let (_, filter) = question?;
            'pass: for _ in 0..PASSES {
                let mut left = wanted.clone();
                let mut messages = HashMap::new();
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
                        if include_messages {
                            messages.insert(id, hit.group.message);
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
                        return Some(((files, 0), messages));
                    }
                    let Some(next) = hits.next else {
                        let missing = left.count;
                        gone.try_set(Some((current, left)));
                        return Some(((files, missing), messages));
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
