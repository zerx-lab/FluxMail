//! Keep a parse with its message. Visibility and cached byte counts are live,
//! so hiding a sibling or evicting a part never requires reparsing its peers.
use fluxmail_proto::{
    AccountId, Attachment, AttachmentCategory, AttachmentFilter, AttachmentGroup,
    AttachmentLocation, AttachmentMatch, AttachmentOrder, AttachmentRef, AttachmentResults,
    Correspondent, MailView, MailboxRole, MessageId, PartId,
};

use super::{CachedPart, StorageData, StoredMessage};
use crate::AttachmentListing;

fn contacts_contain<'a>(contacts: impl Iterator<Item = &'a Correspondent>, needle: &str) -> bool {
    let mut text = String::new();
    for contact in contacts {
        for value in contact.name.iter().chain(std::iter::once(&contact.address)) {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&value.to_lowercase());
        }
    }
    text.contains(needle)
}

#[derive(Default)]
pub(super) struct Clock {
    pub(super) source: u64,
    pub(super) revision: u64,
    /// Moves with every recorded or cleared use.
    pub(super) recent: u64,
}

impl Clock {
    /// Messages changed: another pass may find something to list.
    pub(super) fn changed(&mut self) -> u64 {
        self.source += 1;
        self.filled()
    }

    /// Only the index, or a cache it is made from, changed.
    pub(super) fn filled(&mut self) -> u64 {
        self.revision += 1;
        self.revision
    }

    /// The message has another MIME source: nothing listed or cached holds.
    pub(super) fn replaced(&mut self, message: &mut StoredMessage) {
        message.generation = self.changed();
        message.token = message.generation;
        message.indexed = None;
        message.waiting = true;
        message.parts.clear();
    }

    /// The row names another server message, also described by none of it.
    pub(super) fn renamed(&mut self, message: &mut StoredMessage) {
        self.replaced(message);
        message.structure = None;
    }

    /// More is known of the same source: the files listed stay to be
    /// compared with what it holds.
    pub(super) fn learned(&mut self, message: &mut StoredMessage) {
        message.token = self.filled();
        message.waiting = true;
        if let Some(listing) = &mut message.indexed {
            listing.incomplete = false;
            listing.refused = false;
        }
    }
}

impl StoredMessage {
    pub(super) fn cached_len(&self, part: &PartId) -> Option<u64> {
        self.parts
            .iter()
            .find(|cached| cached.part == *part)
            .map(|cached| u64::try_from(cached.data.len()).unwrap())
    }
}

impl StorageData {
    pub(super) fn member(&self, id: MessageId, part: &PartId, generation: u64) -> bool {
        self.listed(id, part, generation)
            && self
                .location(id)
                .is_some_and(|(message, _)| !message.waiting && self.candidate(message, None))
    }

    /// Whether that names a file of the current listing, shown or not.
    fn listed(&self, id: MessageId, part: &PartId, generation: u64) -> bool {
        self.location(id).is_some_and(|(message, _)| {
            message.generation == generation
                && message
                    .indexed
                    .as_ref()
                    .is_some_and(|index| index.files.iter().any(|file| file.part == *part))
        })
    }

    pub(super) fn forget_usage(&mut self, id: MessageId) {
        self.recent.retain(|(message, _)| *message != id);
        for row in &mut self.outbox {
            row.sources.retain(|(message, _)| *message != id);
        }
    }

    /// Drops the uses of files of `id` that are not among `kept`.
    fn keep_usage(&mut self, id: MessageId, kept: &[PartId]) {
        let stays = |message: MessageId, part: &PartId| message != id || kept.contains(part);
        self.recent.retain(|(message, part)| stays(*message, part));
        for row in &mut self.outbox {
            row.sources.retain(|(message, part)| stays(*message, part));
        }
    }

