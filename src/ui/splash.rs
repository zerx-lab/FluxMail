//! A window with no columns yet: the welcome before the first account, and
//! the store's loading and failed states. One centered column over the
//! window's glass, under the app's title bar on the desktops.

use nsh_base::{nav_page, theme};
use nsh_core::{element::Screen, prelude::*};

use super::{
    appearance::window_surface,
    icon::{Icon, IconSize, icon},
    motion::{RISE_MD, SLOW_MS, rise_in, wave_delay_ms},
    titlebar::titlebar,
    tokens::{GUTTER, HAIRLINE, HERO_TILE, WELCOME_MAX_WIDTH},
};
use crate::{i18n::tr, store::use_preferences};

/// The page of a window with no columns, `content` centered in it. iOS and
/// Android title it with the app's name in the system's header.
pub(crate) fn splash(content: impl IntoElement) -> Screen {
    let prefs = use_preferences();
    nav_page()
        .title(tr("app.name"))
        .header(view().bg(move || window_surface(prefs)).child(titlebar()))
        .child(
            scroll().flex_1().bg(move || window_surface(prefs)).child(
                view()
                    .flex_grow(1.0)
                    .items_center()
                    .justify_center()
                    .p(GUTTER)
                    .pb_safe_area_plus(GUTTER)
                    .child(view().w_full().max_w(WELCOME_MAX_WIDTH).child(content)),
            ),
        )
}

/// A greeting: the app's glyph on an accent tile, a title (a key, the
/// page's header for screen readers) and a lead sentence (a key) under it.
/// It rises in as the page opens.
pub(crate) fn hero(glyph: Icon, title: &'static str, lead: &'static str) -> impl IntoElement {
    let entrance = motion().entering(rise_in(RISE_MD, SLOW_MS, wave_delay_ms(0)));
    view()
        .bind_motion(&entrance)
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
                        .text_sm()
                        .text_color(move || theme().muted_foreground),
                ),
        )
}

/// A raised surface holding one task (a form) on a splash: the card color,
/// a hairline edge and the containers' softer corners. It rises in a beat
/// after the greeting.
pub(crate) fn card(content: impl IntoElement) -> impl IntoElement {
    let entrance = motion().entering(rise_in(RISE_MD, SLOW_MS, wave_delay_ms(1)));
    view()
        .bind_motion(&entrance)
        .p_6()
        .rounded_xl()
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .bg(move || theme().card)
        .shadow_sm()
        .child(content)
}
