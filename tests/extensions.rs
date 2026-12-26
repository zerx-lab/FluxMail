#![cfg(test)]

//! End-to-end headless verification of FluxMail's modular UI architecture:
//! - Dynamic slot injection, hot-replacement, and token drop cleanup
//! - Live surface hot-swapping (`SurfaceId`) and instant fallback
//! - Dynamic workspace places in the activity rail, tab strip, mobile nav, and Cmd+K
//! - Dynamic settings sections & dynamic command palette entries
//! - Extension fault isolation (`catch_error`) so panicking plugins never take down the host
//! - Standalone low-coupled module composition (`AppProvider` + individual UI modules)

use std::{
    cell::{Cell, RefCell},
    path::Path,
    rc::Rc,
    time::Duration,
};

use fluxmail_proto::{
    AttachmentAction, AttachmentFinding, AttachmentRiskLevel, AttachmentSecurityReport,
    AttachmentThreatKind,
};
use nsh_app_fluxmail::{
    ActivityPlacement, AttachmentInspectionInput, AttachmentSecurityInspectorRegistration,
    AttachmentViewerContext, AttachmentViewerRegistration, CommandRegistration, ExtensionId,
    ExtensionToken, Extensions, Icon, SettingsSectionRegistration, SlotId, SurfaceId,
    TranslationOutcome, TranslationPayload, TranslatorRegistration, WorkspaceRegistration,
    app_provider, configure_root, contacts_module, mail_list_module, test_root_with_extensions,
    welcome_module,
};
use nsh_base::{button, theme};
use nsh_core::{
    Size,
    element::{Root, desktop::window as app_window},
    platform::{Idiom, Os},
    prelude::*,
};
use nsh_engine::{Clock, EngineConfig};
use nsh_testing::Headless;
use tempfile::tempdir;

const GONE: Duration = Duration::from_secs(5);

fn desktop_with(data_dir: &Path, setup: impl FnOnce(Extensions) + Send + 'static) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(1120.0), px(760.0)),
        ..EngineConfig::new(test_root_with_extensions(setup))
    };
    config.data_dir = Some(data_dir.to_owned());
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    Headless::start(config).unwrap()
}

#[test]
fn slots_hot_swap_in_place_and_clean_up_when_token_drops() {
    let dir = tempdir().unwrap();
    let mut app = desktop_with(dir.path(), move |ext| {
        let held: Rc<RefCell<Option<ExtensionToken>>> = Rc::new(RefCell::new(None));
        let slot_holder = Rc::clone(&held);
        let initial = ext.register_slot(
            SlotId::WelcomeActions,
            ExtensionId::new("demo.welcome.banner"),
            0,
            || text("Plugin Banner v1"),
        );
        *slot_holder.borrow_mut() = Some(initial);

        let swap_holder = Rc::clone(&held);
        let drop_holder = Rc::clone(&held);
        ext.register_slot(
            SlotId::TitlebarEnd,
            ExtensionId::new("demo.controls"),
            0,
            move || {
                let swap_inner = Rc::clone(&swap_holder);
                let drop_inner = Rc::clone(&drop_holder);
                view()
                    .flex_row()
                    .gap_2()
                    .child(button().child(text("Hot Upgrade")).on_press(move || {
                        let upgraded = ext.register_slot(
                            SlotId::WelcomeActions,
                            ExtensionId::new("demo.welcome.banner"),
                            0,
                            || text("Plugin Banner v2"),
                        );
                        *swap_inner.borrow_mut() = Some(upgraded);
                    }))
                    .child(button().child(text("Unload Plugin")).on_press(move || {
                        *drop_inner.borrow_mut() = None;
                    }))
            },
        )
        .leak();
    });

    app.wait_for("Welcome to FluxMail").unwrap();
    app.wait_for("Plugin Banner v1").unwrap();

    // Hot-swap same ExtensionId -> replaces v1 with v2 in place without restarting.
    app.press("Hot Upgrade").unwrap();
    app.wait_for("Plugin Banner v2").unwrap();
    app.wait_for_gone("Plugin Banner v1", GONE).unwrap();

    // Dropping the token unmounts the extension cleanly while the host stays live.
    app.press("Unload Plugin").unwrap();
    app.wait_for_gone("Plugin Banner v2", GONE).unwrap();
    assert!(app.shows("Welcome to FluxMail"));
}

