//! The settings' translation tab: provider choice and default target language.
//! Saved on this device alongside appearance preferences.
//!
//! Built-in `"google_free"` is always available, and `.nshpkg` / runtime
//! extensions can register additional providers (or override `"google_free"`)
//! through [`Extensions::register_translator`].

use nsh_core::prelude::*;

use crate::{
    extensions::{
        BUILTIN_GOOGLE_FREE_PROVIDER, ExtensionId, Extensions, SlotId, SurfaceId, ensure_extensions,
    },
    i18n::tr,
    store::{Preferences, TranslationTarget, use_preferences},
    ui::{self, UiLabel, option, option_label},
};

/// Standalone hot-swappable translation settings surface.
pub(crate) fn translation_settings_surface() -> impl IntoElement {
    ensure_extensions().render_surface(SurfaceId::SETTINGS_TRANSLATION, translation_settings_view)
}

fn translation_settings_view() -> impl IntoElement {
    let prefs = use_preferences();
    let extensions = ensure_extensions();
    view()
        .gap_6()
        .child(ui::section(
            tr("translation.provider.title"),
            provider(prefs, extensions),
        ))
        .child(ui::section(
            tr("translation.target.title"),
            target_language(prefs),
        ))
        .child(ui::panel(ui::switch_row(
            "translation.show_button",
            Some("translation.show_button_hint"),
            move || prefs.show_translation_button(),
            move |show| prefs.set_show_translation_button(show),
        )))
        .child(extensions.render_slot(SlotId::SettingsTranslationAfter))
}

fn provider(prefs: Preferences, extensions: Extensions) -> impl IntoElement {
    let builtin_id = ExtensionId::new(BUILTIN_GOOGLE_FREE_PROVIDER);
    view()
        .gap_3()
        .child(dynamic(move || {
            let dynamic_providers = extensions.translators();
            let mut options = Vec::with_capacity(dynamic_providers.len() + 1);
            let builtin_overridden = dynamic_providers.iter().any(|p| p.id == builtin_id);
            if !builtin_overridden {
                options.push(option_label(
                    builtin_id,
                    UiLabel::Key("translation.provider.google_free"),
                ));
            }
            for ext in dynamic_providers {
                options.push(option_label(ext.id, ext.label));
            }
            ui::choice(
                "translation.provider.title",
                options,
                move || ExtensionId::new(prefs.translation().provider.as_str()),
                move |selected| prefs.set_translation_provider(selected.as_str().to_string()),
            )
            .stacked()
        }))
        .child(ui::note(tr("translation.provider.hint")))
}

fn target_language(prefs: Preferences) -> impl IntoElement {
    let options = TranslationTarget::ALL
        .into_iter()
        .map(|lang| option(lang, lang.label_key()))
        .collect();
    view()
        .gap_3()
        .child(
            ui::choice(
                "translation.target.title",
                options,
                move || prefs.translation().target,
                move |selected| prefs.set_translation_target(selected),
            )
            .stacked(),
        )
        .child(ui::note(tr("translation.target.hint")))
}
