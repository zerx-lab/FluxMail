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

/// The least a label keeps beside its control: with a phone's select it
/// just fits across a 390pt screen's card.
const LABEL_WIDTH: f32 = 144.0;

/// A row being described: its label, and what [`Setting`]'s methods add.
pub(crate) struct Setting {
    label: Rc<dyn Fn() -> String>,
    hint: Option<Rc<dyn Fn() -> String>>,
    control: Option<AnyElement>,
    stacked: bool,
    /// The width of a control that takes the whole line where it is alone
    /// on it.
    fills: Option<fn() -> Points>,
}

/// A row named `label` (tracked; a translated text is [`tr`](crate::i18n::tr)).
pub(crate) fn setting(label: impl Fn() -> String + 'static) -> Setting {
    Setting {
        label: Rc::new(label),
        hint: None,
        control: None,
        stacked: false,
        fills: None,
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
    /// Where the row is too narrow for both, it takes the whole line under
    /// the label.
    pub(crate) fn field(mut self, field: impl IntoElement) -> Self {
        self.fills = Some(if is_desktop() {
            || SELECT_WIDTH
        } else {
            || px(168.0 * font_scale().max(1.0))
        });
        self.control(field)
    }

    /// A field to type in, at the width the selects share. Where the row is
    /// too narrow for both, it takes the whole line under the label.
    pub(super) fn text_field(mut self, field: impl IntoElement) -> Self {
        self.fills = Some(|| SELECT_WIDTH);
        self.control(field)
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
            fills,
        } = self;
        let labels = view()
            .gap_0p5()
            .child(row_label(move || label()))
            .child(hint.map(optional_hint));
        if stacked {
            return view().gap_2().child(labels).child(control).into_element();
        }
        view()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_x(px(if is_desktop() { 16.0 } else { 12.0 }))
            .gap_y_2()
            .child(
                labels
                    // A field beside it stays at its width; alone on its
                    // line, the field has all the room.
                    .flex_grow(if fills.is_some() { 10_000.0 } else { 1.0 })
                    .flex_shrink(1.0)
                    .min_w(px(0.0))
                    .basis(move || px(LABEL_WIDTH * font_scale())),
            )
            .child(control.map(|control| {
                let slot = view().flex_shrink(1.0).min_w(px(0.0)).max_w(relative(1.0));
                match fills {
                    Some(width) => slot.basis(width).flex_grow(1.0),
                    None => slot,
                }
                .child(control)
            }))
            .into_element()
    }
}

/// What a row sets. Regular weight: the titles over the cards lead, and a
/// card of bold rows has no order.
pub(super) fn row_label(label: impl IntoReactive<SharedString>) -> Text {
    text(label).text_sm().text_color(move || theme().foreground)
}

/// The quiet line that explains a row, or stands under a card.
pub(crate) fn hint_text(hint: impl IntoReactive<SharedString>) -> Text {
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
