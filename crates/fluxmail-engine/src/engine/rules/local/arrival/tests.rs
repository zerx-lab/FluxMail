use fluxmail_proto::{
    AccountId, Command, EmailAddress, Endpoint, Event, IdentityFields, IdentityId, MailboxId,
    MailboxRole, MatchKind, MessageFlags, MessageSummary, OutboxItem, OutboxState, Query, Response,
    Rule, RuleAction, RuleCondition, Security, ServerSettings, SyncState, TextMatch, Vacation,
};

use crate::engine::rig::{self, Rig, Sent};
use crate::shared::Signals;
use crate::testing::{Call, imap_settings, unseen};
use crate::{Error, LocalRules, RemoteError, RemoteErrorKind, Storage, SubmissionFeatures, Uid};

use super::automatic_sender;

/// A running engine for an IMAP account with no ManageSieve server (so the
/// engine runs its rules), whose server has an `INBOX`, an `Archive` and a
/// `Trash`, and a submission server that keeps what it is sent.
struct Mail {
    rig: Rig,
    smtp: Sent,
}

impl Mail {
    fn start() -> Self {
        let fx = rig::server();
        fx.server.add_mailbox("Trash", Some(MailboxRole::Trash));
        let (rig, smtp) = Rig::sending(fx);
        Self { rig, smtp }
    }

    /// Sets the hold the engine sets only on a POP3 account, to see what the
    /// rules do under it.
    fn hold(&self) {
        self.rig
            .engine
            .shared
            .lock()
            .unwrap()
            .hold_downloads(self.rig.account, true);
    }

    /// A full round of the worker, which runs the rules on what the server
    /// delivered since the one before, and the outbox after them.
    fn sync(&self) {
        self.rig.sync();
    }

    fn deliver(&self, raw: &str) {
        self.rig
            .fx
            .server
            .deliver_raw("INBOX", raw.as_bytes(), unseen());
    }

    fn mailbox(&self, name: &str) -> MailboxId {
        self.rig.mailbox(name).id
    }

    fn messages(&self, name: &str) -> Vec<MessageSummary> {
        self.rig.messages(self.mailbox(name))
    }

    fn subjects(&self, name: &str) -> Vec<String> {
        let mut subjects: Vec<String> = self
            .messages(name)
            .into_iter()
            .map(|message| message.subject)
            .collect();
        subjects.sort();
        subjects
    }

    fn message(&self, name: &str, subject: &str) -> MessageSummary {
        self.messages(name)
            .into_iter()
            .find(|message| message.subject == subject)
            .unwrap_or_else(|| panic!("no message {subject} in {name}"))
    }

    /// Delivers `raw` as mail that was read elsewhere: it is no arrival, so
    /// that a sync lists it without storing its text.
    fn deliver_without_text(&self, raw: &str) -> Uid {
        self.rig.fx.server.deliver_raw(
            "INBOX",
            raw.as_bytes(),
            MessageFlags {
                seen: true,
                ..MessageFlags::default()
            },
        )
    }

    /// Whether the text of the message of the inbox with `subject` is stored.
    fn has_text(&self, subject: &str) -> bool {
        let id = self.message("INBOX", subject).id;
        self.rig.fx.storage.message_body(id).unwrap().is_some()
    }

    /// Runs the rules on the message of the inbox with `subject` while the
    /// server cannot be reached for its text, then syncs what they did.
    fn run_without_text(&self, subject: &str) -> Result<(), Error> {
        let id = self.message("INBOX", subject).id;
        let outcome = super::run(
            &self.rig.engine.shared,
            &Signals::default(),
            self.rig.account,
            &mut vec![id],
            &mut |_, _| {
                Err(RemoteError::new(RemoteErrorKind::Unreachable, "the line is down").into())
            },
        );
        self.sync();
        outcome
    }

    /// [`sync`](Self::sync) for a round that tells the person of a failure,
    /// and the round after it, which has nothing left to tell.
    fn sync_failing(&self) {
        self.rig.drain();
        self.rig
            .engine
            .execute(Command::Sync {
                account: Some(self.rig.account),
            })
            .unwrap();
        self.rig.until_failed();
        self.sync();
    }

    fn outbox(&self) -> Vec<OutboxItem> {
        let Response::Outbox(items) = self.rig.engine.query(Query::Outbox).unwrap() else {
            panic!("not the outbox");
        };
        items
    }

    fn set_rules(&self, rules: Vec<Rule>) {
        self.rig
            .engine
            .execute(Command::SetRules {
                account: self.rig.account,
                rules,
            })
            .unwrap();
    }

    fn set_vacation(&self, vacation: Vacation) {
        self.rig
            .engine
            .execute(Command::SetVacation {
                account: self.rig.account,
                vacation,
            })
            .unwrap();
    }

    fn add_alias(&self, address: &str) -> IdentityId {
        self.rig
            .engine
            .execute(Command::AddIdentity {
                account: self.rig.account,
                fields: IdentityFields {
                    name: String::new(),
                    address: EmailAddress::parse(address).unwrap(),
                    reply_to: None,
                    signature: String::new(),
                    signature_html: None,
                    is_default: false,
                    signature_position: fluxmail_proto::SignaturePosition::default(),
                },
            })
            .unwrap();
        let Response::Identities(identities) = self.rig.engine.query(Query::Identities).unwrap()
        else {
            panic!("not identities");
        };
        identities
            .into_iter()
            .find(|identity| identity.address.as_str() == address)
            .unwrap()
            .id
    }

    fn replied_to(&self, sender: &str) -> Option<i64> {
        self.rig
            .fx
            .storage
            .vacation_reply_sent(self.rig.account, sender)
            .unwrap()
    }
}

/// A message from `sender` to the account, with `extra` header lines
/// (each ended by CRLF) after the usual ones.
fn message(subject: &str, sender: &str, extra: &str) -> String {
    format!(
        "Return-Path: <{sender}>\r\nFrom: Sender <{sender}>\r\nTo: Ada <ada@example.com>\r\n\
         Subject: {subject}\r\nMessage-ID: <{subject_id}@example.org>\r\n{extra}\r\nBody\r\n",
        subject_id = subject.replace(' ', "-").to_lowercase()
    )
}

fn when(subject: &str, actions: Vec<RuleAction>) -> Rule {
    Rule {
        id: None,
        name: subject.to_owned(),
        enabled: true,
        all: true,
        conditions: vec![RuleCondition::Subject(TextMatch {
            how: MatchKind::Contains,
            value: subject.to_owned(),
            negated: false,
        })],
        actions,
        stop: false,
    }
}

