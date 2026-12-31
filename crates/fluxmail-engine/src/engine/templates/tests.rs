use std::collections::BTreeMap;

use fluxmail_proto::{
    AttachmentContent, Bytes, Command, ComposeId, Correspondent, Event, FailureKind,
    IdentityFields, MergeRequest, MergeRow, NewAttachment, OutboxItem, Query, Response, Template,
    TemplateDraft, TemplateId, TemplateRequest,
};

use super::{Context, fill};
use crate::engine::rig::{self, Rig};
use crate::{Error, Storage};

fn values(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

fn person(address: &str) -> Correspondent {
    Correspondent {
        name: None,
        address: address.to_owned(),
    }
}

fn greeting() -> TemplateDraft {
    TemplateDraft {
        identity: None,
        to: vec![person("team@example.org")],
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: "Hello {{name}}".to_owned(),
        text: Some("Dear {{ name }}, your code is {{code}}. {{unknown}}".to_owned()),
        html: Some("<p>Dear {{name}}</p>".to_owned()),
        attachments: Vec::new(),
    }
}

fn templates(rig: &Rig) -> Vec<Template> {
    let Response::Templates(found) = rig.engine.query(Query::Templates).unwrap() else {
        panic!("not templates");
    };
    found
}

fn add(rig: &Rig, name: &str, draft: &TemplateDraft) -> Result<(), Error> {
    rig.engine.execute(Command::AddTemplate {
        name: name.to_owned(),
        draft: draft.clone(),
    })
}

#[test]
fn placeholders_take_their_values_and_unknown_ones_stay_as_written() {
    let given = values(&[("name", "Ada"), ("a.b-c_1", "x")]);
    let text = |source: &str| fill(source, &given, Context::Text);
    assert_eq!(text("Hi {{name}}!"), "Hi Ada!");
    assert_eq!(text("Hi {{  name\t}}!"), "Hi Ada!");
    assert_eq!(text("{{a.b-c_1}}{{name}}"), "xAda");
    // Unknown, empty and malformed placeholders stay.
    assert_eq!(
        text("{{ other }} {{}} {{na me}}"),
        "{{ other }} {{}} {{na me}}"
    );
    assert_eq!(text("{{name"), "{{name");
    assert_eq!(text("}} {{"), "}} {{");
    // The braces of a malformed one may open a real one.
    assert_eq!(text("{{{{name}}"), "{{Ada");
    // A value is not filled again.
    let nested = values(&[("a", "{{b}}"), ("b", "no")]);
    assert_eq!(fill("{{a}}", &nested, Context::Text), "{{b}}");
}

#[test]
fn a_value_is_written_for_where_it_goes() {
    let given = values(&[("name", "<b>Ada</b> & \"Bob\"\r\nBcc: x@example.org")]);
    assert_eq!(
        fill("<p>{{name}}</p>", &given, Context::Html),
        "<p>&lt;b&gt;Ada&lt;/b&gt; &amp; &quot;Bob&quot;\r\nBcc: x@example.org</p>"
    );
    assert_eq!(
        fill("Re: {{name}}", &given, Context::Header),
        "Re: <b>Ada</b> & \"Bob\"  Bcc: x@example.org"
    );
}

#[test]
fn templates_are_added_listed_by_name_updated_and_removed() {
    let rig = Rig::new(rig::server());
    rig.drain();

    add(&rig, "welcome", &greeting()).unwrap();
    add(&rig, "Archive notice", &greeting()).unwrap();

    let events = rig.drain();
    let Some(Event::TemplatesChanged(announced)) = events.last() else {
        panic!("no change announced: {events:?}");
    };
    let names: Vec<&str> = announced.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["Archive notice", "welcome"]);
    assert_eq!(templates(&rig), *announced);

    // A name is unique regardless of case, and a failed add changes nothing.
    let refused = add(&rig, "  WELCOME ", &greeting()).unwrap_err();
    assert!(matches!(refused, Error::TemplateExists(_)), "{refused:?}");
    assert_eq!(
        fluxmail_proto::Failure::from(refused).kind,
        FailureKind::Conflict
    );
    assert!(
        !rig.drain()
            .iter()
            .any(|event| matches!(event, Event::TemplatesChanged(_)))
    );

    let id = templates(&rig)[1].id;
    let edited = TemplateDraft {
        subject: "Welcome aboard".to_owned(),
        ..greeting()
    };
    rig.engine
        .execute(Command::UpdateTemplate {
            id,
            name: "Aboard".to_owned(),
            draft: edited.clone(),
        })
        .unwrap();
    let kept = templates(&rig);
    assert_eq!(kept[0].name, "Aboard");
    assert_eq!(kept[0].draft, edited);
    // Renaming to the name of another is the same conflict.
    let clash = rig
        .engine
        .execute(Command::UpdateTemplate {
            id,
            name: "archive NOTICE".to_owned(),
            draft: edited,
        })
        .unwrap_err();
    assert!(matches!(clash, Error::TemplateExists(_)), "{clash:?}");

    rig.engine.execute(Command::RemoveTemplate { id }).unwrap();
    assert_eq!(templates(&rig).len(), 1);
    let gone = rig
        .engine
        .execute(Command::RemoveTemplate { id })
        .unwrap_err();
    assert!(matches!(gone, Error::TemplateNotFound(missing) if missing == id));
}

