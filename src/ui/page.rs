//! The frame of a page: its header, and a scrolling, centered column.

use std::rc::Rc;

use nsh_base::{nav_page, theme};
use nsh_core::{element::Screen, prelude::*};

use super::{
    button::{Variant, button},
    tokens::{CONTENT_MAX_WIDTH, GUTTER},
};
use crate::i18n::tr;

/// The header's one action: the locale key of its label, and what a press does.
type Action = (&'static str, Rc<dyn Fn()>);

/// A page being described; [`Page::content`] makes it.
pub(crate) struct Page<T> {
    title: T,
    back: Option<Rc<dyn Fn()>>,
    action: Option<Action>,
}

/// A page titled `title` (a translated text: [`tr`]). iOS and Android draw
/// the title, the back button and the action in the system's header; the
/// desktops and the web show the app's own.
pub(crate) fn page<T: Fn() -> String + Copy + 'static>(title: T) -> Page<T> {
    Page {
        title,
        back: None,
        action: None,
    }
}

impl<T: Fn() -> String + Copy + 'static> Page<T> {
    /// A page pushed over another: the app's header gets a Back button that
    /// runs `on_back` (the system's back pops it natively; the stack's
    /// `on_dismiss` follows that).
    pub(crate) fn back(mut self, on_back: impl Fn() + 'static) -> Self {
        self.back = Some(Rc::new(on_back));
        self
    }

    /// The page's one header action, labelled by the translation of `label`.
    pub(crate) fn action(mut self, label: &'static str, on_press: impl Fn() + 'static) -> Self {
        self.action = Some((label, Rc::new(on_press)));
        self
    }

    /// The page with `content` in a reading column.
    pub(crate) fn content(self, content: impl IntoElement) -> Screen {
        let Self {
            title,
            back,
            action,
        } = self;
        let header = page_header(title, back, action.clone());
        let screen = nav_page().title(title).header(header).child(
            scroll().flex_1().child(
                view()
                    .w_full()
                    .max_w(CONTENT_MAX_WIDTH)
                    .self_center()
                    .gap_6()
                    .p(GUTTER)
                    .pb_safe_area_plus(GUTTER)
                    .child(content),
            ),
        );
        match action {
            Some((label, on_press)) => screen.header_right(action_button(label, on_press)),
            None => screen,
        }
    }
}

fn action_button(label: &'static str, on_press: Rc<dyn Fn()>) -> impl IntoElement {
    button(Variant::Ghost, tr(label)).on_press(move || on_press())
}

fn page_header<T: Fn() -> String + Copy + 'static>(
    title: T,
    back: Option<Rc<dyn Fn()>>,
    action: Option<Action>,
) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .px(GUTTER)
        .py_2()
        .border_b_1()
        .border_b_color(move || theme().border)
        .child(
            back.map(|on_back| button(Variant::Ghost, tr("nav.back")).on_press(move || on_back())),
        )
        .child(
            text(title)
                .flex_1()
                .truncate()
                .role(AccessibilityRole::Header)
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().foreground),
        )
        .child(action.map(|(label, on_press)| action_button(label, on_press)))
}

/// A titled group of a page. The title is a header, so screen readers can
/// jump between sections.
pub(crate) fn section(
    title: impl IntoReactive<SharedString>,
    content: impl IntoElement,
) -> impl IntoElement {
    view()
        .gap_3()
        .child(
            text(title)
                .role(AccessibilityRole::Header)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().foreground),
        )
        .child(content)
}
