//! Newest-first attachment groups. The cursor belongs to the scan, not the
//! output: a page of inline images or inaccessible messages still advances.

use std::collections::HashSet;

use fluxmail_proto::{
    AccountId, Attachment, AttachmentGroup, AttachmentLocation, AttachmentPage, AttachmentProgress,
    MessageId, MessageSummary, ServerSettings,
};

use super::Engine;
use crate::driver::{Request, imap::structure};
use crate::{Error, RemoteErrorKind, ops, parse};

/// Yield a continuation rather than monopolizing the sync worker or skipping
/// candidates once a page has required this many network lookups.
const STRUCTURES_PER_PAGE: usize = 8;

struct Scan {
    requests: usize,
    offline: HashSet<AccountId>,
}

struct Parsed {
    generation: u64,
    files: Vec<Attachment>,
    incomplete: bool,
}

impl Engine {
    pub(super) fn attachment_page(
        &self,
        account: Option<AccountId>,
        before: Option<MessageId>,
        limit: u32,
        cached_only: Vec<AccountId>,
    ) -> Result<AttachmentPage, Error> {
        let mut groups = Vec::new();
        let progress =
            self.scan_attachments(account, before, limit, cached_only, Some(&mut groups))?;
        Ok(AttachmentPage {
            groups,
            next: progress.next,
            unavailable: progress.unavailable,
            cached_only: progress.cached_only,
        })
    }

    pub(super) fn refresh_attachment_index(
        &self,
        account: Option<AccountId>,
        before: Option<MessageId>,
        limit: u32,
        cached_only: Vec<AccountId>,
    ) -> Result<AttachmentProgress, Error> {
        self.scan_attachments(account, before, limit, cached_only, None)
    }

    /// Legacy pages return every group directly. Index refreshes visit only
    /// pending candidates, including successful parses that yield no files.
    fn scan_attachments(
        &self,
        account: Option<AccountId>,
        before: Option<MessageId>,
        limit: u32,
        cached_only: Vec<AccountId>,
        groups: Option<&mut Vec<AttachmentGroup>>,
    ) -> Result<AttachmentProgress, Error> {
        let progress = AttachmentProgress {
            next: None,
            unavailable: 0,
            cached_only,
        };
        if limit == 0 {
            return Ok(progress);
        }
        let limit = limit.min(Self::MAX_PAGE_SIZE);
        let storage = self.shared.lock()?;
        if let Some(id) = before
            && !storage
                .message_location(id)?
                .is_some_and(|location| account.is_none_or(|a| a == location.account))
        {
            return Err(Error::MessageNotFound(id));
        }
        if groups.is_some() {
            let candidates = storage.attachment_candidates(account, before, limit + 1)?;
            drop(storage);
            self.process_candidates(
                candidates.into_iter().map(|message| (message, None)),
                limit,
                progress,
                groups,
            )
        } else {
            let candidates = storage.attachment_pending(account, before, limit + 1)?;
            drop(storage);
            self.process_candidates(
                candidates
                    .into_iter()
                    .map(|(message, token)| (message, Some(token))),
                limit,
                progress,
                None,
            )
        }
    }

    fn process_candidates(
        &self,
        candidates: impl Iterator<Item = (MessageSummary, Option<u64>)>,
        limit: u32,
        mut progress: AttachmentProgress,
        mut groups: Option<&mut Vec<AttachmentGroup>>,
    ) -> Result<AttachmentProgress, Error> {
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let mut scan = Scan {
            requests: 0,
            offline: progress.cached_only.drain(..).collect(),
        };
        let mut last = None;
        for (index, (mut message, generation)) in candidates.enumerate() {
            if index == limit || scan.requests == STRUCTURES_PER_PAGE {
                progress.next = last;
                break;
            }
            let id = message.id;
            last = Some(id);
            let Some(Parsed {
                generation,
                mut files,
                incomplete,
            }) = self.catalog_message(&mut message, generation, &mut scan)?
            else {
                progress.unavailable += 1;
                continue;
            };
            let Some(groups) = &mut groups else {
                // The results query counts persisted incomplete messages.
                // A stale write is left for a later pass, never a negative hit.
                if !self
                    .shared
                    .lock()?
                    .index_attachments(&message, generation, &files, incomplete)?
                {
                    progress.unavailable += 1;
                }
                continue;
            };
            progress.unavailable += u32::from(incomplete);
            if !files.is_empty() {
                let cached = self.shared.lock()?.cached_parts(id)?;
                for file in &mut files {
                    if let Some(&size) = cached.get(&file.part) {
                        file.location = AttachmentLocation::Cached;
                        file.size = size;
                    }
                }
                groups.push(AttachmentGroup {
                    message,
                    attachments: files,
                });
            }
        }
        progress.cached_only.extend(scan.offline);
        progress.cached_only.sort_unstable();
        Ok(progress)
    }

