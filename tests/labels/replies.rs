//! A group announcement has several recipients. A reply to a different
//! question in the same conversation must stay separate from this one.

use super::*;
use fluxmail_proto::{IdentityFields, MessageId, OutboxKind, SignaturePosition};

#[path = "replies/checklist.rs"]
mod checklist;
#[path = "replies/register.rs"]
mod register;

const OPEN: &str = "role:menuitem[Review replies by person…]";
const PANEL: &str = "id:recipient-replies";
const FOLLOW: &str = "role:button[Follow up with kim@example.org]";
const READ: &str = "role:button[Open mail from lin@example.org]";
const OTHER: &str = "role:button[Open mail from jules@example.org]";
const TOPIC: &str = "Quarterly plans";
const ALIAS: &str = "office@example.org";
const SENT_ID: &str = "plans@example.org";

fn db(dir: &Path) -> SqliteStorage {
    SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap()
}

fn person(address: &str) -> Correspondent {
    Correspondent {
        name: None,
        address: address.to_owned(),
    }
}

fn answer(uid: u32, from: &str, subject: &str, parent: &str) -> NewMessage {
    let mut reply = message(uid, subject);
    reply.from = Some(person(from));
    reply.to = vec![person(ALIAS)];
    reply.links.message_id = Some(format!("response-{uid}@example.org"));
    reply.links.in_reply_to.push(parent.to_owned());
    reply.links.references.push(parent.to_owned());
    reply.links.server_thread = Some("board".to_owned());
    reply
}

fn fixture(dir: &Path, alias: bool) -> MailboxId {
    fixture_with(dir, alias, |_| {}).0
}

fn fixture_with(
    dir: &Path,
    alias: bool,
    customize: impl FnOnce(&mut NewMessage),
) -> (MailboxId, MessageId) {
    let mut storage = db(dir);
    let account = account(&mut storage, "ada@example.org", true);
    if alias {
        storage
            .insert_identity(
                account,
                &IdentityFields {
                    name: "Office".to_owned(),
                    address: EmailAddress::parse(ALIAS).unwrap(),
                    reply_to: None,
                    signature: String::new(),
                    signature_html: None,
                    signature_position: SignaturePosition::Below,
                    is_default: false,
                },
            )
            .unwrap();
    }
    let inbox = mailbox(&mut storage, account, "INBOX", MailboxRole::Inbox);
    let sent = mailbox(&mut storage, account, "Sent", MailboxRole::Sent);
    let junk = mailbox(&mut storage, account, "Junk", MailboxRole::Junk);
    let mut root = message(1, "Old question");
    root.links.message_id = Some("earlier@example.org".to_owned());
    root.links.server_thread = Some("board".to_owned());
    storage.insert_messages(inbox, vec![root]).unwrap();
    let mut outbound = message(2, TOPIC);
    outbound.links.message_id = Some(SENT_ID.to_owned());
    outbound
        .links
        .references
        .push("earlier@example.org".to_owned());
    outbound.links.server_thread = Some("board".to_owned());
    outbound.from = Some(person(ALIAS));
    outbound.to = vec![
        person("lin@example.org"),
        person("kim@example.org"),
        person("ada@example.org"),
    ];
    outbound.cc = vec![
        person("jules@example.org"),
        person("LIN@EXAMPLE.ORG"),
        person(ALIAS),
    ];
    outbound.bcc = vec![person("blind@example.org")];
    customize(&mut outbound);
    let id = storage
        .insert_messages(sent, vec![outbound])
        .unwrap()
        .added
        .first()
        .unwrap()
        .id;
    storage
        .insert_messages(
            inbox,
            vec![
                answer(3, "LIN@example.org", "Actual reply", SENT_ID),
                answer(
                    4,
                    "jules@example.org",
                    "Another branch",
                    "earlier@example.org",
                ),
                answer(5, "blind@example.org", "Hidden reply", SENT_ID),
            ],
        )
        .unwrap();
    storage
        .insert_messages(junk, vec![answer(7, "kim@example.org", "Spam", SENT_ID)])
        .unwrap();
    storage.set_mailbox_counts(sent, 1, 0).unwrap();
    storage.set_mailbox_counts(inbox, 4, 0).unwrap();
    (inbox, id)
}

fn review(app: &mut Headless, phone: bool) {
    open_review(app, phone);
    app.wait_for("No mail found 1 · Linked 1 · Check 1")
        .unwrap();
}

