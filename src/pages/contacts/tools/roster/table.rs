//! Read the selected file or clipboard once. Only explicitly mapped fields
//! leave this page. The original line number stays with each review row.

use std::collections::{BTreeMap, HashSet};

use fluxmail_proto::ContactRosterRow as Row;
use nsh_core::prelude::*;

use crate::{
    csv::{self, Table, TableError},
    store::Message,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Issue {
    Clipboard,
    Size,
    Rows(usize),
    Parse(TableError),
    Stale,
}

impl Issue {
    pub(super) fn text(self) -> String {
        match self {
            Self::Clipboard => nsh_core::t!("contacts.team.roster_clipboard_empty"),
            Self::Size => nsh_core::t!(
                "contacts.team.roster_size",
                limit = Row::MAX_BYTES / 1024 / 1024
            ),
            Self::Rows(count) => nsh_core::t!(
                "contacts.team.roster_rows",
                count = count,
                limit = Row::MAX_ROWS
            ),
            Self::Stale => nsh_core::t!("contacts.team.roster_stale"),
            Self::Parse(error) => match error {
                TableError::TooManyCells => {
                    nsh_core::t!("office.table.cells", limit = csv::MAX_CELLS)
                }
                TableError::Encoding => nsh_core::t!("compose.merge.table.encoding"),
                TableError::Empty => nsh_core::t!("compose.merge.table.empty"),
                TableError::NoRows => nsh_core::t!("contacts.team.roster_no_rows"),
                TableError::OpenQuote(line) => {
                    nsh_core::t!("compose.merge.table.open_quote", line = line)
                }
                TableError::ExtraCells(line) => {
                    nsh_core::t!("compose.merge.table.extra_cells", line = line)
                }
            },
        }
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct Sheet {
    pub name: Option<String>,
    pub table: Table,
}

fn parse(text: &str, name: Option<String>) -> Result<Sheet, Issue> {
    let table = csv::parse(text).map_err(Issue::Parse)?;
    if table.rows.len() > Row::MAX_ROWS {
        return Err(Issue::Rows(table.rows.len()));
    }
    Ok(Sheet { name, table })
}

pub(super) type Loaded = Result<Option<Result<Sheet, Issue>>, Message>;

pub(super) async fn paste() -> Loaded {
    let text = clipboard_text().await;
    if text.is_empty() {
        return Ok(Some(Err(Issue::Clipboard)));
    }
    if text.len() > Row::MAX_BYTES {
        return Ok(Some(Err(Issue::Size)));
    }
    #[cfg(not(target_arch = "wasm32"))]
    let table = nsh_core::element::blocking(move || parse(&text, None))
        .await
        .map_err(|error| Message::Internal(error.to_string()))?;
    #[cfg(target_arch = "wasm32")]
    let table = parse(&text, None);
    Ok(Some(table))
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) async fn choose() -> Loaded {
    use crate::picked_file::PickedFile;
    use nsh_core::file_dialog::FileFilter;

    let picked = file_dialog()
        .title(nsh_core::t!("contacts.team.roster_title"))
        .filter(FileFilter::new(
            nsh_core::t!("contacts.team.roster_format"),
            ["csv", "tsv", "txt"],
        ))
        .open_file()
        .await
        .map_err(Message::Unavailable)?;
    let Some(path) = picked else { return Ok(None) };
    PickedFile::new(path)
        .read(|path| {
            use std::io::Read;
            let failed = |error: std::io::Error| Message::Unavailable(error.to_string());
            let metadata = std::fs::metadata(path).map_err(failed)?;
            if !metadata.is_file() {
                return Err(Message::Label("contacts.team.roster_file_only"));
            }
            let limit = u64::try_from(Row::MAX_BYTES).unwrap_or(u64::MAX);
            if metadata.len() > limit {
                return Ok(Some(Err(Issue::Size)));
            }
            let mut bytes = Vec::new();
            std::fs::File::open(path)
                .map_err(failed)?
                .take(limit.saturating_add(1))
                .read_to_end(&mut bytes)
                .map_err(failed)?;
            if bytes.len() > Row::MAX_BYTES {
                return Ok(Some(Err(Issue::Size)));
            }
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
            Ok(Some(
                csv::decode(bytes)
                    .map_err(Issue::Parse)
                    .and_then(|text| parse(&text, name)),
            ))
        })
        .await?
}

#[cfg(target_arch = "wasm32")]
pub(super) async fn choose() -> Loaded {
    Err(Message::Label("contacts.tools.picker_unavailable"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum Field {
    Address,
    Name,
    Organization,
    Department,
    Title,
}

impl Field {
    pub const ALL: [Self; 5] = [
        Self::Address,
        Self::Name,
        Self::Organization,
        Self::Department,
        Self::Title,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Address => "contacts.team.roster_email",
            Self::Name => "contacts.team.roster_name",
            Self::Organization => "contacts.team.roster_org",
            Self::Department => "contacts.team.department",
            Self::Title => "contacts.team.roster_job",
        }
    }

    fn from_header(header: &str) -> Option<Self> {
        let mut key = header.trim().to_lowercase();
        key.retain(|c| !matches!(c, ' ' | '-' | '_' | '.' | '(' | ')'));
        Some(match key.as_str() {
            "email" | "emailaddress" | "workemail" | "workemailaddress" | "mail" | "邮箱"
            | "工作邮箱" | "电子邮件" | "电子邮箱" | "邮箱地址" | "邮件地址" | "企业邮箱" => {
                Self::Address
            }
            "name" | "fullname" | "displayname" | "employeename" | "姓名" | "联系人姓名"
            | "员工姓名" => Self::Name,
            "company" | "companyname" | "org" | "organization" | "organisation" | "公司"
            | "单位" | "组织" | "公司名称" | "组织名称" => Self::Organization,
            "department" | "departmentname" | "division" | "dept" | "部门" | "部门名称"
            | "所属部门" | "科室" => Self::Department,
            "title" | "jobtitle" | "position" | "role" | "职位" | "职务" | "岗位" | "职称" => {
                Self::Title
            }
            _ => return None,
        })
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Mapping(BTreeMap<Field, usize>);

impl Mapping {
    pub fn guess(table: &Table) -> Self {
        let mut mapping = Self::default();
        let mut seen = HashSet::new();
        for (index, name) in table.headers.iter().enumerate() {
            let Some(field) = Field::from_header(name) else {
                continue;
            };
            if seen.insert(field) {
                mapping.set(field, Some(index));
            } else {
                // Two possible work addresses need a choice. Never guess
                // the first one or silently use the last duplicate header.
                mapping.set(field, None);
            }
        }
        mapping
    }

    pub fn set(&mut self, field: Field, column: Option<usize>) {
        if let Some(index) = column {
            self.0.insert(field, index);
        } else {
            self.0.remove(&field);
        }
    }

    pub fn get(&self, field: Field) -> Option<usize> {
        self.0.get(&field).copied()
    }

    pub fn repeated(&self) -> bool {
        let mut used = HashSet::new();
        self.0.values().any(|column| !used.insert(column))
    }

    pub fn ready(&self) -> bool {
        self.get(Field::Address).is_some() && !self.repeated()
    }

    pub fn rows(&self, table: &Table) -> Option<Vec<Row>> {
        if !self.ready() || self.0.values().any(|index| *index >= table.headers.len()) {
            return None;
        }
        Some(
            table
                .rows
                .iter()
                .map(|record| {
                    let field = |name| {
                        self.get(name)
                            .and_then(|index| record.cells.get(index))
                            .map(|value| value.trim().to_owned())
                            .unwrap_or_default()
                    };
                    Row {
                        name: field(Field::Name),
                        address: field(Field::Address),
                        organization: field(Field::Organization),
                        department: field(Field::Department),
                        title: field(Field::Title),
                    }
                })
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roster_mapping_shares_csv_quoting_and_preserves_line_numbers_but_omits_private_columns() {
        let input = "\u{feff}姓名,工作邮箱,公司,部门,职位,薪资\r\n林,lin@example.org,A,\"研究, 开发\",主管,\"private\npay\"\r\nB,b@example.org";
        let sheet = parse(input, None).unwrap();
        let map = Mapping::guess(&sheet.table);
        let rows = map.rows(&sheet.table).unwrap();
        let first = rows.first().unwrap();
        assert_eq!(first.name, "林");
        assert_eq!(first.department, "研究, 开发");
        assert_eq!(first.organization, "A");
        assert_eq!(first.title, "主管");
        assert_eq!(sheet.table.rows.last().unwrap().line, 4);
        assert!(!serde_json::to_string(&rows).unwrap().contains("private"));
    }

    #[test]
    fn roster_mapping_requires_disambiguating_headers_and_prevents_column_reuse() {
        let sheet = parse(
            "Email\tWork email\tFull Name\nx@example.org\ty@example.org\tLin",
            None,
        )
        .unwrap();
        let mut map = Mapping::guess(&sheet.table);
        assert!(!map.ready());
        map.set(Field::Address, Some(2));
        assert!(map.repeated());
        assert!(map.rows(&sheet.table).is_none());
        map.set(Field::Address, Some(1));
        assert_eq!(
            map.rows(&sheet.table).unwrap().first().unwrap().address,
            "y@example.org"
        );
        let over = format!("email\n{}", "a@example.org\n".repeat(Row::MAX_ROWS + 1));
        assert!(matches!(parse(&over, None), Err(Issue::Rows(_))));
    }
}
