//! The mail merge: one template sent to everyone in a table, a message each.
//! It is a task of its own beside the draft being written, which it neither
//! reads nor changes; only the sender is shared.

mod directory;
mod history;
mod individual;
mod plan;
mod run;
mod steps;

use std::{collections::BTreeSet, path::Path, rc::Rc};

use fluxmail_proto::{
    Bytes, ComposeId, Event, MergeRequest, OutboxId, Protection, Template, TemplateId,
};
use nsh_core::prelude::*;

use crate::{
    csv::{self, Table, TableError},
    extensions::Extensions,
    picked_file::PickedFile,
    store::{ComposeSender, ExternalRecipients, RecipientPolicy, Store, reserve_compose_ids},
    ui,
};

use self::{
    plan::{Mapping, Plan},
    run::Run,
};
use super::{files, templates::placeholders};

/// The most rows the engine takes in one merge.
const MAX_ROWS: usize = fluxmail_proto::ContactMergeReview::MAX_ROWS;
const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Step {
    Template,
    History,
    Delivery,
    Table,
    Team,
    Groups,
    People,
    Columns,
    Preview,
    Confirm,
    Results,
    RetryPeople,
}

#[derive(Clone, Copy)]
pub(super) struct Merge {
    store: Store,
    extensions: Extensions,
    /// Outlives every step and the editor: what is loaded or read goes on
    /// when the part of the dialog that asked for it is gone.
    owner: Owner,
    sender: Signal<ComposeSender>,
    protection: Signal<Option<Protection>>,
    open: Signal<bool>,
    step: Signal<Step>,
    history: history::History,
    templates: Signal<Option<Vec<Template>>>,
    template: Signal<Option<Template>>,
    pasted: Signal<String>,
    /// The name of the file the table came from, when it came from one.
    source: Signal<Option<String>>,
    table: Signal<Option<Rc<Table>>>,
    directory: directory::Directory,
    mapping: Signal<Mapping>,
    // Both a corrected table and a switch to a directory replace Mapping.
    // Personal files stay private until this merge is actually restarted.
    private_copies: Signal<individual::PrivateCopies>,
    plan: Signal<Rc<Plan>>,
    shown: Signal<usize>,
    skip_missing: Signal<bool>,
    run: Signal<Option<Run>>,
    busy: Signal<bool>,
    issue: Signal<Option<SharedString>>,
}

impl Merge {
    /// The merge of one composer, owned by whatever runs this. Its state
    /// outlives the dialog, so closing it by accident loses no table and
    /// results keep following the outbox.
    pub(super) fn new(
        store: Store,
        extensions: Extensions,
        sender: ComposeSender,
        protection: Option<Protection>,
    ) -> Self {
        let merge = Self {
            store,
            extensions,
            owner: Owner::current(),
            sender: signal(sender),
            protection: signal(protection),
            open: signal(false),
            step: signal(Step::Template),
            history: history::History::new(),
            templates: signal(None),
            template: signal(None),
            pasted: signal(String::new()),
            source: signal(None),
            table: signal(None),
            directory: directory::Directory::new(),
            mapping: signal(Mapping::default()),
            private_copies: signal(individual::PrivateCopies::default()),
            plan: signal(Rc::new(Plan::default())),
            shown: signal(0),
            skip_missing: signal(false),
            run: signal(None),
            busy: signal(false),
            issue: signal(None),
        };
        let subscription = store.subscribe_events(move |event| match event {
            Event::OutboxChanged(items) => merge.follow(|run| run.observe(items)),
            Event::MessageSent { account, id } => merge.follow(|run| run.sent(*account, *id)),
            Event::OutgoingCanceled { account, id } => {
                merge.follow(|run| run.canceled(*account, *id))
            }
            Event::TemplatesChanged(templates) => merge.accept(templates.clone()),
            _ => {}
        });
        cleanup(move || store.unsubscribe_event(subscription));
        merge
    }

