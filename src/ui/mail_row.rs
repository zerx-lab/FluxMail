//! The rows of the virtualized mail list.

use std::{rc::Rc, sync::Arc};

use nsh_base::{ButtonElement, button, checkbox, theme};
use nsh_core::{AccessibilityValue, TouchEvent, TouchPhase, drag::DragValue, prelude::*};

use super::{
    avatar::list_avatar,
    icon::{Icon, IconSize, icon},
    list::selectable_row,
    motion::{FAST_MS, RISE_SM, rise_in, settle},
    split::drag_card,
    tokens::{
        GUTTER, HAIRLINE, LIST_AVATAR_SIZE, MESSAGE_ROW_HEIGHT, RING_WIDTH, UNREAD_DOT,
        surface_radius,
    },
    tooltip::tip,
};
use crate::i18n::tr;

/// What a message row shows, made by the page from the message.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct MessageRowData {
    /// Who the message is from (or to, in a mailbox of sent mail).
    pub(crate) correspondent: SharedString,
    /// Their contact's photo or their domain's logo, over the initials.
    pub(crate) picture: Option<nsh_core::element::ImageSrc>,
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
    /// The message awaits an answer.
    pub(crate) needs_reply: bool,
    /// Its state in words for screen readers ("Unread · Starred"), which
    /// see neither the dot nor the star.
    pub(crate) status: SharedString,
}

impl MessageRowData {
    /// The height a desktop mailbox row reserves, shared with the virtual
    /// list's estimated item size so virtualization matches the rendered rows.
    pub(crate) const DESKTOP_HEIGHT: Points = MESSAGE_ROW_HEIGHT;

    /// The least height of a row without its text line (sender and date,
    /// then subject): a touch row before its text arrives, and a history
    /// row in the reader. These rows reserve it and their lists estimate
    /// unmeasured rows at it, so measuring a row can only lengthen a list.
    /// An estimate above the rows shortens the list as they lay out, and
    /// pulls a scroll near its end back.
    pub(crate) fn envelope_height() -> Points {
        if is_desktop() { px(64.0) } else { px(70.0) }
    }
}

/// The color of a star, the theme's `star` where it sets one.
pub(crate) fn star_color() -> AdaptiveColor {
    theme().color("star").unwrap_or(theme().primary)
}

/// A row's avatar as a drag handle.
#[derive(Clone)]
pub(crate) struct RowDrag {
    /// What dragging it carries (tracked: a recycled row's value follows
    /// its message) to the drop destinations.
    pub(crate) value: Rc<dyn Fn() -> DragValue>,
    /// A pointer went down on it: a drag from there is the message's, not
    /// the list's own.
    pub(crate) grab: Rc<dyn Fn()>,
}

// The wash is inset, but the hit target still reaches both edges of the cell.
const ROW_INSET: Points = px(GUTTER.0 / 2.0);
/// Space above and below each row's highlight, so a hovered row and the
/// selected one under it read as two cards instead of one block. Inside
/// the list's row height: rows shrink by twice this, and the gap still
/// takes presses.
const ROW_GAP: Points = px(2.0);

/// A row's least height inside a list row of `height`, short of its gaps.
fn row_min_height(height: Points) -> Points {
    px(height.0 - 2.0 * ROW_GAP.0)
}
const AVATAR_GAP: Points = px(12.0);

