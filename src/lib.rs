//! The app's modular UI layer: root shell [`App`], standalone composable UI
//! modules, hot-swappable [`extensions`] registry, and typed `fluxmail/native`
//! TSX/package bridge ([`bridge`]).
//!
//! Layers, from the engine up: [`backend`] (the protocol a mail engine speaks,
//! however it is reached), [`store`] (the only owner of shared state, as
//! signals: mail and preferences), [`extensions`] (decoupled slots, surface
//! overrides, dynamic workspaces, settings sections, and commands), [`ui`]
//! (tokens, theme, chrome and styled controls), [`pages`] (independent
//! context-driven feature modules), and [`bridge`] (`#[native_module]` exports).

mod app_menu;
mod attachment_actions;
mod attachment_preview;
mod attachment_search;
mod attachment_security;
mod attachment_transfer;
mod backend;
pub mod bridge;
#[cfg(not(target_arch = "wasm32"))]
mod cloud;
mod commands;
mod csv;
pub mod extensions;
mod i18n;
mod mail_colors;
mod mail_html_translate;
mod mail_security;
mod nav;
mod pages;
mod picked_file;
mod private_files;
mod recipient;
mod store;
mod ui;
#[cfg(not(target_arch = "wasm32"))]
mod updates;

use nsh_base::theme;
use nsh_core::element::{
    Root,
    desktop::{current_window, window as app_window},
};
use nsh_core::prelude::*;

pub use crate::{
    bridge::{
        AccountsSettingsModule, AddAccountDialogModule, AppProvider, AppProviderProps,
        AppearanceSettingsModule, AttachmentSecurityInspectorExt,
        AttachmentSecurityInspectorExtEvent, AttachmentSecurityInspectorExtProps,
        AttachmentsModule, CommandExt, CommandExtEvent, CommandExtProps, ComposeModule,
        ComposeModuleEvent, ComposeModuleProps, ContactsModule, ExtensionHost, ExtensionSlot,
        ExtensionSlotProps, FluxMailNav, FluxMailPrefs, FluxMailStore, GeneralSettingsModule,
        MailListModule, MailModule, MailReaderModule, MailSidebarModule,
        NotificationsSettingsModule, SettingsModule, SettingsSectionExt, SettingsSectionExtProps,
        SurfaceOverride, SurfaceOverrideProps, TaskBellModule, TranslationSettingsModule,
        TranslatorProviderExt, TranslatorProviderExtEvent, TranslatorProviderExtProps,
        WelcomeModule, WorkbenchModule, WorkspacePlace, WorkspacePlaceProps,
        accounts_settings_module, add_account_dialog_module, app_provider,
        appearance_settings_module, attachment_security_inspector_ext, attachments_module,
        command_ext, compose_module, contacts_module, extension_slot, general_settings_module,
        mail_list_module, mail_module, mail_reader_module, mail_sidebar_module,
        notifications_settings_module, settings_module, settings_section_ext, surface_override,
        task_bell_module, translation_settings_module, translator_provider_ext, welcome_module,
        workbench_module, workspace_place,
    },
    extensions::{
        ActivityPlacement, AttachmentInspectionFuture, AttachmentInspectionInput,
        AttachmentSecurityInspectorRegistration, AttachmentViewerContext,
        AttachmentViewerRegistration, BUILTIN_GOOGLE_FREE_PROVIDER, CommandRegistration,
        ComposeContext, ExtensionId, ExtensionToken, Extensions, MailboxContext, MessageContext,
        SettingsSectionRegistration, SlotContext, SlotId, SurfaceId, TranslationFuture,
        TranslationOutcome, TranslationPayload, TranslatorRegistration, WorkspaceRegistration,
        use_extensions,
    },
    ui::{Icon, UiLabel},
};
use crate::{
    nav::Nav,
    store::{Load, MailAlerts, Preferences, Residency},
};

