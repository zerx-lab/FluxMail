//! Read receipts (RFC 9007): `MDN/send` builds and sends one for a message,
//! `MDN/parse` reads the one a message carries.

use std::collections::HashMap;

use fluxmail_engine::{RemoteError, RemoteReceipt};
use fluxmail_proto::{ReceiptDisposition, ReceiptKind, Report, ReportKind, ReportRecipient};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{Batch, SetError, nullable, protocol, unsupported};
use crate::client::JmapSession;

/// The client id of the one receipt a call sends.
const RECEIPT: &str = "r";

/// An `MDN/send` response (RFC 9007 §2.1).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendResult {
    #[serde(default, deserialize_with = "nullable")]
    sent: HashMap<String, Value>,
    #[serde(default, deserialize_with = "nullable")]
    not_sent: HashMap<String, SetError>,
}

/// An `MDN/parse` response (RFC 9007 §2.2).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ParseResult {
    #[serde(default, deserialize_with = "nullable")]
    parsed: HashMap<String, MdnDoc>,
}

/// An `MDN` object, reduced to what a [`Report`] shows.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MdnDoc {
    #[serde(default, rename = "reportingUA")]
    reporting_ua: Option<String>,
    #[serde(default)]
    original_recipient: Option<String>,
    #[serde(default)]
    final_recipient: Option<String>,
    #[serde(default)]
    original_message_id: Option<String>,
    disposition: Disposition,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Disposition {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    sending_mode: Option<String>,
}

/// `value` without its leading address type (`rfc822;`), trimmed.
fn without_type(value: String) -> Option<String> {
    let value = value
        .split_once(';')
        .map_or(value.as_str(), |(_, rest)| rest);
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

impl MdnDoc {
    /// The receipt as the engine's [`Report`]; the disposition types of RFC
    /// 9007 are the ones of RFC 8098 (`denied` and `failed` included).
    fn into_report(self) -> Result<Report, RemoteError> {
        let kind = match self.disposition.kind.to_ascii_lowercase().as_str() {
            "displayed" => ReceiptKind::Displayed,
            "dispatched" => ReceiptKind::Dispatched,
            "processed" => ReceiptKind::Processed,
            "deleted" => ReceiptKind::Deleted,
            "denied" => ReceiptKind::Denied,
            "failed" => ReceiptKind::Failed,
            other => {
                return Err(protocol(format!(
                    "unknown read receipt disposition {other}"
                )));
            }
        };
        let automatic = self
            .disposition
            .sending_mode
            .is_some_and(|mode| mode.eq_ignore_ascii_case("mdn-sent-automatically"));
        let recipients = self
            .final_recipient
            .and_then(without_type)
            .map(|address| ReportRecipient {
                address,
                original_recipient: self.original_recipient.and_then(without_type),
                action: None,
                status: None,
                diagnostic: None,
                remote_server: None,
                retry_until: None,
                disposition: Some(ReceiptDisposition {
                    kind,
                    automatic,
                    modifiers: Vec::new(),
                }),
            })
            .into_iter()
            .collect();
        Ok(Report {
            kind: ReportKind::Receipt,
            reporter: self.reporting_ua.filter(|agent| !agent.is_empty()),
            original_message_id: self
                .original_message_id
                .map(|id| id.trim().trim_matches(['<', '>']).trim().to_owned())
                .filter(|id| !id.is_empty()),
            recipients,
        })
    }
}

impl JmapSession {
    fn require_mdn(&self) -> Result<(), RemoteError> {
        if self.session.mdn {
            Ok(())
        } else {
            Err(unsupported(
                "the server does not handle read receipts (no urn:ietf:params:jmap:mdn)",
            ))
        }
    }

    /// Has the server build and send a read receipt for email
    /// `receipt.message`, as the identity that sends as `receipt.from`. The
    /// server must see `$mdnsent` set in the same call (RFC 9007 §2.1), so
    /// it is. A message whose receipt went out already counts as sent.
    pub(crate) fn send_receipt(&mut self, receipt: &RemoteReceipt<'_>) -> Result<(), RemoteError> {
        self.require_mdn()?;
        let (identity, _) = self.sender(receipt.from, None)?;
        let account = self.account();
        let mut batch = Batch::new();
        let send = batch.call(
            "MDN/send",
            &account,
            json!({
                "identityId": identity,
                "send": {
                    RECEIPT: {
                        "forEmailId": receipt.message,
                        "subject": receipt.subject,
                        "textBody": receipt.text,
                        "reportingUA": receipt.reporting_ua,
                        "disposition": {
                            "actionMode": "manual-action",
                            "sendingMode": "mdn-sent-manually",
                            "type": "displayed",
                        },
                        "includeOriginalMessage": false,
                    },
                },
                "onSuccessUpdateEmail": { format!("#{RECEIPT}"): { "keywords/$mdnsent": true } },
            }),
        );
        let reply = self.run(&batch)?;
        let result: SendResult = reply.require(&send)?;
        if result.sent.contains_key(RECEIPT) {
            return Ok(());
        }
        match result.not_sent.get(RECEIPT) {
            Some(error) if error.kind == "mdnAlreadySent" => Ok(()),
            Some(error) => Err(error.describe("the server refused to send the read receipt")),
            None => Err(protocol("the server did not answer the read receipt")),
        }
    }

    /// What the read receipt `id` says, as the server parses it; `None`
    /// when the email is gone or is not a read receipt.
    pub(crate) fn parse_receipt(&mut self, id: &str) -> Result<Option<Report>, RemoteError> {
        self.require_mdn()?;
        let Some(blob) = self.lookup_blob(id)? else {
            return Ok(None);
        };
        let account = self.account();
        let mut batch = Batch::new();
        let parse = batch.call("MDN/parse", &account, json!({ "blobIds": [blob] }));
        let reply = self.run(&batch)?;
        let mut result: ParseResult = reply.require(&parse)?;
        let Some(doc) = result.parsed.remove(&blob) else {
            return Ok(None);
        };
        doc.into_report().map(Some)
    }
}
