//! Abuse reports (ARF, RFC 5965): the message that tells the party that can
//! act on a spam, phishing or virus message about it, or that tells a spam
//! filter's operator the filter was wrong.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_proto::{AbuseKind, Correspondent};
use mail_builder::MessageBuilder;
use mail_builder::headers::content_type::ContentType;
use mail_builder::headers::date::Date;
use mail_builder::headers::message_id::MessageId;
use mail_builder::headers::text::Text;
use mail_builder::mime::MimePart;

use super::{bare, clean_id, line, mailbox, push_field};
use crate::Envelope;

/// A message to report and who reports it to whom.
#[derive(Debug, Clone)]
pub(crate) struct AbuseReport<'a> {
    pub from: Correspondent,
    pub to: Correspondent,
    pub kind: AbuseKind,
    /// The subject of the reported message.
    pub subject: String,
    /// A line for the human reader of the report.
    pub comment: Option<String>,
    /// The reporting program as `name/version`.
    pub reporting_ua: String,
    /// The reported message as received.
    pub original: &'a [u8],
    /// The address the reported message came from.
    pub original_sender: Option<String>,
    /// When the reported message arrived, seconds since the Unix epoch.
    pub arrival: Option<i64>,
    pub date: i64,
    pub message_id: String,
}

impl AbuseReport<'_> {
    /// The envelope the report goes out with: the reporter as the sender,
    /// the party that takes reports as the one recipient.
    pub(crate) fn envelope(&self) -> Envelope {
        Envelope::new(
            bare(&self.from.address).into_owned(),
            vec![bare(&self.to.address).into_owned()],
        )
    }

    /// The subject of the report: that of the reported message behind `FW: `
    /// (RFC 5965 section 3).
    pub(crate) fn title(&self) -> String {
        format!("FW: {}", line(&self.subject))
    }
}

/// The `Feedback-Type` of a kind of report (RFC 5965 section 7.3).
fn feedback_type(kind: AbuseKind) -> &'static str {
    match kind {
        AbuseKind::Abuse => "abuse",
        AbuseKind::Fraud => "fraud",
        AbuseKind::Virus => "virus",
        AbuseKind::NotSpam => "not-spam",
        AbuseKind::Other => "other",
    }
}

/// The report as an ARF message: `multipart/report` with a note for the
/// reader, a `message/feedback-report` with the fields and the reported
/// message. A reported message of 7-bit text goes in as it is; one with
/// 8-bit bytes is carried in base64 so that no server in the way damages
/// it.
pub(crate) fn abuse_report(report: &AbuseReport<'_>) -> Vec<u8> {
    let mut note = format!(
        "This is an abuse report (RFC 5965) about a message received by {}.\r\n",
        bare(&report.from.address)
    );
    if let Some(comment) = report.comment.as_deref().map(str::trim)
        && !comment.is_empty()
    {
        note.push_str("\r\n");
        note.push_str(&comment.replace("\r\n", "\n").replace('\n', "\r\n"));
        note.push_str("\r\n");
    }

    let mut fields = String::new();
    push_field(&mut fields, "Feedback-Type", feedback_type(report.kind));
    push_field(&mut fields, "User-Agent", &report.reporting_ua);
    push_field(&mut fields, "Version", "1");
    if let Some(sender) = &report.original_sender {
        push_field(
            &mut fields,
            "Original-Mail-From",
            &format!("<{}>", bare(sender)),
        );
        if let Some((_, domain)) = sender.rsplit_once('@') {
            push_field(&mut fields, "Reported-Domain", bare(domain).as_ref());
        }
    }
    if let Some(arrival) = report.arrival {
        push_field(&mut fields, "Arrival-Date", &Date::new(arrival).to_rfc822());
    }
    let fields = fields.trim_end();

    let original = if report.original.is_ascii() {
        let text = String::from_utf8_lossy(report.original);
        format!(
            "Content-Type: message/rfc822\r\nContent-Disposition: inline\r\n\r\n{}",
            text.replace("\r\n", "\n").replace('\n', "\r\n")
        )
    } else {
        let encoded = STANDARD.encode(report.original);
        let wrapped: Vec<&str> = encoded
            .as_bytes()
            .chunks(76)
            .filter_map(|chunk| std::str::from_utf8(chunk).ok())
            .collect();
        format!(
            "Content-Type: message/rfc822\r\nContent-Disposition: inline\r\nContent-Transfer-Encoding: base64\r\n\r\n{}",
            wrapped.join("\r\n")
        )
    };

    let body = MimePart::new(
        ContentType::new("multipart/report").attribute("report-type", "feedback-report"),
        vec![
            MimePart::new("text/plain", note),
            MimePart::raw(format!(
                "Content-Type: message/feedback-report\r\n\r\n{fields}"
            )),
            MimePart::raw(original),
        ],
    );
    let mut out = Vec::new();
    MessageBuilder::new()
        .date(Date::new(report.date))
        .header("From", mailbox(&report.from))
        .header("To", mailbox(&report.to))
        .header("Subject", Text::new(report.title()))
        .header("Message-ID", MessageId::new(clean_id(&report.message_id)))
        .body(body)
        .serialize(&mut out);
    out
}

#[cfg(test)]
mod tests;
