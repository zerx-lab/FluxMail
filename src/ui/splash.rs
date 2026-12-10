//! A surface with no columns: the welcome before the first account (its
//! own window off the desktops, the mail tab's body on them), and the
//! store's loading and failed states. One centered column over the
//! window's glass, under the app's title bar on the desktops.

use nsh_base::theme;
use nsh_core::prelude::*;

use super::{
    appearance::content_surface,
    icon::{Icon, IconSize, icon},
    motion::{RISE_MD, SLOW_MS, rise_in, wave_delay_ms},
    pane::{system_header, window_page},
    titlebar::titlebar,
    tokens::{GUTTER, HAIRLINE, HERO_TILE, WELCOME_MAX_WIDTH},
};
use crate::{i18n::tr, store::use_preferences};

/// The surface of a window with no columns, `content` centered in it, and
/// `over` the pages pushed above it off the desktops. iOS and Android
/// title it with the app's name in the system's header.
pub(crate) fn splash(content: impl IntoElement, over: Option<AnyElement>) -> AnyElement {
    let prefs = use_preferences();
    window_page(
        view()
            .flex_1()
            .min_h(px(0.0))
            .bg(move || content_surface(prefs))
            .child(titlebar())
            .child(centered(content)),
        over,
        move |page| system_header(page.title(tr("app.name")), move || content_surface(prefs)),
    )
}

/// `content` in a column centered in the space there is, scrolling when it
/// is taller, on the content's surface: the welcome inside a tab.
pub(crate) fn centered_panel(content: impl IntoElement) -> impl IntoElement {
    let prefs = use_preferences();
    view()
        .flex_1()
        .min_h(px(0.0))
        .bg(move || content_surface(prefs))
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

/// A greeting: the app's glyph on an accent tile, a title (a key, the
/// page's header for screen readers) and a lead sentence (a key) under it.
/// It rises in when `animate` is enabled for the standalone welcome.
pub(crate) fn hero(
    glyph: Icon,
    title: &'static str,
    lead: &'static str,
    animate: bool,
) -> impl IntoElement {
    view()
        .when(animate, |content| {
            let entrance = motion().entering(rise_in(RISE_MD, SLOW_MS, wave_delay_ms(0)));
            content.bind_motion(&entrance)
        })
        .items_center()
        .gap_4()
        .child(
            view()
                .size(HERO_TILE)
                .items_center()
                .justify_center()
                .rounded_xl()
                .bg(move || theme().primary)
                .child(icon(glyph, IconSize::Lg).text_color(move || theme().primary_foreground)),
        )
        .child(
            view()
                .items_center()
                .gap_1()
                .child(
                    text(tr(title))
                        .role(AccessibilityRole::Header)
                        .text_center()
                        .text_xl()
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
        .rounded_lg()
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .bg(move || theme().card)
        .child(content)
}
