#![cfg(test)]

//! Pins, set aside mail, muting, sender screening, the grouped inbox and row
//! swipes, driven through the real workbench, engine and SQLite cache.

use std::{
    path::Path,
    time::{Duration, SystemTime},
};

use fluxmail_engine::{MailboxRecord, NewMessage, Storage};
use fluxmail_proto::{
    Auth, Correspondent, EmailAddress, Endpoint, GmailSettings, GraphSettings, ImapSettings,
    MailboxId, MailboxRole, MessageFlags, MessageId, MessageScope, NewAccount, Pop3Retention,
    Pop3Settings, Screening, Search, SearchCriteria, SearchScope, Security, SenderDecision,
    ServerSettings,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::{
    Size,
    platform::{Idiom, Languages, Locale, Os},
    prelude::{point, px},
};
use nsh_engine::{Clock, EngineConfig};
use nsh_testing::{DialogAnswer, DragOptions, Headless, TouchAction, TouchPointer};
use tempfile::tempdir;

const GONE: Duration = Duration::from_secs(5);
const LIST: &str = "id:pane-mailbox";
const OWNER: &str = "owner@example.org";
const UNDO: &str = "role:button[Undo]";
const REFUSED: &str = "Couldn’t update the message";
/// The folders of an account beside its inbox.
const FOLDERS: [(MailboxRole, &str); 3] = [
    (MailboxRole::Archive, "Archive"),
    (MailboxRole::Junk, "Spam"),
    (MailboxRole::Trash, "Trash"),
];

fn start(data: &Path, phone: bool) -> Headless {
    Headless::start(config(data, phone)).unwrap()
}

fn config(data: &Path, phone: bool) -> EngineConfig {
    let (width, height) = if phone {
        (390.0, 844.0)
    } else {
        (1280.0, 820.0)
    };
    let mut config = EngineConfig {
        viewport: Size::new(px(width), px(height)),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    config.data_dir = Some(data.to_owned());
    config.environment.os = if phone { Os::Android } else { Os::MacOs };
    config.environment.idiom = if phone { Idiom::Phone } else { Idiom::Desktop };
    config
}

fn message(uid: u32, from: &str, subject: &str) -> NewMessage {
    NewMessage {
        uid,
        subject: subject.to_owned(),
        date: 1_710_000_000 + i64::from(uid),
        from: Some(Correspondent {
            name: None,
            address: from.to_owned(),
        }),
        flags: MessageFlags::default(),
        has_attachments: Some(false),
        raw: Some(
            format!("From: {from}\r\nSubject: {subject}\r\n\r\nBody of {subject}.").into_bytes(),
        ),
        ..NewMessage::default()
    }
}

fn open_db(data: &Path) -> SqliteStorage {
    SqliteStorage::open(&data.join("fluxmail.sqlite")).unwrap()
}

/// An account whose folders stay on the device, so filing needs no server,
/// with `messages` in its inbox.
fn seed(data: &Path, messages: Vec<NewMessage>) -> Vec<MessageId> {
    seed_account(data, &pop3(OWNER), messages)
}

fn pop3(username: &str) -> ServerSettings {
    let endpoint = |port| Endpoint {
        host: "127.0.0.1".to_owned(),
        port,
        security: Security::Tls,
    };
    ServerSettings::Pop3(Pop3Settings {
        incoming: endpoint(995),
        outgoing: endpoint(465),
        username: username.to_owned(),
        auth: Auth::Password,
        retention: Pop3Retention::Keep,
        sieve: None,
    })
}

fn seed_account(
    data: &Path,
    settings: &ServerSettings,
    messages: Vec<NewMessage>,
) -> Vec<MessageId> {
    let mut db = open_db(data);
    let inbox = add_account(&mut db, OWNER, settings, &FOLDERS)[0];
    fill(&mut db, inbox, messages)
}

/// Adds an account and gives its inbox, then its `folders`.
fn add_account(
    db: &mut SqliteStorage,
    address: &str,
    settings: &ServerSettings,
    folders: &[(MailboxRole, &str)],
) -> Vec<MailboxId> {
    let owner = db
        .insert_account_with_identity(&NewAccount {
            display_name: String::new(),
            address: EmailAddress::parse(address).unwrap(),
        })
        .unwrap()
        .0
        .id;
    db.set_account_settings(owner, settings).unwrap();
    [(MailboxRole::Inbox, "Inbox")]
        .iter()
        .chain(folders)
        .map(|(role, name)| {
            db.create_local_mailbox(owner, vec![(*name).to_owned()], *role)
                .unwrap()
                .mailbox
                .id
        })
        .collect()
}

fn fill(db: &mut SqliteStorage, folder: MailboxId, messages: Vec<NewMessage>) -> Vec<MessageId> {
    db.insert_messages(folder, messages)
        .unwrap()
        .added
        .into_iter()
        .map(|row| row.id)
        .collect()
}

/// `count` letters of one sender, "Letter 001" the oldest.
fn letters(count: u32) -> Vec<NewMessage> {
    (1..=count)
        .map(|uid| message(uid, "ada@friends.example", &format!("Letter {uid:03}")))
        .collect()
}

/// Runs `sql` on the database beside the app, as a trigger that refuses.
fn sql(data: &Path, sql: &str) {
    rusqlite::Connection::open(data.join("fluxmail.sqlite"))
        .unwrap()
        .execute_batch(sql)
        .unwrap();
}

/// Keeps the messages `which` names from leaving their folder.
fn refuse_moves(data: &Path, which: &str) {
    sql(
        data,
        &format!(
            "CREATE TRIGGER refuse_moves BEFORE UPDATE OF mailbox_id ON messages \
             WHEN {which} BEGIN SELECT RAISE(ABORT, 'refused'); END;"
        ),
    );
}

/// Which of `ids` lie in the folder of `role`.
fn count_in(data: &Path, ids: &[MessageId], role: MailboxRole) -> usize {
    let db = open_db(data);
    let folders: Vec<MailboxId> = db
        .mailboxes(None)
        .unwrap()
        .into_iter()
        .filter(|folder| folder.mailbox.role == role)
        .map(|folder| folder.mailbox.id)
        .collect();
    db.summaries(ids)
        .unwrap()
        .iter()
        .filter(|row| folders.contains(&row.mailbox))
        .count()
}

fn three(data: &Path) -> Vec<MessageId> {
    seed(
        data,
        vec![
            message(1, "ada@friends.example", "Oldest letter"),
            message(2, "ada@friends.example", "Middle letter"),
            message(3, "shop@offers.example", "Newest offer"),
        ],
    )
}

/// Two strangers wait beside one letter from a friend.
fn strangers(data: &Path) {
    let ids = seed(
        data,
        vec![
            message(1, "ada@friends.example", "Known letter"),
            message(2, "sam@new.example", "Hello from Sam"),
            message(3, "kim@new.example", "Hello from Kim"),
        ],
    );
    let mut db = open_db(data);
    db.set_sender_screening(Some(1)).unwrap();
    db.set_screening(&ids[1..], Screening::Held).unwrap();
}

fn check(condition: bool, expectation: &str) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(expectation.to_owned())
    }
}

/// Fails unless the row of `first` lies above the one of `second`.
fn above(app: &mut Headless, first: &str, second: &str) -> Result<(), String> {
    check(
        top(app, first) < top(app, second),
        &format!("{first} above {second}"),
    )
}

/// Fails while a view matches `selector`.
fn absent(app: &Headless, selector: &str) -> Result<(), String> {
    check(
        !app.screen().matches(selector)?,
        &format!("no {selector} on screen"),
    )
}

/// Takes the last command back. Its notice follows the command's answer,
/// which can come after the list changed.
fn undo(app: &mut Headless) -> Result<(), String> {
    app.wait_for(UNDO)?;
    app.press(UNDO)
}

/// Waits until the notice `text` shows, closing those over it: failures
/// queue behind an Undo and behind what failed before them.
fn notice(app: &mut Headless, text: &str) -> Result<(), String> {
    const CLOSE: &str = "role:button[Dismiss notification]";
    for _ in 0..12 {
        app.wait_until("a notice", GONE, |app| {
            app.matches(text).unwrap() || app.matches(CLOSE).unwrap()
        })?;
        if app.screen().matches(text)? {
            return Ok(());
        }
        app.press(CLOSE)?;
    }
    Err(format!("no notice says {text}"))
}

fn row(subject: &str) -> String {
    format!("{LIST} >> text:{subject}")
}

fn choose(app: &mut Headless, subject: &str, item: &str) -> Result<(), String> {
    app.right_click(&row(subject))?;
    app.press(&format!("role:menuitem[{item}]"))
}

fn top(app: &mut Headless, subject: &str) -> f32 {
    let layout = app.screen().layout(&row(subject)).unwrap().unwrap();
    layout.bounds.origin.y.0
}

fn swipe(app: &mut Headless, subject: &str, by: f32) -> Result<(), String> {
    app.drag(
        &row(subject),
        point(px(by), px(0.0)),
        DragOptions::default(),
    )
}

