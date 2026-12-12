//! Puts the person's preferences on the surface: the color scheme, the
//! language, the theme's tokens, and the window's glass (its transparency,
//! the system material behind it, and how opaque the app's glass surfaces
//! stay over it).
//!
//! The system material sits behind the window. Navigation and list surfaces
//! tint it at the person's opacity. The reader uses solid paper for a stable
//! contrast behind message text.
//!
//! | | transparent window | material ([`Blur`]) |
//! |---|---|---|
//! | macOS | yes | System glass or a variable mix of behind-window material |
//! | Windows 11 | yes | Mica, Acrylic or a variable mix of host backdrop blur |
//! | Linux, iOS, Android, web | no: the window stays opaque | none |

use nsh_base::theme;
use nsh_core::{
    GlassEffect, MacOsBackdrop, MacOsBackdropBlending, MacOsBackdropMaterial, MacOsBackdropState,
    WindowsBackdrop,
    desktop::{Backdrop, MainWindowOptions, TitleBarOptions, TitleBarStyle, WindowAttributes},
    element::{os, os_version, set_color_scheme, set_tokens},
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
    (glass.enabled && glass_available() && !prefs.reduced_transparency()).then_some(glass)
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

/// What content sits on (the columns that hold mail, and a window with no
/// columns yet): the background, as see-through as the glass.
pub(crate) fn content_surface(prefs: Preferences) -> AdaptiveColor {
    theme().background.opacity(surface_opacity(prefs))
}

/// The main window's static launch options (`nsh.json` `"window"`): restore
/// its saved placement before the engine mounts so the host window and the
/// first frame start at the restored size rather than jumping from the
/// initial fallback size. `default_size` stays `None` so `OpenWindow` takes
/// the restored host content size instead of overriding it back to a fixed
/// default.
pub(crate) fn main_window_options() -> MainWindowOptions {
    let mut attributes = WindowAttributes::default();
    attributes.min_size = Some(Some(main_min_size()));
    attributes.title_bar = Some(main_title_bar());
    let mut options = MainWindowOptions::default();
    options.restore_bounds = true;
    options.attributes = attributes;
    options
}

/// The main window's attributes, following the language (its title) and
/// the glass: the app's own title bar, the least size its columns work at,
/// and a transparent window while the glass is on, over the system's
/// material on Windows (macOS draws [`window_glass`] instead). A close
/// press leaves it open: `store::Residency` hides it or quits.
pub(crate) fn window_attributes(prefs: Preferences) -> impl Fn() -> WindowAttributes + 'static {
    // Slider changes affect only the painted layers, not the native window.
    let mode = computed(move || active_glass(prefs).map(|glass| glass.blur));
    move || {
        let mut attributes = WindowAttributes::default();
        attributes.min_size = Some(Some(main_min_size()));
        attributes.title = Some(nsh_core::t!("app.name"));
        attributes.title_bar = Some(main_title_bar());
        attributes.transparent = Some(mode.get().is_some());
        attributes.close_on_press = Some(false);
        attributes.backdrop = Some(match (os(), mode.get()) {
            (Os::Windows, Some(Blur::Soft)) => Backdrop::Sidebar,
            (Os::Windows, Some(Blur::Strong)) => Backdrop::Popover,
            _ => Backdrop::None,
        });
        attributes
    }
}

fn main_title_bar() -> TitleBarOptions {
    let mut title_bar = TitleBarOptions::default();
    title_bar.style = TitleBarStyle::Hidden;
    title_bar.height = Some(TITLE_BAR_HEIGHT);
    title_bar
}

/// Only the material is faded, never the text or its tint. AppKit and DWM
/// own the blur kernel; a percentage mixes their blur with the clear desktop.
pub(crate) fn window_glass(prefs: Preferences) -> impl IntoElement {
    let material = computed(move || {
        let glass = active_glass(prefs)?;
        match glass.blur {
            Blur::System => Some(Blur::System),
            Blur::Custom if glass.blur_strength > 0 => Some(Blur::Custom),
            _ => None,
        }
    });
    dynamic(move || {
        material.get().map(|mode| {
            let layer = view()
                .test_id("window-glass")
                .absolute()
                .inset_0()
                .pointer_events(PointerEvents::None)
                .accessibility_elements_hidden(true);
            let layer = if mode == Blur::Custom {
                layer.opacity(move || f32::from(prefs.glass().blur_strength) / 100.0)
            } else {
                layer
            };
            if os() == Os::Windows {
                return layer.windows_backdrop(Some(WindowsBackdrop::default()));
            }
            if mode == Blur::System && os_version().0 >= 26 {
                return layer.glass_effect(GlassEffect::Regular);
            }
            let mut backdrop = MacOsBackdrop::default();
            backdrop.blending = MacOsBackdropBlending::BehindWindow;
            if mode == Blur::System {
                backdrop.material = MacOsBackdropMaterial::Sidebar;
                backdrop.state = MacOsBackdropState::FollowsWindowActiveState;
            }
            layer.macos_backdrop(Some(backdrop))
        })
    })
}