    /// Gives the files kept, used or on their way out of `from` to `to`,
    /// another row of the same message. A listing of `to` that names a part
    /// differently does not get it. One not listed yet gets the listing too,
    /// for its own to be compared with. It counts as read when nothing of
    /// `to` is stored to read: its account may not tell more. The body of
    /// `from` is not handed over, so none of the files is local.
    pub(super) fn hand_over_files(&mut self, from: MessageId, to: MessageId) {
        let named = |files: &[Attachment]| -> Vec<_> {
            files
                .iter()
                .map(|file| (file.part.clone(), file.name.clone(), file.mime_type.clone()))
                .collect()
        };
        let Some((source, _)) = self.location(from) else {
            return;
        };
        let Some(listing) = source.indexed.as_ref().filter(|l| !l.files.is_empty()) else {
            return;
        };
        let read = !source.waiting;
        let old = named(&listing.files);
        let mut listing = AttachmentListing {
            files: listing.files.clone(),
            incomplete: listing.incomplete,
            refused: listing.refused,
        };
        for file in &mut listing.files {
            file.location = AttachmentLocation::Remote;
        }
        let pinned: Vec<_> = source
            .parts
            .iter()
            .filter(|cached| cached.retained)
            .map(|cached| (cached.part.clone(), cached.data.clone()))
            .collect();
        let mut seq = self.last_part;
        let Some(holder) = self.message_mut(to) else {
            return;
        };
        if holder.indexed.is_none() {
            if read && holder.raw.is_none() && holder.structure.is_none() {
                holder.waiting = false;
            } else {
                listing.incomplete = false;
                listing.refused = false;
            }
        }
        let new = named(&holder.indexed.get_or_insert(listing).files);
        let same = |part: &PartId| old.iter().any(|file| file.0 == *part && new.contains(file));
        for (part, data) in pinned.into_iter().filter(|(part, _)| same(part)) {
            if let Some(cached) = holder.parts.iter_mut().find(|cached| cached.part == part) {
                cached.retained = true;
            } else {
                seq += 1;
                holder.parts.push(CachedPart {
                    part,
                    data,
                    retained: true,
                    seq,
                });
            }
        }
        self.last_part = seq;
        // The later of two uses of the same file counts.
        let mut recent = std::mem::take(&mut self.recent);
        for (message, part) in &mut recent {
            if *message == from && same(part) {
                *message = to;
            }
        }
        let mut seen = Vec::new();
        for used in recent.into_iter().rev() {
            if !seen.contains(&used) {
                seen.push(used);
            }
        }
        self.recent = seen.into_iter().rev().collect();
        for row in &mut self.outbox {
            for (message, part) in &mut row.sources {
                if *message == from && same(part) {
                    *message = to;
                }
            }
        }
    }

    pub(super) fn record_use(&mut self, id: MessageId, part: PartId) {
        self.recent.retain(|(m, p)| *m != id || *p != part);
        self.recent.push_back((id, part));
        if self.recent.len() > 50 {
            self.recent.pop_front();
        }
        self.catalog.recent += 1;
        self.writes += 1;
    }

    pub(super) fn retain_file(&mut self, source: &AttachmentRef, data: Option<&[u8]>) -> bool {
        let known = if data.is_some() {
            self.member(source.message, &source.part, source.generation)
        } else {
            self.listed(source.message, &source.part, source.generation)
        };
        if !known {
            return false;
        }
        let seq = self.last_part + 1;
        let Some(message) = self.message_mut(source.message) else {
            return false;
        };
        let cached = message.parts.iter_mut().find(|c| c.part == source.part);
        match (cached, data) {
            (Some(cached), Some(bytes)) => {
                if cached.data != bytes {
                    bytes.clone_into(&mut cached.data);
                } else if cached.retained {
                    return true;
                }
                cached.retained = true;
            }
            (None, Some(bytes)) => {
                message.parts.push(CachedPart {
                    part: source.part.clone(),
                    data: bytes.to_vec(),
                    retained: true,
                    seq,
                });
                self.last_part = seq;
            }
            (Some(cached), None) if cached.retained => cached.retained = false,
            (_, None) => return true,
        }
        self.catalog.revision += 1;
        self.writes += 1;
        true
    }

    pub(super) fn message_and_clock(
        &mut self,
        id: MessageId,
    ) -> Option<(&mut StoredMessage, &mut Clock)> {
        let message = self.messages.iter_mut().find(|m| m.summary.id == id)?;
        Some((message, &mut self.catalog))
    }

    /// Whether the message counts in the index as it is now.
    pub(super) fn eligible(&self, id: MessageId) -> bool {
        self.messages
            .iter()
            .any(|message| message.summary.id == id && self.candidate(message, None))
    }

