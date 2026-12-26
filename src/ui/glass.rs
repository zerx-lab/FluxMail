//! The one material of everything that floats over content: menus, cards,
//! dialogs, notices, the marks over a list or a message.
//!
//! What blurs the content behind such a surface depends on the system and
//! on the window the surface is drawn in ([`Host`]); [`Backing`] is that
//! table. Over the blur lies a wash of the surface's own color, as strong
//! as what the surface holds needs ([`Weight`]), then a hairline, a lit
//! upper edge and one shadow. Where nothing blurs, the surface is solid:
//! content never shows sharp through text.

use nsh_base::theme;
use nsh_core::{
    GlassEffect, MacOsBackdrop, MacOsBackdropBlending, MacOsBackdropMaterial, MacOsViewProps,
    WindowsBackdrop, WindowsViewProps,
    element::{StyleRefinement, os_version},
    platform::Os,
    prelude::*,
};

use super::{
    appearance::{glass_on, on_shell},
    tokens::HAIRLINE,
};
use crate::store::{Preferences, use_preferences};

/// The blur behind a floating surface, and how much it livens the colors
/// it spreads, which a blur alone turns gray.
const BLUR: Points = px(24.0);
const SATURATION: f32 = 1.4;

/// How much of its color a popup keeps over Windows' Acrylic. Windows 10
/// draws no Acrylic and reports the same version as Windows 11, so what is
/// left of the content must not read there either.
const ACRYLIC_WASH: f32 = 0.96;

/// How much of a panel's own color iOS's Liquid Glass takes.
const LIQUID_TINT: f32 = 0.88;

/// How much of its own color a tall panel keeps over iOS's glass.
const VEIL: f32 = 0.82;

/// The window a surface is drawn in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Host {
    /// The window of the content under it: a dialog, a notice, a mark.
    Window,
    /// On the desktops a window of its own: a menu, a popover. A blur of
    /// "this window" would find nothing there.
    Popup,
}

/// What is behind a floating surface's wash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Backing {
    /// iOS 26's Liquid Glass, which brings its own edge and depth: a fill,
    /// a border or a shadow would hide it.
    Bare,
    /// The system's glass under the wash.
    Liquid,
    /// A blur of the content.
    Frost,
    /// AppKit's menu material, blurring what is behind the popup's window.
    Behind,
    /// Windows' flyout material.
    Acrylic,
    /// Nothing: the surface stays solid.
    Solid,
}

impl Backing {
    /// `version` is the system's major version, the API level on Android.
    fn of(host: Host, os: Os, version: u16) -> Self {
        match (os, host) {
            (Os::Ios, _) if version >= 26 => Self::Bare,
            (Os::MacOs, _) if version >= 26 => Self::Liquid,
            (Os::Android, _) if version >= 33 => Self::Liquid,
            (Os::MacOs, Host::Popup) => Self::Behind,
            (Os::Ios | Os::MacOs | Os::Web, _) => Self::Frost,
            (Os::Android, _) if version >= 31 => Self::Frost,
            (Os::Windows, Host::Popup) => Self::Acrylic,
            // Windows cannot blur a message's web view into a dialog over
            // it, and GTK draws no backdrop at all.
            _ => Self::Solid,
        }
    }

    fn here(host: Host) -> Self {
        Self::of(host, os(), os_version().0)
    }
}

/// Whether this system draws anything see-through over content.
pub(super) fn floats_clear() -> bool {
    [Host::Window, Host::Popup]
        .into_iter()
        .any(|host| Backing::here(host) != Backing::Solid)
}

/// How much a surface holds, so how much of its own color it keeps and how
/// far it stands off the content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Weight {
    /// A glyph or two.
    Mark,
    /// Rows or a few lines of text.
    Panel,
    /// A form, over a dimmed window.
    Sheet,
}

impl Weight {
    pub(super) const fn wash(self) -> f32 {
        match self {
            Self::Mark => 0.72,
            Self::Panel => 0.80,
            Self::Sheet => 0.86,
        }
    }

