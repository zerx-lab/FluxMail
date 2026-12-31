//! A shared inbox can finish syncing, gain an answer or lose read access
//! while its user is writing. Drive those changes through the actual store.
mod saved;

use super::*;
use fluxmail_proto::{
    AccountSync, Mailbox, MailboxId, MailboxRights, MailboxRole, ReplyActivity, ReplyHistoryGap,
    ReplySource, SentReply, SyncState,
};
use nsh_testing::DialogAnswer::Press;

#[derive(Default)]
enum Check {
    #[default]
    Ready,
    Slow,
    Fails,
    Stuck,
}

#[derive(Default)]
pub(super) struct History {
    gap: Cell<Option<ReplyHistoryGap>>,
    delivered: Cell<Option<OutboxId>>,
    arrival: Cell<bool>,
    next: Cell<Check>,
    checks: Cell<Option<u32>>,
    replacement_parent: Cell<Option<&'static str>>,
}

impl Scripted {
    pub(super) fn reply_history(
        &self,
        source: ReplySource,
    ) -> BoxFuture<Result<Response, Failure>> {
        let script = &self.replies;
        if let ReplySource::SavedDraft(id) = source
            && !self.drafts.borrow().contains(&id.get())
        {
            return Box::pin(ready(unavailable()));
        }
        if let Some(count) = script.checks.get() {
            script.checks.set(Some(count + 1));
            self.tell(format!("check {}", count + 1));
        }
        let history_gap = script.gap.get();
        let answer = Response::ReplyActivity(ReplyActivity {
            sent_elsewhere: script.delivered.get().into_iter().collect(),
            source,
            parent: script.checks.get().map(|_| {
                script
                    .replacement_parent
                    .get()
                    .unwrap_or("ticket@example.org")
                    .to_owned()
            }),
            account: ACCOUNT,
            sent: script
                .arrival
                .get()
                .then_some(SentReply {
                    id: MessageId::new(99),
                    mailbox: MailboxId::new(8),
                    date: 1_890_000_000,
                })
                .into_iter()
                .collect(),
            queued: self
                .outbox
                .borrow()
                .iter()
                .filter(|item| item.id == OTHER_REPLY && item.state != OutboxState::Returned)
                .map(|item| item.id)
                .collect(),
            comparable: history_gap.is_none(),
            history_gap,
        });
        let check = script.next.take();
        Box::pin(async move {
            match check {
                Check::Ready => {}
                Check::Slow => timer(SLOW).await,
                Check::Fails => return unavailable(),
                Check::Stuck => return std::future::pending().await,
            }
            Ok(answer)
        })
    }

    fn folders(&self, account: AccountId) {
        let gap = self.replies.gap.get();
        self.emit(Event::MailboxesChanged {
            account,
            mailboxes: vec![Mailbox {
                account,
                id: MailboxId::new(8),
                role: MailboxRole::Sent,
                path: vec!["Sent".into()],
                total: u32::from(self.replies.arrival.get()),
                unread: 0,
                has_older: gap == Some(ReplyHistoryGap::OlderMessages),
                selectable: true,
                subscribed: true,
                shared: true,
                size: None,
                color: None,
                rights: (gap == Some(ReplyHistoryGap::Unreadable))
                    .then(|| MailboxRights::from_letters("l")),
            }],
        });
    }
}

#[component]
fn LiveReply() -> impl IntoElement {
    history_composer(Check::Ready)
}

#[component]
fn SlowOpening() -> impl IntoElement {
    history_composer(Check::Slow)
}

#[component]
fn TabOpening() -> impl IntoElement {
    history_composer_in(Check::Slow, true)
}

#[component]
fn FailedOpening() -> impl IntoElement {
    history_composer(Check::Fails)
}

#[component]
fn StuckOpening() -> impl IntoElement {
    history_composer(Check::Stuck)
}

fn history_composer(opening: Check) -> impl IntoElement {
    history_composer_in(opening, false)
}

fn history_composer_in(opening: Check, workbench: bool) -> impl IntoElement {
    let content = composer_in(
        Case {
            encrypted: false,
            ..NO_KEY
        },
        workbench,
    );
    track_history(opening);
    content
}

