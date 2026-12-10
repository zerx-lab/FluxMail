//! How the person wants the app to look and speak: its theme, accent,
//! language and window glass. This device's choice, kept in NSH's storage
//! (`nsh_core::storage`), never in the mail engine: another device of the
//! same accounts keeps its own.
//!
//! [`Preferences`] owns the values; `ui::appearance` applies them to the
//! surface (color scheme, locale, tokens, window attributes).

use nsh_core::{prelude::*, storage::Storage};
use serde::{Deserialize, Serialize};

/// The storage key of the saved preferences (JSON).
const KEY: &str = "fluxmail.preferences";

/// Light or dark, or the system's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

/// The accent the theme is drawn with: `theme.json` alone, or one of the
/// palettes in `themes/` over it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Palette {
    #[default]
    Neutral,
    Blue,
    Violet,
    Emerald,
}

/// The language of the app's text, or the system's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Language {
    #[default]
    System,
    English,
    SimplifiedChinese,
}

/// How strongly the system's material blurs what is behind the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Blur {
    /// None: the desktop shows through, only tinted.
    None,
    #[default]
    Soft,
    Strong,
}

/// The window's glass: whether the desktop shows through the window, how
/// opaque the app's background stays over it, and how blurred it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct Glass {
    pub(crate) enabled: bool,
    /// The background's opacity in percent, from [`Glass::MIN_OPACITY`]
    /// to 100: below it text over a busy desktop stops being legible.
    pub(crate) opacity: u8,
    pub(crate) blur: Blur,
}

impl Glass {
    pub(crate) const MIN_OPACITY: u8 = 40;
    pub(crate) const MAX_OPACITY: u8 = 100;
    pub(crate) const OPACITY_STEP: u8 = 5;

    /// The same glass with its opacity inside the range the UI offers.
    fn clamped(self) -> Self {
        Self {
            opacity: self.opacity.clamp(Self::MIN_OPACITY, Self::MAX_OPACITY),
            ..self
        }
    }
}

impl Default for Glass {
    fn default() -> Self {
        Self {
            enabled: true,
            opacity: 80,
            blur: Blur::Soft,
        }
    }
}

/// How incoming mail alerts are presented on macOS.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MailNotificationMode {
    System,
    #[default]
    DynamicIsland,
    Both,
}

impl MailNotificationMode {
    pub(crate) fn uses_system(self) -> bool {
        matches!(self, Self::System | Self::Both)
    }

    pub(crate) fn uses_dynamic_island(self) -> bool {
        matches!(self, Self::DynamicIsland | Self::Both)
    }
}

/// What is saved: every preference, each its default when the saved JSON
/// leaves it out (one saved by an older version).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Saved {
    theme_mode: ThemeMode,
    palette: Palette,
    language: Language,
    glass: Glass,
    mail_notification: MailNotificationMode,
}

/// A `Copy` handle to the preferences. [`provide_context`] it once, at the
/// root; pages take it with [`use_preferences`]. One signal per preference,
/// so dragging the opacity reruns only what reads the glass.
#[derive(Clone, Copy)]
pub(crate) struct Preferences {
    theme_mode: Signal<ThemeMode>,
    palette: Signal<Palette>,
    language: Signal<Language>,
    glass: Signal<Glass>,
    mail_notification: Signal<MailNotificationMode>,
}

/// Returns the ambient [`Preferences`], or loads and provides them when a
/// standalone UI module is mounted outside the default app shell.
pub(crate) fn use_preferences() -> Preferences {
    if let Some(existing) = use_context::<Preferences>().or_else(crate::bridge::active_preferences)
    {
        existing
    } else {
        let loaded = Preferences::load();
        provide_context(loaded);
        loaded
    }
}

impl Preferences {
    /// The saved preferences, or the defaults where nothing (or nothing
    /// readable) is saved.
    pub(crate) fn load() -> Self {
        let saved = Storage::get_item(KEY)
            .and_then(|json| {
                serde_json::from_str::<Saved>(&json)
                    .inspect_err(|error| log::warn!("preferences: {error}; using the defaults"))
                    .ok()
            })
            .unwrap_or_default();
        Self {
            theme_mode: signal(saved.theme_mode),
            palette: signal(saved.palette),
            language: signal(saved.language),
            glass: signal(saved.glass.clamped()),
            mail_notification: signal(saved.mail_notification),
        }
    }

