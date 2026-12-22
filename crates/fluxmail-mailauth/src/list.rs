//! The gate for RFC 8058 one-click unsubscribe: one DKIM signature has to
//! cover the `From`, `List-Unsubscribe` and `List-Unsubscribe-Post` header
//! fields of the original message and verify.

use fluxmail_engine::RemoteError;

use crate::canon::Message;
use crate::dkim::{self, Keys};
use crate::net::Dns;
use crate::received;

const LIST: &str = "List-Unsubscribe";
const POST: &str = "List-Unsubscribe-Post";
/// Bound DNS work on messages with many signatures.
const MAX_LOOKUPS: usize = 4;

pub(crate) fn permits_one_click(
    raw: &[u8],
    receiving: &[String],
    now: u64,
    dns: &dyn Dns,
) -> Result<bool, RemoteError> {
    let Some(message) = Message::parse(raw) else {
        return Ok(false);
    };
    // RFC 8058 allows one of each. Reject duplicates even if oversigned,
    // because readers can otherwise disagree on which target to use.
    if ["From", LIST, POST].iter().any(|name| {
        message
            .headers
            .iter()
            .filter(|field| field.is(name))
            .count()
            != 1
    }) {
        return Ok(false);
    }
    let received = received::block(&message, receiving, &received::unconfirmed)
        .received_at()
        .unwrap_or(now);
    let mut keys = Keys::new(dns, MAX_LOOKUPS);
    let checked = dkim::verify(&message, received, &mut keys, |signature| {
        ["From", LIST, POST].iter().all(|needed| {
            signature
                .signed
                .iter()
                .any(|name| name.eq_ignore_ascii_case(needed))
        })
    });
    if checked
        .iter()
        .any(|checked| checked.result.result == fluxmail_proto::AuthVerdict::Pass)
    {
        return Ok(true);
    }
    match checked.into_iter().find_map(|checked| checked.error) {
        Some(error) => Err(error),
        None => Ok(false),
    }
}