fn away() -> Vacation {
    Vacation {
        seconds: None,
        fcc: None,
        enabled: true,
        subject: Some("Away".to_owned()),
        text: "Back on Monday.".to_owned(),
        html: None,
        from: None,
        until: Some(1_765_152_000),
        days: None,
        identity: None,
    }
}

const NOW: i64 = 1_764_547_200;
const DAY: i64 = 86_400;

#[test]
fn a_hold_keeps_the_rules_off_what_arrives_until_released() {
    let mail = Mail::start();
    let archive = mail.mailbox("Archive");
    mail.set_rules(vec![when("invoice", vec![RuleAction::MoveTo(archive)])]);
    mail.hold();
    mail.deliver(&message("invoice", "bill@example.org", ""));
    mail.sync();
    assert_eq!(mail.subjects("INBOX"), ["invoice"]);

    // The release asks for the round that takes the mail up again.
    mail.rig.drain();
    mail.rig
        .engine
        .execute(Command::HoldDownloads {
            id: mail.rig.account,
            hold: false,
        })
        .unwrap();
    let state = |wanted: SyncState| {
        mail.rig
            .until(|event| matches!(event, Event::SyncStateChanged(sync) if sync.state == wanted));
    };
    state(SyncState::Syncing);
    state(SyncState::Idle);
    assert_eq!(mail.subjects("Archive"), ["invoice"]);
}

#[test]
fn a_hold_changes_nothing_for_an_account_that_does_not_use_pop3() {
    let mail = Mail::start();
    let archive = mail.mailbox("Archive");
    mail.set_rules(vec![when("invoice", vec![RuleAction::MoveTo(archive)])]);
    mail.rig
        .engine
        .execute(Command::HoldDownloads {
            id: mail.rig.account,
            hold: true,
        })
        .unwrap();
    mail.deliver(&message("invoice", "bill@example.org", ""));
    mail.sync();
    assert_eq!(mail.subjects("Archive"), ["invoice"]);
}

#[test]
fn a_rule_pass_stuck_on_another_account_does_not_stall_this_one() {
    let mail = Mail::start();
    let archive = mail.mailbox("Archive");
    mail.set_rules(vec![when("invoice", vec![RuleAction::MoveTo(archive)])]);
    // As a pass waiting on a slow keychain would hold it.
    let other = mail
        .rig
        .engine
        .shared
        .rules_pass(AccountId::new(mail.rig.account.get() + 1));
    let _stuck = other.lock().unwrap();
    mail.deliver(&message("invoice", "bill@example.org", ""));
    mail.sync();
    assert_eq!(mail.subjects("Archive"), ["invoice"]);
}

#[test]
fn a_hold_set_during_a_pass_leaves_the_rest_of_it_queued() {
    let mail = Mail::start();
    let archive = mail.mailbox("Archive");
    let raws = ["first", "second"].map(|subject| message(subject, "bill@example.org", ""));
    for raw in &raws {
        mail.deliver_without_text(raw);
    }
    mail.sync();
    let mut every = when("", Vec::new());
    // A body condition has the pass ask for each message's text.
    every.conditions = vec![RuleCondition::Body(TextMatch {
        how: MatchKind::Contains,
        value: "Body".to_owned(),
        negated: false,
    })];
    every.actions = vec![RuleAction::MoveTo(archive)];
    mail.set_rules(vec![every]);
    let [first, second] = ["first", "second"].map(|subject| mail.message("INBOX", subject).id);
    let mut arrivals = vec![first, second];
    let signals = Signals::default();
    let mut read = raws.iter();
    let shared = &mail.rig.engine.shared;
    super::run(
        shared,
        &signals,
        mail.rig.account,
        &mut arrivals,
        &mut |id, _| {
            // The question is asked while the second message is read.
            if id == second {
                mail.hold();
            }
            Ok(read.next().unwrap().clone().into_bytes())
        },
    )
    .unwrap();

    assert_eq!(mail.subjects("Archive"), ["first"]);
    assert_eq!(mail.subjects("INBOX"), ["second"]);
    assert_eq!(arrivals, [first]);
    assert_eq!(signals.take_arrivals(), [second]);
}

#[test]
fn rules_flag_file_and_stop_what_arrives() {
    let mail = Mail::start();
    let archive = mail.mailbox("Archive");
    let trash = mail.mailbox("Trash");
    let mut stopping = when("invoice", vec![RuleAction::Flag]);
    stopping.stop = true;
    let mut off = when("invoice", vec![RuleAction::MoveTo(trash)]);
    off.enabled = false;
    let mut every = when("", Vec::new());
    every.conditions.clear();
    every.actions = vec![RuleAction::AddKeyword("Late".to_owned())];
    mail.set_rules(vec![
        when(
            "invoice",
            vec![
                RuleAction::MarkRead,
                RuleAction::AddKeyword("Bills".to_owned()),
                RuleAction::MoveTo(archive),
            ],
        ),
        stopping,
        off,
        every,
    ]);

    mail.deliver(&message("Your invoice", "shop@example.org", ""));
    mail.deliver(&message("Hello", "bob@example.org", ""));
    mail.sync();

    assert_eq!(mail.subjects("INBOX"), ["Hello"]);
    assert_eq!(mail.subjects("Archive"), ["Your invoice"]);
    let invoice = mail.message("Archive", "Your invoice");
    assert!(invoice.flags.seen);
    assert!(invoice.flags.flagged);
    assert_eq!(invoice.keywords, ["Bills"], "`stop` ends the rules");
    let hello = mail.message("INBOX", "Hello");
    assert!(!hello.flags.seen);
    assert_eq!(hello.keywords, ["Late"]);
    assert!(
        mail.subjects("Trash").is_empty(),
        "a rule that is off does nothing"
    );
}