    /// Takes the sender and protection of the draft from the editor that
    /// shows it now, for as long as that editor lives.
    pub(super) fn follow_draft(
        self,
        sender: Signal<ComposeSender>,
        protection: Signal<Option<Protection>>,
    ) {
        effect(move || self.sender.set(sender.get()));
        effect(move || self.protection.set(protection.get()));
    }

    fn spawn(self, task: impl Future<Output = ()> + 'static) {
        self.owner.run(|| {
            spawn(task);
        });
    }

    pub(super) fn show(self) {
        // Started over, the merge would forget messages still waiting, and
        // write again to those it already reached.
        if self.step.get_untracked() == Step::Results
            && !self.busy.get_untracked()
            && self
                .run
                .with_untracked(|run| run.as_ref().is_none_or(Run::settled))
        {
            self.restart();
        }
        self.issue.set(None);
        self.open.set(true);
    }

    /// Whether the merge stopped before some rows (tracked).
    fn has_unqueued(self) -> bool {
        self.run
            .with(|run| run.as_ref().is_some_and(|run| !run.unqueued().is_empty()))
    }

    fn restart(self) {
        batch(|| {
            self.step.set(Step::Template);
            self.run.set(None);
            self.directory.reset();
            self.mapping.set(Mapping::default());
            self.private_copies
                .set(individual::PrivateCopies::default());
            self.plan.set(Rc::new(Plan::default()));
            self.table.set(None);
            self.source.set(None);
            self.pasted.set(String::new());
            self.issue.set(None);
            // It may have changed while the results, which keep it, were up.
            if let Some(templates) = self.templates.get_untracked() {
                self.accept(templates);
            }
        });
    }

    fn load(self) {
        self.spawn(async move {
            match self.store.templates().await {
                Ok(templates) => self.accept(templates),
                Err(error) => self.issue.set(Some(error.text().into())),
            }
        });
    }

    /// Takes the templates as they are now. One that changed under the merge
    /// has to be chosen again: its placeholders may be others.
    fn accept(self, templates: Vec<Template>) {
        let stale = self.template.with_untracked(|chosen| {
            chosen
                .as_ref()
                .is_some_and(|chosen| !templates.contains(chosen))
        });
        batch(|| {
            self.templates.set(Some(templates));
            if stale
                && !self.busy.get_untracked()
                && !self.has_results()
                && !matches!(self.step.get_untracked(), Step::History | Step::Delivery)
            {
                self.template.set(None);
                self.step.set(Step::Template);
            }
        });
    }

    /// Takes what an event told of the run, if there is one.
    fn follow(self, told: impl FnOnce(&mut Run)) {
        if self.run.with_untracked(Option::is_some) {
            self.run.update(|run| {
                if let Some(run) = run {
                    told(run);
                }
            });
        }
    }

    fn close(self) {
        if !self.busy.get_untracked() {
            if matches!(self.step.get_untracked(), Step::History | Step::Delivery) {
                self.go(self.history.back.get_untracked());
                self.history.clear();
            }
            self.open.set(false);
        }
    }

    fn go(self, step: Step) {
        batch(|| {
            if step == Step::Table && self.directory.active() {
                self.directory.reset();
                self.table.set(None);
                self.plan.set(Rc::new(Plan::default()));
            }
            self.issue.set(None);
            self.step.set(step);
        });
    }

    fn read_table(self, parsed: Result<Table, TableError>, source: Option<String>) {
        let table = match parsed {
            Ok(table) if table.rows.len() > MAX_ROWS => {
                self.issue.set(Some(
                    nsh_core::t!(
                        "compose.merge.table.too_many",
                        count = table.rows.len(),
                        limit = MAX_ROWS
                    )
                    .into(),
                ));
                return;
            }
            Ok(table) => table,
            Err(error) => {
                self.issue.set(Some(table_problem(error).into()));
                return;
            }
        };
        batch(|| {
            self.directory.reset();
            if self
                .table
                .with_untracked(|previous| previous.as_deref() == Some(&table))
            {
                let names = self.names();
                self.mapping.update(|mapping| mapping.fit(&table, names));
            } else {
                self.mapping.set(Mapping::guess(&table, self.names()));
            }
            self.table.set(Some(Rc::new(table)));
            // The file takes the place of what was pasted.
            if source.is_some() {
                self.pasted.set(String::new());
            }
            self.source.set(source);
            self.go(Step::Columns);
        });
    }

