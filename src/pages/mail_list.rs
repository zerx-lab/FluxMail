//! The mailbox's local results, search and synchronization controls.

use std::rc::Rc;

use fluxmail_proto::{
    Correspondent, FailureKind, Mailbox as Folder, MessageId, MessageScope, MessageSummary,
    SyncState,
};
use nsh_core::prelude::*;

use crate::{
    extensions::{MailboxContext, SlotId, SurfaceId, ensure_extensions},
    i18n::tr,
    nav::{ComposeRequest, Mailbox, Nav, SettingsSection, ensure_nav},
    store::{Load, Message, Store, use_store},
    ui::{self, ButtonSize, Icon, PaneSurface, Variant},
};

const PAGE_SIZE: u32 = 50;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Filter {
    #[default]
    All,
    Unread,
    Starred,
}

impl Filter {
    fn matches(self, row: &MessageSummary) -> bool {
        match self {
            Self::All => true,
            Self::Unread => !row.flags.seen,
            Self::Starred => row.flags.flagged,
        }
    }
}

#[derive(Clone, PartialEq)]
enum Source {
    Mailbox(MessageScope),
    Search(SharedString),
}

struct Page {
    source: Source,
    rows: Vec<Rc<MessageSummary>>,
    more: bool,
}

#[derive(Clone, Copy)]
pub(super) struct MailList {
    folder: Memo<Option<Folder>>,
    draft: Signal<String>,
    source: Memo<Source>,
    search: Signal<Option<SharedString>>,
    filter: Signal<Filter>,
    limit: Signal<u32>,
    selection: Signal<Option<MessageId>>,
    auto_selected: Signal<bool>,
    page: Resource<Rc<Page>, Message>,
    visible: Memo<Vec<Rc<MessageSummary>>>,
}

/// Shared reactive coordination handle for the 3-column mail workspace
/// (`MailSidebarModule`, `MailListModule`, `MailReaderModule`).
///
/// Provided automatically by `mail_surface`, or lazily created on demand when
/// any mail sub-module is mounted standalone in a custom layout.
#[derive(Clone, Copy)]
pub(crate) struct MailWorkspace {
    pub(crate) list: MailList,
    pub(crate) selected: Memo<Option<Rc<MessageSummary>>>,
    pub(crate) auto_selected: Signal<bool>,
    pub(crate) outbox: Signal<bool>,
}

/// Creates and provides a fresh [`MailWorkspace`] in the current component scope.
pub(crate) fn provide_mail_workspace() -> MailWorkspace {
    let store = use_store();
    let nav = ensure_nav();
    let list = MailList::new(store, nav);
    let selected = list.selected();
    let outbox = signal(false);
    let ws = MailWorkspace {
        list,
        selected,
        auto_selected: list.auto_selected,
        outbox,
    };
    provide_context(ws);
    ws
}

/// Returns the ambient [`MailWorkspace`], creating and providing one if a
/// sub-module was mounted standalone outside `mail_surface`.
pub(crate) fn ensure_mail_workspace() -> MailWorkspace {
    if let Some(ws) = use_context::<MailWorkspace>() {
        ws
    } else {
        provide_mail_workspace()
    }
}

/// Standalone hot-swappable mail list column surface.
pub(crate) fn mail_list_surface() -> AnyElement {
    let store = use_store();
    let nav = ensure_nav();
    let ws = ensure_mail_workspace();
    ensure_extensions()
        .render_surface(SurfaceId::MAIL_LIST, move || {
            mailbox(store, nav, ws.list, ws.outbox)
        })
        .into_element()
}

