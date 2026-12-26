use std::rc::Rc;

use fluxmail_proto::{
    Attachment, AttachmentAction, AttachmentContent, AttachmentLocation, AttachmentSecurityReport,
    NewAttachment, PartId, Query, Response,
};
use nsh_core::{element::blocking, prelude::SharedString};

use crate::{
    attachment_security::{
        PolicyDecision, UNINSPECTED, evaluate_action, inspect_attachment_bytes,
        inspect_staged_probe,
    },
    extensions::{AttachmentInspectionInput, Extensions},
    store::{StagedFile, Store},
};

/// What the checks say about sending a file.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Verdict {
    pub decision: PolicyDecision,
    /// An inspector of an extension failed on it, or gave no answer.
    pub uninspected: bool,
    /// Something was found, besides that an inspector failed.
    pub suspect: bool,
}

impl Verdict {
    const DENIED: Self = Self {
        decision: PolicyDecision::Deny,
        uninspected: false,
        suspect: true,
    };

    fn of(report: &AttachmentSecurityReport, suspect: bool) -> Self {
        Self {
            decision: evaluate_action(report, AttachmentAction::Forward),
            uninspected: report
                .findings
                .iter()
                .any(|finding| finding.detector == UNINSPECTED),
            suspect,
        }
    }
}

fn metadata(file: &NewAttachment, size: u64) -> (i64, Attachment) {
    let (message_id, part) = match &file.content {
        AttachmentContent::Part { message, part } => (message.get(), part.clone()),
        AttachmentContent::Message(message) => (message.get(), PartId(String::new())),
        AttachmentContent::Staged {
            source: Some(source),
            ..
        } => (source.message.get(), source.part.clone()),
        _ => (0, PartId(String::new())),
    };
    let attachment = Attachment {
        part,
        name: Some(file.name.clone()),
        mime_type: file.mime_type.clone(),
        size,
        content_id: file.content_id.clone(),
        inline: file.content_id.is_some(),
        location: AttachmentLocation::LocalMessage,
    };
    (message_id, attachment)
}

/// Re-evaluate current metadata and policy, never cache the previous decision.
/// Only use a digest received from the engine for this exact immutable token.
pub(crate) async fn inspect_staged(
    file: &NewAttachment,
    store: Store,
    inspectors: Option<Extensions>,
    leases: &[StagedFile],
) -> Option<Verdict> {
    let AttachmentContent::Staged { token, size, .. } = &file.content else {
        return None;
    };
    let inspected = || inspectors.is_some_and(Extensions::has_outgoing_inspectors);
    if store.attachment_streaming() && !inspected() {
        let queried;
        let probe = if let Some(lease) = leases.iter().find(|lease| lease.matches_token(token)) {
            lease.probe()
        } else {
            let Response::StagedAttachmentProbe(reply) = store
                .query_raw(Query::StagedAttachmentProbe {
                    token: token.clone(),
                })
                .await
                .ok()?
            else {
                return None;
            };
            queried = reply;
            queried.as_ref()
        };
        if let Some(probe) = probe {
            if probe.size != *size {
                return None;
            }
            if !inspected()
                && let Some(report) = inspect_staged_probe(&metadata(file, *size).1, probe)
            {
                return Some(Verdict::of(&report, report.has_warnings()));
            }
        }
    }
    let Response::StagedAttachment(bytes) = store
        .query_raw(Query::StagedAttachment {
            token: token.clone(),
        })
        .await
        .ok()?
    else {
        return None;
    };
    if u64::try_from(bytes.0.len()) != Ok(*size) {
        return None;
    }
    Some(inspect(file, bytes.0, inspectors).await.0)
}