    fn shadow(self, style: StyleRefinement) -> StyleRefinement {
        match self {
            Self::Mark => style.shadow_sm(),
            Self::Panel => style.shadow_lg(),
            Self::Sheet => style.shadow_xl(),
        }
    }
}

/// The sides of a surface that carry its hairline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Edge {
    All,
    /// A sheet docked to the screen's foot.
    Top,
}

/// The material of the surfaces drawn in one kind of window. Take it where
/// a component is made ([`material`]); its styles then follow the person's
/// choice of glass.
#[derive(Clone, Copy)]
pub(super) struct Material {
    prefs: Preferences,
    backing: Backing,
}

pub(super) fn material(host: Host) -> Material {
    Material {
        prefs: use_preferences(),
        backing: Backing::here(host),
    }
}

impl Material {
    /// What backs a surface of `weight`. A form's text needs more than
    /// iOS's tint, which lets the letters of the content under it through.
    fn under(self, weight: Weight) -> Backing {
        match (self.backing, weight) {
            (Backing::Bare, Weight::Sheet) => Backing::Liquid,
            (backing, _) => backing,
        }
    }

    /// Whether content shows through (tracked).
    fn clear(self) -> bool {
        self.backing != Backing::Solid && glass_on(self.prefs)
    }

    /// `surface` of the color `solid` (tracked), without an edge.
    pub(super) fn lay<S: Styled>(
        self,
        surface: S,
        weight: Weight,
        solid: impl Fn() -> AdaptiveColor + 'static,
    ) -> S {
        surface.style_with(move |style| {
            let solid = solid();
            if !self.clear() {
                return style.bg(solid);
            }
            let washed = solid.opacity(weight.wash());
            match self.under(weight) {
                Backing::Bare => {
                    let style = style.glass_effect(GlassEffect::Regular);
                    if weight == Weight::Mark {
                        style
                    } else {
                        style.glass_tint_color(Some(solid.opacity(LIQUID_TINT)))
                    }
                }
                Backing::Liquid => frosted(style.glass_effect(GlassEffect::Regular)).bg(washed),
                Backing::Frost => frosted(style).bg(washed),
                Backing::Behind => style.bg(washed),
                Backing::Acrylic => style.bg(solid.opacity(ACRYLIC_WASH)),
                Backing::Solid => style.bg(solid),
            }
        })
    }

    /// [`Material::lay`] with the edge and the shadow that lift it off the
    /// content.
    pub(super) fn raise<S: Styled>(
        self,
        surface: S,
        weight: Weight,
        edge: Edge,
        solid: impl Fn() -> AdaptiveColor + 'static,
    ) -> S {
        self.lay(surface, weight, solid).style_with(move |style| {
            if self.under(weight) == Backing::Bare && self.clear() {
                return style;
            }
            let style = match edge {
                Edge::All => style.border(HAIRLINE),
                Edge::Top => style.border_t(HAIRLINE),
            };
            let style = weight.shadow(style.border_color(theme().border));
            if glass_on(self.prefs) {
                style.inset_shadow_2xs().inset_shadow_color(rim())
            } else {
                style
            }
        })
    }

    /// What a popup's own window blurs on a macOS without Liquid Glass
    /// (tracked). Elsewhere none: AppKit's material would replace the glass.
    pub(super) fn popup_macos(self) -> MacOsViewProps {
        let mut props = MacOsViewProps::default();
        if self.backing == Backing::Behind && self.clear() {
            let mut backdrop = MacOsBackdrop::default();
            backdrop.material = MacOsBackdropMaterial::Menu;
            backdrop.blending = MacOsBackdropBlending::BehindWindow;
            props.backdrop = Some(backdrop);
        }
        props
    }

    /// The same for Windows' flyouts (tracked).
    pub(super) fn popup_windows(self) -> WindowsViewProps {
        let mut props = WindowsViewProps::default();
        if self.backing == Backing::Acrylic && self.clear() {
            props.backdrop = Some(WindowsBackdrop::default());
        }
        props
    }
}

fn frosted(style: StyleRefinement) -> StyleRefinement {
    style.backdrop_blur(BLUR).backdrop_saturate(SATURATION)
}