    /// The placeholders of the chosen template.
    fn names(self) -> BTreeSet<String> {
        self.template.with_untracked(|template| {
            template
                .as_ref()
                .map(|template| placeholders(&template.draft))
                .unwrap_or_default()
        })
    }

    /// Goes on with the table read before. The template may be another one
    /// by now, with other placeholders.
    fn keep_table(self) {
        let Some(table) = self.table.get_untracked() else {
            return;
        };
        batch(|| {
            self.mapping
                .update(|mapping| mapping.fit(&table, self.names()));
            self.go(Step::Columns);
        });
    }

    fn choose_file(self) {
        if self.busy.get_untracked() {
            return;
        }
        self.busy.set(true);
        self.issue.set(None);
        let dialog = file_dialog().title(nsh_core::t!("compose.merge.table.choose"));
        self.spawn(async move {
            let Ok(Some(path)) = dialog.open_file().await else {
                self.busy.set(false);
                return;
            };
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let read = PickedFile::new(path).read(read_file).await;
            self.busy.set(false);
            match read {
                Ok(Ok(Some(bytes))) => {
                    self.read_table(
                        csv::decode(bytes).and_then(|text| csv::parse(&text)),
                        Some(name),
                    );
                }
                Ok(Ok(None)) => self.issue.set(Some(
                    nsh_core::t!("compose.merge.table.too_large", name = name).into(),
                )),
                _ => self.issue.set(Some(
                    nsh_core::t!("compose.attachment_read_failed", name = name).into(),
                )),
            }
        });
    }

    fn prepare(self) {
        if self.busy.get_untracked() {
            return;
        }
        let Some(table) = self.table.get_untracked() else {
            return;
        };
        let plan = self
            .mapping
            .with_untracked(|mapping| Plan::new(&table, mapping));
        self.private_copies
            .update(|private| private.remember_names(&plan.files));
        if plan.rows.is_empty() {
            self.issue.set(Some(
                nsh_core::t!("compose.merge.columns.no_address").into(),
            ));
            return;
        }
        if let Some(line) = self.template.with_untracked(|template| {
            let shared = &template.as_ref()?.draft.attachments;
            self.private_copies
                .with_untracked(|private| private.shared_conflict(shared))
        }) {
            self.shared_attachment_warning(line);
            return;
        }
        if !plan.files.targets.is_empty() {
            self.choose_individual(plan);
            return;
        }
        // Deselecting a column must not turn an unchecked personal file
        // into an attachment we send to everyone.
        if let Some(line) = self.template.with_untracked(|template| {
            let shared = &template.as_ref()?.draft.attachments;
            self.private_copies
                .with_untracked(|private| private.unchecked(shared))
        }) {
            self.unchecked_attachment_warning(line);
            return;
        }
        self.preview_plan(plan);
    }

    fn preview_plan(self, plan: Plan) {
        batch(|| {
            self.skip_missing.set(false);
            self.plan.set(Rc::new(plan));
            self.shown.set(0);
            self.go(Step::Preview);
        });
    }

    fn reviewed_template(self) -> Option<(TemplateId, Bytes)> {
        self.template.with_untracked(|template| {
            template
                .as_ref()
                .map(|template| (template.id, template.draft.merge_text_fingerprint()))
        })
    }

    fn send(self) {
        if self.busy.get_untracked()
            || self.plan.with_untracked(|plan| plan.files.skipped())
                && !self.skip_missing.get_untracked()
        {
            return;
        }
        let Some((template, reviewed)) = self.reviewed_template() else {
            return;
        };
        let sender = self.sender.get_untracked();
        if !self.store.sender_current(&sender) {
            self.issue
                .set(Some(nsh_core::t!("compose.mailbox.changed").into()));
            return;
        }
        self.review_before_files(Run::new(
            MergeRequest {
                template,
                expected_template: Some(reviewed),
                checked_attachments: Vec::new(),
                account: sender.account,
                identity: Some(sender.identity),
                expected_sender: Some(sender.address.to_string()),
                expected_mailbox: None,
                // Numbered as its rows are handed over.
                compose: ComposeId(0),
                rows: self.plan.get_untracked().rows.clone(),
            },
            sender.mailbox,
        ));
    }

