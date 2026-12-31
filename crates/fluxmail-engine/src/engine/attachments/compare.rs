//! Comparing and searching never contact a server, decrypt protected
//! mail, record a use, change retention or open a file.

use crate::{Engine, Error, parse};
use fluxmail_proto::{
    AttachmentComparison, AttachmentRef, Bytes, LocalAttachmentPreview, MAX_COMPARE_FILES,
    MessageId, PartId,
};
use std::collections::{HashMap, HashSet, hash_map::Entry};

const READ_LIMIT: u64 = LocalAttachmentPreview::BATCH_BYTES;
const MAX_PART: u64 = 32 * 1024 * 1024;
const MAX_SOURCE: u64 = 64 * 1024 * 1024;

#[derive(Default)]
struct MimeSource<'a> {
    raw: Option<Vec<u8>>,
    parts: Vec<(&'a PartId, &'a mut Option<Bytes>)>,
}

impl Engine {
    pub(in crate::engine) fn compare_attachments(
        &self,
        mut files: Vec<AttachmentRef>,
    ) -> Result<AttachmentComparison, Error> {
        if files.len() > MAX_COMPARE_FILES {
            return Err(Error::InvalidSearch(
                "too many files for one comparison".to_owned(),
            ));
        }
        let mut seen = HashSet::new();
        files.retain(|source| seen.insert(source.clone()));
        let reads = self.local_parts(&files, READ_LIMIT, MAX_PART)?;
        let mut report = AttachmentComparison::default();
        let mut groups = Vec::<Vec<AttachmentRef>>::new();
        // Keys compare by the actual bytes, including in a hash collision.
        let mut classes = HashMap::<Bytes, usize>::new();
        for (source, read) in files.into_iter().zip(reads) {
            let Some(bytes) = read.data else {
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

    pub(in crate::engine) fn local_attachment_preview(
        &self,
        source: &AttachmentRef,
        remaining: u64,
    ) -> Result<LocalAttachmentPreview, Error> {
        let mut reads = self.local_parts(
            std::slice::from_ref(source),
            remaining,
            LocalAttachmentPreview::MAX_BYTES,
        )?;
        Ok(reads.pop().unwrap_or_default())
    }

    pub(in crate::engine) fn local_attachment_previews(
        &self,
        message: MessageId,
        generation: u64,
        parts: Vec<PartId>,
        remaining: u64,
    ) -> Result<Vec<LocalAttachmentPreview>, Error> {
        if parts.len() > LocalAttachmentPreview::MAX_FILES
            || parts.iter().collect::<HashSet<_>>().len() != parts.len()
        {
            return Err(Error::InvalidSearch(
                "invalid local preview selection".to_owned(),
            ));
        }
        let files: Vec<_> = parts
            .into_iter()
            .map(|part| AttachmentRef {
                message,
                generation,
                part,
            })
            .collect();
        self.local_parts(&files, remaining, LocalAttachmentPreview::MAX_BYTES)
    }

    fn local_parts(
        &self,
        files: &[AttachmentRef],
        remaining: u64,
        max_part: u64,
    ) -> Result<Vec<LocalAttachmentPreview>, Error> {
        let mut remaining = remaining.min(READ_LIMIT);
        let mut payload = READ_LIMIT;
        let mut reads = vec![LocalAttachmentPreview::default(); files.len()];
        let mut bodies = HashMap::new();
        // Charge in selection order, including cached parts interleaved with
        // siblings that share a MIME source. Keep no bytes across requests.
        for (source, read) in files.iter().zip(&mut reads) {
            if source
                .part
                .0
                .starts_with(crate::engine::keys::PROTECTED_PART)
            {
                continue;
            }
            let storage = self.shared.lock()?;
            if !storage.attachment_member(source)? {
                continue;
            }
            let id = source.message;
            if let Some(size) = storage.part_len(id, &source.part)? {
                if size <= max_part && size <= remaining {
                    remaining -= size;
                    payload -= size;
                    read.inspected = size;
                    read.data = storage.message_part(id, &source.part)?.map(Bytes);
                }
                continue;
            }
            let body = match bodies.entry((id, source.generation)) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    let mut body = MimeSource::default();
                    if let Some(size) = storage
                        .body_len(id)?
                        .filter(|&size| size <= MAX_SOURCE && size <= remaining)
                    {
                        remaining -= size;
                        read.inspected = size;
                        body.raw = storage.message_body(id)?;
                    }
                    entry.insert(body)
                }
            };
            body.parts.push((&source.part, &mut read.data));
        }
        // An embedded TNEF message can expand beyond the raw source.
        for source in files {
            let Some(MimeSource {
                raw: Some(raw),
                parts,
            }) = bodies.remove(&(source.message, source.generation))
            else {
                continue;
            };
            let decode = parse::part_reader(&raw);
            for (part, output) in parts {
                if let Some(bytes) = decode(part)
                    && let Ok(size) = u64::try_from(bytes.len())
                    && size <= max_part
                    && size <= payload
                {
                    payload -= size;
                    *output = Some(Bytes(bytes));
                }
            }
        }
        // A refresh can replace a message while decoding without the lock.
        let storage = self.shared.lock()?;
        for (source, read) in files.iter().zip(&mut reads) {
            if read.data.is_some() && !storage.attachment_member(source)? {
                read.data = None;
            }
        }
        Ok(reads)
    }
}