fn track_history(opening: Check) {
    let engine = ENGINE.with_borrow(Clone::clone).unwrap();
    engine.replies.checks.set(Some(0));
    engine.replies.next.set(opening);
    engine.replies.gap.set(Some(ReplyHistoryGap::NotSynced));
    watch_other_reply(Rc::clone(&engine));
    on_host_event("reply-history", move |value| {
        let idle = |account| {
            Event::SyncStateChanged(AccountSync {
                account,
                state: SyncState::Idle,
                retry_at: None,
            })
        };
        let script = &engine.replies;
        match value.as_str().unwrap() {
            "idle" => {
                script.gap.set(None);
                engine.emit(idle(ACCOUNT));
                return;
            }
            "other" => {
                engine.folders(AccountId::new(2));
                engine.emit(idle(AccountId::new(2)));
                return;
            }
            "ready" => script.gap.set(None),
            "older" => script.gap.set(Some(ReplyHistoryGap::OlderMessages)),
            "late" => {
                script.next.set(Check::Slow);
                script.gap.set(Some(ReplyHistoryGap::OlderMessages));
            }
            "lost" => script.gap.set(Some(ReplyHistoryGap::Unreadable)),
            "just-before-send" | "slow-on-send" => {
                if value.as_str() == Some("slow-on-send") {
                    script.next.set(Check::Slow);
                }
                script.gap.set(Some(ReplyHistoryGap::Unreadable));
                return;
            }
            "arrived" => script.arrival.set(true),
            _ => panic!("unexpected change"),
        }
        engine.folders(ACCOUNT);
    });
}

fn change(app: &mut Headless, event: &str) {
    app.send_host_event("reply-history", event.into()).unwrap();
}

const FIRST: &str = "text:/hasn’t finished its first sync/";
const UNKNOWN: &str = "text:/Other replies are unknown/";
const LOST: &str = "text:/can’t be opened or read/";

const OTHER_REPLY: OutboxId = OutboxId::new(51);

fn another_senders_reply(state: OutboxState) -> OutboxItem {
    OutboxItem {
        id: OTHER_REPLY,
        compose: ComposeId(700),
        account: AccountId::new(2),
        kind: OutboxKind::Send,
        subject: "Private subject".into(),
        to: Vec::new(),
        queued_at: 0,
        state,
        undo: None,
        scheduled: None,
        accepted: false,
        partial: false,
        meeting_notice: None,
        invitation_reply: None,
        undelivered: Vec::new(),
    }
}

fn watch_other_reply(engine: Rc<Scripted>) {
    on_host_event("other-reply", move |value| {
        let state = match value.as_str().unwrap() {
            "queue" => Some(OutboxState::Queued),
            "work" => Some(OutboxState::Working),
            "return" => Some(OutboxState::Returned),
            "remove" => None,
            "deliver" => {
                engine.replies.delivered.set(Some(OTHER_REPLY));
                None
            }
            _ => panic!("unexpected outbox change"),
        };
        *engine.outbox.borrow_mut() = state.map(another_senders_reply).into_iter().collect();
        engine.outbox_changed();
    });
}

#[test]
fn delivering_an_already_known_reply_does_not_introduce_a_second_reply() {
    #[component]
    fn KnownReply() -> impl IntoElement {
        let content = history_composer(Check::Ready);
        let engine = ENGINE.with_borrow(Clone::clone).unwrap();
        engine
            .outbox
            .borrow_mut()
            .push(another_senders_reply(OutboxState::Queued));
        content
    }

    let mut app = start(Root::of::<KnownReply>());
    app.wait_for("text:/Sent 0 · Outbox 1/").unwrap();
    assert!(!app.screen().matches("text:/Private subject/").unwrap());
    app.send_host_event("other-reply", "deliver".into())
        .unwrap();
    app.wait_for("text:/Sent via other accounts 1 · Outbox 0/")
        .unwrap();
    keep_answer(&mut app, "This message already has a reply");
}

