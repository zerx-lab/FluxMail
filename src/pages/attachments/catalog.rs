//! Source scanning and result paging are independent. A new search cancels
//! old result requests, not the work of resolving pending message metadata.
use std::collections::{HashMap, HashSet};

use fluxmail_proto::{
    AccountId, AttachmentFilter, AttachmentResults, FailureKind, Query, Response,
};

use super::{
    Center,
    model::{Display, Group, Selection},
};

pub(super) const PAGE: u32 = 50;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Bulk {
    Select,
    Save,
}

impl Center {
    pub(super) async fn scan(self, account: Option<AccountId>) -> Result<(), ()> {
        let mut before = None;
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
                    cached_only: self.cached_only.get(),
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
            self.cached_only.replace(page.cached_only);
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

    async fn page(self, filter: &AttachmentFilter, offset: u32) -> Result<AttachmentResults, ()> {
        match self
            .store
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

    pub(super) async fn load(self, filter: AttachmentFilter, more: bool) -> Result<(), ()> {
        let (current, next) = self.display.with_untracked(|d| (d.revision, d.next));
        if more && let Some(offset) = next {
            self.depth.replace(offset.saturating_add(PAGE));
            let page = self.page(&filter, offset).await?;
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
        'reload: for attempt in 0..2 {
            let mut page = self.page(&filter, 0).await?;
            if !more && Some(page.revision) == current && next.is_none_or(|offset| offset >= depth)
            {
                return Ok(());
            }
            let revision = page.revision;
            let mut groups = Vec::new();
            loop {
                groups.extend(page.groups.into_iter().map(Group::new));
                let Some(offset) = page.next.filter(|&offset| offset < depth) else {
                    break;
                };
                page = self.page(&filter, offset).await?;
                if page.revision != revision {
                    if attempt == 0 {
                        continue 'reload;
                    }
                    return Err(());
                }
            }
            self.display.update(|d| {
                d.revision = Some(revision);
                d.next = page.next;
                d.total = usize::try_from(page.total).unwrap_or(usize::MAX);
                d.incomplete = page.incomplete;
                d.replace(groups);
            });
            return Ok(());
        }
        Err(())
    }

    pub(super) async fn collect(self, filter: AttachmentFilter, operation: Bulk) -> Result<(), ()> {
        let revision = self.display.with_untracked(|d| d.revision).ok_or(())?;
        let mut selection = Selection::default();
        let mut disclosures = HashMap::new();
        let mut files = Vec::new();
        let mut offset = 0;
        loop {
            let page = self.page(&filter, offset).await?;
            if page.revision != revision
                || self
                    .display
                    .with_untracked(|d| d.revision != Some(revision))
            {
                self.dirty.set(true);
                return Err(());
            }
            self.display.with_untracked(|d| {
                for hit in page.groups {
                    let id = hit.group.message.id;
                    let expanded = d.choices.expanded(id);
                    if expanded {
                        disclosures.insert(id, hit.group.attachments.len() - hit.matched.len());
                    }
                    match operation {
                        Bulk::Select if expanded => selection.insert(
                            id,
                            hit.generation,
                            hit.group.attachments.into_iter().map(|f| f.part),
                        ),
                        Bulk::Select => selection.insert(id, hit.generation, hit.matched),
                        Bulk::Save => {
                            let Some(parts) = d.choices.selection.parts(id, hit.generation) else {
                                continue;
                            };
                            let filter_parts =
                                !expanded && hit.matched.len() != hit.group.attachments.len();
                            let matched = filter_parts
                                .then(|| hit.matched.into_iter().collect::<HashSet<_>>());
                            for file in hit.group.attachments {
                                if parts.contains(&file.part)
                                    && matched.as_ref().is_none_or(|set| set.contains(&file.part))
                                {
                                    files.push((id, hit.generation, file));
                                }
                            }
                        }
                    }
                }
            });
            if operation == Bulk::Save
                && self
                    .display
                    .with_untracked(|d| files.len() == d.choices.selection.count)
            {
                break;
            }
            let Some(next) = page.next else { break };
            offset = next;
        }
        match operation {
            Bulk::Select => self.display.update(|d| {
                d.choices.expanded = disclosures;
                d.set_selection(selection);
            }),
            Bulk::Save
                if !files.is_empty()
                    && self
                        .display
                        .with_untracked(|d| files.len() == d.choices.selection.count) =>
            {
                self.actions.save_indexed_batch(files, revision)
            }
            Bulk::Save => {
                self.display
                    .update(|d| d.recover_selection(files, disclosures));
                return Err(());
            }
        }
        Ok(())
    }

    pub(super) fn select_all(self) {
        if self.display.with_untracked(|d| d.next.is_none() || d.all()) {
            self.display.update(Display::select_all_loaded);
        } else {
            self.start_bulk(Bulk::Select);
        }
    }
}