#[test]
fn a_pinned_message_leads_the_list_folds_away_and_undo_puts_it_back() -> Result<(), String> {
    let dir = tempdir().unwrap();
    three(dir.path());
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Oldest letter"))?;
    above(&mut app, "Newest offer", "Oldest letter")?;

    choose(&mut app, "Oldest letter", "Pin")?;
    app.wait_for("Pinned · 1")?;
    above(&mut app, "Oldest letter", "Newest offer")?;

    app.press("role:button[Pinned · 1]")?;
    app.wait_for_gone(&row("Oldest letter"), GONE)?;
    app.wait_for(&row("Newest offer"))?;
    app.press("role:button[Pinned · 1]")?;
    app.wait_for(&row("Oldest letter"))?;

    undo(&mut app)?;
    app.wait_for_gone("Pinned · 1", GONE)?;
    above(&mut app, "Newest offer", "Oldest letter")?;
    Ok(())
}

/// Junk has no avatar in its row or envelope, other mail has; the row can
/// still be dragged onto the reading pane.
#[test]
fn junk_shows_no_avatar_and_its_row_still_drags() -> Result<(), String> {
    const HANDLE: &str = "id:mail-row-handle >> nth=0";
    const AVATAR: &str = "id:envelope-avatar";
    let dir = tempdir().unwrap();
    {
        let mut db = open_db(dir.path());
        let folders = add_account(&mut db, OWNER, &pop3(OWNER), &FOLDERS);
        fill(
            &mut db,
            folders[0],
            vec![message(1, "ada@friends.example", "Wanted letter")],
        );
        fill(
            &mut db,
            folders[2],
            vec![
                message(2, "shop@offers.example", "Older offer"),
                message(3, "shop@offers.example", "Newest offer"),
            ],
        );
    }
    let mut app = start(dir.path(), false);
    let bounds = |app: &mut Headless, selector: &str| {
        app.screen()
            .layout(selector)?
            .map(|layout| layout.bounds)
            .ok_or_else(|| format!("no {selector}"))
    };

    app.wait_for(&row("Wanted letter"))?;
    let avatar = bounds(&mut app, HANDLE)?.size.width;
    let text = bounds(&mut app, &row("Wanted letter"))?.origin.x;
    app.press(&row("Wanted letter"))?;
    app.wait_for("Body of Wanted letter.")?;
    app.wait_for(AVATAR)?;

    app.press("role:tab[Spam]")?;
    app.wait_for(&row("Newest offer"))?;
    let column = bounds(&mut app, HANDLE)?.size.width;
    check(column.0 < avatar.0 / 2.0, "no room is kept for an avatar")?;
    let moved = bounds(&mut app, &row("Newest offer"))?.origin.x;
    check(moved < text, "the text starts further left")?;
    app.press(&row("Newest offer"))?;
    app.wait_for("Body of Newest offer.")?;
    absent(&app, AVATAR)?;

    let from = bounds(&mut app, "id:mail-row-handle >> nth=1")?.center();
    let pane = bounds(&mut app, "id:reader-split")?;
    let to = point(
        pane.origin.x + pane.size.width * 0.9,
        pane.origin.y + pane.size.height * 0.5,
    );
    app.drag(
        "id:mail-row-handle >> nth=1",
        point(to.x - from.x, to.y - from.y),
        DragOptions::default(),
    )?;
    app.wait_for("id:reader-beside")?;
    app.wait_for("Body of Older offer.")
}

#[test]
fn a_pin_beyond_the_loaded_page_still_leads_the_list() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let ids = seed(dir.path(), letters(120));
    open_db(dir.path()).set_pinned(&ids[..1], true).unwrap();
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Letter 001"))?;
    app.wait_for(&row("Letter 120"))?;
    above(&mut app, "Letter 001", "Letter 120")?;
    Ok(())
}

#[test]
fn set_aside_mail_leaves_the_inbox_for_its_own_place() -> Result<(), String> {
    let dir = tempdir().unwrap();
    three(dir.path());
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Middle letter"))?;
    app.press(&row("Middle letter"))?;
    app.wait_for("Body of Middle letter.")?;
    app.press_key("Meta+Shift+s")?;
    app.wait_for_gone(&row("Middle letter"), GONE)?;

    app.press("role:tab[Set aside]")?;
    app.wait_for(&row("Middle letter"))?;
    choose(&mut app, "Middle letter", "Move back to its list")?;
    app.wait_for_gone(&row("Middle letter"), GONE)?;
    app.press("role:tab[Inbox]")?;
    app.wait_for(&row("Middle letter"))?;
    Ok(())
}

#[test]
fn muting_marks_the_conversation_and_can_be_taken_back() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let ids = three(dir.path());
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Newest offer"))?;
    choose(&mut app, "Newest offer", "Mute conversation")?;
    app.wait_for("Conversation muted")?;
    let muted = |data: &Path| open_db(data).summaries(&ids[2..]).unwrap()[0].muted;
    check(muted(dir.path()), "the conversation is stored as muted")?;
    undo(&mut app)?;
    app.wait_for_gone("Conversation muted", GONE)?;
    app.right_click(&row("Newest offer"))?;
    app.wait_for("role:menuitem[Mute conversation]")?;
    check(!muted(dir.path()), "Undo ends the muting")?;
    Ok(())
}

#[test]
fn strangers_are_let_in_or_blocked_from_the_strip() -> Result<(), String> {
    let dir = tempdir().unwrap();
    strangers(dir.path());
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Known letter"))?;
    app.wait_for("2 new senders are waiting")?;
    absent(&app, &row("Hello from Sam"))?;

    app.press("role:button[Review]")?;
    // Choosing sends nothing and moves no row; it can be changed.
    app.press("role:button[Block sam@new.example]")?;
    app.press("role:button[Accept sam@new.example]")?;
    app.wait_for("role:button[Apply 1 decision]")?;
    app.press("role:button[Accept sam@new.example]")?;
    app.wait_for("role:button[Apply decisions]")?;
    app.press("role:button[Accept sam@new.example]")?;
    app.press("role:button[Block kim@new.example]")?;
    app.wait_for("role:button[Apply 2 decisions]")?;
    app.wait_for("2 new senders are waiting")?;
    let policies = open_db(dir.path()).sender_policies().unwrap();
    check(
        policies.accepted.is_empty() && policies.blocked.is_empty(),
        "nothing is sent before it is applied",
    )?;
    app.press("role:button[Apply 2 decisions]")?;
    app.wait_for_gone("id:screened-senders", GONE)?;
    app.wait_for(&row("Hello from Sam"))?;
    app.wait_for_gone("id:screening-strip", GONE)?;
    app.press("role:tab[Spam]")?;
    app.wait_for(&row("Hello from Kim"))?;

    // One Undo takes back all that was applied together.
    app.wait_for("1 accepted · 1 blocked")?;
    undo(&mut app)?;
    app.wait_for("Decisions undone. Mail already let in or moved to Spam stays where it is.")?;
    app.wait_for(&row("Hello from Kim"))?;
    let policies = open_db(dir.path()).sender_policies().unwrap();
    check(
        policies.accepted.is_empty() && policies.blocked.is_empty(),
        "both decisions are taken back",
    )?;
    Ok(())
}

#[test]
fn several_strangers_are_decided_at_once_and_their_mail_can_be_read_first() -> Result<(), String> {
    let dir = tempdir().unwrap();
    strangers(dir.path());
    let mut app = start(dir.path(), false);
    app.wait_for("2 new senders are waiting")?;
    app.press("role:button[Review]")?;
    app.press("role:button[View mail]")?;
    app.wait_for(&row("Hello from Sam"))?;
    app.wait_for(&row("Hello from Kim"))?;
    app.press("role:tab[Inbox]")?;

    app.press("role:button[Review]")?;
    app.press("role:button[Accept the rest]")?;
    app.press("role:button[Apply 2 decisions]")?;
    app.wait_for("Accepted 2 senders")?;
    app.wait_for(&row("Hello from Sam"))?;
    app.wait_for(&row("Hello from Kim"))?;
    Ok(())
}

#[test]
fn blocking_asks_and_moves_existing_mail_only_when_told() -> Result<(), String> {
    let dir = tempdir().unwrap();
    three(dir.path());
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Middle letter"))?;

    // Cancelled, nothing changes.
    choose(&mut app, "Middle letter", "Block sender…")?;
    app.wait_for("Block ada@friends.example?")?;
    app.press("role:button[Cancel]")?;
    app.wait_for_gone("Block ada@friends.example?", GONE)?;
    let policies = open_db(dir.path()).sender_policies().unwrap();
    check(policies.blocked.is_empty(), "cancelling blocks nobody")?;

    choose(&mut app, "Newest offer", "Block sender…")?;
    app.press("role:button[Block]")?;
    app.wait_for("Blocked shop@offers.example")?;
    app.wait_for(&row("Newest offer"))?;

    choose(&mut app, "Middle letter", "Block sender…")?;
    app.press("role:switch[Also move existing mail to Spam]")?;
    app.press("role:button[Block]")?;
    app.wait_for("Blocked ada@friends.example · 2 moved to Spam")?;
    app.wait_for_gone(&row("Middle letter"), GONE)?;
    app.wait_for_gone(&row("Oldest letter"), GONE)?;

    undo(&mut app)?;
    app.wait_for(&row("Middle letter"))?;
    app.wait_for(&row("Oldest letter"))?;
    Ok(())
}

