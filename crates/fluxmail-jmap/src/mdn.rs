//! Read receipts (RFC 9007): `MDN/send` builds and sends one for a message.
//! The receipt a message carries is read from its text by the engine; a
//! server's `MDN/parse` shows no more than that text does.

use std::collections::HashMap;

use fluxmail_engine::{RemoteError, RemoteReceipt};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{Batch, SetError, nullable, unsent, unsettled, unsupported};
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
        let (identity, _) = self.sender(receipt.from, None).map_err(unsent)?;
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
        let reply = self.run_sending(&batch)?;
        let result: SendResult = reply.require_sending(&send)?;
        if result.sent.contains_key(RECEIPT) {
            return Ok(());
        }
        match result.not_sent.get(RECEIPT) {
            Some(error) if error.kind == "mdnAlreadySent" => Ok(()),
            Some(error) => Err(error.describe("the server refused to send the read receipt")),
            None => Err(unsettled(
                "the server did not say whether it sent the read receipt",
            )),
        }
    }
}
