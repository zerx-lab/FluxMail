#![cfg(test)]

//! Real workbench, temporary local database, no real mail accounts or network.
#[path = "contacts/review.rs"]
mod review;
#[path = "contacts/roster.rs"]
mod roster;

use fluxmail_engine::{ContactState, Storage, StoredContact};
use fluxmail_proto::{Contact, ContactAddress, ContactEmail, ContactFields, ContactId};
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

const GONE: Duration = Duration::from_secs(5);

#[test]
fn the_sidebar_has_one_selection_which_moves_between_its_groups() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path(), false);
    for place in [
        "All contacts",
        "Mail history",
        "On this device",
        "Favorites",
    ] {
        let row = format!("id:pane-sidebar >> role:button[{place}]");
        app.press(&row).unwrap();
        app.wait_until("the selection on the row", GONE, |screen| {
            let frame = |selector: &str| screen.layout(selector).ok().flatten().map(|l| l.bounds);
            frame("id:sidebar-selection").is_some_and(|fill| Some(fill) == frame(&row))
        })
        .unwrap();
    }
}

fn database(dir: &Path) -> SqliteStorage {
    SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap()
}

fn clipboard_is(app: &Headless, expected: Option<&str>) -> Result<(), String> {
    if app.screen().clipboard() != expected {
        return Err("the clipboard did not contain the expected selection".to_owned());
    }
    Ok(())
}