fn open_review(app: &mut Headless, phone: bool) {
    if phone {
        app.wait_for("label:Search mail").unwrap();
        app.press("role:button[Mailboxes]").unwrap();
    }
    app.wait_for(SENT).unwrap();
    app.press(SENT).unwrap();
    if phone {
        // The drawer covers the list until it has slid away.
        app.wait_for_gone("role:dialog[Mailboxes]", GONE).unwrap();
    }
    app.wait_for(TOPIC).unwrap();
    app.press(TOPIC).unwrap();
    app.wait_for("Body of Quarterly plans.").unwrap();
    app.wait_for(OPTIONS).unwrap();
    app.press(OPTIONS).unwrap();
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(PANEL).unwrap();
}

#[test]
fn required_recipient_picker_excludes_cc_bcc_and_self_and_reopens_with_only_those_waiting() {
    const REQUIRED: &str = "role:button[Wait for…]";
    const KIM: &str = "id:reply-audience >> label:Wait for kim@example.org";
    const LIN: &str = "id:reply-audience >> label:Wait for lin@example.org";
    const SAVE: &str = "role:button[Save reminder]";
    let dir = tempdir().unwrap();
    let (_, id) = fixture_with(dir.path(), true, |_| {});
    let mut app = desktop(dir.path());
    review(&mut app, false);
    app.press(REQUIRED).unwrap();
    app.wait_for(KIM).unwrap();
    app.wait_for(LIN).unwrap();
    for omitted in [
        "jules@example.org",
        "blind@example.org",
        "ada@example.org",
        ALIAS,
    ] {
        assert!(
            !app.screen()
                .matches(&format!("id:reply-audience >> label:Wait for {omitted}"))
                .unwrap()
        );
    }
    assert!(!app.screen().enabled(SAVE).unwrap());
    app.press(KIM).unwrap();
    app.wait_for("Selected 1 of 100 · still needed 1").unwrap();
    app.press(SAVE).unwrap();
    app.wait_for_gone("id:reply-audience", GONE).unwrap();
    assert_eq!(
        db(dir.path()).required_replies(id).unwrap(),
        ["kim@example.org"]
    );
    app.press(REQUIRED).unwrap();
    app.wait_for(KIM).unwrap();
    assert!(!app.screen().matches(LIN).unwrap());
    app.press("role:radio[Anyone]").unwrap();
    app.press(SAVE).unwrap();
    app.wait_for_gone("id:reply-audience", GONE).unwrap();
    let store = db(dir.path());
    assert!(store.required_replies(id).unwrap().is_empty());
    assert_eq!(store.reply_reminders().unwrap().len(), 1);
    assert!(store.outbox(None).unwrap().is_empty());
}

#[test]
fn one_unreadable_recipient_is_counted_in_the_singular() {
    let dir = tempdir().unwrap();
    fixture_with(dir.path(), false, |sent| sent.to.push(person("team list")));
    let mut app = desktop(dir.path());
    review(&mut app, false);
    app.wait_for("Skipped 1 unrecognized address.").unwrap();
}

