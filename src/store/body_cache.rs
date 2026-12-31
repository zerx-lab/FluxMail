use fluxmail_proto::{Correspondent, MessageBody};

fn string(value: &Option<String>) -> usize {
    value.as_ref().map_or(0, String::capacity)
}

fn address(who: &Correspondent) -> usize {
    who.address.capacity() + string(&who.name)
}

fn list<T>(items: &Vec<T>, extra: impl Fn(&T) -> usize) -> usize {
    items.capacity() * size_of::<T>() + items.iter().map(extra).sum::<usize>()
}

/// Payload retained by a cached reader body. Signed or encrypted bodies
/// and invitations never enter the cache. Attachment data stays on disk.
pub(super) fn retained_bytes(body: &MessageBody) -> usize {
    let mut bytes = size_of::<MessageBody>()
        + string(&body.text)
        + string(&body.html)
        + string(&body.safe_html)
        + list(&body.cc, address)
        + list(&body.bcc, address)
        + list(&body.reply_to, address)
        + body.receipt_to.as_ref().map_or(0, address);
    for files in [&body.attachments, &body.calendars] {
        bytes += list(files, |file| {
            file.part.0.capacity()
                + file.mime_type.capacity()
                + string(&file.name)
                + string(&file.content_id)
        });
    }
    if let Some(info) = &body.unsubscribe {
        bytes += string(&info.url) + string(&info.mailto);
    }
    if let Some(info) = body.list.as_deref() {
        bytes +=
            size_of_val(info) + info.id.capacity() + string(&info.post) + string(&info.archive);
    }
    if let Some(code) = body.verification_code.as_deref() {
        bytes += size_of_val(code) + code.code.capacity();
    }
    if let Some(report) = body.report.as_deref() {
        bytes += size_of_val(report)
            + string(&report.reporter)
            + string(&report.original_message_id)
            + string(&report.original_envelope_id)
            + list(&report.recipients, |recipient| {
                recipient.address.capacity()
                    + string(&recipient.original_recipient)
                    + string(&recipient.status)
                    + string(&recipient.diagnostic)
                    + string(&recipient.remote_server)
                    + recipient
                        .disposition
                        .as_ref()
                        .map_or(0, |d| list(&d.modifiers, String::capacity))
            });
    }
    if let Some(headers) = body.protected_headers.as_deref() {
        bytes += size_of_val(headers)
            + string(&headers.subject)
            + headers.from.as_ref().map_or(0, address)
            + list(&headers.to, address)
            + list(&headers.cc, address)
            + list(&headers.reply_to, address)
            + string(&headers.message_id)
            + list(&headers.in_reply_to, String::capacity)
            + list(&headers.references, String::capacity);
    }
    bytes
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use fluxmail_proto::{Correspondent, MessageBody, MessageId};

    use crate::store::{BODY_CACHE_BYTES, BODY_CACHE_CAPACITY, BodyCache};

    fn body(id: i64) -> MessageBody {
        serde_json::from_value(serde_json::json!({
            "id": MessageId::new(id), "cc": [], "bcc": [], "reply_to": [], "attachments": []
        }))
        .unwrap()
    }

    #[test]
    fn the_least_recently_read_body_loses_its_height_and_space_first() {
        let mut cache = BodyCache::default();
        let mut first = body(1);
        let mut second = body(2);
        let mut third = body(3);
        let part = BODY_CACHE_BYTES * 2 / 5;
        first.text = Some(String::with_capacity(part));
        second.html = Some(String::with_capacity(part));
        third.safe_html = Some(String::with_capacity(part));
        cache.insert(first.id, 0, Rc::new(first));
        cache.insert(second.id, 0, Rc::new(second));
        let second = MessageId::new(2);
        cache.heights.insert(second, 240.0);
        let first = MessageId::new(1);
        assert!(cache.get(first, 0).is_some());
        cache.insert(third.id, 0, Rc::new(third));
        assert!(cache.get(second, 0).is_none());
        assert!(!cache.heights.contains_key(&second));
        assert!(cache.get(first, 0).is_some());
        assert!(cache.get(MessageId::new(3), 0).is_some());
        cache.insert(first, 1, Rc::new(body(1)));
        assert!(cache.get(first, 0).is_none());
        assert!(cache.get(first, 1).is_some());
        cache.remove(first);
        cache.remove(MessageId::new(3));
        assert_eq!(cache.bytes, 0);
    }

    #[test]
    fn oversized_bodies_stay_with_the_reader_and_do_not_flush_the_cache() {
        let mut cache = BodyCache::default();
        let old = body(1);
        cache.insert(old.id, 0, Rc::new(old));
        let mut large = body(2);
        large.text = Some("invoice".into());
        large.cc.push(Correspondent {
            address: "finance@example.org".into(),
            name: Some(String::with_capacity(BODY_CACHE_BYTES)),
        });
        let large = Rc::new(large);
        cache.insert(large.id, 0, Rc::clone(&large));
        assert_eq!(large.text.as_deref(), Some("invoice"));
        assert_eq!(Rc::strong_count(&large), 1);
        assert!(cache.get(large.id, 0).is_none());
        assert!(cache.get(MessageId::new(1), 0).is_some());
    }

    #[test]
    fn small_messages_still_obey_the_entry_limit_and_privacy_reset() {
        let mut cache = BodyCache::default();
        for id in 1..=i64::try_from(BODY_CACHE_CAPACITY + 1).unwrap() {
            let body = body(id);
            cache.insert(body.id, 0, Rc::new(body));
        }
        assert!(cache.get(MessageId::new(1), 0).is_none());
        assert!(cache.get(MessageId::new(2), 0).is_some());
        cache.forget_read();
        assert_eq!(cache.bytes, 0);
        assert!(cache.get(MessageId::new(2), 0).is_none());
    }
}