#[test]
fn mail_the_person_puts_in_the_inbox_gets_no_rules_and_no_reply() {
    // Found right after it was put there, or only by a later round.
    for found_late in [false, true] {
        let fx = rig::server();
        fx.server.offer(|features| {
            features.uidplus = false;
            features.uid_move = true;
        });
        fx.server.deliver_raw(
            "Archive",
            message("Moved", "bob@example.org", "").as_bytes(),
            unseen(),
        );
        let (rig, smtp) = Rig::sending(fx);
        let mail = Mail { rig, smtp };
        let mut every = when("", vec![RuleAction::AddKeyword("Ruled".to_owned())]);
        every.conditions.clear();
        mail.set_rules(vec![every]);
        mail.set_vacation(away());
        let inbox = mail.mailbox("INBOX");
        if found_late {
            for uid in [1, 2] {
                mail.rig.fx.server.withhold("INBOX", uid);
            }
        }

        mail.rig
            .engine
            .execute(Command::MoveMessages {
                messages: vec![mail.message("Archive", "Moved").id],
                to: inbox,
            })
            .unwrap();
        mail.rig
            .engine
            .execute(Command::ImportMessages {
                mailbox: inbox,
                format: fluxmail_proto::MessageFormat::Eml,
                data: fluxmail_proto::Bytes(
                    message("Imported", "carol@example.org", "").into_bytes(),
                ),
            })
            .unwrap();
        mail.sync();
        assert_eq!(mail.rig.fx.server.uids_of("INBOX"), [1, 2]);
        mail.rig.fx.server.answer_for_all("INBOX");
        mail.deliver(&message("Theirs", "dave@example.org", ""));
        mail.sync();

        assert_eq!(
            mail.subjects("INBOX"),
            ["Imported", "Moved", "Theirs"],
            "found late: {found_late}"
        );
        for subject in ["Imported", "Moved"] {
            let own = mail.message("INBOX", subject);
            assert!(!own.flags.seen, "{subject} is unread, so it could be news");
            assert!(
                own.keywords.is_empty(),
                "{subject}, found late: {found_late}"
            );
        }
        assert_eq!(mail.message("INBOX", "Theirs").keywords, ["Ruled"]);
        for (sender, reply) in [
            ("bob@example.org", None),
            ("carol@example.org", None),
            ("dave@example.org", Some(NOW)),
        ] {
            assert_eq!(
                mail.replied_to(sender),
                reply,
                "{sender}, found late: {found_late}"
            );
        }
        assert_eq!(mail.smtp.all().len(), 1, "found late: {found_late}");
    }
}

#[test]
fn a_copy_stays_and_a_second_move_files_a_copy() {
    let mail = Mail::start();
    let archive = mail.mailbox("Archive");
    let trash = mail.mailbox("Trash");
    mail.set_rules(vec![
        when("copy me", vec![RuleAction::CopyTo(archive)]),
        when(
            "two homes",
            vec![RuleAction::MoveTo(archive), RuleAction::MoveTo(trash)],
        ),
    ]);

    mail.deliver(&message("Please copy me", "bob@example.org", ""));
    mail.deliver(&message("Two homes", "bob@example.org", ""));
    mail.sync();

    assert_eq!(mail.subjects("INBOX"), ["Please copy me"]);
    assert_eq!(mail.subjects("Archive"), ["Please copy me", "Two homes"]);
    assert_eq!(mail.subjects("Trash"), ["Two homes"]);
}

#[test]
fn a_folder_gets_a_message_once_however_many_rules_file_it_there() {
    let mail = Mail::start();
    let archive = mail.mailbox("Archive");
    let trash = mail.mailbox("Trash");
    mail.set_rules(vec![
        when("two rules", vec![RuleAction::MoveTo(archive)]),
        when("rules agree", vec![RuleAction::MoveTo(archive)]),
        when(
            "copy and move",
            vec![RuleAction::CopyTo(archive), RuleAction::MoveTo(archive)],
        ),
        when(
            "copy and delete",
            vec![RuleAction::CopyTo(trash), RuleAction::Delete],
        ),
    ]);

    mail.deliver(&message("Two rules agree", "bob@example.org", ""));
    mail.deliver(&message("Copy and move", "bob@example.org", ""));
    mail.deliver(&message("Copy and delete", "bob@example.org", ""));
    mail.sync();

    assert!(mail.subjects("INBOX").is_empty());
    assert_eq!(
        mail.subjects("Archive"),
        ["Copy and move", "Two rules agree"]
    );
    assert_eq!(mail.subjects("Trash"), ["Copy and delete"]);
}

#[test]
fn delete_files_the_message_in_the_trash() {
    let mail = Mail::start();
    mail.set_rules(vec![when("spam", vec![RuleAction::Delete])]);

    mail.deliver(&message("Cheap spam", "bob@example.org", ""));
    mail.sync();

    assert!(mail.subjects("INBOX").is_empty());
    assert_eq!(mail.subjects("Trash"), ["Cheap spam"]);
}

#[test]
fn a_rule_reads_the_header_and_the_body_it_has_to_fetch() {
    let mail = Mail::start();
    let archive = mail.mailbox("Archive");
    let wants = |condition| Rule {
        conditions: vec![condition],
        ..when("", vec![RuleAction::MoveTo(archive)])
    };
    let text = |value: &str| TextMatch {
        how: MatchKind::Contains,
        value: value.to_owned(),
        negated: false,
    };
    mail.set_rules(vec![
        wants(RuleCondition::Header {
            name: "x-tag".to_owned(),
            value: text("urgent"),
        }),
        wants(RuleCondition::Body(text("needle"))),
    ]);

    mail.deliver(&message(
        "Tagged",
        "bob@example.org",
        "X-Tag: Very URGENT\r\n",
    ));
    mail.deliver(&message("Plain", "bob@example.org", ""));
    mail.deliver(
        "Return-Path: <bob@example.org>\r\nFrom: bob@example.org\r\nTo: ada@example.com\r\n\
         Subject: Deep\r\nMessage-ID: <deep@example.org>\r\n\r\nA needle in the text.\r\n",
    );
    mail.sync();

    assert_eq!(mail.subjects("INBOX"), ["Plain"]);
    assert_eq!(mail.subjects("Archive"), ["Deep", "Tagged"]);
}

#[test]
fn a_forward_sends_the_message_as_it_is_and_never_to_the_account_itself() {
    let mail = Mail::start();
    mail.set_rules(vec![when(
        "forward me",
        vec![
            RuleAction::Forward(EmailAddress::parse("carol@example.net").unwrap()),
            RuleAction::Forward(EmailAddress::parse("ADA@example.com").unwrap()),
        ],
    )]);

    mail.deliver(&message("Please forward me", "bob@example.org", ""));
    mail.deliver(&message("Keep", "bob@example.org", ""));
    mail.sync();

    let sent = mail.smtp.all();
    assert_eq!(sent.len(), 1);
    let (envelope, raw) = &sent[0];
    assert_eq!(envelope.from, "ada@example.com");
    assert_eq!(envelope.recipients, ["carol@example.net"]);
    assert!(raw.contains("Subject: Please forward me\r\n"), "{raw}");
    assert!(
        raw.contains("Message-ID: <please-forward-me@example.org>"),
        "{raw}"
    );
    assert_eq!(mail.subjects("INBOX"), ["Keep", "Please forward me"]);
}

