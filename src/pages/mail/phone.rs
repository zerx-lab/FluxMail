//! The mail where one column fits (a phone): the app's places along the
//! screen's foot, the mailboxes in a drawer over the list, and what the
//! person opens (a message, a contact, a settings section) pushed over it
//! all, the way back the platform's own.

use std::rc::Rc;

use fluxmail_proto::{Account, AccountId};
use nsh_base::{ColumnVisibility, nav_page, nav_stack, theme};
use nsh_core::{platform::Os, prelude::*};

use super::{mail_sidebar_surface, unread};
use crate::{
    extensions::{Extensions, ensure_extensions},
    i18n::tr,
    nav::{AddStep, Mailbox, Nav, Tab},
    pages::{
        contacts::{Book, contacts_surface, open_contacts, provide_book},
        mail_list::{MailWorkspace, mail_list_surface},
        mail_reader::mail_reader_surface,
        pinned_bar,
        settings::{MobileOver, compact_page, mobile_attachments, over_stack, settings_home},
    },
    store::{Store, use_preferences},
    ui::{self, Icon, phone},
};

/// The app's places, one of which shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Mail,
    Contacts,
    Attachments,
    Calendar,
    Settings,
}

/// What is pushed over the places.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Pushed {
    Message,
    Page(MobileOver),
}

fn place(nav: Nav, book: Book) -> Place {
    if nav.settings_page_open() {
        Place::Settings
    } else if nav.attachment_page_open() {
        Place::Attachments
    } else if nav.calendar_page_open() {
        Place::Calendar
    } else if book.open.get() {
        Place::Contacts
    } else {
        Place::Mail
    }
}

/// The pages over the places, bottom first. A page belongs to the place it
/// was opened in: one of a place behind another waits there.
fn pushed(nav: Nav, book: Book, place: Place) -> Vec<Pushed> {
    let mut stack = Vec::new();
    if place == Place::Mail && nav.columns() == ColumnVisibility::DetailOnly {
        stack.push(Pushed::Message);
    }
    stack.extend(
        over_stack(nav, book, false)
            .into_iter()
            .filter(|page| match page {
                MobileOver::ContactDetail => place == Place::Contacts,
                MobileOver::SettingsSection
                | MobileOver::FluxMailAccount
                | MobileOver::Extension(_) => true,
                MobileOver::Contacts
                | MobileOver::Attachments
                | MobileOver::Calendar
                | MobileOver::Settings => false,
            })
            .map(Pushed::Page),
    );
    stack
}

/// Turns to `to`; the person can keep unsaved settings and stay.
fn go(nav: Nav, book: Book, to: Place) {
    match to {
        Place::Mail => nav.leave_settings_page(move || {
            batch(|| {
                nav.close_settings_page();
                nav.close_attachment_page();
                nav.close_calendar_page();
                nav.close_extension_page();
                book.close();
            });
        }),
        Place::Contacts => open_contacts(nav, |_| {}),
        Place::Attachments => nav.activate(Tab::Attachments),
        Place::Calendar => nav.activate(Tab::Calendar),
        Place::Settings => nav.open_settings_home(),
    }
}

