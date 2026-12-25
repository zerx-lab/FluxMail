//! The app's theme: `theme.json` (shadcn's `cssVars`, over NSH's default
//! theme) with the picked palette of `themes/` over it. Every color the app
//! draws with is a token of the result; no color is written in Rust.

use std::sync::LazyLock;

use fluxmail_proto::MailboxColor;
use nsh_base::{Theme, theme};
use nsh_core::prelude::*;
use serde_json::Value;

use super::{Icon, IconSize, icon};

use crate::store::Palette;

/// The base theme: what `nsh.json` `"theme"` names.
const BASE: &str = include_str!("../../theme.json");

/// The base light palette uses colors supported by Gmail's label API.
/// Keep the server value independent of appearance and host theme overrides.
static FOLDER_COLORS: LazyLock<Option<Value>> = LazyLock::new(|| {
    let mut base: Value = serde_json::from_str(BASE).ok()?;
    Some(base.get_mut("cssVars")?.get_mut("light")?.take())
});

fn folder_color_channels(token: &'static str) -> Option<(&'static str, &'static str)> {
    let palette = FOLDER_COLORS.as_ref()?;
    Some((
        palette.get("folder-label-text")?.as_str()?,
        palette.get(token)?.as_str()?,
    ))
}

pub(crate) fn folder_color_value(token: &'static str) -> Option<MailboxColor> {
    let (text, background) = folder_color_channels(token)?;
    Some(MailboxColor {
        text: text.to_ascii_lowercase(),
        background: background.to_ascii_lowercase(),
    })
}

pub(crate) fn folder_color_matches(token: &'static str, color: &MailboxColor) -> bool {
    folder_color_channels(token).is_some_and(|(text, background)| {
        color.text.eq_ignore_ascii_case(text) && color.background.eq_ignore_ascii_case(background)
    })
}

pub(crate) fn folder_swatch(token: &'static str) -> Option<AdaptiveColor> {
    theme().color(token)
}

/// A primary control's fill under the pointer, and the accent as text on a
/// tint of itself. Solid: a translucent fill would take on what is behind
/// it and lose contrast with its label.
pub(super) fn primary_hover() -> AdaptiveColor {
    theme().color("primary-hover").unwrap_or(theme().primary)
}

/// A primary control's fill while pressed, solid as [`primary_hover`].
pub(super) fn primary_pressed() -> AdaptiveColor {
    theme().color("primary-pressed").unwrap_or(theme().primary)
}

/// The fill of a mark floating over content while the pointer is on it or
/// its menu is open: solid, for the content under it.
pub(super) fn mark_hover() -> AdaptiveColor {
    theme().color("pill").unwrap_or(theme().secondary)
}

/// A server's folder color is user data. Known presets use their
/// appearance-aware swatches, and other valid colors use the server value.
pub(crate) fn folder_glyph(
    glyph: Icon,
    paint: impl Fn() -> Option<AdaptiveColor> + 'static,
) -> impl IntoElement {
    icon(glyph, IconSize::Md).text_color(move || paint().unwrap_or_else(|| theme().sidebar_primary))
}

/// The theme file of a palette: only the tokens it changes.
fn palette_file(palette: Palette) -> Option<&'static str> {
    match palette {
        Palette::Neutral => None,
        Palette::Blue => Some(include_str!("../../themes/blue.json")),
        Palette::Violet => Some(include_str!("../../themes/violet.json")),
        Palette::Emerald => Some(include_str!("../../themes/emerald.json")),
    }
}

/// The theme the app draws with in `palette`. A file that does not parse is
/// logged and left out: the base theme, or NSH's default under it.
pub(crate) fn app_theme(palette: Palette) -> Theme {
    let json = match palette_file(palette) {
        None => BASE.to_owned(),
        Some(overlay) => match layered(BASE, overlay) {
            Ok(json) => json,
            Err(error) => {
                log::warn!("theme: palette {palette:?}: {error}");
                BASE.to_owned()
            }
        },
    };
    Theme::from_json(&json).unwrap_or_else(|error| {
        log::warn!("theme: {error}");
        Theme::default()
    })
}

/// `overlay`'s values over `base`'s, object by object: a palette sets a
/// few tokens of an appearance and keeps the rest of the base's.
fn layered(base: &str, overlay: &str) -> serde_json::Result<String> {
    let mut base: Value = serde_json::from_str(base)?;
    let overlay: Value = serde_json::from_str(overlay)?;
    merge(&mut base, overlay);
    serde_json::to_string(&base)
}

