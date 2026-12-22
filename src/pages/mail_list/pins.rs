//! The pinned messages a list keeps in a section of their own at its top,
//! however far down its pages they lie.

use std::{cmp::Reverse, collections::HashSet, rc::Rc};

use fluxmail_proto::{Event, MailboxId, MessageSummary, ScopePageRequest, ScopePick};
use nsh_core::prelude::*;

use super::{ArchiveSource, MailList, Page, Patch, RowChange, Source};
use crate::{
    store::{Load, Message, Preferences, Store},
    ui::{self, ButtonSize, Icon, Variant},
};

/// The most pinned messages a section shows.
const LIMIT: u32 = 200;

/// The pinned messages of the place the list shows, kept current by the
/// engine's events and asked for again whenever the list is.
#[derive(Clone, Copy)]
pub(super) struct Pins(Signal<Option<Pinned>>);

#[derive(Clone, PartialEq)]
struct Pinned {
    source: Source,
    rows: Vec<Rc<MessageSummary>>,
}

impl Pinned {
    fn apply(&self, store: Store, event: &Event) -> Option<Self> {
        let patch = Patch::of(event)?;
        let mut changed = false;
        let mut rows = Vec::with_capacity(self.rows.len());
        for row in &self.rows {
            match patch.change(store, &self.source, row) {
                RowChange::Keep => rows.push(Rc::clone(row)),
                RowChange::Update(new) if new.pinned => {
                    changed = true;
                    rows.push(Rc::new(new.clone()));
                }
                RowChange::Update(_) | RowChange::Remove => changed = true,
            }
        }
        if let Event::MessagesUpserted(upserts) = event {
            for new in upserts {
                if new.pinned
                    && holds(&self.source, new.mailbox)
                    && self.source.still_lists(store, new.mailbox, new)
                    && !self.rows.iter().any(|row| row.id == new.id)
                {
                    changed = true;
                    rows.push(Rc::new(new.clone()));
                }
            }
        }
        changed.then(|| Self {
            source: self.source.clone(),
            rows,
        })
    }
}

/// Whether `source` lists the whole of `folder`, so that a message pinned in
/// it belongs in the section. Of a view only the engine can say.
fn holds(source: &Source, folder: MailboxId) -> bool {
    match source {
        Source::Archives(sources) => sources.contains(&ArchiveSource::Folder(folder)),
        Source::Mailbox(fluxmail_proto::MessageScope::Mailbox(id)) => *id == folder,
        _ => false,
    }
}

async fn load(store: Store, source: Source) -> Result<Pinned, Message> {
    let mut rows = Vec::new();
    for scope in source.scopes() {
        let page = store
            .scope_page(ScopePageRequest {
                scope,
                pick: ScopePick::Pinned,
                after: None,
                limit: LIMIT,
                counted: false,
            })
            .await?;
        rows.extend(page.messages.into_iter().map(Rc::new));
    }
    Ok(Pinned { source, rows })
}

impl Pins {
    pub(super) fn follow(store: Store, source: Memo<Source>) -> Self {
        let pins = signal(None::<Pinned>);
        let subscription = store.subscribe_events(move |event| {
            let next = pins.with_untracked(|pins| pins.as_ref()?.apply(store, event));
            if next.is_some() {
                pins.set(next);
            }
        });
        cleanup(move || store.unsubscribe_event(subscription));
        let loaded = resource(
            move || {
                let source = source.get();
                (matches!(store.load(), Load::Ready) && source.has_pinned_section())
                    .then(|| (source, store.mail_revision()))
            },
            move |(source, _), _| load(store, source),
        );
        // A failure keeps what is known; the list's own query reports it.
        effect(move || {
            if let Some(found) = loaded.get() {
                pins.set(Some(found));
            }
        });
        Self(pins)
    }

    /// The pinned messages of `source`, newest first: those its loaded
    /// `page` holds and those further down.
    pub(super) fn of(self, source: &Source, page: Option<&Page>) -> Vec<Rc<MessageSummary>> {
        if !source.has_pinned_section() {
            return Vec::new();
        }
        let listed = || page.into_iter().flat_map(|page| &page.rows);
        let mut rows: Vec<_> = listed().filter(|row| row.pinned).cloned().collect();
        self.0.with(|pins| {
            if let Some(pins) = pins.as_ref().filter(|pins| pins.source == *source) {
                let known: HashSet<_> = listed().map(|row| row.id).collect();
                rows.extend(
                    pins.rows
                        .iter()
                        .filter(|pin| !known.contains(&pin.id))
                        .cloned(),
                );
            }
        });
        rows.sort_unstable_by_key(|row| Reverse((row.date, row.id)));
        rows
    }
}

/// The heading of the pinned section, which folds it away.
pub(super) fn heading(list: MailList, prefs: Preferences) -> impl IntoElement {
    let open = move || !prefs.pinned_folded();
    when(
        move || list.pinned.with(|rows| !rows.is_empty()),
        move || {
            view().px(ui::GUTTER).pb_1().flex_row().child(
                ui::sized_icon_label_button(Variant::Ghost, ButtonSize::Sm, Icon::Pin, move || {
                    nsh_core::t!("triage.pinned.title", count = list.pinned.with(Vec::len))
                })
                .expanded(move || Some(open()))
                .on_press(move || {
                    // Rows picked under the fold must not take commands.
                    batch(|| {
                        list.batch.clear();
                        prefs.set_pinned_folded(untracked(open));
                    });
                })
                .child(ui::disclosure_chevron(open)),
            )
        },
    )
}
