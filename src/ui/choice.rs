//! A segmented choice: a few options side by side, exactly one picked (a
//! theme, a language). Semantically a radio group: one Tab stop, arrows
//! move and pick, Space picks; each option is a radio named by its label.
//! A stacked choice puts its options one per full-width row instead, the
//! picked one checked, where fingers press. A [`select`] holds a longer or
//! growing set of options behind the one picked.

use std::rc::Rc;

use nsh_base::{MenuElement, radio, radio_group, theme};
use nsh_core::prelude::*;

use super::{
    UiLabel,
    form::{Setting, setting},
    icon::{Icon, IconSize, icon},
    menu::{check_menu_item, dropdown_field_trigger, menu},
    motion::settle,
    tokens::{
        DISABLED_OPACITY, GROUP_INSET, HAIRLINE, RING_WIDTH, SWATCH_SIZE, control_height,
        small_radius, touch_slop,
    },
};
use crate::i18n::tr;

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
    stacked: bool,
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
        stacked: false,
    }
}

/// A select among `options`, named by the translation of `label` and what is
/// picked. The caller owns the value, as a [`choice`]'s does.
pub(crate) fn select<T: Copy + PartialEq + 'static>(
    label: &'static str,
    options: Vec<ChoiceOption<T>>,
    selected: impl Fn() -> T + Copy + 'static,
    on_select: impl Fn(T) + Copy + 'static,
) -> MenuElement {
    let labels: Rc<[(T, UiLabel)]> = options
        .into_iter()
        .map(|option| (option.value, option.label))
        .collect();
    let items = Rc::clone(&labels);
    let shown = move || {
        let now = selected();
        labels
            .iter()
            .find(|(value, _)| *value == now)
            .map(|(_, label)| label.resolve())
            .unwrap_or_default()
    };
    let named = shown.clone();
    let trigger = dropdown_field_trigger(
        shown,
        move || format!("{}, {}", nsh_core::t!(label), named()),
        || true,
    );
    menu(trigger, false).children(
        items
            .iter()
            .cloned()
            .map(|(value, label)| {
                check_menu_item(
                    move || label.resolve().to_string(),
                    move || selected() == value,
                    move || on_select(value),
                )
            })
            .collect::<Vec<_>>(),
    )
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

    /// The choice as a form's row, its label at the start; a stacked one
    /// goes under it.
    pub(crate) fn row(self) -> Setting {
        let row = setting(tr(self.label));
        if self.stacked {
            row.stacked().control(self)
        } else {
            row.control(self)
        }
    }

    /// One option per full-width row where fingers press (a settings
    /// section's choice), so a long list or long labels never crowd a
    /// phone's width; side by side with a pointer.
    pub(crate) fn stacked(mut self) -> Self {
        self.stacked = !is_desktop();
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
            stacked,
        } = self;
        let reduced = reduce_motion();
        let disabled_for_group = Rc::clone(&disabled);
        let height = px(control_height().0 - 2.0 * GROUP_INSET.0);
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
            if stacked {
                return stacked_option(value, label, swatch, picked, on_select, disabled, reduced);
            }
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
                .min_h(height)
                .hit_slop(touch_slop(height))
                .px_2p5()
                .rounded(small_radius)
                .border(HAIRLINE)
                .border_color(AdaptiveColor::TRANSPARENT)
                .hover(|s| s.bg(move || theme().card.opacity(0.5)))
                .checked_style(|s| {
                    s.bg(move || theme().card)
                        .border_color(move || theme().border)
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
                .into_element()
        });
        let group = radio_group()
            .accessibility_label(move || Some(SharedString::from(nsh_core::t!(label))))
            .opacity(move || {
                if disabled_for_group() {
                    DISABLED_OPACITY
                } else {
                    1.0
                }
            });
        if stacked {
            // The rows' washes reach the card's inset; their text keeps
            // the card's edge.
            return group
                .mx(px(-12.0))
                .gap_0p5()
                .children(items.collect::<Vec<_>>())
                .into_element();
        }
        group
            .flex_row()
            .flex_wrap()
            .self_start()
            .gap_0p5()
            .p(GROUP_INSET)
            .rounded(move || theme().radius)
            .bg(move || theme().secondary)
            .children(items.collect::<Vec<_>>())
            .into_element()
    }
}

/// One option of a stacked choice: a full-width row, its swatch and label
/// at the start, a check at the end while it is the one picked.
fn stacked_option<T: Copy + PartialEq + 'static>(
    value: T,
    label: UiLabel,
    swatch: Option<AdaptiveColor>,
    picked: impl Fn() -> bool + Clone + 'static,
    on_select: Rc<dyn Fn(T)>,
    disabled: Rc<dyn Fn() -> bool>,
    reduced: bool,
) -> AnyElement {
    let shown = picked.clone();
    let item = radio()
        .checked(picked)
        .disabled(move || disabled())
        .on_change(move |_: &bool| on_select(value))
        .flex_row()
        .items_center()
        .gap_3()
        .min_h(control_height())
        .px_3()
        .rounded(small_radius)
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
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
                .flex_1()
                .min_w(px(0.0))
                .text_sm()
                .text_color(move || theme().foreground),
        )
        // Held in place while hidden, so picking another moves only the
        // check.
        .child(
            view()
                .opacity(move || if shown() { 1.0_f32 } else { 0.0 })
                .child(icon(Icon::Check, IconSize::Md).text_color(move || theme().primary)),
        )
        .into_element()
}