/// Keeps each card as a saved contact of this device.
fn save(dir: &Path, cards: impl IntoIterator<Item = ContactFields>) {
    let mut db = database(dir);
    for (n, fields) in cards.into_iter().enumerate() {
        db.insert_contact(&StoredContact {
            contact: Contact {
                id: ContactId::new(0),
                fields,
                uid: format!("saved-{n}"),
                collected: false,
                uses: 0,
                last_used: None,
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

fn create_group(app: &mut Headless, name: &str) -> Result<(), String> {
    app.press("role:button[More contact actions]")?;
    app.press("New group…")?;
    app.wait_for("label:Group name")?;
    app.type_text("label:Group name", name)?;
    app.press("role:button[Create group]")?;
    app.wait_for(&format!("role:button[{name}]"))
}

fn preview_vcard(app: &mut Headless, path: &Path) -> Result<(), String> {
    app.on_open_dialog(vec![path.to_owned()])?;
    app.press("role:button[More contact actions]")?;
    app.press("Import vCard…")?;
    app.wait_for("role:button[Choose file…]")?;
    app.press("role:button[Choose file…]")
}

#[test]
fn vcard_preview_keeps_local_edits_unless_replacement_is_enabled() -> Result<(), String> {
    let dir = tempdir().unwrap();
    save(
        dir.path(),
        [ContactFields {
            name: "Local Ada".to_owned(),
            notes: "Local note".to_owned(),
            ..ContactFields::default()
        }],
    );
    let path = dir.path().join("people.vcf");
    let file = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:saved-0\r\nFN:Imported Ada\r\nEND:VCARD\r\n\
        BEGIN:VCARD\r\nVERSION:4.0\r\nUID:new\r\nFN:New Bob\r\nEND:VCARD\r\n";
    std::fs::write(&path, file).unwrap();
    let mut app = open(dir.path(), false);
    app.wait_for("Local note")?;
    preview_vcard(&mut app, &path)?;
    app.wait_for("text:1 new · 1 with changes to local entries")?;
    app.wait_for("text:Affected entries include Local Ada")?;
    if database(dir.path()).contacts(&[]).unwrap().len() != 1 {
        return Err("preview wrote a card before confirmation".to_owned());
    }
    app.press("role:button[Cancel]")?;
    app.wait_for_gone("role:button[Add new entries]", GONE)?;
    if database(dir.path()).contacts(&[]).unwrap().len() != 1 {
        return Err("canceling the preview imported a card".to_owned());
    }

    preview_vcard(&mut app, &path)?;
    app.wait_for("role:button[Add new entries]")?;
    app.press("role:button[Add new entries]")?;
    app.wait_for("id:pane-mailbox >> text:New Bob")?;
    app.wait_for("Local note")?;
    preview_vcard(&mut app, &path)?;
    app.wait_for("text:0 new · 1 with changes to local entries")?;
    app.press("role:switch[Replace matching local entries]")?;
    // A later edit of the picked file must not swap in unreviewed data.
    std::fs::write(&path, file.replace("Imported Ada", "Unreviewed")).unwrap();
    app.press("role:button[Import and replace]")?;
    app.wait_for("id:pane-mailbox >> text:Imported Ada")?;
    app.wait_for_gone("Local note", GONE)?;
    if database(dir.path()).contacts(&[]).unwrap().len() != 2 {
        return Err("replacing the matching card changed the contact count".to_owned());
    }
    Ok(())
}

#[test]
fn vcard_preview_rejects_conflicting_versions_and_stays_open_to_retry() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("conflict.vcf");
    let card = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:same\r\nFN:Ada\r\nEND:VCARD\r\n";
    std::fs::write(&path, format!("{card}{}", card.replace("Ada", "Bob"))).unwrap();
    let mut app = open(dir.path(), false);
    app.wait_for("No contacts yet")?;
    preview_vcard(&mut app, &path)?;
    app.wait_for("text:/The same vCard ID/")?;
    if !database(dir.path()).contacts(&[]).unwrap().is_empty() {
        return Err("a file with conflicting versions was partially imported".to_owned());
    }
    std::fs::write(&path, card).unwrap();
    app.press("role:button[Choose file…]")?;
    app.wait_for("role:button[Add new entries]")?;
    app.press("role:button[Add new entries]")?;
    app.wait_for("id:pane-mailbox >> text:Ada")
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

fn seed_shared_addresses(dir: &Path) {
    let card = |name: &str, addresses: &[&str]| ContactFields {
        name: name.to_owned(),
        emails: addresses
            .iter()
            .map(|address| ContactEmail {
                address: (*address).to_owned(),
                label: None,
            })
            .collect(),
        ..ContactFields::default()
    };
    save(
        dir,
        [
            card(
                "Ada",
                &[
                    "personal@example.org",
                    "team@example.org",
                    "home@example.org",
                ],
            ),
            card("Bea", &[" TEAM@EXAMPLE.ORG "]),
            card("Chris", &["home@example.org"]),
            card("Drew", &["otherteam@example.org"]),
        ],
    );
}

#[test]
fn shared_addresses_review_a_secondary_email_across_search_and_warn_before_deleting_all()
-> Result<(), String> {
    let dir = tempdir().unwrap();
    seed_shared_addresses(dir.path());
    let mut app = open(dir.path(), false);
    app.wait_for("id:pane-mailbox >> text:Drew")?;
    app.press("id:pane-sidebar >> role:button[Shared email addresses]")?;
    app.wait_for("role:button[Review matches for team@example.org]")?;
    app.wait_for("role:button[Review matches for home@example.org]")?;
    app.wait_for_gone("id:pane-mailbox >> text:Drew", GONE)?;
    app.type_text("label:Search contacts or recipients", "Ada")?;
    app.wait_for_gone("id:pane-mailbox >> text:Bea", GONE)?;
    app.wait_for("role:button[Review matches for team@example.org]")?;
    app.press("role:button[Review matches for team@example.org]")?;
    app.wait_for("text:Same address book · team@example.org")?;
    app.wait_for("id:pane-mailbox >> text:Bea")?;
    app.wait_for("id:pane-mailbox >> text:Ada")?;
    if app.screen().matches("id:pane-mailbox >> text:Chris")? {
        return Err("a different address leaked into the exact match list".to_owned());
    }
    app.press("role:button[Select contacts]")?;
    app.press("role:button[Select page]")?;
    app.wait_for("text:2 selected")?;
    app.answer_dialogs_myself();
    app.press("id:pane-mailbox >> role:button[Delete]")?;
    app.wait_until("review deleting all matches", GONE, |s| {
        !s.dialogs().is_empty()
    })?;
    if !app
        .pending_dialog()
        .unwrap()
        .message
        .as_deref()
        .is_some_and(|message| message.contains("remove every copy"))
    {
        return Err("deleting every matching card omitted the warning".to_owned());
    }
    app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))?;
    app.wait_for("text:2 selected")?;
    app.press("role:button[Done]")?;
    app.press("role:button[All shared addresses]")?;
    app.wait_for("id:pane-mailbox >> text:Chris")?;
    if database(dir.path()).contacts(&[]).unwrap().len() != 4 {
        return Err("reviewing matches altered the address book".to_owned());
    }
    Ok(())
}

#[test]
fn phone_shared_addresses_keep_the_full_secondary_email_in_the_button_name() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed_shared_addresses(dir.path());
    let mut app = open(dir.path(), true);
    app.wait_for("Drew")?;
    app.press("role:button[Address books]")?;
    app.press("role:menuitemradio[Shared email addresses]")?;
    let row = "role:button[Ada home@example.org · team@example.org]";
    app.wait_for(row)?;
    app.press(row)?;
    app.wait_for("role:button[Review matches for home@example.org]")?;
    app.press("role:button[Review matches for home@example.org]")?;
    app.wait_for("text:Same address book · home@example.org")?;
    app.wait_for("role:button[Chris home@example.org]")?;
    app.wait_for_gone("Bea", GONE)?;
    app.press("role:button[All shared addresses]")?;
    app.wait_for("Bea")
}

#[test]
fn shared_addresses_do_not_flag_mail_history_or_a_repeated_email_on_one_card() -> Result<(), String>
{
    let dir = tempdir().unwrap();
    seed(dir.path(), 1);
    let mut db = database(dir.path());
    let mut saved = db
        .contacts(&[])
        .unwrap()
        .into_iter()
        .find(|row| !row.contact.collected)
        .unwrap();
    for address in ["Friend0@EXAMPLE.ORG", "friend1@example.org"] {
        saved.contact.fields.emails.push(ContactEmail {
            address: address.to_owned(),
            label: None,
        });
    }
    if !db.update_contact(&saved).unwrap() {
        return Err("could not seed a repeated address".to_owned());
    }
    drop(db);
    let mut app = open(dir.path(), false);
    app.wait_for("Private note 0")?;
    app.press("id:pane-sidebar >> role:button[Shared email addresses]")?;
    app.wait_for("No shared email addresses")?;
    app.press("id:pane-sidebar >> role:button[All contacts]")?;
    app.wait_for("Private note 0")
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
fn a_department_edit_can_be_canceled_saved_searched_and_cleared() -> Result<(), String> {
    let dir = tempdir().unwrap();
    save(
        dir.path(),
        [ContactFields {
            name: "Ada".into(),
            organization: "Acme".into(),
            title: "Lead".into(),
            ..Default::default()
        }],
    );
    let mut app = open(dir.path(), false);
    app.wait_for("Lead · Acme")?;
    app.press("role:button[Edit contact…]")?;
    app.type_text("label:Department", "Research")?;
    app.on_dialog(|_| DialogAnswer::Press("Cancel".to_owned()));
    app.press_key("escape")?;
    if app.screen().input_text("label:Department")? != Some("Research") {
        return Err("Canceling discard lost the department".into());
    }
    app.press("role:button[Save contact]")?;
    app.wait_for("Lead · Research · Acme")?;
    if database(dir.path())
        .contacts(&["research".into()])
        .unwrap()
        .len()
        != 1
    {
        return Err("The saved department was not indexed".into());
    }
    app.press("role:button[Edit contact…]")?;
    app.type_text("label:Department", "x")?;
    app.press_key("Meta+a")?;
    app.press_key("backspace")?;
    app.press("role:button[Save contact]")?;
    app.wait_for("Lead · Acme")?;
    if !database(dir.path())
        .contacts(&["research".into()])
        .unwrap()
        .is_empty()
    {
        return Err("Clearing the department left it in search".into());
    }
    Ok(())
}

#[test]
fn colleagues_directory_filters_departments_and_job_titles_before_selection() -> Result<(), String>
{
    let dir = tempdir().unwrap();
    colleagues(dir.path());
    let mut app = open(dir.path(), false);
    app.wait_for("Ada private")?;
    app.press("id:pane-sidebar >> role:button[Find colleagues]")?;
    app.wait_for("role:button[Acme · Research]")?;
    app.type_text("label:Organization or department", "Acme research")?;
    app.type_text("label:Job title contains", "lead")?;
    app.press_key("enter")?;
    app.wait_for("On this device · Acme · Research · lead")?;
    app.wait_for("Lead · Research · Acme")?;
    app.wait_for_gone("role:button[Bea bea@example.org]", GONE)?;
    app.wait_for_gone("role:button[Dee dee@example.org]", GONE)?;
    app.press("role:button[Select contacts]")?;
    app.press_key("Meta+a")?;
    app.wait_for("text:1 selected")?;
    app.press("role:button[Change filters…]")?;
    app.wait_for("role:button[Acme · All departments]")?;
    app.press("role:button[Acme · All departments]")?;
    app.wait_for_gone("text:1 selected", GONE)?;
    app.wait_for("role:button[Cal cal@example.org]")?;
    app.press("role:button[Clear filters]")?;
    app.wait_for("role:button[Dee dee@example.org]")
}

fn colleagues(dir: &Path) {
    save(
        dir,
        [
            ("Ada", "Acme", "Research", "Lead"),
            ("Bea", "Acme", "Research", "Analyst"),
            ("Cal", "Acme", "Accounts", "Lead"),
            ("Dee", "Other", "Research", "Lead"),
        ]
        .into_iter()
        .map(|(name, org, department, title)| ContactFields {
            name: name.into(),
            organization: org.into(),
            department: Some(department.into()),
            title: title.into(),
            notes: format!("{name} private"),
            emails: vec![ContactEmail {
                address: format!("{}@example.org", name.to_lowercase()),
                label: None,
            }],
            ..Default::default()
        }),
    );
}

/// Two accounts and an address book belonging to the second. Neither
/// synthetic account has credentials.
fn review_work_addresses(dir: &Path, phone: bool) -> (Headless, fluxmail_proto::AccountId) {
    use fluxmail_engine::{BookState, ContactLink, StoredAddressBook};
    use fluxmail_proto::{ContactSource, EmailAddress, GmailSettings, NewAccount, ServerSettings};

    let mut db = database(dir);
    let mut account = |name: &str| {
        let (account, _) = db
            .insert_account_with_identity(&NewAccount {
                display_name: name.to_owned(),
                address: EmailAddress::parse(&format!("{name}@example.org")).unwrap(),
            })
            .unwrap();
        db.set_account_settings(account.id, &ServerSettings::Gmail(GmailSettings::default()))
            .unwrap();
        account.id
    };
    account("personal");
    let work = account("work");
    let book = "/team/";
    db.put_address_book(&StoredAddressBook {
        account: work,
        href: book.into(),
        name: "Team".into(),
        state: BookState::default(),
    })
    .unwrap();
    for name in ["Ada", "Bea"] {
        db.insert_contact(&StoredContact {
            contact: Contact {
                id: ContactId::new(0),
                fields: ContactFields {
                    name: name.into(),
                    organization: "Acme".into(),
                    department: Some("Research".into()),
                    emails: vec![ContactEmail {
                        address: format!("{}@example.org", name.to_lowercase()),
                        label: None,
                    }],
                    ..Default::default()
                },
                uid: format!("uid-{name}"),
                collected: false,
                uses: 0,
                last_used: None,
                source: Some(ContactSource {
                    account: work,
                    addressbook: "Team".into(),
                }),
            },
            members: None,
            link: Some(ContactLink {
                book: book.into(),
                href: format!("{book}{name}.vcf"),
                etag: Some("\"1\"".into()),
            }),
            vcard: None,
            state: ContactState::Clean,
        })
        .unwrap();
    }
    drop(db);

    let mut cfg = EngineConfig::new(nsh_app_fluxmail::test_root());
    cfg.data_dir = Some(dir.to_owned());
    if phone {
        cfg.environment.os = Os::Android;
        cfg.environment.idiom = Idiom::Phone;
        cfg.viewport = Size::new(px(360.0), px(640.0));
    } else {
        cfg.environment.os = Os::MacOs;
        cfg.environment.idiom = Idiom::Desktop;
        cfg.viewport = Size::new(px(1200.0), px(800.0));
    }
    let mut app = Headless::start(cfg).unwrap();
    let contacts = "role:tab[Contacts]";
    app.wait_for(contacts).unwrap();
    app.press(contacts).unwrap();
    app.wait_for("role:button[Ada ada@example.org]").unwrap();
    app.press("role:button[Select contacts]").unwrap();
    app.press("role:button[Select page]").unwrap();
    app.wait_for("text:2 selected").unwrap();
    app.press("role:button[Write to selected]").unwrap();
    app.wait_for("role:button[From work@example.org]").unwrap();
    app.wait_for("Choose To or Bcc to open a draft. Nothing is sent yet.")
        .unwrap();
    (app, work)
}

#[test]
fn selected_coworkers_use_their_own_account_and_only_the_reviewed_to_or_bcc_field() {
    for blind in [false, true] {
        let dir = tempdir().unwrap();
        let phone = blind;
        let (mut app, work) = review_work_addresses(dir.path(), phone);
        let submit = "role:button[Open draft]";
        assert!(app.screen().accessibility_state(submit).unwrap().disabled);
        app.press("role:button[From work@example.org]").unwrap();
        app.wait_for("role:menuitemradio[work@example.org]")
            .unwrap();
        assert!(
            !app.screen()
                .matches("role:menuitemradio[personal@example.org]")
                .unwrap()
        );
        app.press("role:menuitemradio[work@example.org]").unwrap();
        app.press(if blind {
            "role:radio[Bcc]"
        } else {
            "role:radio[To]"
        })
        .unwrap();
        app.press(submit).unwrap();
        app.wait_for("label:Subject").unwrap();
        assert!(database(dir.path()).outbox(None).unwrap().is_empty());
        if phone {
            // Both offline accounts should still have their sign-in notices
            // after the review. Dismiss them before opening the save menu.
            for _ in 0..2 {
                let notice = "role:button[Dismiss notification]";
                app.wait_for(notice).unwrap();
                app.press(notice).unwrap();
            }
        }
        app.type_text("label:Subject", "Progress").unwrap();
        if phone {
            app.press("role:button[More message actions]").unwrap();
            app.press("role:menuitem[Save draft]").unwrap();
        } else {
            app.press("role:button[Save draft]").unwrap();
        }
        app.wait_for("Draft saved").unwrap();
        drop(app);
        let db = database(dir.path());
        let drafts = db.outbox(None).unwrap();
        assert_eq!(drafts.len(), 1);
        let item = &drafts.first().unwrap().item;
        assert_eq!(item.account, work);
        assert_eq!(item.kind, fluxmail_proto::OutboxKind::SaveDraft);
        assert_eq!(item.to.len(), if blind { 0 } else { 2 });
        let raw = db.outbox_raw(item.id).unwrap().unwrap();
        let parsed = mail_parser::MessageParser::default().parse(&raw).unwrap();
        assert_eq!(parsed.bcc().is_some(), blind);
        assert!(parsed.cc().is_none());
        let mail = String::from_utf8_lossy(&raw);
        assert!(mail.contains("ada@example.org") && mail.contains("bea@example.org"));
        assert!(mail.contains("work@example.org") && !mail.contains("personal@example.org"));
    }
}

#[test]
fn selected_coworkers_need_fresh_approval_after_an_address_or_sender_changes() {
    for sender in [false, true] {
        let dir = tempdir().unwrap();
        let (mut app, work) = review_work_addresses(dir.path(), false);
        app.press("role:radio[To]").unwrap();
        let mut db = database(dir.path());
        if sender {
            let identity = db.identities(Some(work)).unwrap().pop().unwrap();
            assert!(db.delete_identity(identity.id).unwrap());
        } else {
            let mut person = db.contacts(&[]).unwrap().pop().unwrap();
            person.contact.fields.emails.first_mut().unwrap().address =
                "changed@example.org".into();
            assert!(db.update_contact(&person).unwrap());
        }
        drop(db);
        let submit = "role:button[Open draft]";
        app.press(submit).unwrap();
        if sender {
            app.wait_for("The sender changed. Choose a sending address again.")
                .unwrap();
            // The engine provisions a new default when the last identity
            // disappears. Even its identical address needs fresh approval.
            app.wait_for("role:button[From Choose a sender]").unwrap();
            assert_eq!(
                database(dir.path()).identities(Some(work)).unwrap().len(),
                1
            );
        } else {
            app.wait_for("text:/The contact details changed/").unwrap();
            app.wait_for("text:changed@example.org").unwrap();
        }
        assert!(app.screen().accessibility_state(submit).unwrap().disabled);
        assert!(!app.screen().matches("label:Subject").unwrap());
        assert!(database(dir.path()).outbox(None).unwrap().is_empty());
    }
}

#[test]
fn phone_colleagues_directory_cancels_and_opens_only_the_selected_department() -> Result<(), String>
{
    let dir = tempdir().unwrap();
    colleagues(dir.path());
    let mut app = open(dir.path(), true);
    let ada = "role:button[Ada ada@example.org]";
    app.wait_for(ada)?;
    app.press("role:button[Address books]")?;
    app.press("role:menuitemradio[Find colleagues]")?;
    app.wait_for("role:button[Acme · Accounts]")?;
    app.back()?;
    app.wait_for_gone("label:Organization or department", GONE)?;
    app.wait_for(ada)?;
    app.press("role:button[Address books]")?;
    app.press("role:menuitemradio[Find colleagues]")?;
    app.wait_for("role:button[Acme · Accounts]")?;
    app.press("role:button[Acme · Accounts]")?;
    app.wait_for("role:button[Change filters…]")?;
    app.wait_for_gone(ada, GONE)?;
    app.press("role:button[Cal cal@example.org]")?;
    app.wait_for("Cal private")?;
    app.back()?;
    app.wait_for("On this device · Acme · Accounts")
}

#[test]
fn a_rows_context_menu_favorites_and_deletes_that_contact() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), 2);
    let mut app = open(dir.path(), false);
    app.wait_for("Private note 0")?;
    // Friend 000 is shown; the menu is about the row under the pointer.
    let other = "id:pane-mailbox >> text:Friend 001";
    app.right_click(other)?;
    app.press("role:menuitem[Add to favorites]")?;
    app.press("role:button[Favorites]")?;
    app.wait_for_gone("id:pane-mailbox >> text:Friend 000", GONE)?;
    app.wait_for(other)?;
    // The question comes once the card it is about has been read.
    app.answer_dialogs_myself();
    app.right_click(other)?;
    app.press("role:menuitem[Delete contact]")?;
    app.wait_until("the question", GONE, |screen| !screen.dialogs().is_empty())?;
    app.answer_dialog(DialogAnswer::Press("Delete contact".to_owned()))?;
    app.wait_for("No favorites yet")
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

    // The confirmation opens only after the asynchronous card review.
    app.answer_dialogs_myself();
    app.press("id:pane-mailbox >> role:button[Delete]")?;
    app.wait_until("review batch deletion", GONE, |s| !s.dialogs().is_empty())?;
    app.answer_dialog(DialogAnswer::Press("Delete".to_owned()))?;
    app.wait_for_gone(&row(4), Duration::from_secs(5))?;
    app.wait_for_gone(&row(3), Duration::from_secs(5))?;
    app.wait_for("role:button[Select contacts]")?;
    app.wait_for(&row(2))
}