/// Inspect the actual outgoing bytes, not the source's estimated size or a
/// preview. Move the buffer onto the worker and back instead of cloning it.
/// Without `inspectors` only the checks built in run.
pub(crate) async fn inspect(
    file: &NewAttachment,
    bytes: Vec<u8>,
    inspectors: Option<Extensions>,
) -> (Verdict, Vec<u8>) {
    let Ok(size) = u64::try_from(bytes.len()) else {
        return (Verdict::DENIED, bytes);
    };
    let (message_id, attachment) = metadata(file, size);
    let Ok((report, bytes, part)) = blocking(move || {
        let report = inspect_attachment_bytes(&attachment, &bytes, false);
        (report, bytes, attachment.part)
    })
    .await
    else {
        return (Verdict::DENIED, Vec::new());
    };
    let verdict = if let Some(extensions) = inspectors.filter(|e| e.has_outgoing_inspectors()) {
        let input = AttachmentInspectionInput {
            message_id,
            part: part.0.into(),
            name: Some(file.name.clone().into()),
            declared_mime: file.mime_type.clone().into(),
            detected_mime: report.detected_mime.clone().map(SharedString::from),
            sha256: report.sha256.clone().map(SharedString::from),
            size,
            is_partial: false,
            bytes: Rc::from(bytes.as_slice()),
            action: AttachmentAction::Forward,
        };
        let (report, suspect) = extensions.inspect_and_judge(input, report).await;
        Verdict::of(&report, suspect)
    } else {
        Verdict::of(&report, report.has_warnings())
    };
    (verdict, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions::{AttachmentSecurityInspectorRegistration, ExtensionId};
    use fluxmail_proto::Bytes;
    use nsh_core::prelude::*;

    #[component]
    fn OutboundInspection() -> impl IntoElement {
        let result = signal(String::new());
        let extensions = Extensions::default();
        let token =
            extensions.register_security_inspector(AttachmentSecurityInspectorRegistration::new(
                ExtensionId::new("test.outgoing"),
                "Policy",
                |input| async move {
                    assert_eq!(input.action, AttachmentAction::Forward);
                    assert!(!input.is_partial);
                    assert_eq!(input.size, u64::try_from(input.bytes.len()).unwrap());
                    assert!(input.sha256.is_some());
                    if &*input.bytes == b"forwarded" {
                        assert_eq!(input.message_id, 31);
                        assert!(input.part.is_empty());
                    }
                    if &*input.bytes == b"unavailable" {
                        return Err("offline".to_owned());
                    }
                    Ok(AttachmentSecurityReport {
                        block_forward: &*input.bytes == b"private",
                        ..Default::default()
                    })
                },
            ));
        spawn(async move {
            // A local or staged import has no bytes in its metadata yet.
            let file = NewAttachment {
                name: "example.txt".to_owned(),
                mime_type: "text/plain".to_owned(),
                content_id: None,
                content: AttachmentContent::Bytes(Bytes(Vec::new())),
            };
            for (payload, decision, uninspected) in [
                ("public", PolicyDecision::Allow, false),
                ("private", PolicyDecision::Deny, false),
                ("unavailable", PolicyDecision::Confirm, true),
            ] {
                let (verdict, bytes) =
                    inspect(&file, payload.as_bytes().to_vec(), Some(extensions)).await;
                assert_eq!(
                    (verdict.decision, verdict.uninspected),
                    (decision, uninspected)
                );
                assert_eq!(bytes, payload.as_bytes());
            }
            let forwarded = NewAttachment {
                content: AttachmentContent::Message(fluxmail_proto::MessageId::new(31)),
                ..file
            };
            let (verdict, _) = inspect(&forwarded, b"forwarded".to_vec(), Some(extensions)).await;
            assert_eq!(verdict.decision, PolicyDecision::Allow);
            token.unregister();
            result.set("inspection finished".to_owned());
        });
        text(move || result.get())
    }

    #[test]
    fn a_blocked_file_is_denied_and_one_no_inspector_could_check_needs_consent() {
        let dir = tempfile::tempdir().unwrap();
        let mut config =
            nsh_engine::EngineConfig::new(crate::configure_root(nsh_core::element::Root::of::<
                OutboundInspection,
            >()));
        config.data_dir = Some(dir.path().to_owned());
        let mut app = nsh_testing::Headless::start(config).unwrap();
        app.wait_for("inspection finished").unwrap();
    }
}
