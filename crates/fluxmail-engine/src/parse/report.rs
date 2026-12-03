//! Report messages (`multipart/report`, RFC 6522): the delivery status
//! notifications (RFC 3464) mail servers send for bounced and delayed mail,
//! and the message disposition notifications (RFC 8098) that are read
//! receipts.
//!
//! Both carry their facts in a machine-readable part made of header-style
//! fields. [`read`] turns that part into a [`Report`]; the explanation a
//! person reads stays the message's text.

use fluxmail_proto::{
    DeliveryAction, ReceiptDisposition, ReceiptKind, Report, ReportKind, ReportRecipient,
};
use mail_parser::{DateTime, Message};

use super::{PARSER, mime_type};

const DELIVERY_STATUS: &str = "message/delivery-status";
const DISPOSITION_NOTIFICATION: &str = "message/disposition-notification";

/// Whether a part of this `type/subtype` holds a report's fields.
pub(super) fn is_status_part(mime_type: &str) -> bool {
    mime_type == DELIVERY_STATUS || mime_type == DISPOSITION_NOTIFICATION
}

/// What `content` reports, when its top level is a `multipart/report` with
/// a status part that names at least one address.
pub(super) fn read(content: &Message<'_>) -> Option<Report> {
    let root = content.root();
    let content_type = root.root_part().content_type()?;
    if !content_type.ctype().eq_ignore_ascii_case("multipart")
        || !content_type
            .subtype()
            .is_some_and(|subtype| subtype.eq_ignore_ascii_case("report"))
    {
        return None;
    }
    let mut status = None;
    let mut original = None;
    for part in root.parts() {
        let kind = mime_type(&part);
        if status.is_none() && is_status_part(&kind) {
            status = Some((kind, part.decoded()));
        } else if original.is_none()
            && matches!(
                kind.as_str(),
                "message/rfc822" | "message/global" | "text/rfc822-headers"
            )
        {
            original = Some(part.decoded());
        }
    }
    let (kind, fields) = status?;
    let mut report = if kind == DELIVERY_STATUS {
        delivery(&fields)
    } else {
        receipt(&fields)
    };
    if report.original_message_id.is_none() {
        report.original_message_id = original.and_then(|headers| {
            PARSER
                .parse_headers(&headers)?
                .message_id()
                .map(str::to_owned)
        });
    }
    (!report.recipients.is_empty()).then_some(report)
}

/// A delivery status (RFC 3464): one block of fields for the message, then
/// one for each address.
fn delivery(data: &[u8]) -> Report {
    let groups = groups(data);
    let reporter = groups
        .iter()
        .find_map(|group| field(group, "reporting-mta"))
        .and_then(without_type);
    Report {
        kind: ReportKind::Delivery,
        reporter,
        original_message_id: None,
        original_envelope_id: groups
            .iter()
            .find_map(|group| field(group, "original-envelope-id"))
            .map(str::to_owned),
        recipients: groups
            .iter()
            .filter_map(|group| delivery_recipient(group))
            .collect(),
    }
}

/// A message disposition notification (RFC 8098): the fields of one
/// receipt, in one block or several.
fn receipt(data: &[u8]) -> Report {
    let fields: Vec<Field> = groups(data).into_iter().flatten().collect();
    Report {
        kind: ReportKind::Receipt,
        reporter: field(&fields, "reporting-ua").map(str::to_owned),
        original_message_id: field(&fields, "original-message-id").map(message_id),
        original_envelope_id: field(&fields, "original-envelope-id").map(str::to_owned),
        recipients: receipt_recipient(&fields).into_iter().collect(),
    }
}

/// A header-style field: its name, lowercase, and its value, unfolded.
type Field = (String, String);

/// The fields of `data`, in the blocks that blank lines separate. A line
/// that starts with white space continues the field before it.
fn groups(data: &[u8]) -> Vec<Vec<Field>> {
    let text = String::from_utf8_lossy(data);
    let mut groups = Vec::new();
    let mut current: Vec<Field> = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            if !current.is_empty() {
                groups.push(std::mem::take(&mut current));
            }
        } else if line.starts_with([' ', '\t']) {
            if let Some((_, value)) = current.last_mut() {
                value.push(' ');
                value.push_str(line.trim());
            }
        } else if let Some((name, value)) = line.split_once(':') {
            current.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
        }
    }
    if !current.is_empty() {
        groups.push(current);
    }
    groups
}