#[test]
fn a_template_needs_a_name_and_keeps_only_attachments_that_hold_their_bytes() {
    let rig = Rig::new(rig::server());
    for name in ["", "  ", "bad\nname"] {
        let refused = add(&rig, name, &greeting()).unwrap_err();
        assert!(matches!(refused, Error::InvalidTemplate(_)), "{name:?}");
    }
    let borrowed = TemplateDraft {
        attachments: vec![NewAttachment {
            name: "a.txt".to_owned(),
            mime_type: String::new(),
            content_id: None,
            content: AttachmentContent::Message(fluxmail_proto::MessageId::new(1)),
        }],
        ..greeting()
    };
    let refused = add(&rig, "borrowed", &borrowed).unwrap_err();
    assert!(matches!(refused, Error::InvalidTemplate(_)), "{refused:?}");
    assert!(templates(&rig).is_empty());

    let own = TemplateDraft {
        attachments: vec![NewAttachment {
            name: "a.txt".to_owned(),
            mime_type: "text/plain".to_owned(),
            content_id: None,
            content: AttachmentContent::Bytes(b"hi".to_vec().into()),
        }],
        ..greeting()
    };
    add(&rig, "own", &own).unwrap();
    assert_eq!(templates(&rig)[0].draft, own);
}

#[test]
fn staged_templates_keep_bytes_after_release_and_expired_updates_are_atomic() {
    let rig = Rig::new(rig::server());
    let bytes = fluxmail_proto::Bytes(b"abc".to_vec());
    let Response::StageAttachment(token) = rig
        .engine
        .query(Query::StageAttachment {
            bytes: bytes.clone(),
        })
        .unwrap()
    else {
        panic!("missing stage token");
    };
    let mut draft = greeting();
    draft.attachments.push(NewAttachment {
        name: "report.bin".into(),
        mime_type: "application/octet-stream".into(),
        content_id: None,
        content: AttachmentContent::Staged {
            token: token.clone(),
            size: 3,
            expected_sender: None,
            copied_from: None,
            source: Some(fluxmail_proto::AttachmentRef {
                message: fluxmail_proto::MessageId::new(1),
                generation: 1,
                part: fluxmail_proto::PartId("2".into()),
            }),
        },
    });
    add(&rig, "original", &draft).unwrap();
    let id = templates(&rig).first().unwrap().id;
    let update = |name: &str| Command::UpdateTemplate {
        id,
        name: name.into(),
        draft: draft.clone(),
    };
    rig.engine.execute(update("materialized")).unwrap();
    rig.engine
        .execute(Command::ReleaseStagedAttachment { token })
        .unwrap();
    assert!(rig.engine.execute(update("expired")).is_err());
    let kept = templates(&rig);
    let template = kept.first().unwrap();
    assert_eq!(template.name, "materialized");
    assert_eq!(
        template.draft.attachments.first().unwrap().content,
        AttachmentContent::Bytes(bytes)
    );
}

#[test]
fn a_draft_from_a_template_fills_the_subject_and_both_bodies() {
    let rig = Rig::new(rig::server());
    add(&rig, "welcome", &greeting()).unwrap();
    let template = templates(&rig)[0].id;

    let Response::TemplateDraft(draft) = rig
        .engine
        .query(Query::TemplateDraft {
            request: TemplateRequest {
                template,
                expected_template: Some(greeting().merge_text_fingerprint()),
                account: rig.account,
                compose: ComposeId(7),
                identity: None,
                values: values(&[("name", "Ada & Bob"), ("code", "42")]),
            },
        })
        .unwrap()
    else {
        panic!("not a draft");
    };

    assert_eq!(draft.compose, ComposeId(7));
    assert_eq!(draft.account, rig.account);
    assert_eq!(draft.to, [person("team@example.org")]);
    assert_eq!(draft.subject, "Hello Ada & Bob");
    assert_eq!(
        draft.text.as_deref(),
        Some("Dear Ada & Bob, your code is 42. {{unknown}}")
    );
    assert_eq!(draft.html.as_deref(), Some("<p>Dear Ada &amp; Bob</p>"));
    assert_eq!(draft.identity, None);
    assert!(draft.reply_of.is_none() && draft.forward_of.is_none());
    // Nothing was saved or queued.
    assert!(rig.fx.storage.outbox(None).unwrap().is_empty());

    let missing = rig
        .engine
        .query(Query::TemplateDraft {
            request: TemplateRequest {
                template: TemplateId::new(99),
                expected_template: None,
                account: rig.account,
                compose: ComposeId(1),
                identity: None,
                values: BTreeMap::new(),
            },
        })
        .unwrap_err();
    assert!(matches!(missing, Error::TemplateNotFound(_)));
}