/// The app's modular UI set (`nsh.json` `"rust"`): every standalone surface
/// module, declarative hot-swap component, and protocol host module that TSX
/// entries and `.nshpkg` dynamic bundles may import from `fluxmail/native`.
#[native_module("fluxmail/native")]
fn native(registry: &mut Registry) {
    registry.assets(assets!());
    registry
        .register::<App>()
        .register::<AppProvider>()
        .register::<WorkbenchModule>()
        .register::<WelcomeModule>()
        .register::<MailModule>()
        .register::<MailSidebarModule>()
        .register::<MailListModule>()
        .register::<MailReaderModule>()
        .register::<ContactsModule>()
        .register::<AttachmentsModule>()
        .register::<SettingsModule>()
        .register::<AccountsSettingsModule>()
        .register::<GeneralSettingsModule>()
        .register::<AppearanceSettingsModule>()
        .register::<NotificationsSettingsModule>()
        .register::<TranslationSettingsModule>()
        .register::<ComposeModule>()
        .register::<TaskBellModule>()
        .register::<AddAccountDialogModule>()
        .register::<ExtensionSlot>()
        .register::<SurfaceOverride>()
        .register::<WorkspacePlace>()
        .register::<SettingsSectionExt>()
        .register::<CommandExt>()
        .register::<TranslatorProviderExt>()
        .register::<AttachmentSecurityInspectorExt>()
        .module::<FluxMailStore>()
        .module::<FluxMailNav>()
        .module::<FluxMailPrefs>()
        .module::<ExtensionHost>();
}

/// The root as this crate mounts it (`cargo run`, `nsh run`): [`App`]
/// with the theme and translations `nsh run`'s generated root compiles in
/// from `nsh.json` `"theme"` and `locales/`.
pub fn root() -> Root {
    configure_root(Root::of::<App>())
}

/// The root for integration tests (`tests/*.rs`): identical to [`root`],
/// except secrets stay in an in-memory store instead of the system keychain.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn test_root() -> Root {
    configure_root(Root::of::<TestApp>())
}

/// Integration test root with pre-configured [`Extensions`] hook.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn test_root_with_extensions(setup: impl FnOnce(Extensions) + Send + 'static) -> Root {
    let setup_id = NEXT_TEST_SETUP_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    PENDING_TEST_EXT_SETUPS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(setup_id, Box::new(setup));
    configure_root(Root::new::<TestAppWithExtensions>(move || {
        TestAppWithExtensionsProps {
            setup_id: Prop::from(setup_id),
        }
    }))
}

macro_rules! capabilities {
    ($more_hosts:literal) => {
        concat!(
            r#"{"application":true,"clipboard":true,"audio":true,"fs":{"read":["${cacheDir}/preview"]},"notifications":true,"picker":true,"openUrl":{"schemes":["https","http","tel"]},"network":{"hosts":["cnb.cool","*.cnb.cool","*.fluxmail.cn""#,
            $more_hosts,
            r#"]},"webview":{"hosts":[]},"windows":{"max":3,"overlay":true}}"#
        )
    };
}

/// Capabilities declared by FluxMail (kept in sync with `nsh.json`). A
/// development build also reaches the FluxMail service on this machine.
#[cfg(debug_assertions)]
pub const CAPABILITIES_JSON: &str = capabilities!(r#","127.0.0.1""#);
/// Capabilities declared by FluxMail (kept in sync with `nsh.json`).
#[cfg(not(debug_assertions))]
pub const CAPABILITIES_JSON: &str = capabilities!("");

/// Configures any custom [`Root`] with FluxMail's theme tokens, translations,
/// capabilities, and main window defaults.
pub fn configure_root(root: Root) -> Root {
    root.tokens(ui::theme::app_theme(store::Palette::default()).into_tokens())
        .translations(i18n::translations())
        .capabilities_json(CAPABILITIES_JSON)
        .main_window(ui::appearance::main_window_options())
}
/// What the main window shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Surface {
    /// The store is on its way to its backend, or failed to reach it.
    Status,
    /// Ready, on the desktops: the workbench, whose mail tab is the
    /// welcome until there is an account.
    Workbench,
    /// Ready, with no account yet (phones and tablets).
    Welcome,
    /// Ready, with accounts: the mail's columns (phones and tablets).
    Mail,
}