    /// Hands over the rows the merge stopped before, and no others.
    fn retry(self) {
        if self.busy.get_untracked() {
            return;
        }
        let Some(run) = self.run.get_untracked() else {
            return;
        };
        if !self.store.sender_current(&self.sender.get_untracked()) {
            self.issue
                .set(Some(nsh_core::t!("compose.mailbox.changed").into()));
            return;
        }
        if self.directory.active() {
            self.review_retry();
            return;
        }
        // Reopening the dialog starts a background template read. A fast
        // click on Retry must never rely on the previous editor's snapshot.
        self.busy.set(true);
        self.spawn(async move {
            let result = self.store.templates().await;
            self.busy.set(false);
            match result {
                Ok(templates) => {
                    self.accept(templates);
                    if self.stored_template().is_none()
                        || self.stored_template() != self.template.get_untracked()
                    {
                        let message = if self
                            .stored_template()
                            .is_some_and(|template| !run.fills(&placeholders(&template.draft)))
                        {
                            nsh_core::t!("compose.merge.template.changed")
                        } else {
                            nsh_core::t!("office.review.merge_changed")
                        };
                        self.issue.set(Some(message.into()));
                        return;
                    }
                    if let Some(latest) = self.run.get_untracked() {
                        self.retry_with_sender(latest);
                    }
                }
                Err(error) => self.issue.set(Some(error.text().into())),
            }
        });
    }

    fn retry_with_sender(self, run: Run) {
        let sender = self.sender.get_untracked();
        if run.uses_sender(&sender) {
            self.check_files(run);
            return;
        }
        self.busy.set(true);
        self.spawn(async move {
            let confirm = ui::confirm_text(
                nsh_core::t!(
                    "compose.merge.retry_sender.title",
                    address = sender.address.clone()
                ),
                nsh_core::t!("compose.merge.retry_sender.detail"),
                "compose.merge.results.retry",
            )
            .await;
            self.busy.set(false);
            match confirm {
                Ok(true) => {
                    self.edit_run(|run| run.change_sender(&sender));
                    if let Some(run) = self.run.get_untracked() {
                        self.check_files(run);
                    }
                }
                Ok(false) => {}
                Err(error) => self.issue.set(Some(error.text().into())),
            }
        });
    }

    /// The chosen template as the store has it now.
    fn stored_template(self) -> Option<Template> {
        let id = self.template.with_untracked(|t| t.as_ref().map(|t| t.id))?;
        self.templates
            .with_untracked(|all| all.as_ref()?.iter().find(|t| t.id == id).cloned())
    }

    fn has_results(self) -> bool {
        matches!(self.step.get_untracked(), Step::Results | Step::RetryPeople)
    }

    /// Hands the run over once the template's files may go out. Nothing
    /// checked them when they were attached or saved.
    fn check_files(self, run: Run) {
        let checked = self.stored_template();
        if checked.is_none()
            || self
                .template
                .with_untracked(|selected| *selected != checked)
        {
            let message = if self.step.get_untracked() == Step::RetryPeople {
                nsh_core::t!("contacts.team.merge_retry_template")
            } else {
                nsh_core::t!("office.review.merge_changed")
            };
            self.issue.set(Some(message.into()));
            return;
        }
        let mut files = checked
            .as_ref()
            .map(|template| template.draft.attachments.clone())
            .unwrap_or_default();
        files.extend(
            self.attempt_rows(&run)
                .into_iter()
                .filter_map(|index| run.file(index).cloned().map(|file| file.into_attachment())),
        );
        if files.is_empty() {
            self.check_recipients(run, checked);
            return;
        }
        self.busy.set(true);
        self.issue.set(None);
        self.spawn(async move {
            let allowed = files::may_send(&mut files, self.store, self.extensions).await;
            self.busy.set(false);
            // Rows of a run shown already may have changed meanwhile.
            let shown = self.has_results();
            let run = if shown {
                self.run.get_untracked().unwrap_or(run)
            } else {
                run
            };
            if matches!(allowed, Ok(true)) {
                // The engine reads the template again: it has to be this one.
                if self.stored_template() == checked {
                    self.check_recipients(run, checked);
                    return;
                }
                if shown {
                    self.check_files(run);
                    return;
                }
            }
            if let Some(templates) = self.templates.get_untracked() {
                self.accept(templates);
            }
            if let Err(problem) = allowed {
                self.issue.set(Some(problem.text()));
            }
        });
    }

