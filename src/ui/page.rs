//! The frame of a page: its header, and a scrolling, centered column.

use nsh_base::{nav_page, theme};
use nsh_core::{element::Screen, prelude::*};

use super::tokens::{CONTENT_MAX_WIDTH, GUTTER};

/// A page titled `title` with `content` in a reading column. iOS and Android
/// draw the title in the system's header; the desktops and the web show the
/// app's own.
pub(crate) fn page(title: &'static str, content: impl IntoElement) -> Screen {
    nav_page().title(title).header(page_header(title)).child(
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
    )
}

fn page_header(title: &'static str) -> impl IntoElement {
    view()
        .px(GUTTER)
        .py_3()
        .border_b_1()
        .border_b_color(move || theme().border)
        .child(
            text(title)
                .role(AccessibilityRole::Header)
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().foreground),
        )
}

/// A titled group of a page. The title is a header, so screen readers can
/// jump between sections.
pub(crate) fn section(title: &'static str, content: impl IntoElement) -> impl IntoElement {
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
