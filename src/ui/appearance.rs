//! Puts the person's preferences on the surface: the color scheme, the
//! language, the theme's tokens, and the window's glass (its transparency,
//! the system material behind it, and how opaque the app's glass surfaces
//! stay over it).
//!
//! The desktops' workbench is one shell, tinted once at the person's
//! opacity: its title bar, rail and sidebars paint nothing of their own.
//! Content lies on it on a sheet of solid paper (`pane::sheet`). What
//! floats over content is `glass`'s.
//!
//! | | [`Ground`] | behind the surfaces |
//! |---|---|---|
//! | macOS | see-through window | the system's sidebar material or a variable mix of behind-window material ([`Blur`]) |
//! | Windows 11 | see-through window | Mica, Acrylic or a variable mix of host backdrop blur |
//! | Linux, web on a desktop | opaque window | a soft light in the accent color, with no detail to blur |
//! | iOS, Android | paper | nothing: the surfaces are solid |

use nsh_base::theme;
use nsh_core::{
    MacOsBackdrop, MacOsBackdropBlending, MacOsBackdropMaterial, MacOsBackdropState,
    WindowsBackdrop,
    desktop::{
        Backdrop, MainWindowOptions, TitleBarControls, TitleBarOptions, TitleBarStyle,
        WindowAttributes,
    },
    element::{os, set_color_scheme, set_tokens},
    platform::Os,
    prelude::*,
};

use super::{
    glass::floats_clear,
    theme::app_theme,
    tokens::{TITLE_BAR_HEIGHT, main_min_size},
};
use crate::{
    i18n::locale_of,
    store::{Blur, Glass, Preferences, ThemeMode, use_preferences},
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

/// What the app's surfaces lie on (the table above).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ground {
    SeeThrough,
    Lit,
    Paper,
}

pub(crate) fn ground() -> Ground {
    match os() {
        _ if !is_desktop() => Ground::Paper,
        Os::MacOs | Os::Windows => Ground::SeeThrough,
        _ => Ground::Lit,
    }
}

/// Whether this system draws any of the app's glass: under its surfaces, or
/// under what floats over them.
pub(crate) fn glass_available() -> bool {
    ground() != Ground::Paper || floats_clear()
}

/// Whether the person has glass on (tracked), and the system lets it show.
pub(super) fn glass_on(prefs: Preferences) -> bool {
    prefs.glass().enabled && !prefs.reduced_transparency()
}

/// The glass under the app's surfaces now: `None` where they are solid.
fn active_glass(prefs: Preferences) -> Option<Glass> {
    (ground() != Ground::Paper && glass_on(prefs)).then(|| prefs.glass())
}

/// The opacity of the app's glass surfaces (tracked).
fn surface_opacity(prefs: Preferences) -> f32 {
    active_glass(prefs).map_or(1.0, |glass| f32::from(glass.opacity) / 100.0)
}

/// Provided inside the workbench, whose shell is painted already.
#[derive(Clone, Copy)]
struct Shell;

/// The workbench's shell: the one wash of its glass, and light falling on
/// it from above while the glass shows. Marks everything made under the
/// current owner from here on as lying on it.
pub(crate) fn shell() -> View {
    let prefs = use_preferences();
    let color = sidebar_surface();
    provide_context(Shell);
    view()
        .bg(color)
        .bg_linear_to_b()
        .gradient_from(move || {
            active_glass(prefs)
                .and_then(|_| theme().color("glass-sheen"))
                .unwrap_or(AdaptiveColor::TRANSPARENT)
        })
        .gradient_to(|| {
            theme()
                .color("glass-sheen")
                .map_or(AdaptiveColor::TRANSPARENT, |sheen| sheen.opacity(0.0))
        })
}

/// Whether the current component lies on the workbench's shell. Ask where
/// the component is made.
pub(super) fn on_shell() -> bool {
    use_context::<Shell>().is_some()
}

/// The sidebar's surface (tracked): its color, as see-through as the glass.
/// Nothing on the shell: a second wash would compound the first.
pub(super) fn sidebar_surface() -> impl Fn() -> AdaptiveColor + Copy + 'static {
    let prefs = use_preferences();
    let painted = on_shell();
    move || {
        if painted {
            AdaptiveColor::TRANSPARENT
        } else {
            theme().sidebar.opacity(surface_opacity(prefs))
        }
    }
}

/// What content sits on (the columns that hold mail, and a window with no
/// columns yet): solid paper on the shell, elsewhere the background, as
/// see-through as the glass.
pub(super) fn content_surface() -> impl Fn() -> AdaptiveColor + Copy + 'static {
    let prefs = use_preferences();
    let paper = on_shell();
    move || {
        if paper {
            theme().card
        } else {
            theme().background.opacity(surface_opacity(prefs))
        }
    }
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
    let controls = if cfg!(target_os = "windows") {
        TitleBarControls::App
    } else {
        TitleBarControls::System
    };
    attributes.title_bar = Some(main_title_bar(controls));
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
    let mode = computed(move || {
        active_glass(prefs)
            .filter(|_| ground() == Ground::SeeThrough)
            .map(|glass| glass.blur)
    });
    move || {
        let mut attributes = WindowAttributes::default();
        attributes.min_size = Some(Some(main_min_size()));
        attributes.title = Some(nsh_core::t!("app.name"));
        attributes.title_bar = Some(main_title_bar(if os() == Os::Windows {
            TitleBarControls::App
        } else {
            TitleBarControls::System
        }));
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

/// The hidden title bar. On Windows the app draws the caption buttons
/// itself ([`super::window_controls`]): a see-through window is frameless
/// there and NSH draws no system buttons over it.
fn main_title_bar(controls: TitleBarControls) -> TitleBarOptions {
    let mut title_bar = TitleBarOptions::default();
    title_bar.style = TitleBarStyle::Hidden;
    title_bar.height = Some(TITLE_BAR_HEIGHT);
    title_bar.controls = controls;
    title_bar
}

/// What shows through the app's surfaces, laid under all of them.
pub(crate) fn window_glass(prefs: Preferences) -> Option<AnyElement> {
    match ground() {
        Ground::SeeThrough => Some(window_material(prefs).into_element()),
        Ground::Lit => Some(window_light(prefs).into_element()),
        Ground::Paper => None,
    }
}

/// How strong the accent is where an opaque window's light is brightest,
/// before the surfaces over it take their share, and in the far corner.
pub(super) const LIGHT: f32 = 0.30;
const LIGHT_FAR: f32 = 0.14;

/// The light an opaque window's surfaces let through: the accent falling
/// off across the window. It has no detail, so it needs no blur.
fn window_light(prefs: Preferences) -> impl IntoElement {
    when(
        move || active_glass(prefs).is_some(),
        || {
            view()
                .test_id("window-light")
                .absolute()
                .inset_0()
                .pointer_events(PointerEvents::None)
                .accessibility_elements_hidden(true)
                .bg(move || theme().background)
                .bg_linear_to_br()
                .gradient_from(move || theme().primary.opacity(LIGHT))
                .gradient_via(move || theme().primary.opacity(0.0))
                .gradient_to(move || theme().primary.opacity(LIGHT_FAR))
        },
    )
}

/// Only the material is faded, never the text or its tint. AppKit and DWM
/// own the blur kernel; a percentage mixes their blur with the clear desktop.
fn window_material(prefs: Preferences) -> impl IntoElement {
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
            // Never Liquid Glass here: it is made for controls over content.
            // Under a see-through window it adds no light of its own, and a
            // dark desktop turns the whole shell to gray mud.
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
