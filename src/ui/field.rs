//! A labelled text field, the visible label of a control, and the inline
//! error that goes under a form.

use std::rc::Rc;

use nsh_base::{input, theme};
use nsh_core::AccessibilityState;
use nsh_core::prelude::*;

use super::{
    motion::{FAST_MS, INSTANT_MS, RISE_SM, rise_in},
    tokens::{RING_WIDTH, control_height},
};
use crate::i18n::tr;

/// The visible label above a control that has none of its own.
pub(crate) fn caption(label: impl IntoReactive<SharedString>) -> Text {
    text(label)
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .text_color(move || theme().foreground)
}

/// A text field with its visible label above it. The field's value lives in
/// the caller's signal (a controlled input); the caller decides what
/// submitting (Return) does.
pub(crate) struct TextField {
    label: &'static str,
    value: Signal<String>,
    placeholder: Option<&'static str>,
    optional: bool,
    email: bool,
    masked: bool,
    multiline: bool,
    disabled: Option<Rc<dyn Fn() -> bool>>,
    on_edit: Option<Rc<dyn Fn()>>,
    on_submit: Option<Rc<dyn Fn()>>,
}

/// A field named by the translation of `label` that edits `value`.
pub(crate) fn text_field(label: &'static str, value: Signal<String>) -> TextField {
    TextField {
        label,
        value,
        placeholder: None,
        optional: false,
        email: false,
        masked: false,
        multiline: false,
        disabled: None,
        on_edit: None,
        on_submit: None,
    }
}

impl TextField {
    /// Shown while the field is empty: the translation of `placeholder`, an
    /// example, never the label.
    pub(crate) fn placeholder(mut self, placeholder: &'static str) -> Self {
        self.placeholder = Some(placeholder);
        self
    }

    /// Marks the field as one that may stay empty.
    pub(crate) fn optional(mut self) -> Self {
        self.optional = true;
        self
    }

    /// Holds an email address: the email keyboard, no capitalizing or
    /// correcting.
    pub(crate) fn email(mut self) -> Self {
        self.email = true;
        self
    }

    /// Hides credential text and disables correction.
    pub(crate) fn masked(mut self) -> Self {
        self.masked = true;
        self
    }

    /// Allows line breaks in a longer text field.
    pub(crate) fn multiline(mut self) -> Self {
        self.multiline = true;
        self
    }

    /// Locks editing and exposes the disabled state while busy.
    pub(crate) fn disabled(mut self, disabled: impl Fn() -> bool + 'static) -> Self {
        self.disabled = Some(Rc::new(disabled));
        self
    }

    /// Runs after the user changed the text.
    pub(crate) fn on_edit(mut self, on_edit: impl Fn() + 'static) -> Self {
        self.on_edit = Some(Rc::new(on_edit));
        self
    }

    /// Runs when the user submits from the field (Return).
    pub(crate) fn on_submit(mut self, on_submit: impl Fn() + 'static) -> Self {
        self.on_submit = Some(Rc::new(on_submit));
        self
    }
}

impl IntoElement for TextField {
    fn into_element(self) -> AnyElement {
        let Self {
            label,
            value,
            placeholder,
            optional,
            email,
            masked,
            multiline,
            disabled,
            on_edit,
            on_submit,
        } = self;
        let caption = view()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
                text(tr(label))
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || theme().foreground),
            )
            .when(optional, |caption| {
                caption.child(
                    text(tr("common.optional"))
                        .text_xs()
                        .text_color(move || theme().muted_foreground),
                )
            });
        let readonly = disabled.clone();
        let can_edit = disabled.clone();
        let control = input()
            .label(tr(label))
            .readonly(move || readonly.as_ref().is_some_and(|disabled| disabled()))
            .accessibility_state(move || AccessibilityState {
                disabled: disabled.as_ref().is_some_and(|disabled| disabled()),
                ..AccessibilityState::default()
            })
            .value(move || value.get())
            .placeholder(move || placeholder.map(|key| nsh_core::t!(key)).unwrap_or_default())
            .on_change(move |next: &str| {
                if can_edit.as_ref().is_some_and(|disabled| disabled()) {
                    return;
                }
                value.set(next.to_owned());
                if let Some(on_edit) = &on_edit {
                    on_edit();
                }
            })
            .on_submit(move |_: &str| {
                if let Some(on_submit) = &on_submit {
                    on_submit();
                }
            })
            .when(email, |control| {
                control
                    .keyboard_type(KeyboardType::Email)
                    .auto_capitalize(AutoCapitalize::None)
                    .auto_correct(false)
            })
            .when(masked, |control| {
                control
                    .masked(true)
                    .auto_capitalize(AutoCapitalize::None)
                    .auto_correct(false)
            })
            .when(multiline, |control| control.multiline(true).h_32().py_2())
            .min_h(control_height())
            .px_3()
            .text_sm()
            .text_color(move || theme().foreground)
            .placeholder_color(move || color(theme().muted_foreground))
            .rounded(move || theme().radius)
            .border_1()
            .border_color(move || theme().input)
            .transition_colors()
            .duration(INSTANT_MS)
            .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring));
        view().gap_1().child(caption).child(control).into_element()
    }
}

/// An error message under the control it is about, announced to screen
/// readers when it appears and risen into view with a fade.
pub(crate) fn inline_error(message: impl IntoReactive<SharedString>) -> impl IntoElement {
    let entrance = motion().entering(rise_in(RISE_SM, FAST_MS, 0.0));
    text(message)
        .role(AccessibilityRole::Alert)
        .bind_motion(&entrance)
        .text_sm()
        .text_color(move || theme().destructive)
}