#[test]
fn the_open_messages_sender_is_blocked_from_the_reader() -> Result<(), String> {
    let dir = tempdir().unwrap();
    three(dir.path());
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Middle letter"))?;
    app.press(&row("Middle letter"))?;
    app.wait_for("id:pane-reader >> text:Middle letter")?;
    app.press("id:pane-reader >> role:button[More reading options]")?;
    app.press("role:menuitem[Block sender…]")?;
    app.wait_for("Block ada@friends.example?")?;
    app.press("role:button[Block]")?;
    app.wait_for("Blocked ada@friends.example")?;
    let policies = open_db(dir.path()).sender_policies().unwrap();
    check(
        policies.blocked == ["ada@friends.example"],
        "the reader blocks the sender of the message it shows",
    )
}

#[test]
fn the_persons_own_address_is_never_blocked() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        vec![
            message(1, OWNER, "Note to self"),
            message(2, "shop@offers.example", "Newest offer"),
        ],
    );
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Note to self"))?;
    app.press("role:button[Select messages]")?;
    app.press(&format!("{LIST} >> role:button[Select all]"))?;
    app.press("label:Actions for selected messages")?;
    app.press("role:menuitem[Block sender…]")?;
    app.press("role:button[Block]")?;
    app.wait_for("Blocked shop@offers.example · your own address was skipped")?;
    let policies = open_db(dir.path()).sender_policies().unwrap();
    check(
        policies.blocked == ["shop@offers.example"],
        "only the other sender is blocked",
    )?;
    Ok(())
}

fn lay_out(app: &mut Headless, layout: &str) -> Result<(), String> {
    app.press("role:button[Inbox layout]")?;
    app.press(&format!("role:menuitemradio[{layout}]"))
}

#[test]
fn inbox_categories_filter_the_list_in_place() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut messages = vec![message(1, "ada@friends.example", "Personal letter")];
    messages.extend(
        (2..=7).map(|uid| message(uid, "noreply@bank.example", &format!("Statement {uid}"))),
    );
    seed(dir.path(), messages);
    let mut config = config(dir.path(), false);
    config.clock = Clock::manual(SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000));
    let mut app = Headless::start(config).unwrap();
    app.wait_for(&row("Statement 7"))?;
    lay_out(&mut app, "By category")?;

    // While all mail is chosen every category shows in the one list.
    let all_mail = "id:pane-mailbox >> role:button[All Mail]";
    app.wait_until("all mail chosen", GONE, |screen| {
        screen.selected(all_mail) == Ok(true)
    })?;
    app.wait_for(&row("Personal letter"))?;
    app.wait_for(&row("Statement 7"))?;
    absent(&app, "id:grouped-inbox")?;

    // Updates keeps only its own mail and says it is chosen.
    let updates = "id:pane-mailbox >> role:button[Updates]";
    app.press(updates)?;
    app.wait_for(&row("Statement 7"))?;
    app.wait_for(&row("Statement 2"))?;
    app.wait_for_gone(&row("Personal letter"), GONE)?;
    app.wait_until("only updates chosen", GONE, |screen| {
        screen.selected(updates) == Ok(true) && screen.selected(all_mail) == Ok(false)
    })?;

    // A sideways two-finger swipe steps to the neighbouring category.
    app.run_for(Duration::from_millis(400)).unwrap();
    app.wheel("id:inbox-categories", point(px(80.0), px(0.0)))
        .unwrap();
    let promotions = "id:pane-mailbox >> role:button[Promotions]";
    app.wait_until("the next category chosen", GONE, |screen| {
        screen.selected(promotions) == Ok(true)
    })?;
    app.run_for(Duration::from_millis(400)).unwrap();
    app.wheel("id:inbox-categories", point(px(-80.0), px(0.0)))
        .unwrap();
    app.wait_until("the previous category chosen", GONE, |screen| {
        screen.selected(updates) == Ok(true)
    })?;
    app.wait_for(&row("Statement 7"))?;

    app.press(&row("Statement 5"))?;
    app.wait_for("Body of Statement 5.")?;

    // All mail brings the whole inbox back.
    app.press(all_mail)?;
    app.wait_for(&row("Personal letter"))?;
    app.wait_until("all mail chosen again", GONE, |screen| {
        screen.selected(all_mail) == Ok(true)
    })
}

#[test]
fn a_category_opened_from_the_sidebar_has_no_inbox_chips() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        vec![
            message(1, "ada@friends.example", "Personal letter"),
            message(2, "noreply@bank.example", "Statement 2"),
        ],
    );
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Statement 2"))?;
    lay_out(&mut app, "By category")?;
    app.wait_for("id:inbox-categories")?;

    app.press("role:tab[Updates]")?;
    app.wait_for_gone(&row("Personal letter"), GONE)?;
    app.wait_for(&row("Statement 2"))?;
    absent(&app, "id:inbox-categories")?;

    app.press("role:tab[Inbox]")?;
    app.wait_for(&row("Personal letter"))?;
    app.wait_for("id:inbox-categories")?;
    Ok(())
}

#[test]
fn mail_that_comes_after_the_count_is_left_when_its_group_goes() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let ids = seed(dir.path(), letters(3));
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Letter 003"))?;
    lay_out(&mut app, "By domain")?;
    app.wait_for("id:grouped-inbox >> text:friends.example")?;
    app.press("role:button[Actions for friends.example]")?;
    app.wait_for("role:menuitem[Archive all 3 messages]")?;
    // Stored beside the app, which does not hear of them: one is new, one is
    // older mail fetched late.
    let late = {
        let mut db = open_db(dir.path());
        let inbox = db.summaries(&ids[..1]).unwrap()[0].mailbox;
        let mut history = message(11, "ada@friends.example", "History");
        history.date -= 1_000;
        fill(
            &mut db,
            inbox,
            vec![message(10, "ada@friends.example", "Fresh"), history],
        )
    };
    app.press("role:menuitem[Archive all 3 messages]")?;
    app.wait_for("3 messages archived")?;
    check(
        count_in(dir.path(), &ids, MailboxRole::Archive) == 3,
        "all that were counted go",
    )?;
    check(
        count_in(dir.path(), &late, MailboxRole::Inbox) == 2,
        "what came later stays",
    )
}

#[test]
fn a_group_that_grew_is_only_moved_once_its_real_size_is_agreed_to() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let ids = seed(dir.path(), letters(3));
    let inbox = {
        let mut db = open_db(dir.path());
        let inbox = db.summaries(&ids[..1]).unwrap()[0].mailbox;
        let archive = db
            .mailboxes(None)
            .unwrap()
            .into_iter()
            .find(|folder| folder.mailbox.role == MailboxRole::Archive)
            .unwrap()
            .mailbox
            .id;
        db.move_messages(&ids[..1], archive, false).unwrap();
        inbox
    };
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Letter 003"))?;
    lay_out(&mut app, "By domain")?;
    app.wait_for("id:grouped-inbox >> text:friends.example")?;
    app.press("role:button[Actions for friends.example]")?;
    app.wait_for("role:menuitem[Move all 2 messages to Trash]")?;
    // An older message comes back, which its id does not tell.
    open_db(dir.path())
        .move_messages(&ids[..1], inbox, false)
        .unwrap();
    // The question follows a reading of the database, so it is waited for
    // before it is answered.
    app.answer_dialogs_myself();
    let agree = |app: &mut Headless, times: usize, answer: &str| {
        app.wait_until("the question", GONE, |app| app.dialogs().len() == times)?;
        check(
            app.screen().dialogs()[times - 1].title.as_deref() == Some("Move 3 messages to Trash?"),
            "it names how many there are",
        )?;
        app.answer_dialog(DialogAnswer::Press(answer.to_owned()))
    };
    app.press("role:menuitem[Move all 2 messages to Trash]")?;
    agree(&mut app, 1, "Cancel")?;
    check(
        count_in(dir.path(), &ids, MailboxRole::Inbox) == 3,
        "nothing moves when it is refused",
    )?;

    app.press("role:button[Actions for friends.example]")?;
    app.press("role:menuitem[Move all 2 messages to Trash]")?;
    agree(&mut app, 2, "Move to Trash")?;
    app.wait_for("Moved 3 messages to Trash")?;

    check(
        count_in(dir.path(), &ids, MailboxRole::Trash) == 3,
        "all three go once agreed",
    )
}

#[test]
fn sender_groups_open_in_place_and_act_on_all_their_mail() -> Result<(), String> {
    let dir = tempdir().unwrap();
    three(dir.path());
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Middle letter"))?;
    lay_out(&mut app, "By domain")?;
    let friends = "id:grouped-inbox >> text:friends.example";
    app.wait_for(friends)?;
    absent(&app, &row("Middle letter"))?;
    app.press(friends)?;
    app.wait_for(&row("Middle letter"))?;
    app.wait_for(&row("Oldest letter"))?;

    app.press("role:button[Actions for friends.example]")?;
    app.press("role:menuitem[Move all 2 messages to Trash]")?;
    app.wait_for("Moved 2 messages to Trash")?;
    app.wait_for_gone(friends, GONE)?;
    undo(&mut app)?;
    app.wait_for(friends)?;

    // The layout is kept.
    lay_out(&mut app, "By sender")?;
    app.wait_for("id:grouped-inbox >> text:ada@friends.example")?;
    Ok(())
}

