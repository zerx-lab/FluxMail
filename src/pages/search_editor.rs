//! The same local criteria can be run immediately or saved as a smart folder.

use fluxmail_proto::{AccountId, SavedSearchId, Search, SearchCriteria, SearchScope};
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use nsh_core::prelude::*;
use std::rc::Rc;

use crate::{
    i18n::tr,
    store::{Message, Store},
    ui::{self, Variant},
};

pub(super) enum Editor {
    Create,
    Edit(SavedSearchId),
    Find {
        initial: Rc<Search>,
        apply: Rc<dyn Fn(Search)>,
    },
}

/// What the account field of the smart folder editor stands for: a scope the
/// editor cannot show is kept as it was until the person picks another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AccountScope {
    Keep,
    All,
    Account(AccountId),
}

impl AccountScope {
    fn scope(self, initial: SearchScope) -> SearchScope {
        match self {
            Self::Keep => initial,
            Self::All => SearchScope::All,
            Self::Account(id) => SearchScope::Account(id),
        }
    }
}

pub(super) fn dialog(
    store: Store,
    mode: Editor,
    dismiss: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    ui::defer_form_sync();
    let (current, editing, initial, apply) = match mode {
        Editor::Create => (None, None, None, None),
        Editor::Edit(id) => (store.saved_search(id), Some(id), None, None),
        Editor::Find { initial, apply } => {
            (None, None, Some(initial.as_ref().clone()), Some(apply))
        }
    };
    let finding = apply.is_some();
    let base = initial.or_else(|| current.as_ref().map(|saved| saved.search.clone()));
    let criteria = base
        .as_ref()
        .map(|search| search.criteria.clone())
        .unwrap_or_default();
    let initial_scope = base
        .as_ref()
        .map(|search| search.scope)
        .unwrap_or(SearchScope::All);
    let name = signal(
        current
            .as_ref()
            .map(|saved| saved.name.clone())
            .unwrap_or_default(),
    );
    let text = signal(criteria.text.clone().unwrap_or_default());
    let from = signal(criteria.from.clone().unwrap_or_default());
    let to = signal(criteria.to.clone().unwrap_or_default());
    let subject = signal(criteria.subject.clone().unwrap_or_default());
    let body = signal(criteria.body.clone().unwrap_or_default());
    let filename = signal(criteria.attachment_name.clone().unwrap_or_default());
    let media = signal(criteria.attachment_type.clone().unwrap_or_default());
    let keyword = signal(criteria.keyword.clone().unwrap_or_default());
    let zone = ui::local_zone();
    let first = date_label(criteria.since, false, &zone);
    let last = date_label(criteria.before, true, &zone);
    let since = signal(first.clone());
    let through = signal(last.clone());
    let unread = signal(criteria.unread);
    let starred = signal(criteria.flagged);
    let attachments = signal(criteria.has_attachments);
    let tag = signal(criteria.tag);
    let account = signal(match initial_scope {
        SearchScope::Account(id) => AccountScope::Account(id),
        SearchScope::All => AccountScope::All,
        SearchScope::Mailbox(_) | SearchScope::Role(_) => AccountScope::Keep,
    });
    let busy = signal(false);
    let issue = signal(None::<Message>);
    let owner = Owner::current();
    let (title, action) = if finding {
        ("mail.advanced.title", "mail.advanced.search")
    } else if editing.is_some() {
        ("mail.smart.edit_title", "mail.smart.save")
    } else {
        ("mail.smart.new_title", "mail.smart.create")
    };
    if let Some(id) = editing {
        effect(move || {
            if store.saved_search(id).is_none() {
                dismiss();
            }
        });
    }
    let close = move || {
        if !busy.get_untracked() {
            dismiss();
        }
    };
    let save = Rc::new(move || {
        if busy.get_untracked() {
            return;
        }
        let trimmed = name.get_untracked().trim().to_owned();
        if !finding && trimmed.is_empty() {
            return;
        }
        let existing = base
            .as_ref()
            .map(|search| search.criteria.clone())
            .unwrap_or_default();
        let edit_text = |value: String, original: &Option<String>| {
            if original.as_deref() == Some(value.as_str()) {
                original.clone()
            } else {
                non_empty(value)
            }
        };
        let dates = range(
            (&since.get_untracked(), &through.get_untracked()),
            (&first, &last),
            &existing,
            &zone,
        );
        let (start, end) = match dates {
            Ok(dates) => dates,
            Err(reason) => {
                issue.set(Some(Message::Label(reason)));
                return;
            }
        };
        if attachments.get_untracked() == Some(false)
            && (!filename.get_untracked().trim().is_empty()
                || !media.get_untracked().trim().is_empty())
        {
            issue.set(Some(Message::Label("mail.advanced.conflict")));
            return;
        }
        let selected_tag = tag.get_untracked().filter(|id| store.tag(*id).is_some());
        let criteria = SearchCriteria {
            text: edit_text(text.get_untracked(), &existing.text),
            from: edit_text(from.get_untracked(), &existing.from),
            to: edit_text(to.get_untracked(), &existing.to),
            subject: edit_text(subject.get_untracked(), &existing.subject),
            body: edit_text(body.get_untracked(), &existing.body),
            attachment_name: edit_text(filename.get_untracked(), &existing.attachment_name),
            attachment_type: edit_text(media.get_untracked(), &existing.attachment_type),
            keyword: edit_text(keyword.get_untracked(), &existing.keyword),
            since: start,
            before: end,
            unread: unread.get_untracked(),
            flagged: starred.get_untracked(),
            has_attachments: attachments.get_untracked(),
            tag: selected_tag,
            ..existing.clone()
        };
        let scope = account.get_untracked().scope(initial_scope);
        let search = Search {
            scope,
            criteria,
            remote: base.as_ref().is_some_and(|search| search.remote),
            limit: base.as_ref().map_or(50, |search| search.limit),
            cursor: None,
        };
        let apply = apply.clone();
        if trimmed.is_empty()
            && let Some(apply) = apply
        {
            batch(|| {
                apply(search);
                dismiss();
            });
            return;
        }
        batch(|| {
            busy.set(true);
            issue.set(None);
        });
        store.run_operation(async move {
            let result = match editing {
                Some(id) => store.update_saved_search(id, trimmed, search.clone()).await,
                None => store.add_saved_search(trimmed, search.clone()).await,
            };
            if owner.is_live() {
                batch(|| {
                    busy.try_set(false);
                    match result {
                        Ok(()) => {
                            if let Some(apply) = apply {
                                apply(search);
                            }
                            dismiss();
                        }
                        Err(error) => {
                            issue.try_set(Some(error));
                        }
                    }
                });
            } else if let Err(error) = result {
                store.report("notifications.smart_folder", error);
            }
        });
    });
    let submit_field = {
        let save = Rc::clone(&save);
        move || save()
    };
    let submit_button = {
        let save = Rc::clone(&save);
        move || save()
    };
    let tag_label = move || {
        let picked = match tag.get() {
            None => nsh_core::t!("mail.smart.any_tag"),
            Some(id) => store
                .tag(id)
                .map_or_else(|| nsh_core::t!("mail.smart.missing_tag"), |tag| tag.name),
        };
        SharedString::from(picked)
    };
    let tag_menu = ui::menu(
        ui::dropdown_field_trigger(tag_label, tr("mail.smart.tag"), move || !busy.get()),
        false,
    )
    .child(
        ui::check_menu_item(
            tr("mail.smart.any_tag"),
            move || tag.get().is_none(),
            move || tag.set(None),
        )
        .disabled(busy),
    )
    .children(store.tags().into_iter().map(move |option| {
        let id = option.id;
        let label = option.name;
        ui::check_menu_item(
            move || label.clone(),
            move || tag.get() == Some(id),
            move || tag.set(Some(id)),
        )
        .disabled(busy)
    }));
    let account_label = move || {
        let picked = match account.get() {
            AccountScope::Keep => nsh_core::t!("mail.smart.keep_scope"),
            AccountScope::All => nsh_core::t!("mail.all_accounts"),
            AccountScope::Account(id) => store
                .accounts()
                .into_iter()
                .find(|account| account.id == id)
                .map_or_else(
                    || nsh_core::t!("mail.all_accounts"),
                    |account| account.label().to_owned(),
                ),
        };
        SharedString::from(picked)
    };
    let account_menu = ui::menu(
        ui::dropdown_field_trigger(account_label, tr("mail.smart.account"), move || !busy.get()),
        false,
    )
    .child(
        ui::check_menu_item(
            tr("mail.all_accounts"),
            move || account.get() == AccountScope::All,
            move || account.set(AccountScope::All),
        )
        .disabled(busy),
    )
    .children(store.accounts().into_iter().map(move |option| {
        let id = option.id;
        let label = option.label().to_owned();
        ui::check_menu_item(
            move || label.clone(),
            move || account.get() == AccountScope::Account(id),
            move || account.set(AccountScope::Account(id)),
        )
        .disabled(busy)
    }));
    let counts = coverage_text(store, move || Some(account.get().scope(initial_scope)));
    let disabled_busy = move || busy.get();
    let content = view()
        .style_when(ui::is_compact, |s| s.flex_1())
        .min_h(px(0.0))
        .child(ui::dialog_header_with_disabled_close(
            tr(title),
            move || busy.get(),
            close,
        ))
        .child(
            scroll()
                .style_when(ui::is_compact, |s| s.flex_1().min_h(px(0.0)))
                .style_when(|| !ui::is_compact(), |s| s.max_h(px(510.0)))
                .child(
                    ui::dialog_body()
                        .gap_3()
                        .child((!finding).then(|| {
                            ui::text_field("mail.smart.name", name)
                                .auto_focus()
                                .disabled(disabled_busy)
                                .on_edit(move || issue.set(None))
                                .on_submit(submit_field)
                        }))
                        .child(finding.then(|| ui::caption(tr("mail.advanced.local"))))
                        .child({
                            let field = ui::text_field("mail.smart.text", text)
                                .optional()
                                .disabled(disabled_busy)
                                .on_edit(move || issue.set(None));
                            if finding { field.auto_focus() } else { field }
                        })
                        .child(
                            view()
                                .flex_row()
                                .gap_3()
                                .child(
                                    view().flex_1().min_w(px(0.0)).child(
                                        ui::text_field("mail.smart.from", from)
                                            .code()
                                            .optional()
                                            .disabled(disabled_busy)
                                            .on_edit(move || issue.set(None)),
                                    ),
                                )
                                .child(
                                    view().flex_1().min_w(px(0.0)).child(
                                        ui::text_field("mail.smart.to", to)
                                            .code()
                                            .optional()
                                            .disabled(disabled_busy)
                                            .on_edit(move || issue.set(None)),
                                    ),
                                ),
                        )
                        .child(
                            ui::text_field("mail.smart.subject", subject)
                                .optional()
                                .disabled(disabled_busy)
                                .on_edit(move || issue.set(None)),
                        )
                        .child(
                            view()
                                .gap_1p5()
                                .child(ui::caption(tr("mail.smart.tag")))
                                .child(tag_menu),
                        )
                        .child(
                            view()
                                .gap_1p5()
                                .child(ui::caption(tr("mail.smart.account")))
                                .child(account_menu)
                                .child(ui::note(counts)),
                        )
                        .child(
                            ui::text_field("mail.advanced.body", body)
                                .optional()
                                .disabled(disabled_busy),
                        )
                        .child(pair(
                            ("mail.advanced.since", since),
                            ("mail.advanced.through", through),
                            busy,
                        ))
                        .child(ui::caption(tr("mail.advanced.days")))
                        .child(choice(
                            "mail.advanced.read",
                            unread,
                            ["mail.advanced.unread", "mail.advanced.seen"],
                            busy,
                        ))
                        .child(choice(
                            "mail.advanced.star",
                            starred,
                            ["mail.advanced.starred", "mail.advanced.unstarred"],
                            busy,
                        ))
                        .child(choice(
                            "mail.advanced.files",
                            attachments,
                            ["mail.smart.attachments", "mail.advanced.no_files"],
                            busy,
                        ))
                        .child(pair(
                            ("mail.advanced.filename", filename),
                            ("mail.advanced.media", media),
                            busy,
                        ))
                        .child(
                            ui::text_field("mail.advanced.keyword", keyword)
                                .optional()
                                .code()
                                .disabled(disabled_busy),
                        )
                        .child(finding.then(|| {
                            ui::text_field("mail.advanced.save", name)
                                .optional()
                                .disabled(disabled_busy)
                                .on_edit(move || issue.set(None))
                        })),
                ),
        )
        .child(dynamic(move || {
            issue.get().map(|message| {
                view()
                    .px_5()
                    .pb_2()
                    .child(ui::inline_error(move || message.text()))
                    .into_element()
            })
        }))
        .child(ui::dialog_footer(
            view()
                .flex_1()
                .flex_row()
                .justify_end()
                .gap_2()
                .child(
                    ui::button(Variant::Outline, tr("common.cancel"))
                        .disabled(disabled_busy)
                        .on_press(close),
                )
                .child(
                    ui::button(Variant::Primary, move || {
                        if finding && name.with(|value| !value.trim().is_empty()) {
                            nsh_core::t!("mail.advanced.save_and_search")
                        } else {
                            nsh_core::t!(action)
                        }
                    })
                    .disabled(move || {
                        busy.get() || (!finding && name.with(|name| name.trim().is_empty()))
                    })
                    .on_press(submit_button),
                ),
        ));
    ui::modal(
        tr(title),
        ui::DIALOG_WIDTH,
        ui::ModalPlacement::Adaptive,
        close,
        content,
    )
}