    fn catalog_message(
        &self,
        message: &mut MessageSummary,
        mut generation: Option<u64>,
        scan: &mut Scan,
    ) -> Result<Option<Parsed>, Error> {
        let id = message.id;
        let mut fetched = false;
        loop {
            // Fetching a structure changes the source token. Re-snapshot once
            // under the same lock and prefer a whole message that raced it.
            let (token, raw, cached) = {
                let storage = self.shared.lock()?;
                if fetched {
                    let Some(current) = storage.summaries(&[id])?.pop() else {
                        return Ok(None);
                    };
                    if current.account != message.account {
                        return Ok(None);
                    }
                    *message = current;
                    generation = None;
                }
                let token = match generation {
                    Some(token) => token,
                    None => match storage.attachment_generation(id)? {
                        Some(token) => token,
                        None => return Ok(None),
                    },
                };
                let raw = storage.message_body(id)?;
                let cached = if raw.is_none() {
                    storage.message_structure(id)?
                } else {
                    None
                };
                (token, raw, cached)
            };
            let files = if let Some(raw) = raw {
                parse::catalog_files(id, &raw)
            } else if let Some(root) = cached.as_deref().and_then(structure::decode) {
                let shape = structure::structure(&root, &|_| false);
                parse::catalog_from_structure(id, &shape).filter(|files| {
                    files
                        .iter()
                        .all(|file| structure::find(&root, &file.part.0).is_some())
                })
            } else if !fetched && self.catalog_structure(message, token, scan)? {
                fetched = true;
                continue;
            } else {
                return Ok(None);
            };
            let Some(mut files) = files else {
                return Ok(None);
            };
            // A CID without an explicit inline disposition can still be
            // embedded by the HTML. Only a whole message can resolve that.
            let mut incomplete = files.is_empty() && message.has_attachments == Some(true);
            files.retain(|file| {
                if file.inline {
                    return false;
                }
                if file.location == AttachmentLocation::Remote && file.content_id.is_some() {
                    incomplete = true;
                    return false;
                }
                true
            });
            return Ok(Some(Parsed {
                generation: token,
                files,
                incomplete,
            }));
        }
    }

    fn catalog_structure(
        &self,
        message: &MessageSummary,
        generation: u64,
        scan: &mut Scan,
    ) -> Result<bool, Error> {
        let account = message.account;
        let id = message.id;
        if scan.offline.contains(&account) {
            return Ok(false);
        }
        let location = {
            let storage = self.shared.lock()?;
            if !matches!(
                storage
                    .account(account)?
                    .and_then(|account| account.settings),
                Some(ServerSettings::Imap(_))
            ) {
                scan.offline.insert(account);
                return Ok(false);
            }
            let Some(location) = storage.message_location(id)? else {
                return Ok(false);
            };
            if location.local
                || location.account != account
                || ops::busy(&*storage, account)?.contains(&id)
            {
                return Ok(false);
            }
            location
        };
        scan.requests += 1;
        match self.shared.ask(
            account,
            Request::Structure {
                id,
                location,
                generation,
            },
        ) {
            Ok(reply) => reply.done().map(|()| true),
            Err(error @ (Error::Storage(_) | Error::Poisoned)) => Err(error),
            // The source may have changed while the worker was fetching it.
            Err(Error::MessageGone(_) | Error::MessageNotFound(_)) => Ok(true),
            Err(Error::Remote(remote)) if remote.kind == RemoteErrorKind::Protocol => Ok(false),
            // Connection, authentication and worker failures apply to the
            // account. Still serve its cached messages and all other accounts.
            Err(_) => {
                scan.offline.insert(account);
                Ok(false)
            }
        }
    }
}
