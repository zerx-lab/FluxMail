//! The app's theme: `theme.json` (shadcn's `cssVars`, over NSH's default
//! theme) with the picked palette of `themes/` over it. Every color the app
//! draws with is a token of the result; no color is written in Rust.

use nsh_base::Theme;
use serde_json::Value;

use crate::store::Palette;

/// The base theme: what `nsh.json` `"theme"` names.
const BASE: &str = include_str!("../../theme.json");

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
