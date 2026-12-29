//! Picking how the app looks by how it looks: a small window in each
//! appearance. Semantically a radio group, as a [`choice`](super::choice)
//! is; each picture is a radio named by the text under it.

use std::rc::Rc;

use nsh_base::{radio, radio_group, theme};
use nsh_core::prelude::*;

use super::{
    motion::settle,
    tokens::{GROUP_INSET, HAIRLINE, RING_WIDTH, small_radius},
};
use crate::{i18n::tr, store::ThemeMode};

/// Takes a color as one appearance has it.
type Tone = fn(AdaptiveColor) -> AdaptiveColor;

fn light(color: AdaptiveColor) -> AdaptiveColor {
    AdaptiveColor {
        dark: color.light,
        ..color
    }
}

fn dark(color: AdaptiveColor) -> AdaptiveColor {
    AdaptiveColor {
        light: color.dark,
        ..color
    }
}

/// A picture's size: three fit beside a label, or across a phone's card.
fn picture_size() -> Size<Points> {
    if is_desktop() {
        Size::new(px(104.0), px(66.0))
    } else {
        Size::new(px(84.0), px(54.0))
    }
}

/// The theme mode, named `label` (a key) for screen readers. The caller
/// owns the value: `selected` reads it, `on_select` sets it.
pub(crate) fn theme_picker(
    label: &'static str,
    selected: impl Fn() -> ThemeMode + 'static,
    on_select: impl Fn(ThemeMode) + 'static,
) -> impl IntoElement {
    let selected = Rc::new(selected);
    let on_select = Rc::new(on_select);
    let reduced = reduce_motion();
    let items = [
        (ThemeMode::System, "appearance.mode.system"),
        (ThemeMode::Light, "appearance.mode.light"),
        (ThemeMode::Dark, "appearance.mode.dark"),
    ]
    .into_iter()
    .map(move |(mode, name)| {
        let picked = {
            let selected = Rc::clone(&selected);
            move || selected() == mode
        };
        let (framed, named) = (picked.clone(), picked.clone());
        let on_select = Rc::clone(&on_select);
        let frame = view()
            .p(GROUP_INSET)
            .rounded(move || theme().radius)
            .border(RING_WIDTH)
            .border_color(move || {
                if framed() {
                    theme().primary
                } else {
                    AdaptiveColor::TRANSPARENT
                }
            })
            .child(picture(mode));
        let item = radio()
            .checked(picked)
            .on_change(move |_: &bool| on_select(mode))
            .items_center()
            .gap_1()
            .rounded(move || theme().radius)
            .hover(|s| s.bg(move || theme().accent))
            .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring));
        settle(item, reduced)
            .child(settle(frame, reduced))
            .child(
                text(tr(name))
                    .pb_1()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || {
                        if named() {
                            theme().foreground
                        } else {
                            theme().muted_foreground
                        }
                    }),
            )
            .into_element()
    });
    radio_group()
        .accessibility_label(move || Some(SharedString::from(nsh_core::t!(label))))
        .flex_row()
        .gap_2()
        .children(items.collect::<Vec<_>>())
}

/// The app's window in `mode`; the system's is half of each.
fn picture(mode: ThemeMode) -> impl IntoElement {
    let Size { width, height } = picture_size();
    let drawn = match mode {
        ThemeMode::Light => window(light),
        ThemeMode::Dark => window(dark),
        ThemeMode::System => window(light).child(
            view()
                .absolute()
                .top(px(0.0))
                .right(px(0.0))
                .w(px(width.0 / 2.0))
                .h(height)
                .overflow_hidden()
                .child(window(dark).absolute().top(px(0.0)).right(px(0.0))),
        ),
    };
    view()
        .w(width)
        .h(height)
        .rounded(small_radius)
        .overflow_hidden()
        .accessibility_elements_hidden(true)
        .child(drawn)
        .child(
            view()
                .absolute()
                .inset_0()
                .rounded(small_radius)
                .border(HAIRLINE)
                .border_color(move || theme().border),
        )
}

/// A sidebar with its current place in the accent, beside a sheet of text.
fn window(tone: Tone) -> View {
    let Size { width, height } = picture_size();
    let line = move |width: f32| {
        view()
            .w(relative(width))
            .h(px(4.0))
            .rounded_full()
            .bg(move || tone(theme().muted_foreground).opacity(0.35))
    };
    view()
        .w(width)
        .h(height)
        .flex_row()
        .bg(move || tone(theme().secondary))
        .child(
            view()
                .w(relative(0.3))
                .p(px(6.0))
                .gap(px(5.0))
                .child(
                    view()
                        .h(px(4.0))
                        .rounded_full()
                        .bg(move || tone(theme().primary)),
                )
                .child(line(1.0))
                .child(line(0.7)),
        )
        .child(
            view()
                .flex_1()
                .mt(px(6.0))
                .p(px(7.0))
                .gap(px(5.0))
                .bg(move || tone(theme().card))
                .child(line(0.55))
                .child(line(1.0))
                .child(line(0.8)),
        )
}
