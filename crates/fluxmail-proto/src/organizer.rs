//! Local work linked to a message. These fields never become server flags,
//! message headers or part of a reply.

use crate::{AccountId, Bytes, EmailAddress, MessageId, MessageSummary, ReplyReminder};
use serde::{Deserialize, Serialize};

/// A snapshot of the local copies in a folder scope. A message filed in
/// two folders counts twice, even when search would collapse the copies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalMailCoverage {
    /// Last successful scheduled or manual full mail round. Only populated
    /// for a single account. A completed round can still leave older history.
    #[serde(default)]
    pub last_sync: Option<i64>,
    pub messages: u64,
    /// Message text has been indexed, including bodies with no plain text.
    pub indexed: u64,
    /// The original message is held locally. Independent of text indexing.
    pub originals: u64,
    /// Folders known to have more history on their server.
    pub incomplete_folders: u64,
    /// Account and global counts include work waiting for another JMAP
    /// mailbox to reopen. Removing the account removes that work too.
    pub tasks: u64,
    pub expenses: u64,
    /// Files the person explicitly kept for offline use.
    pub offline_files: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    #[default]
    Open,
    Waiting,
    Done,
}

/// Reusable private labels from the active version of a local follow-up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskLabelField {
    Project,
    Person,
    /// Names on individual steps, independent of the task's own person.
    StepOwner,
}

/// One action in a local follow-up. Its deadline and alarm are independent.
/// The person is a private label, not an address or an assignment.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TaskStep {
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub person: String,
    #[serde(default)]
    pub done: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remind_at: Option<i64>,
}

impl TaskStep {
    pub const MAX_TITLE: usize = 240;

    /// For newly entered text. Invisible formatting, joiners and variation
    /// selectors may be part of a name, but cannot be its entire content.
    /// Keep storage validation separate so older checklists can be repaired
    /// or restored without rewriting unrelated actions.
    pub fn has_visible_text(text: &str) -> bool {
        text.chars().any(|ch| {
            !ch.is_whitespace()
                && !ch.is_control()
                && !matches!(
                    ch,
                    '\u{00ad}' | '\u{034f}' | '\u{061c}'
                        | '\u{115f}'..='\u{1160}' | '\u{17b4}'..='\u{17b5}'
                        | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}'
                        | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
                        | '\u{2800}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}'
                        | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fff8}'
                        | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}'
                        | '\u{e0000}'..='\u{e0fff}'
                )
        })
    }

    pub fn is_valid(&self) -> bool {
        !self.title.is_empty()
            && valid_line(&self.title, Self::MAX_TITLE)
            && MailTask::valid_label(&self.person)
            && self
                .due
                .is_none_or(|at| (-62_135_596_800..=253_402_300_799).contains(&at))
            && self.remind_at.is_none_or(|at| {
                !self.done
                    && (-62_135_596_800..=253_402_300_799).contains(&at)
                    && self.due.is_none_or(|end| at <= end)
            })
    }
}

/// A change to explicitly selected open actions. Completing the last
/// action still leaves the parent follow-up and its reminders alone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStepChange {
    Assign(String),
    Complete,
}

/// The action positions refer to this exact, reviewed version of the
/// message. A filtered list position is never sent to the engine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskStepSelection {
    pub expected: OrganizerItem,
    /// Zero-based, strictly increasing positions in the original array.
    pub indices: Vec<u32>,
}

impl TaskStepSelection {
    pub const MAX_MESSAGES: usize = 50;

    /// Shared by the engine and the local undo snapshot.
    pub fn edited_task(&self, change: &TaskStepChange) -> Option<MailTask> {
        let mut task = self.expected.record.task.clone()?;
        if task.status == TaskStatus::Done
            || self.indices.is_empty()
            || self.indices.len() > task.steps.len()
            || task.steps.len() > MailTask::MAX_STEPS
        {
            return None;
        }
        if let TaskStepChange::Assign(name) = change
            && (!MailTask::valid_label(name) || !TaskStep::has_visible_text(name))
        {
            return None;
        }
        let mut previous = None;
        for &index in &self.indices {
            let action = task.steps.get_mut(usize::try_from(index).ok()?)?;
            if action.done || previous.is_some_and(|last| last >= index) {
                return None;
            }
            previous = Some(index);
            match change {
                TaskStepChange::Assign(name) => action.person.clone_from(name),
                TaskStepChange::Complete => {
                    action.done = true;
                    action.remind_at = None;
                }
            }
        }
        Some(task)
    }
}

