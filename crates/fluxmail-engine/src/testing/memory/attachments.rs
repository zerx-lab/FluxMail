//! Keep a parse with its message. Visibility and cached byte counts are live,
//! so hiding a sibling or evicting a part never requires reparsing its peers.
use fluxmail_proto::{
    AccountId, Attachment, AttachmentCategory, AttachmentFilter, AttachmentGroup,
    AttachmentLocation, AttachmentMatch, AttachmentOrder, AttachmentResults, MailView, MailboxId,
    MailboxRole, MessageId, PartId,
};

use super::{StorageData, StoredMessage};

#[derive(Default)]
pub(super) struct Clock {
    pub(super) source: u64,
    pub(super) revision: u64,
}

impl Clock {
    pub(super) fn changed(&mut self) -> u64 {
        self.source += 1;
        self.revision += 1;
        self.source
    }

    pub(super) fn invalidate(&mut self, message: &mut StoredMessage) {
        message.generation = self.changed();
        message.indexed = None;
    }
}

pub(super) struct Indexed {
    files: Vec<Attachment>,
    incomplete: bool,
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

    pub(super) fn invalidate_mailbox(&mut self, mailbox: MailboxId) {
        let generation = self.catalog.changed();
        for message in &mut self.messages {
            if message.summary.mailbox == mailbox {
                message.generation = generation;
                message.indexed = None;
            }
        }
    }

    pub(super) fn candidate(&self, message: &StoredMessage, account: Option<AccountId>) -> bool {
        (message.summary.has_attachments != Some(false) || message.structure.is_some())
            && account.is_none_or(|id| message.summary.account == id)
            && self.in_view(MailView::Everything, message)
    }

    pub(super) fn publish(
        &mut self,
        id: MessageId,
        generation: u64,
        files: &[Attachment],
        incomplete: bool,
    ) -> bool {
        let Some(position) = self.messages.iter().position(|m| {
            m.summary.id == id && m.generation == generation && self.candidate(m, None)
        }) else {
            return false;
        };
        let Some(message) = self.messages.get_mut(position) else {
            return false;
        };
        if message.indexed.is_some() {
            return true;
        }
        let mut files = files.to_vec();
        for file in &mut files {
            if file.location == AttachmentLocation::Cached {
                file.location = AttachmentLocation::Remote;
            }
        }
        message.indexed = Some(Indexed { files, incomplete });
        self.catalog.revision += 1;
        self.writes += 1;
        true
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
            if !self.candidate(message, filter.account) {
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