#[test]
fn batch_delete_keeps_all_contacts_and_the_selection_if_one_note_changed() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), 2);
    let mut app = open(dir.path(), false);
    app.wait_for("Private note 0")?;
    app.press("role:button[Select contacts]")?;
    app.press("role:button[Select page]")?;
    app.wait_for("text:3 selected")?;
    app.answer_dialogs_myself();
    app.press("id:pane-mailbox >> role:button[Delete]")?;
    app.wait_until("review batch deletion", GONE, |s| !s.dialogs().is_empty())?;

    let mut db = database(dir.path());
    let mut changed = db
        .contacts(&[])
        .unwrap()
        .into_iter()
        .find(|card| card.contact.fields.name == "Friend 001")
        .unwrap();
    changed.contact.fields.notes = "Changed while reviewing".to_owned();
    if !db.update_contact(&changed).unwrap() {
        return Err("could not change the contact while confirming".to_owned());
    }
    app.answer_dialog(DialogAnswer::Press("Delete".to_owned()))?;
    app.wait_for("text:/Nothing was deleted/")?;
    app.wait_for("text:3 selected")?;
    let all = db.contacts(&[]).unwrap();
    if all.len() != 3 || !all.contains(&changed) || !db.forgotten_addresses().unwrap().is_empty() {
        return Err("stale confirmation removed a contact or forgot its address".to_owned());
    }
    Ok(())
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
fn selecting_all_reaches_past_the_engines_largest_page() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), 519);
    let mut app = open(dir.path(), false);
    app.wait_for("Private note 0")?;
    app.press("role:button[Select contacts]")?;
    app.press("role:button[Select all 520]")?;
    app.wait_for("text:520 selected")
}