pub(super) fn shell(store: Store, nav: Nav, ws: MailWorkspace) -> AnyElement {
    phone::provide_phone_shell();
    let extensions = ensure_extensions();
    let book = provide_book();
    let place = computed(move || place(nav, book));
    let pages = computed(move || pushed(nav, book, place.get()));
    // On iOS the bars are the system's, over the content.
    let native = phone::native_bars().then(|| (phone::Bars::provide(), phone::BarSlot::provide()));
    let bars = native.map(|(bars, _)| bars);
    let root = nav_page().header_visible(move || native.is_some() && place.get() == Place::Mail);
    let root = match native {
        Some((_, slot)) => slot.dress(root),
        None => root,
    };
    let root = root.child(
        view()
            .relative()
            .flex_1()
            .min_h(px(0.0))
            .bg(move || theme().background)
            // The list stays under the other places, where it was.
            .child(
                view()
                    .flex_1()
                    .min_h(px(0.0))
                    .style_when(move || place.get() != Place::Mail, |s| s.hidden())
                    .accessibility_elements_hidden(move || place.get() != Place::Mail)
                    .child(mail_list_surface()),
            )
            .child(dynamic(move || {
                let shown = place.get();
                untracked(|| place_screen(nav, extensions, shown))
            }))
            .child(when(
                move || place.get() != Place::Mail || !ws.list.picking(),
                move || places_bar(store, nav, book, place, pages, bars),
            )),
    );
    let stack = nav_stack().flex_1().child(root).child(each(
        move || pages.get(),
        |page: &Pushed| *page,
        move |page, _| match page.get_untracked() {
            Pushed::Message => {
                let page = if native.is_some() {
                    phone::Bars::provide();
                    phone::BarSlot::provide().dress(nav_page())
                } else {
                    nav_page().header_visible(false)
                };
                page.on_dismiss(move || nav.show_message_list()).child(
                    view()
                        .flex_1()
                        .min_h(px(0.0))
                        .bg(move || theme().card)
                        .child(mail_reader_surface()),
                )
            }
            Pushed::Page(page) => {
                // Under the system's own opaque header, with no bar below.
                phone::Bars::provide_none();
                compact_page(page, nav, book, extensions)
            }
        },
    ));
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(stack)
        .child(phone::drawer(
            "mail.mailboxes",
            move || nav.columns() == ColumnVisibility::All,
            move || nav.show_message_list(),
            mail_sidebar_surface,
        ))
        .child((os() == Os::Android).then(|| back(nav, book, ws, place, pages)))
        .into_element()
}

/// A place other than the mail, whose list stays mounted beside it.
fn place_screen(nav: Nav, extensions: Extensions, place: Place) -> Option<AnyElement> {
    let (title, content) = match place {
        Place::Mail => return None,
        Place::Contacts => ("contacts.title", contacts_surface().into_element()),
        Place::Attachments => ("attachments.title", mobile_attachments(nav).into_element()),
        Place::Calendar => (
            "calendar.title",
            crate::pages::calendar::calendar_surface().into_element(),
        ),
        Place::Settings => (
            "settings.title",
            ui::reading_column(settings_home(nav, extensions)).into_element(),
        ),
    };
    // The settings scroll under a floating bar; the others end over it.
    let room = phone::foot_room();
    let scrolls = place == Place::Settings;
    Some(
        phone::place_body(
            view()
                .flex_1()
                .min_h(px(0.0))
                .child(phone::place_title(tr(title)))
                .child(
                    view()
                        .flex_1()
                        .min_h(px(0.0))
                        .when(!scrolls, |body| body.pb(room))
                        .child(content),
                ),
        )
        .into_element(),
    )
}

/// The accounts across the drawer's head: whose mail the drawer lists the
/// folders of. Choosing one keeps the drawer open for a folder to be
/// chosen; the list under it already shows the account's inbox.
pub(super) fn accounts(
    store: Store,
    nav: Nav,
    selected: Memo<Option<AccountId>>,
    all_unread: impl Fn() -> u32 + Copy + 'static,
) -> impl IntoElement {
    let all = phone::account_tile(
        ui::icon(Icon::Inbox, ui::IconSize::Bar).text_color(move || theme().secondary_foreground),
        tr("mail.filter.all"),
        tr("mail.all_accounts"),
        move || selected.get().is_none(),
        all_unread,
    )
    .on_press(move || {
        batch(|| {
            nav.select_mailbox(Mailbox::Inbox);
            nav.show_mailboxes();
        });
    });
    let add = phone::account_tile(
        ui::icon(Icon::Plus, ui::IconSize::Bar).text_color(move || theme().muted_foreground),
        tr("phone.add_account"),
        tr("accounts.add"),
        || false,
        || 0,
    )
    .on_press(move || nav.open_add_account(AddStep::Choose));
    phone::account_strip(
        view()
            .flex_row()
            .items_start()
            .gap_1()
            .child(all)
            .child(each(
                move || store.accounts(),
                |account: &Account| account.id,
                move |account, _| {
                    let id = account.with_untracked(|account| account.id);
                    let address = move || account.with(|account| account.address.to_string());
                    phone::account_tile(
                        ui::provider_badge(address, phone::ACCOUNT_MARK),
                        move || {
                            account.with(|account| SharedString::from(account.label().to_owned()))
                        },
                        address,
                        move || selected.get() == Some(id),
                        move || store.inbox_unread(id),
                    )
                    .on_press(move || {
                        batch(|| {
                            nav.select_mail_account(id);
                            nav.show_mailboxes();
                        });
                    })
                },
            ))
            .child(add),
    )
}

