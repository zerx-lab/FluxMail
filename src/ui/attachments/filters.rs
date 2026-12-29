//! Attachment search shortcuts and a transactional advanced-filter editor.

use fluxmail_proto::{AccountId, AttachmentFilter};
use nsh_base::{sheet, theme};
use nsh_core::{element::StyleRefinement, prelude::*};

use super::{Action, Direction, Filters, Period};
#[cfg(test)]
use super::{Kind, Sort};
use crate::{
    attachment_search::{SearchError, Terms, Window as SearchWindow},
    i18n::tr,
    ui::{self, ButtonSize, Variant, sized_button},
};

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

pub(crate) fn advanced(
    filters: Signal<Filters>,
    act: impl Fn(Action) + Copy + 'static,
    open: Signal<bool>,
    presets: Signal<bool>,
    error: impl Fn() -> Option<&'static str> + 'static,
) -> impl IntoElement {
    let summary = computed(move || {
        filters.with(|f| Terms::parse(&f.query).map(|terms| (terms.count(), terms.local)))
    });
    let malformed = move || summary.with(Result::is_err);
    let buttons = view()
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
        .child(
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
            .on_press(move || presets.set(true)),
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
                .on_press(move || act(Action::ClearHistory))
            },
        ));
    view()
        .flex_shrink_0()
        .px(ui::GUTTER)
        .pb_1()
        .child(buttons)
        .child(dynamic(move || {
            error().map(|key| {
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(view().flex_1().child(ui::inline_error(tr(key))))
                    .child(
                        sized_button(Variant::Ghost, ButtonSize::Sm, tr("common.clear"))
                            .on_press(move || act(Action::Reset)),
                    )
            })
        }))
        .child(when(move || open.get(), move || editor(filters, open)))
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
        .child(ui::dialog_header(title, dismiss))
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