    pub(super) fn candidate(&self, message: &StoredMessage, account: Option<AccountId>) -> bool {
        (message.legacy_imap
            || message.summary.has_attachments != Some(false)
            || message.structure.is_some())
            && account.is_none_or(|id| message.summary.account == id)
            && self.in_view(MailView::Everything, message)
    }

    pub(super) fn publish(
        &mut self,
        id: MessageId,
        token: Option<u64>,
        mut listing: AttachmentListing,
    ) -> bool {
        let Some((message, clock)) = self.message_and_clock(id) else {
            return false;
        };
        if let Some(token) = token {
            if message.token != token {
                return false;
            }
            if !message.waiting {
                return true;
            }
        }
        for file in &mut listing.files {
            if file.location == AttachmentLocation::Cached {
                file.location = AttachmentLocation::Remote;
            }
        }
        let named = |files: &[Attachment]| -> Vec<_> {
            files
                .iter()
                .map(|file| (file.part.clone(), file.name.clone(), file.mime_type.clone()))
                .collect()
        };
        let held = message.indexed.as_ref();
        let files = named(&listing.files);
        let differs = held.is_some_and(|held| named(&held.files) != files);
        // The files that are what they were, whatever became of the others.
        let kept: Vec<PartId> = held
            .map(|held| named(&held.files))
            .unwrap_or_default()
            .into_iter()
            .filter(|file| files.contains(file))
            .map(|file| file.0)
            .collect();
        // A scan reads its own results; whoever else lists a message has to
        // say so when that shows. A waiting message showed nothing.
        let news = token.is_none()
            && if message.waiting {
                listing.incomplete || !listing.files.is_empty()
            } else {
                differs || held.is_none_or(|held| held.incomplete != listing.incomplete)
            };
        let revision = if news {
            clock.changed()
        } else {
            clock.filled()
        };
        if differs {
            message.generation = revision;
            message.token = revision;
            message.parts.retain(|cached| kept.contains(&cached.part));
        }
        message.indexed = Some(listing);
        message.waiting = false;
        if differs {
            self.keep_usage(id, &kept);
        }
        self.writes += 1;
        true
    }

    pub(super) fn retry(&mut self, account: Option<AccountId>) {
        let mut waiting = false;
        for message in &mut self.messages {
            if account.is_none_or(|id| message.summary.account == id)
                && message.indexed.as_ref().is_some_and(|held| held.refused)
            {
                // It may be all that says the message has files.
                message.legacy_imap |= message.structure.take().is_some();
                self.catalog.learned(message);
                waiting = true;
            }
        }
        if waiting {
            self.catalog.changed();
            self.writes += 1;
        }
    }