#[test]
fn the_identity_of_a_template_serves_only_its_own_account() {
    let rig = Rig::new(rig::server());
    let other = rig.fx.configured_account("bob@example.com").id;
    rig.engine
        .execute(Command::AddIdentity {
            account: rig.account,
            fields: IdentityFields {
                name: "Ada Work".to_owned(),
                address: fluxmail_proto::EmailAddress::parse("work@example.com").unwrap(),
                reply_to: None,
                signature: String::new(),
                signature_html: None,
                is_default: false,
                signature_position: Default::default(),
            },
        })
        .unwrap();
    let alias = rig
        .fx
        .storage
        .identities(Some(rig.account))
        .unwrap()
        .into_iter()
        .find(|identity| identity.address.as_str() == "work@example.com")
        .unwrap();
    let with_identity = TemplateDraft {
        identity: Some(alias.id),
        ..greeting()
    };
    add(&rig, "work", &with_identity).unwrap();
    let template = templates(&rig)[0].id;
    let request = |account, identity| TemplateRequest {
        template,
        expected_template: None,
        account,
        compose: ComposeId(1),
        identity,
        values: BTreeMap::new(),
    };
    let identity_of = |request| {
        let Response::TemplateDraft(draft) =
            rig.engine.query(Query::TemplateDraft { request }).unwrap()
        else {
            panic!("not a draft");
        };
        draft.identity
    };

    assert_eq!(identity_of(request(rig.account, None)), Some(alias.id));
    assert_eq!(identity_of(request(other, None)), None);
    // A request's own choice wins, and must belong to the account.
    let default = rig
        .fx
        .storage
        .identities(Some(rig.account))
        .unwrap()
        .into_iter()
        .find(|identity| identity.is_default)
        .unwrap();
    assert_eq!(
        identity_of(request(rig.account, Some(default.id))),
        Some(default.id)
    );
    let refused = rig
        .engine
        .query(Query::TemplateDraft {
            request: request(other, Some(alias.id)),
        })
        .unwrap_err();
    assert!(matches!(refused, Error::CrossAccount), "{refused:?}");
}

fn outbox(rig: &Rig) -> Vec<OutboxItem> {
    let Response::Outbox(items) = rig.engine.query(Query::Outbox).unwrap() else {
        panic!("not the outbox");
    };
    items
}

fn row(address: &str, pairs: &[(&str, &str)]) -> MergeRow {
    MergeRow {
        to: person(address),
        personal_file: None,
        values: values(pairs),
    }
}

#[test]
fn a_changed_template_cannot_queue_unchecked_files_for_any_row() {
    let rig = Rig::new(rig::server());
    let mut draft = greeting();
    let raw =
        b"Bcc: secret@example.org\r\nResent-Bcc: hidden@example.org\r\nSubject: hi\r\n\r\nbody";
    let Response::StageAttachment(token) = rig
        .engine
        .query(Query::StageAttachment {
            bytes: fluxmail_proto::Bytes(raw.to_vec()),
        })
        .unwrap()
    else {
        panic!("missing stage token");
    };
    draft.attachments.push(NewAttachment {
        name: "mail.eml".into(),
        mime_type: "message/rfc822".into(),
        content_id: None,
        content: AttachmentContent::Staged {
            token,
            size: u64::try_from(raw.len()).unwrap(),
            expected_sender: None,
            copied_from: Some((fluxmail_proto::MessageId::new(31), None)),
            source: None,
        },
    });
    add(&rig, "original", &draft).unwrap();
    let approved = templates(&rig).remove(0);
    assert_eq!(
        approved.draft.attachments.first().unwrap().content,
        AttachmentContent::Bytes(fluxmail_proto::Bytes(b"Subject: hi\r\n\r\nbody".to_vec()))
    );
    draft.attachments.first_mut().unwrap().content =
        AttachmentContent::Bytes(fluxmail_proto::Bytes(b"replacement".to_vec()));
    rig.engine
        .execute(Command::UpdateTemplate {
            id: approved.id,
            name: approved.name,
            draft,
        })
        .unwrap();
    let result = rig.engine.execute(Command::SendMerge {
        receipt: None,
        request: MergeRequest {
            template: approved.id,
            expected_template: None,
            checked_attachments: approved.draft.attachments,
            account: rig.account,
            identity: None,
            expected_sender: None,
            expected_mailbox: None,
            compose: ComposeId(100),
            rows: vec![row("ann@example.org", &[]), row("ben@example.org", &[])],
        },
    });
    assert!(
        matches!(result, Err(Error::InvalidTemplate(_))),
        "{result:?}"
    );
    assert!(outbox(&rig).is_empty());
}