#[test]
fn saving_after_the_card_changed_elsewhere_keeps_both_edits() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), 1);
    let mut app = open(dir.path(), false);
    app.wait_for("Private note 0")?;
    app.press("role:button[Edit contact…]")?;
    app.type_text("label:Organization", "Analytical Engines")?;

    let mut db = database(dir.path());
    let mut card = db
        .contacts(&[])
        .unwrap()
        .into_iter()
        .find(|card| card.contact.fields.name == "Friend 000")
        .unwrap();
    card.contact.fields.title = "Countess".to_owned();
    if !db.update_contact(&card).unwrap() {
        return Err("the card was not there to change".into());
    }

    app.press("role:button[Save contact]")?;
    app.wait_for_gone("role:button[Save contact]", GONE)?;
    app.wait_for("Countess · Analytical Engines")
}

#[test]
fn a_contact_created_in_a_group_joins_it() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), 1);
    let mut app = open(dir.path(), false);
    app.wait_for("Private note 0")?;
    create_group(&mut app, "Reviewers")?;
    app.press("role:button[Reviewers]")?;
    app.wait_for("No members yet")?;
    app.press("role:button[New contact…]")?;
    app.type_text("label:Display name", "Ada Lovelace")?;
    app.press("role:button[Save contact]")?;
    app.wait_for_gone("role:button[Save contact]", GONE)?;
    app.wait_for("id:pane-mailbox >> text:Ada Lovelace")?;
    if app.screen().matches("id:pane-mailbox >> text:Friend 000")? {
        return Err("the list left the group".into());
    }
    Ok(())
}