    pub(crate) fn theme_mode(self) -> ThemeMode {
        self.theme_mode.get()
    }

    pub(crate) fn palette(self) -> Palette {
        self.palette.get()
    }

    pub(crate) fn language(self) -> Language {
        self.language.get()
    }

    pub(crate) fn glass(self) -> Glass {
        self.glass.get()
    }

    pub(crate) fn mail_notification(self) -> MailNotificationMode {
        self.mail_notification.get()
    }

    pub(crate) fn set_theme_mode(self, mode: ThemeMode) {
        self.change(self.theme_mode, mode);
    }

    pub(crate) fn set_palette(self, palette: Palette) {
        self.change(self.palette, palette);
    }

    pub(crate) fn set_language(self, language: Language) {
        self.change(self.language, language);
    }

    pub(crate) fn set_glass_enabled(self, enabled: bool) {
        self.change(
            self.glass,
            Glass {
                enabled,
                ..self.glass.get_untracked()
            },
        );
    }

    /// Sets the background's opacity, in percent; held to the range.
    pub(crate) fn set_glass_opacity(self, opacity: u8) {
        let glass = Glass {
            opacity,
            ..self.glass.get_untracked()
        }
        .clamped();
        self.change(self.glass, glass);
    }

    pub(crate) fn set_glass_blur(self, blur: Blur) {
        self.change(
            self.glass,
            Glass {
                blur,
                ..self.glass.get_untracked()
            },
        );
    }

    pub(crate) fn set_mail_notification(self, mode: MailNotificationMode) {
        self.change(self.mail_notification, mode);
    }

    /// Sets `value` and saves, unless it is what the signal holds.
    fn change<T: PartialEq + 'static>(self, signal: Signal<T>, value: T) {
        if signal.with_untracked(|current| *current == value) {
            return;
        }
        signal.set(value);
        self.save();
    }

    fn save(self) {
        let saved = Saved {
            theme_mode: self.theme_mode.get_untracked(),
            palette: self.palette.get_untracked(),
            language: self.language.get_untracked(),
            glass: self.glass.get_untracked(),
            mail_notification: self.mail_notification.get_untracked(),
        };
        match serde_json::to_string(&saved) {
            Ok(json) => {
                if let Err(error) = Storage::set_item(KEY, json) {
                    log::warn!("preferences: not saved: {error:?}");
                }
            }
            Err(error) => log::warn!("preferences: not saved: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_file_from_an_older_version_keeps_the_rest_default() {
        let saved: Saved = serde_json::from_str(r#"{"language":"simplifiedChinese"}"#).unwrap();
        assert_eq!(saved.language, Language::SimplifiedChinese);
        assert_eq!(saved.glass, Glass::default());
        assert_eq!(saved.theme_mode, ThemeMode::System);
        assert_eq!(saved.mail_notification, MailNotificationMode::DynamicIsland);
    }

    #[test]
    fn mail_notification_mode_routing_and_serde_roundtrip() {
        assert!(MailNotificationMode::System.uses_system());
        assert!(!MailNotificationMode::System.uses_dynamic_island());
        assert!(!MailNotificationMode::DynamicIsland.uses_system());
        assert!(MailNotificationMode::DynamicIsland.uses_dynamic_island());
        assert!(MailNotificationMode::Both.uses_system());
        assert!(MailNotificationMode::Both.uses_dynamic_island());

        for mode in [
            MailNotificationMode::System,
            MailNotificationMode::DynamicIsland,
            MailNotificationMode::Both,
        ] {
            let json = serde_json::to_string(&mode).unwrap();
            let decoded: MailNotificationMode = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded, mode);
        }
    }

    #[test]
    fn a_saved_opacity_outside_the_range_is_held_to_it() {
        let glass: Glass = serde_json::from_str(r#"{"opacity":3}"#).unwrap();
        assert_eq!(glass.clamped().opacity, Glass::MIN_OPACITY);
        let glass: Glass = serde_json::from_str(r#"{"opacity":255}"#).unwrap();
        assert_eq!(glass.clamped().opacity, Glass::MAX_OPACITY);
    }
}
