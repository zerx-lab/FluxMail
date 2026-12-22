//! What keeps the inbox short: pins, mail set aside, muted conversations and
//! the decisions about senders.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::rc::Rc;

use fluxmail_proto::{
    AccountId, Command, Event, JunkFilter, KeywordColor, KeywordHue, MailView, MailboxId,
    MailboxRole, MessageId, MessageScope, MessageSummary, Query, Response, ScopePage,
    ScopePageRequest, ScreenedSender, SenderCopies, SenderDecision, SenderGroup, SenderGroupCursor,
    SenderGrouping, SenderPolicies, ThreadId, sender_key,
};
use nsh_core::prelude::*;

use super::{Message, MoveKind, MoveReceipt, Moved, Store};

/// How far a count of set aside mail goes; a badge says "99+" above it.
const ASIDE_LIMIT: u32 = 100;
/// The most messages the engine gives or takes at once.
const BATCH: usize = 500;
/// [`BATCH`] as the limit of a query.
const PAGE: u32 = 500;

#[derive(Clone, Copy)]
pub(super) struct Triage {
    policies: Signal<Rc<SenderPolicies>>,
    screened: Signal<Rc<Vec<ScreenedSender>>>,
    /// The senders the open dialog asks about blocking.
    blocking: Signal<Option<Rc<[String]>>>,
    /// Tells the answer to the latest question from those to earlier ones.
    asked: Stored<u64>,
}

impl Triage {
    pub(super) fn new() -> Self {
        Self {
            policies: signal(Rc::default()),
            screened: signal(Rc::default()),
            blocking: signal(None),
            asked: stored(0),
        }
    }

    pub(super) fn reset(self, policies: SenderPolicies, screened: Vec<ScreenedSender>) {
        self.policies.set(Rc::new(policies));
        self.screened.set(Rc::new(screened));
    }

    pub(super) fn set_policies(self, policies: SenderPolicies) {
        self.policies.set(Rc::new(policies));
    }
}

/// What a decision about senders changed, and how to take exactly that back.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Decided {
    /// The senders the decision is new for.
    pub(crate) changed: Vec<String>,
    /// Those it already held for, which taking it back leaves alone.
    pub(crate) known: Vec<String>,
    /// The person's own addresses, left out: they cannot be blocked.
    pub(crate) own: Vec<String>,
    /// Those of `changed` accepted until then.
    accepted: Vec<String>,
    /// Those of `changed` blocked until then.
    blocked: Vec<String>,
}

/// What moving senders' stored mail to junk did.
pub(crate) struct Junked {
    /// What moved, for its Undo.
    pub(crate) receipt: Option<MoveReceipt>,
    /// How many messages stayed: their account has no junk folder.
    pub(crate) left: usize,
    /// What failed, and for how many messages when that is known. The other
    /// accounts' mail moved all the same.
    pub(crate) failure: Option<(Message, usize)>,
}

/// What became of commands that ran one after another.
#[derive(Default)]
pub(crate) struct Ran {
    pub(crate) moved: HashSet<MessageId>,
    pub(crate) deleted: Vec<MessageId>,
    /// The first failure, and how many messages all of them left as they
    /// were.
    pub(crate) failure: Option<(Message, usize)>,
}

impl Ran {
    /// Adds that `count` messages were left because of `error`.
    pub(crate) fn fail(&mut self, error: Message, count: usize) {
        let (_, left) = self.failure.get_or_insert((error, 0));
        *left = left.saturating_add(count);
    }
}

impl Store {
    /// The screening switch and the senders decided about (tracked).
    pub(crate) fn sender_policies(self) -> Rc<SenderPolicies> {
        self.triage.policies.get()
    }

    /// The strangers whose mail waits for a decision (tracked).
    pub(crate) fn screened_senders(self) -> Rc<Vec<ScreenedSender>> {
        self.triage.screened.get()
    }

    /// Opens the dialog that blocks `senders` once confirmed. The one entry
    /// to blocking, from the list, the commands and the reader.
    pub(crate) fn ask_block(self, senders: Vec<String>) {
        if !senders.is_empty() {
            self.triage.blocking.set(Some(senders.into()));
        }
    }

    /// The senders the block dialog asks about, while it is open (tracked).
    pub(crate) fn block_request(self) -> Option<Rc<[String]>> {
        self.triage.blocking.get()
    }

    pub(crate) fn close_block_request(self) {
        self.triage.blocking.try_set(None);
    }