#[test]
fn chinese_calls_the_trash_folder_what_the_actions_call_it() -> Result<(), String> {
    let dir = tempdir().unwrap();
    three(dir.path());
    let mut config = config(dir.path(), false);
    config.environment.locale = Locale::parse("zh-Hans-CN").unwrap();
    config.environment.locale_settings.languages = Languages::parse(["zh-Hans-CN"]).unwrap();
    let mut app = Headless::start(config).unwrap();
    app.wait_for(&row("Middle letter"))?;
    app.press(&row("Middle letter"))?;
    app.wait_for("Body of Middle letter.")?;
    app.press("role:button[移到废纸篓]")?;
    app.wait_for("已移至废纸篓")?;
    app.press("role:tab[废纸篓]")?;
    app.wait_for(&row("Middle letter"))
}

#[test]
fn a_phone_swipe_acts_past_its_mark_and_can_be_taken_back() -> Result<(), String> {
    let dir = tempdir().unwrap();
    three(dir.path());
    let mut app = start(dir.path(), true);
    app.wait_for(&row("Middle letter"))?;

    // Short of the mark nothing happens.
    swipe(&mut app, "Middle letter", 45.0)?;
    app.settle();
    absent(&app, UNDO)?;

    // Drawn back before letting go, nothing happens either.
    let to = |x: f32| TouchAction::Move {
        position: point(px(x), px(5.0)),
    };
    app.touch(&[TouchPointer::new(
        1,
        vec![
            TouchAction::Down {
                target: row("Middle letter"),
                position: Some(point(px(150.0), px(5.0))),
            },
            to(120.0),
            to(50.0),
            to(120.0),
            to(148.0),
            TouchAction::Up,
        ],
    )])?;
    app.settle();
    absent(&app, UNDO)?;
    app.wait_for(&row("Middle letter"))?;

    // Past the mark the short action runs.
    swipe(&mut app, "Middle letter", -100.0)?;
    app.wait_for("Message archived")?;
    app.wait_for_gone(&row("Middle letter"), GONE)?;
    undo(&mut app)?;
    app.wait_for(&row("Middle letter"))?;

    // The long one does the other thing.
    swipe(&mut app, "Middle letter", -190.0)?;
    app.wait_for("Moved to Trash")?;
    app.wait_for_gone(&row("Middle letter"), GONE)?;

    // Moving down the list scrolls: no row takes it.
    app.drag(
        &row("Newest offer"),
        point(px(0.0), px(-120.0)),
        DragOptions::default(),
    )?;
    app.settle();
    app.wait_for(&row("Newest offer"))?;
    Ok(())
}

#[test]
fn a_list_that_changes_under_a_swipe_never_acts_on_another_message() -> Result<(), String> {
    let dir = tempdir().unwrap();
    three(dir.path());
    let mut app = start(dir.path(), true);
    app.wait_for(&row("Newest offer"))?;
    swipe(&mut app, "Newest offer", -100.0)?;
    app.wait_for_gone(&row("Newest offer"), GONE)?;

    // The finger holds a row while Undo puts another one above it.
    app.touch(&[TouchPointer::new(
        1,
        vec![
            TouchAction::Down {
                target: row("Middle letter"),
                position: Some(point(px(150.0), px(5.0))),
            },
            TouchAction::Move {
                position: point(px(120.0), px(5.0)),
            },
            TouchAction::Move {
                position: point(px(50.0), px(5.0)),
            },
        ],
    )])?;
    undo(&mut app)?;
    app.wait_for(&row("Newest offer"))?;
    app.touch(&[TouchPointer::new(1, vec![TouchAction::Up])])?;
    app.settle();
    app.wait_for(&row("Newest offer"))?;
    app.wait_for(&row("Oldest letter"))?;
    app.wait_for_gone("id:swipe-action", GONE)?;
    Ok(())
}

#[test]
fn a_row_reused_far_down_the_list_acts_on_the_message_it_shows() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), letters(90));
    let mut app = start(dir.path(), true);
    app.wait_for(&row("Letter 090"))?;
    app.scroll(&row("Letter 090"), px(3000.0))?;
    app.wait_for_gone(&row("Letter 090"), GONE)?;
    let shown = (1..=80)
        .rev()
        .map(|uid| format!("Letter {uid:03}"))
        .filter(|subject| app.screen().matches(&row(subject)).unwrap())
        .nth(3)
        .ok_or("no row is shown after scrolling")?;
    swipe(&mut app, &shown, -100.0)?;
    app.wait_for_gone(&row(&shown), GONE)?;
    undo(&mut app)?;
    app.wait_for(&row(&shown))?;
    Ok(())
}

#[test]
fn picked_messages_leave_together_and_the_rest_are_not_picked() -> Result<(), String> {
    let dir = tempdir().unwrap();
    three(dir.path());
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Middle letter"))?;
    app.press("role:button[Select messages]")?;
    app.press(&row("Middle letter"))?;
    app.press(&row("Oldest letter"))?;
    app.wait_for("2 selected")?;
    app.press("label:Actions for selected messages")?;
    app.press("role:menuitem[Set aside]")?;
    app.wait_for_gone(&row("Middle letter"), GONE)?;
    app.wait_for_gone(&row("Oldest letter"), GONE)?;
    app.wait_for_gone("2 selected", GONE)?;
    app.wait_for(&row("Newest offer"))?;
    check(!app.shows("1 selected"), "nothing stays picked")?;
    Ok(())
}

#[test]
fn what_outlook_refuses_is_said_and_changes_nothing() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let ids = seed_account(
        dir.path(),
        &ServerSettings::Graph(GraphSettings::default()),
        vec![NewMessage {
            remote_id: Some("remote-1".to_owned()),
            focused: Some(false),
            ..message(1, "ada@friends.example", "Other letter")
        }],
    );
    // Nobody is signed in, so the server is never reached.
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Other letter"))?;
    choose(&mut app, "Other letter", "Move to Focused")?;
    // The sync failed as well: what the person asked for comes first.
    app.wait_for("Couldn’t update the message")?;
    let kept = open_db(dir.path()).summaries(&ids).unwrap();
    check(kept[0].focused == Some(false), "the message stays in Other")?;

    app.press_key("Meta+,")?;
    app.press("text:Triage")?;
    app.wait_for("Outlook category colors")?;
    app.wait_for("Categories could not be loaded")?;
    Ok(())
}

#[test]
fn settings_change_who_gets_in_and_a_desktop_lists_no_swipes() -> Result<(), String> {
    let dir = tempdir().unwrap();
    three(dir.path());
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Middle letter"))?;
    app.press_key("Meta+,")?;
    app.press("text:Triage")?;

    app.press("role:switch[Screen new senders]")?;
    app.wait_until("screening is on", GONE, |_| {
        open_db(dir.path()).sender_policies().unwrap().screening
    })?;

    app.wait_for("Learning: 0/20 spam, 0/20 good messages")?;
    app.press("role:switch[Filter arriving mail for owner@example.org]")?;
    absent(&app, SHORT_RIGHT)
}

const SHORT_RIGHT: &str = "role:button[Short swipe right, Mark read or unread]";

#[test]
fn a_phones_settings_change_what_swipes_do() -> Result<(), String> {
    let dir = tempdir().unwrap();
    three(dir.path());
    let mut app = start(dir.path(), true);
    app.wait_for("label:Search mail")?;
    app.press("role:tab[Settings]")?;
    app.press("role:button[Triage]")?;
    app.wait_for(SHORT_RIGHT)?;
    app.press(SHORT_RIGHT)?;
    app.press("role:menuitemradio[Set aside]")?;
    app.wait_for("role:button[Short swipe right, Set aside]")?;
    Ok(())
}

/// An account on a server that has no archive folder yet, with `messages`:
/// where to archive is asked first.
fn seed_without_archive(data: &Path, messages: Vec<NewMessage>) -> Vec<MessageId> {
    let mut db = open_db(data);
    let owner = db
        .insert_account_with_identity(&NewAccount {
            display_name: String::new(),
            address: EmailAddress::parse(OWNER).unwrap(),
        })
        .unwrap()
        .0
        .id;
    let endpoint = |port| Endpoint {
        host: "127.0.0.1".to_owned(),
        port,
        security: Security::Tls,
    };
    let settings = ServerSettings::Imap(ImapSettings {
        incoming: endpoint(993),
        outgoing: endpoint(465),
        username: OWNER.to_owned(),
        auth: Auth::Password,
        sieve: None,
    });
    db.set_account_settings(owner, &settings).unwrap();
    let folders: Vec<MailboxId> = [
        (MailboxRole::Inbox, "INBOX"),
        (MailboxRole::Junk, "Spam"),
        (MailboxRole::Trash, "Trash"),
    ]
    .into_iter()
    .map(|(role, name)| {
        let record = MailboxRecord {
            remote: name.to_owned(),
            path: vec![name.to_owned()],
            role,
            subscribed: true,
            selectable: true,
            parent_remote: None,
        };
        db.insert_mailbox(owner, &record).unwrap().mailbox.id
    })
    .collect();
    fill(&mut db, folders[0], messages)
}

const CHOOSE_ARCHIVE: &str = "label:Choose an archive folder";

