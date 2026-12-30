//! Attachment filters: the toolbar's popover, which applies each change to
//! the search as it is made, and the touch shortcuts and editor.

use fluxmail_proto::{AccountId, AttachmentFilter};
use nsh_base::{PopoverEvent, sheet, theme};
use nsh_core::{
    element::{KeyOptions, StyleRefinement, on_key_with},
    keymap::When,
    prelude::*,
};

use super::{Action, Direction, Filters, Period};
#[cfg(test)]
use super::{Kind, Sort};
use crate::{
    attachment_search::{SearchError, Terms, Window as SearchWindow},
    i18n::tr,
    ui::{
        self, ButtonSize, HAIRLINE, Variant, field::field_heading, sized_button,
        tokens::control_height,
    },
};

/// How wide the popover the filters are set in is.
const POPOVER_WIDTH: Points = px(320.0);

/// The sizes the popover offers: each as the query writes it, and as it reads.
const SIZES: [(&str, &str); 4] = [
    (">1MB", "1 MB"),
    (">5MB", "5 MB"),
    (">10MB", "10 MB"),
    (">25MB", "25 MB"),
];

fn error_key(error: SearchError) -> &'static str {
    match error {
        SearchError::InvalidSize => "attachment_filter.invalid_size",
        SearchError::InvalidDate => "attachment_filter.invalid_date",
        SearchError::DateOrder => "attachment_filter.date_order",
        SearchError::InvalidValue => "attachment_filter.invalid_value",
        SearchError::Duplicate => "attachment_filter.duplicate",
        SearchError::InvalidLocal => "attachment_filter.invalid_local",
        SearchError::InvalidExtension => "attachment_filter.invalid_extension",
        SearchError::SizeOrder => "attachment_filter.size_order",
        SearchError::PeriodConflict => "attachment_filter.period_conflict",
    }
}

fn resolve_terms(terms: Terms, period: Period) -> Result<AttachmentFilter, &'static str> {
    let days = match period {
        Period::All => None,
        Period::Today => Some(1),
        Period::Week => Some(7),
        Period::Month => Some(30),
    };
    let zone = if days.is_none() && terms.after.is_empty() && terms.before.is_empty() {
        jiff::tz::TimeZone::UTC
    } else {
        ui::local_zone()
    };
    let window = days.and_then(|days| {
        ui::now(zone.clone()).map(|now| SearchWindow {
            today: now.date(),
            days,
        })
    });
    terms.resolve(zone, window).map_err(error_key)
}

pub(crate) fn resolve(
    account: Option<AccountId>,
    filters: &Filters,
) -> Result<AttachmentFilter, &'static str> {
    let fields = resolve_terms(
        Terms::parse(&filters.query).map_err(error_key)?,
        filters.period,
    )?;
    Ok(AttachmentFilter {
        account,
        kind: filters.kind,
        sent: match filters.direction {
            Direction::All => None,
            Direction::Received => Some(false),
            Direction::Sent => Some(true),
        },
        sort: filters.sort,
        recent: filters.recent,
        ..fields
    })
}

#[test]
fn search_keeps_keywords_and_existing_controls_with_advanced_terms() {
    let account = Some(AccountId::new(7));
    let filters = Filters {
        query: r#" 报价 TYPE:.Pdf size:>10MB from:"Sam Lee" to:采购 is:local PO:42   "#.into(),
        direction: Direction::Sent,
        kind: Kind::Document,
        sort: Sort::Largest,
        recent: true,
        ..Default::default()
    };
    let filter = resolve(account, &filters).unwrap();
    assert_eq!(filter.account, account);
    assert_eq!(filter.query, "报价 PO:42");
    assert_eq!(filter.extension.as_deref(), Some("pdf"));
    assert_eq!(filter.from.as_deref(), Some("Sam Lee"));
    assert_eq!(filter.to.as_deref(), Some("采购"));
    assert_eq!(filter.sent, Some(true));
    assert_eq!(filter.kind, Kind::Document);
    assert_eq!(filter.sort, Sort::Largest);
    assert_eq!(filter.min_size, Some(10 * 1024 * 1024 + 1));
    assert!(filter.local_only && filter.recent);
}

fn shortcut(filters: Signal<Filters>, recent: bool, local: bool) {
    filters.update(|f| {
        if let Ok(mut terms) = Terms::parse(&f.query) {
            if terms.local != local {
                terms.local = local;
                f.query = terms.render();
            }
            f.recent = recent;
        }
    });
}

