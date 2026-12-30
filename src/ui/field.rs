//! A labelled text field, the search fields, the visible label of a control,
//! and the inline error that goes under a form.

use std::{rc::Rc, time::Duration};

use nsh_base::{input, theme};
use nsh_core::AccessibilityState;
use nsh_core::element::{Input, KeyOptions, on_key_with};
use nsh_core::keymap::When;
use nsh_core::prelude::*;

use super::{
    button::{ButtonSize, sized_icon_button},
    form::setting,
    glass::{Host, Weight, material, native_glass},
    icon::{Icon, IconSize, icon},
    motion::{FAST_MS, INSTANT_MS, RISE_SM, fade_in, rise_in},
    tokens::{HAIRLINE, RING_WIDTH, SHORT_FIELD_WIDTH, control_height, small_radius},
};
use crate::i18n::tr;

/// How long typing rests before a search asks for results.
pub(crate) const TYPING_PAUSE: Duration = Duration::from_millis(125);

/// How wide the search field in a page's toolbar grows.
const TOOLBAR_SEARCH_WIDTH: Points = px(240.0);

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
    placeholder_text: Option<Rc<dyn Fn() -> String>>,
    optional: bool,
    keyboard_type: KeyboardType,
    multiline: bool,
    auto_focus: bool,
    masked: bool,
    code: bool,
    inline: bool,
    beside: Option<AnyElement>,
    handle: Option<ElementRef>,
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
        placeholder_text: None,
        optional: false,
        keyboard_type: KeyboardType::Default,
        multiline: false,
        auto_focus: false,
        masked: false,
        code: false,
        inline: false,
        beside: None,
        handle: None,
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

    /// Shown while the field is empty: reactive text, such as the account's
    /// login name.
    pub(crate) fn placeholder_value(mut self, placeholder: impl Fn() -> String + 'static) -> Self {
        self.placeholder_text = Some(Rc::new(placeholder));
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
        self.keyboard_type = KeyboardType::Email;
        self
    }

    /// Holds a phone number, using the phone keyboard on touch devices.
    pub(crate) fn phone(mut self) -> Self {
        self.keyboard_type = KeyboardType::Phone;
        self
    }

    /// Holds digits only, such as a code sent by email.
    pub(crate) fn digits(mut self) -> Self {
        self.keyboard_type = KeyboardType::Number;
        self
    }

    /// A multiline field for prose such as notes.
    pub(crate) fn multiline(mut self) -> Self {
        self.multiline = true;
        self
    }

    /// Receives the initial focus when a pointer-and-keyboard form opens.
    pub(crate) fn auto_focus(mut self) -> Self {
        self.auto_focus = is_desktop();
        self
    }

    /// Hides credential text and disables correction.
    pub(crate) fn masked(mut self) -> Self {
        self.masked = true;
        self
    }

    /// Holds text a machine reads (a host, a client ID, a key): no
    /// capitalizing or correcting.
    pub(crate) fn code(mut self) -> Self {
        self.code = true;
        self
    }

    /// A form's row: the label at its start, the field at its end.
    pub(crate) fn inline(mut self) -> Self {
        self.inline = true;
        self
    }

    /// Puts a control on the field's line, after it: a button that fetches
    /// what goes in it.
    pub(crate) fn beside(mut self, control: impl IntoElement) -> Self {
        self.beside = Some(control.into_element());
        self
    }

    /// The handle that moves the focus here, as Return in the field before
    /// does.
    pub(crate) fn handle(mut self, handle: ElementRef) -> Self {
        self.handle = Some(handle);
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
            placeholder_text,
            optional,
            keyboard_type,
            multiline,
            auto_focus,
            masked,
            code,
            inline,
            beside,
            handle,
            disabled,
            on_edit,
            on_submit,
        } = self;
        let readonly = disabled.clone();
        let can_edit = disabled.clone();
        let control = match handle {
            Some(handle) => input().element_ref(&handle),
            None => input(),
        };
        let control = control
            .label(tr(label))
            .auto_focus(auto_focus)
            .multiline(multiline)
            .keyboard_type(keyboard_type)
            .readonly(move || readonly.as_ref().is_some_and(|disabled| disabled()))
            .accessibility_state(move || AccessibilityState {
                disabled: disabled.as_ref().is_some_and(|disabled| disabled()),
                ..AccessibilityState::default()
            })
            .value(move || value.get())
            .placeholder(move || {
                placeholder_text.as_ref().map_or_else(
                    || placeholder.map(|key| nsh_core::t!(key)).unwrap_or_default(),
                    |text| text(),
                )
            })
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
            .masked(masked)
            .when(
                keyboard_type != KeyboardType::Default || masked || code,
                |control| {
                    control
                        .auto_capitalize(AutoCapitalize::None)
                        .auto_correct(false)
                },
            )
            .min_h(control_height())
            .when(multiline, |control| control.min_h(px(96.0)).py_2())
            .px_3()
            .text_sm()
            .text_color(move || theme().foreground)
            .placeholder_color(move || color(theme().muted_foreground))
            .rounded(move || theme().radius)
            .bg(move || theme().card)
            .border(HAIRLINE)
            .border_color(move || theme().input)
            .transition_colors()
            .duration(INSTANT_MS)
            .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring));
        let control = match beside {
            Some(beside) => view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(control.flex_1().min_w(px(0.0)))
                .child(beside)
                .into_element(),
            None => control.into_element(),
        };
        if inline {
            return setting(tr(label)).text_field(control).into_element();
        }
        view()
            .gap_1()
            .child(field_heading(label, optional))
            .child(control)
            .into_element()
    }
}