#[test]
fn giving_up_the_archive_folder_keeps_the_persons_own_picks() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed_without_archive(dir.path(), letters(4));
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Letter 004"))?;
    choose(&mut app, "Letter 004", "Archive")?;
    app.wait_for(CHOOSE_ARCHIVE)?;
    app.press_key("Escape")?;
    app.wait_for_gone(CHOOSE_ARCHIVE, GONE)?;
    absent(&app, "1 selected")?;

    app.press("role:button[Select messages]")?;
    app.press(&row("Letter 001"))?;
    app.press(&row("Letter 002"))?;
    app.wait_for("2 selected")?;
    choose(&mut app, "Letter 004", "Archive")?;
    app.wait_for(CHOOSE_ARCHIVE)?;
    app.press_key("Escape")?;
    app.wait_for_gone(CHOOSE_ARCHIVE, GONE)?;
    app.wait_for("2 selected")?;

    // Going through with it takes only the message asked about.
    choose(&mut app, "Letter 004", "Archive")?;
    app.press("role:option[Create “Archive” and archive here]")?;
    app.wait_for("Message archived")?;
    app.wait_for_gone(&row("Letter 004"), GONE)?;
    app.wait_for(&row("Letter 001"))?;
    app.wait_for("2 selected")?;
    Ok(())
}

#[test]
fn a_command_after_giving_up_the_archive_folder_acts_on_the_open_message() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let ids = seed_without_archive(
        dir.path(),
        vec![
            message(1, "ada@friends.example", "First letter"),
            message(2, "ada@friends.example", "Second letter"),
            message(3, "ada@friends.example", "Third letter"),
        ],
    );
    let mut app = start(dir.path(), false);
    app.wait_for(&row("First letter"))?;
    lay_out(&mut app, "By sender")?;
    app.press("id:grouped-inbox >> text:ada@friends.example")?;
    app.wait_for(&row("Third letter"))?;
    choose(&mut app, "Third letter", "Archive")?;
    app.wait_for(CHOOSE_ARCHIVE)?;
    app.press_key("Escape")?;
    app.wait_for_gone(CHOOSE_ARCHIVE, GONE)?;
    app.press(&row("First letter"))?;
    app.wait_for("Body of First letter.")?;
    app.press_key("Meta+Shift+j")?;
    app.wait_for_gone(&row("First letter"), GONE)?;
    app.wait_for(&row("Third letter"))?;
    check(
        count_in(dir.path(), &ids[..1], MailboxRole::Junk) == 1,
        "the open message is junk",
    )
}

#[test]
fn a_pinned_message_is_archived_from_a_group_while_the_pins_are_folded() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let ids = seed_without_archive(dir.path(), letters(3));
    open_db(dir.path()).set_pinned(&ids[..1], true).unwrap();
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Letter 001"))?;
    app.press("role:button[Pinned · 1]")?;
    app.wait_for_gone(&row("Letter 001"), GONE)?;
    lay_out(&mut app, "By sender")?;
    app.press("id:grouped-inbox >> text:ada@friends.example")?;
    app.wait_for(&row("Letter 001"))?;
    choose(&mut app, "Letter 001", "Archive")?;
    app.press("role:option[Create “Archive” and archive here]")?;
    app.wait_for("Message archived")?;
    app.wait_for_gone(&row("Letter 001"), GONE)?;
    check(
        count_in(dir.path(), &ids[..1], MailboxRole::Inbox) == 0
            && count_in(dir.path(), &ids, MailboxRole::Inbox) == 2,
        "only the pinned message left the inbox",
    )
}

#[test]
fn undoing_a_block_restores_what_was_decided_before() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        vec![
            message(1, "old@blocked.example", "From the blocked"),
            message(2, "ann@friends.example", "From the accepted"),
            message(3, "new@offers.example", "From the new"),
        ],
    );
    {
        let mut db = open_db(dir.path());
        let known = |address: &str| [address.to_owned()];
        db.decide_senders(&known("old@blocked.example"), Some(SenderDecision::Block))
            .unwrap();
        db.decide_senders(&known("ann@friends.example"), Some(SenderDecision::Accept))
            .unwrap();
    }
    let mut app = start(dir.path(), false);
    app.wait_for(&row("From the new"))?;
    app.press("role:button[Select messages]")?;
    app.press(&format!("{LIST} >> role:button[Select all]"))?;
    app.press("label:Actions for selected messages")?;
    app.press("role:menuitem[Block sender…]")?;
    app.press("role:button[Block]")?;
    app.wait_for("Blocked 2 senders")?;
    undo(&mut app)?;
    app.wait_for("No longer blocked. Waiting mail that went to Spam stays there.")?;
    let policies = open_db(dir.path()).sender_policies().unwrap();
    check(
        policies.blocked == ["old@blocked.example"] && policies.accepted == ["ann@friends.example"],
        "the older decisions hold again",
    )
}

/// A Gmail account where a label's copy of "Labelled offer", the older one,
/// has a lower id than the one in the inbox. Gives inbox, label and all mail.
fn seed_gmail(data: &Path) -> Vec<MailboxId> {
    let mut db = open_db(data);
    let folders = add_account(
        &mut db,
        OWNER,
        &ServerSettings::Gmail(GmailSettings::default()),
        &[
            (MailboxRole::Other, "Work"),
            (MailboxRole::All, "All Mail"),
            (MailboxRole::Junk, "Spam"),
            (MailboxRole::Trash, "Trash"),
        ],
    );
    let copy = || NewMessage {
        remote_id: Some("labelled".to_owned()),
        ..message(1, "shop@offers.example", "Labelled offer")
    };
    fill(&mut db, folders[1], vec![copy()]);
    fill(&mut db, folders[0], vec![copy()]);
    let mut all: Vec<NewMessage> = (2..=120)
        .map(|uid| NewMessage {
            remote_id: Some(format!("other-{uid}")),
            ..message(uid, "ada@friends.example", &format!("Letter {uid:03}"))
        })
        .collect();
    all.push(copy());
    fill(&mut db, folders[2], all);
    folders
}

#[test]
fn existing_mail_moves_to_junk_from_the_inbox_whatever_labels_it_has() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let folders = seed_gmail(dir.path());
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Labelled offer"))?;
    choose(&mut app, "Labelled offer", "Block sender…")?;
    app.wait_for(
        "Their new mail and any mail waiting for a decision goes to Spam. Mail already in your \
         inbox stays where it is.",
    )?;
    app.press("role:switch[Also move existing mail to Spam]")?;
    // What it says follows the switch.
    app.wait_for(
        "Their new mail and any mail waiting for a decision goes to Spam, and so does their mail \
         in your inboxes.",
    )?;
    absent(&app, "Mail already in your inbox stays where it is.")?;
    app.press("role:button[Block]")?;
    app.wait_for("Blocked shop@offers.example · 1 moved to Spam")?;
    app.wait_for_gone(&row("Labelled offer"), GONE)?;
    let db = open_db(dir.path());
    let left = db
        .messages(MessageScope::Mailbox(folders[0]), None, 10)
        .unwrap()
        .iter()
        .filter(|row| row.subject == "Labelled offer")
        .count();
    check(left == 0, "the inbox holds no copy any more")
}

#[test]
fn a_pin_far_down_all_mail_leads_it_although_a_label_holds_it_too() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let folders = seed_gmail(dir.path());
    {
        let mut db = open_db(dir.path());
        let copies: Vec<MessageId> = folders[..3]
            .iter()
            .flat_map(|folder| {
                db.messages(MessageScope::Mailbox(*folder), None, 500)
                    .unwrap()
            })
            .filter(|row| row.subject == "Labelled offer")
            .map(|row| row.id)
            .collect();
        check(copies.len() == 3, "three copies")?;
        db.set_pinned(&copies, true).unwrap();
    }
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Labelled offer"))?;
    app.press(&format!("role:button[{OWNER}]"))?;
    app.press("role:button[All Mail]")?;
    app.wait_for(&row("Letter 120"))?;
    app.wait_for("Pinned · 1")?;
    above(&mut app, "Labelled offer", "Letter 120")?;
    Ok(())
}

#[test]
fn unapplied_decisions_are_only_given_up_when_told() -> Result<(), String> {
    let dir = tempdir().unwrap();
    strangers(dir.path());
    let mut app = start(dir.path(), false);
    app.wait_for("2 new senders are waiting")?;
    app.press("role:button[Review]")?;
    app.press("role:button[Block kim@new.example]")?;
    app.on_dialog(|_| DialogAnswer::Press("Cancel".to_owned()));
    app.press_key("Escape")?;
    app.settle();
    app.wait_for("role:button[Apply 1 decision]")?;
    let asked: Vec<_> = app
        .screen()
        .dialogs()
        .iter()
        .map(|dialog| dialog.title.clone())
        .collect();
    check(
        asked == [Some("Discard 1 decision?".to_owned())],
        "closing asks once, naming how many",
    )?;
    app.on_dialog(|_| DialogAnswer::Press("Discard".to_owned()));
    app.press_key("Escape")?;
    app.wait_for_gone("id:screened-senders", GONE)?;
    let policies = open_db(dir.path()).sender_policies().unwrap();
    check(policies.blocked.is_empty(), "nobody is blocked")?;
    // With nothing chosen it closes at once.
    app.press("role:button[Review]")?;
    app.wait_for("role:button[Apply decisions]")?;
    app.press_key("Escape")?;
    app.wait_for_gone("id:screened-senders", GONE)?;
    Ok(())
}