#[test]
fn surface_override_hot_replaces_and_restores_builtin_module() {
    let dir = tempdir().unwrap();
    let mut app = desktop_with(dir.path(), move |ext| {
        let holder: Rc<RefCell<Option<ExtensionToken>>> = Rc::new(RefCell::new(None));
        ext.register_slot(
            SlotId::TitlebarEnd,
            ExtensionId::new("demo.surface.switch"),
            0,
            move || {
                let holder = Rc::clone(&holder);
                button()
                    .child(text("Swap Contacts Surface"))
                    .on_press(move || {
                        let mut slot = holder.borrow_mut();
                        if slot.is_some() {
                            *slot = None;
                        } else {
                            *slot = Some(ext.override_surface(
                                SurfaceId::CONTACTS,
                                ExtensionId::new("crm.contacts"),
                                10,
                                || view().p_6().child(text("Custom CRM Contacts Surface")),
                            ));
                        }
                    })
            },
        )
        .leak();
    });

    app.wait_for("Welcome to FluxMail").unwrap();
    app.press("role:tab[Contacts]").unwrap();
    app.wait_for("No contacts yet").unwrap();

    // Activate hot override on `SurfaceId::CONTACTS`.
    app.press("Swap Contacts Surface").unwrap();
    app.wait_for("Custom CRM Contacts Surface").unwrap();
    app.wait_for_gone("No contacts yet", GONE).unwrap();

    // Remove override -> built-in Contacts surface returns immediately.
    app.press("Swap Contacts Surface").unwrap();
    app.wait_for("No contacts yet").unwrap();
    app.wait_for_gone("Custom CRM Contacts Surface", GONE)
        .unwrap();
}

#[test]
fn dynamic_workspaces_settings_and_commands_integrate_with_workbench_and_palette() {
    let dir = tempdir().unwrap();
    let mut app = desktop_with(dir.path(), move |ext| {
        let ran_setup = Rc::new(Cell::new(0_u32));
        let counter_view = Rc::clone(&ran_setup);
        ext.register_workspace(
            WorkspaceRegistration::new(
                ExtensionId::new("ext.calendar"),
                "Planner",
                Icon::Clock,
                move || {
                    let c = Rc::clone(&counter_view);
                    let tick = signal(0_u32);
                    view()
                        .p_6()
                        .gap_2()
                        .child(text("Calendar Extension Body"))
                        .child(text(move || {
                            let _ = tick.get();
                            format!("Command Runs: {}", c.get())
                        }))
                        .child(
                            button()
                                .child(text("Refresh Count"))
                                .on_press(move || tick.update(|v| *v += 1)),
                        )
                },
            )
            .placement(ActivityPlacement::Top),
        )
        .leak();

        ext.register_settings_section(SettingsSectionRegistration::new(
            ExtensionId::new("ext.encryption"),
            "Encryption Keys",
            Icon::ShieldCheck,
            || view().p_4().child(text("PGP Keyring Manager")),
        ))
        .leak();

        let counter_cmd = Rc::clone(&ran_setup);
        ext.register_command(CommandRegistration::new(
            ExtensionId::new("ext.sync.calendar"),
            "Sync Calendar Now",
            move || {
                counter_cmd.set(counter_cmd.get() + 1);
            },
        ))
        .leak();
    });

    app.wait_for("Welcome to FluxMail").unwrap();

    // Open dynamic workspace via activity rail.
    app.press("role:tab[Planner]").unwrap();
    app.wait_for("Calendar Extension Body").unwrap();

    // Trigger dynamic command via Cmd+K palette.
    app.press("role:button[Search commands]").unwrap();
    app.wait_for("text:Type a command").unwrap();
    app.type_text("text:Type a command", "Sync Calendar")
        .unwrap();
    app.wait_for("Sync Calendar Now").unwrap();
    app.press("Sync Calendar Now").unwrap();
    app.press("Refresh Count").unwrap();
    app.wait_for("Command Runs: 1").unwrap();

    // Open dynamic settings section via Settings tab.
    app.press("role:tab[Settings]").unwrap();
    app.wait_for("Encryption Keys").unwrap();
    app.press("role:tab[Encryption Keys]").unwrap();
    app.wait_for("PGP Keyring Manager").unwrap();
}