#[test]
fn an_open_reply_follows_another_senders_queue_return_and_delivery() {
    let mut app = start(Root::of::<LiveReply>());
    app.wait_for(FIRST).unwrap();
    let change_queue = |app: &mut Headless, action: &str| {
        app.send_host_event("other-reply", action.into()).unwrap();
    };
    let queued = "text:/Sent 0 · Outbox 1/";
    change_queue(&mut app, "queue");
    app.wait_for(queued).unwrap();
    change_queue(&mut app, "work");
    change_queue(&mut app, "return");
    app.wait_for_gone(queued, LONG).unwrap();
    assert!(app.shows("Told: check 1, check 2, check 3"));
    change_queue(&mut app, "queue");
    app.wait_for(queued).unwrap();
    change_queue(&mut app, "remove");
    app.wait_for_gone(queued, LONG).unwrap();
    change_queue(&mut app, "queue");
    app.wait_for(queued).unwrap();
    change_queue(&mut app, "deliver");
    app.wait_for("text:/Sent via other accounts 1 · Outbox 0/")
        .unwrap();
    assert!(!app.screen().matches("text:/Private subject/").unwrap());
    keep_new_answer(&mut app);
}

fn keep_new_answer(app: &mut Headless) {
    keep_answer(app, "Another reply appeared while you were writing");
}

fn keep_answer(app: &mut Headless, expected: &str) {
    app.answer_dialogs_myself();
    let before = app.screen().dialogs().len();
    app.press(SEND).unwrap();
    app.wait_until("new answer", LONG, |s| s.dialogs().len() > before)
        .unwrap();
    assert_eq!(
        app.pending_dialog().unwrap().title.as_deref(),
        Some(expected)
    );
    app.answer_dialog(Press("Keep draft".into())).unwrap();
}

#[test]
fn arrivals_during_the_opening_check_are_compared_with_its_original_snapshot() {
    let mut app = start(Root::of::<SlowOpening>());
    app.wait_for("Told: check 1").unwrap();
    change(&mut app, "idle");
    change(&mut app, "arrived");
    app.run_for(SLOW).unwrap();
    app.wait_for("text:/Sent 1 · Outbox 0/").unwrap();
    assert!(app.shows("Told: check 1, check 2"));
    keep_new_answer(&mut app);
}

#[test]
fn a_live_reply_tracks_only_its_sent_folder_and_keeps_the_opening_comparison() {
    let mut app = start(Root::of::<LiveReply>());
    app.wait_for(FIRST).unwrap();
    change(&mut app, "idle");
    app.wait_for_gone(UNKNOWN, LONG).unwrap();
    change(&mut app, "older");
    app.wait_for("text:/Older messages in Sent/").unwrap();
    change(&mut app, "ready");
    app.wait_for_gone(UNKNOWN, LONG).unwrap();
    change(&mut app, "lost");
    app.wait_for(LOST).unwrap();
    change(&mut app, "ready");
    app.wait_for_gone(UNKNOWN, LONG).unwrap();
    change(&mut app, "other");
    change(&mut app, "ready");
    app.type_text("label:Subject", " office").unwrap();
    let edited = app
        .screen()
        .input_text("label:Subject")
        .unwrap()
        .unwrap()
        .to_owned();
    assert!(edited.contains("office"));
    change(&mut app, "arrived");
    app.wait_for("text:/Sent 1 · Outbox 0/").unwrap();
    assert!(app.shows("Told: check 1, check 2, check 3, check 4, check 5, check 6, check 7"));
    keep_new_answer(&mut app);
    assert_eq!(
        app.screen().input_text("label:Subject").unwrap(),
        Some(edited.as_str())
    );
}

#[test]
fn a_phone_reply_preserves_the_draft_when_sent_access_changes_just_before_send() {
    let mut app = start_phone(Root::of::<LiveReply>());
    app.wait_for(FIRST).unwrap();
    change(&mut app, "idle");
    app.wait_for_gone(UNKNOWN, LONG).unwrap();
    // The final check also overtakes a slower background check.
    change(&mut app, "late");
    app.wait_for("text:/check 3/").unwrap();
    app.answer_dialogs_myself();
    change(&mut app, "just-before-send");
    for action in ["Keep draft", "Reply anyway"] {
        let before = app.screen().dialogs().len();
        app.press(SEND).unwrap();
        app.wait_until("changed coverage", LONG, |s| s.dialogs().len() > before)
            .unwrap();
        let question = app.pending_dialog().unwrap();
        assert_eq!(
            question.title.as_deref(),
            Some("The available reply history changed")
        );
        assert!(
            question
                .message
                .as_deref()
                .unwrap()
                .contains("can’t be opened or read")
        );
        app.answer_dialog(Press(action.into())).unwrap();
        if action == "Keep draft" {
            app.wait_until("back to draft", LONG, |s| s.enabled(SEND) == Ok(true))
                .unwrap();
            app.wait_for(LOST).unwrap();
            app.run_for(SLOW).unwrap();
            assert!(app.screen().matches(LOST).unwrap());
            assert!(!app.screen().matches("text:/send plain/").unwrap());
        }
    }
    app.wait_for("text:/send plain/").unwrap();
}

