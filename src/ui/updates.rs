//! The app's self-update as it shows: the pill in the title bar while a
//! newer version waits for a restart, and the line in the settings that says
//! where the update stands.

use nsh_base::theme;
use nsh_core::prelude::*;

use super::{
    button::{ButtonSize, Variant, sized_icon_label_button, success_color},
    icon::{Icon, IconSize, icon},
    motion::{RISE_SM, SLOW_MS, arrival_wash, rise_in},
    progress::progress_bar,
    tooltip::tip,
};
use crate::i18n::tr;

/// How wide the line of a download's progress is.
const METER_WIDTH: Points = px(120.0);

/// "Restart to update" in the title bar. It drops into place, and a wash of
/// the accent drifts through it once. `about` (tracked) names the version in
/// its tooltip.
pub(crate) fn update_pill(
    about: impl Fn() -> String + 'static,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    let arrival = motion().entering(rise_in(-RISE_SM, SLOW_MS, 0.0));
    let wash = motion().entering(arrival_wash());
    let clear = || theme().primary.opacity(0.0);
    view().flex_shrink(0.0).bind_motion(&arrival).child(
        sized_icon_label_button(
            Variant::Tint,
            ButtonSize::Sm,
            Icon::Download,
            tr("update.restart"),
        )
        .relative()
        .overflow_hidden()
        .tooltip(tip(about, Placement::Bottom))
        .on_press(on_press)
        .child(
            view()
                .absolute()
                .inset_0()
                .pointer_events(PointerEvents::None)
                .bg_linear_to_r()
                .gradient_from(clear)
                .gradient_via(|| theme().primary.opacity(0.30))
                .gradient_to(clear)
                .bind_motion(&wash),
        ),
    )
}

/// Where the update stands: what its glyph and words say.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Standing {
    pub(crate) tone: UpdateTone,
    pub(crate) glyph: Icon,
    pub(crate) words: String,
    /// How far a download is, where that is known.
    pub(crate) percent: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpdateTone {
    Quiet,
    Good,
    Bad,
}

/// What a version brings (tracked), to read and to copy from.
pub(crate) fn release_notes(notes: impl Fn() -> String + 'static) -> impl IntoElement {
    text(notes)
        .text_sm()
        .text_color(move || theme().foreground)
        .text_pretty()
        .selectable(true)
}

/// The line of a [`Standing`] (tracked), with a slim meter at its end during
/// a download. Its words can be selected, an error's to pass it on.
pub(crate) fn update_standing(standing: Memo<Standing>) -> impl IntoElement {
    let tone = move || standing.with(|standing| standing.tone);
    let glyph = computed(move || standing.with(|standing| standing.glyph));
    let percent = move || standing.with(|standing| standing.percent);
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .child(dynamic(move || {
            icon(glyph.get(), IconSize::Md).text_color(move || match tone() {
                UpdateTone::Quiet => theme().muted_foreground,
                UpdateTone::Good => success_color(),
                UpdateTone::Bad => theme().destructive,
            })
        }))
        .child(
            text(move || standing.with(|standing| standing.words.clone()))
                .flex_1()
                .min_w(px(0.0))
                .text_sm()
                .text_color(move || theme().foreground)
                .tabular_nums()
                .selectable(true),
        )
        .child(when(
            move || percent().is_some(),
            move || {
                view()
                    .w(METER_WIDTH)
                    .flex_shrink(1.0)
                    .child(progress_bar(tr("update.downloading_short"), move || {
                        percent().map_or(0.0, f32::from)
                    }))
            },
        ))
}
