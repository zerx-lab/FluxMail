//! A sheet is always untrusted text. Only explicitly mapped columns can
//! reach an action. Never import status, free-form notes, or alarm times.
use crate::csv;
use fluxmail_proto::{MailTask, TaskStep};
use jiff::tz::TimeZone;
use jiff::{Timestamp, civil::Date};

pub(super) const MAX_BYTES: usize = 512 * 1024;
const MAX_ROWS: usize = 500;
const MAX_COLUMNS: usize = 32;

pub(super) fn parse(text: &str) -> Result<csv::Table, &'static str> {
    if text.len() > MAX_BYTES {
        return Err("office.sheet.large");
    }
    let table = csv::parse_for_mapping(text).map_err(|_| "office.sheet.bad")?;
    if table.rows.len() > MAX_ROWS || table.headers.len() > MAX_COLUMNS {
        return Err("office.sheet.large");
    }
    Ok(table)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Field {
    Action,
    Owner,
    Deadline,
}

impl Field {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Action => "office.action.name",
            Self::Owner => "organizer.team.step_owner",
            Self::Deadline => "office.step_time.due",
        }
    }

    fn infer(text: &str) -> Option<Self> {
        match text.trim().to_lowercase().as_str() {
            "action" | "action item" | "task" | "title" | "行动" | "行动内容" | "行动项"
            | "事项" | "标题" | "任务" => Some(Self::Action),
            "action owner" | "owner" | "assignee" | "负责人" | "行动项负责人" | "责任人" => {
                Some(Self::Owner)
            }
            "due"
            | "due date"
            | "deadline"
            | "截止"
            | "截止日"
            | "截止日期"
            | "截止时间"
            | "行动项截止时间" => Some(Self::Deadline),
            _ => None,
        }
    }
}

pub(crate) fn has_headings(text: &str) -> bool {
    let Some(line) = text.lines().find(|line| !line.trim().is_empty()) else {
        return false;
    };
    let mut cells = line.split(['\t', ',', ';']);
    let field = |cell: &str| Field::infer(cell.trim_matches(['\u{feff}', '"']));
    let first = cells.next().and_then(field);
    let others = cells.collect::<Vec<_>>();
    !others.is_empty()
        && (first == Some(Field::Action) || others.iter().any(|cell| field(cell).is_some()))
}

fn deadline(text: &str, zone: &TimeZone) -> Option<i64> {
    if let Ok(stamp) = text.parse::<Timestamp>() {
        return Some(stamp.as_second());
    }
    if text.len() != 10 {
        return None;
    }
    let date = text.parse::<Date>().ok()?;
    let end = date
        .at(23, 59, 59, 0)
        .to_zoned_datetime(zone.clone())
        .ok()?;
    (end.date() == date).then(|| end.timestamp().as_second())
}

pub(crate) fn resembles_date(text: &str) -> bool {
    let value = text.trim();
    value.parse::<Timestamp>().is_ok()
        || (value.contains(['-', '/', '.'])
            && value.split(['-', '/', '.']).count() == 3
            && value
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, '-' | '/' | '.')))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in super::super) struct Columns {
    pub(super) header: bool,
    action: Option<usize>,
    owner: Option<usize>,
    due: Option<usize>,
}

impl Columns {
    pub(in super::super) fn new(headers: &[String]) -> Self {
        let column = |field| {
            let mut all = headers
                .iter()
                .enumerate()
                .filter(|(_, h)| Field::infer(h) == Some(field))
                .map(|(i, _)| i);
            let first = all.next();
            first.filter(|_| all.next().is_none())
        };
        let header = headers.iter().any(|h| Field::infer(h).is_some());
        Self {
            header,
            action: if header {
                column(Field::Action)
            } else {
                Some(0)
            },
            owner: column(Field::Owner),
            due: column(Field::Deadline),
        }
    }

    pub(super) fn get(&mut self, field: Field) -> &mut Option<usize> {
        match field {
            Field::Action => &mut self.action,
            Field::Owner => &mut self.owner,
            Field::Deadline => &mut self.due,
        }
    }

