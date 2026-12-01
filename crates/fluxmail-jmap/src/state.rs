//! The state string `changes` hands the engine and takes back.
//!
//! JMAP tracks two things per folder. `Email/changes` (RFC 8620 §5.2) lists
//! every email of the account created, updated or destroyed since an email
//! state, keyword and mailbox changes included, but not which folder they
//! concern. `Email/queryChanges` (§5.6) lists what entered or left the
//! query "emails in this folder", but knows nothing of keyword changes.
//! Together they are exact and cheap, so the state holds both.

use serde::{Deserialize, Serialize};

/// Where a folder's synchronization stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DeltaState {
    /// The email state for `Email/changes`.
    #[serde(rename = "e")]
    pub(crate) email: String,
    /// The folder query's state for `Email/queryChanges`; `None` when the
    /// server cannot calculate changes of the query (`canCalculateChanges`
    /// is false), in which case `Email/changes` alone carries the delta.
    #[serde(rename = "q", default, skip_serializing_if = "Option::is_none")]
    pub(crate) query: Option<String>,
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
            },
            DeltaState {
                email: "s2".into(),
                query: None,
            },
        ] {
            assert_eq!(DeltaState::decode(&state.encode()), Some(state));
        }
    }

    #[test]
    fn foreign_text_is_not_a_state() {
        assert_eq!(DeltaState::decode("12345"), None);
        assert_eq!(DeltaState::decode(""), None);
        assert_eq!(DeltaState::decode("{\"q\":\"x\"}"), None);
    }
}