    /// Every retry reviews just the rows that have yet to enter the
    /// outbox, under the sender actually selected for this attempt.
    fn check_recipients(self, run: Run, checked: Option<Template>) {
        let sender = self.sender.get_untracked();
        let Some(policy) = self
            .store
            .recipient_policy(sender.account)
            .filter(|_| self.store.sender_current(&sender) && run.uses_sender(&sender))
        else {
            self.issue.set(Some(
                nsh_core::t!("compose.merge.retry_sender.unavailable").into(),
            ));
            return;
        };
        // The engine writes a placeholder without a value as it stands, and
        // the template may have gained one since the table was matched.
        if checked
            .as_ref()
            .is_some_and(|template| !run.fills(&placeholders(&template.draft)))
        {
            self.issue
                .set(Some(nsh_core::t!("compose.merge.template.changed").into()));
            return;
        }
        let rows = self.attempt_rows(&run);
        if rows.is_empty() {
            self.issue
                .set(Some(nsh_core::t!("office.review.merge_changed").into()));
            return;
        }
        let review = policy.review(
            rows.iter().filter_map(|&at| run.address(at)),
            std::iter::empty(),
        );
        let Some(review) = review else {
            self.hand_over(run, checked, policy);
            return;
        };
        self.busy.set(true);
        self.issue.set(None);
        self.spawn(async move {
            let answer = ui::confirm_text(
                nsh_core::t!(
                    "office.review.merge_title",
                    address = sender.address.clone()
                ),
                merge_summary(&review),
                "compose.review.send",
            )
            .await;
            self.busy.set(false);
            let same_template = self.stored_template() == checked;
            if !same_template && let Some(templates) = self.templates.get_untracked() {
                self.accept(templates);
            }
            match answer {
                Err(error) => self.issue.set(Some(error.text().into())),
                Ok(false) => {}
                Ok(true) => {
                    let current = if self.has_results() {
                        self.run.get_untracked().unwrap_or(run)
                    } else {
                        run
                    };
                    if !same_template
                        || self.sender.get_untracked() != sender
                        || !current.uses_sender(&sender)
                        || self.attempt_rows(&current) != rows
                        || self
                            .store
                            .check_recipient_policy(sender.account, &policy)
                            .is_err()
                    {
                        self.issue
                            .set(Some(nsh_core::t!("office.review.merge_changed").into()));
                        return;
                    }
                    self.hand_over(current, checked, policy);
                }
            }
        });
    }