#[test]
fn a_stranger_who_arrives_meanwhile_disturbs_no_choice() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let ids = seed(
        dir.path(),
        vec![
            message(1, "sam@new.example", "Hello from Sam"),
            message(2, "kim@new.example", "Hello from Kim"),
            message(3, "zoe@new.example", "Hello from Zoe"),
        ],
    );
    {
        let mut db = open_db(dir.path());
        db.set_sender_screening(Some(1)).unwrap();
        db.set_screening(&ids[..2], Screening::Held).unwrap();
    }
    let mut app = start(dir.path(), false);
    app.wait_for("2 new senders are waiting")?;
    app.wait_for(&row("Hello from Zoe"))?;
    app.wait_for("Body of Hello from Zoe.")?;
    // The pin waits for the database, which holds Zoe's mail back meanwhile:
    // its answer then announces her as new mail would.
    let lock = rusqlite::Connection::open(dir.path().join("fluxmail.sqlite")).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    choose(&mut app, "Hello from Zoe", "Pin")?;

    app.press("role:button[Review]")?;
    app.press("role:button[Block sam@new.example]")?;
    app.press("role:button[Accept kim@new.example]")?;
    app.wait_for("role:button[Apply 2 decisions]")?;
    let place = |app: &mut Headless, sender: &str| {
        let shown = format!("id:screened-senders >> text:{sender}");
        app.screen()
            .layout(&shown)
            .unwrap()
            .unwrap()
            .bounds
            .origin
            .y
    };
    let before = [
        place(&mut app, "sam@new.example"),
        place(&mut app, "kim@new.example"),
    ];

    // The newest of them all, which the engine names first.
    lock.execute_batch(&format!(
        "UPDATE messages SET screening = 1 WHERE id = {}; COMMIT;",
        ids[2].get()
    ))
    .unwrap();
    app.wait_for("id:screened-senders >> text:zoe@new.example")?;
    app.settle();
    let after = [
        place(&mut app, "sam@new.example"),
        place(&mut app, "kim@new.example"),
    ];
    check(before == after, "no row moves")?;
    let zoe = place(&mut app, "zoe@new.example");
    check(after.iter().all(|y| *y < zoe), "the new one comes last")?;

    app.press("role:button[Apply 2 decisions]")?;
    app.wait_for("1 accepted · 1 blocked")?;
    let policies = open_db(dir.path()).sender_policies().unwrap();
    check(
        policies.accepted == ["kim@new.example"] && policies.blocked == ["sam@new.example"],
        "each answer goes to the sender it was chosen for",
    )?;
    app.wait_for("1 new sender is waiting")?;
    Ok(())
}

#[test]
fn a_decision_that_fails_stays_in_the_dialog() -> Result<(), String> {
    let dir = tempdir().unwrap();
    strangers(dir.path());
    sql(
        dir.path(),
        "CREATE TRIGGER refuse_block BEFORE INSERT ON sender_policies WHEN NEW.address = 'kim@new.example' BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    );
    let mut app = start(dir.path(), false);
    app.wait_for("2 new senders are waiting")?;
    app.press("role:button[Review]")?;
    app.press("role:button[Accept sam@new.example]")?;
    app.press("role:button[Block kim@new.example]")?;
    app.press("role:button[Apply 2 decisions]")?;
    app.wait_for("Not saved: 1. They are still chosen, so you can apply them again.")?;
    app.wait_for("role:button[Apply 1 decision]")?;
    // The one that went through stays in its place, answered.
    app.wait_for("Already decided")?;
    sql(dir.path(), "DROP TRIGGER refuse_block;");
    app.press("role:button[Apply 1 decision]")?;
    app.wait_for_gone("id:screened-senders", GONE)?;
    let policies = open_db(dir.path()).sender_policies().unwrap();
    check(
        policies.accepted == ["sam@new.example"] && policies.blocked == ["kim@new.example"],
        "both decisions are kept in the end",
    )?;
    // One Undo takes back what each of the two attempts did.
    app.wait_for("1 accepted · 1 blocked")?;
    undo(&mut app)?;
    app.wait_for("Decisions undone. Mail already let in or moved to Spam stays where it is.")?;
    let policies = open_db(dir.path()).sender_policies().unwrap();
    check(
        policies.accepted.is_empty() && policies.blocked.is_empty(),
        "nobody is decided about any more",
    )
}

#[test]
fn closing_with_a_failed_decision_still_offers_to_undo_the_others() -> Result<(), String> {
    let dir = tempdir().unwrap();
    strangers(dir.path());
    sql(
        dir.path(),
        "CREATE TRIGGER refuse_block BEFORE INSERT ON sender_policies WHEN NEW.address = 'kim@new.example' BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    );
    let mut app = start(dir.path(), false);
    app.wait_for("2 new senders are waiting")?;
    app.press("role:button[Review]")?;
    app.press("role:button[Accept sam@new.example]")?;
    app.press("role:button[Block kim@new.example]")?;
    app.press("role:button[Apply 2 decisions]")?;
    // Until the block has failed too, the dialog is busy and stays open.
    app.wait_for("Not saved: 1. They are still chosen, so you can apply them again.")?;
    app.wait_for("Already decided")?;
    app.on_dialog(|_| DialogAnswer::Press("Discard".to_owned()));
    app.press_key("Escape")?;
    app.wait_for_gone("id:screened-senders", GONE)?;
    app.wait_for("Accepted sam@new.example")?;
    undo(&mut app)?;
    app.wait_until("the decision taken back", GONE, |_| {
        open_db(dir.path())
            .sender_policies()
            .unwrap()
            .accepted
            .is_empty()
    })
}

#[test]
fn an_open_group_reads_on_while_it_scrolls_and_reused_rows_open_their_own() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), letters(240));
    // Scrolling takes a frame every 10 points: not in real time.
    let mut app = Headless::start(EngineConfig {
        clock: Clock::manual(SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)),
        ..config(dir.path(), false)
    })
    .unwrap();
    app.wait_for(&row("Letter 240"))?;
    lay_out(&mut app, "By sender")?;
    app.wait_for("id:grouped-inbox >> text:240 · 240 unread")?;
    app.press("id:grouped-inbox >> text:ada@friends.example")?;
    app.wait_for(&row("Letter 240"))?;
    for _ in 0..20 {
        if app.screen().matches(&row("Letter 001"))? {
            break;
        }
        app.scroll("id:grouped-inbox", px(4000.0))?;
        app.settle();
    }
    app.wait_for(&row("Letter 001"))?;
    app.press(&row("Letter 002"))?;
    app.wait_for("Body of Letter 002.")?;

    // The row leaves at once, the next opens and the list stays put.
    choose(&mut app, "Letter 002", "Archive")?;
    app.wait_for_gone(&row("Letter 002"), GONE)?;
    app.wait_for("Body of Letter 001.")?;
    app.settle();
    absent(&app, &row("Letter 002"))?;
    app.wait_for(&row("Letter 003"))?;
    Ok(())
}

#[test]
fn a_whole_group_is_archived_past_one_page_of_the_engine() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut messages = letters(1040);
    messages.push(message(2000, "shop@offers.example", "Newest offer"));
    let ids = seed(dir.path(), messages);
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Newest offer"))?;
    lay_out(&mut app, "By domain")?;
    app.press("role:button[Actions for friends.example]")?;
    app.press("role:menuitem[Archive all 1040 messages]")?;
    app.wait_for("1040 messages archived")?;
    app.wait_for_gone("id:grouped-inbox >> text:friends.example", GONE)?;
    check(
        count_in(dir.path(), &ids, MailboxRole::Archive) == 1040,
        "every message of the group is archived",
    )
}

#[test]
fn one_account_that_fails_does_not_keep_the_others_and_undo_covers_what_moved() -> Result<(), String>
{
    let dir = tempdir().unwrap();
    let mut ids = Vec::new();
    {
        let mut db = open_db(dir.path());
        for (index, address) in [OWNER, "second@example.org", "third@example.org"]
            .into_iter()
            .enumerate()
        {
            let inbox = add_account(&mut db, address, &pop3(address), &FOLDERS)[0];
            let from = format!("person{index}@friends.example");
            ids.extend(fill(
                &mut db,
                inbox,
                vec![message(1, &from, &format!("Letter of {address}"))],
            ));
        }
    }
    refuse_moves(dir.path(), &format!("OLD.id = {}", ids[0].get()));
    let mut app = start(dir.path(), false);
    app.wait_for(&row(&format!("Letter of {OWNER}")))?;
    lay_out(&mut app, "By domain")?;
    app.press("role:button[Actions for friends.example]")?;
    app.press("role:menuitem[Archive all 3 messages]")?;
    app.wait_for("2 messages archived")?;
    check(
        count_in(dir.path(), &ids, MailboxRole::Archive) == 2,
        "the other accounts' mail is archived",
    )?;
    undo(&mut app)?;
    app.wait_for("id:grouped-inbox >> text:3 · 3 unread")?;
    check(
        count_in(dir.path(), &ids, MailboxRole::Inbox) == 3,
        "one Undo brings both back",
    )?;
    notice(&mut app, "1 not changed")
}

