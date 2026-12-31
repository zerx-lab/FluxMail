//! Address book workspace. It stays mounted behind other tabs until its own
//! closes; its keys are bound only while it shows. Navigation and draft
//! triggers outlive it.

mod detail;
mod duplicates;
mod select;
mod teams;
mod tools;

use super::contact_editor::{EditContact, editor};
use crate::{
    extensions::{SlotId, SurfaceId, ensure_extensions},
    i18n::tr,
    nav::{Nav, Tab, ensure_nav},
    store::{
        ColumnLayout, Load, Message, Store, shown_revision, surface_shown, use_preferences,
        use_store,
    },
    ui::{self, ButtonSize, Icon, PaneSurface, Variant},
};
use fluxmail_proto::{
    AccountId, ContactGroup, ContactId, ContactPage, ContactPageRequest, ContactScope, ContactSort,
    ContactSummary, CorrespondenceStats,
};
use nsh_core::prelude::*;
use std::{collections::HashMap, rc::Rc};

const PAGE: u32 = 80;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Saved,
    Team,
    Favorites,
    Frequent,
    Collected,
    Duplicates,
    Local,
    Account(AccountId),
    Group(ContactId),
}

impl Place {
    fn scope(self, store: Store) -> ContactScope {
        match self {
            Self::Saved => ContactScope::All,
            // Only an explicit selection in the directory can supply a book.
            Self::Team => ContactScope::Ids(Vec::new()),
            Self::Favorites => ContactScope::Ids(store.favorite_contacts()),
            Self::Frequent => ContactScope::Frequent,
            Self::Collected => ContactScope::Collected,
            Self::Duplicates => ContactScope::Duplicates,
            Self::Local => ContactScope::Local,
            Self::Account(id) => ContactScope::Account(id),
            Self::Group(id) => ContactScope::Group(id),
        }
    }