impl MailList {
    pub(super) fn new(store: Store, nav: Nav) -> Self {
        let folder = computed(move || {
            let id = nav.folder()?;
            store.mailboxes().into_iter().find(|folder| folder.id == id)
        });
        let search = signal(None::<SharedString>);
        let draft = signal(String::new());
        let filter = signal(Filter::All);
        let source = computed(move || match search.get() {
            Some(term) => Source::Search(term),
            None => Source::Mailbox(folder.with(|folder| {
                folder.as_ref().map_or_else(
                    || MessageScope::Role(nav.mailbox().role()),
                    |folder| MessageScope::Mailbox(folder.id),
                )
            })),
        });
        let limit = signal(PAGE_SIZE);
        let selection = signal(None);
        let auto_selected = signal(false);
        // Switching folders must not retain selection, search or page depth.
        let location = computed(move || (nav.folder(), nav.mailbox()));
        effect(move || {
            let _location = location.get();
            batch(|| {
                draft.set(String::new());
                search.set(None);
                filter.set(Filter::All);
                selection.set(None);
                auto_selected.set(false);
                limit.set(PAGE_SIZE);
            });
        });
        let cached = stored(None::<(u64, Rc<Page>)>);
        let failed = stored(None::<(Source, Message)>);
        let page = resource(
            move || {
                matches!(store.load(), Load::Ready)
                    .then(|| (source.get(), store.mail_revision(), limit.get()))
            },
            move |(source, revision, limit), info| async move {
                let previous = cached.with(|cached| {
                    cached
                        .as_ref()
                        .filter(|(known_revision, page)| {
                            !info.refetching
                                && *known_revision == revision
                                && page.source == source
                                && u32::try_from(page.rows.len()).is_ok_and(|count| count < limit)
                        })
                        .map(|(_, page)| Rc::clone(page))
                });
                let page = match load(store, source.clone(), limit, previous.as_deref()).await {
                    Ok(page) => {
                        failed.replace(None);
                        Rc::new(page)
                    }
                    Err(error) => {
                        let repeated = failed.with(|known| {
                            known.as_ref().is_some_and(|(previous, message)| {
                                previous == &source && message == &error
                            })
                        });
                        if info.refetching || !repeated {
                            store.report("mail.list_failed", error.clone());
                            failed.replace(Some((source, error.clone())));
                        }
                        return Err(error);
                    }
                };
                cached.replace(Some((revision, Rc::clone(&page))));
                Ok(page)
            },
        );
        let visible = computed(move || {
            let current_filter = filter.get();
            let selected_id = selection.get();
            source.with(|src| {
                page.with(|page| {
                    let Some(page) = page.map(Rc::as_ref).filter(|page| &page.source == src) else {
                        return Vec::new();
                    };
                    page.rows
                        .iter()
                        .filter(|row| selected_id == Some(row.id) || current_filter.matches(row))
                        .cloned()
                        .collect()
                })
            })
        });
        // Auto-select the first loaded message on desktop so the reader pane
        // shows content immediately without requiring an extra click. Mark it
        // as auto-selected so unread mail is not silently marked read until
        // the user explicitly selects it.
        effect(move || {
            if !is_desktop() || selection.get().is_some() {
                return;
            }
            let first = visible.with(|rows| rows.first().map(|row| row.id));
            if let Some(id) = first {
                batch(|| {
                    auto_selected.set(true);
                    selection.set(Some(id));
                });
            }
        });
        // Select a specific message when requested by a macOS notification or
        // Dynamic Island click once its mailbox rows are loaded.
        effect(move || {
            let Some(target) = nav.pending_message() else {
                return;
            };
            let found = visible.with(|rows| rows.iter().any(|row| row.id == target));
            if found {
                batch(|| {
                    auto_selected.set(false);
                    selection.set(Some(target));
                    nav.clear_pending_message();
                });
            }
        });
        // Warm the in-memory body cache for the top rows and immediate neighbors
        // of the selected message via a single background queue.
        effect(move || {
            let selected_id = selection.get();
            let targets: Vec<MessageId> = visible.with(|rows| {
                let mut ids = Vec::new();
                for row in rows.iter().take(3) {
                    ids.push(row.id);
                }
                if let Some(id) = selected_id
                    && let Some(idx) = rows.iter().position(|row| row.id == id)
                {
                    let start = idx.saturating_sub(1);
                    let end = idx.saturating_add(3).min(rows.len());
                    for row in rows.get(start..end).into_iter().flatten() {
                        if !ids.contains(&row.id) {
                            ids.push(row.id);
                        }
                    }
                }
                ids
            });
            store.prefetch_bodies(targets);
        });
        Self {
            folder,
            draft,
            source,
            search,
            filter,
            limit,
            selection,
            auto_selected,
            page,
            visible,
        }
    }

