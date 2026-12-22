#![cfg(test)]

//! Real workbench, temporary local database, no mail account or network.
use fluxmail_engine::{ContactState, Storage, StoredContact};
use fluxmail_proto::{Contact, ContactEmail, ContactFields, ContactId};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::{
    Size,
    platform::{Idiom, Os},
    prelude::px,
};
use nsh_engine::EngineConfig;
use nsh_testing::{DialogAnswer, DragOptions, Headless};
use std::{path::Path, time::Duration};
use tempfile::tempdir;

fn open(dir: &Path, phone: bool) -> Headless {
    let mut cfg = EngineConfig::new(nsh_app_fluxmail::test_root());
    cfg.data_dir = Some(dir.to_owned());
    cfg.environment.os = if phone { Os::Android } else { Os::MacOs };
    if !phone {
        cfg.environment.idiom = Idiom::Desktop;
        cfg.viewport = Size::new(px(900.0), px(560.0));
    }
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("Welcome to FluxMail").unwrap();
    app.press(if phone {
        "role:button[Contacts]"
    } else {
        "role:tab[Contacts]"
    })
    .unwrap();
    app
}

fn seed(dir: &Path, count: usize) {
    let mut db = SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap();
    for i in 0..=count {
        let name = if i == count {
            "Past recipient".to_owned()
        } else {
            format!("Friend {i:03}")
        };
        let fields = ContactFields {
            name,
            emails: vec![ContactEmail {
                address: format!("friend{i}@example.org"),
                label: None,
            }],
            notes: format!("Private note {i}"),
            ..Default::default()
        };
        db.insert_contact(&StoredContact {
            contact: Contact {
                id: ContactId::new(0),
                fields,
                uid: format!("fixture-{i}"),
                collected: i == count,
                uses: 1,
                last_used: Some(123),
                source: None,
            },
            members: None,
            link: None,
            vcard: None,
            state: ContactState::Clean,
        })
        .unwrap();
    }
}

#[test]
fn contact_crud_favorite_and_confirmed_removal() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path(), false);
    app.wait_for("No contacts yet")?;
    app.press("role:button[New contact…]")?;
    app.type_text("label:Display name", "Ada Lovelace")?;
    app.type_text("label:Email address", "ada@example.org")?;
    app.press("role:button[Save contact]")?;
    // The address is already on screen in the form, so wait for the saved card.
    app.wait_for("role:button[Add to favorites]")?;
    app.wait_for("ada@example.org")?;
    app.press("role:button[Add to favorites]")?;
    app.press("role:button[Favorites]")?;
    app.wait_for("role:button[Remove from favorites]")?;
    app.press("role:button[Edit contact…]")?;
    app.type_text("label:Organization", "Analytical Engines")?;
    app.on_dialog(|_| DialogAnswer::Press("Cancel".to_owned()));
    app.press_key("escape")?;
    if app.screen().input_text("label:Organization")? != Some("Analytical Engines") {
        return Err("Canceling discard lost the edited organization".into());
    }
    app.press("role:button[Save contact]")?;
    app.wait_for_gone("role:button[Save contact]", Duration::from_secs(5))?;
    app.wait_for("Analytical Engines")?;
    app.press("role:button[Delete contact]")?;
    app.wait_for("Analytical Engines")?;
    app.on_dialog(|_| DialogAnswer::Press("Delete contact".to_owned()));
    app.press("role:button[Delete contact]")?;
    app.wait_for("No favorites yet")?;
    app.press("role:button[All contacts]")?;
    app.wait_for("No contacts yet")?;
    Ok(())
}

#[test]
fn saving_reveals_a_collapsed_invalid_birthday_without_losing_the_edit() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path(), false);
    app.wait_for("No contacts yet")?;
    app.press("role:button[New contact…]")?;
    app.type_text("label:Display name", "Ada")?;
    app.press("role:button[Show more fields]")?;
    app.type_text("label:Birthday", "2023-02-29")?;
    app.press("role:button[Hide more fields]")?;
    app.wait_for_gone("label:Birthday", Duration::from_secs(5))?;
    app.press("role:button[Save contact]")?;
    app.wait_for("Enter a valid birthday in YYYY-MM-DD or MM-DD format.")?;
    app.wait_for("role:button[Hide more fields]")?;
    if app.screen().input_text("label:Birthday")? != Some("2023-02-29") {
        return Err("Opening the invalid date field lost its value".into());
    }
    Ok(())
}