fn text(how: MatchKind, value: &str, negated: bool) -> TextMatch {
    TextMatch {
        how,
        value: value.to_owned(),
        negated,
    }
}

/// A rule that moves a message to `to` when `condition` holds.
fn files_when(condition: RuleCondition, to: MailboxId) -> Rule {
    Rule {
        conditions: vec![condition],
        ..when("", vec![RuleAction::MoveTo(to)])
    }
}

fn address(text: &str) -> EmailAddress {
    EmailAddress::parse(text).unwrap()
}

#[test]
fn wildcards_and_regular_expressions_match_what_arrives() {
    let mail = Mail::start();
    let archive = mail.mailbox("Archive");
    let trash = mail.mailbox("Trash");
    mail.set_rules(vec![
        files_when(
            RuleCondition::Subject(text(MatchKind::Matches, "invoice ??? *", false)),
            archive,
        ),
        files_when(
            RuleCondition::Subject(text(MatchKind::Regex, r"^order\s+#\d+$", false)),
            trash,
        ),
    ]);

    mail.deliver(&message("Invoice 123 for May", "shop@example.org", ""));
    mail.deliver(&message("Invoice 12 for May", "shop@example.org", ""));
    mail.deliver(&message("ORDER   #77", "shop@example.org", ""));
    mail.deliver(&message("An order #77 later", "shop@example.org", ""));
    mail.sync();

    assert_eq!(mail.subjects("Archive"), ["Invoice 123 for May"]);
    assert_eq!(mail.subjects("Trash"), ["ORDER   #77"]);
    assert_eq!(
        mail.subjects("INBOX"),
        ["An order #77 later", "Invoice 12 for May"]
    );
}

#[test]
fn the_envelope_conditions_read_the_return_path_and_the_delivery_headers() {
    let mail = Mail::start();
    let archive = mail.mailbox("Archive");
    let trash = mail.mailbox("Trash");
    mail.set_rules(vec![
        files_when(
            RuleCondition::EnvelopeFrom(text(MatchKind::Matches, "*@lists.example.org", false)),
            archive,
        ),
        files_when(
            RuleCondition::EnvelopeTo(text(MatchKind::Is, "alias@example.com", false)),
            trash,
        ),
    ]);

    mail.deliver(&message("List", "bounce@lists.example.org", ""));
    mail.deliver(&message(
        "Alias",
        "bob@example.org",
        "X-Original-To: alias@example.com\r\n",
    ));
    mail.deliver(&message(
        "Delivered",
        "bob@example.org",
        "Delivered-To: Alias@Example.com\r\n",
    ));
    mail.deliver(&message("Plain", "bob@example.org", ""));
    mail.sync();

    assert_eq!(mail.subjects("Archive"), ["List"]);
    assert_eq!(mail.subjects("Trash"), ["Alias", "Delivered"]);
    assert_eq!(mail.subjects("INBOX"), ["Plain"]);
}

#[test]
fn the_spam_score_and_the_virus_scan_are_what_the_filters_in_front_said() {
    let mail = Mail::start();
    let archive = mail.mailbox("Archive");
    let trash = mail.mailbox("Trash");
    mail.set_rules(vec![
        files_when(
            RuleCondition::SpamScore {
                at_least: 6,
                negated: false,
            },
            archive,
        ),
        files_when(RuleCondition::Virus { negated: false }, trash),
    ]);

    mail.deliver(&message("Spam", "bob@example.org", "X-Spam-Score: 5.7\r\n"));
    mail.deliver(&message("Mild", "bob@example.org", "X-Spam-Score: 4.9\r\n"));
    mail.deliver(&message("Unscored", "bob@example.org", ""));
    mail.deliver(&message(
        "Infected",
        "bob@example.org",
        "X-Virus-Status: Infected\r\n",
    ));
    mail.deliver(&message(
        "Clean",
        "bob@example.org",
        "X-Virus-Scanned: amavisd\r\n",
    ));
    mail.sync();

    assert_eq!(mail.subjects("Archive"), ["Spam"]);
    assert_eq!(mail.subjects("Trash"), ["Infected"]);
    assert_eq!(mail.subjects("INBOX"), ["Clean", "Mild", "Unscored"]);
}

#[test]
fn a_message_seen_before_is_a_duplicate_for_the_time_the_rule_names() {
    let mail = Mail::start();
    let archive = mail.mailbox("Archive");
    mail.set_rules(vec![files_when(
        RuleCondition::Duplicate {
            header: None,
            seconds: Some(60),
            negated: false,
        },
        archive,
    )]);
    let again = message("Same", "bob@example.org", "");

    mail.deliver(&again);
    mail.sync();
    assert_eq!(mail.subjects("INBOX"), ["Same"], "the first one is not");

    mail.rig.fx.clock.set(NOW + 59);
    mail.deliver(&again);
    mail.sync();
    assert_eq!(mail.subjects("Archive"), ["Same"], "the second one is");

    // Every sighting starts the time again: the third is still within a
    // minute of the second, the fourth is not.
    mail.rig.fx.clock.set(NOW + 118);
    mail.deliver(&again);
    mail.sync();
    assert_eq!(mail.subjects("Archive"), ["Same", "Same"]);

    mail.rig.fx.clock.set(NOW + 118 + 60);
    mail.deliver(&again);
    mail.sync();
    assert_eq!(mail.subjects("Archive").len(), 2);
    assert_eq!(mail.subjects("INBOX"), ["Same", "Same"]);
}

#[test]
fn a_duplicate_is_told_by_the_header_the_rule_names() {
    let mail = Mail::start();
    let archive = mail.mailbox("Archive");
    mail.set_rules(vec![files_when(
        RuleCondition::Duplicate {
            header: Some("X-Ticket".to_owned()),
            seconds: None,
            negated: false,
        },
        archive,
    )]);

    mail.deliver(&message("One", "bob@example.org", "X-Ticket: 17\r\n"));
    mail.deliver(&message("Two", "bob@example.org", "x-ticket:  17\r\n"));
    mail.deliver(&message("Three", "bob@example.org", "X-Ticket: 18\r\n"));
    mail.deliver(&message("Four", "bob@example.org", ""));
    mail.sync();

    assert_eq!(mail.subjects("Archive"), ["Two"]);
    assert_eq!(mail.subjects("INBOX"), ["Four", "One", "Three"]);
}