/// Sets the period. With a pointer the dates in the search give way to it,
/// so the two never ask for days that miss each other.
pub(super) fn pick_period(filters: &mut Filters, period: Period) {
    filters.period = period;
    if is_desktop()
        && let Ok(mut terms) = Terms::parse(&filters.query)
        && !(terms.after.is_empty() && terms.before.is_empty())
    {
        terms.after.clear();
        terms.before.clear();
        filters.query = terms.render();
    }
}

/// The pointer's filter command in the toolbar: how many filters are on, and
/// the popover that sets them.
pub(super) fn filter_button(
    filters: Signal<Filters>,
    act: impl Fn(Action) + Copy + 'static,
    open: Signal<bool>,
) -> impl IntoElement {
    // `None` while the typed search cannot be read.
    let count = computed(move || {
        filters.with(|f| {
            Terms::parse(&f.query)
                .ok()
                .map(|terms| terms.count() + usize::from(f.recent))
        })
    });
    let active = move || count.get().is_some_and(|count| count != 0);
    let trigger = sized_button(Variant::Ghost, ButtonSize::Sm, move || match count.get() {
        Some(count) if count != 0 => nsh_core::t!("attachment_filter.count", count = count),
        _ => nsh_core::t!("attachment_filter.title"),
    })
    .test_id("attachment-filters")
    // One height with the categories it shares a row with.
    .min_h(control_height())
    .disabled(move || count.get().is_none())
    .selected(active)
    .style_when(
        move || active() || open.get(),
        |s| s.bg(move || theme().sidebar_accent),
    );
    let first = element_ref();
    // The height the window has for it, once it has been placed.
    let room = signal(None::<Points>);
    ui::popover(
        trigger,
        Align::End,
        POPOVER_WIDTH,
        dynamic(move || untracked(|| panel(filters, act, open, first, room))),
    )
    .margin(px(8.0))
    .open(move || Some(open.get()))
    .on_open_change(move |event: &PopoverEvent| {
        if let PopoverEvent::OpenChange(next, _) = event {
            open.set(*next);
        }
    })
    .on_position(move |event: &PopoverEvent| {
        if let PopoverEvent::Position(_, _, available) = event {
            room.set(Some(available.height));
        }
    })
    .on_open(move || first.focus())
}

/// How the size bound `value` reads: one the menu offers by its size, any
/// other as the search writes it.
fn size_name(value: &str) -> String {
    if value.is_empty() {
        return nsh_core::t!("attachment_filter.any_size");
    }
    SIZES.iter().find(|(known, _)| *known == value).map_or_else(
        || value.to_owned(),
        |(_, size)| nsh_core::t!("attachment_filter.larger_than", size = *size),
    )
}

/// The day `text` (YYYY-MM-DD, as the search takes it) names, as a date
/// field holds it.
fn day_seconds(text: &str) -> Option<i64> {
    let day = text
        .parse::<jiff::civil::Date>()
        .ok()
        .filter(|day| day.to_string() == text)?;
    let at = day.to_zoned_datetime(ui::local_zone()).ok()?;
    Some(at.timestamp().as_second())
}

/// The local day of `seconds` as the search writes it; empty while unset.
fn day_text(seconds: Option<i64>) -> String {
    seconds
        .and_then(|seconds| jiff::Timestamp::from_second(seconds).ok())
        .map(|at| at.to_zoned_datetime(ui::local_zone()).date().to_string())
        .unwrap_or_default()
}

/// A search's words, and the values the popover edits: extension, size,
/// from, to, after and before.
fn split(terms: Terms) -> (String, [String; 6]) {
    let values = [
        terms.extension,
        terms.size,
        terms.from,
        terms.to,
        terms.after,
        terms.before,
    ];
    (terms.words, values)
}

/// [`split`], the other way.
fn join(words: String, values: [String; 6], local: bool) -> Terms {
    let [extension, size, from, to, after, before] = values;
    Terms {
        words,
        extension,
        size,
        from,
        to,
        after,
        before,
        local,
    }
}

