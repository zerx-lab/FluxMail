//! The settings' appearance tab: theme, accent color, language and window
//! glass. Every change applies at once and is saved on this device.

use nsh_core::{element::os, platform::Os, prelude::*};

use crate::{
    extensions::{SlotId, SurfaceId, ensure_extensions},
    i18n::tr,
    store::{Blur, Glass, Language, Palette, Preferences, ThemeMode, use_preferences},
    ui::{
        self,
        appearance::{Ground, glass_available, ground},
        option,
        theme::app_theme,
    },
};

/// Standalone hot-swappable appearance settings surface.
pub(crate) fn appearance_settings_surface() -> impl IntoElement {
    ensure_extensions().render_surface(SurfaceId::SETTINGS_APPEARANCE, appearance_settings_view)
}

/// The tab's body.
fn appearance_settings_view() -> impl IntoElement {
    let prefs = use_preferences();
    let extensions = ensure_extensions();
    view()
        .gap_6()
        .child(
            ui::form()
                .row(theme_mode(prefs))
                .row(palette(prefs))
                .row(language(prefs))
                .row(ui::switch_row(
                    "appearance.mail_colors",
                    Some("appearance.mail_colors_hint"),
                    move || prefs.adapts_mail(),
                    move |adapts| prefs.set_adapts_mail(adapts),
                ))
                .row(ui::switch_row(
                    "appearance.site_icons",
                    Some("appearance.site_icons_hint"),
                    move || prefs.site_icons(),
                    move |fetch| prefs.set_site_icons(fetch),
                )),
        )
        .child(ui::form_section(
            tr("appearance.window.title"),
            window(prefs),
        ))
        .child(extensions.render_slot(SlotId::SettingsAppearanceAfter))
}

fn theme_mode(prefs: Preferences) -> impl IntoElement {
    let row = ui::setting(tr("appearance.theme.title")).control(ui::theme_picker(
        "appearance.theme.title",
        move || prefs.theme_mode(),
        move |mode: ThemeMode| prefs.set_theme_mode(mode),
    ));
    if is_desktop() { row } else { row.stacked() }
}

/// A palette's name (a key).
fn palette_label(palette: Palette) -> &'static str {
    match palette {
        Palette::Neutral => "appearance.palette.neutral",
        Palette::Blue => "appearance.palette.blue",
        Palette::Violet => "appearance.palette.violet",
        Palette::Emerald => "appearance.palette.emerald",
    }
}

fn palette(prefs: Preferences) -> impl IntoElement {
    let palettes = [
        Palette::Neutral,
        Palette::Blue,
        Palette::Violet,
        Palette::Emerald,
    ];
    ui::setting(tr("appearance.palette.title"))
        .hint(move || nsh_core::t!(palette_label(prefs.palette())))
        .control(ui::swatches(
            "appearance.palette.title",
            // Each shows its own accent, from its theme file.
            palettes.map(|palette| (palette, app_theme(palette).primary, palette_label(palette))),
            move || prefs.palette(),
            || false,
            move |palette| prefs.set_palette(palette),
        ))
}

fn language(prefs: Preferences) -> impl IntoElement {
    ui::choice(
        "appearance.language.title",
        vec![
            option(Language::System, "appearance.language.system"),
            option(Language::English, "appearance.language.english"),
            option(Language::SimplifiedChinese, "appearance.language.chinese"),
        ],
        move || prefs.language(),
        move |language| prefs.set_language(language),
    )
    .stacked()
    .row()
}

/// The glass, with the controls this platform's has; a note why not where
/// the system draws none.
fn window(prefs: Preferences) -> ui::Form {
    if !glass_available() {
        return ui::form().row(ui::note(tr("appearance.glass.unavailable")));
    }
    let ground = ground();
    let off = move || !prefs.glass().enabled || prefs.reduced_transparency();
    let form = ui::form()
        .row(ui::switch_row(
            "appearance.glass.enabled",
            Some(match ground {
                Ground::SeeThrough => "appearance.glass.hint",
                Ground::Lit => "appearance.glass.hint_lit",
                Ground::Paper => "appearance.glass.hint_paper",
            }),
            move || prefs.glass().enabled,
            move |enabled| prefs.set_glass_enabled(enabled),
        ))
        .row_when(
            move || prefs.reduced_transparency(),
            || ui::note(tr("appearance.glass.reduced")),
        );
    if ground == Ground::Paper {
        return form;
    }
    let form = form.row(
        ui::slider_row(
            "appearance.glass.opacity",
            (
                f64::from(Glass::MIN_OPACITY),
                f64::from(Glass::MAX_OPACITY),
                f64::from(Glass::OPACITY_STEP),
            ),
            move || f64::from(prefs.glass().opacity),
            move || nsh_core::t!("format.percent", value = prefs.glass().opacity),
            move |value| prefs.set_glass_opacity(percent(value)),
        )
        .disabled(off),
    );
    if ground == Ground::SeeThrough {
        blur(prefs, off, form)
    } else {
        form
    }
}

/// How the desktop behind a see-through window is blurred.
fn blur(prefs: Preferences, off: impl Fn() -> bool + Copy + 'static, form: ui::Form) -> ui::Form {
    let modes = if os() == Os::MacOs {
        vec![
            option(Blur::System, "appearance.mode.system"),
            option(Blur::Custom, "appearance.glass.blur.custom"),
        ]
    } else {
        vec![
            option(Blur::None, "appearance.glass.blur.none"),
            option(Blur::Soft, "appearance.glass.blur.soft"),
            option(Blur::Strong, "appearance.glass.blur.strong"),
            option(Blur::Custom, "appearance.glass.blur.custom"),
        ]
    };
    form.row(
        ui::choice(
            "appearance.glass.blur",
            modes,
            move || prefs.glass().blur,
            move |blur| prefs.set_glass_blur(blur),
        )
        .disabled(off)
        .row(),
    )
    .row(
        ui::slider_row(
            "appearance.glass.strength",
            (0.0, 100.0, 1.0),
            move || f64::from(prefs.glass().blur_strength),
            move || nsh_core::t!("format.percent", value = prefs.glass().blur_strength),
            move |value| prefs.set_blur_strength(percent(value)),
        )
        .disabled(move || off() || prefs.glass().blur != Blur::Custom),
    )
}

/// A slider's value as a whole percent.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is rounded and held to 0..=100 first"
)]
fn percent(value: f64) -> u8 {
    value.round().clamp(0.0, 100.0) as u8
}
