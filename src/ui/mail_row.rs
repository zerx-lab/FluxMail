//! The rows of the virtualized mail list.

use std::sync::Arc;

use nsh_base::{ButtonElement, button, checkbox, theme};
use nsh_core::{AccessibilityValue, prelude::*};

use super::{
    avatar::{list_avatar, quiet_list_avatar},
    icon::{Icon, IconSize, icon},
    motion::settle,
    tokens::{HAIRLINE, MESSAGE_ROW_HEIGHT, RING_WIDTH, SELECTION_BAR_WIDTH, UNREAD_DOT},
};

/// What a message row shows, made by the page from the message.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct MessageRowData {
    /// Who the message is from (or to, in a mailbox of sent mail).
    pub(crate) correspondent: SharedString,
    /// Its date as the list reads it (`ui::list_date`).
    pub(crate) date: SharedString,
    pub(crate) subject: SharedString,
    /// The start of its text, once its body has been fetched.
    pub(crate) preview: Option<SharedString>,
    /// The account label shown in unified mailboxes.
    pub(crate) account: Option<SharedString>,
    pub(crate) unread: bool,
    pub(crate) starred: bool,
    pub(crate) attachment: bool,
    /// Its state in words for screen readers ("Unread · Starred"), which
    /// see neither the dot nor the star.
    pub(crate) status: SharedString,
}

impl MessageRowData {
    /// The height a desktop mailbox row reserves, shared with the virtual
    /// list's estimated item size so virtualization matches the rendered rows.
    pub(crate) const DESKTOP_HEIGHT: Points = MESSAGE_ROW_HEIGHT;
}

/// The color of a star, the theme's `star` where it sets one.
pub(crate) fn star_color() -> AdaptiveColor {
    theme().color("star").unwrap_or(theme().primary)
}

/// A message's row. On the desktop mailbox it is compact: the correspondent
/// and date on one line, the subject on the next, and one line of its text
/// with an inline account label in unified mailboxes. Touch rows keep the
/// roomier avatar-led layout with up to two lines of text. The hairline under
/// it runs from the texts' edge while `separated` holds (no neighbour is
/// selected).
pub(crate) fn message_row(
    data: Memo<MessageRowData>,
    selected: impl Fn() -> bool + Copy + 'static,
    separated: impl Fn() -> bool + Copy + 'static,
) -> ButtonElement {
    if is_desktop() {
        desktop_message_row(data, selected, separated)
    } else {
        touch_message_row(data, selected, separated)
    }
}

fn desktop_message_row(
    data: Memo<MessageRowData>,
    selected: impl Fn() -> bool + Copy + 'static,
    separated: impl Fn() -> bool + Copy + 'static,
) -> ButtonElement {
    let reduced = reduce_motion();
    let unread = move || data.with(|data| data.unread);
    let row = mail_row_button(data, selected)
        .flex_row()
        .items_start()
        .justify_start()
        .gap_2()
        .min_h(MessageRowData::DESKTOP_HEIGHT)
        .py_1p5();
    let accent_bar = settle(
        view()
            .absolute()
            .top(px(0.0))
            .bottom(px(0.0))
            .left(px(0.0))
            .w(SELECTION_BAR_WIDTH)
            .bg(move || theme().primary)
            .opacity(move || if selected() { 1.0_f32 } else { 0.0 }),
        reduced,
    );
    settle(row, reduced)
        .child(accent_bar)
        .child(view().pt_0p5().child(quiet_list_avatar(
            move || data.with(|data| data.correspondent.to_string()),
            unread,
        )))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            text(move || data.with(|data| data.correspondent.clone()))
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_sm()
                                .font_weight(FontWeight::NORMAL)
                                .style_when(unread, |s| s.font_weight(FontWeight::SEMIBOLD))
                                .text_color(move || {
                                    if unread() {
                                        theme().foreground
                                    } else {
                                        theme().foreground.opacity(0.82)
                                    }
                                }),
                        )
                        .child(
                            text(move || data.with(|data| data.date.clone()))
                                .min_w(px(0.0))
                                .flex_shrink(1.0)
                                .truncate()
                                .text_xs()
                                .tabular_nums()
                                .text_color(move || theme().muted_foreground),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(
                            text(move || data.with(|data| data.subject.clone()))
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_sm()
                                .font_weight(FontWeight::NORMAL)
                                .style_when(unread, |s| s.font_weight(FontWeight::SEMIBOLD))
                                .text_color(move || {
                                    if unread() {
                                        theme().foreground
                                    } else {
                                        theme().foreground.opacity(0.86)
                                    }
                                }),
                        )
                        .child(when(
                            move || data.with(|data| data.attachment),
                            || {
                                icon(Icon::Paperclip, IconSize::Sm)
                                    .text_color(move || theme().muted_foreground)
                            },
                        ))
                        .child(when(
                            move || data.with(|data| data.starred),
                            || icon(Icon::StarFilled, IconSize::Sm).text_color(star_color),
                        )),
                )
                .child(when(
                    move || data.with(|data| data.preview.is_some() || data.account.is_some()),
                    move || {
                        view()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(
                                text(move || {
                                    data.with(|data| data.preview.clone().unwrap_or_default())
                                })
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_xs()
                                .text_color(move || {
                                    if unread() {
                                        theme().muted_foreground
                                    } else {
                                        theme().muted_foreground.opacity(0.8)
                                    }
                                }),
                            )
                            .child(when(
                                move || data.with(|data| data.account.is_some()),
                                move || {
                                    text(move || {
                                        data.with(|data| data.account.clone().unwrap_or_default())
                                    })
                                    .max_w(ACCOUNT_WIDTH)
                                    .min_w(px(0.0))
                                    .flex_shrink(1.0)
                                    .number_of_lines(1u32)
                                    .text_overflow(nsh_core::EllipsizeMode::Middle)
                                    .text_xs()
                                    .text_color(move || theme().muted_foreground.opacity(0.75))
                                },
                            ))
                    },
                )),
        )
        .child(mail_row_divider(separated))
}