    pub(super) fn results(
        &self,
        filter: &AttachmentFilter,
        offset: u32,
        limit: u32,
    ) -> AttachmentResults {
        let mut results = AttachmentResults {
            revision: self.catalog.revision
                + if filter.recent {
                    self.catalog.recent
                } else {
                    0
                },
            ..Default::default()
        };
        let query = filter.query.to_lowercase();
        let terms: Vec<_> = query.split_whitespace().collect();
        let from = filter.from.as_deref().map(str::to_lowercase);
        let to = filter.to.as_deref().map(str::to_lowercase);
        let suffix = filter
            .extension
            .as_ref()
            .map(|ext| format!(".{}", ext.to_lowercase()));
        let by_size = !filter.recent
            && matches!(
                filter.sort,
                AttachmentOrder::Largest | AttachmentOrder::Smallest
            );
        let mut hits = Vec::new();
        for message in &self.messages {
            let Some(index) = &message.indexed else {
                continue;
            };
            if filter.message.is_some_and(|id| id != message.summary.id)
                || message.waiting
                || !self.candidate(message, filter.account)
            {
                continue;
            }
            results.incomplete = results
                .incomplete
                .saturating_add(u32::from(index.incomplete));
            let summary = &message.summary;
            let sent = self
                .mailbox(summary.mailbox)
                .is_some_and(|b| b.mailbox.role == MailboxRole::Sent);
            if index.files.is_empty()
                || filter.sent.is_some_and(|wanted| wanted != sent)
                || filter
                    .dates
                    .is_some_and(|(start, end)| !(start..=end).contains(&summary.date))
                || from
                    .as_ref()
                    .is_some_and(|s| !contacts_contain(summary.from.iter(), s))
                || to
                    .as_ref()
                    .is_some_and(|s| !contacts_contain(summary.to.iter().chain(&summary.cc), s))
            {
                continue;
            }
            let context = (!terms.is_empty()).then(|| AttachmentFilter::context(summary));
            let mut matched = Vec::new();
            let mut rank = 0_u64;
            for file in &index.files {
                if filter.kind != AttachmentCategory::All && filter.kind != file.category() {
                    continue;
                }
                if context.is_some() || suffix.is_some() {
                    let name = file.name.as_deref().unwrap_or_default().to_lowercase();
                    if suffix.as_ref().is_some_and(|ext| !name.ends_with(ext))
                        || context.as_ref().is_some_and(|text| {
                            terms
                                .iter()
                                .any(|&term| !name.contains(term) && !text.contains(term))
                        })
                    {
                        continue;
                    }
                }
                if by_size
                    || filter.min_size.is_some()
                    || filter.max_size.is_some()
                    || filter.local_only
                {
                    let cached = message.cached_len(&file.part);
                    let size = cached.unwrap_or(file.size);
                    if (filter.local_only && !file.location.is_local() && cached.is_none())
                        || filter.min_size.is_some_and(|min| size < min)
                        || filter.max_size.is_some_and(|max| size > max)
                    {
                        continue;
                    }
                    if by_size {
                        rank = rank.saturating_add(size);
                    }
                }
                if filter.recent {
                    let Some(position) = self
                        .recent
                        .iter()
                        .position(|(id, part)| *id == summary.id && *part == file.part)
                    else {
                        continue;
                    };
                    rank = rank.max(u64::try_from(position).unwrap());
                }
                matched.push(&file.part);
            }
            if !matched.is_empty() {
                results.total = results
                    .total
                    .saturating_add(u32::try_from(matched.len()).unwrap_or(u32::MAX));
                hits.push((message, index, sent, matched, rank));
            }
        }
        hits.sort_unstable_by(|a, b| {
            if filter.recent {
                return b.4.cmp(&a.4);
            }
            let left = (a.0.summary.date, a.0.summary.id);
            let right = (b.0.summary.date, b.0.summary.id);
            match filter.sort {
                AttachmentOrder::Newest => right.cmp(&left),
                AttachmentOrder::Oldest => left.cmp(&right),
                AttachmentOrder::Largest => b.4.cmp(&a.4).then_with(|| right.cmp(&left)),
                AttachmentOrder::Smallest => a.4.cmp(&b.4).then_with(|| right.cmp(&left)),
            }
        });
        let end = offset.saturating_add(limit);
        results.next = (end > offset && usize::try_from(end).unwrap() < hits.len()).then_some(end);
        for (message, index, sent, matched, _) in hits
            .into_iter()
            .skip(usize::try_from(offset).unwrap())
            .take(usize::try_from(limit).unwrap())
        {
            let mut attachments = index.files.clone();
            let mut retained = Vec::new();
            for file in &mut attachments {
                if let Some(cached) = message.parts.iter().find(|c| c.part == file.part) {
                    file.location = AttachmentLocation::Cached;
                    file.size = u64::try_from(cached.data.len()).unwrap();
                    if cached.retained {
                        retained.push(file.part.clone());
                    }
                }
            }
            results.groups.push(AttachmentMatch {
                generation: message.generation,
                group: AttachmentGroup {
                    message: message.summary.clone(),
                    attachments,
                },
                matched: matched.into_iter().cloned().collect(),
                retained,
                sent,
            });
        }
        // Archived files follow whatever the filter and the order: those are
        // the database's to tell.
        if filter.message.is_none()
            && !filter.local_only
            && !filter.recent
            && results.next.is_none()
        {
            for stored in &self.mailboxes {
                let mailbox = &stored.mailbox;
                let held = self.archive.get(&mailbox.id).map(|(_, held)| held);
                if filter.account.is_some_and(|id| id != mailbox.account) {
                    continue;
                }
                for message in held.into_iter().flatten() {
                    results.total += u32::try_from(message.files.len()).unwrap();
                    results.groups.push(message.clone().listed(
                        super::archived_id(mailbox.id, &message.remote),
                        mailbox.account,
                        mailbox.id,
                        mailbox.role == MailboxRole::Sent,
                    ));
                }
            }
        }
        results
    }
}