#[test]
fn tab_number_shortcuts_follow_the_open_tab_order() {
    let dir = tempdir().unwrap();
    let mut app = desktop_with(dir.path(), |ext| {
        for number in 2..=10 {
            ext.register_workspace(WorkspaceRegistration::new(
                ExtensionId::new(format!("numbered-workspace.{number}")),
                format!("Workspace {number}"),
                Icon::Clock,
                move || text(format!("Workspace {number} body")),
            ))
            .leak();
        }
    });
    app.wait_for("Welcome to FluxMail").unwrap();
    app.press("role:tab[Workspace 2]").unwrap();
    app.wait_for("Workspace 2 body").unwrap();

    app.press_key("cmd+9").unwrap();
    app.press_key("alt+9").unwrap();
    assert!(app.shows("Workspace 2 body"));

    for number in 3..=10 {
        app.press(&format!("role:tab[Workspace {number}]")).unwrap();
        app.wait_for(&format!("Workspace {number} body")).unwrap();
    }
    app.press_key("cmd+9").unwrap();
    app.wait_for("Workspace 9 body").unwrap();
    app.press_key("alt+1").unwrap();
    app.wait_for("Welcome to FluxMail").unwrap();

    app.press_key("cmd+2").unwrap();
    app.wait_for("Workspace 2 body").unwrap();
    app.press_key("cmd+w").unwrap();
    app.wait_for("Welcome to FluxMail").unwrap();
    app.press_key("alt+2").unwrap();
    app.wait_for("Workspace 3 body").unwrap();
    app.press_key("alt+9").unwrap();
    app.wait_for("Workspace 10 body").unwrap();

    // Reopening appends the closed tab. Positions 2 and 9 keep their new tabs.
    app.press("role:tab[Workspace 2]").unwrap();
    app.wait_for("Workspace 2 body").unwrap();
    app.press_key("cmd+2").unwrap();
    app.wait_for("Workspace 3 body").unwrap();
    app.press_key("cmd+9").unwrap();
    app.wait_for("Workspace 10 body").unwrap();
}

#[test]
fn tab_number_shortcuts_leave_option_input_to_the_focused_field() {
    const SEARCH: &str = "label:Search contacts or recipients";
    let dir = tempdir().unwrap();
    let mut app = desktop_with(dir.path(), |_| {});
    app.wait_for("Welcome to FluxMail").unwrap();
    app.press("role:tab[Contacts]").unwrap();
    app.type_text(SEARCH, "Ada").unwrap();

    app.press_key("alt+1").unwrap();
    app.press_key("7").unwrap();
    assert_eq!(app.screen().input_text(SEARCH).unwrap(), Some("Ada7"));

    app.press_key("cmd+1").unwrap();
    app.wait_for("Welcome to FluxMail").unwrap();
    app.press_key("alt+2").unwrap();
    app.wait_for(SEARCH).unwrap();
}

#[test]
fn panicking_extension_is_isolated_by_error_boundary() {
    let dir = tempdir().unwrap();

    let mut app = desktop_with(dir.path(), |ext| {
        ext.register_slot(
            SlotId::WelcomeActions,
            ExtensionId::new("broken.widget"),
            0,
            || -> View {
                panic!("simulated plugin crash");
            },
        )
        .leak();
    });

    // Main app stays healthy and displays localized recovery state for the crashed slot.
    app.wait_for("Welcome to FluxMail").unwrap();
    app.wait_for("Extension stopped working").unwrap();
}

#[component]
fn CustomMinimalShell() -> impl IntoElement {
    let show_contacts = signal(false);
    app_window().id("custom").content(move || {
        app_provider().ephemeral(true).child(
            view()
                .flex_1()
                .bg(move || theme().background)
                .child(
                    button()
                        .child(text("Switch Standalone Module"))
                        .on_press(move || show_contacts.update(|v| *v = !*v)),
                )
                .child(when(show_contacts, contacts_module).otherwise(welcome_module)),
        )
    })
}

