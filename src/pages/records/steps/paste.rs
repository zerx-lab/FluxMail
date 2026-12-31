//! Only text the person types or explicitly pastes is inspected. A whole
//! selection is validated before adding any of it to the unsaved checklist.

use super::{Editor, MailTask, TaskStep, Variant, tr, ui};
use nsh_core::prelude::*;

const MAX_BYTES: usize = MailTask::MAX_STEPS * 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Issue {
    Sheet,
    Size,
    Capacity(usize),
    Invalid(usize),
    Duplicate(usize),
}

impl Issue {
    fn message(self) -> String {
        match self {
            Self::Sheet => tr("office.sheet.redirect")(),
            Self::Size => tr("office.paste.large")(),
            Self::Capacity(1) => tr("office.paste.limit_one")(),
            Self::Capacity(count) => nsh_core::t!("office.paste.limit", count = count),
            Self::Invalid(line) => nsh_core::t!("office.paste.invalid", line = line),
            Self::Duplicate(line) => nsh_core::t!("office.paste.repeat", line = line),
        }
    }
}

fn action(cell: &str) -> (&str, bool) {
    let value = cell.trim();
    let value = value
        .strip_prefix(['-', '*', '+', '•'])
        .filter(|tail| tail.is_empty() || tail.starts_with(char::is_whitespace))
        .unwrap_or(value)
        .trim_start();
    for (marker, done) in [("[ ]", false), ("[x]", true), ("[X]", true)] {
        if let Some(title) = value.strip_prefix(marker)
            && (title.is_empty() || title.starts_with(char::is_whitespace))
        {
            return (title.trim_start(), done);
        }
    }
    (value, false)
}

fn parse(input: &str, existing: &[TaskStep]) -> Result<Vec<TaskStep>, Issue> {
    if input.len() > MAX_BYTES {
        return Err(Issue::Size);
    }
    if super::sheet::has_headings(input) {
        return Err(Issue::Sheet);
    }
    let left = MailTask::MAX_STEPS.saturating_sub(existing.len());
    let mut batch = Vec::new();
    for (index, row) in input.lines().enumerate() {
        if row.trim().is_empty() {
            continue;
        }
        if batch.len() >= left {
            return Err(Issue::Capacity(left));
        }
        let line = index + 1;
        let (title, owner) = row.split_once('\t').unwrap_or((row, ""));
        if super::sheet::resembles_date(owner) {
            return Err(Issue::Sheet);
        }
        let (title, done) = action(title);
        let step = TaskStep {
            title: title.to_owned(),
            person: owner.trim().to_owned(),
            done,
            ..Default::default()
        };
        if owner.contains('\t')
            || !step.is_valid()
            || !TaskStep::has_visible_text(&step.title)
            || (!step.person.is_empty() && !TaskStep::has_visible_text(&step.person))
        {
            return Err(Issue::Invalid(line));
        }
        // Never overwrite an existing completion, even if the pasted
        // copy differs only by a checkbox. The person can edit it directly.
        if existing
            .iter()
            .chain(&batch)
            .any(|previous| previous.title == step.title && previous.person == step.person)
        {
            return Err(Issue::Duplicate(line));
        }
        batch.push(step);
    }
    Ok(batch)
}