#[test]
fn merge_receipt_preflight_refusal_is_empty_and_malformed_tokens_cannot_send() {
    let (rig, sent) = Rig::sending(rig::server());
    add(&rig, "Welcome", &greeting()).unwrap();
    let template = templates(&rig)[0].id;
    let mut request = MergeRequest {
        template,
        expected_template: None,
        checked_attachments: vec![],
        account: rig.account,
        identity: None,
        expected_sender: None,
        expected_mailbox: None,
        compose: ComposeId(8),
        rows: vec![row("ann@example.org", &[])],
    };
    for size in [
        0,
        MergeRequest::RECEIPT_BYTES - 1,
        MergeRequest::RECEIPT_BYTES + 1,
    ] {
        assert!(matches!(
            rig.engine.execute(Command::SendMerge {
                request: request.clone(),
                receipt: Some(Bytes(vec![7; size])),
            }),
            Err(Error::InvalidTemplate(_))
        ));
    }
    assert!(
        !rig.drain()
            .iter()
            .any(|event| matches!(event, Event::MergeQueued { .. }))
    );
    request.template = TemplateId::new(999);
    let receipt = Bytes(vec![8; MergeRequest::RECEIPT_BYTES]);
    assert!(matches!(
        rig.engine.execute(Command::SendMerge {
            request,
            receipt: Some(receipt.clone()),
        }),
        Err(Error::TemplateNotFound(_))
    ));
    assert_eq!(
        rig.drain()
            .into_iter()
            .filter(|event| matches!(event, Event::MergeQueued { .. }))
            .collect::<Vec<_>>(),
        [Event::MergeQueued {
            receipt,
            account: rig.account,
            identity: None,
            first: ComposeId(8),
            rows: 1,
            queued: Vec::new(),
        },]
    );
    assert!(outbox(&rig).is_empty());
    assert!(sent.all().is_empty());
}