/// A message's row. On the desktop mailbox it is compact: the correspondent
/// and date on one line, the subject on the next, and one line of its text
/// with an inline account label in unified mailboxes. Touch rows keep the
/// roomier avatar-led layout with up to two lines of text. The hairline under
/// it runs from the texts' edge while `separated` holds (no neighbour is
/// selected). With `drag`, its avatar is a handle: dragging it carries the
/// message, a card naming it following the pointer, while a drag from the
/// rest of the row stays the list's own.
pub(crate) fn message_row(
    data: Memo<MessageRowData>,
    selected: impl Fn() -> bool + Copy + 'static,
    separated: impl Fn() -> bool + Copy + 'static,
    drag: Option<RowDrag>,
) -> ButtonElement {
    let desktop = is_desktop();
    let name = move || data.with(|data| data.correspondent.clone());
    let unread = move || data.with(|data| data.unread);
    let picture = move || data.with(|data| data.picture.clone());
    let avatar = list_avatar(name, picture, unread);
    let avatar = match drag {
        Some(RowDrag { value, grab }) => view()
            .test_id("mail-row-handle")
            .cursor(Cursor::Grab)
            .on_touch(move |event: &TouchEvent| {
                if event.phase == TouchPhase::Start {
                    grab();
                }
            })
            .drag_value(move || value())
            .drag_preview(drag_card(
                move || data.with(|data| data.subject.clone()),
                name,
            ))
            .child(avatar)
            .into_element(),
        None => avatar.into_element(),
    };
    let row = mail_row_button(data, selected)
        .flex_row()
        .items_start()
        .justify_start()
        .gap(AVATAR_GAP)
        .py_2p5()
        .min_h(row_min_height(if desktop {
            MessageRowData::DESKTOP_HEIGHT
        } else {
            MessageRowData::envelope_height()
        }))
        .child(avatar);

    let lines = view()
        .flex_1()
        .min_w(px(0.0))
        .gap_0p5()
        .child(
            view()
                .flex_row()
                .items_baseline()
                .gap_2()
                .child(correspondent(data).flex_1())
                .child(row_date(data).max_w(percentage(0.55))),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_1()
                .child(subject(data).flex_1())
                .child(needs_reply_icon(data))
                .child(attachment(data))
                .child(star(data)),
        );
    let preview = when(
        move || data.with(|data| data.preview.is_some()),
        move || {
            let snippet = text(move || data.with(|data| data.preview.clone().unwrap_or_default()))
                .text_xs()
                .text_color(move || theme().muted_foreground);
            if desktop {
                // Reserve at least half the line even for a long account address.
                snippet.flex_1().min_w(percentage(0.5)).truncate()
            } else {
                snippet.number_of_lines(2u32)
            }
        },
    );
    let account = when(
        move || data.with(|data| data.account.is_some()),
        move || account_label(data).when(desktop, |label| label.max_w(ACCOUNT_WIDTH)),
    );
    // Keep the first two lines in place when a cached preview arrives.
    let lines = if desktop {
        lines.child(
            view()
                .flex_row()
                .items_center()
                .justify_end()
                .gap_2()
                .child(preview)
                .child(account),
        )
    } else {
        lines.child(preview).child(account)
    };
    row.child(lines)
        .child(mail_row_divider(separated, LIST_AVATAR_SIZE + AVATAR_GAP))
}

fn correspondent(data: Memo<MessageRowData>) -> Text {
    text(move || data.with(|data| data.correspondent.clone()))
        .min_w(px(0.0))
        .truncate()
        .text_sm()
        .when(!is_desktop(), |s| s.text_base())
        .font_weight(FontWeight::MEDIUM)
        .style_when(
            move || data.with(|data| data.unread),
            |s| s.font_weight(FontWeight::SEMIBOLD),
        )
        .text_color(move || theme().foreground)
}

fn subject(data: Memo<MessageRowData>) -> Text {
    text(move || data.with(|data| data.subject.clone()))
        .min_w(px(1.0))
        .truncate()
        .text_sm()
        .when(!is_desktop(), |s| s.text_base())
        .font_weight(FontWeight::NORMAL)
        .style_when(
            move || data.with(|data| data.unread),
            |s| s.font_weight(FontWeight::MEDIUM),
        )
        .text_color(move || theme().foreground)
}

/// A compact icon after the subject ("Needs reply").
fn needs_reply_icon(data: Memo<MessageRowData>) -> impl IntoElement {
    when(
        move || is_desktop() && data.with(|data| data.needs_reply),
        || {
            view()
                .flex_shrink(0.0)
                .tooltip(tip(tr("mail.needs_reply"), Placement::Bottom))
                .child(
                    icon(Icon::Reply, IconSize::Sm)
                        .text_color(move || theme().secondary_foreground),
                )
                .accessibility_elements_hidden(true)
        },
    )
}

fn row_date(data: Memo<MessageRowData>) -> Text {
    text(move || data.with(|data| data.date.clone()))
        .min_w(px(0.0))
        .flex_shrink(1.0)
        .truncate()
        .text_xs()
        .text_right()
        .tabular_nums()
        .text_color(move || theme().muted_foreground)
}

fn account_label(data: Memo<MessageRowData>) -> Text {
    text(move || data.with(|data| data.account.clone().unwrap_or_default()))
        .min_w(px(0.0))
        .flex_shrink(1.0)
        .number_of_lines(1u32)
        .text_overflow(nsh_core::EllipsizeMode::Middle)
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(move || theme().muted_foreground)
}