    fn with_page<T>(self, f: impl FnOnce(Option<&Page>) -> T) -> T {
        self.source.with(|source| {
            self.page
                .with(|page| f(page.map(Rc::as_ref).filter(|page| &page.source == source)))
        })
    }

    fn set_search(self, term: Option<SharedString>) {
        batch(|| {
            self.selection.set(None);
            self.limit.set(PAGE_SIZE);
            self.search.set(term);
        });
    }

    /// Shows the next page of what the list holds, unless one is on its
    /// way or nothing is left.
    fn load_more(self) {
        let more = self.with_page(|page| page.is_some_and(|page| page.more));
        if more && !self.page.loading() {
            self.limit
                .update(|limit| *limit = limit.saturating_add(PAGE_SIZE));
        }
    }

    fn set_filter(self, kind: Filter) {
        if self.filter.get_untracked() == kind {
            return;
        }
        let keep_selection = self.selection.get_untracked().is_some_and(|id| {
            self.with_page(|page| {
                page.and_then(|page| page.rows.iter().find(|row| row.id == id))
                    .is_some_and(|row| kind.matches(row))
            })
        });
        batch(|| {
            if !keep_selection {
                self.selection.set(None);
            }
            self.filter.set(kind);
        });
    }

    pub(super) fn selected(self) -> Memo<Option<Rc<MessageSummary>>> {
        computed(move || {
            let id = self.selection.get()?;
            self.with_page(|page| {
                page.and_then(|page| page.rows.iter().find(|row| row.id == id).cloned())
            })
        })
    }
}

async fn load(
    store: Store,
    source: Source,
    limit: u32,
    previous: Option<&Page>,
) -> Result<Page, Message> {
    let (rows, more) = match &source {
        Source::Search(term) => (
            store
                .search(term.as_ref())
                .await?
                .into_iter()
                .map(Rc::new)
                .collect(),
            false,
        ),
        Source::Mailbox(scope) => {
            // Reuse the current prefix on pagination. An engine event invalidates it.
            let mut rows = previous.map_or_else(Vec::new, |page| page.rows.clone());
            let mut remaining = limit
                .saturating_add(1)
                .saturating_sub(u32::try_from(rows.len()).unwrap_or(u32::MAX));
            while remaining > 0 {
                // The engine caps each request at 500. Its stored cursor breaks date ties.
                let size = remaining.min(500);
                let next = store
                    .messages(*scope, rows.last().map(|row| row.id), size)
                    .await?;
                let full = u32::try_from(next.len()) == Ok(size);
                rows.extend(next.into_iter().map(Rc::new));
                if !full {
                    break;
                }
                remaining -= size;
            }
            let more = u32::try_from(rows.len()).is_ok_and(|count| count > limit);
            if more {
                rows.pop();
            }
            (rows, more)
        }
    };
    Ok(Page { source, rows, more })
}