fn touch_message_row(
    data: Memo<MessageRowData>,
    selected: impl Fn() -> bool + Copy + 'static,
    separated: impl Fn() -> bool + Copy + 'static,
) -> ButtonElement {
    let reduced = reduce_motion();
    let unread = move || data.with(|data| data.unread);
    let row = mail_row_button(data, selected)
        .flex_row()
        .items_start()
        .justify_start()
        .gap_3()
        .py_3();
    let accent_bar = settle(
        view()
            .absolute()
            .top(px(0.0))
            .bottom(px(0.0))
            .left(px(0.0))
            .w(SELECTION_BAR_WIDTH)
            .bg(move || theme().primary)
            .opacity(move || if selected() { 1.0_f32 } else { 0.0 }),
        reduced,
    );
    settle(row, reduced)
        .child(accent_bar)
        .child(view().pt_0p5().child(list_avatar(
            move || data.with(|data| data.correspondent.to_string()),
            unread,
        )))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            text(move || data.with(|data| data.correspondent.clone()))
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .style_when(unread, |s| s.font_weight(FontWeight::SEMIBOLD))
                                .text_color(move || theme().foreground),
                        )
                        .child(
                            text(move || data.with(|data| data.date.clone()))
                                .min_w(px(0.0))
                                .flex_shrink(1.0)
                                .truncate()
                                .text_xs()
                                .tabular_nums()
                                .text_color(move || theme().muted_foreground),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(
                            text(move || data.with(|data| data.subject.clone()))
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_sm()
                                .font_weight(FontWeight::NORMAL)
                                .style_when(unread, |s| s.font_weight(FontWeight::SEMIBOLD))
                                .text_color(move || theme().foreground),
                        )
                        .child(when(
                            move || data.with(|data| data.attachment),
                            || {
                                icon(Icon::Paperclip, IconSize::Sm)
                                    .text_color(move || theme().muted_foreground)
                            },
                        ))
                        .child(when(
                            move || data.with(|data| data.starred),
                            || icon(Icon::StarFilled, IconSize::Sm).text_color(star_color),
                        )),
                )
                .child(when(
                    move || data.with(|data| data.preview.is_some()),
                    move || {
                        text(move || data.with(|data| data.preview.clone().unwrap_or_default()))
                            .number_of_lines(2u32)
                            .text_xs()
                            .text_color(move || theme().muted_foreground)
                    },
                ))
                .child(when(
                    move || data.with(|data| data.account.is_some()),
                    move || {
                        text(move || data.with(|data| data.account.clone().unwrap_or_default()))
                            .number_of_lines(1u32)
                            .text_overflow(nsh_core::EllipsizeMode::Middle)
                            .text_xs()
                            .text_color(move || theme().muted_foreground.opacity(0.8))
                    },
                )),
        )
        .child(mail_row_divider(separated))
}