/// The places along the screen's foot. Notices keep above them, and above
/// the button that writes mail, while no page covers both.
fn places_bar(
    store: Store,
    nav: Nav,
    book: Book,
    place: Memo<Place>,
    pages: Memo<Vec<Pushed>>,
    bars: Option<phone::Bars>,
) -> AnyElement {
    let prefs = use_preferences();
    // A floating bar's height counts from the screen's edge.
    let height = bars.map_or_else(|| signal(0.0_f32), |bars| bars.bottom);
    let taken = pinned_bar(store);
    effect(move || {
        let writes = if place.get() == Place::Mail {
            phone::COMPOSE_CLEARANCE + ui::GUTTER.0
        } else {
            ui::GUTTER.0 / 2.0
        };
        let system = bars.map_or(0.0, |_| safe_area().bottom.0);
        taken.set(if pages.with(Vec::is_empty) {
            (height.get() - system).max(0.0) + writes
        } else {
            0.0
        });
    });
    let places = vec![
        phone::Place {
            value: Place::Mail,
            glyph: Icon::Mail,
            symbols: ("envelope", "envelope.fill"),
            label: "workbench.mail",
            count: Some(Rc::new(move || unread(store, prefs, Mailbox::Inbox))),
        },
        phone::Place {
            value: Place::Contacts,
            glyph: Icon::Contacts,
            symbols: ("person.2", "person.2.fill"),
            label: "contacts.title",
            count: None,
        },
        phone::Place {
            value: Place::Attachments,
            glyph: Icon::Paperclip,
            symbols: ("paperclip", "paperclip"),
            label: "compose.attachments",
            count: None,
        },
        phone::Place {
            value: Place::Calendar,
            glyph: Icon::Calendar,
            symbols: ("calendar", "calendar"),
            label: "calendar.title",
            count: None,
        },
        phone::Place {
            value: Place::Settings,
            glyph: Icon::Settings,
            symbols: ("gearshape", "gearshape.fill"),
            label: "settings.title",
            count: None,
        },
    ];
    let current = move || place.get();
    let choose = move |to| {
        if place.get_untracked() != to {
            go(nav, book, to);
        }
    };
    match bars {
        Some(bars) => phone::native_tab_bar(bars, height, places, current, choose).into_element(),
        None => phone::bottom_bar(
            height,
            phone::tab_bar("phone.places", places, current, choose),
        )
        .into_element(),
    }
}

/// Android's Back among the places, once no page is over them (a page and
/// the drawer take it themselves): out of picking messages or files, out of
/// a search, then from another place to the mail. From the mail it leaves
/// the app, so nothing listens there.
fn back(
    nav: Nav,
    book: Book,
    ws: MailWorkspace,
    place: Memo<Place>,
    pages: Memo<Vec<Pushed>>,
) -> impl IntoElement {
    let notifications = crate::store::use_store().notifications();
    // The Escape that closes a dialog goes on to Back if one listens again
    // by then: listen from the next turn on.
    let under_dialog = signal(false);
    effect(move || {
        if notifications.open_dialogs() > 0 {
            under_dialog.set(true);
        } else if under_dialog.get_untracked() {
            spawn(async move {
                timer(std::time::Duration::ZERO).await;
                under_dialog.set(false);
            });
        }
    });
    when(
        move || {
            pages.with(Vec::is_empty)
                && (place.get() != Place::Mail || ws.list.picking() || ws.list.searching())
                && nav.columns() != ColumnVisibility::All
                && nav.standalone_page().is_none()
                && !nav.modal_owns_keyboard()
                && notifications.open_dialogs() == 0
                && !under_dialog.get()
                && !book.editing()
        },
        move || {
            on_back_press(move || {
                untracked(|| {
                    if place.get() == Place::Attachments && nav.attachment_selecting.get() {
                        nav.attachment_selecting.set(false);
                    } else if place.get() != Place::Mail {
                        go(nav, book, Place::Mail);
                    } else {
                        ws.list.step_back();
                    }
                });
                true
            });
            view()
        },
    )
}