/// Props for [`App`].
#[derive(Debug, Clone, PartialEq, Props)]
pub struct AppProps {
    /// Uses an ephemeral in-memory secret store instead of the OS keychain
    /// (useful for isolated TSX tests and previews).
    #[prop(default = false)]
    pub ephemeral: Prop<bool>,
    /// Optional declarative UI extensions (`<ExtensionSlot>`,
    /// `<SurfaceOverride>`, `<WorkspacePlace>`, `<SettingsSectionExt>`,
    /// `<CommandExt>`) mounted inside the app's reactive context.
    pub children: Prop<Children>,
}

/// The application's root component: opens the backend, loads preferences,
/// creates the navigation and [`Extensions`] registries, and mounts the
/// adaptive shell alongside any declarative extension children.
#[component]
pub fn App(props: AppProps) -> impl IntoElement {
    #[cfg(not(target_arch = "wasm32"))]
    let open = if props.ephemeral.get_untracked() {
        // A test or a preview is nobody's install and has no account.
        backend::open_ephemeral
    } else {
        if let Some(url) = store::CLOUD_URL {
            let source: std::rc::Rc<dyn store::CloudSource> =
                std::rc::Rc::new(cloud::Hosted::new(url));
            provide_context(source);
        }
        backend::open_default
    };
    #[cfg(target_arch = "wasm32")]
    let open = { backend::open_default };
    app_shell(open, Some(props.children.get_untracked()), None)
}

#[cfg(not(target_arch = "wasm32"))]
#[component]
fn TestApp() -> impl IntoElement {
    app_shell(backend::open_ephemeral, None, None)
}

#[cfg(not(target_arch = "wasm32"))]
type PendingExtensionSetup = Box<dyn FnOnce(Extensions) + Send>;

#[cfg(not(target_arch = "wasm32"))]
static NEXT_TEST_SETUP_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[cfg(not(target_arch = "wasm32"))]
static PENDING_TEST_EXT_SETUPS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<u64, PendingExtensionSetup>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, PartialEq, Props)]
struct TestAppWithExtensionsProps {
    setup_id: Prop<u64>,
}

#[cfg(not(target_arch = "wasm32"))]
#[component]
fn TestAppWithExtensions(props: TestAppWithExtensionsProps) -> impl IntoElement {
    let setup_id = props.setup_id.get_untracked();
    let setup = PENDING_TEST_EXT_SETUPS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(&setup_id);
    app_shell(backend::open_ephemeral, None, setup)
}