/// The first non-empty value of the field `name` (lowercase).
fn field<'f>(fields: &'f [Field], name: &str) -> Option<&'f str> {
    fields
        .iter()
        .find(|(key, value)| key == name && !value.is_empty())
        .map(|(_, value)| value.as_str())
}

/// `value` without its leading type (`rfc822;`, `dns;`), trimmed.
fn without_type(value: &str) -> Option<String> {
    let value = value.split_once(';').map_or(value, |(_, rest)| rest).trim();
    (!value.is_empty()).then(|| value.to_owned())
}

/// A message id without angle brackets and the white space around them.
fn message_id(value: &str) -> String {
    value.trim().trim_matches(['<', '>']).trim().to_owned()
}

/// The address block `fields` names, with nothing else known of it; `None`
/// when it names none.
fn addressed(fields: &[Field]) -> Option<ReportRecipient> {
    Some(ReportRecipient {
        address: field(fields, "final-recipient").and_then(without_type)?,
        original_recipient: field(fields, "original-recipient").and_then(without_type),
        action: None,
        status: None,
        diagnostic: None,
        remote_server: None,
        retry_until: None,
        disposition: None,
    })
}

/// What a block of a delivery status says of one address.
fn delivery_recipient(fields: &[Field]) -> Option<ReportRecipient> {
    Some(ReportRecipient {
        action: field(fields, "action").and_then(action),
        status: field(fields, "status")
            .and_then(|status| status.split_whitespace().next())
            .map(str::to_owned),
        diagnostic: field(fields, "diagnostic-code")
            .map(|code| code.split_whitespace().collect::<Vec<_>>().join(" ")),
        remote_server: field(fields, "remote-mta").and_then(without_type),
        retry_until: field(fields, "will-retry-until").and_then(timestamp),
        ..addressed(fields)?
    })
}

/// What the fields of a receipt say of its address.
fn receipt_recipient(fields: &[Field]) -> Option<ReportRecipient> {
    Some(ReportRecipient {
        disposition: field(fields, "disposition").and_then(disposition),
        ..addressed(fields)?
    })
}

fn action(value: &str) -> Option<DeliveryAction> {
    match value
        .split_whitespace()
        .next()?
        .to_ascii_lowercase()
        .as_str()
    {
        "failed" => Some(DeliveryAction::Failed),
        "delayed" => Some(DeliveryAction::Delayed),
        "delivered" => Some(DeliveryAction::Delivered),
        "relayed" => Some(DeliveryAction::Relayed),
        "expanded" => Some(DeliveryAction::Expanded),
        _ => None,
    }
}

/// `automatic-action/MDN-sent-automatically; displayed/error`: the action
/// and sending modes, then the disposition type and its modifiers.
fn disposition(value: &str) -> Option<ReceiptDisposition> {
    let (modes, kind) = value.split_once(';')?;
    let (kind, modifiers) = kind.split_once('/').unwrap_or((kind, ""));
    let kind = match kind.trim().to_ascii_lowercase().as_str() {
        "displayed" => ReceiptKind::Displayed,
        "dispatched" => ReceiptKind::Dispatched,
        "processed" => ReceiptKind::Processed,
        "deleted" => ReceiptKind::Deleted,
        "denied" => ReceiptKind::Denied,
        "failed" => ReceiptKind::Failed,
        _ => return None,
    };
    Some(ReceiptDisposition {
        kind,
        automatic: modes
            .split('/')
            .any(|mode| mode.trim().eq_ignore_ascii_case("MDN-sent-automatically")),
        automatic_action: modes
            .split('/')
            .any(|mode| mode.trim().eq_ignore_ascii_case("automatic-action")),
        modifiers: modifiers
            .split(',')
            .map(str::trim)
            .filter(|modifier| !modifier.is_empty())
            .map(str::to_owned)
            .collect(),
    })
}

/// A date field in seconds since the Unix epoch, UTC. A trailing comment
/// (`(UTC)`, as Postfix writes) is ignored.
fn timestamp(value: &str) -> Option<i64> {
    let value = value.split('(').next().unwrap_or(value).trim();
    DateTime::parse_rfc822(value)
        .filter(DateTime::is_valid)
        .map(|date| date.to_timestamp())
}