#[test]
fn a_late_history_read_cannot_restore_a_superseded_gap() {
    let mut app = start(Root::of::<LiveReply>());
    app.wait_for(FIRST).unwrap();
    change(&mut app, "idle");
    app.wait_for_gone(UNKNOWN, LONG).unwrap();
    change(&mut app, "late");
    app.wait_for("text:/check 3/").unwrap();
    change(&mut app, "ready");
    app.wait_for("text:/check 4/").unwrap();
    app.run_for(SLOW + Duration::from_millis(1)).unwrap();
    assert!(!app.screen().matches(UNKNOWN).unwrap());
    app.answer_dialogs_myself();
    app.press(SEND).unwrap();
    app.wait_for("text:/send plain/").unwrap();
    assert!(app.screen().dialogs().is_empty());
}

#[test]
fn losing_access_before_the_opening_check_returns_is_reviewed_even_on_immediate_send() {
    let mut app = start(Root::of::<SlowOpening>());
    app.wait_for("Told: check 1").unwrap();
    // The first check has captured NotSynced but has not returned yet.
    change(&mut app, "just-before-send");
    app.answer_dialogs_myself();
    app.press(SEND).unwrap();
    app.run_for(SLOW).unwrap();
    assert!(!app.screen().matches("text:/send plain/").unwrap());
    app.wait_until("lost access", LONG, |s| !s.dialogs().is_empty())
        .unwrap();
    assert_eq!(
        app.pending_dialog().unwrap().title.as_deref(),
        Some("The available reply history changed")
    );
    app.answer_dialog(Press("Keep draft".into())).unwrap();
    app.wait_for(LOST).unwrap();
    app.wait_until("back to draft", LONG, |s| s.enabled(SEND) == Ok(true))
        .unwrap();
}

#[test]
fn stopping_a_pending_first_check_does_not_cancel_or_bypass_the_next_send() {
    let mut app = start_phone(Root::of::<SlowOpening>());
    app.wait_for("Told: check 1").unwrap();
    change(&mut app, "just-before-send");
    app.answer_dialogs_myself();
    app.press(SEND).unwrap();
    app.wait_for(STOP).unwrap();
    app.wait_for("Checking for replies…").unwrap();
    app.press(STOP).unwrap();
    app.wait_for_gone(STOP, LONG).unwrap();
    app.press(SEND).unwrap();
    app.run_for(SLOW).unwrap();
    assert!(!app.screen().matches("text:/send plain/").unwrap());
    app.wait_until("only the new attempt", LONG, |s| s.dialogs().len() == 1)
        .unwrap();
    assert!(app.shows("Told: check 1, check 2"));
    app.answer_dialog(Press("Keep draft".into())).unwrap();
    app.wait_until("back to draft", LONG, |s| s.enabled(SEND) == Ok(true))
        .unwrap();
    app.wait_for(LOST).unwrap();
}

#[test]
fn stopping_a_slow_final_review_does_not_open_its_dialog_afterwards() {
    let mut app = start(Root::of::<LiveReply>());
    app.wait_for(FIRST).unwrap();
    app.answer_dialogs_myself();
    change(&mut app, "slow-on-send");
    app.press(SEND).unwrap();
    app.wait_for(STOP).unwrap();
    app.press(STOP).unwrap();
    app.wait_for_gone(STOP, LONG).unwrap();
    app.run_for(SLOW).unwrap();
    assert!(app.screen().dialogs().is_empty());
    assert!(app.shows("Told: check 1, check 2"));
    assert!(app.screen().enabled(SEND).unwrap());
    change(&mut app, "idle");
    app.wait_for_gone(UNKNOWN, LONG).unwrap();
    app.press(SEND).unwrap();
    app.wait_for("text:/send plain/").unwrap();
}