/// The fill of the place that shows, in a sidebar, the tab strip or the
/// rail. On the workbench's shell it is a brighter pane of the same glass:
/// a gray wash there reads as a stain. Its edge keeps it apart from a
/// shell as light as itself. Elsewhere it is the sidebar's neutral wash.
/// Take it where the component is made.
pub(super) fn selection() -> impl Fn(StyleRefinement) -> StyleRefinement + Copy + 'static {
    let lit = on_shell();
    move |style| {
        if lit {
            style
                .bg(lit_glass)
                .ring(HAIRLINE)
                .ring_color(move || theme().border)
                .shadow_sm()
                .inset_shadow_2xs()
                .inset_shadow_color(rim)
        } else {
            style.bg(move || theme().sidebar_accent)
        }
    }
}

/// [`selection`]'s fill under the pointer (tracked): lit glass stays as
/// bright, since a wash would dim it.
pub(super) fn selection_hovered() -> impl Fn() -> AdaptiveColor + Copy + 'static {
    let lit = on_shell();
    move || {
        if lit {
            lit_glass()
        } else {
            theme().foreground.opacity(0.09)
        }
    }
}

fn lit_glass() -> AdaptiveColor {
    theme()
        .color("glass-lit")
        .unwrap_or_else(|| theme().sidebar_accent)
}

/// The light a floating surface catches along its upper edge.
fn rim() -> AdaptiveColor {
    theme()
        .color("glass-rim")
        .unwrap_or(AdaptiveColor::TRANSPARENT)
}

/// A small surface floating over a list or a message: its hairline, lit
/// edge and shadow. It holds glyphs; `text` says it holds a line of text.
pub(crate) fn floating_mark<S: Styled>(surface: S, text: bool) -> S {
    let weight = if text { Weight::Panel } else { Weight::Mark };
    material(Host::Window).raise(surface, weight, Edge::All, || theme().popover)
}

/// Whether the phone's shell takes the system's own floating bars.
pub(crate) fn native_glass() -> bool {
    os() == Os::Ios
}

/// Lays `solid` (tracked) over the glass of a panel as tall as the screen:
/// iOS's tint alone lets the text of a list under it through its own rows.
/// Nothing where the panel is solid already.
pub(super) fn veil<S: Styled>(content: S, solid: impl Fn() -> AdaptiveColor + 'static) -> S {
    let material = material(Host::Window);
    content.style_with(move |style| {
        if native_glass() && material.clear() {
            style.bg(solid().opacity(VEIL))
        } else {
            style
        }
    })
}

/// A control floating over content on iOS 26: the glass answers the finger,
/// and takes `tint` (tracked) where the control has a color of its own.
/// Elsewhere it is filled with `solid` (tracked).
pub(super) fn control<S: Styled>(
    surface: S,
    solid: impl Fn() -> AdaptiveColor + 'static,
    tint: impl Fn() -> Option<AdaptiveColor> + 'static,
) -> S {
    let material = material(Host::Window);
    surface.style_with(move |style| {
        if material.backing == Backing::Bare && material.clear() {
            style
                .glass_effect(GlassEffect::Regular.interactive())
                .glass_tint_color(tint())
        } else {
            style.bg(solid())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_surface_is_see_through_only_where_something_blurs_behind_it() {
        use Backing::{Acrylic, Bare, Behind, Frost, Liquid, Solid};
        for (os, version, window, popup) in [
            (Os::MacOs, 27, Liquid, Liquid),
            (Os::MacOs, 15, Frost, Behind),
            (Os::Ios, 26, Bare, Bare),
            (Os::Ios, 18, Frost, Frost),
            (Os::Android, 35, Liquid, Liquid),
            (Os::Android, 31, Frost, Frost),
            (Os::Android, 30, Solid, Solid),
            (Os::Windows, 10, Solid, Acrylic),
            (Os::Linux, 0, Solid, Solid),
            (Os::Web, 0, Frost, Frost),
        ] {
            assert_eq!(
                Backing::of(Host::Window, os, version),
                window,
                "{os:?} {version}"
            );
            assert_eq!(
                Backing::of(Host::Popup, os, version),
                popup,
                "{os:?} {version}"
            );
        }
    }
}
