//! How the person wants the app to look and speak: its theme, accent,
//! language and window glass. This device's choice, kept in NSH's storage
//! (`nsh_core::storage`), never in the mail engine: another device of the
//! same accounts keeps its own.
//!
//! [`Preferences`] owns the values; `ui::appearance` applies them to the
//! surface (color scheme, locale, tokens, window attributes).

use std::collections::{BTreeMap, BTreeSet};

use fluxmail_proto::{AccountId, KeywordHue, MailboxId};
use nsh_core::{element::os, platform::Os, prelude::*, storage::Storage};
use serde::{Deserialize, Serialize};

use super::{AlertRules, Workflow};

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
    Neutral,
    #[default]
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

/// Native material selection, independent of the last custom strength.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Blur {
    #[default]
    System,
    Custom,
    // Windows presets, also read from older macOS preferences.
    None,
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
    pub(crate) blur_strength: u8,
}

impl Glass {
    pub(crate) const MIN_OPACITY: u8 = 40;
    pub(crate) const MAX_OPACITY: u8 = 100;
    pub(crate) const OPACITY_STEP: u8 = 1;

    fn for_platform(mut self, platform: Os) -> Self {
        match (platform, self.blur) {
            (Os::MacOs, Blur::None | Blur::Soft | Blur::Strong) => {
                self.blur_strength = match self.blur {
                    Blur::None => 0,
                    Blur::Strong => 100,
                    _ => 50,
                };
                self.blur = Blur::Custom;
            }
            (Os::Windows, Blur::System) => self.blur = Blur::Soft,
            _ => {}
        }
        self.clamped()
    }

    fn clamped(self) -> Self {
        Self {
            opacity: self.opacity.clamp(Self::MIN_OPACITY, Self::MAX_OPACITY),
            blur_strength: self.blur_strength.min(100),
            ..self
        }
    }
}

impl Default for Glass {
    fn default() -> Self {
        Self {
            enabled: true,
            opacity: 80,
            blur: Blur::System,
            blur_strength: 50,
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
    pub(crate) show_button: bool,
}

impl Default for TranslationPreferences {
    fn default() -> Self {
        Self {
            provider: default_translation_provider(),
            target: TranslationTarget::default(),
            show_button: true,
        }
    }
}

/// How newly arrived mail notifies the user. Only the macOS and Windows
/// desktops have a choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum MailNotificationMode {
    /// The system's notifications only.
    System,
    /// The in-app alert panel only: the macOS Dynamic Island or the Windows
    /// notification panel.
    #[default]
    DynamicIsland,
    /// Both system notifications and the alert panel.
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

/// Whether a sender without a photo or brand logo shows their domain's
/// website icon, fetched from the domain's own site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SiteIcons {
    #[default]
    Fetch,
    Off,
}

/// Whether the app looks for newer versions by itself and installs a
/// downloaded one as it quits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum AutoUpdate {
    #[default]
    On,
    Off,
}

/// Whether the app counts itself in FluxMail's anonymous statistics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum UsageReport {
    #[default]
    On,
    Off,
}

/// What a swipe across a message row does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SwipeAction {
    #[default]
    None,
    Read,
    Star,
    Pin,
    Aside,
    Archive,
    Trash,
    Junk,
    Mute,
}

impl SwipeAction {
    pub(crate) const ALL: [Self; 9] = [
        Self::None,
        Self::Read,
        Self::Star,
        Self::Pin,
        Self::Aside,
        Self::Archive,
        Self::Trash,
        Self::Junk,
        Self::Mute,
    ];
}

/// The four places of a row's swipes: toward either side, short or long.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct Swipes {
    pub(crate) right_short: SwipeAction,
    pub(crate) right_long: SwipeAction,
    pub(crate) left_short: SwipeAction,
    pub(crate) left_long: SwipeAction,
}

impl Default for Swipes {
    fn default() -> Self {
        Self {
            right_short: SwipeAction::Read,
            right_long: SwipeAction::Pin,
            left_short: SwipeAction::Archive,
            left_long: SwipeAction::Trash,
        }
    }
}

/// How the inbox lays its mail out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum InboxLayout {
    /// One list, newest first.
    #[default]
    List,
    /// A few messages of each category.
    Categories,
    /// By who sent it.
    Senders,
    /// By the domain that sent it.
    Domains,
}

/// A group of the mail sidebar the person can fold away.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SidebarGroup {
    SplitInbox,
    Mailboxes,
    /// The accounts' own folders.
    Folders,
    Tags,
    SmartFolders,
    Workspaces,
}