#[test]
fn a_local_group_uses_only_the_reviewed_department_and_keeps_missing_email_members()
-> Result<(), String> {
    let dir = tempdir().unwrap();
    colleagues(dir.path());
    let mut db = database(dir.path());
    let mut bea = db.contacts(&["bea".to_owned()]).unwrap().remove(0);
    bea.contact.fields.emails.clear();
    db.update_contact(&bea).unwrap();
    drop(db);
    let mut app = open(dir.path(), false);
    app.wait_for("Ada private")?;
    app.press("id:pane-sidebar >> role:button[Find colleagues]")?;
    app.wait_for("role:button[Acme · Research]")?;
    app.press("role:button[Acme · Research]")?;
    app.wait_for("On this device · Acme · Research")?;
    app.wait_for("id:pane-mailbox >> text:Bea")?;
    app.press("role:button[Select contacts]")?;
    app.press("role:button[Select page]")?;
    app.wait_for("text:2 selected")?;
    app.press("role:button[More actions]")?;
    app.press("role:menuitem[Create local group…]")?;
    app.wait_for("No usable email · 1. You can include them, but the group needs their addresses before you can write to everyone.")?;
    app.type_text("label:Group name", "Research circle")?;
    app.press("role:button[Create group]")?;
    app.wait_for("role:button[Research circle]")?;
    app.press("role:button[Research circle]")?;
    app.wait_for("id:pane-mailbox >> text:Bea")?;
    app.wait_for("id:pane-mailbox >> text:Ada")?;
    let groups = database(dir.path()).contact_groups().unwrap();
    let group = groups.first().ok_or("missing group")?;
    if group.contact.source.is_some() || group.members.as_ref().map(Vec::len) != Some(2) {
        return Err("The local group changed the selected scope".into());
    }
    Ok(())
}

