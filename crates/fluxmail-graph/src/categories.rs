//! Outlook categories as FluxMail's keywords, and their colors
//! (`outlook/masterCategories`).
//!
//! A message's `categories` are names. The mailbox's master list gives each
//! name a color, one of 25 presets (`preset0` to `preset24`) or `none`.
//! A category with no color is not listed here: it has nothing to say.

use fluxmail_engine::RemoteError;
use fluxmail_proto::{KeywordColor, KeywordHue};
use serde::Deserialize;
use serde_json::json;
use ureq::http::Method;

use crate::http::{Http, segment};
use crate::wire::Page;

/// The presets in the order of their numbers: `presetN` is `PRESETS[N]`.
const PRESETS: [KeywordHue; 25] = [
    KeywordHue::Red,
    KeywordHue::Orange,
    KeywordHue::Brown,
    KeywordHue::Yellow,
    KeywordHue::Green,
    KeywordHue::Teal,
    KeywordHue::Olive,
    KeywordHue::Blue,
    KeywordHue::Purple,
    KeywordHue::Cranberry,
    KeywordHue::Steel,
    KeywordHue::DarkSteel,
    KeywordHue::Gray,
    KeywordHue::DarkGray,
    KeywordHue::Black,
    KeywordHue::DarkRed,
    KeywordHue::DarkOrange,
    KeywordHue::DarkBrown,
    KeywordHue::DarkYellow,
    KeywordHue::DarkGreen,
    KeywordHue::DarkTeal,
    KeywordHue::DarkOlive,
    KeywordHue::DarkBlue,
    KeywordHue::DarkPurple,
    KeywordHue::DarkCranberry,
];

/// `outlookCategory`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Category {
    id: String,
    display_name: Option<String>,
    color: Option<String>,
}

/// The hue behind a `presetN` name; `None` for `none` and for what is not a
/// preset this table knows.
fn hue_of(preset: &str) -> Option<KeywordHue> {
    let number: usize = preset.strip_prefix("preset")?.parse().ok()?;
    PRESETS.get(number).copied()
}

fn preset_of(hue: KeywordHue) -> String {
    let number = PRESETS.iter().position(|known| *known == hue);
    // Every hue is in the table.
    format!("preset{}", number.unwrap_or_default())
}

fn categories(http: &Http) -> Result<Vec<Category>, RemoteError> {
    let mut listed = Vec::new();
    let mut page: Page<Category> = http
        .get(&http.under("/outlook/masterCategories"), None)?
        .ok()?
        .json()?;
    loop {
        listed.append(&mut page.value);
        let Some(link) = page.next.take() else {
            return Ok(listed);
        };
        page = http.follow(&link, None)?.ok()?.json()?;
    }
}

pub(crate) fn keyword_colors(http: &Http) -> Result<Vec<KeywordColor>, RemoteError> {
    Ok(categories(http)?
        .into_iter()
        .filter_map(|category| {
            Some(KeywordColor {
                keyword: category.display_name.filter(|name| !name.is_empty())?,
                color: hue_of(category.color.as_deref()?)?,
            })
        })
        .collect())
}

/// Colors the category named `keyword`, making it when the master list has
/// none by that name. Names match without regard to letter case, as Outlook
/// matches them.
pub(crate) fn set_keyword_color(
    http: &Http,
    keyword: &str,
    color: KeywordHue,
) -> Result<(), RemoteError> {
    let preset = preset_of(color);
    let existing = categories(http)?.into_iter().find(|category| {
        category
            .display_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(keyword))
    });
    match existing {
        Some(category) => http.send_json(
            Method::PATCH,
            &http.under(&format!(
                "/outlook/masterCategories/{}",
                segment(&category.id)
            )),
            &json!({ "color": preset }),
        ),
        None => http.send_json(
            Method::POST,
            &http.under("/outlook/masterCategories"),
            &json!({ "displayName": keyword, "color": preset }),
        ),
    }?
    .ok()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preset_number_names_its_own_hue() {
        for (number, hue) in PRESETS.iter().enumerate() {
            assert_eq!(hue_of(&format!("preset{number}")), Some(*hue));
            assert_eq!(preset_of(*hue), format!("preset{number}"));
        }
        assert_eq!(hue_of("none"), None);
        assert_eq!(hue_of("preset25"), None);
    }
}
