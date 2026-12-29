//! The frame of a page pushed over a navigation stack (the settings on
//! phones and tablets): its header, and a scrolling, centered column.

use std::rc::Rc;

use nsh_base::{nav_page, theme};
use nsh_core::{element::NavPage, prelude::*};

use super::{
    button::{Variant, button},
    layout::clear_sides,
    pane::system_header,
    phone::under_bars,
    rows::group_heading,
    tokens::{CONTENT_MAX_WIDTH, GUTTER, HAIRLINE, TASK_MAX_WIDTH, surface_radius},
};
use crate::i18n::tr;

/// A page being described; [`Page::fill`] makes it.
pub(crate) struct Page<T> {
    title: T,
    back: Option<Rc<dyn Fn()>>,
}

/// A page titled `title` (a translated text: [`tr`]). iOS and Android draw
/// the title and the back button in the system's header; the desktops and
/// the web show the app's own.
pub(crate) fn page<T: Fn() -> String + Copy + 'static>(title: T) -> Page<T> {
    Page { title, back: None }
}

impl<T: Fn() -> String + Copy + 'static> Page<T> {
    /// A page pushed over another: the app's header gets a Back button that
    /// runs `on_back` (the system's back pops it natively; the stack's
    /// `on_dismiss` follows that).
    pub(crate) fn back(mut self, on_back: impl Fn() + 'static) -> Self {
        self.back = Some(Rc::new(on_back));
        self
    }

    /// The page as a plain view over the whole window, for a tablet's
    /// overlay: its own header with the Back button, with no navigation
    /// stack under it to pop.
    pub(crate) fn overlay(self, content: impl IntoElement) -> AnyElement {
        let Self { title, back } = self;
        clear_sides(view())
            .size_full()
            .bg(move || theme().background)
            .pt(move || safe_area().top)
            .child(page_header(title, back))
            .child(view().flex_1().min_h(px(0.0)).child(content))
            .into_element()
    }

    /// A list or editor that owns its scrolling, without an outer scroll view.
    pub(crate) fn fill(self, content: impl IntoElement) -> NavPage {
        let Self { title, back } = self;
        let page = nav_page().title(title).header(page_header(title, back));
        // The system's own page color differs from the theme's (black under
        // iOS's dark appearance): the page paints the header's.
        system_header(page, || theme().background).child(
            clear_sides(view())
                .flex_1()
                .min_h(px(0.0))
                .bg(move || theme().background)
                .child(content),
        )
    }
}

/// A column centered in the space there is, as wide as options read well.
pub(crate) fn column() -> View {
    view()
        .w_full()
        .max_w(px(CONTENT_MAX_WIDTH.0 * 1.25))
        .self_center()
}

/// A narrow centered column for one short task, its fields and its button
/// equally wide.
pub(crate) fn task_column() -> View {
    view().w_full().max_w(TASK_MAX_WIDTH).self_center()
}

/// `content` in a scrolling column centered in the space there is, as wide
/// as reading stays comfortable.
pub(crate) fn reading_column(content: impl IntoElement) -> impl IntoElement {
    let scroller = element_ref();
    under_bars(scroll().element_ref(&scroller), scroller)
        .flex_1()
        .child(
            column()
                .gap_6()
                .p(GUTTER)
                .pb_safe_area_plus(GUTTER)
                .child(content),
        )
}

fn page_header<T: Fn() -> String + Copy + 'static>(
    title: T,
    back: Option<Rc<dyn Fn()>>,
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
}

/// The title of a page that has no header band (a settings section in the
/// workbench): the largest text on it, the page's header for screen readers.
pub(crate) fn page_title(title: impl IntoReactive<SharedString>) -> impl IntoElement {
    text(title)
        .role(AccessibilityRole::Header)
        .text_xl()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(move || theme().foreground)
}

/// A titled group of free content (a list, an editor) on a card; options
/// take a [`form_section`](super::form_section), which looks the same. The
/// title is a header over the card, so screen readers can jump between
/// sections.
pub(crate) fn section(
    title: impl IntoReactive<SharedString>,
    content: impl IntoElement,
) -> AnyElement {
    view()
        .gap_2()
        .child(group_heading(title))
        .child(card_surface().gap_3().p_4().child(content))
        .into_element()
}

/// What sets a card apart on the desktops.
pub(super) fn card_wash() -> AdaptiveColor {
    theme().accent.opacity(0.75)
}

/// The card of a section or a form. On a desktop's white sheet a faint wash
/// alone sets it apart, so the only edges on it are its controls'; the wash
/// is see-through and shows on a dialog's panel as well. Where fingers
/// press the page is tinted and the card is not.
pub(super) fn card_surface() -> View {
    let card = view()
        .rounded(surface_radius)
        .border_curve(BorderCurve::Continuous);
    if is_desktop() {
        return card.bg(card_wash);
    }
    card.border(HAIRLINE)
        .border_color(move || theme().border)
        .bg(move || theme().card)
}