#[test]
fn creating_a_group_stops_on_changed_members_without_losing_the_selection() -> Result<(), String> {
    let dir = tempdir().unwrap();
    colleagues(dir.path());
    let mut app = open(dir.path(), false);
    app.wait_for("Ada private")?;
    app.press("role:button[Select contacts]")?;
    app.press("role:button[Select page]")?;
    app.wait_for("text:4 selected")?;
    app.press("id:pane-mailbox >> role:button[Add to group]")?;
    app.wait_for("label:Group name")?;
    app.type_text("label:Group name", "Project")?;
    let mut db = database(dir.path());
    let mut ada = db.contacts(&["ada".to_owned()]).unwrap().remove(0);
    ada.contact.fields.title = "Moved".into();
    db.update_contact(&ada).unwrap();
    app.press("role:button[Create group]")?;
    app.wait_for("A contact changed, disappeared or shares a card ID. Check the selection before creating the group.")?;
    if !db.contact_groups().unwrap().is_empty()
        || app.screen().input_text("label:Group name")? != Some("Project")
    {
        return Err("A changed contact created a group or discarded the review".into());
    }
    app.press("role:button[Cancel]")?;
    app.wait_for("text:4 selected")
}

#[test]
fn a_group_that_holds_one_of_the_chosen_takes_the_others() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), 2);
    let mut app = open(dir.path(), false);
    app.wait_for("Private note 0")?;
    create_group(&mut app, "Reviewers")?;
    app.press("role:button[More contact actions]")?;
    app.press("Add selected contact to a group…")?;
    app.wait_for("role:option[Reviewers]")?;
    app.press("role:option[Reviewers]")?;
    app.wait_for_gone("role:option[Reviewers]", GONE)?;

    let other = "id:pane-mailbox >> text:Friend 001";
    app.hold_keys("shift", true)?;
    app.press(other)?;
    app.hold_keys("shift", false)?;
    app.wait_for("text:2 selected")?;
    app.press("id:pane-mailbox >> role:button[Add to group]")?;
    app.wait_for("role:option[Reviewers]")?;
    app.press("role:option[Reviewers]")?;
    app.wait_for_gone("role:option[Reviewers]", GONE)?;
    app.press("role:button[Reviewers]")?;
    app.wait_for_gone("id:pane-mailbox >> text:Past recipient", GONE)?;
    app.wait_for("id:pane-mailbox >> text:Friend 000")?;
    app.wait_for(other)
}

#[test]
fn turning_pages_keeps_the_pressed_button() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), 240);
    let mut app = open(dir.path(), false);
    let next = "role:button[Next page]";
    app.wait_for("text:1–80 / 241")?;
    let button = app.screen().id(next)?;
    for range in ["81–160", "161–240"] {
        app.press(next)?;
        app.wait_for(&format!("text:{range} / 241"))?;
        // A button made again would have lost the keyboard's focus.
        if app.screen().id(next)? != button {
            return Err(format!("the pager was replaced on the way to {range}"));
        }
    }
    Ok(())
}

#[test]
fn letters_head_their_own_names_and_only_in_name_order() -> Result<(), String> {
    let dir = tempdir().unwrap();
    save(
        dir.path(),
        ('A'..='Z').flat_map(|letter| {
            (0..3).map(move |n| ContactFields {
                name: format!("{letter}x Person {n}"),
                ..ContactFields::default()
            })
        }),
    );
    let mut app = open(dir.path(), false);
    let header = |letter: char| format!("id:pane-mailbox >> text:{letter}");
    let first = |letter: char| format!("id:pane-mailbox >> text:{letter}x Person 0");
    app.wait_for(&header('A'))?;
    app.wait_for(&first('A'))?;

    let last = "id:pane-mailbox >> text:Zx Person 2";
    for _ in 0..4 {
        if app.screen().matches(last)? {
            break;
        }
        app.scroll("id:pane-mailbox", px(10_000.0))?;
    }
    app.wait_for(last)?;
    app.wait_for(&header('Z'))?;
    let top = |selector: &str| -> Result<f32, String> {
        let layout = app.screen().layout(selector)?.ok_or("not laid out")?;
        Ok(layout.bounds.origin.y.0)
    };
    let gap = top(&first('Z'))? - top(&header('Z'))?;
    if !(0.0..60.0).contains(&gap) {
        return Err(format!("the letter Z is {gap} above its first name"));
    }
    // A reused row must not keep the letter it had at the top.
    for letter in 'A'..='M' {
        if app.screen().matches(&header(letter))? != app.screen().matches(&first(letter))? {
            return Err(format!("the letter {letter} is away from its names"));
        }
    }

    app.press("role:button[Sort contacts]")?;
    app.press("role:menuitemradio[Recently contacted]")?;
    app.wait_until("no letters", GONE, |screen| {
        ('A'..='Z').all(|letter| screen.matches(&header(letter)) == Ok(false))
    })
}

#[test]
fn copying_unique_addresses_stays_direct_and_includes_collected_contacts() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), 1);
    let mut app = open(dir.path(), false);
    app.wait_for("Private note 0")?;
    app.press("role:button[Select contacts]")?;
    app.press("role:button[Select page]")?;
    app.wait_for("text:2 selected")?;
    app.press("role:button[More actions]")?;
    app.press("role:menuitem[Copy email addresses]")?;
    app.wait_for("Copied")?;
    clipboard_is(&app, Some("friend0@example.org, friend1@example.org"))?;
    app.wait_for("text:2 selected")
}