#[test]
fn discard_drops_the_message_unless_a_rule_files_it_somewhere() {
    let mail = Mail::start();
    let archive = mail.mailbox("Archive");
    mail.set_rules(vec![
        when("drop", vec![RuleAction::Discard]),
        when(
            "keep a copy",
            vec![RuleAction::CopyTo(archive), RuleAction::Discard],
        ),
        when(
            "moved",
            vec![RuleAction::MoveTo(archive), RuleAction::Discard],
        ),
    ]);

    mail.deliver(&message("Drop it", "bob@example.org", ""));
    mail.deliver(&message("Keep a copy", "bob@example.org", ""));
    mail.deliver(&message("Moved", "bob@example.org", ""));
    mail.deliver(&message("Stay", "bob@example.org", ""));
    mail.sync();

    assert_eq!(mail.subjects("INBOX"), ["Stay"]);
    assert_eq!(mail.subjects("Archive"), ["Keep a copy", "Moved"]);
    assert!(mail.subjects("Trash").is_empty(), "dropped, not deleted");
}

#[test]
fn redirect_sends_the_message_on_and_leaves_none_behind() {
    let mail = Mail::start();
    mail.set_rules(vec![when(
        "redirect me",
        vec![RuleAction::Redirect(address("carol@example.net"))],
    )]);

    mail.deliver(&message("Redirect me", "bob@example.org", ""));
    mail.deliver(&message("Keep", "bob@example.org", ""));
    mail.sync();

    let sent = mail.smtp.all();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0.recipients, ["carol@example.net"]);
    assert!(
        sent[0].1.contains("Subject: Redirect me\r\n"),
        "{}",
        sent[0].1
    );
    assert_eq!(mail.subjects("INBOX"), ["Keep"]);
    assert!(mail.subjects("Trash").is_empty());
}

#[test]
fn a_redirect_to_the_account_itself_keeps_the_message() {
    let mail = Mail::start();
    let own = || RuleAction::Redirect(address("ADA@example.com"));
    mail.set_rules(vec![
        when("round trip", vec![own()]),
        when(
            "one of two",
            vec![RuleAction::Redirect(address("carol@example.net")), own()],
        ),
    ]);

    mail.deliver(&message("Round trip", "bob@example.org", ""));
    mail.deliver(&message("One of two", "bob@example.org", ""));
    mail.sync();

    let sent = mail.smtp.all();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0.recipients, ["carol@example.net"]);
    assert_eq!(mail.subjects("INBOX"), ["One of two", "Round trip"]);
}

#[test]
fn a_redirect_of_a_message_that_cannot_be_read_keeps_it() {
    let mail = Mail::start();
    mail.deliver_without_text(&message("Redirect me", "bob@example.org", ""));
    mail.deliver_without_text(&message("Drop me", "bob@example.org", ""));
    mail.sync();
    mail.set_rules(vec![
        when(
            "redirect me",
            vec![RuleAction::Redirect(address("carol@example.net"))],
        ),
        when("drop me", vec![RuleAction::Discard]),
    ]);

    let failure = mail.run_without_text("Redirect me");
    assert!(
        matches!(failure, Err(Error::OutgoingInvalid(_))),
        "{failure:?}"
    );
    assert!(!mail.has_text("Drop me"));
    mail.run_without_text("Drop me").unwrap();

    assert!(mail.smtp.all().is_empty());
    assert_eq!(
        mail.subjects("INBOX"),
        ["Redirect me"],
        "a discard needs no text"
    );
}

#[test]
fn a_redirect_that_cannot_be_queued_keeps_the_message_and_the_other_actions() {
    let mail = Mail::start();
    let archive = mail.mailbox("Archive");
    mail.rig.engine.shared.submissions.smtp(
        mail.rig.account,
        SubmissionFeatures {
            max_size: Some(10),
            ..SubmissionFeatures::default()
        },
        NOW,
    );
    let redirect = || RuleAction::Redirect(address("carol@example.net"));
    mail.set_rules(vec![
        when("too large", vec![redirect(), RuleAction::Flag]),
        when("filed", vec![redirect(), RuleAction::MoveTo(archive)]),
    ]);

    mail.deliver(&message("Too large", "bob@example.org", ""));
    mail.deliver(&message("Filed", "bob@example.org", ""));
    mail.sync_failing();

    assert!(mail.smtp.all().is_empty());
    assert_eq!(mail.subjects("INBOX"), ["Filed", "Too large"]);
    assert!(mail.message("INBOX", "Too large").flags.flagged);
    assert!(mail.subjects("Archive").is_empty());
}

#[test]
fn a_message_is_filed_only_once_every_forward_is_sent() {
    // Deleted for good, or moved.
    for moved in [false, true] {
        let mail = Mail::start();
        let archive = mail.mailbox("Archive");
        let mut actions = vec![
            RuleAction::Redirect(address("carol@example.net")),
            RuleAction::Redirect(address("dave@example.net")),
        ];
        if moved {
            actions.push(RuleAction::MoveTo(archive));
        }
        mail.set_rules(vec![when("pass on", actions)]);
        mail.smtp.refuse(Some("dave@example.net"));

        mail.deliver(&message("Pass on", "bob@example.org", ""));
        mail.sync();
        mail.sync();

        assert_eq!(mail.smtp.all().len(), 1);
        assert_eq!(mail.subjects("INBOX"), ["Pass on"], "moved: {moved}");
        assert_eq!(mail.rig.fx.server.uids_of("INBOX"), [1]);
        assert!(mail.subjects("Archive").is_empty());
        let failed = mail.outbox();
        assert_eq!(failed.len(), 1);
        assert!(matches!(failed[0].state, OutboxState::Failed(_)));

        mail.smtp.refuse(None);
        mail.rig
            .engine
            .execute(Command::RetryOutgoing { id: failed[0].id })
            .unwrap();
        mail.sync();
        mail.sync();

        assert_eq!(mail.smtp.all().len(), 2);
        assert!(mail.outbox().is_empty());
        assert!(mail.subjects("INBOX").is_empty(), "moved: {moved}");
        assert!(mail.rig.fx.server.uids_of("INBOX").is_empty());
        assert_eq!(mail.subjects("Archive").len(), usize::from(moved));
        assert!(mail.subjects("Trash").is_empty());
    }
}

