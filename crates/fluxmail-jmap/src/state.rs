//! The state string `changes` hands the engine and takes back.
//!
//! JMAP tracks two things per folder. `Email/changes` (RFC 8620 §5.2) lists
//! every email of the account created, updated or destroyed since an email
//! state, keyword and mailbox changes included, but not which folder they
//! concern. `Email/queryChanges` (§5.6) lists what entered or left the
//! query "emails in this folder", but knows nothing of keyword changes.
//! Email changes alone can carry a delta too, but they do not tell an email
//! moved into the folder from one that changed in it: for a server without
//! the second call, the state remembers which emails the folder held.
//! The backfill boundary follows query order, not the displayed Date header.

use std::collections::BTreeSet;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

/// Where a folder's synchronization stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DeltaState {
    /// The email state for `Email/changes`.
    #[serde(rename = "e")]
    pub(crate) email: String,
    /// The folder query's state for `Email/queryChanges`; without one,
    /// `Email/changes` alone carries the delta.
    #[serde(rename = "q", default, skip_serializing_if = "Option::is_none")]
    pub(crate) query: Option<String>,
    /// What the folder held, unless the server is known to calculate changes
    /// of the query. With neither this nor a query state, the folder has to
    /// be queried anew.
    #[serde(rename = "m", default, skip_serializing_if = "Option::is_none")]
    pub(crate) members: Option<Members>,
    /// The server has more email changes than were read so far.
    #[serde(rename = "p", default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) paging: bool,
    /// Absent in checkpoints written before backfill tracked query order.
    #[serde(rename = "b", default, skip_serializing_if = "Option::is_none")]
    pub(crate) backfill: Option<Backfill>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Backfill {
    End,
    After { id: String, received: Option<i64> },
}

impl DeltaState {
    pub(crate) fn encode(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// `None` for text this crate did not write.
    pub(crate) fn decode(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }

    /// Whether email `id`, which changed and is in the folder now, came to
    /// it since this state. Where the members do not tell, everything newer
    /// than the backfill boundary counts as come: the engine was given all
    /// that was there, so it tells the news from what it holds.
    pub(crate) fn came(&self, id: &str, received: Option<i64>) -> bool {
        if let Some(members) = &self.members {
            if members.held.contains(&fingerprint(id)) {
                return false;
            }
            if members.covers(received) {
                return true;
            }
        }
        match &self.backfill {
            Some(Backfill::End) => true,
            Some(Backfill::After {
                received: Some(boundary),
                ..
            }) => received.is_some_and(|received| received > *boundary),
            Some(Backfill::After { received: None, .. }) | None => false,
        }
    }
}

/// The emails a folder held, as fingerprints of their ids.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Members {
    #[serde(
        rename = "h",
        serialize_with = "write_fingerprints",
        deserialize_with = "read_fingerprints"
    )]
    held: BTreeSet<u32>,
    /// When the server received the oldest email listed, if the folder held
    /// more than were: of those nothing is known.
    #[serde(rename = "f", default, skip_serializing_if = "Option::is_none")]
    floor: Option<i64>,
}

impl Members {
    /// The most emails remembered, which take about 11 KB in the state.
    const MAX: usize = 2000;
    /// How many of the newest emails a query for the members asks for. The
    /// rest of [`MAX`](Self::MAX) is room for arrivals.
    pub(crate) const BASELINE: usize = 1500;