#[test]
fn copying_selected_addresses_reviews_duplicates_and_missing_addresses() -> Result<(), String> {
    let dir = tempdir().unwrap();
    save(
        dir.path(),
        [
            ("Ada", Some("Ada@EXAMPLE.ORG")),
            ("Alias", Some("ada@example.org")),
            ("Phone only", None),
        ]
        .map(|(name, email)| ContactFields {
            name: name.to_owned(),
            emails: email
                .into_iter()
                .map(|address| ContactEmail {
                    address: address.to_owned(),
                    label: None,
                })
                .collect(),
            ..ContactFields::default()
        }),
    );
    let mut app = open(dir.path(), false);
    app.wait_for("id:pane-mailbox >> text:Ada")?;
    let original = app.screen().clipboard().map(str::to_owned);
    app.press("role:button[Select contacts]")?;
    app.press("role:button[Select page]")?;
    app.wait_for("text:3 selected")?;
    for confirm in [false, true] {
        app.press("role:button[More actions]")?;
        app.press("role:menuitem[Copy email addresses]")?;
        app.wait_for("text:Recipients: 1 · Duplicates skipped: 1")?;
        app.wait_for("text:/without a usable email address will be skipped/")?;
        clipboard_is(&app, original.as_deref())?;
        app.press(if confirm {
            "role:button[Copy] >> nth=0"
        } else {
            "role:button[Cancel]"
        })?;
        app.wait_for_gone("text:Recipients: 1 · Duplicates skipped: 1", GONE)?;
    }
    app.wait_for("Copied")?;
    clipboard_is(&app, Some("Ada@example.org"))
}

#[test]
fn copying_selected_addresses_rechecks_an_offscreen_contact_before_and_during_review()
-> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), 81);
    let mut app = open(dir.path(), false);
    app.wait_for("Private note 0")?;
    app.press("role:button[Select contacts]")?;
    app.press("id:pane-mailbox >> text:Friend 000")?;
    app.wait_for("text:1 selected")?;
    app.press("role:button[Next page]")?;
    app.wait_for("id:pane-mailbox >> text:Friend 080")?;
    app.press("id:pane-mailbox >> text:Friend 080")?;
    app.wait_for("text:2 selected")?;

    let mut db = database(dir.path());
    let mut first = db
        .contacts(&[])
        .unwrap()
        .into_iter()
        .find(|row| row.contact.fields.name == "Friend 000")
        .unwrap();
    let original = app.screen().clipboard().map(str::to_owned);
    first.contact.fields.emails.first_mut().unwrap().address = "updated@example.org".to_owned();
    if !db.update_contact(&first).unwrap() {
        return Err("could not update the offscreen contact".to_owned());
    }
    app.press("role:button[More actions]")?;
    app.press("role:menuitem[Copy email addresses]")?;
    app.wait_for("text:/The contact details changed/")?;
    app.wait_for("text:updated@example.org")?;
    clipboard_is(&app, original.as_deref())?;

    first.contact.fields.emails.first_mut().unwrap().address = "latest@example.org".to_owned();
    if !db.update_contact(&first).unwrap() {
        return Err("could not change the address while reviewing".to_owned());
    }
    app.press("role:button[Copy] >> nth=0")?;
    app.wait_for("text:latest@example.org")?;
    clipboard_is(&app, original.as_deref())?;
    app.press("role:button[Copy] >> nth=0")?;
    app.wait_for("Copied")?;
    clipboard_is(&app, Some("latest@example.org, friend80@example.org"))
}

#[test]
fn copying_selected_addresses_stops_if_a_contact_was_removed() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), 2);
    let mut app = open(dir.path(), false);
    app.wait_for("Private note 0")?;
    app.press("role:button[Select contacts]")?;
    app.press("role:button[Select page]")?;
    app.wait_for("text:3 selected")?;
    let original = app.screen().clipboard().map(str::to_owned);
    let mut db = database(dir.path());
    let removed = db
        .contacts(&[])
        .unwrap()
        .into_iter()
        .find(|row| row.contact.fields.name == "Friend 001")
        .unwrap();
    db.delete_contact(removed.contact.id).unwrap();
    app.press("role:button[More actions]")?;
    app.press("role:menuitem[Copy email addresses]")?;
    app.wait_for("text:/A selected contact is no longer available/")?;
    clipboard_is(&app, original.as_deref())?;
    app.wait_for("text:3 selected")
}

#[test]
fn copying_addresses_asks_which_one_of_several_and_says_it_is_done() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let email = |address: &str| ContactEmail {
        address: address.to_owned(),
        label: None,
    };
    save(
        dir.path(),
        [ContactFields {
            name: "Ada".to_owned(),
            emails: vec![email("ada@work.example"), email("ada@home.example")],
            ..ContactFields::default()
        }],
    );
    let mut app = open(dir.path(), false);
    app.wait_for("id:pane-mailbox >> text:Ada")?;
    app.press("role:button[Select contacts]")?;
    app.press("role:button[Select page]")?;
    app.wait_for("text:1 selected")?;
    app.press("role:button[More actions]")?;
    app.press("role:menuitem[Copy email addresses]")?;
    app.wait_for("role:button[Email address for Ada]")?;
    app.press("role:button[Email address for Ada]")?;
    app.press("role:menuitemradio[ada@home.example]")?;
    app.wait_for("role:button[Email address for Ada, ada@home.example]")?;
    // The card behind the dialog has a Copy button for each address; the
    // dialog's comes first.
    app.press("role:button[Copy] >> nth=0")?;
    app.wait_for_gone("role:button[Email address for Ada, ada@home.example]", GONE)?;
    app.wait_for("Copied")?;
    if app.screen().clipboard() != Some("ada@home.example") {
        return Err(format!("copied {:?}", app.screen().clipboard()));
    }
    Ok(())
}