/// What the search takes of the popover's `draft` over the `applied` values:
/// each drafted value that resolves with the others, else the applied one in
/// its place, and what was wrong with the first that did not.
fn merge(
    draft: [String; 6],
    applied: [String; 6],
    local: bool,
    period: Period,
) -> ([String; 6], Option<&'static str>) {
    let (kept, changed): (Vec<_>, Vec<_>) = draft
        .into_iter()
        .zip(applied)
        .enumerate()
        .partition(|(_, (drafted, applied))| drafted == applied);
    let mut next: [String; 6] = Default::default();
    let mut error = None;
    // What did not change goes in first, so what did is what gives way.
    for (at, (drafted, applied)) in kept.into_iter().chain(changed) {
        for (value, is_draft) in [(drafted, true), (applied, false)] {
            let mut trial = next.clone();
            if let Some(slot) = trial.get_mut(at) {
                *slot = value;
            }
            match resolve_terms(join(String::new(), trial.clone(), local), period) {
                Ok(_) => {
                    next = trial;
                    break;
                }
                Err(key) if is_draft => {
                    error.get_or_insert(key);
                }
                Err(_) => {}
            }
        }
    }
    (next, error)
}

/// The popover's content, made on each opening from the search as it is.
fn panel(
    filters: Signal<Filters>,
    act: impl Fn(Action) + Copy + 'static,
    open: Signal<bool>,
    first: ElementRef,
    room: Signal<Option<Points>>,
) -> AnyElement {
    let Ok(terms) = filters.with_untracked(|f| Terms::parse(&f.query)) else {
        return view().into_element();
    };
    // A size the search already asks for that the menu does not offer.
    let other = (!terms.size.is_empty() && SIZES.iter().all(|(known, _)| *known != terms.size))
        .then(|| terms.size.clone());
    let start = signal(day_seconds(&terms.after));
    let end = signal(day_seconds(&terms.before));
    let local = signal(terms.local);
    let (_, values) = split(terms);
    let texts = values.map(signal);
    let [extension, size, from, to, after, before] = texts;
    let drafted = move || texts.map(|text| text.with(|s| s.trim().to_owned()));
    let period = signal(filters.with_untracked(|f| f.period));
    let error = signal(
        resolve_terms(
            join(String::new(), drafted(), local.get()),
            period.get_untracked(),
        )
        .err(),
    );
    // The search as the popover last read or wrote it.
    let seen = stored(filters.with_untracked(|f| (f.query.clone(), f.period)));
    // Writes what resolves of the popover's values, keeping the words typed
    // in the search, and says what does not.
    let apply = move || {
        // A date that cannot be read shows as none: an edit drops it.
        for (written, picked) in [(after, start), (before, end)] {
            if picked.get_untracked().is_none() {
                written.set(String::new());
            }
        }
        let Ok(current) = filters.with_untracked(|f| Terms::parse(&f.query)) else {
            return;
        };
        let (words, applied) = split(current);
        let (on, days) = untracked(|| (local.get(), period.get()));
        let (next, rejected) = merge(untracked(drafted), applied, on, days);
        error.set(rejected);
        let query = join(words, next, on).render();
        seen.replace((query.clone(), days));
        filters.update(|f| {
            f.query = query;
            f.period = days;
        });
    };
    // Focus can leave the popover for the search or the period: what changes
    // there shows here, and what it leaves alone stays as drafted.
    effect(move || {
        let (query, days) = filters.with(|f| (f.query.clone(), f.period));
        // A term still being typed waits until it reads.
        let Ok(new) = Terms::parse(&query) else {
            return;
        };
        let (old_query, old_days) = seen.replace((query.clone(), days));
        let Ok(old) = Terms::parse(&old_query) else {
            return;
        };
        if query == old_query && days == old_days {
            return;
        }
        untracked(|| {
            period.set(days);
            if new.local != old.local {
                local.set(new.local);
            }
            let (_, new) = split(new);
            let (_, old) = split(old);
            for ((text, new), old) in texts.into_iter().zip(new).zip(old) {
                if new != old {
                    text.set(new);
                }
            }
            for (written, picked) in [(after, start), (before, end)] {
                picked.set(written.with(|s| day_seconds(s)));
            }
            error.set(resolve_terms(join(String::new(), drafted(), local.get()), days).err());
        });
    });

    let switches = view()
        .gap_1()
        .child(
            ui::switch_row(
                "attachment_filter.recently_used",
                None,
                move || filters.with(|f| f.recent),
                move |on| filters.update(|f| f.recent = on),
            )
            .test_id("attachment-recent")
            .element_ref(&first),
        )
        .child(when(
            move || filters.with(|f| f.recent),
            move || {
                sized_button(
                    Variant::Ghost,
                    ButtonSize::Sm,
                    tr("attachment_filter.clear_history"),
                )
                .test_id("attachment-clear-history")
                .self_start()
                .on_press(move || act(Action::ClearHistory))
            },
        ))
        .child(
            ui::switch_row(
                "attachment_filter.available_offline",
                None,
                move || local.get(),
                move |on| {
                    local.set(on);
                    apply();
                },
            )
            .test_id("attachment-local"),
        );

    let fields = element_ref();
    let typing = signal(false);
    fields.on_focus_in(move || typing.set(true));
    fields.on_focus_out(move || typing.set(false));
    // A text field would only give up the focus on Escape.
    effect(move || {
        if typing.get() {
            let options = KeyOptions {
                when: When::Always,
                ..KeyOptions::default()
            };
            on_key_with("escape", options, move |_| open.set(false));
        }
    });
    let field = move |label, value| {
        ui::text_field(label, value)
            .code()
            .on_edit(apply)
            .on_submit(move || {
                // What is wrong stays in sight until it is fixed.
                if error.get_untracked().is_none() {
                    open.set(false);
                }
            })
    };
    let inputs = view()
        .element_ref(&fields)
        .gap_3()
        .child(
            field("attachment_filter.extension", extension)
                .placeholder("attachment_filter.example_extension"),
        )
        .child(field("attachment_filter.from", from))
        .child(field("attachment_filter.to", to));

    let size_label = move || size.with(|value| size_name(value));
    let trigger = ui::menu_button(ButtonSize::Md, size_label, move || {
        nsh_core::t!("attachment_filter.size_value", value = size_label())
    })
    .justify_between();
    let sizes = std::iter::once(String::new())
        .chain(SIZES.iter().map(|(value, _)| (*value).to_owned()))
        .chain(other)
        .map(SharedString::from)
        .fold(ui::menu(trigger, false), |menu, value| {
            let (label, checked) = (value.clone(), value.clone());
            menu.child(ui::check_menu_item(
                move || size_name(&label),
                move || size.with(|held| held.as_str() == &*checked),
                move || {
                    size.set(value.to_string());
                    apply();
                },
            ))
        });

    let day = move |label, picked: Signal<Option<i64>>, written: Signal<String>| {
        ui::date_time_field(label, picked, "calendar.pick_time")
            .date_only(|| true)
            .past()
            .clearable()
            .on_edit(move || {
                let text = day_text(picked.get_untracked());
                // A picked day takes the period's place.
                if !text.is_empty() {
                    period.set(Period::All);
                }
                written.set(text);
                apply();
            })
    };

    let shown = computed(move || error.get());
    let anything = move || {
        join(String::new(), drafted(), local.get()).count() != 0 || filters.with(|f| f.recent)
    };
    let reset = move || {
        for text in texts {
            text.set(String::new());
        }
        start.set(None);
        end.set(None);
        local.set(false);
        apply();
        filters.update(|f| f.recent = false);
        // The button goes quiet; the keyboard stays in the popover.
        first.focus();
    };

    let body = view()
        .p_3()
        .gap_3()
        .child(switches)
        .child(inputs)
        .child(
            view()
                .gap_1()
                .child(field_heading("attachment_filter.size", false))
                .child(sizes),
        )
        .child(day("attachment_filter.after", start, after))
        .child(day("attachment_filter.before", end, before).after(move || start.get()));
    // Under the fields that scroll, so what is wrong and the way to clear
    // are always in sight.
    let footer = view()
        .flex_shrink_0()
        .px_3()
        .py_2()
        .gap_2()
        .border_t(HAIRLINE)
        .border_color(move || theme().border)
        .child(dynamic(move || {
            shown.get().map(|key| ui::inline_error(tr(key)))
        }))
        .child(
            sized_button(
                Variant::Ghost,
                ButtonSize::Sm,
                tr("attachment_filter.clear_filters"),
            )
            .test_id("attachment-filter-reset")
            .self_start()
            // Its label, not its wash, starts on the fields' edge.
            .ml(px(-8.0))
            .disabled(move || !anything())
            .on_press(reset),
        );
    view()
        // A short window scrolls the fields. The popover's border is outside
        // the content.
        .max_h(move || {
            let height = room.get().map_or_else(
                || window().height.0 - 120.0,
                |room| room.0 - 2.0 * HAIRLINE.0,
            );
            px(height.max(0.0))
        })
        .child(scroll().min_h(px(0.0)).flex_shrink(1.0).child(body))
        .child(footer)
        .into_element()
}

