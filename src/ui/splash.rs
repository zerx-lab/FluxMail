//! A surface with no columns: the welcome before the first account (its
//! own window off the desktops, the mail tab's body on them), and the
//! store's loading and failed states. One centered column over the
//! window's glass, under the app's title bar on the desktops.

use nsh_base::theme;
use nsh_core::{element::ImageSrc, prelude::*};

use super::{
    appearance::content_surface,
    motion::{RISE_MD, SLOW_MS, rise_in, wave_delay_ms},
    pane::{system_header, window_page},
    titlebar::titlebar,
    tokens::{GUTTER, HAIRLINE, HERO_TILE, WELCOME_MAX_WIDTH, surface_radius},
};
use crate::i18n::tr;

/// The surface of a window with no columns, `content` centered in it, and
/// `over` the pages pushed above it off the desktops. iOS and Android
/// title it with the app's name in the system's header.
pub(crate) fn splash(content: impl IntoElement, over: Option<AnyElement>) -> AnyElement {
    let surface = content_surface();
    window_page(
        view()
            .flex_1()
            .min_h(px(0.0))
            .bg(surface)
            .child(titlebar())
            .child(centered(content)),
        over,
        move |page| system_header(page.title(tr("app.name")), surface),
    )
}

/// `content` in a column centered in the space there is, scrolling when it
/// is taller, on the content's surface: the welcome inside a tab.
pub(crate) fn centered_panel(content: impl IntoElement) -> impl IntoElement {
    view()
        .flex_1()
        .min_h(px(0.0))
        .bg(content_surface())
        .child(centered(content))
}

fn centered(content: impl IntoElement) -> impl IntoElement {
    scroll().flex_1().child(
        view()
            .flex_grow(1.0)
            .items_center()
            .justify_center()
            .p(GUTTER)
            .pb_safe_area_plus(GUTTER)
            .child(view().w_full().max_w(WELCOME_MAX_WIDTH).child(content)),
    )
}

/// The full-color application icon, `size` wide. Its markup is in the
/// binary: `cargo run` serves no `asset!` files.
pub(crate) fn app_mark(size: Points) -> impl IntoElement {
    svg(ImageSrc::svg_markup(include_str!(
        "../../assets/icon/mark.svg"
    )))
    .size(size)
    .flex_shrink(0.0)
    .accessibility_elements_hidden(true)
}

/// The app as its About page shows it: its icon, its `name` and version, a
/// line `about` them, and `action` at the end.
pub(crate) fn app_identity(
    name: impl IntoReactive<SharedString>,
    about: Option<AnyElement>,
    action: impl IntoElement,
) -> impl IntoElement {
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_4()
        .child(app_mark(HERO_TILE))
        .child(
            view()
                .flex_1()
                .min_w(px(160.0))
                .gap_1()
                .child(
                    text(name)
                        .role(AccessibilityRole::Header)
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground),
                )
                .child(about),
        )
        .child(action)
}

/// A greeting: the full-color application icon, a title (a key, the
/// page's header for screen readers) and a lead sentence (a key) under it.
/// It rises in when `animate` is enabled for the standalone welcome.
pub(crate) fn hero(title: &'static str, lead: &'static str, animate: bool) -> impl IntoElement {
    view()
        .when(animate, |content| {
            let entrance = motion().entering(rise_in(RISE_MD, SLOW_MS, wave_delay_ms(0)));
            content.bind_motion(&entrance)
        })
        .items_center()
        .gap_4()
        .child(app_mark(HERO_TILE))
        .child(
            view()
                .items_center()
                .gap_2()
                .child(
                    text(tr(title))
                        .role(AccessibilityRole::Header)
                        .text_center()
                        .text_2xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground),
                )
                .child(
                    text(tr(lead))
                        .text_center()
                        .text_pretty()
                        .text_sm()
                        .text_color(move || theme().muted_foreground),
                ),
        )
}

/// A raised surface holding one task (a form) on a splash: the card color,
/// a hairline edge and the containers' softer corners. When `animate` is
/// enabled, it rises in a beat after the greeting.
pub(crate) fn card(content: impl IntoElement, animate: bool) -> impl IntoElement {
    view()
        .when(animate, |content| {
            let entrance = motion().entering(rise_in(RISE_MD, SLOW_MS, wave_delay_ms(1)));
            content.bind_motion(&entrance)
        })
        .p_5()
        .rounded(surface_radius)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .bg(move || theme().card)
        .child(content)
}