#[test]
fn modifier_clicks_and_a_drag_select_contacts_that_delete_together() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), 5);
    let mut app = open(dir.path(), false);
    app.wait_for("Private note 0")?;
    let row = |n: usize| format!("id:pane-mailbox >> text:Friend {n:03}");
    for (keys, n, count) in [("shift", 2, 3), ("cmd", 1, 2), ("ctrl", 4, 3)] {
        app.hold_keys(keys, true)?;
        app.press(&row(n))?;
        app.hold_keys(keys, false)?;
        app.wait_for(&format!("text:{count} selected"))?;
    }
    app.press_key("escape")?;
    app.wait_for("role:button[Select contacts]")?;
    app.press_key("Meta+a")?;
    app.wait_for("text:6 selected")?;
    app.press("role:button[Done]")?;
    app.wait_for("role:button[Select contacts]")?;

    let start = app.screen().layout(&row(3))?.unwrap().bounds.center();
    let end = app.screen().layout(&row(4))?.unwrap().bounds.center();
    app.drag_and_hold(
        &row(3),
        nsh_core::prelude::point(px(20.0), end.y - start.y),
        DragOptions::default(),
    )?;
    app.wait_for("id:selection-box")?;
    app.drop_held()?;
    app.wait_for("text:2 selected")?;
    if app.screen().matches("id:selection-box")? {
        return Err("the band stayed after the drop".into());
    }
    if !app.shows("Private note 0") {
        return Err("choosing rows replaced the open card".into());
    }

    app.on_dialog(|_| DialogAnswer::Press("Delete".to_owned()));
    app.press("id:pane-mailbox >> role:button[Delete]")?;
    app.wait_for_gone(&row(4), Duration::from_secs(5))?;
    app.wait_for_gone(&row(3), Duration::from_secs(5))?;
    app.wait_for("role:button[Select contacts]")?;
    app.wait_for(&row(2))
}

#[test]
fn every_match_beyond_the_page_can_be_selected_and_favorited() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), 99);
    let mut app = open(dir.path(), false);
    app.wait_for("Private note 0")?;
    app.press("role:button[Select contacts]")?;
    app.press("role:button[Select page]")?;
    app.wait_for("text:80 selected")?;
    app.press("role:button[Select all 100]")?;
    app.wait_for("text:100 selected")?;
    app.press("id:pane-mailbox >> role:button[Add to favorites]")?;
    app.wait_for("id:pane-mailbox >> role:button[Remove from favorites]")?;
    app.press("role:button[Done]")?;
    app.press("role:button[Favorites]")?;
    // The collected address is not a saved contact, so it is no favorite.
    app.wait_for("text:1–80 / 99")?;
    Ok(())
}

#[test]
fn paging_keyboard_and_scope_never_reuse_a_stale_card() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), 212);
    let mut app = open(dir.path(), false);
    app.wait_for("Private note 0")?;
    app.press_key("Meta+f")?;
    for _ in 0..15 {
        app.press_key("down")?;
    }
    app.wait_for("Private note 15")?;
    app.press_key("Enter")?;
    app.wait_for("Private note 15")?;
    app.wait_for("Friend 015")?;
    app.press("role:button[Next page]")?;
    app.wait_for("Private note 80")?;
    app.type_text(
        "label:Search contacts or recipients",
        "friend211@example.org",
    )?;
    app.wait_for("Private note 211")?;
    app.press("role:button[Mail history]")?;
    app.wait_for("Past recipient")?;
    app.wait_for("Private note 212")?;
    app.wait_for_gone("Private note 211", Duration::from_secs(5))?;
    app.press("role:button[Save as contact…]")?;
    app.press("role:button[Save contact]")?;
    app.wait_for("People you exchange mail with will appear here.")?;
    app.press("role:button[All contacts]")?;
    app.type_text(
        "label:Search contacts or recipients",
        "friend212@example.org",
    )?;
    app.wait_for("Private note 212")?;
    Ok(())
}

#[test]
fn disabling_history_survives_reopening_without_erasing_recipients() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), 1);
    {
        let mut app = open(dir.path(), false);
        app.press("role:button[Mail history]")?;
        app.wait_for("Private note 1")?;
        let observer = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        app.press("role:switch[Remember contacts]")?;
        app.wait_until("history disabled", Duration::from_secs(5), |_| {
            !observer.remember_recipients().unwrap()
        })?;
    }
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    if db.remember_recipients().unwrap()
        || !db
            .contacts(&[])
            .unwrap()
            .iter()
            .any(|c| c.contact.collected)
    {
        return Err("Reopening reset the privacy preference or removed previous recipients".into());
    }
    Ok(())
}

#[test]
fn group_selection_shows_only_saved_members() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), 2);
    let mut app = open(dir.path(), false);
    app.wait_for("Private note 0")?;
    app.press("role:button[More contact actions]")?;
    app.press("New group…")?;
    app.wait_for("label:Group name")?;
    app.type_text("label:Group name", "Reviewers")?;
    app.press("role:button[Create group]")?;
    app.wait_for("role:button[Reviewers]")?;
    app.press("role:button[More contact actions]")?;
    app.press("Add selected contact to a group…")?;
    app.wait_for("role:option[Reviewers]")?;
    app.press("role:option[Reviewers]")?;
    app.wait_for("Groups")?;
    app.press("role:button[Reviewers]")?;
    app.wait_for("Private note 0")?;
    app.wait_for_gone("Friend 001", Duration::from_secs(5))?;
    Ok(())
}

