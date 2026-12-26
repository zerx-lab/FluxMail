//! Addresses that mailing software makes up. The address book collects the
//! people mail is exchanged with, and has to tell these from addresses that
//! people have.
//!
//! The rules read the local part alone and name no provider: bulk mailers
//! share these shapes, while their domains change with every customer.

use crate::category::is_automated_address;

/// How many letters and digits the mixed words of an address need in total
/// to be a random identifier, and how often they have to change between the
/// two. Names, dates and versions keep their digits together; an identifier
/// scatters them.
const IDENTIFIER: (usize, usize) = (20, 4);
/// The same for an automated sender, who is no person to begin with.
const AUTOMATED_IDENTIFIER: (usize, usize) = (12, 3);
/// An address with more digits is a chain of counters and timestamps. Two
/// phone numbers, or an account number tagged with one, stay within it.
const MOST_DIGITS: usize = 30;

/// What gives a generated address away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratedAddress {
    /// Mail to it is a command to mailing software: it leaves a list, or it
    /// carries the address of the recipient it was made for
    /// (`token-ada=example.com@lists.example`).
    Command,
    /// It holds a random identifier. Most are good for a single message
    /// (`reply+token@example.com`), but a task list or a board also gives
    /// its owner such an address to write to again and again.
    Random,
}

impl GeneratedAddress {
    /// What kind of generated address `address` is; `None` for one that a
    /// person or a team may have.
    pub fn of(address: &str) -> Option<Self> {
        let address = address.trim().to_ascii_lowercase();
        let (local, _) = address.rsplit_once('@')?;
        if leaves_list(local) || names_recipient(local) {
            Some(Self::Command)
        } else if holds_identifier(local, is_automated_address(&address)) {
            Some(Self::Random)
        } else {
            None
        }
    }
}

fn words(local: &str) -> impl Iterator<Item = &str> {
    local.split(|c: char| !c.is_ascii_alphanumeric())
}

fn leaves_list(local: &str) -> bool {
    local.contains("unsubscribe") || words(local).any(|word| word == "unsub")
}

/// Whether `local` spells an address of its own, with `=` for the `@`.
fn names_recipient(local: &str) -> bool {
    local.split('=').skip(1).any(is_domain)
}

fn is_domain(text: &str) -> bool {
    let Some((_, top)) = text.rsplit_once('.') else {
        return false;
    };
    top.starts_with(char::is_alphabetic)
        && text.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_alphanumeric() || c == '-')
        })
}

fn holds_identifier(local: &str, automated: bool) -> bool {
    let (mut length, mut changes) = (0, 0);
    for word in words(local) {
        let here = word
            .as_bytes()
            .windows(2)
            .filter(|pair| {
                pair.first().map(u8::is_ascii_digit) != pair.last().map(u8::is_ascii_digit)
            })
            .count();
        if here > 0 {
            length += word.len();
            changes += here;
        }
    }
    let (least_length, least_changes) = if automated {
        AUTOMATED_IDENTIFIER
    } else {
        IDENTIFIER
    };
    (length >= least_length && changes >= least_changes)
        || local.bytes().filter(u8::is_ascii_digit).count() > MOST_DIGITS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_people_and_teams_have_are_not_generated() {
        for address in [
            "ada@example.com",
            "Ada.Lovelace-King@example.com",
            "christopherwellington1985@example.com",
            "ada100lovelace2003@example.com",
            "l33tc0d3r@example.com",
            "12025550143123@example.com",
            "113246527+245678000000@example.com",
            "ada+newsletter2024@example.com",
            "ops-prod-us-east-1-team3@example.com",
            "mg-2024-q1-report-v2@example.com",
            "bounce.house.rentals@example.com",
            "hr-leave@example.com",
            "/G=Ada/S=King/O=example/C=gb/@gateway.example",
            "ada=king@example.com",
            "\u{5f20}\u{4e09}@example.cn",
            // Senders nobody answers, but always the same ones.
            "no-reply@example.com",
            "no-reply-2024-q1@example.com",
            "notifications@example.com",
            "receipts+acct_1PkqddHJwhyvID2c@example.com",
            // Not addresses.
            "",
            "unsubscribe",
        ] {
            assert_eq!(GeneratedAddress::of(address), None, "{address}");
        }
    }

    #[test]
    fn addresses_that_command_mailing_software_are_told_by_shape() {
        for address in [
            "1axcpq7nnr5bmlac4594-ada.king=example.com@4516m.lists.example",
            "bounces+1234-ab12-ada=mail.example.co.uk@em.lists.example",
            "news-return-12-ada=example.com@lists.example",
            " Ada=Example.COM@lists.example ",
            "unsubscribe@example.com",
            "List-Unsubscribe@example.com",
            "team+managers+unsubscribe@groups.example",
            "UNSUB+AUVXJ5I2WFV2KCRXYCJC@reply.example",
        ] {
            assert_eq!(
                GeneratedAddress::of(address),
                Some(GeneratedAddress::Command),
                "{address}"
            );
        }
    }

    #[test]
    fn addresses_with_a_random_identifier_are_told_by_their_digits() {
        for address in [
            "32.MRTVGULVM5ZUIQKLGZXGOZ2HORYDISKCIFNF64DBGZKHCZ3YPBUF=@lists.example",
            "reply+550e8400-e29b-41d4-a716-446655440000@example.com",
            "d41d8cd98f00b204e9800998ecf8427e@example.com",
            "0_813544_1795741420785_128719_12367_3752.sc-10_43_4_74-inbound0@mail.example",
            "no-reply-MyJu-0hnSTstv9hmBZEs8w@example.com",
            "no-reply-1WvzPklMBWFc8jRLKSqyeA@example.com",
        ] {
            assert_eq!(
                GeneratedAddress::of(address),
                Some(GeneratedAddress::Random),
                "{address}"
            );
        }
    }
}