#[test]
fn merge_receipt_survives_final_announcement_failure_and_a_delivery_before_readback() {
    for fail_at_end in [false, true] {
        let (rig, sent) = Rig::sending(rig::server());
        add(&rig, "Welcome", &greeting()).unwrap();
        let template = templates(&rig)[0].id;
        let events = rig.engine.subscribe();
        let receipt = Bytes(vec![9; MergeRequest::RECEIPT_BYTES]);
        if fail_at_end {
            rig.fx.storage.fail_next_outbox_read();
        } else {
            rig.fx.storage.refuse_next_enqueue(ComposeId(101));
        }
        let result = rig.engine.execute(Command::SendMerge {
            receipt: Some(receipt.clone()),
            request: MergeRequest {
                template,
                expected_template: None,
                checked_attachments: Vec::new(),
                account: rig.account,
                identity: None,
                expected_sender: None,
                expected_mailbox: None,
                compose: ComposeId(100),
                rows: vec![row("ann@example.org", &[]), row("ben@example.org", &[])],
            },
        });
        assert!(result.is_err());
        // Drain through the scripted worker *before* reading either the
        // queue or the events, as when the UI was busy until now.
        rig.sync();
        assert!(outbox(&rig).is_empty());
        let delivered = sent.all().len();
        assert_eq!(delivered, if fail_at_end { 2 } else { 1 });
        let Response::MergeHistory(Some(history)) = rig
            .engine
            .query(Query::MergeHistory {
                account: rig.account,
                before: None,
            })
            .unwrap()
        else {
            panic!("committed batch missing")
        };
        assert_eq!(history.rows.len(), delivered);
        assert!(history.rows.iter().all(
            |row| row.status == fluxmail_proto::MergeStatus::Sent && row.confirmed_at.is_none()
        ));
        let confirm = Command::ConfirmMergeDelivery {
            account: rig.account,
            id: history.batch,
            previous: None,
            confirmed: true,
        };
        rig.engine.execute(confirm.clone()).unwrap();
        assert!(rig.engine.execute(confirm).is_err());
        let latest = rig
            .engine
            .merge_history(rig.account, None)
            .unwrap()
            .unwrap();
        assert!(latest.rows.first().unwrap().confirmed_at.is_some());
        assert!(!latest.rows.first().unwrap().receipt);
        assert!(
            latest
                .rows
                .iter()
                .skip(1)
                .all(|row| row.confirmed_at.is_none())
        );
        let events = std::iter::from_fn(|| events.try_recv().ok()).collect::<Vec<_>>();
        let sent_ids = events
            .iter()
            .filter_map(|event| match event {
                Event::MessageSent { id, .. } => Some(*id),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(sent_ids.len(), delivered);
        assert_eq!(
            events
                .into_iter()
                .filter(|event| matches!(event, Event::MergeQueued { .. }))
                .collect::<Vec<_>>(),
            [Event::MergeQueued {
                receipt,
                account: rig.account,
                identity: None,
                first: ComposeId(100),
                rows: 2,
                queued: sent_ids,
            }]
        );
    }
}

#[test]
fn a_worker_can_finish_the_first_merge_row_before_the_next_row_fails() {
    let (rig, sent) = Rig::sending(rig::server());
    add(&rig, "Welcome", &greeting()).unwrap();
    let template = templates(&rig)[0].id;
    let events = rig.engine.subscribe();
    let drafts = [100, 101].into_iter().map(|number| {
        if number == 101 {
            // send_all has not woken the worker yet. An independent sync
            // round can nevertheless claim and finish the first message.
            rig.sync();
            assert!(outbox(&rig).is_empty());
            assert_eq!(sent.all().len(), 1);
            rig.fx.storage.refuse_next_enqueue(ComposeId(number));
        }
        rig.engine
            .template_draft(&TemplateRequest {
                template,
                expected_template: None,
                account: rig.account,
                compose: ComposeId(number),
                identity: None,
                values: BTreeMap::new(),
            })
            .unwrap()
    });
    let mut queued = Vec::new();
    assert!(
        rig.engine
            .send_all(rig.account, drafts, None, &mut queued)
            .is_err()
    );
    let delivered = std::iter::from_fn(|| events.try_recv().ok())
        .find_map(|event| match event {
            Event::MessageSent { id, .. } => Some(id),
            _ => None,
        })
        .unwrap();
    assert_eq!(queued, [delivered]);
    assert!(outbox(&rig).is_empty());
}

#[test]
fn default_jmap_evidence_keeps_batch_history_and_confirmation_in_the_actual_mailbox() {
    use crate::testing::{Fixture, manual_sync, open_jmap_mailbox};
    let fx = Fixture::new();
    let engine = crate::Engine::new(fx.services(), manual_sync(50));
    let mut db = fx.storage.clone();
    let id = fx.account("ada@example.org").id;
    let template = db.insert_template("Training", &greeting()).unwrap().id;
    let original = open_jmap_mailbox(&mut db, id, None, Some("A"));
    let request = Command::SendMerge {
        receipt: None,
        request: MergeRequest {
            template,
            expected_template: Some(greeting().merge_text_fingerprint()),
            checked_attachments: Vec::new(),
            account: id,
            identity: None,
            expected_sender: Some(original.address.to_string()),
            expected_mailbox: Some(original.mailbox_fingerprint()),
            compose: ComposeId(100),
            rows: vec![row("ann@example.org", &[])],
        },
    };
    engine.execute(request.clone()).unwrap();
    let history = || engine.merge_history(id, None).unwrap();
    let batch = history().unwrap().batch;
    db.finish_outbox(batch, fluxmail_proto::MergeStatus::Sent)
        .unwrap();
    let confirm = Command::ConfirmMergeDelivery {
        account: id,
        id: batch,
        previous: None,
        confirmed: true,
    };
    open_jmap_mailbox(&mut db, id, Some("B"), Some("B"));
    assert!(history().is_none());
    let current = open_jmap_mailbox(&mut db, id, None, Some("C"));
    assert_eq!(
        original.mailbox_fingerprint(),
        current.mailbox_fingerprint()
    );
    assert!(
        history().is_none(),
        "the new default exposed A's recipients"
    );
    assert!(engine.execute(confirm.clone()).is_err());
    engine.execute(request.clone()).unwrap();
    let other = history().unwrap();
    assert!(!other.has_older);
    assert_ne!(batch, other.batch);
    db.finish_outbox(other.batch, fluxmail_proto::MergeStatus::Sent)
        .unwrap();

    open_jmap_mailbox(&mut db, id, Some("A"), None);
    assert_eq!(history().unwrap().batch, batch);
    engine.execute(confirm.clone()).unwrap();
    open_jmap_mailbox(&mut db, id, None, None);
    assert!(engine.merge_history(id, None).is_err());
    assert!(engine.execute(request).is_err());
    assert!(db.outbox(None).unwrap().is_empty());
    open_jmap_mailbox(&mut db, id, None, Some("A"));
    let back = history().unwrap();
    assert_eq!(back.batch, batch);
    assert!(back.rows.first().unwrap().confirmed_at.is_some());
}

#[test]
fn default_jmap_evidence_cannot_split_one_batch_across_two_default_mailboxes() {
    use crate::testing::{Fixture, manual_sync, open_jmap_mailbox};
    let fx = Fixture::new();
    let engine = crate::Engine::new(fx.services(), manual_sync(50));
    let mut db = fx.storage.clone();
    let account = fx.account("ada@example.org").id;
    let template = db.insert_template("Training", &greeting()).unwrap().id;
    let reviewed = open_jmap_mailbox(&mut db, account, None, Some("A"));
    let drafts = [100, 101].into_iter().map(|number| {
        let mut draft = engine
            .template_draft(&TemplateRequest {
                template,
                expected_template: Some(greeting().merge_text_fingerprint()),
                account,
                compose: ComposeId(number),
                identity: None,
                values: BTreeMap::new(),
            })
            .unwrap();
        draft.expected_mailbox = Some(reviewed.mailbox_fingerprint());
        if number == 101 {
            // A running worker finished the first item. There is now
            // nothing in the outbox to prevent an explicit switch.
            let first = db.outbox(None).unwrap().first().unwrap().item.id;
            db.finish_outbox(first, fluxmail_proto::MergeStatus::Sent)
                .unwrap();
            open_jmap_mailbox(&mut db, account, Some("B"), Some("B"));
            open_jmap_mailbox(&mut db, account, None, Some("C"));
        }
        draft
    });
    let mut queued = Vec::new();
    assert!(matches!(
        engine.send_all(account, drafts, None, &mut queued),
        Err(Error::OutgoingServerChanged)
    ));
    assert_eq!(queued.len(), 1);
    assert!(db.outbox(None).unwrap().is_empty());
    assert!(engine.merge_history(account, None).unwrap().is_none());
    open_jmap_mailbox(&mut db, account, Some("A"), Some("A"));
    let back = engine.merge_history(account, None).unwrap().unwrap();
    assert_eq!(Some(&back.batch), queued.first());
    assert_eq!(back.rows.len(), 1);
}

#[test]
fn a_mail_merge_keeps_the_reviewed_mailbox_on_each_row() {
    let (rig, _) = Rig::sending(rig::server());
    add(&rig, "welcome", &greeting()).unwrap();
    let mut previous = rig.fx.storage.account(rig.account).unwrap().unwrap();
    previous.settings = Some(fluxmail_proto::ServerSettings::Graph(Default::default()));
    let error = rig
        .engine
        .execute(Command::SendMerge {
            receipt: Some(Bytes(vec![7; MergeRequest::RECEIPT_BYTES])),
            request: MergeRequest {
                template: templates(&rig).first().unwrap().id,
                expected_template: Some(greeting().merge_text_fingerprint()),
                checked_attachments: Vec::new(),
                account: rig.account,
                identity: None,
                expected_sender: Some(previous.address.to_string()),
                expected_mailbox: Some(previous.mailbox_fingerprint()),
                compose: ComposeId(100),
                rows: vec![row("ann@example.org", &[]), row("ben@example.org", &[])],
            },
        })
        .unwrap_err();
    assert!(matches!(error, Error::OutgoingServerChanged), "{error}");
    assert!(outbox(&rig).is_empty());
    assert!(
        std::iter::from_fn(|| rig.events.try_recv().ok()).any(|event| matches!(event,
            Event::MergeQueued { queued, rows: 2, .. } if queued.is_empty()
        ))
    );
}

#[test]
fn a_mail_merge_rejects_a_changed_sender_before_queuing_any_row() {
    let (rig, _) = Rig::sending(rig::server());
    add(&rig, "welcome", &greeting()).unwrap();
    let template = templates(&rig).first().unwrap().id;
    let error = rig
        .engine
        .execute(Command::SendMerge {
            receipt: None,
            request: MergeRequest {
                template,
                expected_template: None,
                checked_attachments: Vec::new(),
                account: rig.account,
                identity: None,
                expected_sender: Some("stale@example.org".to_owned()),
                expected_mailbox: None,
                compose: ComposeId(100),
                rows: vec![row("ann@example.org", &[]), row("ben@example.org", &[])],
            },
        })
        .unwrap_err();
    assert!(matches!(error, Error::OutgoingInvalid(_)), "{error}");
    assert!(outbox(&rig).is_empty());
}

#[test]
fn a_merge_refuses_unreviewed_bodies_even_with_the_same_personal_files_and_placeholders() {
    let (rig, sent) = Rig::sending(rig::server());
    add(&rig, "Statements", &greeting()).unwrap();
    let approved = templates(&rig).remove(0);
    let mut ada = row("ada@example.org", &[("name", "Ada")]);
    ada.personal_file = Some(fluxmail_proto::MergeFile {
        address: ada.to.address.clone(),
        name: "ada.pdf".into(),
        data: Bytes(vec![3; 17]),
    });
    let request = MergeRequest {
        template: approved.id,
        expected_template: Some(approved.draft.merge_text_fingerprint()),
        checked_attachments: Vec::new(),
        account: rig.account,
        identity: None,
        expected_sender: None,
        expected_mailbox: None,
        compose: ComposeId(505),
        rows: vec![ada],
    };
    let reject = |request| {
        let error = rig
            .engine
            .execute(Command::SendMerge {
                request,
                receipt: Some(Bytes(vec![9; MergeRequest::RECEIPT_BYTES])),
            })
            .unwrap_err();
        assert!(matches!(error, Error::MergeTemplateChanged));
        assert!(rig.drain().iter().any(|event| matches!(
            event, Event::MergeQueued { queued, rows: 1, .. } if queued.is_empty()
        )));
        assert!(outbox(&rig).is_empty());
        assert!(sent.all().is_empty());
    };
    reject(MergeRequest {
        expected_template: None,
        ..request.clone()
    });
    for draft in [
        TemplateDraft {
            subject: "New {{name}}".into(),
            ..greeting()
        },
        TemplateDraft {
            text: Some("Changed {{ name }}, {{code}}. {{unknown}}".into()),
            ..greeting()
        },
        TemplateDraft {
            html: Some("<p>Changed {{name}}</p>".into()),
            ..greeting()
        },
    ] {
        rig.engine
            .execute(Command::UpdateTemplate {
                id: approved.id,
                name: approved.name.clone(),
                draft,
            })
            .unwrap();
        reject(request.clone());
        assert!(matches!(
            rig.engine.query(Query::TemplateDraft {
                request: TemplateRequest {
                    template: approved.id,
                    expected_template: request.expected_template.clone(),
                    account: rig.account,
                    compose: ComposeId(506),
                    identity: None,
                    values: values(&[("name", "Ada")]),
                },
            }),
            Err(Error::MergeTemplateChanged)
        ));
        let mut regular = request.clone();
        regular.rows.first_mut().unwrap().personal_file = None;
        reject(regular);
    }
}

#[test]
fn a_merge_rejects_a_private_file_renamed_and_attached_to_every_message() {
    let (rig, sent) = Rig::sending(rig::server());
    let mut draft = greeting();
    draft.attachments.push(NewAttachment {
        name: "guide.pdf".to_owned(),
        mime_type: "application/pdf".to_owned(),
        content_id: None,
        content: AttachmentContent::Bytes(Bytes(vec![2; 17])),
    });
    add(&rig, "Statements", &draft).unwrap();
    let rows = [("ada", 1), ("ben", 2)]
        .into_iter()
        .map(|(name, byte)| {
            let mut item = row(&format!("{name}@example.org"), &[]);
            item.personal_file = Some(fluxmail_proto::MergeFile {
                address: item.to.address.clone(),
                name: format!("{name}.pdf"),
                data: Bytes(vec![byte; 17]),
            });
            item
        })
        .collect();
    let result = rig.engine.execute(Command::SendMerge {
        receipt: None,
        request: MergeRequest {
            template: templates(&rig).first().unwrap().id,
            expected_template: Some(draft.merge_text_fingerprint()),
            checked_attachments: draft.attachments,
            account: rig.account,
            identity: None,
            expected_sender: None,
            expected_mailbox: None,
            compose: ComposeId(510),
            rows,
        },
    });
    assert!(matches!(result, Err(Error::InvalidTemplate(_))));
    assert!(outbox(&rig).is_empty());
    assert!(sent.all().is_empty());
}

#[test]
fn mail_merge_binds_personal_files_before_queuing_and_never_crosses_recipients() {
    let (rig, sent) = Rig::sending(rig::server());
    add(&rig, "Statements", &greeting()).unwrap();
    let file_row = |address: &str, name: &str, value: u8| {
        let mut item = row(address, &[]);
        item.personal_file = Some(fluxmail_proto::MergeFile {
            address: address.into(),
            name: name.into(),
            data: Bytes(vec![value; 17]),
        });
        item
    };
    let ada = file_row("ada@example.org", "ada.pdf", 7);
    let ben = file_row("ben@example.org", "ben.pdf", 5);
    let queue = |other| {
        rig.engine.execute(Command::SendMerge {
            receipt: None,
            request: MergeRequest {
                template: templates(&rig).first().unwrap().id,
                expected_template: Some(greeting().merge_text_fingerprint()),
                checked_attachments: vec![],
                account: rig.account,
                identity: None,
                expected_sender: None,
                expected_mailbox: None,
                compose: ComposeId(505),
                rows: vec![ada.clone(), other],
            },
        })
    };
    let mut changed = ben.clone();
    changed.to = person("new@example.org");
    for invalid in [
        changed,
        row("ben@example.org", &[]),
        file_row("ben@example.org", "ADA.pdf", 3),
        file_row("ADA@example.org", "ben.pdf", 4),
        file_row("ben@example.org", "../b.pdf", 4),
    ] {
        assert!(queue(invalid).is_err());
    }
    assert!(sent.all().is_empty());
    queue(ben).unwrap();
    rig.sync();
    let all = sent.all();
    assert_eq!(all.len(), 2);
    for (envelope, raw) in &all {
        let recipient = envelope.recipients.first().unwrap();
        let is_ada = recipient == "ada@example.org";
        assert_eq!(raw.contains("ada.pdf"), is_ada);
        assert_eq!(raw.contains("ben.pdf"), !is_ada);
        let message = mail_parser::MessageParser::default()
            .parse(raw.as_bytes())
            .unwrap();
        let attachment = message.attachments().next().unwrap();
        assert_eq!(attachment.decoded(), vec![if is_ada { 7 } else { 5 }; 17]);
    }
}

#[test]
fn a_mail_merge_queues_one_message_per_row_and_the_outbox_sends_them() {
    let (rig, sent) = Rig::sending(rig::server());
    add(&rig, "welcome", &greeting()).unwrap();
    let template = templates(&rig)[0].id;

    rig.engine
        .execute(Command::SendMerge {
            receipt: None,
            request: MergeRequest {
                template,
                expected_template: None,
                checked_attachments: Vec::new(),
                account: rig.account,
                identity: None,
                expected_sender: None,
                expected_mailbox: None,
                compose: ComposeId(100),
                rows: vec![
                    row("ann@example.org", &[("name", "Ann"), ("code", "1")]),
                    row("ben@example.org", &[("name", "Ben"), ("code", "2")]),
                    row("cy@example.org", &[("name", "Cy")]),
                ],
            },
        })
        .unwrap();

    // The worker may send while the rest is queued: what the outbox held is
    // what its announcements said when each message was queued.
    let mut queued: BTreeMap<u64, OutboxItem> = BTreeMap::new();
    for event in rig.drain() {
        if let Event::OutboxChanged(items) = event {
            for item in items {
                queued.entry(item.compose.0).or_insert(item);
            }
        }
    }
    assert_eq!(queued.keys().copied().collect::<Vec<_>>(), [100, 101, 102]);
    let subjects: Vec<&str> = queued.values().map(|item| item.subject.as_str()).collect();
    assert_eq!(subjects, ["Hello Ann", "Hello Ben", "Hello Cy"]);
    // Each message goes to its row alone; the template's recipient is not used.
    for (item, address) in
        queued
            .values()
            .zip(["ann@example.org", "ben@example.org", "cy@example.org"])
    {
        assert_eq!(item.to, [person(address)]);
    }

    rig.sync();
    let all = sent.all();
    let recipients: Vec<Vec<String>> = all
        .iter()
        .map(|(envelope, _)| envelope.recipients.clone())
        .collect();
    assert_eq!(
        recipients,
        [
            vec!["ann@example.org".to_owned()],
            vec!["ben@example.org".to_owned()],
            vec!["cy@example.org".to_owned()],
        ]
    );
    assert!(all[0].1.contains("Subject: Hello Ann"), "{}", all[0].1);
    assert!(all[1].1.contains("your code is 2."), "{}", all[1].1);
    // A row without a value keeps its placeholder.
    assert!(all[2].1.contains("your code is {{code}}."), "{}", all[2].1);
    assert!(!all.iter().any(|(_, raw)| raw.contains("team@example.org")));
}

#[test]
fn a_mail_merge_announces_the_outbox_once_for_all_its_rows() {
    const ROWS: usize = 6;
    let (rig, _) = Rig::sending(rig::server());
    add(&rig, "welcome", &greeting()).unwrap();
    let template = templates(&rig)[0].id;
    rig.drain();

    rig.engine
        .execute(Command::SendMerge {
            receipt: None,
            request: MergeRequest {
                template,
                expected_template: None,
                checked_attachments: Vec::new(),
                account: rig.account,
                identity: None,
                expected_sender: None,
                expected_mailbox: None,
                compose: ComposeId(100),
                rows: (0..ROWS)
                    .map(|at| row(&format!("reader{at}@example.org"), &[("name", "Ann")]))
                    .collect(),
            },
        })
        .unwrap();

    // The worker announces what it does with the messages after that.
    let first = rig.drain().into_iter().find_map(|event| match event {
        Event::OutboxChanged(items) => Some(items.len()),
        _ => None,
    });
    assert_eq!(first, Some(ROWS));
}

#[test]
fn a_mail_merge_that_cannot_run_as_a_whole_queues_nothing() {
    let (rig, _) = Rig::sending(rig::server());
    add(&rig, "welcome", &greeting()).unwrap();
    let template = templates(&rig)[0].id;
    let merge = |template, compose: u64, rows| {
        rig.engine.execute(Command::SendMerge {
            receipt: None,
            request: MergeRequest {
                template,
                expected_template: None,
                checked_attachments: Vec::new(),
                account: rig.account,
                identity: None,
                expected_sender: None,
                expected_mailbox: None,
                compose: ComposeId(compose),
                rows,
            },
        })
    };

    let none = merge(template, 1, Vec::new()).unwrap_err();
    assert!(matches!(none, Error::InvalidTemplate(_)), "{none:?}");
    let missing = merge(TemplateId::new(99), 1, vec![row("a@example.org", &[])]).unwrap_err();
    assert!(matches!(missing, Error::TemplateNotFound(_)), "{missing:?}");
    // The second address is no address: the first is not queued either.
    let bad = merge(
        template,
        1,
        vec![row("a@example.org", &[]), row("not an address", &[])],
    )
    .unwrap_err();
    assert!(matches!(bad, Error::OutgoingInvalid(_)), "{bad:?}");
    let overflow = merge(
        template,
        u64::MAX,
        vec![row("a@example.org", &[]), row("b@example.org", &[])],
    )
    .unwrap_err();
    assert!(
        matches!(overflow, Error::InvalidTemplate(_)),
        "{overflow:?}"
    );
    let many = (0..=super::MAX_MERGE_ROWS)
        .map(|n| row(&format!("p{n}@example.org"), &[]))
        .collect();
    let too_many = merge(template, 1, many).unwrap_err();
    assert!(
        matches!(too_many, Error::InvalidTemplate(_)),
        "{too_many:?}"
    );
    assert!(outbox(&rig).is_empty());
}