    pub(super) fn valid(self) -> bool {
        self.action.is_some()
            && self.action != self.owner
            && self.action != self.due
            && (self.owner.is_none() || self.owner != self.due)
    }

    pub(super) fn issue(self, table: &csv::Table) -> Option<&'static str> {
        if !self.header && table.rows.len() >= MAX_ROWS {
            Some("office.sheet.large")
        } else if self.header && table.has_unheaded_data() {
            Some("office.sheet.unnamed")
        } else if !self.valid() || (self.header && table.rows.is_empty()) {
            Some("office.sheet.required")
        } else {
            None
        }
    }

    fn read(self, cells: &[String], zone: &TimeZone) -> Result<TaskStep, &'static str> {
        let cell = |at: Option<usize>| {
            at.and_then(|i| cells.get(i))
                .map_or("", |value| value.trim())
        };
        let date = cell(self.due);
        let step = TaskStep {
            title: cell(self.action).to_owned(),
            person: cell(self.owner).to_owned(),
            due: if date.is_empty() {
                None
            } else {
                Some(deadline(date, zone).ok_or("office.sheet.invalid_date")?)
            },
            ..Default::default()
        };
        if !step.is_valid()
            || !TaskStep::has_visible_text(&step.title)
            || (!step.person.is_empty()
                && (!TaskStep::has_visible_text(&step.person) || resembles_date(&step.person)))
        {
            return Err("office.sheet.invalid");
        }
        Ok(step)
    }

    pub(super) fn rows(
        self,
        table: &csv::Table,
        existing: &[TaskStep],
        zone: &TimeZone,
    ) -> Vec<Row> {
        if self.issue(table).is_some() {
            return Vec::new();
        }
        let mut seen = existing
            .iter()
            .map(key)
            .collect::<std::collections::HashSet<_>>();
        (!self.header)
            .then_some((1, &table.headers))
            .into_iter()
            .chain(table.rows.iter().map(|record| (record.line, &record.cells)))
            .map(|(line, cells)| {
                let mut row = Row {
                    line,
                    title: self
                        .action
                        .and_then(|at| cells.get(at))
                        .map(|value| value.chars().take(TaskStep::MAX_TITLE).collect())
                        .unwrap_or_default(),
                    step: self.read(cells, zone),
                };
                if let Ok(step) = &row.step
                    && !seen.insert(key(step))
                {
                    row.step = Err("office.sheet.duplicate");
                }
                row
            })
            .collect()
    }
}