    fn queue_checked(self, mut run: Run, checked: Option<Template>, policy: RecipientPolicy) {
        let rows = self.attempt_rows(&run);
        if rows.is_empty() {
            self.issue
                .set(Some(nsh_core::t!("office.review.merge_changed").into()));
            return;
        }
        let sender = self.sender.get_untracked();
        if !self.store.sender_current(&sender) || !run.uses_sender(&sender) {
            self.issue
                .set(Some(nsh_core::t!("compose.mailbox.changed").into()));
            return;
        }
        let selection = match self.merge_selection(&rows, checked.as_ref()) {
            Ok(selection) => selection,
            Err(error) => {
                self.directory_problem(error);
                return;
            }
        };
        let first = reserve_compose_ids(rows.len().try_into().unwrap_or(u64::MAX));
        let mut request = run.hand_over(&rows, first);
        // Move the inspected snapshot into this attempt only. A retry checks
        // the current files again, and the run need not keep their bytes.
        if let Some(template) = checked {
            request.checked_attachments = template.draft.attachments;
        }
        batch(|| {
            self.busy.set(true);
            self.run.set(Some(run));
            self.go(Step::Results);
        });
        // Runs on the store: closing the composer's tab does not stop it.
        self.store.run_operation(async move {
            // Read first: what is in the outbox by now is not of these rows.
            let result = match self.store.current_outbox().await {
                Ok(outbox) => {
                    self.store
                        .send_merge(request, &policy, selection, &sender, || {
                            self.edit_run(|run| run.follow(&outbox));
                        })
                        .await
                }
                Err(error) => Err(error),
            };
            let (queued, error, snapshot) = match result {
                // Only local preflight failures prove there was no command.
                Err(error) => (Some(Vec::new()), Some(error), None),
                Ok(report) => (
                    report.queued,
                    report.error,
                    Some(self.store.current_outbox().await),
                ),
            };
            batch(|| {
                self.edit_run(|run| {
                    let items = snapshot.as_ref().and_then(|read| read.as_deref().ok());
                    run.finish(first, queued.as_deref(), items);
                });
                if let Some(error) = error.or_else(|| snapshot.and_then(Result::err)) {
                    self.issue.try_set(Some(error.text().into()));
                }
                self.busy.try_set(false);
            });
        });
    }

    /// Changes the run, unless the composer that started it is gone.
    fn edit_run(self, change: impl FnOnce(&mut Run)) {
        if let Some(Some(mut run)) = self.run.try_get() {
            change(&mut run);
            self.run.try_set(Some(run));
        }
    }

    /// Takes back the messages at `rows` that have not gone out.
    fn cancel(self, rows: Vec<usize>) {
        let entries: Vec<(usize, OutboxId)> = self.run.with_untracked(|run| {
            let Some(run) = run else { return Vec::new() };
            rows.into_iter()
                .filter_map(|at| Some((at, run.cancelable(at)?)))
                .collect()
        });
        self.issue.set(None);
        self.run.update(|run| {
            if let Some(run) = run {
                for (at, _) in &entries {
                    run.cancel(*at);
                }
            }
        });
        // On the store too: closing the dialog must not leave some to go out.
        self.store.run_operation(async move {
            for (_, id) in entries {
                // An event says whether it was taken back in time.
                if let Err(error) = self.store.cancel_outgoing(id).await {
                    self.edit_run(|run| run.cancel_refused(id));
                    self.issue.try_set(Some(error.text().into()));
                }
            }
        });
    }
}

fn merge_summary(review: &ExternalRecipients) -> String {
    let mut text = nsh_core::t!("office.review.merge", count = review.visible);
    if !review.domains.is_empty() {
        text.push(' ');
        text.push_str(&nsh_core::t!(
            "office.review.examples",
            domains = review.domains.join(", ")
        ));
    }
    text
}

fn table_problem(error: TableError) -> String {
    match error {
        TableError::TooManyCells => nsh_core::t!("office.table.cells", limit = csv::MAX_CELLS),
        TableError::Encoding => nsh_core::t!("compose.merge.table.encoding"),
        TableError::Empty => nsh_core::t!("compose.merge.table.empty"),
        TableError::NoRows => nsh_core::t!("compose.merge.table.no_rows"),
        TableError::OpenQuote(line) => {
            nsh_core::t!("compose.merge.table.open_quote", line = line)
        }
        TableError::ExtraCells(line) => {
            nsh_core::t!("compose.merge.table.extra_cells", line = line)
        }
    }
}

/// The bytes of the file, or `None` when it is larger than any table a merge
/// takes.
fn read_file(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    if std::fs::metadata(path)?.len() > MAX_FILE_BYTES {
        return Ok(None);
    }
    std::fs::read(path).map(Some)
}
