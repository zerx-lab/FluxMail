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

/// The target language used when translating messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum TranslationTarget {
    /// Follows the active interface language (`zh-CN` in Chinese UI, `en` in English UI).
    #[default]
    Auto,
    ZhCn,
    ZhTw,
    En,
    Ja,
    Ko,
    Fr,
    De,
    Es,
    Ru,
    Pt,
    Ar,
}

impl TranslationTarget {
    pub(crate) const ALL: [Self; 12] = [
        Self::Auto,
        Self::ZhCn,
        Self::ZhTw,
        Self::En,
        Self::Ja,
        Self::Ko,
        Self::Fr,
        Self::De,
        Self::Es,
        Self::Ru,
        Self::Pt,
        Self::Ar,
    ];

    /// Explicit languages for quick re-translation pickers (excluding `Auto`).
    pub(crate) const EXPLICIT: [Self; 11] = [
        Self::ZhCn,
        Self::ZhTw,
        Self::En,
        Self::Ja,
        Self::Ko,
        Self::Fr,
        Self::De,
        Self::Es,
        Self::Ru,
        Self::Pt,
        Self::Ar,
    ];

    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::Auto => "translation.lang.auto",
            Self::ZhCn => "translation.lang.zh_cn",
            Self::ZhTw => "translation.lang.zh_tw",
            Self::En => "translation.lang.en",
            Self::Ja => "translation.lang.ja",
            Self::Ko => "translation.lang.ko",
            Self::Fr => "translation.lang.fr",
            Self::De => "translation.lang.de",
            Self::Es => "translation.lang.es",
            Self::Ru => "translation.lang.ru",
            Self::Pt => "translation.lang.pt",
            Self::Ar => "translation.lang.ar",
        }
    }

    /// Resolves this preference to a concrete BCP-47 language tag for the provider.
    pub(crate) fn resolved_code(self) -> String {
        match self {
            Self::Auto => nsh_core::t!("translation.auto_target_code"),
            Self::ZhCn => "zh-CN".to_owned(),
            Self::ZhTw => "zh-TW".to_owned(),
            Self::En => "en".to_owned(),
            Self::Ja => "ja".to_owned(),
            Self::Ko => "ko".to_owned(),
            Self::Fr => "fr".to_owned(),
            Self::De => "de".to_owned(),
            Self::Es => "es".to_owned(),
            Self::Ru => "ru".to_owned(),
            Self::Pt => "pt".to_owned(),
            Self::Ar => "ar".to_owned(),
        }
    }

    /// Returns the localized display name for a language tag when known.
    pub(crate) fn display_name(code: &str) -> String {
        let normalized = code.trim().to_ascii_lowercase();
        let key = match normalized.as_str() {
            "zh" | "zh-cn" | "zh-hans" => Some("translation.lang.zh_cn"),
            "zh-tw" | "zh-hk" | "zh-hant" => Some("translation.lang.zh_tw"),
            "en" | "en-us" | "en-gb" => Some("translation.lang.en"),
            "ja" => Some("translation.lang.ja"),
            "ko" => Some("translation.lang.ko"),
            "fr" => Some("translation.lang.fr"),
            "de" => Some("translation.lang.de"),
            "es" => Some("translation.lang.es"),
            "ru" => Some("translation.lang.ru"),
            "pt" | "pt-br" | "pt-pt" => Some("translation.lang.pt"),
            "ar" => Some("translation.lang.ar"),
            _ => None,
        };
        match key {
            Some(k) => nsh_core::t!(k),
            None => code.to_owned(),
        }
    }

    /// Parses a BCP-47 tag or `"auto"` into a preset target language.
    pub(crate) fn from_tag(tag: &str) -> Option<Self> {
        match tag.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "zh" | "zh-cn" | "zh-hans" => Some(Self::ZhCn),
            "zh-tw" | "zh-hk" | "zh-hant" => Some(Self::ZhTw),
            "en" | "en-us" | "en-gb" => Some(Self::En),
            "ja" => Some(Self::Ja),
            "ko" => Some(Self::Ko),
            "fr" => Some(Self::Fr),
            "de" => Some(Self::De),
            "es" => Some(Self::Es),
            "ru" => Some(Self::Ru),
            "pt" | "pt-br" | "pt-pt" => Some(Self::Pt),
            "ar" => Some(Self::Ar),
            _ => None,
        }
    }

    /// Stable identifier serialized for preferences and TSX bridge calls.
    pub(crate) fn tag(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::ZhCn => "zh-CN",
            Self::ZhTw => "zh-TW",
            Self::En => "en",
            Self::Ja => "ja",
            Self::Ko => "ko",
            Self::Fr => "fr",
            Self::De => "de",
            Self::Es => "es",
            Self::Ru => "ru",
            Self::Pt => "pt",
            Self::Ar => "ar",
        }
    }
}