fn attachment(data: Memo<MessageRowData>) -> impl IntoElement {
    when(
        move || data.with(|data| data.attachment),
        || icon(Icon::Paperclip, IconSize::Sm).text_color(move || theme().muted_foreground),
    )
}

fn star(data: Memo<MessageRowData>) -> impl IntoElement {
    when(
        move || data.with(|data| data.starred),
        || icon(Icon::StarFilled, IconSize::Sm).text_color(star_color),
    )
}

/// Pages a pile shows behind its top card at most.
pub(crate) const STACK_PAGES: u8 = 3;

/// How much of each page behind the top card shows above it: one line.
const PAGE_PEEK: f32 = 30.0;

/// How much narrower each page is on either side than the one in front.
const PAGE_INSET: f32 = 14.0;

/// How far each page reaches under the one in front, hiding its lower
/// corners there.
const PAGE_TUCK: f32 = 12.0;

/// How far a page lifts under the pointer, as if picked up by its edge.
const PAGE_LIFT: f32 = 3.0;

/// How much each page's line fades with depth, so the pile recedes.
const PAGE_FADE: f32 = 0.18;

/// The top card's place in the pile's stacking order; pages sit below it.
const TOP_Z: i32 = 10;

/// A bordered card of message rows, on the reading pane's own surface.
fn mail_card() -> View {
    view()
        .rounded(surface_radius)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .bg(move || theme().card)
        .py_1()
}

/// Messages piled like the pages of a book: `top` (the newest message's
/// row) on a raised card in front, and behind it up to [`STACK_PAGES`]
/// older messages (`page`, given a depth from 1) receding downward, each
/// narrower and fainter, with one line of it showing below the page in
/// front. `behind` counts the messages there are behind the top one.
pub(crate) fn mail_stack(
    behind: impl Fn() -> usize + Copy + 'static,
    page: impl Fn(usize) -> ButtonElement + Copy + 'static,
    top: impl IntoElement,
) -> View {
    let shown = move || u8::try_from(behind()).map_or(STACK_PAGES, |count| count.min(STACK_PAGES));
    // The top card stays in the flow above the pages' lines. Each page
    // tucks under the one in front, so only its line shows and a press on
    // the line reaches it.
    let mut pile = view().relative().child(
        mail_card()
            .z_index(TOP_Z)
            .shadow_sm()
            .mb(move || px(PAGE_PEEK * f32::from(shown())))
            .child(top),
    );
    for depth in 1..=STACK_PAGES {
        let inset = px(PAGE_INSET * f32::from(depth));
        pile = pile.child(when(
            move || shown() >= depth,
            move || {
                page(usize::from(depth))
                    .absolute()
                    .z_index(TOP_Z - i32::from(depth))
                    .bottom(move || px(PAGE_PEEK * f32::from(shown().saturating_sub(depth))))
                    .left(inset)
                    .right(inset)
                    .h(px(PAGE_PEEK + PAGE_TUCK))
            },
        ));
    }
    pile
}

/// A page behind the top card of a pile, `depth` pages back: a card whose
/// bottom line shows the message's correspondent, subject and date, lifting
/// out a little under the pointer.
pub(crate) fn mail_page(data: Memo<MessageRowData>, depth: usize) -> ButtonElement {
    let reduced = reduce_motion();
    let fade =
        u8::try_from(depth).map_or(0.0, |depth| (1.0 - PAGE_FADE * f32::from(depth)).max(0.0));
    let line = view()
        .flex_row()
        .items_center()
        .gap_2()
        .h(px(PAGE_PEEK))
        .px_3()
        .opacity(fade)
        .child(
            text(move || data.with(|data| data.correspondent.clone()))
                .max_w(CORRESPONDENT_WIDTH)
                .truncate()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground),
        )
        .child(
            text(move || data.with(|data| data.subject.clone()))
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_xs()
                .text_color(move || theme().muted_foreground),
        )
        .child(row_date(data).flex_shrink(0.0));
    settle(button(), reduced)
        .justify_end()
        .rounded(surface_radius)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .bg(move || theme().card)
        .hover(move |s| {
            let s = s.border_color(move || theme().ring);
            if reduced {
                s
            } else {
                s.translate_y(px(PAGE_LIFT))
            }
        })
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .accessibility_label(move || data.with(|data| Some(data.subject.clone())))
        .child(line)
}