pub(super) fn coverage_text(
    store: Store,
    scope: impl Fn() -> Option<SearchScope> + Copy + 'static,
) -> impl Fn() -> String + Copy {
    // One snapshot per scope, independent of typing and of the number of
    // results. A failed count never prevents running the search.
    let coverage = resource(scope, move |scope, _| async move {
        store.local_mail_coverage(scope).await
    });
    move || {
        if coverage.loading() {
            return nsh_core::t!("mail.advanced.counting");
        }
        let Some(held) = coverage.get().filter(|_| coverage.error().is_none()) else {
            return nsh_core::t!("mail.advanced.no_count");
        };
        let mut line = nsh_core::t!(
            "mail.advanced.counts",
            messages = held.messages,
            indexed = held.indexed,
            originals = held.originals
        );
        if held.incomplete_folders > 0 {
            line.push(' ');
            line.push_str(&nsh_core::t!(
                "mail.advanced.history",
                count = held.incomplete_folders
            ));
        }
        line
    }
}

fn non_empty(value: String) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn pair(
    first: (&'static str, Signal<String>),
    second: (&'static str, Signal<String>),
    busy: Signal<bool>,
) -> impl IntoElement {
    view()
        .flex_row()
        .gap_3()
        .children([first, second].map(|(label, value)| {
            view().flex_1().min_w(px(0.0)).child(
                ui::text_field(label, value)
                    .optional()
                    .code()
                    .disabled(move || busy.get()),
            )
        }))
}

fn choice(
    title: &'static str,
    selection: Signal<Option<bool>>,
    options: [&'static str; 2],
    busy: Signal<bool>,
) -> impl IntoElement {
    let [yes, no] = options;
    let current = move || {
        let key = match selection.get() {
            None => "mail.advanced.either",
            Some(true) => yes,
            Some(false) => no,
        };
        SharedString::from(nsh_core::t!(key))
    };
    view().gap_1p5().child(ui::caption(tr(title))).child(
        ui::menu(
            ui::dropdown_field_trigger(current, tr(title), move || !busy.get()),
            false,
        )
        .children(
            [
                (None, "mail.advanced.either"),
                (Some(true), yes),
                (Some(false), no),
            ]
            .map(|(value, key)| {
                ui::check_menu_item(
                    tr(key),
                    move || selection.get() == value,
                    move || selection.set(value),
                )
                .disabled(busy)
            }),
        ),
    )
}

fn date_label(boundary: Option<i64>, exclusive: bool, zone: &TimeZone) -> String {
    boundary
        .and_then(|at| at.checked_sub(i64::from(exclusive)))
        .and_then(|at| Timestamp::from_second(at).ok())
        .map(|ts| ts.to_zoned_datetime(zone.clone()).date().to_string())
        .unwrap_or_default()
}

type Dates = (Option<i64>, Option<i64>);

fn range(
    entered: (&str, &str),
    initial: (&str, &str),
    existing: &SearchCriteria,
    zone: &TimeZone,
) -> Result<Dates, &'static str> {
    let parse = |value: &str, label: &str, original: Option<i64>, exclusive: bool| {
        let value = value.trim();
        if value == label {
            // Keep a saved search with a sub-day cutoff precise when editing
            // a different criterion, also after a change of time zone.
            return Ok(original);
        }
        if value.is_empty() {
            return Ok(None);
        }
        let invalid = "mail.advanced.invalid_date";
        let mut date = value.parse::<Date>().map_err(|_| invalid)?;
        if date.to_string() != value {
            return Err(invalid);
        }
        if exclusive {
            date = date.tomorrow().map_err(|_| invalid)?;
        }
        let at = date
            .at(0, 0, 0, 0)
            .to_zoned_datetime(zone.clone())
            .map_err(|_| invalid)?;
        if at.date() != date {
            return Err(invalid);
        }
        Ok(Some(at.timestamp().as_second()))
    };
    let start = parse(entered.0, initial.0, existing.since, false)?;
    let end = parse(entered.1, initial.1, existing.before, true)?;
    if start.zip(end).is_some_and(|(first, last)| first >= last) {
        return Err("mail.advanced.reversed");
    }
    Ok((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_bounds_follow_the_local_day_and_preserve_precise_saved_cutoffs() {
        let zone = TimeZone::get("America/New_York").unwrap();
        for (day, hours) in [("2026-03-08", 23), ("2026-11-01", 25)] {
            let dates = range((day, day), ("", ""), &SearchCriteria::default(), &zone).unwrap();
            assert_eq!(dates.1.unwrap() - dates.0.unwrap(), hours * 3600);
            assert_eq!(date_label(dates.1, true, &zone), day);
            let existing = SearchCriteria {
                since: dates.0.map(|t| t + 1234),
                before: dates.1,
                ..SearchCriteria::default()
            };
            assert_eq!(
                range((day, day), (day, day), &existing, &zone).unwrap(),
                (existing.since, existing.before)
            );
        }
    }

    #[test]
    fn invalid_and_reversed_ranges_do_not_silently_broaden_a_search() {
        for dates in [
            ("2026-02-29", ""),
            ("2026-10-01", "2026-09-30"),
            ("2026-01-01T00:00", ""),
        ] {
            assert!(range(dates, ("", ""), &SearchCriteria::default(), &TimeZone::UTC).is_err());
        }
    }
}