/// A locally observed change of completion. Existing work with no recorded
/// event has an unknown completion date, never the message date.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TaskActivity {
    pub at: i64,
    pub done: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MailTask {
    pub status: TaskStatus,
    /// Seconds since the epoch. A due date is independent of a reply reminder.
    pub due: Option<i64>,
    /// Optional one-shot alarm. Cleared when delivered or completed.
    #[serde(default)]
    pub remind_at: Option<i64>,
    /// Private local labels, never a server assignment or recipient list.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project: String,
    /// The person following up, or the person awaited on a waiting task.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub person: String,
    pub note: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<TaskStep>,
    /// In write order. Only the engine stamps transitions on ordinary edits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub activity: Vec<TaskActivity>,
    /// Local decisions are edited only through the version review command.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviews: Vec<crate::ReviewVersion>,
}

impl MailTask {
    pub const MAX_STEPS: usize = 50;
    pub const MAX_ACTIVITY: usize = 256;

    /// Keep a bounded journal, including repeated reopenings during one
    /// week. Time stamps can go backwards after changing the device clock.
    pub fn track_completion(&mut self, previous: Option<&Self>, now: i64) {
        self.activity.clear();
        if let Some(previous) = previous {
            self.activity.clone_from(&previous.activity);
        }
        let done = self.status == TaskStatus::Done;
        if done != previous.is_some_and(|old| old.status == TaskStatus::Done) {
            if self.activity.len() >= Self::MAX_ACTIVITY {
                self.activity.remove(0);
            }
            self.activity.push(TaskActivity { at: now, done });
        }
    }

    pub fn active_during(&self, start: i64, end: i64) -> bool {
        self.activity
            .iter()
            .any(|event| (start..end).contains(&event.at))
    }

    /// The storage index tracks a single next wake-up per message. Removing
    /// the first alarm must leave later ones available for the next pass.
    pub fn next_alarm(&self) -> Option<i64> {
        self.remind_at
            .into_iter()
            .chain(self.steps.iter().filter_map(|step| step.remind_at))
            .min()
    }

    pub fn clear_alarms_through(&mut self, until: i64) -> u32 {
        let mut removed = 0;
        for alarm in std::iter::once(&mut self.remind_at)
            .chain(self.steps.iter_mut().map(|step| &mut step.remind_at))
        {
            if alarm.is_some_and(|at| at <= until) {
                *alarm = None;
                removed += 1;
            }
        }
        removed
    }

    pub fn has_open_steps(&self) -> bool {
        self.steps.iter().any(|step| !step.done)
    }

    pub fn completed_steps(&self) -> usize {
        self.steps.iter().filter(|step| step.done).count()
    }

    /// Both labels appear on a single line in a handoff. An empty label
    /// deliberately removes the value.
    pub fn valid_label(text: &str) -> bool {
        valid_line(text, 120)
    }
}