#[test]
fn standalone_modules_compose_cleanly_without_default_workbench_shell() {
    let dir = tempdir().unwrap();
    let mut config = EngineConfig {
        viewport: Size::new(px(960.0), px(640.0)),
        ..EngineConfig::new(configure_root(Root::of::<CustomMinimalShell>()))
    };
    config.data_dir = Some(dir.path().to_owned());
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;

    let mut app = Headless::start(config).unwrap();
    app.wait_for("Welcome to FluxMail").unwrap();
    app.press("Switch Standalone Module").unwrap();
    app.wait_for("No contacts yet").unwrap();
}

#[component]
fn MailListShell() -> impl IntoElement {
    app_window()
        .id("mail-list")
        .content(|| app_provider().ephemeral(true).child(mail_list_module()))
}

#[test]
fn a_row_date_in_a_custom_shell_turns_to_yesterday_at_midnight() {
    use fluxmail_engine::{MailboxRecord, NewMessage, Storage};
    use fluxmail_proto::{EmailAddress, MailboxRole, NewAccount};
    use fluxmail_store_sqlite::SqliteStorage;

    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let (account, _) = storage
            .insert_account_with_identity(&NewAccount {
                display_name: String::new(),
                address: EmailAddress::parse("grace@example.org").unwrap(),
            })
            .unwrap();
        let inbox = storage
            .insert_mailbox(
                account.id,
                &MailboxRecord {
                    remote: "INBOX".to_owned(),
                    path: vec!["INBOX".to_owned()],
                    role: MailboxRole::Inbox,
                    subscribed: true,
                    selectable: true,
                    parent_remote: None,
                },
            )
            .unwrap()
            .mailbox
            .id;
        let message = NewMessage {
            uid: 1,
            subject: "Late reading".to_owned(),
            date: 1_700_000_000,
            ..NewMessage::default()
        };
        storage.insert_messages(inbox, vec![message]).unwrap();
    }
    // The message came at 22:13 UTC; the app opens an hour later.
    let mut config = EngineConfig {
        viewport: Size::new(px(960.0), px(640.0)),
        clock: Clock::manual(std::time::UNIX_EPOCH + Duration::from_secs(1_700_003_600)),
        ..EngineConfig::new(configure_root(Root::of::<MailListShell>()))
    };
    config.data_dir = Some(dir.path().to_owned());
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    let mut app = Headless::start(config).unwrap();
    app.wait_for("text:Late reading").unwrap();
    app.settle();
    assert!(!app.screen().matches("text:Yesterday").unwrap());

    app.fast_forward(Duration::from_secs(3600)).unwrap();
    app.wait_for("text:Yesterday").unwrap();
}

#[test]
fn attachment_security_inspector_and_custom_viewer_extensions_hot_register_and_block() {
    let dir = tempdir().unwrap();

    let mut app = desktop_with(dir.path(), move |ext| {
        let verdict = signal(SharedString::from("pending"));
        ext.register_security_inspector(AttachmentSecurityInspectorRegistration::new(
            ExtensionId::new("ext.av.clamav"),
            "ClamAV Scanner",
            |input: AttachmentInspectionInput| async move {
                let mut report = AttachmentSecurityReport::default();
                if input.bytes.windows(5).any(|w| w == b"EICAR") {
                    report.push(AttachmentFinding {
                        kind: AttachmentThreatKind::MalwareDetected,
                        level: AttachmentRiskLevel::Blocked,
                        detector: "ext.av.clamav".to_owned(),
                        summary: "Blocked EICAR test signature".to_owned(),
                        detail: None,
                    });
                }
                Ok(report)
            },
        ))
        .leak();

        ext.register_attachment_viewer(
            AttachmentViewerRegistration::new(
                ExtensionId::new("ext.viewer.cad"),
                "CAD Viewer",
                |ctx: &AttachmentViewerContext| ctx.name.ends_with(".cad"),
                |ctx: &AttachmentViewerContext| {
                    let label = format!("CAD Preview: {}", ctx.name);
                    view().child(text(label))
                },
            )
            .priority(10),
        )
        .leak();

        let verdict_sig = verdict;
        let ext_slot = ext;
        ext.register_slot(
            SlotId::WelcomeActions,
            ExtensionId::new("ext.attachment.probe"),
            0,
            move || {
                let ctx = AttachmentViewerContext {
                    message_id: 1,
                    part: SharedString::from("2"),
                    name: SharedString::from("blueprint.cad"),
                    mime_type: SharedString::from("application/octet-stream"),
                    detected_mime: None,
                    size: 10,
                    bytes: Rc::from(b"EICAR-TEST".as_slice()),
                };
                let rendered_viewer = ext_slot.render_attachment_viewer(&ctx);
                view()
                    .child(rendered_viewer)
                    .child(text(move || verdict_sig.get()))
                    .child(
                        button()
                            .child(text("Run Security Probe"))
                            .on_press(move || {
                                spawn(async move {
                                    let input = AttachmentInspectionInput {
                                        message_id: 1,
                                        part: SharedString::from("2"),
                                        name: Some(SharedString::from("blueprint.cad")),
                                        declared_mime: SharedString::from(
                                            "application/octet-stream",
                                        ),
                                        detected_mime: None,
                                        sha256: None,
                                        size: 10,
                                        is_partial: false,
                                        bytes: Rc::from(b"EICAR-TEST".as_slice()),
                                        action: AttachmentAction::Forward,
                                    };
                                    let report = ext_slot
                                        .run_security_inspectors(
                                            input,
                                            AttachmentSecurityReport::default(),
                                        )
                                        .await;
                                    let label =
                                        if report.block_forward && report.block_external_open {
                                            "Verdict: BLOCKED"
                                        } else {
                                            "Verdict: ALLOWED"
                                        };
                                    verdict_sig.set(SharedString::from(label));
                                });
                            }),
                    )
            },
        )
        .leak();
    });

    app.wait_for("CAD Preview: blueprint.cad").unwrap();
    app.press("Run Security Probe").unwrap();
    app.wait_for("Verdict: BLOCKED").unwrap();
}

