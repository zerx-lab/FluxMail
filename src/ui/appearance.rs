//! Puts the person's preferences on the surface: the color scheme, the
//! language, the theme's tokens, and the window's glass (its transparency,
//! the system material behind it, and how opaque the app's glass surfaces
//! stay over it).
//!
//! Glass follows macOS's rule: the material is the sidebar's (and a window
//! with no columns yet, the welcome's), tinted by the sidebar's color at the
//! person's opacity; the panes that hold content stay opaque over it.
//!
//! | | transparent window | material ([`Blur`]) |
//! |---|---|---|
//! | macOS | yes | `NSVisualEffectView` behind the window: sidebar (soft), popover (strong) |
//! | Windows 11 | yes | DWM backdrop: Mica (soft), Acrylic (strong) |
//! | Linux, iOS, Android, web | no: the window stays opaque | none |

use nsh_base::theme;
use nsh_core::{
    desktop::{Backdrop, TitleBarOptions, TitleBarStyle, WindowAttributes},
    element::{os, set_color_scheme, set_tokens},
    platform::Os,
    prelude::*,
};

use super::{
    theme::app_theme,
    tokens::{TITLE_BAR_HEIGHT, main_min_size},
};
use crate::{
    i18n::locale_of,
    store::{Blur, Glass, Preferences, ThemeMode},
};

/// Follows `prefs` for as long as the current owner lives: each preference
/// is applied when the app starts and again whenever it changes.
pub(crate) fn apply(prefs: Preferences) {
    effect(move || {
        set_color_scheme(match prefs.theme_mode() {
            ThemeMode::System => Appearance::System,
            ThemeMode::Light => Appearance::Light,
            ThemeMode::Dark => Appearance::Dark,
        });
    });
    effect(move || nsh_core::i18n::set_locale(locale_of(prefs.language())));
    effect(move || set_tokens(app_theme(prefs.palette()).into_tokens()));
}

/// Whether this platform draws window glass: a see-through desktop window
/// over a system material (the table above).
pub(crate) fn glass_available() -> bool {
    is_desktop() && matches!(os(), Os::MacOs | Os::Windows)
}

/// The glass the window shows now: `None` where it is off or unavailable.
fn active_glass(prefs: Preferences) -> Option<Glass> {
    let glass = prefs.glass();
    (glass.enabled && glass_available()).then_some(glass)
}

/// The opacity of the app's glass surfaces (tracked): the glass's over a
/// see-through window, else opaque.
pub(crate) fn surface_opacity(prefs: Preferences) -> f32 {
    active_glass(prefs).map_or(1.0, |glass| f32::from(glass.opacity) / 100.0)
}

/// The sidebar's surface (tracked): its color, as see-through as the glass.
pub(crate) fn sidebar_surface(prefs: Preferences) -> AdaptiveColor {
    theme().sidebar.opacity(surface_opacity(prefs))
}

/// A whole window's surface while it holds no columns (the welcome, the
/// loading and failed states): the background, as see-through as the glass.
pub(crate) fn window_surface(prefs: Preferences) -> AdaptiveColor {
    theme().background.opacity(surface_opacity(prefs))
}

/// The main window's attributes, following the language (its title) and
/// the glass: the app's own title bar, the least size its columns work at,
/// and a transparent window over the system material while the glass is
/// on.
pub(crate) fn window_attributes(prefs: Preferences) -> impl Fn() -> WindowAttributes + 'static {
    move || {
        let glass = active_glass(prefs);
        let mut title_bar = TitleBarOptions::default();
        title_bar.style = TitleBarStyle::Hidden;
        title_bar.height = Some(TITLE_BAR_HEIGHT);
        let mut attributes = WindowAttributes::default();
        attributes.min_size = Some(Some(main_min_size()));
        attributes.title = Some(nsh_core::t!("app.name"));
        attributes.title_bar = Some(title_bar);
        attributes.transparent = Some(glass.is_some());
        attributes.backdrop = Some(glass.map_or(Backdrop::None, |glass| backdrop(glass.blur)));
        attributes
    }
}

/// The settings window's attributes, following the language (its title):
/// the system's title bar and an opaque window, as settings windows are.
pub(crate) fn settings_window_attributes() -> impl Fn() -> WindowAttributes + 'static {
    move || {
        let mut attributes = WindowAttributes::default();
        attributes.title = Some(nsh_core::t!("settings.title"));
        attributes.transparent = Some(false);
        attributes
    }
}

/// The system material of a blur strength.
fn backdrop(blur: Blur) -> Backdrop {
    match blur {
        Blur::None => Backdrop::None,
        Blur::Soft => Backdrop::Sidebar,
        Blur::Strong => Backdrop::Popover,
    }
}
