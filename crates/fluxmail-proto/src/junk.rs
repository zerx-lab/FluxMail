use serde::{Deserialize, Serialize};

use crate::AccountId;

/// An account's local junk filter: a Bayesian classifier that learns from
/// the messages the person marks ([`Command::MarkJunk`](crate::Command::MarkJunk))
/// and, once switched on, moves mail it recognizes as junk out of the inbox
/// as it arrives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JunkFilter {
    pub account: AccountId,
    /// Whether the filter acts on arriving mail; off until
    /// [`Command::SetJunkFilter`](crate::Command::SetJunkFilter) switches it
    /// on. It learns from marked messages whether it is on or not.
    pub enabled: bool,
    /// How many messages it has learned as junk.
    pub junk_trained: u32,
    /// How many messages it has learned as not junk.
    pub ham_trained: u32,
    /// How many messages of each kind it must have learned before it acts:
    /// judging mail from less would be guessing.
    pub required: u32,
}

impl JunkFilter {
    /// Whether it has learned enough of both kinds to act on arriving mail.
    pub fn ready(&self) -> bool {
        self.junk_trained >= self.required && self.ham_trained >= self.required
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter(junk_trained: u32, ham_trained: u32) -> JunkFilter {
        JunkFilter {
            account: AccountId::new(1),
            enabled: true,
            junk_trained,
            ham_trained,
            required: 20,
        }
    }

    #[test]
    fn it_acts_only_once_both_kinds_were_learned_enough() {
        assert!(!filter(0, 0).ready());
        assert!(!filter(500, 19).ready());
        assert!(!filter(19, 500).ready());
        assert!(filter(20, 20).ready());
    }
}