fn default_translation_provider() -> String {
    crate::extensions::BUILTIN_GOOGLE_FREE_PROVIDER.to_owned()
}

/// The device's translation settings: which provider ID to call (built-in
/// `"google_free"` or a dynamically registered `.nshpkg` extension provider)
/// and the default target language.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct TranslationPreferences {
    #[serde(default = "default_translation_provider")]
    pub(crate) provider: String,
    pub(crate) target: TranslationTarget,
}

impl Default for TranslationPreferences {
    fn default() -> Self {
        Self {
            provider: default_translation_provider(),
            target: TranslationTarget::default(),
        }
    }
}

/// How newly arrived mail notifies the user on macOS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum MailNotificationMode {
    /// macOS Notification Center banners only.
    System,
    /// Floating notch Dynamic Island only.
    #[default]
    DynamicIsland,
    /// Both macOS system notifications and the Dynamic Island.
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

/// What closing the main window does on the desktops (its close button,
/// the close key, `⌘W` / `Ctrl+W` with no tab to close).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum CloseAction {
    /// Hides the window; the app keeps syncing and alerting from the menu
    /// bar (the system tray elsewhere) until the person quits it.
    #[default]
    Background,
    /// Quits the app.
    Quit,
}

/// What is saved: every preference, each its default when the saved JSON
/// leaves it out (one saved by an older version).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Saved {
    theme_mode: ThemeMode,
    palette: Palette,
    language: Language,
    glass: Glass,
    translation: TranslationPreferences,
    mail_notification: MailNotificationMode,
    close_action: CloseAction,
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
    translation: Signal<TranslationPreferences>,
    mail_notification: Signal<MailNotificationMode>,
    close_action: Signal<CloseAction>,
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
            translation: signal(saved.translation),
            mail_notification: signal(saved.mail_notification),
            close_action: signal(saved.close_action),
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

    pub(crate) fn translation(self) -> TranslationPreferences {
        self.translation.get()
    }

    pub(crate) fn mail_notification(self) -> MailNotificationMode {
        self.mail_notification.get()
    }

    pub(crate) fn close_action(self) -> CloseAction {
        self.close_action.get()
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

    pub(crate) fn set_translation_provider(self, provider: impl Into<String>) {
        let next = provider.into();
        let trimmed = next.trim();
        let provider = if trimmed.is_empty() {
            default_translation_provider()
        } else {
            trimmed.to_owned()
        };
        self.change(
            self.translation,
            TranslationPreferences {
                provider,
                ..self.translation.get_untracked()
            },
        );
    }

    pub(crate) fn set_translation_target(self, target: TranslationTarget) {
        self.change(
            self.translation,
            TranslationPreferences {
                target,
                ..self.translation.get_untracked()
            },
        );
    }

    pub(crate) fn set_mail_notification(self, mode: MailNotificationMode) {
        self.change(self.mail_notification, mode);
    }

    pub(crate) fn set_close_action(self, action: CloseAction) {
        self.change(self.close_action, action);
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
            translation: self.translation.get_untracked(),
            mail_notification: self.mail_notification.get_untracked(),
            close_action: self.close_action.get_untracked(),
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
        assert_eq!(saved.close_action, CloseAction::Background);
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
