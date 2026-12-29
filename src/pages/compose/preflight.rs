//! Local checks on the exact draft being submitted. Never rewrite an address,
//! include blind recipient addresses in the dialog, or read attachment bytes.

use super::{Action, ComposeSender, Draft, Store, ui};
use crate::store::ExternalRecipients;

const EXPOSED_RECIPIENTS: usize = 10;

#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct Review {
    meeting: Option<String>,
    pub(super) conflict: Option<String>,
    empty_subject: bool,
    missing_file: bool,
    unfilled: Option<String>,
    other_account: bool,
    exposed: Option<usize>,
    domain: Option<(String, &'static str)>,
    blind_typo: bool,
    pub(super) external: Option<ExternalRecipients>,
}

impl Review {
    pub(super) fn for_message(
        draft: &Draft,
        entered: &str,
        html: &str,
        original: Option<&Draft>,
    ) -> Self {
        let visible = draft.to.len().saturating_add(draft.cc.len());
        let domain = draft
            .to
            .iter()
            .chain(&draft.cc)
            .find_map(|person| suspect_domain(&person.address));
        Self {
            conflict: None,
            meeting: draft
                .invitation
                .as_ref()
                .map(|invitation| super::meeting::review(draft, invitation)),
            empty_subject: draft.subject.trim().is_empty(),
            unfilled: unresolved(&draft.subject, entered, html),
            missing_file: !draft
                .attachments
                .iter()
                .any(|file| file.content_id.is_none())
                && mentions_file(entered),
            other_account: original.is_some_and(|source| {
                (source.reply_of.is_some() || source.forward_of.is_some())
                    && source.account != draft.account
            }),
            exposed: (draft.invitation.is_none() && visible >= EXPOSED_RECIPIENTS)
                .then_some(visible),
            domain,
            blind_typo: draft
                .bcc
                .iter()
                .any(|person| suspect_domain(&person.address).is_some()),
            external: None,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub(super) async fn confirm(
        self,
        store: Store,
        sender: &ComposeSender,
        action: Action,
    ) -> bool {
        let mut items = Vec::new();
        let invitation = self.meeting.is_some();
        if let Some(meeting) = self.meeting {
            items.push(meeting);
        }
        if let Some(warning) = self.conflict {
            items.push(warning);
        }
        if self.other_account {
            items.push(nsh_core::t!("compose.review.account"));
        }
        if let Some(external) = &self.external {
            items.push(format!(
                "{}\n{}",
                external_summary(external),
                nsh_core::t!("office.review.check")
            ));
        }
        if let Some((typed, suggested)) = self.domain {
            items.push(nsh_core::t!(
                "compose.review.domain",
                typed = typed,
                suggested = suggested
            ));
        }
        if let Some(count) = self.exposed {
            items.push(nsh_core::t!("compose.review.exposed", count = count));
        }
        if self.blind_typo {
            items.push(nsh_core::t!("office.review.blind_typo"));
        }
        if let Some(fields) = self.unfilled {
            items.push(nsh_core::t!("office.template.review", fields = fields));
        }
        if self.missing_file {
            items.push(nsh_core::t!("compose.review.file"));
        }
        if self.empty_subject {
            items.push(nsh_core::t!("compose.review.subject"));
        }
        let submit = match (invitation, matches!(action, Action::Schedule { .. })) {
            (true, true) => "office.meeting.schedule",
            (true, false) => "office.meeting.send",
            (false, true) => "compose.review.schedule",
            (false, false) => "compose.review.send",
        };
        let title = if invitation {
            "office.meeting.review"
        } else {
            "compose.review.title"
        };
        match ui::confirm_text(
            nsh_core::t!(title, address = sender.address.clone()),
            items.join("\n\n"),
            submit,
        )
        .await
        {
            Ok(accepted) => accepted,
            Err(error) => {
                store.report("compose.review.failed", error);
                false
            }
        }
    }
}

pub(super) fn external_summary(review: &ExternalRecipients) -> String {
    let mut lines = Vec::new();
    if review.visible > 0 {
        lines.push(nsh_core::t!(
            "office.review.visible",
            count = review.visible
        ));
    }
    if review.blind > 0 {
        lines.push(nsh_core::t!("office.review.blind", count = review.blind));
    }
    if !review.domains.is_empty() {
        lines.push(nsh_core::t!(
            "office.review.examples",
            domains = review.domains.join(", ")
        ));
    }
    lines.join(" ")
}

fn suspect_domain(address: &str) -> Option<(String, &'static str)> {
    let domain = address.rsplit_once('@')?.1.to_ascii_lowercase();
    let suggestion = match domain.as_str() {
        "gamil.com" | "gmial.com" | "gmaill.com" | "gmail.con" | "gmail.coim" | "gmail.cmo" => {
            "gmail.com"
        }
        "outlok.com" | "outllook.com" | "outlook.con" | "outloook.com" => "outlook.com",
        "hotmial.com" | "hotmai.com" | "hotmail.con" => "hotmail.com",
        "yaho.com" | "yahho.com" | "yahoo.con" => "yahoo.com",
        "iclod.com" | "icoud.com" | "icloud.con" => "icloud.com",
        "qq.con" | "qq.cmo" => "qq.com",
        "163.con" | "163.cmo" => "163.com",
        "126.con" | "126.cmo" => "126.com",
        _ => return None,
    };
    Some((domain, suggestion))
}

/// Check the author's content, including link targets, before the quoted
/// conversation is appended. Do not copy values or the message into a dialog.
fn unresolved(subject: &str, entered: &str, html: &str) -> Option<String> {
    let names = super::templates::field_names([subject, entered, html]);
    if names.is_empty() {
        return None;
    }
    let mut shown = names
        .iter()
        .take(3)
        .map(|name| {
            let mut chars = name.chars();
            let mut field = chars.by_ref().take(36).collect::<String>();
            if chars.next().is_some() {
                field.push('…');
            }
            format!("{{{{{field}}}}}")
        })
        .collect::<Vec<_>>();
    if names.len() > shown.len() {
        shown.push("…".to_owned());
    }
    Some(shown.join(", "))
}

// The composer supplies just the new text. A pasted thread may also have
// quoted lines, or a signature delimiter after the writer's own words.
fn mentions_file(entered: &str) -> bool {
    for line in entered.lines().map(str::trim) {
        if matches!(
            line,
            "--" | "-----Original Message-----" | "---------- Forwarded message ---------"
        ) {
            break;
        }
        if line.starts_with('>') {
            continue;
        }
        let line = line.to_ascii_lowercase();
        if [
            "没有附件",
            "无需附件",
            "无附件",
            "不含附件",
            "未附",
            "no attachment",
            "without attachment",
            "not attached",
        ]
        .iter()
        .any(|phrase| line.contains(phrase))
        {
            continue;
        }
        if [
            "见附件",
            "查收附件",
            "附上",
            "随信附",
            "附件中",
            "附件里",
            "附件为",
            "附件是",
            "随附",
            "请看附件",
            "附件请查收",
        ]
        .iter()
        .any(|phrase| line.contains(phrase))
            || line
                .split(|ch: char| !ch.is_ascii_alphabetic())
                .any(|word| {
                    matches!(
                        word,
                        "attached" | "attachment" | "attachments" | "attaching" | "enclosed"
                    )
                })
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use fluxmail_proto::{
        AccountId, AttachmentContent, ComposeId, Correspondent, MessageId, NewAttachment,
    };

    #[test]
    fn file_promises_ignore_quotes_signatures_and_negation() {
        for text in [
            "详见附件。",
            "随信附上行程单",
            "I've ATTACHED my CV.",
            "See the attachments.",
        ] {
            assert!(mentions_file(text));
        }
        for text in [
            "There is no attachment.",
            "这次没有附件。",
            "Reattached",
            "谢谢\n > 见附件",
            "Regards\n-- \nAttached",
        ] {
            assert!(!mentions_file(text));
        }
    }

    #[test]
    fn template_checks_share_the_placeholder_grammar_and_omit_values_and_quotes() {
        let mut draft = super::super::new_draft(ComposeId(1), AccountId::new(7));
        draft.subject = "Report {{ team.name }}".to_owned();
        draft.text = Some("Their quoted {{other}}".to_owned());
        let review = Review::for_message(
            &draft,
            "Hi {{部门}}, {{ team.name }}",
            "<a href=\"{{project_url}}\">Go</a>",
            None,
        );
        assert_eq!(
            review.unfilled.as_deref(),
            Some("{{project_url}}, {{team.name}}, {{部门}}")
        );
        assert_eq!(unresolved("{{bad name}}", "{{}}", "{{unclosed"), None);
        assert_eq!(
            unresolved("{{bad {{ok}}", "", "").as_deref(),
            Some("{{ok}}")
        );
        assert_eq!(
            unresolved("{{a}}{{b}}{{c}}{{d}}", "", "").as_deref(),
            Some("{{a}}, {{b}}, {{c}}, …")
        );
        let long = format!("{{{{{}}}}}", "甲".repeat(512));
        assert_eq!(unresolved(&long, "", "").unwrap().chars().count(), 41);
    }

    #[test]
    fn checks_only_exposed_addresses_and_ordinary_files() {
        let mut draft = super::super::new_draft(ComposeId(1), AccountId::new(7));
        draft.subject = "Plans".to_owned();
        draft.bcc = (0..20)
            .map(|n| Correspondent {
                address: format!("member{n}@example.org"),
                name: None,
            })
            .collect();
        assert!(Review::for_message(&draft, "", "", None).is_empty());
        draft.to = draft.bcc.split_off(10);
        draft.attachments.push(NewAttachment {
            name: "logo.png".to_owned(),
            mime_type: "image/png".to_owned(),
            content_id: Some("logo".to_owned()),
            content: AttachmentContent::Bytes(fluxmail_proto::Bytes(Vec::new())),
        });
        let review = Review::for_message(&draft, "见附件", "", None);
        assert_eq!(review.exposed, Some(10));
        assert!(review.missing_file);
        draft.attachments.first_mut().unwrap().content_id = None;
        assert!(!Review::for_message(&draft, "见附件", "", None).missing_file);
    }

    #[test]
    fn checks_the_sending_account_and_only_exact_suspicious_domains() {
        let mut draft = super::super::new_draft(ComposeId(2), AccountId::new(3));
        draft.reply_of = Some(MessageId::new(8));
        let original = draft.clone();
        draft.account = AccountId::new(5);
        let review = Review::for_message(&draft, "", "", Some(&original));
        assert!(review.other_account && review.empty_subject);
        assert!(suspect_domain("foo@gmial.com.example").is_none());
        assert_eq!(suspect_domain("foo@GMIAL.COM").unwrap().1, "gmail.com");
    }
}