#[test]
fn a_forward_that_is_given_up_leaves_the_message_in_the_inbox() {
    let mail = Mail::start();
    mail.set_rules(vec![when(
        "pass on",
        vec![
            RuleAction::Redirect(address("carol@example.net")),
            RuleAction::Redirect(address("dave@example.net")),
        ],
    )]);
    // The entry that is given up is the first, so that the other is sent
    // after it.
    mail.smtp.refuse(Some("carol@example.net"));
    mail.deliver(&message("Pass on", "bob@example.org", ""));
    mail.sync();
    let failed = mail.outbox();
    assert_eq!(failed.len(), 1);

    mail.rig
        .engine
        .execute(Command::CancelOutgoing { id: failed[0].id })
        .unwrap();
    mail.sync();

    assert!(mail.outbox().is_empty());
    assert_eq!(mail.subjects("INBOX"), ["Pass on"]);
    assert_eq!(mail.rig.fx.server.uids_of("INBOX"), [1]);
}

#[test]
fn a_message_moved_by_hand_before_its_forward_is_sent_stays_there() {
    let mail = Mail::start();
    let archive = mail.mailbox("Archive");
    mail.set_rules(vec![when(
        "pass on",
        vec![RuleAction::Redirect(address("carol@example.net"))],
    )]);
    mail.smtp.refuse(Some("carol@example.net"));
    mail.deliver(&message("Pass on", "bob@example.org", ""));
    mail.sync();
    let failed = mail.outbox();

    mail.rig
        .engine
        .execute(Command::MoveMessages {
            messages: vec![mail.message("INBOX", "Pass on").id],
            to: archive,
        })
        .unwrap();
    mail.smtp.refuse(None);
    mail.rig
        .engine
        .execute(Command::RetryOutgoing { id: failed[0].id })
        .unwrap();
    mail.sync();
    mail.sync();

    assert_eq!(mail.smtp.all().len(), 1);
    assert_eq!(mail.subjects("Archive"), ["Pass on"]);
    assert_eq!(mail.rig.fx.server.uids_of("Archive").len(), 1);
}

#[test]
fn a_copy_the_server_refuses_keeps_the_message_in_the_inbox() {
    // Moved on, dropped, or sent on and dropped.
    let others = [
        |mail: &Mail| RuleAction::MoveTo(mail.mailbox("Trash")),
        |_: &Mail| RuleAction::Discard,
        |_: &Mail| RuleAction::Redirect(address("carol@example.net")),
    ];
    for (case, other) in others.into_iter().enumerate() {
        let mail = Mail::start();
        let archive = mail.mailbox("Archive");
        mail.set_rules(vec![when(
            "file me",
            vec![RuleAction::CopyTo(archive), other(&mail)],
        )]);
        mail.rig.fx.server.refuse(
            |call| matches!(call, Call::Copy { to, .. } | Call::Move { to, .. } if to == "Archive"),
        );

        mail.deliver(&message("File me", "bob@example.org", ""));
        mail.sync_failing();

        assert_eq!(mail.subjects("INBOX"), ["File me"], "case {case}");
        assert_eq!(mail.rig.fx.server.uids_of("INBOX"), [1], "case {case}");
        assert!(mail.subjects("Archive").is_empty(), "case {case}");
        assert!(mail.subjects("Trash").is_empty(), "case {case}");
        assert!(
            mail.rig
                .fx
                .storage
                .queued_ops(mail.rig.account)
                .unwrap()
                .is_empty(),
            "case {case}"
        );
    }
}

#[test]
fn a_rule_for_a_folder_that_is_gone_keeps_the_message_and_says_so() {
    let mail = Mail::start();
    let archive = mail.mailbox("Archive");
    let trash = mail.mailbox("Trash");
    mail.set_rules(vec![
        when(
            "copied",
            vec![RuleAction::CopyTo(archive), RuleAction::MoveTo(trash)],
        ),
        when("moved", vec![RuleAction::MoveTo(archive)]),
        when(
            "sent on",
            vec![
                RuleAction::Redirect(address("carol@example.net")),
                RuleAction::MoveTo(archive),
            ],
        ),
    ]);
    mail.rig.fx.server.remove_mailbox("Archive");

    for subject in ["Copied", "Moved", "Sent on"] {
        mail.deliver(&message(subject, "bob@example.org", ""));
        mail.sync_failing();
    }

    assert_eq!(mail.subjects("INBOX"), ["Copied", "Moved", "Sent on"]);
    assert!(mail.subjects("Trash").is_empty());
    assert_eq!(mail.smtp.all().len(), 1, "it is sent on all the same");
}

#[test]
fn a_rule_that_files_a_message_in_its_own_folder_keeps_it_there() {
    let mail = Mail::start();
    let inbox = mail.mailbox("INBOX");
    let archive = mail.mailbox("Archive");
    mail.set_rules(vec![
        when("kept", vec![RuleAction::MoveTo(inbox), RuleAction::Discard]),
        when(
            "both",
            vec![RuleAction::CopyTo(inbox), RuleAction::MoveTo(archive)],
        ),
        when(
            "sent on",
            vec![
                RuleAction::Redirect(address("carol@example.net")),
                RuleAction::CopyTo(inbox),
            ],
        ),
    ]);

    for subject in ["Kept", "Both", "Sent on"] {
        mail.deliver(&message(subject, "bob@example.org", ""));
    }
    mail.sync();
    mail.sync();

    assert_eq!(mail.subjects("INBOX"), ["Both", "Kept", "Sent on"]);
    assert_eq!(mail.rig.fx.server.uids_of("INBOX"), [1, 2, 3]);
    assert_eq!(mail.subjects("Archive"), ["Both"]);
    assert_eq!(mail.smtp.all().len(), 1);
}