/// How much of the calendar shows at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum CalendarPeriod {
    Day,
    Week,
    #[default]
    Month,
    Year,
    Agenda,
}

/// How the calendar shows, as the person last left it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct CalendarLook {
    pub(crate) period: CalendarPeriod,
    /// Saturday and Sunday have columns in the week and the month.
    pub(crate) weekends: bool,
    /// The weeks of the month and the week shown say their number.
    pub(crate) week_numbers: bool,
}

impl Default for CalendarLook {
    fn default() -> Self {
        Self {
            period: CalendarPeriod::default(),
            weekends: true,
            week_numbers: false,
        }
    }
}

/// Which way a message's HTML shows on the dark theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum MailShade {
    /// As sent, on light paper.
    Light,
    /// Its colors fitted to the theme.
    Dark,
}

/// Whether messages are fitted to the dark theme on their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum MailColors {
    #[default]
    Adapt,
    Sent,
}

/// The senders whose shade is remembered; the longest unchanged go first.
const MOST_SENDER_SHADES: usize = 500;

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
    /// Whether the person picked `mail_notification`. Versions without the
    /// Windows panel saved the default there with any other change.
    mail_notification_chosen: bool,
    alert_rules: AlertRules,
    close_action: CloseAction,
    archive_folders: BTreeMap<AccountId, MailboxId>,
    account_colors: BTreeMap<AccountId, KeywordHue>,
    site_icons: SiteIcons,
    swipes: Swipes,
    inbox_layout: InboxLayout,
    pinned_folded: bool,
    folded_groups: BTreeSet<SidebarGroup>,
    calendar: CalendarLook,
    workflows: Vec<Workflow>,
    mail_colors: MailColors,
    sender_shades: Vec<(String, MailShade)>,
    auto_update: AutoUpdate,
    usage_report: UsageReport,
}