#[test]
fn a_layout_chosen_in_the_settings_lets_go_of_picked_rows() -> Result<(), String> {
    let dir = tempdir().unwrap();
    three(dir.path());
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Middle letter"))?;
    app.press("role:button[Select messages]")?;
    app.press(&row("Middle letter"))?;
    app.wait_for("1 selected")?;
    app.press_key("Meta+,")?;
    app.press("text:Triage")?;
    app.press("role:radio[By sender]")?;
    app.press("role:button[Close Settings]")?;
    app.wait_for("id:grouped-inbox")?;
    absent(&app, "1 selected")?;
    Ok(())
}

#[test]
fn a_folder_of_folded_pins_says_so_and_unfolds() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let ids = three(dir.path());
    open_db(dir.path()).set_pinned(&ids, true).unwrap();
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Middle letter"))?;
    app.press("role:button[Pinned · 3]")?;
    app.wait_for("All mail here is pinned")?;
    app.wait_for("The pinned section is folded and holds 3.")?;
    app.press("role:button[Show pinned mail]")?;
    app.wait_for(&row("Middle letter"))?;
    absent(&app, "All mail here is pinned")?;
    Ok(())
}

#[test]
fn a_filter_that_leaves_only_folded_pins_does_not_say_there_are_none() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut messages = letters(3);
    for message in &mut messages[1..] {
        message.flags.seen = true;
    }
    let ids = seed(dir.path(), messages);
    open_db(dir.path()).set_pinned(&ids[..1], true).unwrap();
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Letter 001"))?;
    app.press("role:button[Pinned · 1]")?;
    app.wait_for_gone(&row("Letter 001"), GONE)?;
    app.press("role:button[/^Unread/]")?;
    app.wait_for("Nothing to show outside the pinned section")?;
    absent(&app, "No unread messages")?;
    app.press("role:button[Show pinned mail]")?;
    app.wait_for(&row("Letter 001"))?;
    Ok(())
}

#[test]
fn dealing_with_a_message_opens_the_one_beside_it() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let ids = seed(dir.path(), letters(90));
    open_db(dir.path()).set_pinned(&ids[..1], true).unwrap();
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Letter 090"))?;
    app.scroll(&row("Letter 090"), px(2000.0))?;
    app.wait_for_gone(&row("Letter 090"), GONE)?;
    app.settle();
    // One in the middle of the window, not merely kept ready beyond it.
    let shown = (3..=80)
        .rev()
        .find(|uid| {
            app.screen()
                .layout(&row(&format!("Letter {uid:03}")))
                .unwrap()
                .is_some_and(|layout| layout.bounds.origin.y > px(350.0))
        })
        .ok_or("no row is shown after scrolling")?;
    let letter = |uid: u32| format!("Letter {uid:03}");
    app.press(&row(&letter(shown)))?;
    app.wait_for(&format!("Body of {}.", letter(shown)))?;
    app.settle();
    let earlier = top(&mut app, &letter(shown + 1));
    app.press_key("Meta+e")?;
    app.wait_for_gone(&row(&letter(shown)), GONE)?;
    // Neither the pinned section nor the top of the list.
    app.wait_for(&format!("Body of {}.", letter(shown - 1)))?;
    app.wait_for(&row(&letter(shown - 1)))?;
    absent(&app, &row("Letter 090"))?;
    app.settle();
    let later = top(&mut app, &letter(shown + 1));
    check(
        (later - earlier).abs() < 1.0,
        &format!("the list stays where it was: {earlier} then {later}"),
    )
}

#[test]
fn after_the_last_message_the_one_before_it_opens() -> Result<(), String> {
    let dir = tempdir().unwrap();
    three(dir.path());
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Oldest letter"))?;
    app.press(&row("Oldest letter"))?;
    app.wait_for("Body of Oldest letter.")?;
    app.press_key("Meta+Shift+s")?;
    app.wait_for_gone(&row("Oldest letter"), GONE)?;
    app.wait_for("Body of Middle letter.")?;
    Ok(())
}

#[test]
fn a_held_shortcut_deals_with_one_message() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let ids = seed(dir.path(), letters(8));
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Letter 005"))?;
    app.press(&row("Letter 005"))?;
    app.wait_for("Body of Letter 005.")?;
    app.hold_key("Meta+Shift+j", 1)?;
    app.wait_for("Body of Letter 004.")?;
    app.hold_key("Meta+Shift+s", 12)?;
    app.wait_for_gone(&row("Letter 004"), GONE)?;
    app.wait_for("Body of Letter 003.")?;
    app.settle();
    check(
        count_in(dir.path(), &ids, MailboxRole::Junk) == 1,
        "one message is junk",
    )?;
    for uid in [1, 2, 3, 6, 7, 8] {
        app.wait_for(&row(&format!("Letter {uid:03}")))?;
    }
    Ok(())
}

#[test]
fn a_phone_goes_back_to_the_list_once_the_open_message_is_dealt_with() -> Result<(), String> {
    let dir = tempdir().unwrap();
    three(dir.path());
    let mut app = start(dir.path(), true);
    app.wait_for(&row("Middle letter"))?;
    app.press(&row("Middle letter"))?;
    app.wait_for("Body of Middle letter.")?;
    app.press_key("Ctrl+e")?;
    app.wait_for("Message archived")?;
    app.wait_for(&row("Oldest letter"))?;
    absent(&app, &row("Middle letter"))?;
    absent(&app, "Body of Oldest letter.")?;
    absent(&app, "Body of Newest offer.")?;
    Ok(())
}

#[test]
fn a_phones_list_does_not_act_on_the_message_read_before() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let ids = three(dir.path());
    let mut app = start(dir.path(), true);
    app.wait_for(&row("Middle letter"))?;
    app.press(&row("Middle letter"))?;
    app.wait_for("Body of Middle letter.")?;
    app.back()?;
    app.wait_for_gone("Body of Middle letter.", GONE)?;
    app.press_key("Ctrl+Shift+s")?;
    app.settle();
    app.wait_for(&row("Middle letter"))?;
    absent(&app, UNDO)?;
    let kept = open_db(dir.path()).summaries(&ids).unwrap();
    check(
        kept.iter().all(|message| !message.set_aside),
        "no message is set aside",
    )
}

const BESIDE_FOCUS: &str = "id:reader-beside >> id:reader-focus";

/// Reads "Letter 004" in a pane beside "Letter 002", with the focus beside.
fn read_beside(data: &Path) -> Result<Headless, String> {
    seed(data, letters(5));
    let mut app = start(data, false);
    app.wait_for(&row("Letter 004"))?;
    app.press(&row("Letter 004"))?;
    app.wait_for("id:reader-main >> Body of Letter 004.")?;
    app.press_key("Meta+\\")?;
    app.wait_for("id:reader-beside >> Body of Letter 004.")?;
    app.press(&row("Letter 002"))?;
    app.wait_for("id:reader-main >> Body of Letter 002.")?;
    focus_beside(&mut app)?;
    Ok(app)
}

/// Moves the focus to the pane beside through its options, whose menu is
/// gone afterwards.
fn focus_beside(app: &mut Headless) -> Result<(), String> {
    app.press("id:reader-beside >> role:button[More reading options]")?;
    app.wait_for("role:menuitem[Mute conversation]")?;
    app.press_key("escape")?;
    app.wait_for_gone("role:menuitem[Mute conversation]", GONE)?;
    app.wait_for(BESIDE_FOCUS)
}

#[test]
fn a_triage_shortcut_acts_on_the_pane_in_focus() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut app = read_beside(dir.path())?;
    app.press_key("Meta+Shift+s")?;
    app.wait_for_gone(&row("Letter 004"), GONE)?;
    app.wait_for(&row("Letter 002"))?;
    app.wait_for("id:reader-main >> Body of Letter 002.")
}

#[test]
fn the_list_layout_does_not_act_on_a_pane_it_hides() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut app = read_beside(dir.path())?;
    app.press("role:button[Switch to list layout]")?;
    app.wait_for_gone(BESIDE_FOCUS, GONE)?;
    app.press_key("Meta+Shift+s")?;
    app.settle();
    app.wait_for(&row("Letter 004"))?;
    app.wait_for(&row("Letter 002"))?;
    absent(&app, UNDO)
}

#[test]
fn an_open_pinned_message_closes_once_it_is_dealt_with() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let ids = seed(dir.path(), letters(5));
    open_db(dir.path()).set_pinned(&ids[1..3], true).unwrap();
    let mut app = start(dir.path(), false);
    app.wait_for("Pinned · 2")?;
    app.press(&row("Letter 003"))?;
    app.wait_for("id:reader-main >> Body of Letter 003.")?;
    app.press_key("backspace")?;
    app.wait_for("id:reader-main >> Body of Letter 002.")?;
    app.wait_for_gone(&row("Letter 003"), GONE)?;
    app.settle();
    app.press_key("Meta+Shift+s")?;
    app.wait_for("id:reader-main >> Body of Letter 005.")?;
    app.wait_for_gone(&row("Letter 002"), GONE)?;

    app.press("role:tab[Trash]")?;
    app.wait_for(&row("Letter 003"))?;
    app.press(&row("Letter 003"))?;
    app.wait_for("id:reader-main >> Body of Letter 003.")?;
    app.on_dialog(|_| DialogAnswer::Press("Delete permanently".to_owned()));
    app.press_key("backspace")?;
    app.wait_for_gone(&row("Letter 003"), GONE)?;
    app.wait_for_gone("Body of Letter 003.", GONE)
}