#[test]
fn a_text_that_cannot_be_read_is_never_a_reason_to_drop_a_message() {
    let mail = Mail::start();
    let archive = mail.mailbox("Archive");
    mail.rig.fx.server.offer(|features| features.preview = true);
    let uid = mail.deliver_without_text(&message("Long letter", "bob@example.org", ""));
    mail.rig
        .fx
        .server
        .set_preview("INBOX", uid, "Dear Ada, the start");
    mail.sync();
    let drops_when = |condition| Rule {
        conditions: vec![condition],
        ..when("", vec![RuleAction::Discard])
    };
    mail.set_rules(vec![
        drops_when(RuleCondition::Duplicate {
            header: None,
            seconds: None,
            negated: true,
        }),
        drops_when(RuleCondition::Body(text(
            MatchKind::Contains,
            "invoice",
            true,
        ))),
        drops_when(RuleCondition::Body(text(
            MatchKind::Is,
            "Dear Ada, the start",
            false,
        ))),
    ]);
    assert!(!mail.has_text("Long letter"));
    mail.run_without_text("Long letter").unwrap();
    assert_eq!(mail.subjects("INBOX"), ["Long letter"]);

    // What the preview does hold, the text holds too.
    mail.set_rules(vec![files_when(
        RuleCondition::Body(text(MatchKind::Contains, "dear ada", false)),
        archive,
    )]);
    mail.run_without_text("Long letter").unwrap();
    assert_eq!(mail.subjects("Archive"), ["Long letter"]);
}

#[test]
fn a_forward_as_attachment_carries_the_message_in_a_message_of_its_own() {
    let mail = Mail::start();
    mail.set_rules(vec![when(
        "attach",
        vec![
            RuleAction::ForwardAsAttachment(address("carol@example.net")),
            RuleAction::ForwardAsAttachment(address("ada@example.com")),
        ],
    )]);

    mail.deliver(&message("Attach me", "bob@example.org", ""));
    mail.sync();

    let sent = mail.smtp.all();
    assert_eq!(sent.len(), 1, "never to the account itself: {sent:?}");
    let (envelope, raw) = &sent[0];
    assert_eq!(envelope.from, "ada@example.com");
    assert_eq!(envelope.recipients, ["carol@example.net"]);
    assert!(raw.contains("Subject: Fwd: Attach me\r\n"), "{raw}");
    assert!(raw.contains("Content-Type: message/rfc822"), "{raw}");
    assert!(raw.contains("forwarded.eml"), "{raw}");
    assert!(raw.contains("Auto-Submitted: auto-generated\r\n"), "{raw}");
    assert_eq!(mail.subjects("INBOX"), ["Attach me"], "the message stays");
}

#[test]
fn a_notification_is_a_short_message_of_its_own() {
    let mail = Mail::start();
    mail.set_rules(vec![
        when(
            "ping",
            vec![
                RuleAction::Notify {
                    to: address("carol@example.net"),
                    message: Some("Look at this".to_owned()),
                },
                RuleAction::Notify {
                    to: address("ada@example.com"),
                    message: None,
                },
            ],
        ),
        when(
            "plain",
            vec![RuleAction::Notify {
                to: address("dan@example.net"),
                message: None,
            }],
        ),
    ]);

    mail.deliver(&message("Ping", "bob@example.org", ""));
    mail.deliver(&message("Plain", "bob@example.org", ""));
    mail.sync();

    let mut sent = mail.smtp.all();
    sent.sort_by(|(left, _), (right, _)| left.recipients.cmp(&right.recipients));
    assert_eq!(sent.len(), 2, "{sent:?}");
    let (envelope, raw) = &sent[0];
    assert_eq!(envelope.recipients, ["carol@example.net"]);
    assert!(raw.contains("Subject: Notification: Ping\r\n"), "{raw}");
    assert!(raw.contains("Look at this"), "{raw}");
    assert!(raw.contains("Auto-Submitted: auto-notified\r\n"), "{raw}");
    let (envelope, raw) = &sent[1];
    assert_eq!(envelope.recipients, ["dan@example.net"]);
    assert!(
        raw.contains("New mail from bob@example.org: Plain"),
        "{raw}"
    );
    assert_eq!(mail.subjects("INBOX"), ["Ping", "Plain"]);
}

#[test]
fn the_automatic_reply_waits_the_seconds_the_person_chose() {
    let mail = Mail::start();
    let mut vacation = away();
    vacation.seconds = Some(3_600);
    mail.set_vacation(vacation);

    mail.deliver(&message("First", "bob@example.org", ""));
    mail.sync();
    mail.rig.fx.clock.set(NOW + 3_599);
    mail.deliver(&message("Too early", "bob@example.org", ""));
    mail.sync();
    assert_eq!(mail.smtp.all().len(), 1);

    mail.rig.fx.clock.set(NOW + 3_600);
    mail.deliver(&message("An hour later", "bob@example.org", ""));
    mail.sync();
    assert_eq!(mail.smtp.all().len(), 2);
}

#[test]
fn the_automatic_reply_answers_once_per_sender_and_period() {
    let mail = Mail::start();
    mail.set_vacation(away());

    mail.deliver(&message(
        "Lunch",
        "bob@example.org",
        "References: <older@example.org>\r\nIn-Reply-To: <older@example.org>\r\n",
    ));
    mail.sync();

    let sent = mail.smtp.all();
    assert_eq!(sent.len(), 1, "{sent:?}");
    let (envelope, raw) = &sent[0];
    assert_eq!(envelope.from, "ada@example.com");
    assert_eq!(envelope.recipients, ["bob@example.org"]);
    assert!(raw.contains("Auto-Submitted: auto-replied\r\n"), "{raw}");
    assert!(raw.contains("Subject: Away\r\n"), "{raw}");
    assert!(
        raw.contains("In-Reply-To: <lunch@example.org>\r\n"),
        "{raw}"
    );
    assert!(
        raw.contains("References: <older@example.org> <lunch@example.org>\r\n"),
        "{raw}"
    );
    assert!(raw.contains("Back on Monday."), "{raw}");
    assert_eq!(mail.replied_to("bob@example.org"), Some(NOW));

    mail.deliver(&message("Again", "bob@example.org", ""));
    mail.sync();
    assert_eq!(
        mail.smtp.all().len(),
        1,
        "the same sender is answered once a day"
    );

    mail.rig.fx.clock.set(NOW + DAY - 1);
    mail.deliver(&message("Still too early", "bob@example.org", ""));
    mail.sync();
    assert_eq!(mail.smtp.all().len(), 1);

    mail.rig.fx.clock.set(NOW + DAY);
    mail.deliver(&message("A day later", "bob@example.org", ""));
    mail.deliver(&message("Someone else", "dan@example.org", ""));
    mail.sync();
    let recipients: Vec<String> = mail
        .smtp
        .all()
        .into_iter()
        .flat_map(|(envelope, _)| envelope.recipients)
        .collect();
    assert_eq!(
        recipients,
        ["bob@example.org", "bob@example.org", "dan@example.org"]
    );
    assert_eq!(mail.replied_to("bob@example.org"), Some(NOW + DAY));
}

