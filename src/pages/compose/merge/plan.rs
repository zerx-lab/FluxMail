//! What a table makes of a merge: which column fills what, and the messages
//! that come of it.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use fluxmail_proto::{Correspondent, MergeRow};

use crate::{pages::compose::csv::Table, recipient::recipient_address};

/// Column names that hold the address, lowercase.
const ADDRESS_HEADERS: [&str; 9] = [
    "email",
    "e-mail",
    "mail",
    "address",
    "email address",
    "邮箱",
    "电子邮件",
    "邮件地址",
    "收件人",
];
const NAME_HEADERS: [&str; 5] = ["name", "full name", "姓名", "名字", "称呼"];

/// Which column fills what, by its place in the table.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Mapping {
    pub(super) address: Option<usize>,
    pub(super) name: Option<usize>,
    /// Every placeholder of the template, `None` until it has a column.
    pub(super) values: BTreeMap<String, Option<usize>>,
}

impl Mapping {
    pub(super) fn guess(table: &Table, placeholders: BTreeSet<String>) -> Self {
        let headers: Vec<String> = table
            .headers
            .iter()
            .map(|header| header.to_lowercase())
            .collect();
        let named = |names: &[&str]| {
            headers
                .iter()
                .position(|header| names.contains(&header.as_str()))
        };
        Self {
            address: named(&ADDRESS_HEADERS).or_else(|| {
                (0..headers.len()).find(|at| {
                    table.rows.first().is_some_and(|row| {
                        row.cells
                            .get(*at)
                            .is_some_and(|cell| recipient_address(cell).is_some())
                    })
                })
            }),
            name: named(&NAME_HEADERS),
            values: placeholders
                .into_iter()
                .map(|name| {
                    let wanted = name.to_lowercase();
                    let column = headers.iter().position(|header| *header == wanted);
                    (name, column)
                })
                .collect(),
        }
    }

    pub(super) fn complete(&self) -> bool {
        self.address.is_some() && self.values.values().all(Option::is_some)
    }
}

/// The messages a table makes, and what is worth knowing before they go.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Plan {
    pub(super) rows: Vec<MergeRow>,
    /// The lines left out because their address is none.
    pub(super) unusable: Vec<usize>,
    /// The lines whose address an earlier line has already.
    pub(super) repeated: Vec<usize>,
    /// The lines that leave a placeholder empty.
    pub(super) blank: Vec<usize>,
}

impl Plan {
    pub(super) fn new(table: &Table, mapping: &Mapping) -> Self {
        let mut plan = Self::default();
        let mut seen = HashSet::new();
        for record in &table.rows {
            let cell = |column: Option<usize>| {
                column
                    .and_then(|at| record.cells.get(at))
                    .map(|cell| cell.trim())
                    .unwrap_or_default()
            };
            let Some(address) = recipient_address(cell(mapping.address)) else {
                plan.unusable.push(record.line);
                continue;
            };
            let address = address.as_str().to_owned();
            if !seen.insert(address.to_lowercase()) {
                plan.repeated.push(record.line);
            }
            let values: BTreeMap<String, String> = mapping
                .values
                .iter()
                .map(|(name, column)| (name.clone(), cell(*column).to_owned()))
                .collect();
            if values.values().any(String::is_empty) {
                plan.blank.push(record.line);
            }
            let name = cell(mapping.name);
            plan.rows.push(MergeRow {
                to: Correspondent {
                    name: (!name.is_empty()).then(|| name.to_owned()),
                    address,
                },
                values,
            });
        }
        plan
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::compose::csv;

    #[test]
    fn rows_without_an_address_are_left_out_and_named_by_line() {
        let table = csv::parse(
            "Name,Email,Shift\nAda,ada@example.org,Night\nNobody,not an address,Day\nAda,ADA@example.org,\n",
        )
        .unwrap();
        let mapping = Mapping::guess(&table, BTreeSet::from(["shift".to_owned()]));
        assert_eq!(mapping.address, Some(1));
        assert_eq!(mapping.name, Some(0));
        assert!(mapping.complete());
        let plan = Plan::new(&table, &mapping);
        assert_eq!(plan.rows.len(), 2);
        assert_eq!(plan.rows[0].values["shift"], "Night");
        assert_eq!(plan.unusable, [3]);
        assert_eq!(plan.repeated, [4]);
        assert_eq!(plan.blank, [4]);
    }

    #[test]
    fn a_placeholder_without_a_column_blocks_the_merge() {
        let table = csv::parse("email\nada@example.org").unwrap();
        let mapping = Mapping::guess(&table, BTreeSet::from(["shift".to_owned()]));
        assert!(!mapping.complete());
    }
}
