//! Keep a parse with its message. Visibility and cached byte counts are live,
//! so hiding a sibling or evicting a part never requires reparsing its peers.
use fluxmail_proto::{
    AccountId, Attachment, AttachmentCategory, AttachmentFilter, AttachmentGroup,
    AttachmentLocation, AttachmentMatch, AttachmentOrder, AttachmentResults, MailView, MailboxRole,
    MessageId, PartId,
};

use super::{StorageData, StoredMessage};
use crate::AttachmentListing;

#[derive(Default)]
pub(super) struct Clock {
    pub(super) source: u64,
    pub(super) revision: u64,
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
        let differs = held.is_some_and(|held| named(&held.files) != named(&listing.files));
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
            message.parts.clear();
        }
        message.indexed = Some(listing);
        message.waiting = false;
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
            revision: self.catalog.revision,
            ..Default::default()
        };
        let query = filter.query.to_lowercase();
        let terms: Vec<_> = query.split_whitespace().collect();
        let by_size = matches!(
            filter.sort,
            AttachmentOrder::Largest | AttachmentOrder::Smallest
        );
        let mut hits = Vec::new();
        for message in &self.messages {
            let Some(index) = &message.indexed else {
                continue;
            };
            if message.waiting || !self.candidate(message, filter.account) {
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
            {
                continue;
            }
            let context = (!terms.is_empty()).then(|| AttachmentFilter::context(summary));
            let mut matched = Vec::new();
            let mut bytes = 0_u64;
            for file in &index.files {
                if filter.kind != AttachmentCategory::All && filter.kind != file.category() {
                    continue;
                }
                if let Some(context) = &context {
                    let name = file.name.as_deref().unwrap_or_default().to_lowercase();
                    if !terms
                        .iter()
                        .all(|&term| name.contains(term) || context.contains(term))
                    {
                        continue;
                    }
                }
                matched.push(&file.part);
                if by_size {
                    bytes =
                        bytes.saturating_add(message.cached_len(&file.part).unwrap_or(file.size));
                }
            }
            if !matched.is_empty() {
                results.total = results
                    .total
                    .saturating_add(u32::try_from(matched.len()).unwrap_or(u32::MAX));
                hits.push((message, index, sent, matched, bytes));
            }
        }
        hits.sort_unstable_by(|a, b| {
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
            for file in &mut attachments {
                if let Some(size) = message.cached_len(&file.part) {
                    file.location = AttachmentLocation::Cached;
                    file.size = size;
                }
            }
            results.groups.push(AttachmentMatch {
                generation: message.generation,
                group: AttachmentGroup {
                    message: message.summary.clone(),
                    attachments,
                },
                matched: matched.into_iter().cloned().collect(),
                sent,
            });
        }
        results
    }
}