#[test]
fn reviewing_group_replies_distinguishes_branches_omits_blind_addresses_and_opens_the_linked_mail()
{
    let dir = tempdir().unwrap();
    fixture(dir.path(), true);
    let mut app = desktop(dir.path());
    review(&mut app, false);
    app.wait_for(READ).unwrap();
    app.wait_for(OTHER).unwrap();
    app.wait_for(FOLLOW).unwrap();
    assert!(
        !app.screen()
            .matches("id:recipient-replies >> text:blind@example.org")
            .unwrap()
    );
    assert!(
        !app.screen()
            .matches("id:recipient-replies >> text:ada@example.org")
            .unwrap()
    );
    assert!(
        !app.screen()
            .matches("id:recipient-replies >> text:LIN@EXAMPLE.ORG")
            .unwrap()
    );
    app.press(READ).unwrap();
    app.wait_for_gone(PANEL, GONE).unwrap();
    app.wait_for("Body of Actual reply.").unwrap();
    assert!(db(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn reviewing_group_replies_only_drafts_to_one_person_as_the_original_identity() {
    let dir = tempdir().unwrap();
    fixture(dir.path(), true);
    let mut app = desktop(dir.path());
    review(&mut app, false);
    app.wait_for(FOLLOW).unwrap();
    app.press(FOLLOW).unwrap();
    app.wait_for("label:Subject").unwrap();
    app.wait_for("role:button[kim@example.org]").unwrap();
    assert_eq!(
        app.screen().input_text("label:Subject").unwrap(),
        Some("Following up on Quarterly plans")
    );
    assert!(db(dir.path()).outbox(None).unwrap().is_empty());
    app.press("role:button[Save draft]").unwrap();
    app.wait_for("Draft saved").unwrap();
    let db = db(dir.path());
    let entries = db.outbox(None).unwrap();
    assert_eq!(entries.len(), 1);
    let draft = entries.first().unwrap();
    assert_eq!(draft.item.kind, OutboxKind::SaveDraft);
    let raw = db.outbox_raw(draft.item.id).unwrap().unwrap();
    let mail = mail_parser::MessageParser::default().parse(&raw).unwrap();
    assert_eq!(mail.from().unwrap().first().unwrap().address(), Some(ALIAS));
    assert_eq!(
        mail.to().unwrap().first().unwrap().address(),
        Some("kim@example.org")
    );
    assert_eq!(mail.to().unwrap().iter().count(), 1);
    assert!(mail.cc().is_none() && mail.bcc().is_none());
    assert!(mail.in_reply_to().is_none());
    assert_eq!(mail.attachments().count(), 0);
    assert!(!mail.body_text(0).unwrap().contains("Body of"));
    for other in ["lin@example.org", "jules@example.org", "blind@example.org"] {
        assert!(!String::from_utf8_lossy(&raw).contains(other));
    }
}

#[test]
fn reviewing_group_replies_rechecks_new_mail_and_refuses_a_stale_nudge() {
    let dir = tempdir().unwrap();
    let inbox = fixture(dir.path(), true);
    let mut app = desktop(dir.path());
    review(&mut app, false);
    app.wait_for(FOLLOW).unwrap();
    db(dir.path())
        .insert_messages(
            inbox,
            vec![answer(10, "kim@example.org", "Just replied", SENT_ID)],
        )
        .unwrap();
    app.press(FOLLOW).unwrap();
    app.wait_for("text:/The message, recipients or related mail changed/")
        .unwrap();
    assert!(!app.screen().matches("label:Subject").unwrap());
    app.press("id:recipient-replies >> role:button[Refresh]")
        .unwrap();
    app.wait_for("No mail found 0 · Linked 2 · Check 1")
        .unwrap();
    app.wait_for("role:button[Open mail from kim@example.org]")
        .unwrap();
    assert!(!app.screen().matches(FOLLOW).unwrap());
    assert!(db(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn group_replies_reopen_the_same_single_person_draft_without_overwriting_edits() {
    let dir = tempdir().unwrap();
    fixture(dir.path(), true);
    let mut app = desktop(dir.path());
    review(&mut app, false);
    app.press(FOLLOW).unwrap();
    app.wait_for("label:Subject").unwrap();
    app.clear("label:Subject").unwrap();
    app.type_text("label:Subject", "Updated decision time")
        .unwrap();
    app.press("role:tab[Mail] >> nth=0").unwrap();
    app.wait_for(OPTIONS).unwrap();
    app.press(OPTIONS).unwrap();
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(FOLLOW).unwrap();
    app.press(FOLLOW).unwrap();
    app.wait_for("label:Subject").unwrap();
    assert_eq!(
        app.screen().input_text("label:Subject").unwrap(),
        Some("Updated decision time")
    );
    assert!(db(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn phone_group_replies_filter_and_do_not_substitute_a_deleted_alias() {
    let dir = tempdir().unwrap();
    fixture(dir.path(), false);
    let mut cfg = EngineConfig::new(nsh_app_fluxmail::test_root());
    cfg.viewport = Size::new(px(360.0), px(640.0));
    cfg.data_dir = Some(dir.path().to_owned());
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(cfg).unwrap();
    review(&mut app, true);
    let input = "label:Find recipient address";
    app.wait_for(input).unwrap();
    app.type_text(input, "kim@").unwrap();
    app.wait_for(FOLLOW).unwrap();
    app.wait_for_gone(READ, GONE).unwrap();
    assert!(!app.screen().enabled(FOLLOW).unwrap());
    app.clear(input).unwrap();
    app.type_text(input, "lin@").unwrap();
    app.wait_for(READ).unwrap();
    assert!(
        !app.screen()
            .matches("role:button[Review checklist…]")
            .unwrap()
    );
    check_phone_result(&app, READ);
    app.press(READ).unwrap();
    app.wait_for_gone(PANEL, GONE).unwrap();
    app.wait_for("Body of Actual reply.").unwrap();
}

fn check_phone_result(app: &Headless, result: &str) {
    let bounds = app.screen().layout(result).unwrap().unwrap();
    assert!(
        !bounds.hidden && !bounds.clipped,
        "{result} {bounds:?} list {:?} search {:?} panel {:?}",
        app.screen().layout("id:recipient-reply-list"),
        app.screen().layout("label:Find recipient address"),
        app.screen().layout(PANEL)
    );
}