#[test]
fn the_automatic_reply_waits_the_days_the_person_chose() {
    let mail = Mail::start();
    let mut vacation = away();
    vacation.days = Some(3);
    mail.set_vacation(vacation);

    mail.deliver(&message("First", "bob@example.org", ""));
    mail.sync();
    mail.rig.fx.clock.set(NOW + 2 * DAY);
    mail.deliver(&message("Second", "bob@example.org", ""));
    mail.sync();
    assert_eq!(mail.smtp.all().len(), 1);

    mail.rig.fx.clock.set(NOW + 3 * DAY);
    mail.deliver(&message("Third", "bob@example.org", ""));
    mail.sync();
    assert_eq!(mail.smtp.all().len(), 2);
}

#[test]
fn the_automatic_reply_goes_out_as_the_chosen_identity() {
    let mail = Mail::start();
    let alias = mail.add_alias("alias@example.com");
    let mut vacation = away();
    vacation.identity = Some(alias);
    mail.set_vacation(vacation);

    mail.deliver(&message("Hi", "bob@example.org", ""));
    mail.sync();

    let sent = mail.smtp.all();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0.from, "alias@example.com");
    assert!(sent[0].1.contains("alias@example.com"), "{}", sent[0].1);
}

#[test]
fn the_automatic_reply_is_for_people_not_for_machines_or_mail_to_others() {
    let mail = Mail::start();
    mail.set_vacation(away());

    mail.deliver(&message(
        "Robot",
        "bob@example.org",
        "Auto-Submitted: auto-generated\r\n",
    ));
    mail.deliver(&message(
        "List id",
        "bob@example.org",
        "List-Id: <list.example.org>\r\n",
    ));
    mail.deliver(&message(
        "List post",
        "bob@example.org",
        "List-Post: <mailto:l@example.org>\r\n",
    ));
    mail.deliver(&message("Bulk", "bob@example.org", "Precedence: bulk\r\n"));
    mail.deliver(&message(
        "Junk precedence",
        "bob@example.org",
        "Precedence: junk\r\n",
    ));
    mail.deliver(&message("Daemon", "mailer-daemon@example.org", ""));
    mail.deliver(&message("No reply", "no-reply@example.org", ""));
    mail.deliver(&message("Bounce", "", ""));
    mail.deliver(&message("Self", "ada@example.com", ""));
    mail.deliver(
        "From: bob@example.org\r\nTo: Ada <ada@example.com>\r\nSubject: No return path\r\n\
         Message-ID: <norp@example.org>\r\n\r\nBody\r\n",
    );
    mail.deliver(
        "Return-Path: <bob@example.org>\r\nFrom: bob@example.org\r\nTo: crowd@example.org\r\n\
         Subject: Not to ada\r\nMessage-ID: <nta@example.org>\r\n\r\nBody\r\n",
    );
    mail.deliver(&message(
        "A person",
        "dan@example.org",
        "Auto-Submitted: no\r\n",
    ));
    mail.sync();

    let sent = mail.smtp.all();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0.recipients, ["dan@example.org"]);
    assert_eq!(mail.replied_to("bob@example.org"), None);
}

#[test]
fn the_automatic_reply_follows_its_dates() {
    let mail = Mail::start();
    let mut vacation = away();
    vacation.from = Some(NOW + 100);
    mail.set_vacation(vacation);

    mail.deliver(&message("Too soon", "bob@example.org", ""));
    mail.sync();
    assert!(mail.smtp.all().is_empty());

    mail.rig.fx.clock.set(NOW + 100);
    mail.deliver(&message("In time", "bob@example.org", ""));
    mail.sync();
    assert_eq!(mail.smtp.all().len(), 1);

    mail.rig.fx.clock.set(1_765_152_000);
    mail.deliver(&message("Too late", "dan@example.org", ""));
    mail.sync();
    assert_eq!(
        mail.smtp.all().len(),
        1,
        "the reply ended with its last day"
    );
}

#[test]
fn the_automatic_reply_answers_before_the_rules_move_the_message() {
    let mail = Mail::start();
    let archive = mail.mailbox("Archive");
    mail.set_rules(vec![when("hello", vec![RuleAction::MoveTo(archive)])]);
    mail.set_vacation(away());

    mail.deliver(&message("Hello", "bob@example.org", ""));
    mail.sync();

    assert_eq!(mail.subjects("Archive"), ["Hello"]);
    assert_eq!(mail.smtp.all().len(), 1);
}

#[test]
fn an_account_whose_rules_run_elsewhere_is_left_alone() {
    let mail = Mail::start();
    let mut settings = imap_settings();
    settings.sieve = Some(Endpoint {
        host: "sieve.example.com".to_owned(),
        port: 4190,
        security: Security::StartTls,
    });
    let storage = mail.rig.fx.storage.clone();
    storage
        .clone()
        .set_account_settings(mail.rig.account, &ServerSettings::Imap(settings))
        .unwrap();
    let archive = mail.mailbox("Archive");
    storage
        .clone()
        .set_local_rules(
            mail.rig.account,
            &LocalRules {
                rules: vec![when("hello", vec![RuleAction::MoveTo(archive)])],
                vacation: away(),
            },
        )
        .unwrap();

    mail.deliver(&message("Hello", "bob@example.org", ""));
    mail.sync();

    assert_eq!(mail.subjects("INBOX"), ["Hello"]);
    assert!(mail.smtp.all().is_empty());
}

#[test]
fn mail_the_rules_do_not_name_stays_unmarked() {
    let mail = Mail::start();
    mail.set_rules(vec![when("invoice", vec![RuleAction::MarkRead])]);

    mail.deliver(&message("Hello", "bob@example.org", ""));
    mail.sync();

    let hello = mail.message("INBOX", "Hello");
    assert!(!hello.flags.seen);
    assert!(hello.keywords.is_empty());
}

#[test]
fn machine_and_list_addresses_are_not_answered() {
    for address in [
        "mailer-daemon@example.org",
        "MAILER-DAEMON@example.org",
        "postmaster@example.org",
        "no-reply@example.org",
        "noreply@example.org",
        "donotreply@example.org",
        "bounces@example.org",
        "list-request@example.org",
        "list-bounces@example.org",
        "owner-list@example.org",
    ] {
        assert!(automatic_sender(address), "{address}");
    }
    for address in [
        "bob@example.org",
        "replies@example.org",
        "noreplyfan@example.org",
    ] {
        assert!(!automatic_sender(address), "{address}");
    }
}
