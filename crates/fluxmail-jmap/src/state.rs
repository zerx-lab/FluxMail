//! The state string `changes` hands the engine and takes back.
//!
//! JMAP tracks two things per folder. `Email/changes` (RFC 8620 §5.2) lists
//! every email of the account created, updated or destroyed since an email
//! state, keyword and mailbox changes included, but not which folder they
//! concern. `Email/queryChanges` (§5.6) lists what entered or left the
//! query "emails in this folder", but knows nothing of keyword changes.
//! The query is an optimization; email changes alone can track membership.
//! The backfill boundary follows query order, not the displayed Date header.

use serde::{Deserialize, Serialize};

/// Where a folder's synchronization stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DeltaState {
    /// The email state for `Email/changes`.
    #[serde(rename = "e")]
    pub(crate) email: String,
    /// The folder query's state for `Email/queryChanges`; `None` when the
    /// server cannot calculate changes of the query, in which case
    /// `Email/changes` alone carries the delta.
    #[serde(rename = "q", default, skip_serializing_if = "Option::is_none")]
    pub(crate) query: Option<String>,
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
                backfill: Some(Backfill::After {
                    id: "m1".into(),
                    received: Some(123),
                }),
            },
            DeltaState {
                email: "s2".into(),
                query: None,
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
    }

    #[test]
    fn foreign_text_is_not_a_state() {
        assert_eq!(DeltaState::decode("12345"), None);
        assert_eq!(DeltaState::decode(""), None);
        assert_eq!(DeltaState::decode("{\"q\":\"x\"}"), None);
    }
}
