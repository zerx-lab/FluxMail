//! What a table makes of a merge: which column fills what, and the messages
//! that come of it.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use fluxmail_proto::{Correspondent, MergeRow};

use crate::{
    csv::{Record, Table},
    recipient::recipient_address,
};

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
    pub(super) attachment: Option<usize>,
    // Other explicitly designated attachment columns remain private if
    // the writer switches columns or turns individual attachments off.
    pub(super) personal_columns: BTreeSet<usize>,
    pub(super) private_copies: super::individual::PrivateCopies,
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
        let named = |names: &'static [&'static str]| {
            headers
                .iter()
                .enumerate()
                .filter(move |(_, header)| names.contains(&header.as_str()))
                .map(|(at, _)| at)
        };
        let holds_address = |row: &Record, at: usize| {
            row.cells
                .get(at)
                .is_some_and(|cell| recipient_address(cell).is_some())
        };
        let personal_columns: BTreeSet<_> = named(&[
            "attachment filename",
            "personal attachment",
            "附件文件名",
            "逐人附件",
        ])
        .collect();
        let mut mapping = Self {
            // "Address" may well be a street and "收件人" a name: of the
            // columns named like one, the one with addresses in it.
            address: named(&ADDRESS_HEADERS)
                .find(|at| table.rows.iter().any(|row| holds_address(row, *at)))
                .or_else(|| named(&ADDRESS_HEADERS).next())
                .or_else(|| {
                    let row = table.rows.first()?;
                    (0..headers.len()).find(|at| holds_address(row, *at))
                }),
            name: named(&NAME_HEADERS).next(),
            attachment: personal_columns.first().copied(),
            personal_columns,
            private_copies: Default::default(),
            values: BTreeMap::new(),
        };
        mapping.fit(table, placeholders);
        mapping
    }

    /// Asks for `placeholders` and no others: those already with a column
    /// keep it, the rest take the column of their name.
    pub(super) fn fit(&mut self, table: &Table, placeholders: BTreeSet<String>) {
        self.values = placeholders
            .into_iter()
            .map(|name| {
                let column = self.values.get(&name).copied().flatten().or_else(|| {
                    let wanted = name.to_lowercase();
                    table
                        .headers
                        .iter()
                        .position(|header| header.to_lowercase() == wanted)
                });
                (name, column)
            })
            .collect();
    }

    pub(super) fn complete(&self) -> bool {
        self.address.is_some() && self.values.values().all(Option::is_some)
    }

    pub(super) fn choose_attachment(&mut self, column: Option<usize>) {
        self.personal_columns.extend(column);
        self.attachment = column;
    }
}

/// The messages a table makes, and what is worth knowing before they go.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Plan {
    pub(super) rows: Vec<MergeRow>,
    pub(super) files: super::individual::Review,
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
            // Hold an assignment even if its recipient is malformed. Dropping
            // that row must not make its file uniquely belong to someone else.
            for &column in &mapping.personal_columns {
                plan.files.claim(record.line, cell(Some(column)));
            }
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
            if mapping.attachment.is_some() {
                plan.files
                    .targets
                    .push((record.line, cell(mapping.attachment).to_owned()));
            }
            plan.rows.push(MergeRow {
                personal_file: None,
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
    use crate::csv;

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
    fn the_address_column_is_the_one_that_holds_addresses() {
        for text in [
            "Name,Address,Email\nAda,12 Mill Lane,ada@example.org",
            "Address,收件人,邮箱\n12 Mill Lane,Ada,ada@example.org",
        ] {
            let table = csv::parse(text).unwrap();
            assert_eq!(Mapping::guess(&table, BTreeSet::new()).address, Some(2));
        }
        let table = csv::parse("收件人,邮箱\nAda,ada@example.org").unwrap();
        assert_eq!(Mapping::guess(&table, BTreeSet::new()).address, Some(1));
    }

    #[test]
    fn another_template_keeps_the_columns_chosen_for_shared_placeholders() {
        let table = csv::parse("email,when,ref\nada@example.org,night,A17").unwrap();
        let mut mapping = Mapping::guess(&table, BTreeSet::from(["shift".to_owned()]));
        mapping.values.insert("shift".to_owned(), Some(1));
        mapping.fit(
            &table,
            BTreeSet::from(["order".to_owned(), "ref".to_owned(), "shift".to_owned()]),
        );
        assert_eq!(
            mapping.values,
            BTreeMap::from([
                ("order".to_owned(), None),
                ("ref".to_owned(), Some(2)),
                ("shift".to_owned(), Some(1)),
            ])
        );
        assert!(!mapping.complete());
    }

    #[test]
    fn a_placeholder_without_a_column_blocks_the_merge() {
        let table = csv::parse("email\nada@example.org").unwrap();
        let mapping = Mapping::guess(&table, BTreeSet::from(["shift".to_owned()]));
        assert!(!mapping.complete());
    }
}