    /// Asks again who waits. An answer that a later question overtook is
    /// dropped.
    pub(super) fn refresh_screened(self) {
        let turn = self.triage.asked.with(|asked| {
            *asked = asked.wrapping_add(1);
            *asked
        });
        self.run_operation(async move {
            let answer = self.request(Query::ScreenedSenders).await;
            if self.triage.asked.get() != turn {
                return;
            }
            match answer {
                Ok(Response::ScreenedSenders(senders)) => {
                    self.triage.screened.set(Rc::new(senders));
                }
                Ok(_) => log::warn!("the waiting senders were answered with something else"),
                Err(error) => self.report("triage.screened.failed", error),
            }
        });
    }

    /// How many messages are set aside, up to [`ASIDE_LIMIT`].
    pub(crate) async fn aside_count(self) -> Result<u32, Message> {
        let rows = self
            .messages(MessageScope::View(MailView::SetAside), None, ASIDE_LIMIT)
            .await?;
        Ok(u32::try_from(rows.len()).unwrap_or(ASIDE_LIMIT))
    }

    pub(crate) async fn set_pinned(
        self,
        messages: Vec<MessageId>,
        pinned: bool,
    ) -> Result<(), Message> {
        self.send_mail(Command::SetPinned { messages, pinned })
            .await
    }

    pub(crate) async fn set_aside(
        self,
        messages: Vec<MessageId>,
        aside: bool,
    ) -> Result<(), Message> {
        self.send_mail(Command::SetAside { messages, aside }).await
    }

    pub(crate) async fn mute_threads(
        self,
        threads: Vec<ThreadId>,
        muted: bool,
    ) -> Result<(), Message> {
        self.send_mail(Command::MuteThreads { threads, muted })
            .await
    }

    pub(crate) async fn set_sender_screening(self, enabled: bool) -> Result<(), Message> {
        self.send(Command::SetSenderScreening { enabled }).await
    }

    pub(crate) async fn accept_senders(self, senders: Vec<String>) -> Result<Decided, Message> {
        self.decide(senders, SenderDecision::Accept, Vec::new())
            .await
    }

    /// Blocks `senders`. The engine refuses a whole command that names an
    /// address of the person's own, so those are left out first; it fails
    /// when none remains.
    pub(crate) async fn block_senders(self, senders: Vec<String>) -> Result<Decided, Message> {
        let mine = self.own_senders().await?;
        let (own, senders): (Vec<String>, Vec<String>) =
            keys(&senders).partition(|sender| mine.contains(sender));
        if senders.is_empty() {
            return Err(Message::Label(if own.is_empty() {
                "triage.block.no_address"
            } else {
                "triage.block.own"
            }));
        }
        self.decide(senders, SenderDecision::Block, own).await
    }

    /// Sends the decision for the senders it is new for, as the engine knows
    /// them now, and remembers what it replaces.
    async fn decide(
        self,
        senders: Vec<String>,
        decision: SenderDecision,
        own: Vec<String>,
    ) -> Result<Decided, Message> {
        let Response::SenderPolicies(policies) = self.request(Query::SenderPolicies).await? else {
            return Err(Message::MailOperation);
        };
        let accepted: HashSet<String> = policies.accepted.into_iter().collect();
        let blocked: HashSet<String> = policies.blocked.into_iter().collect();
        let already = match decision {
            SenderDecision::Accept => &accepted,
            SenderDecision::Block => &blocked,
        };
        let (known, changed): (Vec<String>, Vec<String>) =
            keys(&senders).partition(|sender| already.contains(sender));
        let among = |before: &HashSet<String>| -> Vec<String> {
            changed
                .iter()
                .filter(|sender| before.contains(*sender))
                .cloned()
                .collect()
        };
        let decided = Decided {
            accepted: among(&accepted),
            blocked: among(&blocked),
            changed,
            known,
            own,
        };
        if !decided.changed.is_empty() {
            self.send(Command::DecideSenders {
                senders: decided.changed.clone(),
                decision,
            })
            .await?;
        }
        Ok(decided)
    }

    /// Forgets what was decided about `senders`.
    pub(crate) async fn forget_senders(self, senders: Vec<String>) -> Result<(), Message> {
        self.send(Command::ForgetSenders { senders }).await
    }