#[test]
fn a_card_names_its_postal_address_and_lists_its_categories() -> Result<(), String> {
    let dir = tempdir().unwrap();
    save(
        dir.path(),
        [ContactFields {
            name: "Ada".to_owned(),
            addresses: vec![ContactAddress {
                label: Some("Cabin".to_owned()),
                locality: "Porlock".to_owned(),
                ..ContactAddress::default()
            }],
            categories: vec!["Climbing".to_owned()],
            ..ContactFields::default()
        }],
    );
    let mut app = open(dir.path(), false);
    app.wait_for("Porlock")?;
    app.wait_for("Cabin")?;
    app.wait_for("Climbing")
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
fn exporting_a_contact_replaces_a_file_privately_without_other_cards() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), 2);
    let path = dir.path().join("selected.vcf");
    std::fs::write(&path, "previous").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    let mut app = open(dir.path(), false);
    app.wait_for("Private note 0")?;
    app.on_save_dialog(Some(path.clone()))?;
    app.press("role:button[More contact actions]")?;
    app.press("role:menuitem[Export selected contact…]")?;
    app.wait_for("vCard file saved")?;
    let text = std::fs::read_to_string(&path).unwrap();
    if !text.contains("NOTE:Private note 0")
        || text.contains("Private note 1")
        || text.matches("BEGIN:VCARD").count() != 1
    {
        return Err("the selected vCard export included the wrong details".to_owned());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let permissions = std::fs::metadata(&path).unwrap().permissions();
        if permissions.mode() & 0o777 != 0o600 {
            return Err("a private contact export retained shared permissions".to_owned());
        }
    }
    Ok(())
}

#[test]
fn phone_vcard_copy_warns_once_per_attempt_and_excludes_collected_contacts_from_all()
-> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), 2);
    let mut app = open(dir.path(), true);
    app.wait_for("Friend 000")?;
    let original = app.screen().clipboard().map(str::to_owned);
    app.answer_dialogs_myself();
    for (attempt, button) in ["Cancel", "Copy"].into_iter().enumerate() {
        app.press("role:button[More contact actions]")?;
        app.press("role:menuitem[Copy saved contacts and groups as vCard]")?;
        app.wait_until("review copying private contacts", GONE, |screen| {
            screen.dialogs().len() > attempt
        })?;
        let question = app.pending_dialog().unwrap();
        if question.title.as_deref() != Some("Copy all saved contacts and groups as vCards?")
            || !question
                .message
                .as_deref()
                .is_some_and(|text| text.contains("private notes"))
        {
            return Err("the clipboard warning did not describe its scope and contents".to_owned());
        }
        clipboard_is(&app, original.as_deref())?;
        app.answer_dialog(DialogAnswer::Press(button.to_owned()))?;
    }
    app.wait_for("Copied")?;
    let cards = app.screen().clipboard().unwrap_or_default();
    if !cards.contains("NOTE:Private note 0")
        || !cards.contains("NOTE:Private note 1")
        || cards.contains("friend2@example.org")
        || cards.matches("BEGIN:VCARD").count() != 2
        || app.screen().dialogs().len() != 2
    {
        return Err(
            "copy all did not copy exactly the saved contacts after confirmation".to_owned(),
        );
    }
    Ok(())
}

#[test]
fn phone_vcard_copy_names_the_selected_count_and_never_exports_the_whole_book() -> Result<(), String>
{
    let dir = tempdir().unwrap();
    seed(dir.path(), 3);
    let mut app = open(dir.path(), true);
    app.wait_for("Friend 000")?;
    app.press("role:button[Select contacts]")?;
    app.press("role:button[Friend 000 friend0@example.org]")?;
    app.press("role:button[Friend 001 friend1@example.org]")?;
    app.wait_for("text:2 selected")?;
    app.answer_dialogs_myself();
    app.press("role:button[More actions]")?;
    app.press("role:menuitem[Copy as vCard]")?;
    app.wait_until("review copying selected contacts", GONE, |s| {
        !s.dialogs().is_empty()
    })?;
    if app.pending_dialog().unwrap().title.as_deref() != Some("Copy 2 contacts as vCards?") {
        return Err("the clipboard warning did not name the selected count".to_owned());
    }
    app.answer_dialog(DialogAnswer::Press("Copy".to_owned()))?;
    app.wait_for("Copied")?;
    let cards = app.screen().clipboard().unwrap_or_default();
    if !cards.contains("NOTE:Private note 0")
        || !cards.contains("NOTE:Private note 1")
        || cards.matches("BEGIN:VCARD").count() != 2
        || app.screen().dialogs().len() != 1
    {
        return Err("copy selection did not respect the two reviewed contacts".to_owned());
    }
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

#[test]
fn removing_a_favorite_on_the_phone_keeps_its_card_open() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), 2);
    let mut app = open(dir.path(), true);
    let row = "role:button[Friend 000 friend0@example.org]";
    app.wait_for(row)?;
    app.press(row)?;
    app.wait_for("Private note 0")?;
    app.press("role:button[Add to favorites]")?;
    app.wait_for("role:button[Remove from favorites]")?;
    app.back()?;
    app.wait_for_gone("Private note 0", GONE)?;
    app.press("role:button[Address books]")?;
    app.press("role:menuitemradio[Favorites]")?;
    app.wait_for_gone("Friend 001", GONE)?;
    app.press(row)?;
    app.wait_for("Private note 0")?;
    app.press("role:button[Remove from favorites]")?;
    app.wait_for("role:button[Add to favorites]")?;
    // The emptied list answers meanwhile.
    if app
        .wait_for_gone("Private note 0", Duration::from_millis(500))
        .is_ok()
    {
        return Err("removing the favorite closed its card".into());
    }
    app.press("role:button[Add to favorites]")?;
    app.wait_for("role:button[Remove from favorites]")
}

#[test]
fn android_back_ends_a_selection_before_it_leaves_the_contacts() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), 2);
    let mut app = open(dir.path(), true);
    let row = "role:button[Friend 001 friend1@example.org]";
    app.wait_for(row)?;
    app.press("role:button[Select contacts]")?;
    app.press("role:button[Select page]")?;
    app.wait_for("text:3 selected")?;
    app.back()?;
    app.wait_for("role:button[Select contacts]")?;
    app.wait_for(row)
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
