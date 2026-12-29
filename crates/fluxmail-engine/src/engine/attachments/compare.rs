//! Compare decoded attachment bytes. Reading is deliberately separate from
//! the normal part loader: the comparison never asks a server, decrypts a
//! protected message, records a use, changes retention or opens a file.

use crate::{Engine, Error, parse};
use fluxmail_proto::{AttachmentComparison, AttachmentRef, MAX_COMPARE_FILES};
use std::collections::{HashMap, HashSet};

const READ_LIMIT: u64 = 128 * 1024 * 1024;
const MAX_PART: u64 = 32 * 1024 * 1024;
const MAX_SOURCE: u64 = 64 * 1024 * 1024;

impl Engine {
    pub(in crate::engine) fn compare_attachments(
        &self,
        files: Vec<AttachmentRef>,
    ) -> Result<AttachmentComparison, Error> {
        if files.len() > MAX_COMPARE_FILES {
            return Err(Error::InvalidSearch(
                "too many files for one comparison".to_owned(),
            ));
        }
        let mut seen = HashSet::new();
        let mut report = AttachmentComparison::default();
        let mut groups = Vec::<Vec<AttachmentRef>>::new();
        // Keys compare by the actual bytes, including in a hash collision.
        let mut classes = HashMap::<Vec<u8>, usize>::new();
        let mut remaining = READ_LIMIT;
        for source in files {
            if !seen.insert(source.clone()) {
                continue;
            }
            let Some(bytes) = self.comparison_part(&source, &mut remaining)? else {
                report.unverified.push(source);
                continue;
            };
            if let Some(group) = classes.get(&bytes).and_then(|id| groups.get_mut(*id)) {
                group.push(source);
            } else {
                classes.insert(bytes, groups.len());
                groups.push(vec![source]);
            }
        }
        report.identical = groups.into_iter().filter(|group| group.len() > 1).collect();
        Ok(report)
    }

    fn comparison_part(
        &self,
        source: &AttachmentRef,
        remaining: &mut u64,
    ) -> Result<Option<Vec<u8>>, Error> {
        if source
            .part
            .0
            .starts_with(crate::engine::keys::PROTECTED_PART)
        {
            return Ok(None);
        }
        let storage = self.shared.lock()?;
        if !storage.attachment_member(source)? {
            return Ok(None);
        }
        let id = source.message;
        if let Some(size) = storage.part_len(id, &source.part)? {
            if size > MAX_PART || size > *remaining {
                return Ok(None);
            }
            *remaining -= size;
            return Ok(storage.message_part(id, &source.part)?);
        }
        let Some(length) = storage
            .body_len(id)?
            .filter(|length| *length <= MAX_SOURCE && *length <= *remaining)
        else {
            return Ok(None);
        };
        *remaining -= length;
        let body = storage.message_body(id)?;
        drop(storage);
        Ok(body
            .and_then(|raw| parse::part(&raw, &source.part))
            .filter(|bytes| u64::try_from(bytes.len()).is_ok_and(|size| size <= MAX_PART)))
    }
}