fn app_shell(
    open: fn() -> backend::BoxFuture<Result<backend::SharedBackend, fluxmail_proto::Failure>>,
    extension_children: Option<Children>,
    setup_extensions: Option<Box<dyn FnOnce(Extensions) + Send>>,
) -> impl IntoElement {
    let store = store::Store::start(open);
    provide_context(store);
    let prefs = Preferences::load();
    provide_context(prefs);
    ui::appearance::apply(prefs);
    ui::provide_today();
    store.follow_site_icons(prefs);
    private_files::clean_up(store);
    store.forget_colors_of_removed_accounts(prefs);
    let nav = Nav::new();
    provide_context(nav);
    pages::ensure_compose_cache(nav);
    pages::provide_book();
    pages::provide_label_dialogs();
    pages::provide_record_dialogs();
    pages::provide_workflows();
    pages::provide_offline();
    if !is_desktop() {
        pages::provide_planner();
    }
    pages::provide_export_dialog();
    let extensions = Extensions::new();
    provide_context(extensions);
    if let Some(setup) = setup_extensions {
        setup(extensions);
    }
    let over = pages::provide_over_pages();
    #[cfg(not(target_arch = "wasm32"))]
    provide_context(store::Updates::start(
        std::rc::Rc::new(updates::Packaged),
        prefs,
        store.notifications(),
    ));
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(source) = use_context::<std::rc::Rc<dyn store::CloudSource>>() {
        provide_context(store::Cloud::start(source, prefs));
    }
    let residency = Residency::start(store, prefs, nav);
    provide_context(residency);
    let alerts = MailAlerts::start(store, prefs, nav);
    provide_context(alerts);
    provide_context(commands::MailTargets::new());
    bridge::bind_active_app(store, nav, prefs, extensions);

    let surface = computed(move || match store.load() {
        Load::Loading | Load::Failed(_) => Surface::Status,
        Load::Ready if is_desktop() => Surface::Workbench,
        Load::Ready if !store.has_accounts() => Surface::Welcome,
        Load::Ready => Surface::Mail,
    });
    let ext_nodes = extension_children.filter(|c| !c.is_empty());
    let content = move || {
        residency.bind_main_window(current_window());
        view()
            .flex_1()
            .text_color(move || theme().foreground)
            .child(ui::appearance::window_glass(prefs))
            .child(ext_nodes)
            .child(dynamic(move || {
                let shown = match surface.get() {
                    Surface::Status => pages::status_surface().into_element(),
                    Surface::Workbench => pages::workbench_surface().into_element(),
                    Surface::Welcome => pages::welcome_surface().into_element(),
                    Surface::Mail => pages::mail_surface().into_element(),
                };
                let hidden = move || nav.standalone_page().is_some() || over.covering();
                ui::cross_fade(shown)
                    .flex_1()
                    .style_when(hidden, |style| style.hidden())
                    .accessibility_elements_hidden(hidden)
            }))
            .child((!is_desktop()).then(pages::add_account_dialog))
            .child((!is_desktop()).then(pages::over_pages))
            .child(pages::standalone_mail_pages())
            .child((!is_desktop()).then(pages::mobile_compose_dialog))
            .children(
                (!is_desktop())
                    .then(pages::calendar_dialogs)
                    .into_iter()
                    .flatten(),
            )
            .child(pages::contact_editor_overlay())
            .child(pages::label_dialogs())
            .child(pages::record_dialog())
            .child(pages::workflow_dialog())
            .child(pages::offline_dialog())
            .child(pages::export_dialog())
            .child(pages::block_sender_dialog())
            // Over any dialog: a refused certificate is judged where the
            // error shows, without losing what that dialog holds.
            .child(pages::certificate_review())
            // What the workbench holds on the desktops (its overlay slot,
            // the commands' keys and palette), over the mail or the welcome
            // elsewhere.
            .child((!is_desktop()).then(|| {
                when(
                    move || matches!(store.load(), Load::Ready),
                    move || extensions.render_slot(SlotId::WorkbenchOverlay),
                )
            }))
            .child((!is_desktop()).then(|| {
                when(
                    move || matches!(store.load(), Load::Ready),
                    pages::mobile_commands,
                )
            }))
            .child(ui::notification_layer(store.notifications(), None))
            .child(ui::macos_dynamic_island_window(alerts))
            .child(ui::windows_alert_panel_window(alerts))
    };
    app_window()
        .id("main")
        .restore_bounds(true)
        .attributes(ui::appearance::window_attributes(prefs))
        // Closing is the app's: it hides to the menu bar or quits, as the
        // person chose (`ui::appearance::window_attributes` keeps it open).
        .on_close_press(move |reason| residency.close_main_window(reason))
        .content(content)
}

#[cfg(test)]
mod tests {
    #[test]
    fn android_keeps_mail_out_of_backups_and_transfers() {
        let app: serde_json::Value = serde_json::from_str(include_str!("../nsh.json")).unwrap();
        assert_eq!(
            app.pointer("/android/allowBackup"),
            Some(&serde_json::Value::Bool(false))
        );
    }
}