pub(super) fn mailbox(store: Store, nav: Nav, list: MailList, outbox: Signal<bool>) -> AnyElement {
    let extensions = ensure_extensions();
    let draft = list.draft;
    let backfill_busy = signal(false);
    let refresh_busy = signal(false);
    let syncing = computed(move || {
        let account = list
            .folder
            .with(|folder| folder.as_ref().map(|folder| folder.account));
        store.sync_states().iter().any(|state| {
            account.is_none_or(|id| state.account == id) && state.state == SyncState::Syncing
        })
    });
    let can_send = move || {
        store
            .accounts()
            .iter()
            .any(|account| account.settings.is_some())
    };
    let submit = move || {
        let term = draft.with_untracked(|value| {
            let term = value.trim();
            (!term.is_empty()).then(|| SharedString::from(term.to_owned()))
        });
        list.set_search(term);
    };
    let clear = move || {
        draft.set(String::new());
        list.set_search(None);
    };
    let clearable =
        move || draft.with(|value| !value.is_empty()) || list.search.with(Option::is_some);
    let refreshing = move || syncing.get() || refresh_busy.get();
    // The header's commands share one capsule, like the reader's toolbar.
    let actions = ui::reader::toolbar_group()
        .child(
            ui::header_button(Icon::Refresh, "mail.refresh", refreshing)
                .disabled(move || refreshing() || !can_send())
                .on_press(move || {
                    let account = list
                        .folder
                        .with_untracked(|folder| folder.as_ref().map(|folder| folder.account));
                    refresh_busy.set(true);
                    store.run_operation(async move {
                        if let Err(error) = store.sync_mail(account).await {
                            store.report("notifications.sync", error);
                        }
                        refresh_busy.try_set(false);
                    });
                }),
        )
        .child((!is_desktop()).then(|| {
            ui::header_button(Icon::Outbox, "mail.outbox", || false)
                .on_press(move || outbox.set(true))
        }))
        .child(
            ui::header_button(Icon::Compose, "mail.compose", || false)
                .disabled(move || !can_send())
                .on_press(move || nav.open_compose(ComposeRequest::New)),
        )
        .child(
            extensions.render_slot_with(SlotId::MailboxActions, move || MailboxContext {
                mailbox: SharedString::from(nav.mailbox().key()),
                folder_id: nav.folder().map(fluxmail_proto::MailboxId::get),
                account_id: list.folder.with(|f| f.as_ref().map(|m| m.account.get())),
            }),
        );
    let filter_bar = filter_pills(list);
    let search = view().px_4().pb_2().child(ui::search_field(
        "mail.search_label",
        draft,
        clearable,
        submit,
        clear,
    ));
    ui::pane(PaneSurface::Mailbox, move || {
        list.folder.with(|folder| {
            folder.as_ref().map_or_else(
                || nsh_core::t!(nav.mailbox().label()),
                crate::nav::folder_display_name,
            )
        })
    })
    .subtitle(move || match list.source.get() {
        Source::Search(_) => nsh_core::t!("mail.search_scope"),
        Source::Mailbox(_) if syncing.get() => nsh_core::t!("mail.syncing"),
        Source::Mailbox(_) => list.folder.with(|folder| {
            folder
                .as_ref()
                .and_then(|folder| {
                    store
                        .accounts()
                        .into_iter()
                        .find(|account| account.id == folder.account)
                })
                .map_or_else(
                    || nsh_core::t!("mail.all_accounts"),
                    |account| account.address.to_string(),
                )
        }),
    })
    .actions(actions)
    .back("nav.back", move || nav.show_mailboxes())
    .content(
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(filter_bar)
            .child(search)
            .child(
                extensions.render_slot_with(SlotId::MailboxBanner, move || MailboxContext {
                    mailbox: SharedString::from(nav.mailbox().key()),
                    folder_id: nav.folder().map(fluxmail_proto::MailboxId::get),
                    account_id: list.folder.with(|f| f.as_ref().map(|m| m.account.get())),
                }),
            )
            .child(results(store, nav, list))
            .child(when(
                move || list.with_page(|page| page.is_some_and(|page| page.more)),
                move || {
                    ui::foot_bar(
                        ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("mail.load_more"))
                            .disabled(move || list.page.loading())
                            .on_press(move || list.load_more()),
                    )
                },
            ))
            .child(when(
                move || {
                    list.folder.with(|folder| {
                        folder.as_ref().is_some_and(|folder| {
                            list.with_page(|page| {
                                page.is_some_and(|page| {
                                    matches!(page.source, Source::Mailbox(_))
                                        && !page.more
                                        && usize::try_from(folder.total)
                                            .is_ok_and(|total| total > page.rows.len())
                                })
                            })
                        })
                    })
                },
                move || {
                    ui::foot_bar(
                        ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("mail.fetch_older"))
                            .busy(backfill_busy)
                            .disabled(move || backfill_busy.get() || list.page.loading())
                            .on_press(move || {
                                let Some(id) = list.folder.with_untracked(|folder| {
                                    folder.as_ref().map(|folder| folder.id)
                                }) else {
                                    return;
                                };
                                backfill_busy.set(true);
                                store.run_operation(async move {
                                    if let Err(error) = store.fetch_older(id, PAGE_SIZE).await {
                                        store.report("notifications.fetch_older", error);
                                    }
                                    backfill_busy.try_set(false);
                                });
                            }),
                    )
                },
            )),
    )
}