    /// Puts the senders of `decided` back to what was decided about them
    /// before. Mail already moved to a junk folder stays there.
    pub(crate) async fn take_back(self, decided: &Decided) -> Result<(), Message> {
        let undecided: Vec<String> = decided
            .changed
            .iter()
            .filter(|sender| {
                !decided.accepted.contains(sender) && !decided.blocked.contains(sender)
            })
            .cloned()
            .collect();
        if !undecided.is_empty() {
            self.forget_senders(undecided).await?;
        }
        for (senders, decision) in [
            (&decided.accepted, SenderDecision::Accept),
            (&decided.blocked, SenderDecision::Block),
        ] {
            if !senders.is_empty() {
                self.send(Command::DecideSenders {
                    senders: senders.clone(),
                    decision,
                })
                .await?;
            }
        }
        Ok(())
    }

    async fn own_senders(self) -> Result<HashSet<String>, Message> {
        let mut own: HashSet<String> = self.accounts.with_untracked(|accounts| {
            accounts
                .iter()
                .map(|account| sender_key(account.address.as_str()))
                .collect()
        });
        own.extend(
            self.identities()
                .await?
                .into_iter()
                .map(|identity| sender_key(identity.address.as_str())),
        );
        Ok(own)
    }

    /// Moves what `senders` have in the inboxes to each account's junk
    /// folder: every copy that lies there, whatever labels it also has. One
    /// account that fails keeps none of the others from it.
    pub(crate) async fn junk_existing(self, senders: Vec<String>) -> Junked {
        let folders = self.mailboxes.get_untracked();
        let mut moves = BTreeMap::<MailboxId, Vec<Moved>>::new();
        let mut left = 0_usize;
        let mut after = None;
        loop {
            let page = self
                .request(Query::SenderCopies(SenderCopies {
                    senders: senders.clone(),
                    role: MailboxRole::Inbox,
                    after,
                    limit: PAGE,
                }))
                .await
                .and_then(|response| match response {
                    Response::SenderCopies(page) => Ok(page),
                    _ => Err(Message::MailOperation),
                });
            let page = match page {
                Ok(page) => page,
                // Nothing has moved yet.
                Err(error) => {
                    return Junked {
                        receipt: None,
                        left: 0,
                        failure: Some((error, 0)),
                    };
                }
            };
            for message in &page.messages {
                let junk = folders.iter().find(|folder| {
                    folder.account == message.account
                        && folder.role == MailboxRole::Junk
                        && folder.selectable
                });
                match junk {
                    Some(junk) => moves
                        .entry(junk.id)
                        .or_default()
                        .push(Moved::new(message, junk.id, false)),
                    None => left = left.saturating_add(1),
                }
            }
            after = page.next;
            if after.is_none() {
                break;
            }
        }
        let commands = moves
            .iter()
            .flat_map(|(&to, moved)| {
                moved.chunks(BATCH).map(move |chunk| Command::MoveMessages {
                    messages: chunk.iter().map(|moved| moved.message).collect(),
                    to,
                })
            })
            .collect();
        let ran = self.run_each(commands).await;
        let receipt = MoveReceipt {
            moves: moves.into_values().flatten().collect(),
            kind: MoveKind::Spam,
        };
        Junked {
            receipt: receipt.keeping(|id| ran.moved.contains(&id)),
            left,
            failure: ran.failure,
        }
    }

    /// Runs every one of `commands`: one that fails, as when its account
    /// cannot, keeps none of the others from it.
    pub(crate) async fn run_each(self, commands: Vec<Command>) -> Ran {
        let mut ran = Ran::default();
        for command in commands {
            let (messages, moves) = match &command {
                Command::MoveMessages { messages, .. } | Command::MarkJunk { messages, .. } => {
                    (messages.clone(), true)
                }
                Command::SetFlags { messages, .. }
                | Command::CopyMessages { messages, .. }
                | Command::DeleteMessages { messages, .. } => (messages.clone(), false),
                _ => (Vec::new(), false),
            };
            let deletes = matches!(command, Command::DeleteMessages { .. });
            match self.send_mail(command).await {
                Ok(()) if moves => ran.moved.extend(messages),
                Ok(()) if deletes => ran.deleted.extend(messages),
                Ok(()) => {}
                Err(error) => ran.fail(error, messages.len()),
            }
        }
        ran
    }

    /// Says what failed, and for how many of `total` messages.
    pub(crate) fn report_unhandled(self, total: usize, (error, count): (Message, usize)) {
        const TITLE: &str = "notifications.message_action";
        if total > 1 {
            self.report_for(
                TITLE,
                nsh_core::t!("triage.unhandled", count = count).into(),
                error,
            );
        } else {
            self.report(TITLE, error);
        }
    }