    fn label(self, store: Store, groups: Signal<Vec<ContactGroup>>) -> String {
        let key = match self {
            Self::Saved => "book.saved",
            Self::Team => "contacts.team.find",
            Self::Favorites => "book.favorites",
            Self::Frequent => "book.frequent",
            Self::Collected => "book.collected",
            Self::Duplicates => "book.duplicates.title",
            Self::Local => "book.local",
            Self::Account(id) => {
                return store
                    .accounts()
                    .into_iter()
                    .find(|a| a.id == id)
                    .map(|a| a.label().to_owned())
                    .unwrap_or_default();
            }
            Self::Group(id) => {
                return groups.with(|gs| {
                    gs.iter()
                        .find(|g| g.id == id)
                        .map(|g| g.name.clone())
                        .unwrap_or_default()
                });
            }
        };
        tr(key)()
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Book {
    pub(super) open: Signal<bool>,
    pub(super) selected: Signal<Option<ContactId>>,
    place: Signal<Place>,
    search: Signal<String>,
    sort: Signal<ContactSort>,
    offset: Signal<u32>,
    pub(super) draft: Signal<Option<EditContact>>,
    groups: Signal<Vec<ContactGroup>>,
    team_open: Signal<bool>,
    team: Signal<Option<teams::Filter>>,
    /// An exact address and the contact whose book defines its scope.
    duplicate_focus: Signal<Option<(ContactId, String)>>,
    duplicate_addresses: Signal<HashMap<ContactId, Vec<String>>>,
}

pub(crate) fn provide_book() -> Book {
    use_context::<Book>().unwrap_or_else(|| {
        let book = Book {
            open: signal(false),
            selected: signal(None),
            place: signal(Place::Saved),
            search: signal(String::new()),
            sort: signal(ContactSort::Name),
            offset: signal(0),
            draft: signal(None),
            groups: signal(Vec::new()),
            team_open: signal(false),
            team: signal(None),
            duplicate_focus: signal(None),
            duplicate_addresses: signal(HashMap::new()),
        };
        provide_context(book);
        book
    })
}

impl Book {
    /// Whether the contact editor overlay is open (tracked).
    pub(crate) fn editing(self) -> bool {
        self.draft.get().is_some()
    }

    pub(super) fn close(self) {
        batch(|| {
            self.team_open.set(false);
            self.selected.set(None);
            self.open.set(false);
        });
    }
    fn navigate(self, place: Place) {
        if place == Place::Team {
            self.team_open.set(true);
        } else {
            self.choose(place);
        }
    }

    fn choose(self, place: Place) {
        batch(|| {
            self.place.set(place);
            if place != Place::Team {
                self.team.set(None);
            }
            self.duplicate_focus.set(None);
            self.search.set(String::new());
            self.sort.set(match place {
                Place::Frequent => ContactSort::Frequency,
                Place::Collected => ContactSort::Recent,
                _ => ContactSort::Name,
            });
            self.offset.set(0);
            self.selected.set(None);
        });
    }

    fn scope(self, store: Store) -> ContactScope {
        let place = self.place.get();
        if place == Place::Team
            && let Some(scope) = self
                .team
                .with(|team| team.as_ref().map(teams::Filter::scope))
        {
            return scope;
        }
        if place == Place::Duplicates
            && let Some((contact, address)) = self.duplicate_focus.get()
        {
            return ContactScope::SharedAddress { contact, address };
        }
        place.scope(store)
    }
    pub(crate) fn create(self) {
        if self.draft.with_untracked(Option::is_some) {
            return;
        }
        let (account, group) = match self.place.get_untracked() {
            Place::Account(id) => (Some(id), None),
            Place::Group(id) => {
                let account = self.groups.with_untracked(|groups| {
                    let group = groups.iter().find(|group| group.id == id)?;
                    group.source.as_ref().map(|source| source.account)
                });
                (account, Some(id))
            }
            _ => (None, None),
        };
        self.draft.set(Some(EditContact {
            account,
            group,
            in_book: true,
            ..EditContact::default()
        }));
    }

    /// After a card is saved to the book of `account` (and to `group`),
    /// leaves a place that does not list it for that book.
    fn reveal(self, account: Option<AccountId>, group: Option<ContactId>) {
        let listed = match self.place.get_untracked() {
            Place::Saved => true,
            Place::Local => account.is_none(),
            Place::Account(id) => account == Some(id),
            Place::Group(id) => group == Some(id),
            Place::Team
            | Place::Favorites
            | Place::Frequent
            | Place::Collected
            | Place::Duplicates => false,
        };
        if !listed {
            self.choose(account.map_or(Place::Local, Place::Account));
        }
    }
}

pub(super) fn mobile_button() -> impl IntoElement {
    let nav = ensure_nav();
    ui::icon_label_button(Variant::Ghost, Icon::Contacts, tr("contacts.title"))
        .justify_start()
        .on_press(move || open_contacts(nav, |_| {}))
}

/// Shows the contacts: their tab on the desktops, their page over the mail
/// elsewhere, in front of any other page there. `then` runs once they show;
/// neither happens if the person keeps unsaved settings.
pub(crate) fn open_contacts(nav: Nav, then: impl FnOnce(Book) + 'static) {
    let book = provide_book();
    nav.leave_settings_page(move || {
        batch(|| {
            nav.open_over_page();
            if is_desktop() {
                nav.activate(Tab::Contacts);
            } else {
                nav.close_settings_page();
                nav.close_extension_page();
                nav.close_attachment_page();
                nav.close_calendar_page();
                book.open.set(true);
            }
            then(book);
        });
    });
}

/// The contacts over a tablet's whole window: the directory beside the
/// card chosen in it. The directory's own toolbar follows its scope; the
/// card needs no second one.
pub(super) fn wide_contacts(book: Book) -> impl IntoElement {
    ui::list_beside_detail(contacts_surface(), detail::body(book, book.draft))
}

/// Owned by the shell, not by the replaceable list, detail or workbench tab.
pub(crate) fn contact_editor_overlay() -> impl IntoElement {
    let book = provide_book();
    editor(book.draft, move |account, group| {
        book.reveal(account, group)
    })
}

pub(super) fn mobile_detail(book: Book) -> impl IntoElement {
    let store = use_store();
    let scope = signal(untracked(|| book.scope(store)));
    effect(move || {
        let next = book.scope(store);
        if !scope.with_untracked(|current| *current == next) {
            scope.set(next);
        }
    });
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(view().flex_row().justify_end().px_3().child(tools::tools(
            book.groups.read_only(),
            book.selected.read_only(),
            scope.read_only(),
        )))
        .child(detail::body(book, book.draft))
}

pub(crate) fn contacts_surface() -> impl IntoElement {
    ensure_extensions().render_surface(SurfaceId::CONTACTS, contacts_view)
}

fn contacts_view() -> impl IntoElement {
    let store = use_store();
    let book = provide_book();
    let groups = resource(
        move || matches!(store.load(), Load::Ready).then(|| store.contacts_revision()),
        move |_, _| async move { store.contact_groups().await },
    );
    effect(move || {
        if let Some(list) = groups.get() {
            if let Place::Group(id) = book.place.get_untracked()
                && !list.iter().any(|g| g.id == id)
            {
                book.choose(Place::Saved);
            }
            book.groups.set(list);
        }
    });
    effect(move || {
        if let Place::Account(id) = book.place.get()
            && !store.accounts().iter().any(|a| a.id == id)
        {
            book.choose(Place::Saved);
        }
    });
    let scope = signal(untracked(|| book.scope(store)));
    effect(move || {
        let next = book.scope(store);
        if !scope.with_untracked(|s| *s == next) {
            scope.set(next);
        }
    });
    let list = move || directory(store, book, scope.read_only(), groups);
    let columns = if is_desktop() {
        let nav = ensure_nav();
        ui::desktop_columns(
            ColumnLayout::current(),
            move || nav.sidebar_open(),
            move || sidebar(store, book),
            list,
            move || {
                ui::pane(PaneSurface::Reader, tr("book.detail"))
                    .untitled()
                    .content(detail::body(book, book.draft))
            },
        )
    } else if book.open.get_untracked() {
        list()
    } else {
        // The standalone module has no Mail/Welcome stack to push onto.
        ui::pane(PaneSurface::Mailbox, tr("contacts.title"))
            .untitled()
            .over(when(
                move || book.selected.get().is_some(),
                move || {
                    ui::page(tr("book.detail"))
                        .back(move || book.selected.set(None))
                        .fill(mobile_detail(book))
                        .on_dismiss(move || book.selected.set(None))
                },
            ))
            .content(list())
    };
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(columns)
        .child(when(book.team_open, move || teams::picker(book, store)))
}

const VIEWS: [(Place, Icon); 6] = [
    (Place::Saved, Icon::Contacts),
    (Place::Team, Icon::Users),
    (Place::Favorites, Icon::Star),
    (Place::Frequent, Icon::Clock),
    (Place::Collected, Icon::Send),
    (Place::Duplicates, Icon::Copy),
];

fn sidebar(store: Store, book: Book) -> AnyElement {
    let item = move |place: Place, glyph| {
        ui::sidebar_row(
            glyph,
            move || place.label(store, book.groups),
            move || book.place.get() == place,
        )
        .on_press(move || book.navigate(place))
    };
    ui::pane(PaneSurface::Sidebar, tr("contacts.title")).content(scroll().flex_1().child(
        ui::sidebar_places(move |places| {
            places
                .pb_3()
                .gap_0p5()
                .child(ui::sidebar_heading(tr("contacts.title"), None))
                .children(VIEWS.into_iter().map(|(place, icon)| item(place, icon)))
                .child(ui::sidebar_heading(tr("book.sources"), None))
                .child(item(Place::Local, Icon::Account))
                .child(each(
                    move || store.accounts(),
                    |a: &fluxmail_proto::Account| a.id,
                    move |a, _| {
                        let id = a.with_untracked(|a| a.id);
                        ui::sidebar_row_with_leading(
                            ui::provider_badge(move || a.with(|a| a.address.to_string()), px(16.0)),
                            move || a.with(|a| a.label().to_owned()),
                            move || book.place.get() == Place::Account(id),
                        )
                        .on_press(move || book.choose(Place::Account(id)))
                    },
                ))
                .child(when(
                    move || !book.groups.with(Vec::is_empty),
                    move || ui::sidebar_heading(tr("book.groups"), None),
                ))
                .child(each(
                    move || book.groups.get(),
                    |g: &ContactGroup| g.id,
                    move |g, _| item(Place::Group(g.with_untracked(|g| g.id)), Icon::Folder),
                ))
        }),
    ))
}

fn place_menu(store: Store, book: Book) -> impl IntoElement {
    let directory = stored(false);
    let item = move |p: Place| {
        ui::check_menu_item(
            move || p.label(store, book.groups),
            move || book.place.get() == p,
            move || {
                if p == Place::Team {
                    directory.replace(true);
                } else {
                    book.choose(p);
                }
            },
        )
    };
    ui::menu(
        ui::menu_button(
            ui::ButtonSize::Md,
            move || book.place.get().label(store, book.groups),
            tr("book.sources"),
        ),
        false,
    )
    .on_close(move || {
        if directory.replace(false) {
            book.navigate(Place::Team);
        }
    })
    .children(VIEWS.into_iter().map(|(p, _)| item(p)))
    .child(ui::menu_separator())
    .child(item(Place::Local))
    .child(each(
        move || store.accounts(),
        |a: &fluxmail_proto::Account| a.id,
        move |a, _| item(Place::Account(a.with_untracked(|a| a.id))),
    ))
    .child(each(
        move || book.groups.get(),
        |g: &ContactGroup| g.id,
        move |g, _| item(Place::Group(g.with_untracked(|g| g.id))),
    ))
}

fn history_settings(store: Store) -> impl IntoElement {
    let enabled = resource(
        move || Some(store.contacts_revision()),
        move |_, _| async move { store.remember_history().await },
    );
    view()
        .px_4()
        .py_2()
        .gap_2()
        .child(dynamic(move || {
            if enabled.error().is_some() {
                return ui::retry_state("contacts.load_failed", move || enabled.refetch())
                    .into_element();
            }
            let Some(current) = enabled.get() else {
                return view().into_element();
            };
            ui::switch_row(
                "book.history",
                Some("book.history_policy"),
                move || current,
                move |value| {
                    store.run_operation(async move {
                        if let Err(error) = store.set_remember_history(value).await {
                            store.report("book.history", error);
                        }
                    });
                },
            )
            .into_element()
        }))
        .child(when(
            move || store.has_hidden_suggestions(),
            move || {
                ui::button(Variant::Ghost, tr("book.restore"))
                    .on_press(move || store.restore_suggestions())
            },
        ))
}

fn sort_menu(book: Book) -> impl IntoElement {
    let item = move |key, sort: ContactSort| {
        ui::check_menu_item(
            tr(key),
            move || book.sort.get() == sort,
            move || {
                batch(|| {
                    book.offset.set(0);
                    book.sort.set(sort);
                })
            },
        )
    };
    ui::trailing_menu(ui::menu_trigger(
        ButtonSize::Sm,
        Icon::ListOrdered,
        tr("book.sort"),
    ))
    .child(
        view().px_2().pt_1().pb_0p5().child(
            text(tr("book.sort_heading"))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || nsh_base::theme().muted_foreground),
        ),
    )
    .child(item("book.name", ContactSort::Name))
    .child(item("book.recent", ContactSort::Recent))
    .child(item("book.frequency", ContactSort::Frequency))
}

#[derive(Clone)]
struct Results {
    request: ContactPageRequest,
    page: ContactPage,
}

/// Whether two scopes are one place of the sidebar. Only the favorites are
/// asked for by their ids, which change with every star.
fn same_place(a: &ContactScope, b: &ContactScope) -> bool {
    a == b || matches!((a, b), (ContactScope::Ids(_), ContactScope::Ids(_)))
}

fn directory(
    store: Store,
    book: Book,
    scope: ReadSignal<ContactScope>,
    groups: Resource<Vec<ContactGroup>, Message>,
) -> AnyElement {
    let prefs = use_preferences();
    let request = computed(move || ContactPageRequest {
        scope: scope.get(),
        search: book.search.with(|s| s.trim().to_owned()),
        sort: book.sort.get(),
        offset: book.offset.get(),
        limit: PAGE,
    });
    let asked = stored(request.with_untracked(|request| request.search.clone()));
    let list = resource(
        move || {
            matches!(store.load(), Load::Ready).then(|| (request.get(), store.contacts_revision()))
        },
        move |(request, _), _| {
            let typing = asked.with(|asked| {
                let typing = !request.search.is_empty() && *asked != request.search;
                asked.clone_from(&request.search);
                typing
            });
            async move {
                if typing {
                    timer(ui::TYPING_PAUSE).await;
                }
                let page = store.contact_page(request.clone()).await?;
                Ok::<_, Message>(Rc::new(Results { request, page }))
            }
        },
    );
    // The list keeps the last answer for its place, dimmed, until the one for
    // the current search, order and page is here.
    let results = move || {
        list.get()
            .filter(|r| request.with(|q| same_place(&q.scope, &r.request.scope)))
    };
    let fresh = move || results().filter(|r| request.with(|q| *q == r.request));
    let stale = computed(move || results().is_some() && fresh().is_none());
    // A contact's `uses` ranks it (writes and arrivals since collection),
    // it is no message count: the rows show the mail kept on this device.
    let people = computed(move || {
        results()
            .filter(|r| {
                r.page.duplicate_addresses.is_empty()
                    && !matches!(r.request.scope, ContactScope::Team { .. })
            })
            .map(|r| {
                r.page
                    .items
                    .iter()
                    .map(|row| {
                        let addresses: Vec<String> =
                            row.emails.iter().map(|e| e.address.clone()).collect();
                        (row.id, addresses)
                    })
                    .collect::<Vec<_>>()
            })
    });
    let mail = shown_revision(move || store.mail_revision());
    let activity = resource(
        move || people.get().map(|people| (people, mail.get())),
        move |(people, _), _| async move {
            let (ids, addresses): (Vec<ContactId>, Vec<Vec<String>>) = people.into_iter().unzip();
            let stats = store.correspondence_stats(addresses).await?;
            Ok::<_, Message>(Rc::new(
                ids.into_iter().zip(stats).collect::<HashMap<_, _>>(),
            ))
        },
    );
    let selection = select::Selection::new(book.selected, stale);
    let commands = select::Commands::new(store, ensure_nav(), book, selection);
    let pointer = is_desktop().then(|| ui::PointerSelection::new(selection));
    let last = stored(book.search.get_untracked());
    effect(move || {
        let input = book.search.get();
        if last.with(|old| *old != input) {
            last.replace(input);
            book.offset.set(0);
            book.selected.set(None);
            selection.clear();
        }
    });
    let shown_scope = stored(scope.get_untracked());
    effect(move || {
        let current = scope.get();
        if shown_scope.with(|old| *old != current) {
            shown_scope.replace(current);
            selection.clear();
        }
    });
    effect(move || {
        if let Some(result) = results() {
            selection.show(&result.page.items);
        } else {
            selection.show(&[]);
        }
    });
    effect(move || {
        let matches = fresh()
            .filter(|result| !result.page.duplicate_addresses.is_empty() && list.error().is_none())
            .map(|result| {
                result
                    .page
                    .items
                    .iter()
                    .map(|row| row.id)
                    .zip(result.page.duplicate_addresses.iter().cloned())
                    .collect::<HashMap<_, _>>()
            })
            .unwrap_or_default();
        if book
            .duplicate_addresses
            .with_untracked(|previous| *previous != matches)
        {
            book.duplicate_addresses.set(matches);
        }
    });
    effect(move || {
        let Some(result) = fresh() else { return };
        if result.page.items.is_empty() && result.request.offset > 0 {
            book.offset
                .set(result.page.total.saturating_sub(1) / PAGE * PAGE);
            return;
        }
        if is_desktop() && book.selected.with_untracked(Option::is_none) {
            book.selected.set(result.page.items.first().map(|c| c.id));
        }
    });
    // An open card outlives its row: a star, a new name or a group can take
    // the row off this page. Only a contact that is gone gives way, to the
    // row now in its place.
    let position = stored(0_usize);
    effect(move || {
        let Some(id) = book.selected.get() else {
            return;
        };
        let row = fresh().and_then(|r| r.page.items.iter().position(|row| row.id == id));
        if let Some(row) = row {
            position.replace(row);
        }
    });
    let gone = resource(
        move || {
            let result = fresh()?;
            let id = book.selected.get()?;
            let listed = result.page.items.iter().any(|row| row.id == id);
            (!listed).then(|| {
                (
                    id,
                    store.contacts_revision(),
                    matches!(result.request.scope, ContactScope::Team { .. }),
                )
            })
        },
        move |(id, _, team), _| async move {
            if team {
                return Ok(Some(id));
            }
            match store.contact(id).await {
                Ok(_) => Ok(None),
                Err(Message::NotFound) => Ok(Some(id)),
                Err(error) => Err(error),
            }
        },
    );
    effect(move || {
        let Some(id) = gone.get().flatten() else {
            return;
        };
        if book.selected.get_untracked() != Some(id) {
            return;
        }
        let next = untracked(fresh).filter(|_| is_desktop()).and_then(|r| {
            let last = r.page.items.len().checked_sub(1)?;
            r.page.items.get(position.get().min(last)).map(|c| c.id)
        });
        book.selected.set(next);
    });
    let search_handle = element_ref();
    let list_handle = element_ref();
    // Another search, order or page starts at its top.
    let shown_request = stored(None::<ContactPageRequest>);
    effect(move || {
        let Some(result) = fresh() else { return };
        let now = &result.request;
        let turned = shown_request
            .replace(Some(now.clone()))
            .is_some_and(|before| {
                before.search != now.search
                    || before.sort != now.sort
                    || before.offset != now.offset
                    || !same_place(&before.scope, &now.scope)
            });
        if turned && !result.page.items.is_empty() {
            list_handle.scroll_to_index(0, nsh_core::geometry::percentage(0.0), px(0.0), false);
        }
    });
    let focus_target = signal(None::<ContactId>);
    let list_focused = signal(false);
    let search_focused = signal(false);
    if is_desktop() {
        list_handle.on_focus_in(move || list_focused.set(true));
        list_handle.on_focus_out(move || list_focused.set(false));
        search_handle.on_focus_in(move || search_focused.set(true));
        search_handle.on_focus_out(move || search_focused.set(false));
        // A tab in the back keeps living: the key is the shown one's.
        let nav = ensure_nav();
        effect(move || {
            // Focusing the search takes the keyboard from a dialog over it.
            if nav.active() == Tab::Contacts
                && !book.team_open.get()
                && store.notifications().open_dialogs() == 0
            {
                on_key("mod+f", move |_| search_handle.focus());
            }
        });
        let step = move |delta: isize| {
            let Some(r) = untracked(fresh) else { return };
            let position = r
                .page
                .items
                .iter()
                .position(|c| Some(c.id) == book.selected.get_untracked())
                .map_or(0, |i| i.saturating_add_signed(delta));
            if let Some(row) = r.page.items.get(position) {
                book.selected.set(Some(row.id));
                focus_target.set(Some(row.id));
                if let Ok(index) = u32::try_from(position) {
                    list_handle.scroll_to_index(
                        index,
                        nsh_core::geometry::percentage(0.5),
                        px(0.0),
                        false,
                    );
                }
            }
        };
        let shown = surface_shown();
        effect(move || {
            if !shown() || book.team_open.get() || book.draft.with(Option::is_some) {
                return;
            }
            if list_focused.get() || search_focused.get() {
                let options = KeyOptions {
                    when: nsh_core::keymap::When::Always,
                    repeat: true,
                    for_focus: true,
                    ..Default::default()
                };
                on_key_with("down", options, move |_| step(1));
                on_key_with("up", options, move |_| step(-1));
            }
            // In a selection the bar's own keys delete what is chosen. A
            // dialog can be up while the row under it keeps the focus.
            if list_focused.get()
                && !selection.active.get()
                && store.notifications().open_dialogs() == 0
            {
                let options = KeyOptions {
                    when: nsh_core::keymap::When::NotEditing,
                    for_focus: true,
                    ..Default::default()
                };
                for key in ["delete", "backspace"] {
                    on_key_with(key, options, move |_| {
                        if !nav.modal_owns_keyboard()
                            && let Some(id) = book.selected.get_untracked()
                        {
                            commands.delete_one(id);
                        }
                    });
                }
            }
        });
    }
    let search = ui::search_with_ref(
        "contacts.search",
        book.search,
        move || !book.search.with(String::is_empty),
        move || {
            if let Some(page) = untracked(fresh)
                && let Some(row) = page.page.items.first()
            {
                book.selected.set(Some(row.id));
            }
        },
        move || book.search.set(String::new()),
        search_handle,
    );
    let ext = ensure_extensions();
    let actions = view()
        .flex_row()
        .items_center()
        .gap_1()
        .child(ext.render_slot(SlotId::ContactsHeader))
        .child(select::select_button(selection))
        .child(sort_menu(book))
        .child(tools::tools(
            book.groups.read_only(),
            book.selected.read_only(),
            scope,
        ))
        .child(ui::header_button(Icon::Plus, "book.new", || false).on_press(move || book.create()));
    let rows = nsh_core::element::list(
        move || results().map_or(0, |r| r.page.items.len()),
        move |at| {
            let row =
                computed(move || results().and_then(|r| r.page.items.get(at.index()).cloned()));
            let id = move || row.with(|r| r.as_ref().map(|c| c.id));
            let title = move || row.with(|row| row.as_ref().map(display_name).unwrap_or_default());
            let secondary = move || {
                if let Some(addresses) = results().and_then(|r| {
                    r.page
                        .duplicate_addresses
                        .get(at.index())
                        .map(|values| values.join(" · "))
                }) {
                    return addresses;
                }
                row.with(|row| {
                    row.as_ref()
                        .map(|row| secondary_line(store, row, &book.search.get()))
                        .unwrap_or_default()
                })
            };
            let meta = move || {
                if book.place.get() == Place::Team {
                    return row
                        .with(|row| row.as_ref().map(teams::affiliation).unwrap_or_default());
                }
                if book.place.get() == Place::Duplicates {
                    return row.with(|row| {
                        row.as_ref()
                            .map(|row| duplicates::source(store, row))
                            .unwrap_or_default()
                    });
                }
                id().and_then(|id| activity.with(|stats| stats?.get(&id).copied()))
                    .map(meta_line)
                    .unwrap_or_default()
            };
            let picture = computed(move || {
                row.with(|row| {
                    let row = row.as_ref()?;
                    let address = primary_email(store, row)?;
                    store.avatar(address, true, prefs.site_icons())
                })
            });
            let picture = move || picture.get();
            let handle = element_ref();
            let checked = move || {
                id().is_some_and(|id| {
                    if let Some(preview) = pointer.and_then(|p| p.preview(id)) {
                        preview
                    } else if selection.active.get() {
                        selection.contains(id)
                    } else {
                        Some(id) == book.selected.get()
                    }
                })
            };
            let toggle = move || {
                if let Some(id) = untracked(id) {
                    match pointer {
                        Some(pointer) => {
                            pointer.click(id, true);
                        }
                        None => ui::ClickRows::toggle(selection, id),
                    }
                }
            };
            if is_desktop() {
                handle.on_focus_in(move || {
                    if selection.active.get_untracked() {
                        return;
                    }
                    if let Some(id) = untracked(id) {
                        book.selected.set(Some(id));
                    }
                });
                effect(move || {
                    if let Some(target) = focus_target.get()
                        && id() == Some(target)
                    {
                        handle.focus();
                        focus_target.set(None);
                    }
                });
            }
            let letter = computed(move || {
                let index = at.index();
                results().and_then(|r| {
                    let current = *r.page.initials.get(index)?;
                    let previous = index
                        .checked_sub(1)
                        .and_then(|index| r.page.initials.get(index));
                    (previous != Some(&current)).then(|| current.to_string())
                })
            });
            let line = ui::row_selection(
                ui::contacts::row(title, secondary, meta, picture, checked, move || {
                    id().is_some_and(|id| store.favorite(id))
                })
                .accessibility_hint(move || {
                    matches!(book.place.get(), Place::Duplicates | Place::Team)
                        .then(|| SharedString::from(meta()))
                })
                .flex_1()
                .min_w(px(0.0))
                .element_ref(&handle)
                .on_press(move || {
                    let Some(current) = untracked(id) else { return };
                    if stale.get_untracked() {
                        return;
                    }
                    match pointer {
                        Some(pointer) if pointer.click(current, false) => return,
                        None if selection.active.get_untracked() => {
                            ui::ClickRows::toggle(selection, current);
                            return;
                        }
                        _ => {}
                    }
                    if !is_desktop() {
                        search_handle.blur();
                    }
                    book.selected.set(Some(current));
                }),
                move || Some(SharedString::from(title())),
                selection.active,
                checked,
                selection.busy,
                toggle,
            );
            let line = if is_desktop() {
                ui::context_menu(line)
                    .child(commands.row_menu(row))
                    .into_element()
            } else {
                line.into_element()
            };
            let cell = view()
                .px_2()
                .child(when(
                    move || letter.get().is_some(),
                    move || {
                        view()
                            .px_2()
                            .pt_3()
                            .pb_1()
                            .child(ui::contacts::muted(move || {
                                letter.get().unwrap_or_default()
                            }))
                    },
                ))
                .child(view().py_0p5().child(line))
                .child(when(
                    move || {
                        results().is_some_and(|r| at.index().saturating_add(1) < r.page.items.len())
                    },
                    ui::row_divider,
                ));
            match pointer {
                Some(pointer) => pointer.cell(cell, at),
                None => cell,
            }
        },
    )
    .element_ref(&list_handle)
    .keyboard_taps(KeyboardTaps::Handled)
    .keys(move || {
        results()
            .map(|r| r.page.items.iter().map(|c| c.id.get()).collect::<Vec<_>>())
            .unwrap_or_default()
    })
    .estimated_item_size(if is_desktop() { px(76.0) } else { px(96.0) })
    .flex_1();
    let state = dynamic(move || {
        if list.error().is_some() {
            return ui::retry_state("contacts.load_failed", move || list.refetch()).into_element();
        }
        let Some(r) = results() else {
            return ui::loading_state("contacts.loading").into_element();
        };
        if !r.page.items.is_empty() {
            return view().into_element();
        }
        let (title, hint) = if !r.request.search.is_empty() {
            ("book.no_matches", "book.search_hint")
        } else {
            match book.place.get() {
                Place::Saved | Place::Local | Place::Account(_) => {
                    ("contacts.empty", "contacts.empty_hint")
                }
                Place::Collected | Place::Frequent => ("book.history_empty", "book.history_hint"),
                Place::Favorites => ("book.no_favorites", "book.favorite_hint"),
                Place::Duplicates => ("book.duplicates.empty", "book.duplicates.empty_hint"),
                Place::Team => ("book.no_matches", "contacts.team.no_results"),
                Place::Group(_) => ("book.empty_group", "book.group_hint"),
            }
        };
        ui::pane_placeholder(Icon::Contacts, tr(title), tr(hint)).into_element()
    });
    let turn = move |offset: u32| {
        batch(|| {
            book.offset.set(offset);
            book.selected.set(None);
        });
    };
    let pager = when(
        move || results().is_some_and(|r| r.page.total > PAGE),
        move || {
            ui::foot_bar(
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        ui::header_button(Icon::ChevronLeft, "book.previous", || false)
                            .disabled(move || book.offset.get() == 0)
                            .on_press(move || {
                                turn(book.offset.get_untracked().saturating_sub(PAGE));
                            }),
                    )
                    .child(ui::contacts::muted(move || {
                        results()
                            .map(|r| {
                                format!(
                                    "{}–{} / {}",
                                    r.request.offset + 1,
                                    (r.request.offset + PAGE).min(r.page.total),
                                    r.page.total
                                )
                            })
                            .unwrap_or_default()
                    }))
                    .child(
                        ui::header_button(Icon::ChevronRight, "book.next", || false)
                            .disabled(move || {
                                results().is_none_or(|r| {
                                    book.offset.get().saturating_add(PAGE) >= r.page.total
                                })
                            })
                            .on_press(move || {
                                turn(book.offset.get_untracked().saturating_add(PAGE));
                            }),
                    ),
            )
        },
    );
    let rows = match pointer {
        Some(pointer) => pointer.wrap(rows),
        None => view().flex_1().child(rows),
    };
    let total = move || results().map_or(0, |r| r.page.total);
    let every = move || {
        request.with_untracked(|request| ContactPageRequest {
            offset: 0,
            limit: 0,
            ..request.clone()
        })
    };
    let body = view()
        .flex_1()
        .min_h(px(0.0))
        .child(ui::list_tools().child(search))
        .child(select::controls(commands, total, every))
        .child(when(
            move || book.place.get() == Place::Collected,
            move || history_settings(store),
        ))
        .child(when(
            move || book.place.get() == Place::Duplicates,
            move || duplicates::heading(book, total),
        ))
        .child(when(
            move || book.place.get() == Place::Team,
            move || teams::heading(book),
        ))
        .child(when(
            move || groups.error().is_some(),
            move || ui::retry_state("book.group_error", move || groups.refetch()),
        ))
        .child(state)
        .child(ui::attachments::subdued(stale).child(rows).style_when(
            move || results().is_none_or(|r| r.page.items.is_empty()) || list.error().is_some(),
            |s| s.hidden(),
        ))
        .child(pager);
    if is_desktop() {
        let count: Rc<dyn Fn() -> u32> = Rc::new(move || results().map_or(0, |r| r.page.total));
        ui::pane(PaneSurface::Mailbox, move || {
            book.place.get().label(store, book.groups)
        })
        .badge(ui::count_badge(count))
        .actions(actions)
        .content(body)
    } else {
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(
                view()
                    .flex_row()
                    .px_3()
                    .py_2()
                    .items_center()
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(place_menu(store, book)),
                    )
                    .child(actions),
            )
            .child(body)
            .into_element()
    }
}