fn filter_pills(list: MailList) -> impl IntoElement {
    let counts = computed(move || {
        list.with_page(|page| {
            let Some(page) = page else {
                return (0_u32, 0_u32);
            };
            let mut unread = 0_u32;
            let mut starred = 0_u32;
            for row in &page.rows {
                if !row.flags.seen {
                    unread = unread.saturating_add(1);
                }
                if row.flags.flagged {
                    starred = starred.saturating_add(1);
                }
            }
            (unread, starred)
        })
    });
    let items = vec![
        ui::FilterTab {
            value: Filter::All,
            label: "mail.filter.all",
            count: None,
        },
        ui::FilterTab {
            value: Filter::Unread,
            label: "mail.filter.unread",
            count: Some(Rc::new(move || counts.get().0)),
        },
        ui::FilterTab {
            value: Filter::Starred,
            label: "mail.filter.starred",
            count: Some(Rc::new(move || counts.get().1)),
        },
    ];
    view().px_4().pb_2().child(ui::filter_bar(
        items,
        move || list.filter.get(),
        move |kind| list.set_filter(kind),
    ))
}

fn results(store: Store, nav: Nav, list: MailList) -> impl IntoElement {
    let populated = computed(move || list.visible.with(|rows| !rows.is_empty()));
    view().flex_1().min_h(px(0.0))
        .child(when(populated, move || rows(store, nav, list)).otherwise(move || {
            dynamic(move || {
                if list.page.loading() {
                    return ui::loading_state("mail.loading").into_element();
                }
                if list.page.with_error(|error| error.is_some()) {
                    return ui::retry_state("mail.list_failed", move || list.page.refetch()).into_element();
                }
                let source = list.source.get();
                if matches!(source, Source::Search(_)) {
                    return ui::pane_placeholder(Icon::Search, tr("mail.no_results"), tr("mail.no_results_hint")).into_element();
                }
                let mailbox = nav.mailbox();
                let account = list.folder.with(|folder| folder.as_ref().map(|folder| folder.account));
                let states = store.sync_states();
                let scoped = || states.iter().filter(|sync| account.is_none_or(|id| id == sync.account));
                let state = if scoped().any(|sync| matches!(&sync.state, SyncState::Failed(failure) if failure.kind == FailureKind::RateLimited)) {
                    Some(("mail.sync_paused", "mail.sync_paused_hint"))
                } else if scoped().any(|sync| sync.state == SyncState::Syncing) {
                    return ui::loading_state("mail.fetching").into_element();
                } else if scoped().any(|sync| matches!(sync.state, SyncState::Failed(_))) {
                    Some(("mail.sync_incomplete", "mail.sync_incomplete_hint"))
                } else {
                    None
                };
                if let Some((title, hint)) = state {
                    return ui::pane_placeholder(mailbox.glyph(), tr(title), tr(hint)).into_element();
                }
                let concrete = matches!(source, Source::Mailbox(MessageScope::Mailbox(_)));
                let hint = if concrete { "mail.folder_empty" } else { mailbox.empty_hint() };
                let needs_setup = store.accounts().iter().all(|account| account.settings.is_none());
                view().flex_1()
                    .child(ui::pane_placeholder(mailbox.glyph(), tr("mail.empty"), tr(hint)))
                    .child(needs_setup.then(|| {
                        ui::button(Variant::Outline, tr("mail.configure"))
                            .m_2()
                            .self_center()
                            .on_press(move || nav.open_settings(SettingsSection::Accounts))
                    }))
                    .into_element()
            })
        }))
        .child(when(move || populated.get() && !list.page.loading() && list.page.with_error(|error| error.is_some()), move || {
            ui::retry_state("mail.list_failed", move || list.page.refetch())
        }))
}