/// The line under the toolbar: the touch shortcuts and editor, and what a
/// search gets wrong. A pointer's filters are the toolbar's
/// ([`filter_button`]).
pub(crate) fn advanced(
    filters: Signal<Filters>,
    act: impl Fn(Action) + Copy + 'static,
    open: Signal<bool>,
    presets: Signal<bool>,
    error: impl Fn() -> Option<&'static str> + 'static,
) -> impl IntoElement {
    let desktop = is_desktop();
    view()
        .flex_shrink_0()
        .px(ui::GUTTER)
        .when(!desktop, |v| v.pb_1())
        .child((!desktop).then(|| shortcuts(filters, act, open, presets)))
        .child(dynamic(move || {
            error().map(|key| {
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .when(desktop, |v| v.pb_1())
                    .child(view().flex_1().child(ui::inline_error(tr(key))))
                    .child(
                        sized_button(Variant::Ghost, ButtonSize::Sm, tr("common.clear"))
                            .on_press(move || act(Action::Reset)),
                    )
            })
        }))
        .child((!desktop).then(|| when(move || open.get(), move || editor(filters, open))))
}

pub(super) fn preset_button(presets: Signal<bool>) -> impl IntoElement {
    ui::sized_icon_button(
        ButtonSize::Sm,
        ui::Icon::Bookmark,
        tr("attachment_preset.title"),
    )
    .test_id("attachment-presets")
    .when(is_desktop(), |button| {
        button.tooltip(ui::tooltip::tip(
            tr("attachment_preset.title"),
            Placement::Bottom,
        ))
    })
    .on_press(move || presets.set(true))
}

