//! The band over the calendar: the period shown, the ways through it, and
//! how much of it shows at a time.

use nsh_base::{ButtonElement, tab, tabs, theme};
use nsh_core::{geometry::Axis, prelude::*};

use crate::ui::{
    button::{ButtonSize, Variant, sized_button, sized_icon_button},
    icon::Icon,
    layout::while_laid_out,
    motion::settle,
    tokens::{
        GROUP_INSET, GUTTER, HAIRLINE, PANE_HEADER_HEIGHT, RING_WIDTH, small_radius, touch_slop,
    },
    tooltip::tip,
};

/// The page's header band: the `title` of what shows with its `badge`, then
/// `controls`. `on_width` hears the room it has.
pub(crate) fn calendar_toolbar(
    title: impl Fn() -> String + 'static,
    badge: impl IntoElement,
    controls: impl IntoElement,
    on_width: impl Fn(Points) + 'static,
) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap_3()
        .min_h(PANE_HEADER_HEIGHT)
        .px(GUTTER)
        .py_2()
        .border_b(HAIRLINE)
        .border_color(move || theme().border)
        .on_layout(while_laid_out(move |bounds| on_width(bounds.size.width)))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    text(title)
                        .min_w(px(0.0))
                        .flex_shrink(1.0)
                        .truncate()
                        .role(AccessibilityRole::Header)
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground),
                )
                .child(badge),
        )
        .child(controls)
}

/// The number of the week shown, beside its title.
pub(crate) fn week_badge(label: impl Fn() -> String + 'static) -> impl IntoElement {
    view()
        .flex_shrink(0.0)
        .px_1p5()
        .py_0p5()
        .rounded(small_radius)
        .bg(move || theme().muted)
        .child(
            text(label)
                .text_xs()
                .tabular_nums()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().muted_foreground),
        )
}

/// A command of the calendar's header labelled by `label`, whose tooltip
/// says its shortcut `keys` too.
pub(crate) fn keyed_button(label: &'static str, keys: &'static str) -> ButtonElement {
    with_keys(
        sized_button(Variant::Outline, ButtonSize::Sm, crate::i18n::tr(label)),
        label,
        keys,
    )
}

/// `button`, named by the translation of `label`, with a tooltip that says
/// its shortcut `keys` too.
pub(crate) fn with_keys(
    button: ButtonElement,
    label: &'static str,
    keys: &'static str,
) -> ButtonElement {
    button.when(is_desktop(), |button| {
        button.tooltip(tip(
            move || format!("{}  {}", nsh_core::t!(label), key_label(keys)),
            Placement::Bottom,
        ))
    })
}

/// A command of the calendar's header showing `glyph` alone, named by the
/// translation of `name`, whose tooltip says its shortcut `keys` too.
pub(crate) fn keyed_icon_button(
    glyph: Icon,
    name: &'static str,
    keys: &'static str,
) -> ButtonElement {
    sized_icon_button(ButtonSize::Sm, glyph, crate::i18n::tr(name)).when(is_desktop(), |button| {
        button.tooltip(tip(
            move || format!("{}  {}", nsh_core::t!(name), key_label(keys)),
            Placement::Bottom,
        ))
    })
}

/// How much of the calendar shows: one segment per period, named by its
/// label, its tooltip saying the key that picks it. One surface slides to
/// the picked one.
pub(crate) fn period_switcher<T: Copy + PartialEq + 'static, const N: usize>(
    label: &'static str,
    periods: [(T, &'static str, &'static str); N],
    selected: impl Fn() -> T + Copy + 'static,
    on_select: impl Fn(T) + Copy + 'static,
) -> impl IntoElement {
    // As tall as the buttons beside it.
    let height = px(ButtonSize::Sm.height().0 - 2.0 * GROUP_INSET.0);
    tabs()
        .orientation(Axis::Horizontal)
        .accessibility_label(move || Some(SharedString::from(nsh_core::t!(label))))
        .flex_row()
        .flex_shrink(0.0)
        .gap_0p5()
        .p(GROUP_INSET)
        .rounded(move || theme().radius)
        .bg(move || theme().muted)
        .indicator_style(|s| {
            s.top(GROUP_INSET)
                .bottom(GROUP_INSET)
                .rounded(small_radius)
                .bg(move || theme().card)
                .border(HAIRLINE)
                .border_color(move || theme().border)
                .shadow_sm()
        })
        .children(periods.into_iter().map(move |(period, name, keys)| {
            let picked = move || selected() == period;
            let segment = tab()
                .selected(picked)
                .on_press(move |_: &()| on_select(period))
                .items_center()
                .justify_center()
                .min_h(height)
                .hit_slop(touch_slop(height))
                .px_2p5()
                .rounded(small_radius)
                .hover(|s| s.bg(move || theme().card.opacity(0.5)))
                .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring));
            let segment = if is_desktop() {
                segment.tooltip(tip(
                    move || format!("{}  {}", nsh_core::t!(name), key_label(keys)),
                    Placement::Bottom,
                ))
            } else {
                segment
            };
            settle(segment, reduce_motion()).child(
                text(crate::i18n::tr(name))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || {
                        if picked() {
                            theme().foreground
                        } else {
                            theme().muted_foreground
                        }
                    }),
            )
        }))
}
