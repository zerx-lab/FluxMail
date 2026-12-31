//! Each account owns a local page and, optionally, a separately reviewed
//! server search. Returning to the device view discards server permission.
use super::super::Run;
use super::{Page, Panel, needs_default, target};
use crate::{
    i18n::tr,
    store::{Message, Store, search_groups::MailboxKey},
    ui::{self, ButtonSize, Variant},
};
use fluxmail_proto::{
    Account, AccountId, LocalMailCoverage, RemoteSearch, SearchCursor, SearchResult, SearchScope,
    ServerSettings, TransferDelegate,
};
use nsh_core::prelude::*;
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Idle,
    Checking,
    Requested,
}

#[derive(Clone, PartialEq)]
struct Pass {
    run: Rc<Run>,
    trail: Vec<SearchCursor>,
    result: Option<Rc<SearchResult>>,
    error: Option<Message>,
    phase: Phase,
}

impl Pass {
    fn new(run: Run) -> Self {
        Self {
            run: Rc::new(run),
            trail: Vec::new(),
            result: None,
            error: None,
            phase: Phase::Idle,
        }
    }

    fn total(&self) -> String {
        if self.phase != Phase::Idle {
            return nsh_core::t!("search.group.searching");
        }
        if self.error.is_some() {
            return nsh_core::t!("search.group.failed");
        }
        let Some(page) = &self.result else {
            return nsh_core::t!("search.group.searching");
        };
        let count = page.messages.len();
        let key = match page.remote {
            RemoteSearch::Complete => "search.group.server_count",
            RemoteSearch::Failed(_) => "search.group.partial_count",
            RemoteSearch::NotRequested => "search.group.local_count",
        };
        let count = if page.next.is_some() {
            format!("{count}+")
        } else {
            count.to_string()
        };
        let shown = nsh_core::t!(key, count = count);
        if self.trail.is_empty() {
            shown
        } else {
            nsh_core::t!(
                "search.group.page",
                page = self.trail.len() + 1,
                shown = shown
            )
        }
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct Bucket {
    id: AccountId,
    key: MailboxKey,
    epoch: u64,
    address: String,
    primary: Option<String>,
    expired: bool,
    local: Pass,
    remote: Option<Pass>,
    coverage: Option<LocalMailCoverage>,
}

impl Bucket {
    fn current(&self, store: Store) -> bool {
        !self.expired
            && store.sender_epoch(self.id) == self.epoch
            && store
                .accounts()
                .iter()
                .any(|a| a.id == self.id && MailboxKey::of(a) == self.key)
    }

    async fn same_primary(&self, store: Store) -> bool {
        let Some(expected) = &self.primary else {
            return true;
        };
        store.transfer_mailbox(self.id).await.is_ok_and(
            |target| matches!(target.delegate, Some(TransferDelegate::Jmap(id)) if id == *expected),
        )
    }

    fn pass(&self) -> &Pass {
        self.remote.as_ref().unwrap_or(&self.local)
    }
    fn pass_mut(&mut self) -> &mut Pass {
        self.remote.as_mut().unwrap_or(&mut self.local)
    }

    fn coverage(&self) -> String {
        let Some(held) = self.coverage else {
            return nsh_core::t!("mail.advanced.no_count");
        };
        let mut text = nsh_core::t!(
            "mail.advanced.counts",
            messages = held.messages,
            indexed = held.indexed,
            originals = held.originals
        );
        if held.incomplete_folders > 0 {
            text.push(' ');
            text.push_str(&nsh_core::t!(
                "mail.advanced.history",
                count = held.incomplete_folders
            ));
        }
        text
    }
}

impl Panel {
    fn result(self, id: AccountId) -> Option<Bucket> {
        self.results
            .with(|rows| rows.iter().find(|row| row.id == id).cloned())
    }

    fn update(self, id: AccountId, change: impl FnOnce(&mut Bucket)) {
        self.results.update(|rows| {
            if let Some(row) = rows.iter_mut().find(|row| row.id == id) {
                change(row)
            }
        });
    }

    // Leaving a mailbox must not start a request in the background. A page
    // already requested can finish and be consulted again in the summary.
    pub(super) fn leave_mailbox(self, id: AccountId) {
        self.update(id, |row| {
            if row
                .remote
                .as_ref()
                .is_some_and(|pass| pass.phase == Phase::Checking)
            {
                row.remote = None;
            }
        });
    }

    // The same account and even the same search terms can be reapproved.
    // Only this exact run may spend the permission or publish its results.
    fn owns(self, id: AccountId, run: &Rc<Run>) -> bool {
        self.owner.is_live()
            && self.results.with_untracked(|rows| {
                rows.iter()
                    .any(|row| row.id == id && Rc::ptr_eq(&row.pass().run, run))
            })
    }

    fn prepare(self, source: &Account) -> Option<Bucket> {
        let mut query = self.query.get_untracked()?.as_ref().clone();
        query.scope = SearchScope::Account(source.id);
        let configured = self
            .store
            .accounts()
            .into_iter()
            .find(|a| a.id == source.id)?;
        let primary = match &source.settings {
            Some(ServerSettings::Jmap(settings)) if needs_default(&configured) => {
                Some(settings.account_id.clone()?)
            }
            _ => None,
        };
        Some(Bucket {
            id: source.id,
            key: MailboxKey::of(&configured),
            address: target(source),
            primary,
            expired: false,
            epoch: self.store.sender_epoch(source.id),
            local: Pass::new(Run::local(query)),
            remote: None,
            coverage: None,
        })
    }

    pub(super) fn search(self) {
        let Some(selected) = self.reviewed_selection() else {
            return;
        };
        let rows = self
            .accounts()
            .iter()
            .filter(|account| selected.contains(&MailboxKey::of(account)))
            .filter_map(|account| self.prepare(account))
            .collect::<Vec<_>>();
        if rows.is_empty() || rows.len() != selected.len() {
            self.issue.set(Some("search.group.changed"));
            return;
        }
        let ids = rows.iter().map(|row| row.id).collect::<Vec<_>>();
        self.results.set(rows);
        self.issue.set(None);
        self.page.set(Page::Summary);
        for id in ids {
            self.fetch(id, Vec::new());
        }
    }

    fn fetch(self, id: AccountId, trail: Vec<SearchCursor>) {
        let Some(owner) = untracked(|| self.result(id)).filter(|row| row.current(self.store))
        else {
            return;
        };
        let pass = owner.pass();
        if pass.phase != Phase::Idle {
            return;
        }
        let run = Rc::clone(&pass.run);
        if let Some(reason) = run.blocked(self.store) {
            self.issue.set(Some(reason));
            return;
        }
        let mut query = run.query.clone();
        query.cursor = trail.last().cloned();
        self.issue.set(None);
        self.update(id, |bucket| {
            let page = bucket.pass_mut();
            page.error = None;
            page.phase = if query.remote {
                Phase::Checking
            } else {
                Phase::Requested
            };
        });
        self.owner.run(|| {
            spawn(async move {
                if !self.check_target(&owner, &run).await {
                    return;
                }
                if query.remote {
                    if self.page.get_untracked() != Page::Mailbox(id)
                        || run.blocked(self.store).is_some()
                    {
                        self.leave_mailbox(id);
                        return;
                    }
                    self.update(id, |row| row.pass_mut().phase = Phase::Requested);
                }
                let response = run.page(self.store, query).await.and_then(|result| {
                    if result.messages.iter().any(|mail| mail.account != id)
                        || result
                            .next
                            .as_ref()
                            .is_some_and(|cursor| trail.contains(cursor))
                    {
                        Err(Message::MailOperation)
                    } else {
                        Ok(result)
                    }
                });
                // A slow provider must not replace another selection or permission.
                if !self.check_target(&owner, &run).await {
                    return;
                }
                self.update(id, |row| {
                    let pass = row.pass_mut();
                    pass.phase = Phase::Idle;
                    match response {
                        Ok(page) => {
                            pass.trail = trail;
                            pass.result = Some(Rc::new(page));
                        }
                        Err(error) => pass.error = Some(error),
                    }
                });
                if !run.query.remote && owner.coverage.is_none() {
                    let held = self
                        .store
                        .local_mail_coverage(SearchScope::Account(id))
                        .await
                        .ok();
                    self.update(id, |row| {
                        if Rc::ptr_eq(&row.local.run, &run) {
                            row.coverage = held
                        }
                    });
                }
            })
        });
    }

    async fn check_target(self, owner: &Bucket, run: &Rc<Run>) -> bool {
        if !self.owns(owner.id, run) {
            return false;
        }
        let same = owner.same_primary(self.store).await;
        if !self.owns(owner.id, run) {
            return false;
        }
        if same && owner.current(self.store) {
            return true;
        }
        if owner.primary.is_some() {
            self.update(owner.id, |row| row.expired = true);
            self.defaults.update(|defaults| defaults.forget(&owner.key));
        }
        false
    }

    fn server(self, id: AccountId) {
        let Some(row) = untracked(|| self.result(id)).filter(|row| row.current(self.store)) else {
            return;
        };
        let run = match Run::group_server(self.store, row.local.run.query.clone()) {
            Ok(run) => run,
            Err(reason) => {
                self.issue.set(Some(reason));
                return;
            }
        };
        self.confirming.set(true);
        self.issue.set(None);
        self.owner.run(|| {
            spawn(async move {
                let decision = ui::confirm_text(
                    nsh_core::t!("search.group.ask", address = row.address),
                    nsh_core::t!("search.group.ask_hint"),
                    "search.group.authorize",
                )
                .await;
                self.confirming.try_set(false);
                if !matches!(decision, Ok(true))
                    || !self.owns(id, &row.pass().run)
                    || self.page.get_untracked() != Page::Mailbox(id)
                {
                    return;
                }
                if !row.current(self.store) || run.blocked(self.store).is_some() {
                    self.issue.set(Some("search.server.changed"));
                    return;
                }
                self.update(id, |row| row.remote = Some(Pass::new(run)));
                self.fetch(id, Vec::new());
            })
        });
    }

    pub(super) fn summary(self) -> AnyElement {
        let results = self.results;
        let rows = list(
            move || results.with(Vec::len),
            move |at| {
                let row = move || results.with(|rows| rows.get(at.index()).cloned());
                view().px_3().child(ui::composer::recipient_choice_row(
                    move || row().map(|row| row.address).unwrap_or_default(),
                    move || match row() {
                        Some(row) if row.current(self.store) => row.pass().total(),
                        _ => nsh_core::t!("search.group.changed"),
                    },
                    || false,
                    move || row().is_none_or(|row| !row.current(self.store)),
                    move || {
                        if let Some(bucket) = row() {
                            self.issue.set(None);
                            self.page.set(Page::Mailbox(bucket.id));
                        }
                    },
                ))
            },
        )
        .keys(move || results.with(|rows| rows.iter().map(|row| row.id.get()).collect::<Vec<_>>()))
        .estimated_item_size(px(48.0))
        .style_when(ui::is_compact, |s| s.flex_1().min_h(px(0.0)))
        .style_when(|| !ui::is_compact(), |s| s.h(px(268.0)));
        view()
            .min_h(px(0.0))
            .style_when(ui::is_compact, |s| s.flex_1())
            .child(
                view()
                    .px_5()
                    .pt_3()
                    .pb_2()
                    .child(ui::note(tr("search.group.compare"))),
            )
            .child(rows)
            .into_element()
    }
}

impl Panel {
    pub(super) fn details(self, id: AccountId, dismiss: impl Fn() + Copy + 'static) -> AnyElement {
        let row = computed(move || self.result(id).filter(|row| row.current(self.store)));
        let results = computed(move || row.with(|row| row.as_ref()?.pass().result.clone()));
        let messages = list(
            move || results.with(|page| page.as_ref().map_or(0, |page| page.messages.len())),
            move |at| {
                let read =
                    move || results.with(|page| page.as_ref()?.messages.get(at.index()).cloned());
                view().px_3().child(ui::composer::recipient_choice_row(
                    move || {
                        read()
                            .map(|message| {
                                if message.subject.is_empty() {
                                    nsh_core::t!("search.group.no_subject")
                                } else {
                                    message.subject
                                }
                            })
                            .unwrap_or_default()
                    },
                    move || {
                        read()
                            .map(|message| {
                                let date = ui::full_date(message.date);
                                message.from.map_or_else(
                                    || date.clone(),
                                    |sender| format!("{} · {date}", sender.address),
                                )
                            })
                            .unwrap_or_default()
                    },
                    || false,
                    move || self.confirming.get(),
                    move || {
                        if let Some(message) = read()
                            && message.account == id
                            && self
                                .result(id)
                                .is_some_and(|bucket| bucket.current(self.store))
                        {
                            let title = if message.subject.is_empty() {
                                nsh_core::t!("search.group.no_subject")
                            } else {
                                message.subject
                            };
                            self.leave_mailbox(id);
                            self.nav.open_reader(message.id, title.into());
                            dismiss();
                        }
                    },
                ))
            },
        )
        .keys(move || {
            results.with(|page| {
                page.as_ref()
                    .map(|page| {
                        page.messages
                            .iter()
                            .map(|message| message.id.get())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            })
        })
        .estimated_item_size(px(48.0))
        .style_when(ui::is_compact, |s| s.flex_1().min_h(px(0.0)))
        .style_when(|| !ui::is_compact(), |s| s.h(px(240.0)));
        view()
            .min_h(px(0.0))
            .style_when(ui::is_compact, |s| s.flex_1())
            .child(view().px_5().pt_3().gap_2().child(dynamic(move || {
                let Some(bucket) = row.get() else {
                    return Some(ui::inline_error(tr("search.group.changed")).into_element());
                };
                let pass = bucket.pass();
                let count = pass.total();
                let title = nsh_core::t!(
                    "search.group.title_count",
                    address = bucket.address,
                    count = count
                );
                let detail = if let Some(problem) = &pass.error {
                    Some(problem.text())
                } else if let Some(page) = &pass.result {
                    match &page.remote {
                        RemoteSearch::Failed(_) => Some(nsh_core::t!("search.coverage.partial")),
                        RemoteSearch::NotRequested if pass.run.query.remote => {
                            Some(nsh_core::t!("search.server.local"))
                        }
                        _ if page.messages.is_empty() => {
                            Some(nsh_core::t!("search.coverage.no_available_matches"))
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                let unavailable =
                    Run::group_server(self.store, bucket.local.run.query.clone()).err();
                let loading = pass.phase != Phase::Idle;
                let local = bucket.remote.is_none();
                let error = pass.error.is_some();
                Some(
                    view()
                        .gap_2()
                        .child(ui::caption(title))
                        .child(ui::note(bucket.coverage()))
                        .child(detail.map(|text| ui::inline_error(text).into_element()))
                        .child(unavailable.map(|reason| ui::note(tr(reason)).into_element()))
                        .child(
                            view()
                                .flex_row()
                                .flex_wrap()
                                .gap_2()
                                .child((!local || error).then(|| {
                                    ui::sized_button(
                                        Variant::Outline,
                                        ButtonSize::Md,
                                        tr(if local {
                                            "search.group.retry"
                                        } else {
                                            "search.group.device"
                                        }),
                                    )
                                    .disabled(self.confirming)
                                    .on_press(move || {
                                        self.issue.set(None);
                                        self.update(id, |row| row.remote = None);
                                        if local {
                                            self.fetch(id, Vec::new());
                                        }
                                    })
                                    .into_element()
                                }))
                                .child(unavailable.is_none().then(|| {
                                    ui::sized_button(
                                        Variant::Outline,
                                        ButtonSize::Md,
                                        tr("search.group.remote"),
                                    )
                                    .disabled(move || loading || self.confirming.get())
                                    .on_press(move || self.server(id))
                                    .into_element()
                                })),
                        )
                        .into_element(),
                )
            })))
            .child(messages)
            .into_element()
    }

    pub(super) fn paging(self, id: AccountId) -> AnyElement {
        dynamic(move || {
            let row = self.result(id).filter(|row| row.current(self.store))?;
            let pass = row.pass();
            let previous = !pass.trail.is_empty();
            let next = pass.result.as_ref().and_then(|page| page.next.clone());
            let can_continue = pass.result.as_ref().is_some_and(|page| {
                !pass.run.query.remote || page.remote == RemoteSearch::Complete
            });
            let loading = pass.phase != Phase::Idle;
            if !can_continue || !previous && next.is_none() {
                return None;
            }
            Some(
                view()
                    .flex_row()
                    .flex_wrap()
                    .gap_2()
                    .child(previous.then(|| {
                        ui::sized_button(
                            Variant::Outline,
                            ButtonSize::Md,
                            tr("search.group.previous"),
                        )
                        .disabled(move || loading || self.confirming.get())
                        .on_press(move || {
                            if let Some(row) = self.result(id) {
                                let mut trail = row.pass().trail.clone();
                                trail.pop();
                                self.fetch(id, trail);
                            }
                        })
                        .into_element()
                    }))
                    .child(next.map(|cursor| {
                        ui::sized_button(Variant::Outline, ButtonSize::Md, tr("search.group.next"))
                            .disabled(move || loading || self.confirming.get())
                            .on_press(move || {
                                if let Some(row) = self.result(id) {
                                    let mut trail = row.pass().trail.clone();
                                    trail.push(cursor.clone());
                                    self.fetch(id, trail);
                                }
                            })
                            .into_element()
                    })),
            )
        })
        .into_element()
    }
}