#[test]
fn the_list_going_on_by_itself_leaves_the_focus_beside() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut app = read_beside(dir.path())?;
    choose(&mut app, "Letter 002", "Set aside")?;
    app.wait_for_gone(&row("Letter 002"), GONE)?;
    app.wait_for("id:reader-main >> Body of Letter 001.")?;
    app.settle();
    app.wait_for(BESIDE_FOCUS)?;
    app.press_key("Meta+Shift+s")?;
    app.wait_for_gone(&row("Letter 004"), GONE)?;
    app.wait_for(&row("Letter 001"))
}

#[test]
fn an_open_message_stays_open_when_newer_mail_pushes_it_off_the_page() -> Result<(), String> {
    let dir = tempdir().unwrap();
    // One more than a page holds, the newest of them set aside.
    let ids = seed(dir.path(), letters(51));
    open_db(dir.path()).set_aside(&ids[50..], true).unwrap();
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Letter 050"))?;
    // It is kept beside, to come back from there.
    app.press("role:tab[Set aside]")?;
    app.wait_for(&row("Letter 051"))?;
    app.press(&row("Letter 051"))?;
    app.wait_for("id:reader-main >> Body of Letter 051.")?;
    app.press_key("Meta+\\")?;
    app.wait_for("id:reader-beside >> Body of Letter 051.")?;
    app.press("role:tab[Inbox]")?;
    app.wait_for(&row("Letter 050"))?;
    app.scroll(&row("Letter 050"), px(20_000.0))?;
    app.wait_for(&row("Letter 001"))?;
    app.press(&row("Letter 001"))?;
    app.wait_for("id:reader-main >> Body of Letter 001.")?;
    app.scroll(&row("Letter 001"), px(-20_000.0))?;
    app.wait_for(&row("Letter 050"))?;
    focus_beside(&mut app)?;
    app.press_key("Meta+Shift+s")?;
    app.wait_for(&row("Letter 051"))?;
    app.wait_for_gone(&row("Letter 001"), GONE)?;
    app.settle();
    app.wait_for("id:reader-main >> Body of Letter 001.")
}

/// Opens the smart folder "To read" on the unread ones of three letters.
fn open_unread(data: &Path) -> Result<Headless, String> {
    three(data);
    let unread = Search {
        scope: SearchScope::All,
        criteria: SearchCriteria {
            unread: Some(true),
            ..SearchCriteria::default()
        },
        remote: false,
        limit: 50,
        cursor: None,
    };
    open_db(data)
        .insert_saved_search("To read", &unread)
        .unwrap();
    let mut app = start(data, false);
    app.wait_for("id:pane-sidebar >> role:button[To read]")?;
    app.press("id:pane-sidebar >> role:button[To read]")?;
    app.wait_for(&row("Middle letter"))?;
    Ok(app)
}

#[test]
fn the_arrow_keys_go_on_when_the_message_read_leaves_the_list() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut app = open_unread(dir.path())?;
    app.press(&row("Newest offer"))?;
    app.wait_for("id:reader-main >> Body of Newest offer.")?;
    app.wait_for_gone(&row("Newest offer"), GONE)?;
    app.settle();
    app.wait_for("id:reader-main >> Body of Newest offer.")?;
    app.press_key("down")?;
    app.wait_for("id:reader-main >> Body of Middle letter.")?;
    app.wait_for_gone(&row("Middle letter"), GONE)?;
    app.settle();
    app.press_key("down")?;
    app.wait_for("id:reader-main >> Body of Oldest letter.")
}

#[test]
fn reading_a_message_of_an_unread_smart_folder_keeps_it_open() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut app = open_unread(dir.path())?;
    app.press(&row("Middle letter"))?;
    app.wait_for("Body of Middle letter.")?;
    app.wait_for_gone(&row("Middle letter"), GONE)?;
    app.wait_for(&row("Oldest letter"))?;
    app.settle();
    app.wait_for("Body of Middle letter.")
}

#[test]
fn dealing_with_a_reply_filed_elsewhere_returns_to_the_message_it_was_reached_from()
-> Result<(), String> {
    let dir = tempdir().unwrap();
    {
        let mut db = open_db(dir.path());
        let folders = add_account(&mut db, OWNER, &pop3(OWNER), &FOLDERS);
        let mut middle = message(2, "ada@friends.example", "Middle letter");
        middle.links.message_id = Some("middle@example.org".to_owned());
        let mut reply = message(4, "ada@friends.example", "Filed reply");
        reply.links.message_id = Some("reply@example.org".to_owned());
        reply.links.references = vec!["middle@example.org".to_owned()];
        fill(
            &mut db,
            folders[0],
            vec![
                message(1, "ada@friends.example", "Oldest letter"),
                middle,
                message(3, "shop@offers.example", "Newest offer"),
            ],
        );
        fill(&mut db, folders[1], vec![reply]);
    }
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Middle letter"))?;
    app.press(&row("Middle letter"))?;
    app.wait_for("Body of Middle letter.")?;
    app.press("id:mail-conversation >> role:button[Filed reply]")?;
    app.wait_for("Body of Filed reply.")?;
    app.wait_for("id:mail-conversation >> role:button[Middle letter]")?;
    app.press_key("backspace")?;
    app.wait_until("the message it was reached from", GONE, |screen| {
        screen.selected("id:pane-mailbox >> role:button[/Middle letter/]") == Ok(true)
    })?;
    app.wait_for("Body of Middle letter.")
}

#[test]
fn a_picked_rows_menu_acts_on_every_pick_with_one_undo() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let ids = three(dir.path());
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Middle letter"))?;
    app.press("role:button[Select messages]")?;
    app.press(&row("Middle letter"))?;
    app.press(&row("Oldest letter"))?;
    app.wait_for("2 selected")?;
    choose(&mut app, "Oldest letter", "Archive")?;
    app.wait_for_gone(&row("Middle letter"), GONE)?;
    app.wait_for_gone(&row("Oldest letter"), GONE)?;
    app.wait_for_gone("2 selected", GONE)?;
    check(
        count_in(dir.path(), &ids, MailboxRole::Archive) == 2,
        "both picked messages are archived, the third is not",
    )?;
    undo(&mut app)?;
    app.wait_for(&row("Middle letter"))?;
    app.wait_for(&row("Oldest letter"))?;
    check(
        count_in(dir.path(), &ids, MailboxRole::Inbox) == 3,
        "one Undo brings both back",
    )
}

#[test]
fn the_arrow_keys_open_the_rows_above_and_below() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path(), letters(8));
    let mut app = start(dir.path(), false);
    app.wait_for(&row("Letter 005"))?;
    app.press(&row("Letter 005"))?;
    app.wait_for("Body of Letter 005.")?;
    app.press_key("down")?;
    app.wait_for("Body of Letter 004.")?;
    app.press_key("up")?;
    app.wait_for("Body of Letter 005.")?;
    app.press_key("up")?;
    app.wait_for("Body of Letter 006.")
}

#[test]
fn a_swiped_row_goes_on_out_and_comes_back_only_when_it_failed() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let ids = three(dir.path());
    let mut app = start(dir.path(), true);
    app.wait_for(&row("Middle letter"))?;
    // What lies under a row shows only while the row is off its place.
    const UNDER: &str = "id:swipe-action";

    // While the answer is awaited the row stays out instead of easing back.
    let lock = rusqlite::Connection::open(dir.path().join("fluxmail.sqlite")).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    swipe(&mut app, "Middle letter", -100.0)?;
    app.settle();
    app.wait_for(&format!("{UNDER} >> text:Archive"))?;
    app.wait_for(&row("Middle letter"))?;
    absent(&app, "Message archived")?;
    lock.execute_batch("ROLLBACK").unwrap();
    app.wait_for("Message archived")?;
    app.wait_for_gone(&row("Middle letter"), GONE)?;
    // Its cell shows the next row where it belongs.
    app.settle();
    absent(&app, UNDER)?;
    app.wait_for(&row("Oldest letter"))?;

    refuse_moves(dir.path(), &format!("OLD.id = {}", ids[2].get()));
    swipe(&mut app, "Newest offer", -100.0)?;
    app.wait_for_gone(UNDER, GONE)?;
    app.wait_for(&row("Newest offer"))?;
    notice(&mut app, REFUSED)
}

#[test]
fn a_domains_addresses_are_listed_before_blocking_and_can_be_left_out() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        vec![
            message(1, "ada@friends.example", "From Ada"),
            message(2, "bob@friends.example", "From Bob"),
            message(3, "cid@friends.example", "From Cid"),
        ],
    );
    let mut app = start(dir.path(), false);
    app.wait_for(&row("From Ada"))?;
    lay_out(&mut app, "By domain")?;
    app.press("role:button[Actions for friends.example]")?;
    app.press("role:menuitem[Block sender…]")?;
    app.wait_for("Block 3 senders?")?;
    app.wait_for("id:block-addresses >> text:bob@friends.example")?;
    app.press("id:block-addresses >> text:bob@friends.example")?;
    app.wait_for("Block 2 senders?")?;
    app.press("role:button[Block]")?;
    app.wait_for("Blocked 2 senders")?;
    let policies = open_db(dir.path()).sender_policies().unwrap();
    check(
        policies.blocked == ["ada@friends.example", "cid@friends.example"],
        "the one left out is not blocked",
    )
}