/// The label above a form control, followed by a muted "Optional" when the
/// control may stay empty.
pub(super) fn field_heading(label: &'static str, optional: bool) -> View {
    view()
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
        })
}

/// Two fields on one line: `main` takes the room, and `aside` (a short
/// value, a port) keeps a narrow column at the end.
pub(crate) fn field_row(main: impl IntoElement, aside: impl IntoElement) -> impl IntoElement {
    view()
        .flex_row()
        .items_start()
        .gap_3()
        .child(view().flex_1().min_w(px(0.0)).child(main))
        .child(view().w(SHORT_FIELD_WIDTH).flex_shrink(0.0).child(aside))
}

/// The search field at the top of a list: no visible label (`label`, a
/// key, names it for screen readers), a magnifier before the text, and a
/// clear button at its end while `clearable` holds (text typed or a search
/// shown). Return runs `on_submit`; the clear button runs `on_clear`, as
/// does Escape while the field has the focus and holds text.
pub(crate) fn search_field(
    label: &'static str,
    value: Signal<String>,
    clearable: impl Fn() -> bool + Copy + 'static,
    on_submit: impl Fn() + 'static,
    on_clear: impl Fn() + Clone + 'static,
) -> impl IntoElement {
    search_with_ref(label, value, clearable, on_submit, on_clear, element_ref())
}

/// The filled pill a search field is where fingers press.
pub(super) fn touch_search_frame(frame: View) -> View {
    let frame = frame.ps_3p5().pe_1().rounded_full();
    if native_glass() {
        return material(Host::Window).lay(frame, Weight::Mark, || theme().popover);
    }
    frame
        .bg(move || theme().foreground.opacity(0.055))
        .focus_within(|s| s.bg(move || theme().foreground.opacity(0.08)))
}

