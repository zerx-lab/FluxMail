//! A segmented choice: a few options side by side, exactly one picked (a
//! theme, a language). Semantically a radio group: one Tab stop, arrows
//! move and pick, Space picks; each option is a radio named by its label.

use std::rc::Rc;

use nsh_base::{radio, radio_group, theme};
use nsh_core::prelude::*;

use super::{
    UiLabel,
    motion::settle,
    tokens::{DISABLED_OPACITY, HAIRLINE, RING_WIDTH, SWATCH_SIZE, control_height, touch_slop},
};

/// The padding between the group's edge and its options: the options'
/// corners are the group's, less it, so the two curves stay concentric.
const INSET: f32 = 2.0;

/// One option: its value, its label's key, and a swatch of its color where
/// the option is one.
pub(crate) struct ChoiceOption<T> {
    value: T,
    label: UiLabel,
    swatch: Option<AdaptiveColor>,
}

/// An option labelled by the translation of `label`.
pub(crate) fn option<T>(value: T, label: &'static str) -> ChoiceOption<T> {
    option_label(value, UiLabel::Key(label))
}

/// An option labelled by either a locale key or runtime extension text.
pub(crate) fn option_label<T>(value: T, label: UiLabel) -> ChoiceOption<T> {
    ChoiceOption {
        value,
        label,
        swatch: None,
    }
}

impl<T> ChoiceOption<T> {
    /// Shows `color` in front of the label: the option is that color.
    pub(crate) fn swatch(mut self, color: AdaptiveColor) -> Self {
        self.swatch = Some(color);
        self
    }
}

/// A choice among `options`, named `label` for screen readers (the
/// translation of a key: the section's title, say). The caller owns the
/// value: `selected` reads it, `on_select` sets it.
pub(crate) struct Choice<T> {
    label: &'static str,
    options: Vec<ChoiceOption<T>>,
    selected: Rc<dyn Fn() -> T>,
    on_select: Rc<dyn Fn(T)>,
    disabled: Rc<dyn Fn() -> bool>,
    auto_focus: bool,
}

pub(crate) fn choice<T: Copy + PartialEq + 'static>(
    label: &'static str,
    options: Vec<ChoiceOption<T>>,
    selected: impl Fn() -> T + 'static,
    on_select: impl Fn(T) + 'static,
) -> Choice<T> {
    Choice {
        label,
        options,
        selected: Rc::new(selected),
        on_select: Rc::new(on_select),
        disabled: Rc::new(|| false),
        auto_focus: false,
    }
}

impl<T: Copy + PartialEq + 'static> Choice<T> {
    /// Start keyboard navigation on the currently selected option.
    pub(crate) fn auto_focus(mut self) -> Self {
        self.auto_focus = is_desktop();
        self
    }

    /// Takes no input while `disabled` holds.
    pub(crate) fn disabled(mut self, disabled: impl Fn() -> bool + 'static) -> Self {
        self.disabled = Rc::new(disabled);
        self
    }
}

impl<T: Copy + PartialEq + 'static> IntoElement for Choice<T> {
    fn into_element(self) -> AnyElement {
        let Self {
            label,
            options,
            selected,
            on_select,
            disabled,
            auto_focus,
        } = self;
        let reduced = reduce_motion();
        let disabled_for_group = Rc::clone(&disabled);
        let items = options.into_iter().map(move |option| {
            let ChoiceOption {
                value,
                label,
                swatch,
            } = option;
            let picked = {
                let selected = Rc::clone(&selected);
                move || selected() == value
            };
            let on_select = Rc::clone(&on_select);
            let disabled = Rc::clone(&disabled);
            let item = radio()
                .when(auto_focus && untracked(&picked), |item| {
                    let initial = element_ref();
                    let pending = stored(true);
                    item.element_ref(&initial)
                        .on_layout(move |_: &Bounds<Points>| {
                            if pending.replace(false) {
                                initial.focus();
                            }
                        })
                })
                .checked(picked.clone())
                .disabled(move || disabled())
                .on_change(move |_: &bool| on_select(value))
                .flex_row()
                .items_center()
                .gap_1p5()
                .min_h(px(control_height().0 - 2.0 * INSET))
                .hit_slop(touch_slop(px(control_height().0 - 2.0 * INSET)))
                .px_2p5()
                .rounded(move || px((theme().radius.0 - INSET).max(0.0)))
                .hover(|s| s.bg(move || theme().card.opacity(0.5)))
                .checked_style(|s| {
                    s.bg(move || theme().card)
                        .border(HAIRLINE)
                        .border_color(move || theme().border.opacity(0.5))
                        .shadow_xs()
                })
                .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring));
            settle(item, reduced)
                .child(swatch.map(|color| {
                    view()
                        .w(SWATCH_SIZE)
                        .h(SWATCH_SIZE)
                        .rounded_full()
                        .bg(color)
                }))
                .child(
                    text(move || label.resolve())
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
        });
        radio_group()
            .accessibility_label(move || Some(SharedString::from(nsh_core::t!(label))))
            .flex_row()
            .flex_wrap()
            .self_start()
            .gap_0p5()
            .p(px(INSET))
            .rounded(move || theme().radius)
            .bg(move || theme().muted.opacity(0.85))
            .border(HAIRLINE)
            .border_color(move || theme().border.opacity(0.6))
            .opacity(move || {
                if disabled_for_group() {
                    DISABLED_OPACITY
                } else {
                    1.0
                }
            })
            .children(items.collect::<Vec<_>>())
            .into_element()
    }
}