#[test]
fn a_silent_translation_provider_fails_in_the_end() {
    let dir = tempdir().unwrap();
    let mut config = EngineConfig {
        viewport: Size::new(px(1120.0), px(760.0)),
        clock: Clock::manual(std::time::UNIX_EPOCH + Duration::from_secs(1_893_456_000)),
        ..EngineConfig::new(test_root_with_extensions(|ext| {
            ext.register_translator(TranslatorRegistration::new(
                ExtensionId::new("ext.silent"),
                "Silent",
                |_| std::future::pending::<Result<TranslationOutcome, String>>(),
            ))
            .leak();
            let told = signal(String::from("Not asked"));
            ext.register_slot(
                SlotId::WelcomeActions,
                ExtensionId::new("ext.translation.probe"),
                0,
                move || {
                    view().child(text(move || told.get())).child(
                        button().child(text("Translate it")).on_press(move || {
                            let provider = ext.translator("ext.silent").unwrap();
                            told.set("Asked".to_owned());
                            spawn(async move {
                                let answer = provider
                                    .translate(TranslationPayload {
                                        source: None,
                                        target: "en".to_owned(),
                                        texts: vec!["Bonjour".to_owned()],
                                    })
                                    .await;
                                told.set(answer.map_or_else(|error| error, |_| "Done".to_owned()));
                            });
                        }),
                    )
                },
            )
            .leak();
        }))
    };
    config.data_dir = Some(dir.path().to_owned());
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    let mut app = Headless::start(config).unwrap();
    app.wait_for("Translate it").unwrap();
    app.press("Translate it").unwrap();
    app.wait_for("Asked").unwrap();
    app.run_for(Duration::from_secs(121)).unwrap();
    app.wait_for("the translation service didn’t answer")
        .unwrap();
}

fn phone_with(data_dir: &Path, setup: impl FnOnce(Extensions) + Send + 'static) -> Headless {
    let mut config = EngineConfig::new(test_root_with_extensions(setup));
    config.viewport = Size::new(px(390.0), px(844.0));
    config.data_dir = Some(data_dir.to_owned());
    config.environment.os = Os::Android;
    Headless::start(config).unwrap()
}

/// Opens the drawer of mailboxes over the inbox list the app opens on.
fn to_sidebar(app: &mut Headless) -> Result<(), String> {
    app.wait_for("label:Search mail")?;
    app.press("role:button[Mailboxes]")?;
    app.wait_for("id:pane-sidebar >> role:tab[Inbox]")?;
    Ok(())
}

fn tablet_with(data_dir: &Path, setup: impl FnOnce(Extensions) + Send + 'static) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(1024.0), px(768.0)),
        ..EngineConfig::new(test_root_with_extensions(setup))
    };
    config.data_dir = Some(data_dir.to_owned());
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Pad;
    Headless::start(config).unwrap()
}