/// What a row shows of `message`: whom it is from (or to, in sent mail and
/// drafts across accounts), its date, subject, the start of its text with
/// whitespace runs folded, and its state.
fn row_data(store: Store, nav: Nav, message: &MessageSummary) -> ui::MessageRowData {
    let address = match nav.mailbox() {
        Mailbox::Sent | Mailbox::Drafts if nav.folder().is_none() => message.to.first(),
        _ => message.from.as_ref(),
    };
    let show_account = nav.folder().is_none();
    message_row_data(store, message, address, show_account)
}

pub(super) fn message_subject(message: &MessageSummary) -> SharedString {
    if message.subject.trim().is_empty() {
        SharedString::from(nsh_core::t!("mail.no_subject"))
    } else {
        SharedString::from(message.subject.clone())
    }
}

pub(super) fn message_row_data(
    store: Store,
    message: &MessageSummary,
    address: Option<&Correspondent>,
    show_account: bool,
) -> ui::MessageRowData {
    let correspondent = address.map_or_else(SharedString::default, |address| {
        SharedString::from(
            address
                .name
                .as_deref()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or(&address.address)
                .to_owned(),
        )
    });
    let preview = message
        .preview
        .as_deref()
        .map(|preview| preview.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|preview| !preview.is_empty())
        .map(SharedString::from);
    let account = show_account
        .then(|| {
            store
                .accounts()
                .into_iter()
                .find(|account| account.id == message.account)
                .map(|account| SharedString::from(account.label().to_owned()))
        })
        .flatten();
    let unread = !message.flags.seen;
    let starred = message.flags.flagged;
    let status = match (unread, starred) {
        (true, true) => nsh_core::t!("mail.unread_starred"),
        (true, false) => nsh_core::t!("mail.unread"),
        (false, true) => nsh_core::t!("mail.starred"),
        (false, false) => String::new(),
    };
    ui::MessageRowData {
        correspondent,
        date: ui::list_date(message.date),
        subject: message_subject(message),
        preview,
        account,
        unread,
        starred,
        attachment: message.has_attachments == Some(true),
        status: status.into(),
    }
}

fn rows(store: Store, nav: Nav, list: MailList) -> impl IntoElement {
    // Whether the row at `index` is the selected message.
    let selected_at = move |index: usize| {
        list.selection.get().is_some_and(|id| {
            list.visible
                .with(|rows| rows.get(index).is_some_and(|row| row.id == id))
        })
    };
    nsh_core::element::list(
        move || list.visible.with(Vec::len),
        move |at| {
            let row = computed(move || list.visible.with(|rows| rows.get(at.index()).cloned()));
            let data = computed(move || {
                row.with(|value| {
                    value
                        .as_deref()
                        .map_or_else(ui::MessageRowData::default, |message| {
                            row_data(store, nav, message)
                        })
                })
            });
            let selected = move || selected_at(at.index());
            let separated = move || {
                let index = at.index();
                let next = index.saturating_add(1);
                list.visible.with(|rows| next < rows.len())
                    && !selected_at(index)
                    && !selected_at(next)
            };
            ui::message_row(data, selected, separated).on_press(move || {
                if let Some(id) =
                    row.with_untracked(|value| value.as_ref().map(|message| message.id))
                {
                    batch(|| {
                        list.auto_selected.set(false);
                        list.selection.set(Some(id));
                    });
                    nav.show_message();
                }
            })
        },
    )
    .estimated_item_size(px(104.0))
    .keys(move || {
        list.visible
            .with(|rows| rows.iter().map(|row| row.id.get()).collect::<Vec<_>>())
    })
    // Reaching the end of the whole mailbox's rows shows the next ones. A
    // filter that hides most rows keeps to the command under the list:
    // its few rows always sit at the end, and would walk the whole cache.
    .on_load_more(move || {
        if list.filter.get_untracked() == Filter::All {
            list.load_more();
        }
    })
    .flex_1()
}