fn display_name(row: &ContactSummary) -> String {
    if !row.name.is_empty() {
        row.name.clone()
    } else {
        row.emails
            .first()
            .map_or_else(|| row.organization.clone(), |e| e.address.clone())
    }
}

fn primary_email(store: Store, row: &ContactSummary) -> Option<&str> {
    row.emails
        .iter()
        .find(|e| row.emails.len() == 1 || store.primary_address(row.id, &e.address))
        .or_else(|| row.emails.first())
        .map(|e| e.address.as_str())
}

fn meta_line(stats: CorrespondenceStats) -> String {
    let mut parts = Vec::new();
    if stats.messages == 1 {
        parts.push(nsh_core::t!("book.email_count_one"));
    } else if stats.messages > 1 {
        parts.push(nsh_core::t!("book.email_count", count = stats.messages));
    }
    if let Some(last) = stats.last {
        let when = ui::relative_day(last);
        if !when.is_empty() {
            parts.push(when);
        }
    }
    parts.join(" · ")
}

fn secondary_line(store: Store, row: &ContactSummary, search: &str) -> String {
    let needle = search.trim().to_lowercase();
    let email = row
        .emails
        .iter()
        .find(|e| !needle.is_empty() && e.address.to_lowercase().contains(&needle))
        .or_else(|| {
            row.emails
                .iter()
                .find(|e| store.primary_address(row.id, &e.address))
        })
        .or_else(|| row.emails.first());
    match email {
        Some(email) if !row.name.is_empty() || row.emails.first() != Some(email) => {
            email.address.clone()
        }
        _ => row.organization.clone(),
    }
}