    /// One page of what a scope lists, of its pinned messages or of one
    /// sender group's, newest first.
    pub(crate) async fn scope_page(self, request: ScopePageRequest) -> Result<ScopePage, Message> {
        match self.request(Query::ScopePage(request)).await? {
            Response::ScopePage(page) => Ok(page),
            _ => Err(Message::MailOperation),
        }
    }

    /// Every message `request` picks whose id is not above `highest`, page
    /// after page to the end: with the highest id of a count, none stored
    /// after it.
    pub(crate) async fn whole_scope(
        self,
        mut request: ScopePageRequest,
        highest: Option<MessageId>,
    ) -> Result<Vec<Rc<MessageSummary>>, Message> {
        request.limit = PAGE;
        let mut found = Vec::new();
        loop {
            let page = self.scope_page(request.clone()).await?;
            found.extend(
                page.messages
                    .into_iter()
                    .filter(|message| Some(message.id) <= highest)
                    .map(Rc::new),
            );
            request.after = page.next;
            if request.after.is_none() {
                return Ok(found);
            }
        }
    }

    /// One page of the senders, or the domains, that wrote what `scope` lists.
    pub(crate) async fn sender_groups(
        self,
        scope: MessageScope,
        by: SenderGrouping,
        before: Option<SenderGroupCursor>,
        limit: u32,
    ) -> Result<Vec<SenderGroup>, Message> {
        match self
            .request(Query::SenderGroups {
                scope,
                by,
                before,
                limit,
            })
            .await?
        {
            Response::SenderGroups(groups) => Ok(groups),
            _ => Err(Message::MailOperation),
        }
    }

    pub(crate) async fn junk_filter(self, account: AccountId) -> Result<JunkFilter, Message> {
        match self.request(Query::JunkFilter { account }).await? {
            Response::JunkFilter(filter) => Ok(filter),
            _ => Err(Message::MailOperation),
        }
    }

    pub(crate) async fn set_junk_filter(
        self,
        account: AccountId,
        enabled: bool,
    ) -> Result<(), Message> {
        self.send(Command::SetJunkFilter { account, enabled }).await
    }

    /// Moves messages between Outlook's Focused and Other tabs.
    pub(crate) async fn set_focused(
        self,
        messages: Vec<MessageId>,
        focused: bool,
    ) -> Result<(), Message> {
        self.send_mail(Command::SetFocused { messages, focused })
            .await
    }

    pub(crate) async fn keyword_colors(
        self,
        account: AccountId,
    ) -> Result<Vec<KeywordColor>, Message> {
        match self.request(Query::KeywordColors { account }).await? {
            Response::KeywordColors(colors) => Ok(colors),
            _ => Err(Message::MailOperation),
        }
    }

    pub(crate) async fn set_keyword_color(
        self,
        account: AccountId,
        keyword: String,
        color: KeywordHue,
    ) -> Result<(), Message> {
        self.send(Command::SetKeywordColor {
            account,
            keyword,
            color,
        })
        .await
    }

    /// Follows an account's junk filter for as long as the current owner
    /// lives.
    pub(crate) fn on_junk_filter(self, listener: impl Fn(&JunkFilter) + 'static) {
        let id = self.subscribe_events(move |event| {
            if let Event::JunkFilterChanged(filter) = event {
                listener(filter);
            }
        });
        cleanup(move || self.unsubscribe_event(id));
    }
}

/// `senders` as they are compared, sorted, once each, without blanks.
fn keys(senders: &[String]) -> impl Iterator<Item = String> + use<> {
    senders
        .iter()
        .map(|sender| sender_key(sender))
        .filter(|sender| !sender.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
}

/// The conversations of `messages`, once each.
pub(crate) fn threads_of(messages: &[MessageSummary]) -> Vec<ThreadId> {
    let mut threads: Vec<ThreadId> = messages.iter().map(|message| message.thread).collect();
    threads.sort_unstable();
    threads.dedup();
    threads
}

/// The senders of `messages` as they are compared, once each.
pub(crate) fn senders_of(messages: &[MessageSummary]) -> Vec<String> {
    let mut senders: Vec<String> = messages
        .iter()
        .filter_map(|message| message.from.as_ref())
        .map(|from| sender_key(&from.address))
        .filter(|sender| !sender.is_empty())
        .collect();
    senders.sort_unstable();
    senders.dedup();
    senders
}