fn key(step: &TaskStep) -> (String, String) {
    (step.title.to_lowercase(), step.person.to_lowercase())
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Row {
    pub(super) line: usize,
    pub(super) title: String,
    pub(super) step: Result<TaskStep, &'static str>,
}

pub(super) fn chosen(
    rows: &[Row],
    selected: &std::collections::BTreeSet<usize>,
    existing: &[TaskStep],
) -> Option<Vec<TaskStep>> {
    if selected.is_empty() || selected.len() + existing.len() > MailTask::MAX_STEPS {
        return None;
    }
    let mut seen = existing
        .iter()
        .map(key)
        .collect::<std::collections::HashSet<_>>();
    selected
        .iter()
        .map(|&index| {
            let step = rows.get(index)?.step.as_ref().ok()?;
            seen.insert(key(step)).then(|| step.clone())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapped_actions_never_treat_deadlines_as_people_or_overwrite_completed_work() {
        let table = parse("\u{feff}Action,Due date,Source subject\r\n\"Budget, Q2\",2030-01-02,private\r\nContract,2030-01-07T16:45:00+08:00,x\r\nContract,2030-01-06,y\r\nFix,01/12/30,z").unwrap();
        let old = TaskStep {
            title: "Budget, q2".to_owned(),
            done: true,
            ..Default::default()
        };
        let columns = Columns::new(&table.headers);
        let items = columns.rows(&table, std::slice::from_ref(&old), &TimeZone::UTC);
        assert_eq!(items[0].step, Err("office.sheet.duplicate"));
        let valid = items[1].step.as_ref().unwrap();
        assert_eq!(
            valid.due,
            Some(
                "2030-01-07T08:45:00Z"
                    .parse::<Timestamp>()
                    .unwrap()
                    .as_second()
            )
        );
        assert!(valid.person.is_empty() && !valid.done && valid.remind_at.is_none());
        assert_eq!(items[2].step, Err("office.sheet.duplicate"));
        assert_eq!(items[3].step, Err("office.sheet.invalid_date"));
        assert!(chosen(&items, &[1].into(), std::slice::from_ref(valid)).is_none());
        assert_eq!(
            chosen(&items, &[1].into(), &[old]).unwrap(),
            std::slice::from_ref(valid)
        );
    }

    #[test]
    fn mapped_chinese_columns_can_be_reordered_and_headerless_rows_are_kept() {
        let table = parse("负责人\t截止日期\t行动项\n陈\t2030-02-01\t汇总").unwrap();
        let mut map = Columns::new(&table.headers);
        let rows = map.rows(&table, &[], &TimeZone::UTC);
        let row = rows[0].step.as_ref().unwrap();
        assert_eq!(row.person, "陈");
        assert_eq!(row.title, "汇总");
        assert!(row.due.is_some());
        map.owner = map.due;
        assert!(!map.valid());
        let one = parse("Contract\t2030-02-01").unwrap();
        let mut map = Columns::new(&one.headers);
        assert!(!map.header);
        map.owner = Some(1);
        assert_eq!(
            map.rows(&one, &[], &TimeZone::UTC)[0].step,
            Err("office.sheet.invalid")
        );
        map.owner = None;
        map.due = Some(1);
        let items = map.rows(&one, &[], &TimeZone::UTC);
        assert!(items[0].step.is_ok());
        assert!(chosen(&items, &[0].into(), &vec![row.clone(); MailTask::MAX_STEPS]).is_none());
    }

    #[test]
    fn review_probe_headerless_first_deadline_blank() {
        let widths = [",", "\t"].map(|delimiter| {
            let text = "核价,陈,\n签约,李,2030-01-07".replace(',', delimiter);
            parse(&text).map(|table| table.headers.len())
        });
        assert_eq!(
            widths,
            [Ok(3), Ok(3)],
            "CSV and TSV must both preserve the empty first deadline"
        );

        for delimiter in [",", "\t"] {
            let text = "核价,陈,\n签约,李,2030-01-07".replace(',', delimiter);
            let table = parse(&text).unwrap();
            let mut map = Columns::new(&table.headers);
            assert!(!map.header);
            map.owner = Some(1);
            map.due = Some(2);
            let rows = map.rows(&table, &[], &TimeZone::UTC);
            let accepted = chosen(&rows, &[0, 1].into(), &[]).unwrap();
            let [first, second] = accepted.as_slice() else {
                panic!("both actions must be available");
            };
            assert_eq!(
                (first.title.as_str(), first.person.as_str(), first.due),
                ("核价", "陈", None)
            );
            assert_eq!(
                (second.title.as_str(), second.person.as_str()),
                ("签约", "李")
            );
            assert_eq!(
                second.due,
                Some(
                    "2030-01-07T23:59:59Z"
                        .parse::<Timestamp>()
                        .unwrap()
                        .as_second()
                )
            );
            map.header = true;
            assert_eq!(map.issue(&table), Some("office.sheet.unnamed"));
            assert!(map.rows(&table, &[], &TimeZone::UTC).is_empty());
        }
    }

    #[test]
    fn mapping_limits_include_the_first_row_when_it_is_data() {
        let table = parse(&"Meet\n".repeat(MAX_ROWS + 1)).unwrap();
        let mut columns = Columns::new(&table.headers);
        assert_eq!(columns.issue(&table), Some("office.sheet.large"));
        columns.header = true;
        assert_eq!(columns.issue(&table), None);
        assert_eq!(
            parse(&"Meet\n".repeat(MAX_ROWS + 2)),
            Err("office.sheet.large")
        );
        assert_eq!(
            parse(&format!("Meet{}", ",".repeat(MAX_COLUMNS))),
            Err("office.sheet.large")
        );
        let table = parse("Action,Owner,\nBrief,Lee,2030-01-02").unwrap();
        assert_eq!(
            Columns::new(&table.headers).issue(&table),
            Some("office.sheet.unnamed")
        );
    }
}