#[test]
fn android_opens_selected_contact_without_an_email_account() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), 2);
    let mut app = open(dir.path(), true);
    app.wait_for("Friend 001")?;
    if app.screen().shows("Private note 0") {
        return Err("Phone opened a contact before selection".into());
    }
    app.press("role:button[Friend 001 friend1@example.org]")?;
    app.wait_for("Private note 1")?;
    app.press("role:button[View all]")?;
    app.wait_for("Correspondence with friend1@example.org")?;
    app.press("role:button[Back]")?;
    app.wait_for_gone(
        "Correspondence with friend1@example.org",
        Duration::from_secs(5),
    )?;
    app.wait_for("Private note 1")?;
    // Android's bar goes back: a pushed page's own header is never placed there.
    app.back()?;
    app.wait_for_gone("Private note 1", Duration::from_secs(5))?;
    app.wait_for("Friend 001")?;
    Ok(())
}

fn tablet(dir: &Path) -> Headless {
    let mut cfg = EngineConfig {
        viewport: Size::new(px(1024.0), px(768.0)),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    cfg.data_dir = Some(dir.to_owned());
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Pad;
    Headless::start(cfg).unwrap()
}

#[test]
fn a_tablet_contact_detail_has_one_reactive_more_menu() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), 2);
    let mut app = tablet(dir.path());
    app.wait_for("Welcome to FluxMail")?;
    app.press("role:button[Contacts]")?;
    app.wait_for("Friend 001")?;
    if app.screen().count("role:button[More contact actions]")? != 1 {
        return Err("tablet contact detail duplicated the directory's More menu".into());
    }
    app.press("role:button[Friend 001 friend1@example.org]")?;
    app.wait_for("Private note 1")?;
    if app.screen().count("role:button[More contact actions]")? != 1 {
        return Err("selected tablet contact duplicated the More menu".into());
    }
    Ok(())
}

#[test]
fn resizing_a_contact_editor_keeps_the_same_input_and_draft() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut app = tablet(dir.path());
    app.wait_for("Welcome to FluxMail")?;
    app.set_viewport(Size::new(px(500.0), px(768.0)))?;
    app.press("role:button[Contacts]")?;
    app.wait_for("No contacts yet")?;
    app.press("role:button[New contact…]")?;
    let field = "label:Display name";
    app.type_text(field, "Ada")?;
    let input = app.screen().id(field)?;
    let left = |app: &Headless| -> Result<_, String> {
        let layout = app.screen().layout(field)?.ok_or("missing name field")?;
        Ok(layout.bounds.origin.x)
    };
    let compact = left(&app)?;
    app.set_viewport(Size::new(px(1024.0), px(768.0)))?;
    if left(&app)? <= compact {
        return Err("The editor still fills the regular-width window".into());
    }
    app.set_viewport(Size::new(px(500.0), px(768.0)))?;
    if left(&app)? != compact
        || app.screen().id(field)? != input
        || app.screen().input_text(field)? != Some("Ada")
    {
        return Err("Resizing changed the compact form or lost its draft".into());
    }
    Ok(())
}

#[test]
fn resizing_tablet_contacts_to_compact_shows_a_usable_detail() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), 2);
    let mut app = tablet(dir.path());
    app.wait_for("Welcome to FluxMail")?;
    app.press("role:button[Contacts]")?;
    app.wait_for("Friend 001")?;
    app.press("role:button[Friend 001 friend1@example.org]")?;
    app.wait_for("Private note 1")?;
    app.set_viewport(Size::new(px(500.0), px(768.0)))?;
    app.wait_until(
        "the card shown over the directory",
        Duration::from_secs(5),
        |screen| {
            screen
                .layout("role:button[Friend 001 friend1@example.org]")
                .ok()
                .flatten()
                .is_none_or(|layout| layout.hidden)
        },
    )?;
    app.wait_for("Private note 1")?;
    let edit = "role:button[Edit contact…]";
    let button = app
        .screen()
        .layout(edit)?
        .ok_or("compact contact detail has no Edit action")?
        .bounds;
    if button.size.width.0 <= 0.0 || button.origin.x.0 + button.size.width.0 > 500.0 {
        return Err(format!("compact contact detail is unusable: {button:?}"));
    }
    app.back()?;
    app.wait_for_gone("Private note 1", Duration::from_secs(5))?;
    app.wait_for("Friend 001")?;
    Ok(())
}