#[test]
fn failed_or_stalled_initial_checks_still_allow_a_fresh_manual_reply_review() {
    for root in [Root::of::<FailedOpening>(), Root::of::<StuckOpening>()] {
        let mut app = start(root);
        app.wait_for("Told: check 1").unwrap();
        app.answer_dialogs_myself();
        app.press(SEND).unwrap();
        app.wait_for("text:/check 1, check 2, send plain/").unwrap();
        assert!(app.screen().dialogs().is_empty());
    }
}

#[test]
fn the_opening_check_survives_switching_to_mail_during_an_immediate_send() {
    let mut app = start(Root::of::<TabOpening>());
    app.wait_for("Told: check 1").unwrap();
    app.answer_dialogs_myself();
    change(&mut app, "just-before-send");
    app.press(SEND).unwrap();
    app.wait_for(STOP).unwrap();
    app.press("role:tab[Mail] >> nth=0").unwrap();
    app.wait_for_gone(SEND, LONG).unwrap();
    app.run_for(SLOW).unwrap();
    app.wait_until("review despite switching", LONG, |s| {
        !s.dialogs().is_empty()
    })
    .unwrap();
    assert_eq!(
        app.pending_dialog().unwrap().title.as_deref(),
        Some("The available reply history changed")
    );
    assert!(app.shows("Told: check 1, check 2"));
    app.answer_dialog(Press("Keep draft".into())).unwrap();
    app.press("role:tab[Re: Orbit]").unwrap();
    app.wait_for(LOST).unwrap();
    app.wait_until("still editable", LONG, |s| s.enabled(SEND) == Ok(true))
        .unwrap();
}

#[test]
fn the_opening_check_survives_remount_before_the_first_result() {
    let mut app = start(Root::of::<TabOpening>());
    app.wait_for("Told: check 1").unwrap();
    app.press("role:tab[Mail] >> nth=0").unwrap();
    app.wait_for_gone(SEND, LONG).unwrap();
    change(&mut app, "arrived");
    app.press("role:tab[Re: Orbit]").unwrap();
    app.wait_for(SEND).unwrap();
    assert!(app.shows("Told: check 1"));
    app.run_for(SLOW).unwrap();
    app.wait_for("text:/Sent 1 · Outbox 0/").unwrap();
    keep_new_answer(&mut app);
    assert!(app.shows("Told: check 1, check 2, check 3"));
}

#[test]
fn a_pending_opening_check_stays_with_its_tab_across_new_mail_and_another_original() {
    let mut app = start(Root::of::<TabOpening>());
    app.wait_for("Told: check 1").unwrap();
    app.send_host_event("another-draft", "new".into()).unwrap();
    app.wait_until("fresh draft", LONG, |s| {
        s.input_text("label:Subject") == Ok(Some(""))
    })
    .unwrap();
    assert!(!app.screen().matches(UNKNOWN).unwrap());
    assert!(app.shows("Told: check 1"));

    // The second original already has an answer at the time it opens.
    change(&mut app, "arrived");
    app.send_host_event("another-draft", "reply".into())
        .unwrap();
    app.wait_for("text:/Sent 1 · Outbox 0/").unwrap();
    app.run_for(SLOW).unwrap();
    keep_answer(&mut app, "This message already has a reply");
    app.wait_until("kept", LONG, |s| s.enabled(SEND) == Ok(true))
        .unwrap();
    app.press("role:tab[Re: Orbit] >> nth=0").unwrap();
    app.wait_for("Told: check 1, check 2, check 3, check 4")
        .unwrap();
    app.wait_for("text:/Sent 1 · Outbox 0/").unwrap();
    keep_new_answer(&mut app);
}

#[test]
fn a_gap_present_since_opening_does_not_interrupt_a_manual_reply() {
    let mut app = start(Root::of::<LiveReply>());
    app.wait_for(FIRST).unwrap();
    app.answer_dialogs_myself();
    app.press(SEND).unwrap();
    app.wait_for("text:/send plain/").unwrap();
    assert!(app.screen().dialogs().is_empty());
}