/// The pile spread out: every row of `rows` on one card, rising in where
/// the pile was.
pub(crate) fn mail_spread(rows: impl IntoElement) -> View {
    mail_card()
        .when(!reduce_motion(), |card| {
            card.bind_motion(&motion().entering(rise_in(RISE_SM, FAST_MS, 0.0)))
        })
        .child(rows)
}

/// A quiet band above the first row of a date group in the list.
pub(crate) fn date_band(label: impl IntoReactive<SharedString>) -> impl IntoElement {
    view().px(GUTTER).pt_3p5().pb_1().child(
        text(label)
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(move || theme().muted_foreground)
            .role(AccessibilityRole::Header),
    )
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
                .rounded(move || theme().radius)
                .hover(|style| style.bg(move || theme().accent))
                .active(|style| style.bg(move || theme().secondary))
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
const SUBJECT_BASE_WIDTH: Points = px(160.0);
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
    let preview = move || data.with(|data| data.preview.clone().unwrap_or_default());
    // Use the same constrained first column on both lines. Status slots stay
    // put even when a recycled row has neither an attachment nor a star.
    let identity_width = percentage(0.28);
    let headline = view()
        .flex_row()
        .items_center()
        .gap(COLUMN_GAP)
        .child(
            correspondent(data)
                .w(identity_width)
                .max_w(CORRESPONDENT_WIDTH),
        )
        .child(
            subject(data)
                .w(SUBJECT_BASE_WIDTH)
                .flex_grow(1.0)
                .flex_shrink(1.0),
        )
        .child((!with_preview).then(|| {
            when(
                move || data.with(|data| data.account.is_some()),
                move || account_label(data).w(ACCOUNT_WIDTH),
            )
        }))
        .child(
            view()
                .w(STATUS_ICON_WIDTH)
                .items_center()
                .child(attachment(data)),
        )
        .child(view().w(STATUS_ICON_WIDTH).items_center().child(star(data)))
        .child(row_date(data).w(DATE_WIDTH));
    let lines = view()
        .flex_1()
        .min_w(px(0.0))
        .gap_0p5()
        .child(headline)
        .child(with_preview.then(|| {
            view()
                .flex_row()
                .items_center()
                .gap(COLUMN_GAP)
                .child(
                    account_label(data)
                        .w(identity_width)
                        .max_w(CORRESPONDENT_WIDTH),
                )
                .child(
                    text(preview)
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_xs()
                        .text_color(move || theme().muted_foreground),
                )
        }));
    mail_row_button(data, selected)
        .flex_row()
        .items_center()
        .gap(COLUMN_GAP)
        .min_h(row_min_height(px(if with_preview { 56.0 } else { 36.0 })))
        .py_2()
        .accessibility_label(move || data.with(column_row_label))
        .when(with_preview, |row| row.accessibility_description(preview))
        .child(
            view()
                .size(UNREAD_DOT)
                .rounded_full()
                .bg(move || theme().primary)
                .opacity(move || {
                    if data.with(|data| data.unread) {
                        1.0_f32
                    } else {
                        0.0
                    }
                }),
        )
        .child(lines)
        .child(mail_row_divider(separated, UNREAD_DOT + COLUMN_GAP))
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
    selectable_row(selected)
        .relative()
        .mx(ROW_INSET)
        .my(ROW_GAP)
        .px(ROW_INSET)
        .hit_slop(EdgeInsets {
            left: ROW_INSET,
            right: ROW_INSET,
            top: ROW_GAP,
            bottom: ROW_GAP,
        })
        .accessibility_value(move || {
            data.with(|data| {
                (!data.status.is_empty()).then(|| AccessibilityValue {
                    text: Some(Arc::from(data.status.as_ref())),
                    ..AccessibilityValue::default()
                })
            })
        })
}

fn mail_row_divider(separated: impl Fn() -> bool + 'static, leading: Points) -> View {
    view()
        .absolute()
        .pointer_events(PointerEvents::None)
        .bottom(px(0.0))
        .left(ROW_INSET + leading)
        .right(ROW_INSET)
        .h(HAIRLINE)
        .bg(move || theme().border)
        .opacity(move || if separated() { 1.0_f32 } else { 0.0 })
}