/// Keeps an account with local filter rules support in the data directory.
fn rules_account(data_dir: &Path) {
    use fluxmail_engine::Storage;
    use fluxmail_proto::{
        Auth, EmailAddress, Endpoint, NewAccount, Pop3Retention, Pop3Settings, Security,
        ServerSettings,
    };
    use fluxmail_store_sqlite::SqliteStorage;

    let address = "grace@example.org";
    let mut storage = SqliteStorage::open(&data_dir.join("fluxmail.sqlite")).unwrap();
    let (account, _) = storage
        .insert_account_with_identity(&NewAccount {
            display_name: String::new(),
            address: EmailAddress::parse(address).unwrap(),
        })
        .unwrap();
    let endpoint = Endpoint {
        host: "127.0.0.1".to_owned(),
        port: 1,
        security: Security::Tls,
    };
    storage
        .set_account_settings(
            account.id,
            &ServerSettings::Pop3(Pop3Settings {
                incoming: endpoint.clone(),
                outgoing: endpoint,
                username: address.to_owned(),
                auth: Auth::Password,
                retention: Pop3Retention::Keep,
                sieve: None,
            }),
        )
        .unwrap();
}

/// Keeps an account in the data directory before the app starts.
fn add_account(data_dir: &Path) {
    use fluxmail_engine::Storage;
    use fluxmail_proto::{EmailAddress, NewAccount};
    use fluxmail_store_sqlite::SqliteStorage;

    SqliteStorage::open(&data_dir.join("fluxmail.sqlite"))
        .unwrap()
        .insert_account_with_identity(&NewAccount {
            display_name: String::new(),
            address: EmailAddress::parse("grace@example.org").unwrap(),
        })
        .unwrap();
}

#[test]
fn many_workspaces_and_slots_keep_the_drawers_accounts_reachable() -> Result<(), String> {
    let dir = tempdir().unwrap();
    add_account(dir.path());
    let mut app = phone_with(dir.path(), move |ext| {
        for number in 0..24 {
            ext.register_workspace(WorkspaceRegistration::new(
                ExtensionId::new(format!("ext.many.{number}")),
                format!("Place {number}"),
                Icon::Clock,
                move || text(format!("Place {number} body")),
            ))
            .leak();
        }
        for number in 0..4 {
            ext.register_slot(
                SlotId::TitlebarStart,
                ExtensionId::new(format!("demo.slot.{number}")),
                0,
                move || {
                    text(format!(
                        "Extra slot control {number} with a long wrapping label that must not push the footer off screen"
                    ))
                },
            )
            .leak();
        }
    });
    to_sidebar(&mut app)?;
    let sidebar = app
        .screen()
        .layout("id:pane-sidebar")?
        .ok_or("phone sidebar missing")?
        .bounds;
    let all = app
        .screen()
        .layout("role:button[All accounts]")?
        .ok_or("the tile of every account missing")?
        .bounds;
    let add = app
        .screen()
        .layout("role:button[Add account]")?
        .ok_or("the tile that adds an account missing")?
        .bounds;
    for (name, bounds) in [("All accounts", all), ("Add account", add)] {
        if bounds.origin.y.0 < sidebar.origin.y.0
            || bounds.origin.y.0 + bounds.size.height.0
                > sidebar.origin.y.0 + sidebar.size.height.0 + 0.5
        {
            return Err(format!("the {name} tile is outside the drawer: {bounds:?}"));
        }
        if bounds.size.height.0 < 44.0 {
            return Err(format!("the {name} tile is under 44pt: {bounds:?}"));
        }
    }
    let place = app
        .screen()
        .layout("role:button[Place 0]")?
        .ok_or("workspace row missing from the sidebar")?
        .bounds;
    if place.size.height.0 < 44.0 {
        return Err(format!("workspace row is under 44pt: {place:?}"));
    }
    Ok(())
}

fn live_workspace(label: &'static str, body: &'static str) -> WorkspaceRegistration {
    WorkspaceRegistration::new(
        ExtensionId::new("ext.live"),
        label,
        Icon::Clock,
        move || text(body),
    )
}

