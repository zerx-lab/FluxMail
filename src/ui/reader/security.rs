//! How the reader shows who really sent a message, what became of it and how
//! it was protected: one quiet mark beside the sender, and bars that take the
//! page's attention only when something is wrong.

use nsh_base::theme;
use nsh_core::{LineHeight, LiveRegion, prelude::*};

use crate::ui::{
    icon::{Icon, IconSize, icon},
    motion::{FAST_MS, INSTANT_MS, RISE_SM, rise_in},
    tokens::{RING_WIDTH, control_height, small_radius},
};

/// How much a fact about the message asks for attention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tone {
    /// Nothing to act on.
    Quiet,
    /// Something is wrong with the message.
    Alert,
}

impl Tone {
    fn accent(self) -> AdaptiveColor {
        match self {
            Tone::Quiet => theme().muted_foreground,
            Tone::Alert => theme().destructive,
        }
    }
}

/// A part of the reader the keyboard focus can be put on. Tab stops at it
/// only while `active` holds.
pub(crate) fn landing(
    name: impl Fn() -> String + 'static,
    active: impl Fn() -> bool + 'static,
) -> View {
    view()
        .role(AccessibilityRole::Group)
        .label(move || SharedString::from(name()))
        .focusable(active)
        .rounded(move || theme().radius)
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
}

/// Something wrong that may turn up after the message is on the screen:
/// screen readers read it at once.
pub(crate) fn warning(element: View) -> View {
    element
        .role(AccessibilityRole::Alert)
        .accessibility_live_region(|| LiveRegion::Assertive)
}

/// The mark beside the sender: icons alone while all is well, an icon with
/// `label` on a tint when it is not. `protected` adds that the message came
/// encrypted or signed, `glyph` what is known of its sender. `name` says the
/// same to screen readers. It is the trigger of a popover, which installs
/// its press handler and is `open`. On touch screens its area reaches past
/// the chip drawn, over the space around the line it sits on.
pub(crate) fn trust_mark(
    tone: Tone,
    protected: bool,
    glyph: Option<Icon>,
    label: Option<&'static str>,
    open: impl Fn() -> bool + 'static,
    name: impl Fn() -> String + 'static,
) -> View {
    let (height, area) = if is_desktop() {
        (px(20.0), px(20.0))
    } else {
        (px(26.0), control_height())
    };
    let chip =
        view()
            .flex_row()
            .flex_shrink(0.0)
            .items_center()
            .justify_center()
            .gap_1()
            .min_h(height)
            .min_w(height)
            .when(label.is_some(), |mark| mark.px_1p5())
            .rounded(small_radius)
            .bg(move || match tone {
                _ if open() => theme().secondary,
                Tone::Quiet => theme().accent.opacity(0.0),
                Tone::Alert => theme().destructive.opacity(0.1),
            })
            .group_hover(|s| {
                s.bg(move || match tone {
                    Tone::Quiet => theme().accent,
                    Tone::Alert => theme().destructive.opacity(0.16),
                })
            })
            .group_active(|s| s.bg(move || theme().secondary))
            .transition_colors()
            .duration(INSTANT_MS)
            .child(protected.then(|| {
                icon(Icon::Lock, IconSize::Sm).text_color(move || theme().muted_foreground)
            }))
            .child(glyph.map(|glyph| icon(glyph, IconSize::Sm).text_color(move || tone.accent())))
            .child(label.map(|label| {
                text(crate::i18n::tr(label))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || theme().destructive)
            }));
    view()
        .group()
        .test_id("reader-trust")
        .role(AccessibilityRole::Button)
        .label(move || SharedString::from(name()))
        .focusable(true)
        .flex_shrink(0.0)
        .items_center()
        .justify_center()
        .min_h(area)
        .min_w(area)
        .my(px((height.0 - area.0) / 2.0))
        .rounded(small_radius)
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .child(chip)
}

/// A bar above the message: what it is about, what follows from it, and what
/// can be done. The actions wrap below the text where the column is narrow.
pub(crate) fn notice(
    tone: Tone,
    glyph: Icon,
    title: impl IntoReactive<SharedString>,
    detail: impl IntoElement,
    actions: impl IntoElement,
) -> View {
    let entrance = motion().entering(rise_in(RISE_SM, FAST_MS, 0.0));
    view()
        .bind_motion(&entrance)
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_x_3()
        .gap_y_2()
        .px_3()
        .py_2()
        .min_h(control_height() + px(8.0))
        .rounded(move || theme().radius)
        .bg(move || match tone {
            Tone::Quiet => theme().muted,
            Tone::Alert => theme().destructive.opacity(0.06),
        })
        .child(
            view()
                .flex_1()
                .min_w(px(200.0))
                .flex_row()
                .items_start()
                .gap_2p5()
                .child(
                    icon(glyph, IconSize::Sm)
                        .mt_0p5()
                        .text_color(move || tone.accent()),
                )
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap_0p5()
                        .child(
                            text(title)
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(move || match tone {
                                    Tone::Quiet => theme().foreground,
                                    Tone::Alert => theme().destructive,
                                }),
                        )
                        .child(detail),
                ),
        )
        .child(actions)
}

/// The row of a notice's buttons.
pub(crate) fn notice_actions() -> View {
    view().flex_row().flex_wrap().items_center().gap_1p5()
}

/// Secondary text of a bar or the trust card.
pub(crate) fn fine_print(value: impl IntoReactive<SharedString>) -> Text {
    text(value)
        .text_xs()
        .line_height(LineHeight::Multiple(1.45))
        .selectable(true)
        .text_color(move || theme().muted_foreground)
}

/// The frame of the trust card's content.
pub(crate) fn trust_card() -> View {
    view().p_4().gap_3()
}

/// What the trust card concludes, in a sentence, and why.
pub(crate) fn trust_summary(
    tone: Tone,
    glyph: Icon,
    title: impl IntoReactive<SharedString>,
    explanation: impl IntoReactive<SharedString>,
) -> View {
    view()
        .flex_row()
        .items_start()
        .gap_2p5()
        .child(
            icon(glyph, IconSize::Md)
                .mt_0p5()
                .text_color(move || tone.accent()),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_1()
                .child(
                    text(title)
                        .role(AccessibilityRole::Header)
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().popover_foreground),
                )
                .child(fine_print(explanation)),
        )
}

/// One technical check: its name in a fixed lane, its result, and the facts
/// behind it.
pub(crate) fn check_row(
    name: &'static str,
    result: impl IntoReactive<SharedString>,
    facts: Vec<String>,
) -> View {
    view()
        .flex_row()
        .items_start()
        .gap_3()
        .child(
            text(name)
                .w(px(48.0))
                .flex_shrink(0.0)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().muted_foreground),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    text(result)
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().popover_foreground),
                )
                .children(facts.into_iter().map(fine_print)),
        )
}

/// What became of the message for one recipient.
pub(crate) fn outcome_row(
    tone: Tone,
    glyph: Icon,
    address: SharedString,
    result: impl IntoReactive<SharedString>,
    detail: Option<SharedString>,
) -> View {
    view()
        .flex_row()
        .items_start()
        .gap_2()
        .child(
            icon(glyph, IconSize::Sm)
                .mt_0p5()
                .text_color(move || tone.accent()),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .gap_x_2()
                        .child(
                            text(address)
                                .text_xs()
                                .selectable(true)
                                .text_color(move || theme().foreground),
                        )
                        .child(text(result).text_xs().text_color(move || tone.accent())),
                )
                .child(detail.map(fine_print)),
        )
}
