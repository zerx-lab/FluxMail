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
        .child(
            ui::form()
                .row(provider(prefs, extensions))
                .row(target_language(prefs))
                .row(ui::switch_row(
                    "translation.show_button",
                    Some("translation.show_button_hint"),
                    move || prefs.show_translation_button(),
                    move |show| prefs.set_show_translation_button(show),
                )),
        )
        .child(extensions.render_slot(SlotId::SettingsTranslationAfter))
}

fn provider(prefs: Preferences, extensions: Extensions) -> impl IntoElement {
    let builtin_id = ExtensionId::new(BUILTIN_GOOGLE_FREE_PROVIDER);
    let selected = computed(move || ExtensionId::new(prefs.translation().provider));
    let registered = move || extensions.translator(&selected.get().as_str()).is_some();
    let missing = computed(move || selected.get() != builtin_id && !registered());
    ui::setting(tr("translation.provider.title"))
        .hint(move || {
            if missing.get() {
                nsh_core::t!("translation.provider.missing")
            } else if selected.get() == builtin_id && !registered() {
                nsh_core::t!("translation.provider.hint")
            } else {
                String::new()
            }
        })
        .field(dynamic(move || {
            let dynamic_providers = extensions.translators();
            let mut options = Vec::with_capacity(dynamic_providers.len() + 2);
            if !dynamic_providers.iter().any(|p| p.id == builtin_id) {
                options.push(option_label(
                    builtin_id,
                    UiLabel::Key("translation.provider.google_free"),
                ));
            }
            for ext in dynamic_providers {
                options.push(option_label(ext.id, ext.label));
            }
            // The chosen one stays chosen, so nothing goes to another service
            // before the person picks it.
            if missing.get() {
                let id = selected.get();
                options.push(option_label(
                    id,
                    UiLabel::from(nsh_core::t!(
                        "translation.provider.missing_option",
                        id = id.as_str()
                    )),
                ));
            }
            ui::select(
                "translation.provider.title",
                options,
                move || selected.get(),
                move |provider| prefs.set_translation_provider(provider.as_str().to_string()),
            )
        }))
}

fn target_language(prefs: Preferences) -> impl IntoElement {
    let options = TranslationTarget::ALL
        .into_iter()
        .map(|lang| option(lang, lang.label_key()))
        .collect();
    ui::setting(tr("translation.target.title"))
        .hint(tr("translation.target.hint"))
        .field(ui::select(
            "translation.target.title",
            options,
            move || prefs.translation().target,
            move |selected| prefs.set_translation_target(selected),
        ))
}
