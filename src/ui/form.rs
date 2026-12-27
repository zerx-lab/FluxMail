//! Grouped forms, the one layout of the settings and of the dialogs that
//! hold options: a card of rows with hairlines between them. A row says what
//! it sets at its start and has its control at its end; controls of one kind
//! share one width, so their edges line up down the card.

use std::rc::Rc;

use nsh_base::theme;
use nsh_core::prelude::*;

use super::{
    page::card_surface,
    rows::group_heading,
    tokens::{HAIRLINE, SELECT_WIDTH, form_row_height},
};

/// A row being described: its label, and what [`Setting`]'s methods add.
pub(crate) struct Setting {
    label: Rc<dyn Fn() -> String>,
    hint: Option<Rc<dyn Fn() -> String>>,
    control: Option<AnyElement>,
    stacked: bool,
}

/// A row named `label` (tracked; a translated text is [`tr`](crate::i18n::tr)).
pub(crate) fn setting(label: impl Fn() -> String + 'static) -> Setting {
    Setting {
        label: Rc::new(label),
        hint: None,
        control: None,
        stacked: false,
    }
}

impl Setting {
    /// One quiet line under the label (tracked), only for what the label and
    /// the control do not say already. An empty one takes no room.
    pub(crate) fn hint(mut self, hint: impl Fn() -> String + 'static) -> Self {
        self.hint = Some(Rc::new(hint));
        self
    }

    /// The control at the row's end, as wide as it is. It moves under the
    /// label where the row is too narrow for both.
    pub(crate) fn control(mut self, control: impl IntoElement) -> Self {
        self.control = Some(control.into_element());
        self
    }

    /// A select or a field at the row's end, at the width they all share.
    pub(crate) fn field(self, field: impl IntoElement) -> Self {
        let slot = view()
            .when(is_desktop(), |slot| slot.w(SELECT_WIDTH))
            .when(!is_desktop(), |slot| {
                slot.w(move || px(168.0 * font_scale().max(1.0)))
            })
            .child(field);
        self.control(slot)
    }

    /// Puts the control under the label, over the row's whole width.
    pub(crate) fn stacked(mut self) -> Self {
        self.stacked = true;
        self
    }
}

impl IntoElement for Setting {
    fn into_element(self) -> AnyElement {
        let Self {
            label,
            hint,
            control,
            stacked,
        } = self;
        let labels = view()
            .gap_0p5()
            .child(
                text(move || label())
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || theme().foreground),
            )
            .child(hint.map(optional_hint));
        if stacked {
            return view().gap_2().child(labels).child(control).into_element();
        }
        view()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_x_4()
            .gap_y_2()
            .child(
                labels
                    .flex_grow(1.0)
                    .flex_shrink(1.0)
                    .min_w(px(0.0))
                    .basis(move || px(144.0 * font_scale())),
            )
            .child(control.map(|control| {
                view()
                    .flex_shrink(1.0)
                    .min_w(px(0.0))
                    .max_w(relative(1.0))
                    .child(control)
            }))
            .into_element()
    }
}

/// The quiet line that explains a row, or stands under a card.
pub(super) fn hint_text(hint: impl IntoReactive<SharedString>) -> Text {
    text(hint)
        .text_xs()
        .text_color(move || theme().muted_foreground)
}

/// A [`hint_text`] that is there only while it says something.
pub(super) fn optional_hint(hint: Rc<dyn Fn() -> String>) -> impl IntoElement {
    let shown = Rc::clone(&hint);
    when(
        move || !shown().is_empty(),
        move || {
            let hint = Rc::clone(&hint);
            hint_text(move || hint())
        },
    )
}

/// A card of rows being described.
pub(crate) struct Form {
    rows: Vec<AnyElement>,
    footer: Option<AnyElement>,
}

pub(crate) fn form() -> Form {
    Form {
        rows: Vec::new(),
        footer: None,
    }
}

impl Form {
    /// Adds a row: a [`setting`], a switch row or any content.
    pub(crate) fn row(self, content: impl IntoElement) -> Self {
        let first = self.rows.is_empty();
        self.push(framed(content, first))
    }

    /// Adds a row that is there only while `shown` (tracked) holds, its
    /// hairline with it. As the first row it must stay while others do: the
    /// row after it keeps its hairline.
    pub(crate) fn row_when<E: IntoElement + 'static>(
        self,
        shown: impl Fn() -> bool + 'static,
        content: impl Fn() -> E + 'static,
    ) -> Self {
        let first = self.rows.is_empty();
        self.push(when(shown, move || framed(content(), first)))
    }

    /// Adds a row that is pressed as a whole (a `nav_row`): its text keeps
    /// the card's edge while its wash reaches past it.
    pub(crate) fn press_row(self, content: impl IntoElement) -> Self {
        let first = self.rows.is_empty();
        self.push(
            view()
                .child((!first).then(divider))
                .child(view().mx(px(-12.0)).py_1().child(content)),
        )
    }

    /// Adds content that draws no hairline and takes no room of its own: a
    /// dialog a row opens.
    pub(crate) fn overlay(self, content: impl IntoElement) -> Self {
        self.push(content)
    }

    /// One quiet line under the card (tracked), for what concerns all of it.
    /// An empty one takes no room.
    pub(crate) fn footer(mut self, footer: impl Fn() -> String + 'static) -> Self {
        self.footer = Some(optional_hint(Rc::new(footer)).into_element());
        self
    }

    fn push(mut self, row: impl IntoElement) -> Self {
        self.rows.push(row.into_element());
        self
    }
}

impl IntoElement for Form {
    fn into_element(self) -> AnyElement {
        view()
            .gap_2()
            .child(card_surface().px_4().py_1().children(self.rows))
            .child(self.footer.map(|footer| view().px_1().child(footer)))
            .into_element()
    }
}

/// A [`form`] under its title, a header for screen readers.
pub(crate) fn form_section(title: impl IntoReactive<SharedString>, form: Form) -> AnyElement {
    view()
        .gap_2()
        .child(group_heading(title))
        .child(form)
        .into_element()
}

fn framed(content: impl IntoElement, first: bool) -> View {
    view().child((!first).then(divider)).child(
        view()
            .min_h(form_row_height())
            .py_2()
            .justify_center()
            .child(content),
    )
}

fn divider() -> View {
    view().h(HAIRLINE).bg(move || theme().border)
}