impl Editor {
    pub(super) fn paste(self, back: impl Fn() + Copy + 'static) -> impl IntoElement {
        let text = self.text;
        let reading = signal(false);
        let empty = signal(false);
        let plan = computed(move || text.with(|raw| self.rows.with(|rows| parse(raw, rows))));
        let paste = move || {
            if reading.get_untracked() || !text.with_untracked(String::is_empty) {
                return;
            }
            reading.set(true);
            spawn(async move {
                let content = clipboard_text().await;
                if reading.try_get() == Some(true) {
                    batch(|| {
                        empty.set(content.trim().is_empty());
                        if !content.trim().is_empty() {
                            text.set(content);
                        }
                        reading.set(false);
                    });
                }
            });
        };
        let add = move || {
            let Ok(mut actions) = plan.get_untracked() else {
                return;
            };
            if !actions.is_empty() {
                batch(|| {
                    self.rows.update(|rows| {
                        self.cursor.set(rows.len());
                        rows.append(&mut actions);
                    });
                    self.removed.set(None);
                    back();
                });
            }
        };
        let input = ui::dialog_body()
            .gap_3()
            .child(ui::note(tr("office.paste.hint")))
            .child(
                ui::button(Variant::Outline, tr("office.paste.read"))
                    .disabled(move || reading.get() || !text.with(String::is_empty))
                    .on_press(paste),
            )
            .child(
                ui::text_field("office.paste.label", text)
                    .multiline()
                    .disabled(move || reading.get())
                    .on_edit(move || empty.set(false)),
            )
            .child(self.sources(reading));
        let result = dynamic(move || {
            if empty.get() {
                return Some(ui::inline_error(tr("office.paste.empty")).into_element());
            }
            match plan.get() {
                Ok(items) if items.is_empty() => None,
                Ok(items) => {
                    let count = items.len();
                    let done = items.iter().filter(|step| step.done).count();
                    Some(
                        ui::note(move || {
                            if count == 1 {
                                nsh_core::t!("office.paste.count_one", done = done)
                            } else {
                                nsh_core::t!("office.paste.count", count = count, done = done)
                            }
                        })
                        .into_element(),
                    )
                }
                Err(error) => Some(ui::inline_error(move || error.message()).into_element()),
            }
        });
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(
                scroll()
                    .test_id("handoff-input")
                    .flex_1()
                    .min_h(px(0.0))
                    .child(input),
            )
            .child(view().px_5().py_2().child(result))
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(ui::button(Variant::Outline, tr("common.cancel")).on_press(back))
                    .child(
                        ui::button(Variant::Primary, tr("office.paste.add"))
                            .disabled(move || {
                                reading.get()
                                    || !plan.with(|v| matches!(v, Ok(items) if !items.is_empty()))
                            })
                            .on_press(add),
                    ),
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_paste_keeps_spreadsheet_columns_and_does_not_guess_from_ordinary_text() {
        let items = parse(
            "  - [X]  初稿 \t  林 \r\n\n* [ ]  核对发票\t小乔\n• -30°C\t\n[x]2027\tKim\n-1",
            &[],
        )
        .unwrap();
        let found = items
            .iter()
            .map(|a| (a.title.as_str(), a.person.as_str(), a.done))
            .collect::<Vec<_>>();
        assert_eq!(
            found,
            [
                ("初稿", "林", true),
                ("核对发票", "小乔", false),
                ("-30°C", "", false),
                ("[x]2027", "Kim", false),
                ("-1", "", false)
            ]
        );
    }

    #[test]
    fn invisible_titles_and_owners_reject_the_batch_without_stripping_real_names() {
        for bad in [
            "\u{200b}\tLee",
            "Book room\t\u{feff}",
            "Review\t\u{200b} \u{2060}",
        ] {
            assert_eq!(
                parse(&format!("Check\t林\n{bad}\nSend"), &[]),
                Err(Issue::Invalid(2))
            );
        }
        let parsed = parse("核对日期\tعلی\u{200c}رضا\nConfirm\t", &[]).unwrap();
        assert_eq!(parsed.first().unwrap().person, "علی\u{200c}رضا");
        assert!(parsed.last().unwrap().person.is_empty());
    }

    #[test]
    fn a_bad_action_or_duplicate_never_silently_shortens_a_pasted_batch() {
        let known = parse("Review\tLee", &[]).unwrap();
        for bad in ["\tLee", "Check\tSam\t10:00", "• [x]", "A\u{202e}B"] {
            assert_eq!(
                parse(&format!("Retain\n\n{bad}"), &known),
                Err(Issue::Invalid(3))
            );
        }
        for list in ["Pay\n[x] Review\tLee", "Pay\n- [x] Pay"] {
            assert_eq!(parse(list, &known), Err(Issue::Duplicate(2)));
        }
        assert_eq!(parse("Review\tLiu", &known).unwrap().len(), 1);
        let batch = (1..=MailTask::MAX_STEPS)
            .map(|i| format!("Action {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            parse(&batch, &known),
            Err(Issue::Capacity(MailTask::MAX_STEPS - 1))
        );
        assert_eq!(parse(&batch, &[]).unwrap().len(), MailTask::MAX_STEPS);
        assert_eq!(parse(&"x".repeat(MAX_BYTES + 1), &[]), Err(Issue::Size));
    }
}