impl Saved {
    /// What is saved as `os` takes it: Windows announces new mail through
    /// system notifications until the person picks the panel.
    fn for_platform(mut self, os: Os) -> Self {
        if os == Os::Windows && !self.mail_notification_chosen {
            self.mail_notification = MailNotificationMode::System;
        }
        self
    }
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
    reduced_transparency: Signal<bool>,
    translation: Signal<TranslationPreferences>,
    mail_notification: Signal<MailNotificationMode>,
    mail_notification_chosen: Signal<bool>,
    alert_rules: Signal<AlertRules>,
    close_action: Signal<CloseAction>,
    archive_folders: Signal<BTreeMap<AccountId, MailboxId>>,
    account_colors: Signal<BTreeMap<AccountId, KeywordHue>>,
    site_icons: Signal<SiteIcons>,
    swipes: Signal<Swipes>,
    inbox_layout: Signal<InboxLayout>,
    pinned_folded: Signal<bool>,
    folded_groups: Signal<BTreeSet<SidebarGroup>>,
    calendar: Signal<CalendarLook>,
    workflows: Signal<Vec<Workflow>>,
    mail_colors: Signal<MailColors>,
    /// By address in lower case, the last changed at the end.
    sender_shades: Signal<Vec<(String, MailShade)>>,
    auto_update: Signal<AutoUpdate>,
    usage_report: Signal<UsageReport>,
    notifications: Option<super::Notifications>,
    save_failed: Stored<bool>,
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
            .unwrap_or_default()
            .for_platform(os());
        Self {
            theme_mode: signal(saved.theme_mode),
            palette: signal(saved.palette),
            language: signal(saved.language),
            glass: signal(saved.glass.for_platform(os())),
            reduced_transparency: system_transparency(),
            translation: signal(saved.translation),
            mail_notification: signal(saved.mail_notification),
            mail_notification_chosen: signal(saved.mail_notification_chosen),
            alert_rules: signal(saved.alert_rules.checked()),
            close_action: signal(saved.close_action),
            archive_folders: signal(saved.archive_folders),
            account_colors: signal(saved.account_colors),
            site_icons: signal(saved.site_icons),
            swipes: signal(saved.swipes),
            inbox_layout: signal(saved.inbox_layout),
            pinned_folded: signal(saved.pinned_folded),
            folded_groups: signal(saved.folded_groups),
            calendar: signal(saved.calendar),
            workflows: signal(saved.workflows),
            mail_colors: signal(saved.mail_colors),
            sender_shades: signal(saved.sender_shades),
            auto_update: signal(saved.auto_update),
            usage_report: signal(saved.usage_report),
            notifications: super::try_use_store().map(super::Store::notifications),
            save_failed: stored(false),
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

    pub(crate) fn reduced_transparency(self) -> bool {
        self.reduced_transparency.get()
    }

    pub(crate) fn translation(self) -> TranslationPreferences {
        self.translation.get()
    }

    /// How new mail is announced here: without an alert panel, by the
    /// system.
    pub(crate) fn mail_notification(self) -> MailNotificationMode {
        if super::alert_panel_supported() {
            self.mail_notification.get()
        } else {
            MailNotificationMode::System
        }
    }

    /// Which new mail alerts, when, and what the alert shows.
    pub(crate) fn alert_rules(self) -> AlertRules {
        self.alert_rules.get()
    }

    pub(crate) fn set_alert_rules(self, rules: AlertRules) {
        self.change(self.alert_rules, rules);
    }

    pub(crate) fn close_action(self) -> CloseAction {
        self.close_action.get()
    }

    pub(crate) fn swipes(self) -> Swipes {
        self.swipes.get()
    }

    pub(crate) fn set_swipes(self, swipes: Swipes) {
        self.change(self.swipes, swipes);
    }

    pub(crate) fn inbox_layout(self) -> InboxLayout {
        self.inbox_layout.get()
    }

    pub(crate) fn set_inbox_layout(self, layout: InboxLayout) {
        self.change(self.inbox_layout, layout);
    }

    pub(crate) fn workflows(self) -> Vec<Workflow> {
        self.workflows.get()
    }

    pub(crate) fn set_workflows(self, workflows: Vec<Workflow>) {
        self.change(self.workflows, workflows);
    }

    pub(crate) fn calendar(self) -> CalendarLook {
        self.calendar.get()
    }

    pub(crate) fn set_calendar(self, look: CalendarLook) {
        self.change(self.calendar, look);
    }

    /// Whether messages are fitted to the dark theme on their own.
    pub(crate) fn adapts_mail(self) -> bool {
        self.mail_colors.get() == MailColors::Adapt
    }

    pub(crate) fn set_adapts_mail(self, adapts: bool) {
        let value = if adapts {
            MailColors::Adapt
        } else {
            MailColors::Sent
        };
        self.change(self.mail_colors, value);
    }

    /// The shade the person keeps the messages of `address` in.
    pub(crate) fn sender_shade(self, address: &str) -> Option<MailShade> {
        self.sender_shades.with(|shades| {
            shades
                .iter()
                .find(|(sender, _)| sender.eq_ignore_ascii_case(address))
                .map(|(_, shade)| *shade)
        })
    }

    pub(crate) fn set_sender_shade(self, address: &str, shade: Option<MailShade>) {
        self.sender_shades.update(|shades| {
            shades.retain(|(sender, _)| !sender.eq_ignore_ascii_case(address));
            if let Some(shade) = shade {
                shades.push((address.to_ascii_lowercase(), shade));
                let extra = shades.len().saturating_sub(MOST_SENDER_SHADES);
                shades.drain(..extra);
            }
        });
        self.save();
    }

    /// Whether the pinned messages over a list are folded away.
    pub(crate) fn pinned_folded(self) -> bool {
        self.pinned_folded.get()
    }

    pub(crate) fn set_pinned_folded(self, folded: bool) {
        self.change(self.pinned_folded, folded);
    }

    /// Whether a group of the mail sidebar is folded away.
    pub(crate) fn group_folded(self, group: SidebarGroup) -> bool {
        self.folded_groups.with(|folded| folded.contains(&group))
    }

    pub(crate) fn toggle_group(self, group: SidebarGroup) {
        self.folded_groups.update(|folded| {
            if !folded.remove(&group) {
                folded.insert(group);
            }
        });
        self.save();
    }

    /// Whether senders' website icons are fetched and shown.
    pub(crate) fn site_icons(self) -> bool {
        self.site_icons.get() == SiteIcons::Fetch
    }

    pub(crate) fn set_site_icons(self, fetch: bool) {
        let value = if fetch {
            SiteIcons::Fetch
        } else {
            SiteIcons::Off
        };
        self.change(self.site_icons, value);
    }

    /// Whether newer versions are fetched and installed without asking.
    pub(crate) fn auto_update(self) -> bool {
        self.auto_update.get() == AutoUpdate::On
    }

    pub(super) fn set_auto_update(self, on: bool) {
        let value = if on { AutoUpdate::On } else { AutoUpdate::Off };
        self.change(self.auto_update, value);
    }

    /// Whether the anonymous usage report is sent.
    pub(crate) fn usage_report(self) -> bool {
        self.usage_report.get() == UsageReport::On
    }

    pub(super) fn set_usage_report(self, on: bool) {
        let value = if on {
            UsageReport::On
        } else {
            UsageReport::Off
        };
        self.change(self.usage_report, value);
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

    pub(crate) fn set_blur_strength(self, strength: u8) {
        self.change(
            self.glass,
            Glass {
                blur_strength: strength.min(100),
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

    pub(crate) fn show_translation_button(self) -> bool {
        self.translation.with(|prefs| prefs.show_button)
    }

    pub(crate) fn set_show_translation_button(self, show_button: bool) {
        self.change(
            self.translation,
            TranslationPreferences {
                show_button,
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
        self.mail_notification_chosen.set(true);
        self.change(self.mail_notification, mode);
    }

    pub(crate) fn archive_folder(self, account: AccountId) -> Option<MailboxId> {
        self.archive_folders
            .with(|folders| folders.get(&account).copied())
    }

    pub(crate) fn is_archive_folder(self, folder: &fluxmail_proto::Mailbox) -> bool {
        folder.role == fluxmail_proto::MailboxRole::Archive
            || (self.archive_folder(folder.account) == Some(folder.id)
                && super::folders::archive_candidate(folder))
    }

    pub(crate) fn set_archive_folder(self, account: AccountId, folder: Option<MailboxId>) {
        self.archive_folders.update(|folders| {
            if let Some(id) = folder {
                folders.insert(account, id);
            } else {
                folders.remove(&account);
            }
        });
        self.save();
    }

    /// The color the person marked an account with on this device. An aid
    /// beside the account's name, never the only thing that tells it apart.
    pub(crate) fn account_color(self, account: AccountId) -> Option<KeywordHue> {
        self.account_colors
            .with(|colors| colors.get(&account).copied())
    }

    /// Marks `account` with `color`; `None` clears it, as does removing the
    /// account.
    pub(crate) fn set_account_color(self, account: AccountId, color: Option<KeywordHue>) {
        let current = self
            .account_colors
            .with_untracked(|colors| colors.get(&account).copied());
        if current == color {
            return;
        }
        self.account_colors.update(|colors| {
            if let Some(hue) = color {
                colors.insert(account, hue);
            } else {
                colors.remove(&account);
            }
        });
        self.save();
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
            mail_notification_chosen: self.mail_notification_chosen.get_untracked(),
            alert_rules: self.alert_rules.get_untracked(),
            close_action: self.close_action.get_untracked(),
            archive_folders: self.archive_folders.get_untracked(),
            account_colors: self.account_colors.get_untracked(),
            site_icons: self.site_icons.get_untracked(),
            swipes: self.swipes.get_untracked(),
            inbox_layout: self.inbox_layout.get_untracked(),
            pinned_folded: self.pinned_folded.get_untracked(),
            folded_groups: self.folded_groups.get_untracked(),
            calendar: self.calendar.get_untracked(),
            workflows: self.workflows.get_untracked(),
            mail_colors: self.mail_colors.get_untracked(),
            sender_shades: self.sender_shades.get_untracked(),
            auto_update: self.auto_update.get_untracked(),
            usage_report: self.usage_report.get_untracked(),
        };
        let result = serde_json::to_string(&saved)
            .map_err(|error| error.to_string())
            .and_then(|json| Storage::set_item(KEY, json).map_err(|error| format!("{error:?}")));
        // A slider can emit dozens of changes during one storage failure.
        // Each write saves all settings, so the next success ends the failure.
        let already_reported = self.save_failed.replace(result.is_err());
        if let Err(error) = result
            && !already_reported
        {
            log::warn!("preferences: not saved: {error}");
            if let Some(notifications) = self.notifications {
                notifications.answer(
                    "notifications.preferences",
                    None,
                    super::Message::Label("notifications.preferences.detail"),
                );
            }
        }
    }
}

/// NSH exposes Reduce Motion but not Reduce Transparency. Keep the latter
/// out of saved preferences so turning it off restores the user's glass.
fn system_transparency() -> Signal<bool> {
    #[cfg(target_os = "macos")]
    if os() == Os::MacOs && nsh_core::element::os_version().0 != 0 {
        let workspace = objc2_app_kit::NSWorkspace::sharedWorkspace();
        let reduced = signal(workspace.accessibilityDisplayShouldReduceTransparency());
        // The interval belongs to the preferences owner, never to a settings tab.
        set_interval(std::time::Duration::from_secs(1), move || {
            if lifecycle() != nsh_core::platform::Lifecycle::Background {
                let next = workspace.accessibilityDisplayShouldReduceTransparency();
                if reduced.get_untracked() != next {
                    reduced.set(next);
                }
            }
        });
        return reduced;
    }
    signal(false)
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
    fn windows_takes_only_a_picked_notification_mode() {
        let mode = |json: &str, os| {
            serde_json::from_str::<Saved>(json)
                .unwrap()
                .for_platform(os)
                .mail_notification
        };
        // Saved by a version that offered no choice on Windows.
        let unpicked = r#"{"mailNotification":"dynamicIsland"}"#;
        assert_eq!(mode(unpicked, Os::Windows), MailNotificationMode::System);
        assert_eq!(mode("{}", Os::Windows), MailNotificationMode::System);
        assert_eq!(
            mode(unpicked, Os::MacOs),
            MailNotificationMode::DynamicIsland
        );
        let picked = r#"{"mailNotification":"dynamicIsland","mailNotificationChosen":true}"#;
        assert_eq!(
            mode(picked, Os::Windows),
            MailNotificationMode::DynamicIsland
        );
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

    #[component]
    fn TransparencyFixture() -> impl IntoElement {
        use crate::ui::appearance;

        let prefs = Preferences::load();
        provide_context(prefs);
        appearance::apply(prefs);
        on_key("mod+r", move |_| {
            prefs.reduced_transparency.update(|v| *v = !*v)
        });
        nsh_core::element::desktop::window()
            .id("main")
            .attributes(appearance::window_attributes(prefs))
            .content(move || {
                view()
                    .flex_1()
                    .child(appearance::window_glass(prefs))
                    .child(crate::pages::appearance_settings_surface())
            })
    }

    #[test]
    fn reduce_transparency_temporarily_overrides_custom_glass() {
        use nsh_engine::{EngineConfig, Root};
        use nsh_testing::Headless;

        let dir = tempfile::tempdir().unwrap();
        let mut config =
            EngineConfig::new(crate::configure_root(Root::of::<TransparencyFixture>()));
        config.data_dir = Some(dir.path().to_owned());
        config.environment.os = Os::MacOs;
        config.environment.idiom = nsh_core::platform::Idiom::Desktop;
        config.viewport = Size::new(px(900.0), px(900.0));
        let mut app = Headless::start(config).unwrap();
        let custom = "role:radio[Custom]";
        let slider = "role:adjustable[Blur strength]";
        app.wait_for(custom).unwrap();
        app.press(custom).unwrap();
        app.press_key("mod+r").unwrap();
        assert_eq!(app.screen().count("id:window-glass").unwrap(), 0);
        assert!(!app.screen().enabled(slider).unwrap());
        app.press_key("mod+r").unwrap();
        assert!(app.screen().selected(custom).unwrap());
        assert!(app.screen().enabled(slider).unwrap());
        assert_eq!(app.screen().count("id:window-glass").unwrap(), 1);
    }

    #[test]
    fn legacy_mac_blur_keeps_zero_and_the_strength_order() {
        for (old, strength) in [("none", 0), ("soft", 50), ("strong", 100)] {
            let saved: Glass = serde_json::from_value(serde_json::json!({"blur": old})).unwrap();
            let glass = saved.for_platform(Os::MacOs);
            assert_eq!(glass.blur, Blur::Custom);
            assert_eq!(glass.blur_strength, strength);
            assert_eq!(saved.for_platform(Os::Windows).blur, saved.blur);
        }
        let saved: Glass = serde_json::from_str(r#"{"blur":"custom","blurStrength":255}"#).unwrap();
        assert_eq!(saved.for_platform(Os::MacOs).blur_strength, 100);
    }

    #[test]
    fn a_saved_opacity_outside_the_range_is_held_to_it() {
        let glass: Glass = serde_json::from_str(r#"{"opacity":3}"#).unwrap();
        assert_eq!(glass.clamped().opacity, Glass::MIN_OPACITY);
        let glass: Glass = serde_json::from_str(r#"{"opacity":255}"#).unwrap();
        assert_eq!(glass.clamped().opacity, Glass::MAX_OPACITY);
    }
}
