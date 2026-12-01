use serde::{Deserialize, Serialize};

use crate::{Account, AccountId, NewAccount};

/// A read. The engine answers each with exactly one [`Response`] variant:
/// the one named like the query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Query {
    /// Every account, in the order they were added.
    Accounts,
}

/// The answer to a [`Query`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Response {
    Accounts(Vec<Account>),
}

/// A change request. Accepting it returns nothing; its effect arrives as
/// [`Event`]s, to every subscriber, the sender included.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Command {
    AddAccount(NewAccount),
    RemoveAccount { id: AccountId },
}

/// A change to the engine's state, in the order the engine applied it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Event {
    AccountAdded(Account),
    AccountRemoved { id: AccountId },
}

#[cfg(test)]
mod tests {
    use serde::de::DeserializeOwned;

    use super::*;
    use crate::EmailAddress;

    fn round_trip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(value: &T) {
        let json = serde_json::to_string(value).unwrap();
        let back: T = serde_json::from_str(&json).unwrap();
        assert_eq!(&back, value, "through {json}");
    }

    fn account() -> Account {
        Account {
            id: AccountId::new(7),
            display_name: "Ada".to_owned(),
            address: EmailAddress::parse("ada@example.com").unwrap(),
        }
    }

    #[test]
    fn every_message_survives_json() {
        round_trip(&Query::Accounts);
        round_trip(&Response::Accounts(vec![account()]));
        round_trip(&Command::AddAccount(NewAccount {
            display_name: "Ada".to_owned(),
            address: EmailAddress::parse("ada@example.com").unwrap(),
        }));
        round_trip(&Command::RemoveAccount {
            id: AccountId::new(7),
        });
        round_trip(&Event::AccountAdded(account()));
        round_trip(&Event::AccountRemoved {
            id: AccountId::new(7),
        });
    }

    #[test]
    fn wire_format_is_adjacently_tagged() {
        let json = serde_json::to_value(Command::RemoveAccount {
            id: AccountId::new(7),
        })
        .unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "type": "remove_account", "data": { "id": 7 } })
        );
    }
}