#[test]
fn extension_workspace_over_settings_keeps_unsaved_mail_rules_draft() -> Result<(), String> {
    let dir = tempdir().unwrap();
    rules_account(dir.path());
    let mut app = tablet_with(dir.path(), |ext| {
        ext.register_workspace(WorkspaceRegistration::new(
            ExtensionId::new("ext.calendar"),
            "Calendar",
            Icon::Clock,
            || text("Calendar workspace body"),
        ))
        .leak();
    });
    app.wait_for("role:tab[Inbox]")?;
    // The unreachable test account reports its missing password once; clear
    // the notice so it does not sit over the rule form's footer.
    app.wait_for("role:button[Dismiss notification]")?;
    app.press("role:button[Dismiss notification]")?;
    app.wait_for_gone("role:button[Dismiss notification]", GONE)?;
    // The shortcut opens the accounts' page over the list of sections.
    app.press_key("Control+,")?;
    app.wait_for("Your accounts")?;
    app.back()?;
    app.wait_for("role:button[Mail rules]")?;
    app.press("role:button[Mail rules]")?;
    app.wait_for("role:button[Add rule…]")?;
    app.press("role:button[Add rule…]")?;
    app.type_text("label:Rule name", "Draft rule")?;
    app.type_text("label:Match value", "receipt")?;
    app.press("role:button[Apply rule]")?;
    app.wait_for("Draft rule")?;

    app.press_key("Control+k")?;
    app.wait_for("text:Type a command")?;
    app.type_text("text:Type a command", "Calendar")?;
    app.press("role:option[Calendar]")?;
    app.wait_for("Calendar workspace body")?;

    app.back()?;
    app.wait_for_gone("Calendar workspace body", GONE)?;
    app.wait_for("Draft rule")?;
    if !app.screen().enabled("role:button[Save filter rules]")? {
        return Err("the settings page lost its unsaved rule edit".into());
    }
    Ok(())
}

#[component]
fn CompactWelcomeShell() -> impl IntoElement {
    app_window()
        .id("compact-welcome")
        .content(move || app_provider().ephemeral(true).child(welcome_module()))
}

#[test]
fn compact_provider_welcome_hosts_the_open_settings_page() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut config = EngineConfig {
        viewport: Size::new(px(390.0), px(844.0)),
        ..EngineConfig::new(configure_root(Root::of::<CompactWelcomeShell>()))
    };
    config.data_dir = Some(dir.path().to_owned());
    config.environment.os = Os::Android;
    let mut app = Headless::start(config).unwrap();
    app.wait_for("Welcome to FluxMail")?;
    app.press("role:button[Settings]")?;
    app.wait_for("Accent color")?;
    app.back()?;
    app.wait_for_gone("Accent color", GONE)?;
    app.wait_for("role:button[Appearance]")?;
    app.back()?;
    app.wait_for_gone("role:button[Appearance]", GONE)?;
    app.wait_for("Welcome to FluxMail")?;
    Ok(())
}

#[test]
fn re_registering_a_workspace_swaps_its_open_page_and_sidebar_row() -> Result<(), String> {
    let dir = tempdir().unwrap();
    add_account(dir.path());
    let mut app = phone_with(dir.path(), move |ext| {
        let token: Rc<RefCell<Option<ExtensionToken>>> = Rc::new(RefCell::new(None));
        *token.borrow_mut() =
            Some(ext.register_workspace(live_workspace("Live v1", "Live body v1")));
        let holder = Rc::clone(&token);
        ext.register_slot(
            SlotId::WorkbenchOverlay,
            ExtensionId::new("demo.reload"),
            0,
            move || {
                let holder = Rc::clone(&holder);
                button().child(text("Reload workspace")).on_press(move || {
                    *holder.borrow_mut() =
                        Some(ext.register_workspace(live_workspace("Live v2", "Live body v2")));
                })
            },
        )
        .leak();
    });
    to_sidebar(&mut app)?;
    app.wait_for("Live v1")?;
    app.press("role:button[Live v1]")?;
    app.wait_for("Live body v1")?;
    app.press("Reload workspace")?;
    app.wait_for("Live body v2")?;
    app.wait_for_gone("Live body v1", GONE)?;
    app.back()?;
    to_sidebar(&mut app)?;
    app.wait_for("Live v2")?;
    Ok(())
}