pub(crate) fn search_with_ref(
    label: &'static str,
    value: Signal<String>,
    clearable: impl Fn() -> bool + Copy + 'static,
    on_submit: impl Fn() + 'static,
    on_clear: impl Fn() + Clone + 'static,
    handle: ElementRef,
) -> impl IntoElement {
    let control = search_input(
        &handle,
        label,
        move || value.get(),
        move |next: &str| value.set(next.to_owned()),
        on_clear.clone(),
    )
    .on_submit(move |_: &str| on_submit())
    .when(!is_desktop(), |control| control.text_base());
    let frame = view().transition_colors().duration(INSTANT_MS);
    // Where fingers press it is a filled pill, as the platforms draw theirs.
    let frame = if is_desktop() {
        frame
            .ps_2p5()
            .pe_1()
            .rounded(move || theme().radius)
            .bg(move || theme().card.opacity(0.7))
            .border(HAIRLINE)
            .border_color(move || theme().input)
            .focus_within(|s| {
                s.bg(move || theme().card)
                    .ring(RING_WIDTH)
                    .ring_color(move || theme().ring)
            })
    } else {
        touch_search_frame(frame)
    };
    search_row(frame, control, clearable, on_clear)
}

/// The search field in a page's toolbar, over text the page keeps: `value`
/// reads it and `change` writes it, as the clear button and Escape do. It is
/// named by `label` (a key) and found by `id`. Quiet with a pointer; the
/// touch pill where fingers press.
pub(super) fn toolbar_search(
    id: &'static str,
    label: &'static str,
    value: impl Fn() -> String + Copy + 'static,
    change: impl Fn(&str) + Copy + 'static,
    handle: ElementRef,
) -> impl IntoElement {
    let clear = move || change("");
    let control = search_input(&handle, label, value, change, clear).test_id(id);
    let frame = view().min_w(px(0.0));
    let frame = if is_desktop() {
        frame
            .w(TOOLBAR_SEARCH_WIDTH)
            .flex_shrink(1.0)
            .ps_2()
            .pe_1()
            .rounded(small_radius)
            .bg(move || theme().muted)
            .focus_within(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
    } else {
        touch_search_frame(frame.flex_1())
    };
    search_row(
        frame,
        control,
        move || !value().is_empty(),
        move || {
            clear();
            handle.focus();
        },
    )
}

/// The text box of a search field, over what `value` reads and `change`
/// writes. While it has the focus and holds text, Escape runs `clear` and
/// goes no further; without text Escape is left to what is around it.
fn search_input(
    handle: &ElementRef,
    label: &'static str,
    value: impl Fn() -> String + Copy + 'static,
    change: impl Fn(&str) + 'static,
    clear: impl Fn() + Clone + 'static,
) -> Input {
    let focused = signal(false);
    let holds = computed(move || focused.get() && !value().is_empty());
    effect(move || {
        if holds.get() {
            // While text is edited, only a binding that asks for it has Escape.
            let options = KeyOptions {
                when: When::Always,
                ..KeyOptions::default()
            };
            let clear = clear.clone();
            on_key_with("escape", options, move |_| clear());
        }
    });
    input()
        .element_ref(handle)
        .label(tr(label))
        .flex_1()
        .min_w(px(0.0))
        .self_stretch()
        .value(value)
        .placeholder(tr(label))
        .on_change(move |next: &str| change(next))
        .on_focus(move || focused.set(true))
        .on_blur(move || focused.set(false))
        .auto_correct(false)
        .text_sm()
        .text_color(move || theme().foreground)
        .placeholder_color(move || color(theme().muted_foreground))
}

/// A search field's content in its `frame`: a magnifier, the text box and,
/// while `clearable` holds, the button that clears it.
fn search_row(
    frame: View,
    control: Input,
    clearable: impl Fn() -> bool + Copy + 'static,
    on_clear: impl Fn() + Clone + 'static,
) -> View {
    frame
        .flex_row()
        .items_center()
        .gap_2()
        .min_h(control_height())
        .child(icon(Icon::Search, IconSize::Md).text_color(move || theme().muted_foreground))
        .child(control)
        .child(when(clearable, move || {
            let on_clear = on_clear.clone();
            let entrance = motion().entering(fade_in(INSTANT_MS));
            sized_icon_button(ButtonSize::Xs, Icon::Close, tr("mail.clear_search"))
                .bind_motion(&entrance)
                .on_press(on_clear)
        }))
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
