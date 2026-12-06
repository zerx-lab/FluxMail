//! The mailbox's local results, search and synchronization controls.

use std::rc::Rc;

use fluxmail_proto::{
    FailureKind, Mailbox as Folder, MessageId, MessageScope, MessageSummary, SyncState,
};
use nsh_core::prelude::*;

use super::compose::ComposeRequest;
use crate::{
    i18n::tr,
    nav::{Mailbox, Nav, SettingsSection},
    store::{Message, Store},
    ui::{self, Icon, PaneSurface, Variant},
};

const PAGE_SIZE: u32 = 50;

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
    limit: Signal<u32>,
    selection: Signal<Option<MessageId>>,
    page: Resource<Rc<Page>, Message>,
}

impl MailList {
    pub(super) fn new(store: Store, nav: Nav) -> Self {
        let folder = computed(move || {
            let id = nav.folder()?;
            store.mailboxes().into_iter().find(|folder| folder.id == id)
        });
        let search = signal(None::<SharedString>);
        let draft = signal(String::new());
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
        // Switching folders must not retain selection, search or page depth.
        let location = computed(move || (nav.folder(), nav.mailbox()));
        effect(move || {
            let _location = location.get();
            batch(|| {
                draft.set(String::new());
                search.set(None);
                selection.set(None);
                limit.set(PAGE_SIZE);
            });
        });
        let cached = stored(None::<(u64, Rc<Page>)>);
        let failed = stored(None::<(Source, Message)>);
        let page = resource(
            move || Some((source.get(), store.mail_revision(), limit.get())),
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
        Self {
            folder,
            draft,
            source,
            search,
            limit,
            selection,
            page,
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

    pub(super) fn selected(self) -> Memo<Option<Rc<MessageSummary>>> {
        computed(move || {
            let id = self.selection.get()?;
            self.with_page(|page| page?.rows.iter().find(|row| row.id == id).cloned())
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

pub(super) fn mailbox(
    store: Store,
    nav: Nav,
    list: MailList,
    compose: Signal<Option<ComposeRequest>>,
    outbox: Signal<bool>,
) -> AnyElement {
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
    let submit = move || {
        let term = draft.with_untracked(|value| {
            let term = value.trim();
            (!term.is_empty()).then(|| SharedString::from(term.to_owned()))
        });
        list.set_search(term);
    };
    let toolbar = view()
        .px_2()
        .pt_2()
        .gap_2()
        .child(
            view()
                .flex_row()
                .gap_1()
                .child(
                    ui::button(Variant::Primary, tr("mail.compose"))
                        .disabled(move || {
                            !store
                                .accounts()
                                .iter()
                                .any(|account| account.settings.is_some())
                        })
                        .on_press(move || compose.set(Some(ComposeRequest::New))),
                )
                .child(
                    ui::button(Variant::Ghost, tr("mail.refresh"))
                        .busy(move || syncing.get() || refresh_busy.get())
                        .disabled(move || {
                            syncing.get()
                                || refresh_busy.get()
                                || !store
                                    .accounts()
                                    .iter()
                                    .any(|account| account.settings.is_some())
                        })
                        .on_press(move || {
                            let account = list.folder.with_untracked(|folder| {
                                folder.as_ref().map(|folder| folder.account)
                            });
                            refresh_busy.set(true);
                            store.run_operation(async move {
                                if let Err(error) = store.sync_mail(account).await {
                                    store.report("notifications.sync", error);
                                }
                                refresh_busy.try_set(false);
                            });
                        }),
                )
                .child(
                    ui::button(Variant::Ghost, tr("mail.outbox"))
                        .on_press(move || outbox.set(true)),
                ),
        )
        .child(
            view()
                .flex_row()
                .items_end()
                .gap_1()
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(ui::text_field("mail.search_label", draft).on_submit(submit)),
                )
                .child(ui::button(Variant::Outline, tr("mail.search")).on_press(submit))
                .child(when(
                    move || list.search.with(Option::is_some),
                    move || {
                        ui::sized_icon_button(
                            ui::ButtonSize::Md,
                            Icon::Close,
                            tr("mail.clear_search"),
                        )
                        .on_press(move || {
                            draft.set(String::new());
                            list.set_search(None);
                        })
                    },
                )),
        )
        .child(when(syncing, || ui::loading_state("mail.syncing")));
    ui::pane(PaneSurface::Mailbox, move || {
        list.folder.with(|folder| {
            folder.as_ref().map_or_else(
                || nsh_core::t!(nav.mailbox().label()),
                |folder| folder.path.join(" / "),
            )
        })
    })
    .subtitle(move || match list.source.get() {
        Source::Search(_) => nsh_core::t!("mail.search_scope"),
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
    .back("nav.back", move || nav.show_mailboxes())
    .content(
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(toolbar)
            .child(results(store, nav, list))
            .child(when(
                move || list.with_page(|page| page.is_some_and(|page| page.more)),
                move || {
                    ui::button(Variant::Ghost, tr("mail.load_more"))
                        .disabled(move || list.page.loading())
                        .on_press(move || {
                            list.limit
                                .update(|limit| *limit = limit.saturating_add(PAGE_SIZE))
                        })
                        .self_center()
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
                    ui::button(Variant::Ghost, tr("mail.fetch_older"))
                        .busy(backfill_busy)
                        .disabled(move || backfill_busy.get() || list.page.loading())
                        .on_press(move || {
                            let Some(id) = list
                                .folder
                                .with_untracked(|folder| folder.as_ref().map(|folder| folder.id))
                            else {
                                return;
                            };
                            backfill_busy.set(true);
                            store.run_operation(async move {
                                if let Err(error) = store.fetch_older(id, PAGE_SIZE).await {
                                    store.report("notifications.fetch_older", error);
                                }
                                backfill_busy.try_set(false);
                            });
                        })
                        .self_center()
                },
            )),
    )
}

fn results(store: Store, nav: Nav, list: MailList) -> impl IntoElement {
    let populated =
        computed(move || list.with_page(|page| page.is_some_and(|page| !page.rows.is_empty())));
    view().flex_1().min_h(px(0.0))
        .child(when(populated, move || rows(nav, list)).otherwise(move || {
            dynamic(move || {
                if list.page.loading() {
                    return view().pt_4().child(ui::loading_state("mail.loading")).into_element();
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
                    return view().pt_4().child(ui::loading_state("mail.fetching")).into_element();
                } else if scoped().any(|sync| matches!(sync.state, SyncState::Failed(_))) {
                    Some(("mail.sync_incomplete", "mail.sync_incomplete_hint"))
                } else {
                    None
                };
                if let Some((title, hint)) = state {
                    return ui::pane_placeholder(super::mail::glyph(mailbox), tr(title), tr(hint)).into_element();
                }
                let concrete = matches!(source, Source::Mailbox(MessageScope::Mailbox(_)));
                let hint = if concrete { "mail.folder_empty" } else { mailbox.empty_hint() };
                let needs_setup = store.accounts().iter().all(|account| account.settings.is_none());
                view().flex_1()
                    .child(ui::pane_placeholder(super::mail::glyph(mailbox), tr("mail.empty"), tr(hint)))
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

fn rows(nav: Nav, list: MailList) -> impl IntoElement {
    virtual_list(
        move || list.with_page(|page| page.map_or(0, |page| page.rows.len())),
        move |at| {
            let row = computed(move || list.with_page(|page| page?.rows.get(at.index()).cloned()));
            ui::message_row(
                move || {
                    row.with(|value| match value.as_ref() {
                        Some(message) if !message.subject.is_empty() => {
                            SharedString::from(message.subject.clone())
                        }
                        _ => SharedString::from(nsh_core::t!("mail.no_subject")),
                    })
                },
                move || {
                    row.with(|value| {
                        let message = value.as_ref()?;
                        let address = match nav.mailbox() {
                            Mailbox::Sent | Mailbox::Drafts if nav.folder().is_none() => {
                                message.to.first()
                            }
                            _ => message.from.as_ref(),
                        }?;
                        Some(SharedString::from(
                            address
                                .name
                                .clone()
                                .filter(|name| !name.is_empty())
                                .unwrap_or_else(|| address.address.clone()),
                        ))
                    })
                    .unwrap_or_default()
                },
                move || {
                    row.with(|value| match value.as_ref() {
                        Some(message) if !message.flags.seen && message.flags.flagged => {
                            SharedString::from(nsh_core::t!("mail.unread_starred"))
                        }
                        Some(message) if !message.flags.seen => {
                            SharedString::from(nsh_core::t!("mail.unread"))
                        }
                        Some(message) if message.flags.flagged => {
                            SharedString::from(nsh_core::t!("mail.starred"))
                        }
                        _ => SharedString::default(),
                    })
                },
                move || {
                    row.with(|value| {
                        value
                            .as_ref()
                            .is_some_and(|message| list.selection.get() == Some(message.id))
                    })
                },
                move || row.with(|value| value.as_ref().is_some_and(|message| !message.flags.seen)),
            )
            .on_press(move || {
                if let Some(id) =
                    row.with_untracked(|value| value.as_ref().map(|message| message.id))
                {
                    list.selection.set(Some(id));
                    nav.show_message();
                }
            })
        },
    )
    .estimated_item_size(px(56.0))
    .keys(move || {
        list.with_page(|page| {
            page.map_or_else(Vec::new, |page| {
                page.rows.iter().map(|row| row.id.get()).collect()
            })
        })
    })
    .flex_1()
}