fn shortcuts(
    filters: Signal<Filters>,
    act: impl Fn(Action) + Copy + 'static,
    open: Signal<bool>,
    presets: Signal<bool>,
) -> impl IntoElement {
    let summary = computed(move || {
        filters.with(|f| Terms::parse(&f.query).map(|terms| (terms.count(), terms.local)))
    });
    let malformed = move || summary.with(Result::is_err);
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_1()
        .children(
            [
                ("attachment-all", "attachment_filter.all", false, false),
                ("attachment-recent", "attachment_filter.recent", true, false),
                ("attachment-local", "attachment_filter.local", false, true),
            ]
            .into_iter()
            .map(move |(id, key, recent, local)| {
                let active = move || {
                    let used = filters.with(|f| f.recent);
                    let offline = summary.get().is_ok_and(|(_, local)| local);
                    if recent {
                        used
                    } else if local {
                        offline
                    } else {
                        !used && !offline
                    }
                };
                sized_button(Variant::Ghost, ButtonSize::Sm, tr(key))
                    .test_id(id)
                    .px_1p5()
                    .min_w(ui::tokens::control_height())
                    .disabled(malformed)
                    .selected(active)
                    .style_when(active, |s| s.bg(move || theme().sidebar_accent))
                    .on_press(move || shortcut(filters, recent, local))
            }),
        )
        .child(
            sized_button(Variant::Outline, ButtonSize::Sm, move || {
                match summary.get() {
                    Ok((count, _)) if count != 0 => {
                        nsh_core::t!("attachment_filter.count", count = count)
                    }
                    _ => nsh_core::t!("attachment_filter.title"),
                }
            })
            .test_id("attachment-filters")
            .px_2()
            .disabled(malformed)
            .on_press(move || open.set(true)),
        )
        .child(preset_button(presets))
        .child(when(
            move || filters.with(|f| f.recent),
            move || {
                sized_button(
                    Variant::Ghost,
                    ButtonSize::Sm,
                    tr("attachment_filter.clear_history"),
                )
                .test_id("attachment-clear-history")
                .on_press(move || act(Action::ClearHistory))
            },
        ))
}