fn valid_line(text: &str, limit: usize) -> bool {
    text.len() == text.trim().len()
        && text.chars().count() <= limit
        && !text.chars().any(|ch| {
            ch.is_control() || matches!(ch, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpenseStatus {
    #[default]
    Pending,
    Submitted,
    Reimbursed,
    Ignored,
}

/// A private, explicit association. Names survive device transfer, but a
/// local MIME reference must be reselected on the destination device.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ExpenseFile {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<crate::AttachmentRef>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Expense {
    pub status: ExpenseStatus,
    /// Decimal amount in hundredths. No currency conversion or floating point.
    pub hundredths: Option<u64>,
    /// Three uppercase letters when an amount is entered.
    pub currency: String,
    pub number: String,
    pub note: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub originals: Vec<ExpenseFile>,
    /// Independent invoices in the same mail. Stored as one versioned
    /// value with the first invoice. Child entries cannot nest further.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional: Vec<Expense>,
}

impl Expense {
    pub const MAX_LINES: usize = 50;
    pub const MAX_ORIGINALS: usize = 20;

    pub fn lines(&self) -> impl Iterator<Item = &Self> {
        std::iter::once(self).chain(&self.additional)
    }

    pub fn line(&self, index: usize) -> Option<&Self> {
        if index == 0 {
            Some(self)
        } else {
            self.additional.get(index - 1)
        }
    }

    /// A copy suitable for a one-invoice report. Never include the other
    /// invoices, their private notes or their original-file references.
    pub fn standalone(&self) -> Self {
        Self {
            status: self.status,
            hundredths: self.hundredths,
            currency: self.currency.clone(),
            number: self.number.clone(),
            note: self.note.clone(),
            originals: self.originals.clone(),
            additional: Vec::new(),
        }
    }

    /// Unicode White_Space, also used by SQL for numbers copied from PDFs.
    pub const NUMBER_SPACING: &str = concat!(
        "\t\n\u{b}\u{c}\r \u{85}\u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}",
        "\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}"
    );

    /// Compare whole numbers, ignoring spacing and ASCII case. Keep
    /// punctuation and leading zeros. An empty key never matches.
    pub fn number_key(text: &str) -> String {
        text.chars()
            .filter(|ch| !Self::NUMBER_SPACING.contains(*ch))
            .map(|ch| ch.to_ascii_lowercase())
            .collect()
    }
}

/// Updated as a pair with an expected previous value. Empty records are removed.
#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageRecord {
    pub task: Option<MailTask>,
    pub expense: Option<Expense>,
    /// Different work saved on another label of the same server message.
    /// Only the primary task rings. Only the current expense and its
    /// independent invoice lines are counted, never older versions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_tasks: Vec<MailTask>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_expenses: Vec<Expense>,
}

impl MessageRecord {
    /// When a server label disappears, keep the surviving copy's edits,
    /// fill any missing fields and retain distinct versions for review.
    pub fn merge_copies(&mut self, other: &Self) {
        fn merge<T: Eq + std::hash::Hash + Clone>(
            active: &mut Option<T>,
            alternatives: &mut Vec<T>,
            from: &Option<T>,
            pending: &[T],
        ) {
            if active.is_none() {
                active.clone_from(from);
            }
            if from.is_none() && pending.is_empty() {
                return;
            }
            let mut known: std::collections::HashSet<_> =
                active.iter().chain(alternatives.iter()).collect();
            let additional: Vec<_> = from
                .iter()
                .chain(pending)
                .filter(|&item| known.insert(item))
                .cloned()
                .collect();
            alternatives.extend(additional);
        }
        merge(
            &mut self.task,
            &mut self.other_tasks,
            &other.task,
            &other.other_tasks,
        );
        merge(
            &mut self.expense,
            &mut self.other_expenses,
            &other.expense,
            &other.other_expenses,
        );
    }

    /// A restore never replaces an existing task or expense, even if only
    /// a single field in it would change.
    pub fn with_additions(mut self, extra: &Self) -> Option<Self> {
        if (self.task.is_some() && extra.task.is_some())
            || (self.expense.is_some() && extra.expense.is_some())
        {
            return None;
        }
        if let Some(task) = &extra.task {
            self.task = Some(task.clone());
            self.other_tasks.clone_from(&extra.other_tasks);
        }
        if let Some(expense) = &extra.expense {
            self.expense = Some(expense.clone());
            self.other_expenses.clone_from(&extra.other_expenses);
        }
        Some(self)
    }
}

/// A separate, opt-in transfer file. Never bundled into the settings backup.
pub const RECORD_ARCHIVE_LIMIT: u32 = 8 * 1024 * 1024;

/// Local actions that can exist without a task or a receipt. Only a
/// pending reply reminder can be carried to another device.
#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RecordState {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub set_aside: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snoozed_until: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_due: Option<i64>,
    /// A nonempty list requires a verified answer from each visible To recipient.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub required: Vec<String>,
}

impl RecordState {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordStateCounts {
    pub set_aside: u32,
    pub snoozed: u32,
    pub reply_reminders: u32,
}

impl RecordStateCounts {
    pub fn of(states: impl IntoIterator<Item = RecordState>) -> Self {
        let mut counts = Self::default();
        for state in states {
            counts.set_aside += u32::from(state.set_aside);
            counts.snoozed += u32::from(state.snoozed_until.is_some());
            counts.reply_reminders += u32::from(state.reply_due.is_some());
        }
        counts
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordArchive {
    pub data: Bytes,
    pub written: u32,
    pub skipped: u32,
    /// Rows belonging to suspended mail or waiting for the original
    /// message to return. These are neither exported nor counted as skips.
    #[serde(default)]
    pub parked: u32,
    /// Binds the review to the open mailbox. Never added to the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mailbox: Option<String>,
    /// Show the actual delegated destination separately from the login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegate: Option<crate::TransferDelegate>,
    #[serde(default)]
    pub states: RecordStateCounts,
}

/// Links are local to this preview. The engine resolves them again before
/// import so a concurrent move, sync or edit cannot change the reviewed set.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordAddition {
    pub index: u32,
    pub message: MessageId,
    pub task: bool,
    pub expense: bool,
    pub reminder: bool,
    #[serde(default, skip_serializing_if = "RecordState::is_empty")]
    pub state: RecordState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordImport {
    pub address: EmailAddress,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegate: Option<crate::TransferDelegate>,
    pub account: Option<AccountId>,
    pub additions: Vec<RecordAddition>,
    /// Individual records or actions already present locally.
    pub kept: u32,
    /// Unmatched or ambiguous messages.
    pub unmatched: u32,
    pub expired_reminders: u32,
    #[serde(default)]
    pub answered: u32,
    /// A reply reminder requires a matching message in Sent.
    #[serde(default)]
    pub outside_sent: u32,
    /// The destination cannot confirm the entire set of required people.
    /// Never turn these into reminders which any reply could dismiss.
    #[serde(default)]
    pub unverified_recipients: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskFilter {
    Active,
    /// Open or waiting primary task with at least one unfinished step.
    OpenSteps,
    /// Open or waiting primary task with an unfinished step that has no
    /// owner of its own, regardless of the person on the task.
    UnassignedSteps,
    /// Open or waiting, due at or before the supplied second.
    DueBy(i64),
    /// Open or waiting, due in (after, through]. Both times use Unix
    /// seconds so a caller can choose the local end of a short or long day.
    DueWithin {
        after: i64,
        through: i64,
    },
    /// Open or waiting, due strictly after the supplied second.
    DueAfter(i64),
    /// Project report only. Match a primary task in any current status
    /// whose message, effective deadline, completion or reopening falls
    /// in [start, end). Local week boundaries expressed in Unix seconds.
    /// Requires a TeamTasks view, one account and a named project.
    Week {
        start: i64,
        end: i64,
    },
    /// Open or waiting without a local, reply or server deadline.
    Undated,
    Waiting,
    Deferred,
    Starred,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpenseFilter {
    /// File names and subjects that look like receipts, plus recorded expenses.
    All,
    Unreviewed,
    /// Saved receipts with a number repeated within the same account.
    Duplicates,
    /// Other current receipts with this exact number in one account.
    /// Used when editing a receipt, including a number not yet saved.
    SameNumber {
        except: MessageId,
    },
    Status(ExpenseStatus),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupFilter {
    Largest,
    AtLeast(u32),
    Before(i64),
    WithFiles,
    Subscriptions,
    /// All supplied conditions must hold for the same message. Ordinary
    /// cleanup exclusions and protections on other labels still apply.
    Matching(CleanupCriteria),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CleanupCriteria {
    /// Inclusive byte limit. Unknown sizes never match a positive limit.
    pub minimum_bytes: Option<u32>,
    /// Both receipt and the last return from snooze precede this instant.
    pub before: Option<i64>,
    pub with_files: bool,
    pub subscriptions: bool,
}

impl CleanupFilter {
    pub fn criteria(self) -> CleanupCriteria {
        let mut criteria = CleanupCriteria::default();
        match self {
            Self::Largest => {}
            Self::AtLeast(minimum) => criteria.minimum_bytes = Some(minimum),
            Self::Before(at) => criteria.before = Some(at),
            Self::WithFiles => criteria.with_files = true,
            Self::Subscriptions => criteria.subscriptions = true,
            Self::Matching(custom) => return custom,
        }
        criteria
    }
}

/// Filters apply to the whole sender/list group in one account, after
/// selecting its latest issue. A hint alone never authorizes a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionFilter {
    Unread,
    /// No prior request. The latest issue advertises a one-click route.
    Checkable,
    /// No prior request and no one-click hint on the latest issue.
    Manual,
    Requested,
    /// The latest message is dated later than the last recorded request.
    /// It may have been in transit, or the sender's clock may be wrong.
    LaterMail,
}

/// Same grouping as the subscription list. Contains no unsubscribe URL.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SubscriptionKey {
    pub account: AccountId,
    pub sender: String,
    pub list: String,
}

impl SubscriptionKey {
    pub fn of(message: &MessageSummary) -> Self {
        Self {
            account: message.account,
            sender: message
                .from
                .as_ref()
                .map(|from| crate::sender_key(&from.address))
                .unwrap_or_default(),
            list: crate::sender_key(message.list_id.as_deref().unwrap_or_default()),
        }
    }

    pub fn view(self) -> OrganizerView {
        OrganizerView::Subscription {
            account: self.account,
            sender: self.sender,
            list: self.list,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type", content = "data")]
pub enum OrganizerView {
    Subscriptions,
    FilteredSubscriptions(SubscriptionFilter),
    /// Individual messages belonging to one subscription, never across accounts.
    Subscription {
        account: AccountId,
        sender: String,
        list: String,
    },
    Cleanup(CleanupFilter),
    Tasks(TaskFilter),
    /// One account only. Match current labels exactly, ignoring ASCII
    /// case and surrounding space. None means any, Some("") means unset.
    TeamTasks {
        filter: TaskFilter,
        project: Option<String>,
        person: Option<String>,
    },
    /// One account only. As in TeamTasks with OpenSteps, additionally
    /// requiring an unfinished step with this exact nonempty owner label.
    /// The optional person still matches the follow-up, not its steps.
    StepTasks {
        project: Option<String>,
        person: Option<String>,
        owner: String,
    },
    /// An explicit selection from one account. Also includes ordinary
    /// messages with no local or server follow-up yet. An empty selection or
    /// missing account never expands to every message.
    SelectedTasks(Vec<MessageId>),
    Expenses(ExpenseFilter),
}

impl OrganizerView {
    /// The maximum number of input IDs, including duplicates, in a single
    /// review. The result page may be smaller.
    pub const MAX_SELECTED_TASKS: usize = 500;

    pub fn groups_subscriptions(&self) -> bool {
        matches!(self, Self::Subscriptions | Self::FilteredSubscriptions(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrganizerCursor {
    pub rank: i64,
    pub id: MessageId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrganizerQuery {
    pub view: OrganizerView,
    pub account: Option<AccountId>,
    /// Literal substring in the sender, subject, list, file name or local record.
    /// For SameNumber this is instead the entire receipt number. Missing
    /// account scope or an empty number yields no matches in that view.
    pub text: String,
    /// Message date, inclusive start and exclusive end, in Unix seconds.
    #[serde(default)]
    pub dated: Option<(i64, i64)>,
    pub after: Option<OrganizerCursor>,
    pub limit: u32,
}

impl OrganizerQuery {
    /// Maximum mail rows or individual invoices in a monthly report.
    pub const MAX_MONTH_ITEMS: usize = 10_000;

    /// Apply the same limit to a live search, a saved view and a device
    /// transfer. Surrounding whitespace is not part of the search.
    pub fn valid_text(value: &str) -> bool {
        let term = value.trim();
        term.chars().count() <= 512 && !term.contains('\0')
    }

    /// A missing owner or account must never widen a step lookup to all
    /// open steps. Direct storage queries apply the same restriction.
    pub fn step_owner_is_scoped(&self) -> bool {
        let OrganizerView::StepTasks { owner, .. } = &self.view else {
            return true;
        };
        let owner = owner.trim();
        self.account.is_some() && !owner.is_empty() && MailTask::valid_label(owner)
    }

    /// An incomplete project report must never become a cross-account
    /// query or include another project's private notes.
    pub fn task_week_is_scoped(&self) -> bool {
        match &self.view {
            OrganizerView::Tasks(TaskFilter::Week { .. }) => false,
            OrganizerView::TeamTasks {
                filter: TaskFilter::Week { start, end },
                project,
                ..
            } => {
                self.account.is_some()
                    && start < end
                    && project
                        .as_deref()
                        .is_some_and(|value| !value.trim().is_empty())
            }
            _ => true,
        }
    }

    pub fn selected_tasks(account: AccountId, messages: Vec<MessageId>) -> Self {
        Self {
            limit: u32::try_from(messages.len()).unwrap_or(u32::MAX),
            view: OrganizerView::SelectedTasks(messages),
            account: Some(account),
            text: String::new(),
            dated: None,
            after: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrganizerItem {
    /// For a subscription this is the latest message in that group.
    pub message: MessageSummary,
    pub record: MessageRecord,
    /// Other current, non-ignored receipts with the same nonempty number
    /// in this account, including other months, statuses and pages.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub expense_matches: u32,
    /// Same count as above for each independent additional invoice,
    /// in its original order, including zeros for unnumbered invoices.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_matches: Vec<u32>,
    pub reminder: Option<ReplyReminder>,
    /// Last successful one-click POST for this list (or this individual
    /// message in the detail view). The list may still send more mail.
    #[serde(default)]
    pub unsubscribe_requested_at: Option<i64>,
    pub count: u32,
    pub unread: u32,
    pub bytes: u64,
    pub unknown_sizes: u32,
    /// A matching attachment name, when the local index found one.
    pub file: Option<String>,
}

impl OrganizerItem {
    /// A message explicitly opened on its own may have a private task even
    /// when it is excluded from every organizer list and batch selection.
    pub fn hidden_task_source(
        message: MessageSummary,
        role: crate::MailboxRole,
        record: MessageRecord,
        reminder: Option<ReplyReminder>,
    ) -> Option<Self> {
        use crate::MailboxRole;
        if !message.flags.draft
            && !matches!(
                role,
                MailboxRole::Drafts | MailboxRole::Trash | MailboxRole::Junk
            )
        {
            return None;
        }
        if record.task.is_some()
            || reminder.is_some_and(|r| r.message != message.id || r.account != message.account)
        {
            return None;
        }
        Some(Self {
            count: 1,
            unread: u32::from(!message.flags.seen),
            bytes: u64::from(message.size),
            unknown_sizes: u32::from(message.size == 0),
            message,
            record,
            reminder,
            expense_matches: 0,
            additional_matches: Vec::new(),
            unsubscribe_requested_at: None,
            file: None,
        })
    }
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrganizerPage {
    pub items: Vec<OrganizerItem>,
    pub next: Option<OrganizerCursor>,
    /// Equal, nonempty tokens across pages of a dated expense report
    /// identify the same claim inputs (mail ID, date, subject, sender,
    /// local record and duplicate counts). Other mail can still change.
    /// Absent on backends that cannot prove this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expense_snapshot: Option<String>,
    /// Across all pages. A subscription counts as one row.
    pub rows: u32,
    pub messages: u32,
    /// Active invoice lines across all matching messages for SameNumber.
    /// The message cursor and row count remain independent of this total.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub matching_receipts: u32,
    pub bytes: u64,
    pub unknown_sizes: u32,
}

/// Decoded attachment cache for one account or the whole device. Excludes raw
/// messages, staged drafts, files saved elsewhere and an open file's lease.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentCache {
    pub evictable: u64,
    pub pinned: u64,
}

/// Hints only. Classification never reads a file, fills an amount or sends data.
pub const RECEIPT_TERMS: &[&str] = &[
    "发票",
    "發票",
    "收据",
    "收據",
    "行程单",
    "电子票",
    "报销凭证",
    "付款凭证",
    "报销单",
    "增值税",
    "invoice",
    "receipt",
    "e-ticket",
    "payment confirmation",
    "tax document",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_input_requires_content_but_preserves_multilingual_names_and_old_rows() {
        for text in [
            "",
            " ",
            "\u{200b}",
            " \u{200d}\u{fe0f}",
            "\u{2060}\u{feff}",
            "\u{3164}",
            "\u{e0061}",
        ] {
            assert!(!TaskStep::has_visible_text(text));
        }
        for text in ["李", "می\u{200c}نا", "Jo\u{308}", "👩\u{200d}💻"] {
            assert!(TaskStep::has_visible_text(text));
        }
        let old = TaskStep {
            title: "Review".into(),
            person: "\u{200b}".into(),
            done: false,
            ..Default::default()
        };
        assert!(old.is_valid());
    }

    #[test]
    fn step_owner_lookups_have_an_explicit_view_and_require_the_owner_on_the_wire() {
        let view = OrganizerView::StepTasks {
            project: None,
            person: None,
            owner: "Lea".into(),
        };
        let encoded = serde_json::to_string(&view).unwrap();
        let parse = serde_json::from_str::<OrganizerView>;
        assert_eq!(
            parse(r#"{"type":"step_tasks","data":{"owner":"Lea"}}"#).unwrap(),
            view
        );
        assert_eq!(parse(&encoded).unwrap(), view);
        assert!(parse(r#"{"type":"step_tasks","data":{"person":"Lea"}}"#).is_err());
        assert!(parse(r#"{"type":"step_tasks","data":{"owner":null}}"#).is_err());
        assert_eq!(
            parse(r#"{"type":"team_tasks","data":{"filter":"open_steps","person":"Lea"}}"#)
                .unwrap(),
            OrganizerView::TeamTasks {
                filter: TaskFilter::OpenSteps,
                project: None,
                person: Some("Lea".into()),
            }
        );
        assert_eq!(
            serde_json::to_value(TaskLabelField::StepOwner).unwrap(),
            "step_owner"
        );
        assert_eq!(
            serde_json::from_str::<TaskLabelField>(r#""step_owner""#).unwrap(),
            TaskLabelField::StepOwner
        );
    }

    #[test]
    fn unfinished_step_filters_round_trip_in_personal_and_team_views() {
        for (filter, key) in [
            (TaskFilter::OpenSteps, "open_steps"),
            (TaskFilter::UnassignedSteps, "unassigned_steps"),
        ] {
            assert_eq!(serde_json::to_value(filter).unwrap(), key);
            for view in [
                OrganizerView::Tasks(filter),
                OrganizerView::TeamTasks {
                    filter,
                    project: Some("Launch".into()),
                    person: Some("Chair".into()),
                },
            ] {
                let encoded = serde_json::to_string(&view).unwrap();
                assert_eq!(
                    serde_json::from_str::<OrganizerView>(&encoded).unwrap(),
                    view
                );
            }
        }
    }

    #[test]
    fn organizer_cleanup_presets_and_combined_conditions_use_the_same_units() {
        let large = CleanupFilter::AtLeast(1024);
        assert_eq!(
            serde_json::to_string(&large).unwrap(),
            r#"{"at_least":1024}"#
        );
        let filter = CleanupFilter::Matching(CleanupCriteria {
            before: Some(1_234),
            subscriptions: true,
            ..large.criteria()
        });
        let parsed: CleanupFilter = serde_json::from_str(
            r#"{"matching":{"minimum_bytes":1024,"before":1234,"subscriptions":true}}"#,
        )
        .unwrap();
        assert_eq!(parsed, filter);
        assert_eq!(
            serde_json::from_str::<CleanupFilter>(&serde_json::to_string(&filter).unwrap())
                .unwrap(),
            filter
        );
    }

    #[test]
    fn task_labels_read_legacy_rows_and_distinguish_versions_without_changing_alarms() {
        let old = r#"{"status":"waiting","due":200,"remind_at":100,"note":"Private"}"#;
        let task: MailTask = serde_json::from_str(old).unwrap();
        assert!(task.project.is_empty() && task.person.is_empty() && task.steps.is_empty());
        assert_eq!(serde_json::to_string(&task).unwrap(), old);
        let mut record = MessageRecord {
            task: Some(task.clone()),
            ..MessageRecord::default()
        };
        for name in ["Lea", "Mo", "Lea"] {
            record.merge_copies(&MessageRecord {
                task: Some(MailTask {
                    project: "Release".to_owned(),
                    person: name.to_owned(),
                    ..task.clone()
                }),
                ..MessageRecord::default()
            });
        }
        assert_eq!(record.task.as_ref(), Some(&task));
        assert_eq!(record.other_tasks.len(), 2);
        assert!(MailTask::valid_label(&"项".repeat(120)));
        for invalid in [" Bob", "Bob ", "Bob\nSue", "Bob\u{2028}Sue", "A\u{202e}B"] {
            assert!(!MailTask::valid_label(invalid));
        }
        assert!(!MailTask::valid_label(&"项".repeat(121)));
    }

    #[test]
    fn changing_only_one_action_keeps_both_versions_and_their_order() {
        let first = TaskStep {
            title: "定稿".into(),
            person: "Chen".into(),
            done: true,
            ..Default::default()
        };
        let second = TaskStep {
            title: "分发".into(),
            person: "Kai".into(),
            done: false,
            ..Default::default()
        };
        let mut task = MailTask {
            steps: vec![first, second],
            ..Default::default()
        };
        assert!(task.has_open_steps());
        assert_eq!(task.completed_steps(), 1);
        let mut row = MessageRecord {
            task: Some(task.clone()),
            ..Default::default()
        };
        task.steps.last_mut().unwrap().done = true;
        assert!(!task.has_open_steps());
        for _ in 0..2 {
            row.merge_copies(&MessageRecord {
                task: Some(task.clone()),
                ..Default::default()
            });
        }
        assert_eq!(row.other_tasks, vec![task]);
        assert!(row.task.as_ref().unwrap().has_open_steps());
        let restored: MessageRecord =
            serde_json::from_str(&serde_json::to_string(&row).unwrap()).unwrap();
        assert_eq!(restored, row);
    }

    #[test]
    fn organizer_records_read_old_rows_and_merge_different_versions_only_once() {
        let old = r#"{"task":null,"expense":null}"#;
        let mut row: MessageRecord = serde_json::from_str(old).unwrap();
        assert_eq!(serde_json::to_string(&row).unwrap(), old);
        let copy = |label: &str| MessageRecord {
            task: Some(MailTask {
                status: TaskStatus::Waiting,
                due: Some(200),
                remind_at: Some(100),
                note: label.into(),
                ..Default::default()
            }),
            expense: Some(Expense {
                status: ExpenseStatus::Pending,
                hundredths: Some(500),
                currency: "CNY".into(),
                number: label.into(),
                note: String::new(),
                ..Expense::default()
            }),
            ..MessageRecord::default()
        };
        let first = copy("first");
        let mut second = copy("second");
        second.merge_copies(&copy("third"));
        row.merge_copies(&first);
        row.merge_copies(&second);
        row.merge_copies(&second);
        row.merge_copies(&first);
        assert_eq!(row.task, first.task);
        assert_eq!(row.expense, first.expense);
        assert_eq!(row.other_tasks.len(), 2);
        assert_eq!(row.other_expenses.len(), 2);
        let encoded = serde_json::to_vec(&row).unwrap();
        assert_eq!(
            serde_json::from_slice::<MessageRecord>(&encoded).unwrap(),
            row
        );
        assert_eq!(
            MessageRecord::default().with_additions(&row),
            Some(row.clone())
        );
        assert!(first.with_additions(&row).is_none());
    }
}