/// The rubber band is visual only. The underlying list keeps the pointer.
pub(crate) fn mail_selection_box(rect: Signal<Option<Bounds<Points>>>) -> impl IntoElement {
    when(
        move || rect.with(Option::is_some),
        move || {
            view()
                .test_id("mail-selection-box")
                .absolute()
                .pointer_events(PointerEvents::None)
                .left(move || rect.get().unwrap_or_default().origin.x)
                .top(move || rect.get().unwrap_or_default().origin.y)
                .w(move || rect.get().unwrap_or_default().size.width.max(px(1.0)))
                .h(move || rect.get().unwrap_or_default().size.height.max(px(1.0)))
                .bg(move || theme().primary.opacity(0.09))
                .border_1()
                .border_color(move || theme().primary.opacity(0.55))
        },
    )
}

/// Adds a semantic checkbox beside the row during batch selection.
pub(crate) fn mail_row_selection(
    row: ButtonElement,
    data: Memo<MessageRowData>,
    active: Signal<bool>,
    checked: impl Fn() -> bool + Copy + 'static,
    disabled: Signal<bool>,
    toggle: impl Fn() + Copy + 'static,
) -> View {
    view()
        .flex_row()
        .items_stretch()
        .child(when(active, move || {
            checkbox()
                .checked(checked)
                .disabled(disabled)
                .accessibility_label(move || data.with(column_row_label))
                .on_change(move |_: &bool| toggle())
                .items_center()
                .justify_center()
                .w(if is_desktop() { px(32.0) } else { px(48.0) })
                .flex_shrink(0.0)
                .hover(|style| style.bg(move || theme().accent))
                .active(|style| style.bg(move || theme().accent.opacity(0.7)))
                .focus_visible(|style| style.ring(RING_WIDTH).ring_color(move || theme().ring))
                .indicator_style(|style| {
                    style
                        .size(px(16.0))
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .border_1()
                        .border_color(move || theme().input)
                        .checked(|style| {
                            style
                                .bg(move || theme().primary)
                                .border_color(move || theme().primary)
                        })
                })
                .indicator(when(checked, || {
                    icon(Icon::Check, IconSize::Sm).text_color(move || theme().primary_foreground)
                }))
        }))
        .child(row)
}

const COLUMN_GAP: Points = px(8.0);
const CORRESPONDENT_WIDTH: Points = px(144.0);
const SUBJECT_BASE_WIDTH: Points = px(120.0);
const ACCOUNT_WIDTH: Points = px(96.0);
const DATE_WIDTH: Points = px(96.0);
const STATUS_ICON_WIDTH: Points = px(16.0);

/// The desktop mailbox's single-line row. The subject uses the remaining width.
pub(crate) fn compact_message_row(
    data: Memo<MessageRowData>,
    selected: impl Fn() -> bool + Copy + 'static,
    separated: impl Fn() -> bool + Copy + 'static,
) -> ButtonElement {
    column_message_row(data, selected, separated, false)
}

/// A desktop search result, with an account and a snippet beneath the main line.
pub(crate) fn search_message_row(
    data: Memo<MessageRowData>,
    selected: impl Fn() -> bool + Copy + 'static,
    separated: impl Fn() -> bool + Copy + 'static,
) -> ButtonElement {
    column_message_row(data, selected, separated, true)
}