    /// `None` for more emails than are remembered.
    pub(crate) fn new<'a>(
        ids: impl IntoIterator<Item = &'a str>,
        floor: Option<i64>,
    ) -> Option<Self> {
        let held = ids.into_iter().map(fingerprint).collect();
        Self { held, floor }.bounded()
    }

    /// The members after the emails `there` were seen in the folder and the
    /// emails `gone` left it; `None` when they have become too many.
    pub(crate) fn updated<'a>(
        mut self,
        there: impl IntoIterator<Item = &'a str>,
        gone: impl IntoIterator<Item = &'a str>,
    ) -> Option<Self> {
        self.held.extend(there.into_iter().map(fingerprint));
        for id in gone {
            self.held.remove(&fingerprint(id));
        }
        self.bounded()
    }

    fn bounded(self) -> Option<Self> {
        (self.held.len() <= Self::MAX).then_some(self)
    }

    /// Whether an email received then would be listed had it been there.
    fn covers(&self, received: Option<i64>) -> bool {
        self.floor
            .is_none_or(|floor| received.is_some_and(|received| received > floor))
    }
}

/// The 32-bit FNV-1a hash of `id`: states outlive the process, so it must
/// never change.
fn fingerprint(id: &str) -> u32 {
    id.bytes().fold(0x811c_9dc5, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    })
}

fn write_fingerprints<S: Serializer>(
    held: &BTreeSet<u32>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let bytes: Vec<u8> = held.iter().flat_map(|hash| hash.to_le_bytes()).collect();
    serializer.serialize_str(&STANDARD.encode(bytes))
}

fn read_fingerprints<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeSet<u32>, D::Error> {
    let text = String::deserialize(deserializer)?;
    let bytes = STANDARD.decode(text).map_err(de::Error::custom)?;
    bytes
        .chunks(4)
        .map(|chunk| {
            <[u8; 4]>::try_from(chunk)
                .map(u32::from_le_bytes)
                .map_err(de::Error::custom)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_round_trip() {
        for state in [
            DeltaState {
                email: "s1".into(),
                query: Some("q\"1\\".into()),
                members: None,
                paging: true,
                backfill: Some(Backfill::After {
                    id: "m1".into(),
                    received: Some(123),
                }),
            },
            DeltaState {
                email: "s2".into(),
                query: None,
                members: Members::new(["m1", "m2"], Some(-5)),
                paging: false,
                backfill: Some(Backfill::End),
            },
        ] {
            assert_eq!(DeltaState::decode(&state.encode()), Some(state));
        }
    }

    #[test]
    fn legacy_checkpoints_do_not_claim_a_backfill_boundary() {
        let state = DeltaState::decode("{\"e\":\"s1\",\"q\":\"q1\"}").unwrap();
        assert_eq!(state.backfill, None);
        assert_eq!(state.members, None);
        assert!(!state.paging);
    }

    #[test]
    fn members_never_outgrow_their_bound() {
        let ids: Vec<String> = (0..=Members::MAX).map(|n| format!("mail-{n}")).collect();
        let all = || ids.iter().map(String::as_str);
        assert_eq!(Members::new(all(), None), None);
        let full = Members::new(all().skip(1), Some(1)).unwrap();
        let state = DeltaState {
            email: "s1".into(),
            query: None,
            members: Some(full.clone()),
            paging: false,
            backfill: Some(Backfill::End),
        };
        let text = state.encode();
        assert!(text.len() < 11_000, "{} bytes", text.len());
        assert_eq!(DeltaState::decode(&text), Some(state));

        assert_eq!(full.clone().updated(["mail-0"], []), None);
        assert!(full.updated(["mail-0"], ["mail-1"]).is_some());
    }

    #[test]
    fn mail_older_than_everything_known_is_no_arrival() {
        let state = DeltaState {
            email: "s1".into(),
            query: None,
            members: Members::new(["held"], Some(100)),
            paging: false,
            backfill: Some(Backfill::After {
                id: "x".into(),
                received: Some(200),
            }),
        };
        assert!(!state.came("held", Some(300)));
        assert!(state.came("other", Some(101)));
        assert!(!state.came("other", Some(100)));
        assert!(!state.came("other", None));
    }

    #[test]
    fn foreign_text_is_not_a_state() {
        assert_eq!(DeltaState::decode("12345"), None);
        assert_eq!(DeltaState::decode(""), None);
        assert_eq!(DeltaState::decode("{\"q\":\"x\"}"), None);
    }
}
