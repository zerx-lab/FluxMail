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
}