fn editor(filters: Signal<Filters>, open: Signal<bool>) -> AnyElement {
    let Ok(terms) = filters.with_untracked(|f| Terms::parse(&f.query)) else {
        return view().into_element();
    };
    let extension = signal(terms.extension);
    let size = signal(terms.size);
    let from = signal(terms.from);
    let to = signal(terms.to);
    let after = signal(terms.after);
    let before = signal(terms.before);
    let local = signal(terms.local);
    let draft = move || Terms {
        words: String::new(),
        extension: extension.with(|s| s.trim().to_owned()),
        size: size.get(),
        from: from.with(|s| s.trim().to_owned()),
        to: to.with(|s| s.trim().to_owned()),
        after: after.with(|s| s.trim().to_owned()),
        before: before.with(|s| s.trim().to_owned()),
        local: local.get(),
    };
    let error = computed(move || resolve_terms(draft(), filters.with(|f| f.period)).err());
    let dismiss = move || open.set(false);
    let apply = move || {
        if error.get_untracked().is_none() {
            let mut next = untracked(draft);
            next.words.clone_from(&terms.words);
            filters.update(|f| f.query = next.render());
            dismiss();
        }
    };
    let reset = move || {
        for field in [extension, size, from, to, after, before] {
            field.set(String::new());
        }
        local.set(false);
    };
    let title = tr("attachment_filter.title");
    let row = |left: AnyElement, right: AnyElement| {
        view()
            .flex_row()
            .gap_3()
            .child(view().flex_1().min_w(px(0.0)).child(left))
            .child(view().flex_1().min_w(px(0.0)).child(right))
    };
    let body = ui::dialog_body()
        .gap_3()
        .child(row(
            ui::text_field("attachment_filter.extension", extension)
                .code()
                .placeholder("attachment_filter.example_extension")
                .auto_focus()
                .into_element(),
            ui::text_field("attachment_filter.size", size)
                .code()
                .placeholder("attachment_filter.example_size")
                .into_element(),
        ))
        .child(row(
            ui::text_field("attachment_filter.from", from)
                .code()
                .into_element(),
            ui::text_field("attachment_filter.to", to)
                .code()
                .into_element(),
        ))
        .child(row(
            ui::text_field("attachment_filter.after", after)
                .code()
                .placeholder("attachment_filter.example_date")
                .into_element(),
            ui::text_field("attachment_filter.before", before)
                .code()
                .placeholder("attachment_filter.example_date")
                .into_element(),
        ))
        .child(
            ui::switch_row(
                "attachment_filter.only_local",
                None,
                move || local.get(),
                move |v| local.set(v),
            )
            .test_id("attachment-filter-local"),
        )
        .child(
            text(tr("attachment_filter.syntax"))
                .text_xs()
                .text_color(move || theme().muted_foreground),
        );
    let footer = ui::dialog_footer(
        view()
            .w_full()
            .gap_2()
            .child(dynamic(move || {
                error.get().map(|key| ui::inline_error(tr(key)))
            }))
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        ui::button(Variant::Ghost, tr("attachment_filter.reset"))
                            .test_id("attachment-filter-reset")
                            .on_press(reset),
                    )
                    .child(view().flex_1())
                    .child(
                        ui::button(Variant::Outline, tr("common.cancel"))
                            .test_id("attachment-filter-cancel")
                            .on_press(dismiss),
                    )
                    .child(
                        ui::button(Variant::Primary, tr("attachment_filter.apply"))
                            .test_id("attachment-filter-apply")
                            .disabled(move || error.get().is_some())
                            .on_press(apply),
                    ),
            ),
    );
    let content = view()
        .min_h(px(0.0))
        .max_h(move || px((window().height.0 - 48.0).max(0.0)))
        .child(ui::dialog_title(title, dismiss))
        .child(
            scroll()
                .min_h(px(0.0))
                .flex_shrink(1.0)
                .keyboard_taps(KeyboardTaps::Handled)
                .child(body),
        )
        .child(footer);
    if ui::menu::docked() {
        let notifications = crate::store::use_store().notifications();
        let dialog = notifications.enter_dialog();
        ui::dialog::ios_escape(dialog, dismiss);
        let material = ui::glass::material(ui::glass::Host::Window);
        sheet()
            .open(Some(true))
            .side(Placement::Bottom)
            .accessibility_label(move || Some(SharedString::from(title())))
            .popup_style(move |s: StyleRefinement| {
                ui::menu::surface(s, material).max_h(percentage(0.94))
            })
            .backdrop_style(|s: StyleRefinement| s.bg(ui::dialog::scrim))
            .on_cancel(dismiss)
            .child(content)
            .child(ui::notification_layer(notifications, Some(dialog)))
            .into_element()
    } else {
        ui::modal(
            title,
            ui::DIALOG_WIDTH,
            ui::ModalPlacement::Center,
            dismiss,
            content,
        )
        .into_element()
    }
}