fn merge(base: &mut Value, overlay: Value) {
    match (base, overlay) {
        (Value::Object(base), Value::Object(overlay)) => {
            for (key, value) in overlay {
                merge(base.entry(key).or_insert(Value::Null), value);
            }
        }
        (base, overlay) => *base = overlay,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        store::Glass,
        ui::{
            appearance::LIGHT,
            dynamic_island::{UNDO_HOVER, UNDO_PRESSED},
            glass::Weight,
            tokens::TRACK_OPACITY,
        },
    };

    const PALETTES: [Palette; 4] = [
        Palette::Neutral,
        Palette::Blue,
        Palette::Violet,
        Palette::Emerald,
    ];

    #[test]
    fn every_palette_parses_without_dropping_a_value() {
        for palette in PALETTES {
            if let Some(overlay) = palette_file(palette) {
                let (_, ignored) =
                    Theme::from_json_lenient(&layered(BASE, overlay).unwrap()).unwrap();
                assert!(ignored.is_empty(), "{palette:?}: {ignored:?}");
            }
        }
        let (_, ignored) = Theme::from_json_lenient(BASE).unwrap();
        assert!(ignored.is_empty(), "theme.json: {ignored:?}");
    }

    #[test]
    fn a_palette_changes_the_accent_and_keeps_the_base() {
        let neutral = app_theme(Palette::Neutral);
        for palette in &PALETTES[1..] {
            let theme = app_theme(*palette);
            assert_ne!(theme.primary, neutral.primary, "{palette:?}");
            assert_ne!(theme.ring, neutral.ring, "{palette:?}");
            assert_eq!(theme.background, neutral.background, "{palette:?}");
            assert_eq!(theme.radius, neutral.radius, "{palette:?}");
        }
        let distinct: std::collections::HashSet<String> = PALETTES
            .iter()
            .map(|palette| format!("{:?}", app_theme(*palette).primary))
            .collect();
        assert_eq!(distinct.len(), PALETTES.len());
    }

    /// WCAG 2's contrast ratio of two opaque colors.
    fn contrast(a: Rgba, b: Rgba) -> f32 {
        let luminance = |color: Rgba| {
            let linear = |channel: f32| {
                if channel <= 0.04045 {
                    channel / 12.92
                } else {
                    ((channel + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// The least contrast, in both appearances, of `mark` over `layers`
    /// painted in order on each of `grounds`.
    fn least_contrast(mark: AdaptiveColor, layers: &[AdaptiveColor], grounds: &[Rgba]) -> f32 {
        let mut least = f32::MAX;
        for pick in [|c: AdaptiveColor| c.light, |c: AdaptiveColor| c.dark] {
            for ground in grounds {
                let under = layers
                    .iter()
                    .fold(*ground, |under, layer| under.blend(pick(*layer).into()));
                least = least.min(contrast(under.blend(pick(mark).into()), under));
            }
        }
        least
    }

    fn gray(channel: f32) -> Rgba {
        Rgba {
            r: channel,
            g: channel,
            b: channel,
            a: 1.0,
        }
    }

    /// The washes alone keep text readable, whatever a system's material
    /// adds: over content blurred to solid black or white, and secondary
    /// text at full strength over the middle tones a blur makes of a page.
    #[test]
    fn text_on_glass_reads_over_any_content() {
        let theme = app_theme(Palette::Neutral);
        let extremes = [gray(0.0), gray(1.0)];
        let scrim = theme.color("scrim").unwrap();
        for weight in [Weight::Mark, Weight::Panel, Weight::Sheet] {
            let wash = theme.popover.opacity(weight.wash());
            let text = least_contrast(theme.popover_foreground, &[wash], &extremes);
            assert!(text >= 4.5, "{weight:?} text: {text:.2}");
            let quiet = least_contrast(theme.muted_foreground, &[wash], &[gray(0.5)]);
            assert!(quiet >= 4.5, "{weight:?} quiet text: {quiet:.2}");
        }
        let panel = theme.popover.opacity(Weight::Panel.wash());
        let quiet = least_contrast(theme.muted_foreground, &[panel, theme.accent], &extremes);
        assert!(quiet >= 3.0, "a highlighted row: {quiet:.2}");
        let sheet = theme.popover.opacity(Weight::Sheet.wash());
        let quiet = least_contrast(theme.muted_foreground, &[scrim, sheet], &extremes);
        assert!(quiet >= 4.5, "a dialog's quiet text: {quiet:.2}");
    }

    /// An opaque window's light, at its brightest under the thinnest
    /// surfaces the person can choose.
    #[test]
    fn text_reads_over_the_windows_light_in_every_palette() {
        let thinnest = f32::from(Glass::MIN_OPACITY) / 100.0;
        for palette in PALETTES {
            let theme = app_theme(palette);
            for surface in [theme.sidebar, theme.background] {
                let layers = [
                    theme.background,
                    theme.primary.opacity(LIGHT),
                    surface.opacity(thinnest),
                ];
                for text in [theme.foreground, theme.muted_foreground] {
                    let ratio = least_contrast(text, &layers, &[gray(1.0)]);
                    assert!(ratio >= 4.5, "{palette:?}: {ratio:.2}");
                }
            }
        }
    }

    /// Every pair as it is drawn: the mark over a surface and the washes
    /// on it, blended in order.
    #[test]
    fn text_and_controls_keep_their_contrast_in_every_palette() {
        const TEXT: f32 = 4.5;
        const GRAPHIC: f32 = 3.0;

        for palette in PALETTES {
            let theme = app_theme(palette);
            let named = |name: &str| {
                theme
                    .color(name)
                    .unwrap_or_else(|| panic!("{name} is not a color of the theme"))
            };
            let primary = theme.primary;
            let mut pairs: Vec<(&str, f32, AdaptiveColor, Vec<AdaptiveColor>)> = vec![
                (
                    "primary label",
                    TEXT,
                    theme.primary_foreground,
                    vec![primary],
                ),
                (
                    "primary label, hovered",
                    TEXT,
                    theme.primary_foreground,
                    vec![named("primary-hover")],
                ),
                (
                    "primary label, pressed",
                    TEXT,
                    theme.primary_foreground,
                    vec![named("primary-pressed")],
                ),
                (
                    "island sent",
                    TEXT,
                    named("island-sent-foreground"),
                    vec![named("island-sent")],
                ),
                (
                    "island placeholder",
                    TEXT,
                    named("island-subtle-foreground"),
                    vec![named("island-field")],
                ),
            ];
            let progress = named("island-progress-foreground");
            for wash in [0.0, UNDO_HOVER, UNDO_PRESSED] {
                pairs.push((
                    "island progress and Undo",
                    TEXT,
                    progress,
                    vec![named("island-progress"), progress.opacity(wash)],
                ));
            }
            for wash in [0.10, 0.14, 0.18] {
                pairs.push((
                    "star on a selected row",
                    GRAPHIC,
                    named("star"),
                    vec![theme.card, primary.opacity(wash)],
                ));
            }
            for surface in [theme.card, theme.background] {
                pairs.push((
                    "active phone filter",
                    TEXT,
                    named("primary-hover"),
                    vec![surface, primary.opacity(0.12)],
                ));
                pairs.push((
                    "copied",
                    TEXT,
                    named("success"),
                    vec![surface, named("success").opacity(0.10)],
                ));
            }
            // The place shown, on the shell under its light and without it.
            let count = theme.foreground.opacity(0.065);
            for sheen in [0.0, 1.0] {
                let sheen = named("glass-sheen").opacity(sheen);
                let lit = vec![theme.sidebar, sheen, named("glass-lit")];
                pairs.push((
                    "shell text",
                    TEXT,
                    theme.muted_foreground,
                    vec![theme.sidebar, sheen],
                ));
                pairs.push((
                    "shell place",
                    TEXT,
                    theme.sidebar_accent_foreground,
                    lit.clone(),
                ));
                pairs.push(("shell glyph", GRAPHIC, primary, lit.clone()));
                pairs.push(("shell today", TEXT, primary, vec![theme.sidebar, sheen]));
                pairs.push((
                    "shell count",
                    TEXT,
                    theme.secondary_foreground,
                    lit.into_iter().chain([count]).collect(),
                ));
            }
            let track = theme.muted_foreground.opacity(TRACK_OPACITY);
            for surface in [theme.card, theme.background, theme.sidebar, theme.popover] {
                pairs.push((
                    "switch track and slider rail",
                    GRAPHIC,
                    track,
                    vec![surface],
                ));
            }
            pairs.push((
                "thumb of a switch that is off",
                GRAPHIC,
                theme.card,
                vec![theme.card, track],
            ));

            for appearance in ["light", "dark"] {
                let pick = |color: AdaptiveColor| {
                    if appearance == "dark" {
                        color.dark
                    } else {
                        color.light
                    }
                };
                for (name, least, mark, layers) in &pairs {
                    let under = layers
                        .iter()
                        .map(|layer| Rgba::from(pick(*layer)))
                        .reduce(|under, layer| under.blend(layer))
                        .unwrap();
                    let ratio = contrast(under.blend(pick(*mark).into()), under);
                    assert!(
                        ratio >= *least,
                        "{palette:?} {appearance}, {name}: {ratio:.2} of {least}"
                    );
                }
            }
        }
    }
}