fn column_message_row(
    data: Memo<MessageRowData>,
    selected: impl Fn() -> bool + Copy + 'static,
    separated: impl Fn() -> bool + Copy + 'static,
    with_preview: bool,
) -> ButtonElement {
    let unread = move || data.with(|data| data.unread);
    let account = move || data.with(|data| data.account.clone().unwrap_or_default());
    let preview = move || data.with(|data| data.preview.clone().unwrap_or_default());
    let headline = view()
        .flex_row()
        .items_center()
        .gap(COLUMN_GAP)
        .child(
            view()
                .size(UNREAD_DOT)
                .flex_shrink(0.0)
                .rounded_full()
                .bg(move || theme().primary)
                .opacity(move || if unread() { 1.0_f32 } else { 0.0 }),
        )
        .child(
            text(move || data.with(|data| data.correspondent.clone()))
                .w(CORRESPONDENT_WIDTH)
                .min_w(px(0.0))
                .flex_shrink(1.0)
                .truncate()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .style_when(unread, |s| s.font_weight(FontWeight::SEMIBOLD))
                .text_color(move || theme().foreground),
        )
        .child(
            text(move || data.with(|data| data.subject.clone()))
                .w(SUBJECT_BASE_WIDTH)
                .min_w(px(0.0))
                .flex_grow(1.0)
                .flex_shrink(1.0)
                .truncate()
                .text_sm()
                .style_when(unread, |s| s.font_weight(FontWeight::SEMIBOLD))
                .text_color(move || theme().foreground),
        )
        .child((!with_preview).then(|| {
            when(
                move || data.with(|data| data.account.is_some()),
                move || {
                    text(account)
                        .w(ACCOUNT_WIDTH)
                        .min_w(px(0.0))
                        .flex_shrink(1.0)
                        .number_of_lines(1u32)
                        .text_overflow(nsh_core::EllipsizeMode::Middle)
                        .text_xs()
                        .text_color(move || theme().muted_foreground)
                },
            )
        }))
        .child(
            view()
                .w(STATUS_ICON_WIDTH)
                .flex_shrink(0.0)
                .items_center()
                .child(when(
                    move || data.with(|data| data.attachment),
                    || {
                        icon(Icon::Paperclip, IconSize::Sm)
                            .text_color(move || theme().muted_foreground)
                    },
                )),
        )
        .child(
            text(move || data.with(|data| data.date.clone()))
                .w(DATE_WIDTH)
                .min_w(px(0.0))
                .flex_shrink(1.0)
                .truncate()
                .text_xs()
                .text_right()
                .tabular_nums()
                .text_color(move || theme().muted_foreground),
        )
        .child(
            view()
                .w(STATUS_ICON_WIDTH)
                .flex_shrink(0.0)
                .items_center()
                .child(when(
                    move || data.with(|data| data.starred),
                    || icon(Icon::StarFilled, IconSize::Sm).text_color(star_color),
                )),
        );
    let row = mail_row_button(data, selected)
        .items_stretch()
        .justify_center()
        .min_h(px(if with_preview { 56.0 } else { 36.0 }))
        .gap_0p5()
        .py_2()
        .accessibility_label(move || data.with(column_row_label))
        .when(with_preview, |row| row.accessibility_description(preview))
        .child(headline)
        .child(with_preview.then(|| {
            view()
                .flex_row()
                .items_center()
                .ps(px(UNREAD_DOT.0 + COLUMN_GAP.0))
                .gap(COLUMN_GAP)
                .min_h(px(16.0))
                .text_color(move || theme().muted_foreground)
                .child(
                    text(account)
                        .w(CORRESPONDENT_WIDTH)
                        .min_w(px(0.0))
                        .flex_shrink(1.0)
                        .number_of_lines(1u32)
                        .text_overflow(nsh_core::EllipsizeMode::Middle)
                        .text_xs(),
                )
                .child(text(preview).flex_1().min_w(px(0.0)).truncate().text_xs())
        }))
        .child(mail_row_divider(separated));
    settle(row, reduce_motion())
}

fn column_row_label(data: &MessageRowData) -> Option<SharedString> {
    const SEPARATOR: &str = " · ";
    let attachment = data.attachment.then(|| nsh_core::t!("compose.attachments"));
    let mut parts = [
        data.correspondent.as_str(),
        data.subject.as_str(),
        data.account.as_deref().unwrap_or_default(),
        data.date.as_str(),
        attachment.as_deref().unwrap_or_default(),
    ]
    .into_iter()
    .filter(|part| !part.is_empty());
    let first = parts.next()?;
    let remaining: usize = parts.clone().map(|part| SEPARATOR.len() + part.len()).sum();
    let mut label = String::with_capacity(first.len() + remaining);
    label.push_str(first);
    for part in parts {
        label.push_str(SEPARATOR);
        label.push_str(part);
    }
    Some(label.into())
}

fn mail_row_button(
    data: Memo<MessageRowData>,
    selected: impl Fn() -> bool + Copy + 'static,
) -> ButtonElement {
    button()
        .relative()
        .ps_3p5()
        .pe_3p5()
        .selected(selected)
        .accessibility_value(move || {
            data.with(|data| {
                (!data.status.is_empty()).then(|| AccessibilityValue {
                    text: Some(Arc::from(data.status.as_ref())),
                    ..AccessibilityValue::default()
                })
            })
        })
        .style_when(selected, |s| s.bg(move || theme().primary.opacity(0.08)))
        // A selected row keeps its selection under the pointer.
        .hover(move |s| {
            s.bg(move || {
                if selected() {
                    theme().primary.opacity(0.11)
                } else {
                    theme().foreground.opacity(0.03)
                }
            })
        })
        .active(|s| s.bg(move || theme().foreground.opacity(0.06)))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
}

fn mail_row_divider(separated: impl Fn() -> bool + 'static) -> View {
    view()
        .absolute()
        .bottom(px(0.0))
        .left(px(14.0))
        .right(px(14.0))
        .h(HAIRLINE)
        .bg(move || theme().border)
        .opacity(move || if separated() { 1.0_f32 } else { 0.0 })
}
