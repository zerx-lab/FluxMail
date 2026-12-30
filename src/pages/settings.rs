//! The settings: the accounts and the appearance. A tab of the workbench on
//! the desktops, sections down its sidebar as an editor's settings are; on
//! phones one of the app's places, on tablets and over the welcome a page,
//! listing the sections, each opening its own page over that list.

use nsh_core::prelude::*;

mod about;
#[cfg(test)]
pub(crate) use about::about_settings_surface;
mod cloud;
pub(crate) use cloud::cloud_settings_surface;
mod data;
mod network;
mod rules;
mod security;
mod triage;

pub(crate) use data::{export_dialog, export_item, provide_export_dialog};
pub(super) use data::{folder_label, folder_transfer};
pub(crate) use network::certificate_review;

use super::{
    accounts::accounts_settings_surface, appearance::appearance_settings_surface,
    general::general_settings_surface, notifications::notifications_settings_surface,
    translation::translation_settings_surface,
};
use crate::{
    extensions::{ExtensionId, Extensions, SurfaceId, ensure_extensions},
    i18n::tr,
    nav::{Nav, SettingsSection, ensure_nav},
    store::{ColumnLayout, provide_surface_shown},
    ui::{self, Icon, TabItem, TabsVariant, UiLabel, tab_item},
};

/// All built-in sections listed here, then the dynamically registered
/// ones (tracked): each with its icon and its name.
fn section_entries(extensions: Extensions) -> Vec<(SettingsSection, Icon, UiLabel)> {
    let mut list: Vec<(SettingsSection, Icon, UiLabel)> = SettingsSection::ALL
        .into_iter()
        .filter(|section| section.is_available() && section.listed() == *section)
        .map(|section| {
            let glyph = match section {
                SettingsSection::Accounts | SettingsSection::Cloud => Icon::Account,
                SettingsSection::General => Icon::Settings,
                SettingsSection::Rules => Icon::ListOrdered,
                SettingsSection::Appearance | SettingsSection::Extension(_) => Icon::Palette,
                SettingsSection::Notifications => Icon::Bell,
                SettingsSection::Translation => Icon::Languages,
                SettingsSection::Triage => Icon::Filter,
                SettingsSection::Security => Icon::ShieldCheck,
                SettingsSection::Network => Icon::Globe,
                SettingsSection::Data => Icon::Database,
                SettingsSection::About => Icon::Info,
            };
            let key = section.builtin_label().unwrap_or("settings.accounts");
            (section, glyph, UiLabel::Key(key))
        })
        .collect();
    for ext in extensions.settings_sections() {
        list.push((SettingsSection::Extension(ext.id), ext.icon, ext.label));
    }
    list.sort_by_key(|(section, ..)| settings_group(*section));
    list
}

/// The sections as the desktop tab's sidebar lists them.
fn sections(extensions: Extensions) -> Vec<TabItem<SettingsSection>> {
    let mut before = None;
    section_entries(extensions)
        .into_iter()
        .map(|(section, glyph, label)| {
            let group = settings_group(section);
            let apart = before
                .replace(group)
                .is_some_and(|before: usize| before != group);
            tab_item(section, glyph, label).apart(apart)
        })
        .collect()
}

/// A section's name: its page's title off the desktops.
fn section_label(extensions: Extensions, section: SettingsSection) -> String {
    match section {
        SettingsSection::Extension(id) => extensions.settings_section(id).map_or_else(
            || id.as_str().to_string(),
            |s| s.label.resolve().to_string(),
        ),
        builtin => nsh_core::t!(builtin.builtin_label().unwrap_or("settings.accounts")),
    }
}

/// Standalone hot-swappable settings tab surface (desktops).
pub(crate) fn settings_tab_surface() -> impl IntoElement {
    ensure_extensions().render_surface(SurfaceId::SETTINGS, settings_tab_view)
}

/// The settings' tab (desktops): the sections down its sidebar, the one
/// shown beside them, titled with its name.
fn settings_tab_view() -> impl IntoElement {
    let nav = ensure_nav();
    let extensions = ensure_extensions();
    ui::nav_columns(
        ColumnLayout::current(),
        move || nav.sidebar_open(),
        move || {
            view()
                .px_3()
                .pt_3()
                .pb_2()
                .child(ui::tab_list(
                    TabsVariant::Sidebar,
                    "settings.title",
                    move || sections(extensions),
                    move || nav.settings_section().listed(),
                    move |section| nav.select_settings_section(section),
                ))
                .into_element()
        },
        section_body(nav, extensions, true),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum MobileOver {
    Settings,
    SettingsSection,
    /// The FluxMail account, over the accounts' section.
    FluxMailAccount,
    Contacts,
    ContactDetail,
    Attachments,
    Calendar,
    Extension(ExtensionId),
}

/// Where the pages over the mail (or the welcome) show off the desktops:
/// in the phone's shell or pushed onto the welcome's own stack, or in a plain
/// overlay over the whole window where a tablet has the room. The place
/// follows the window's size class while a page is open.
#[derive(Clone, Copy)]
pub(crate) struct OverPages {
    wide: Memo<Option<bool>>,
}

impl OverPages {
    /// Whether the regular-width overlay covers the mail now (tracked):
    /// only then is the mail under it hidden.
    pub(crate) fn covering(self) -> bool {
        self.wide.get() == Some(true)
    }

    /// Whether any page over the mail (or the welcome) shows (tracked),
    /// pushed onto a compact stack or in the regular-width overlay.
    pub(crate) fn open(self) -> bool {
        self.wide.get().is_some()
    }
}

/// The ambient [`OverPages`], provided at the root of the app (or of a
/// standalone module) on first use.
pub(crate) fn provide_over_pages() -> OverPages {
    if let Some(existing) = use_context::<OverPages>() {
        return existing;
    }
    let nav = ensure_nav();
    let book = super::contacts::provide_book();
    let extensions = ensure_extensions();
    let open = move || {
        book.open.get()
            || nav.attachment_page_open()
            || nav.calendar_page_open()
            || nav.settings_page_open()
            || nav.extension_page().is_some()
    };
    let over = OverPages {
        wide: computed(move || open().then(ui::is_regular_mobile)),
    };
    provide_context(over);
    // Narrowing to compact moves the open pages into the phone's shell: no
    // message or drawer may cover them there.
    let compact = stored(untracked(ui::is_compact));
    effect(move || {
        let now_compact = ui::is_compact();
        let was_compact = compact.replace(now_compact);
        if now_compact && !was_compact && open() {
            nav.show_message_list();
        }
    });
    // A workspace whose extension goes away takes its page with it, as its
    // tab closes on the desktops.
    effect(move || {
        if let Some(id) = nav.extension_page()
            && extensions.workspace(id).is_none()
        {
            nav.close_extension_page();
        }
    });
    // A composer held under a page resumes once every page has closed.
    effect(move || {
        if !open() {
            nav.release_composer();
        }
    });
    // Asking for mail (a notification, a command, an extension) closes the
    // pages that were over it when it was asked for.
    let seen = stored(untracked(|| nav.mail_requests()));
    let was_open = stored(untracked(|| over.open()));
    effect(move || {
        let requests = nav.mail_requests();
        let pages = over.open();
        if requests != seen.get() {
            seen.replace(requests);
            if was_open.get() {
                batch(|| {
                    book.close();
                    nav.close_settings_page();
                    nav.close_attachment_page();
                    nav.close_calendar_page();
                    nav.close_extension_page();
                });
            }
        }
        was_open.replace(pages);
    });
    over
}

/// The pages over the mail, bottom first. Where they cover the whole window
/// a contact's card shows beside the contacts, not over them.
pub(super) fn over_stack(nav: Nav, book: super::contacts::Book, wide: bool) -> Vec<MobileOver> {
    let mut stack = Vec::new();
    if book.open.get() {
        stack.push(MobileOver::Contacts);
        if !wide && book.selected.get().is_some() {
            stack.push(MobileOver::ContactDetail);
        }
    }
    if nav.attachment_page_open() {
        stack.push(MobileOver::Attachments);
    }
    if nav.calendar_page_open() {
        stack.push(MobileOver::Calendar);
    }
    if nav.settings_page_open() {
        stack.push(MobileOver::Settings);
        if nav.settings_section_page_open() {
            stack.push(MobileOver::SettingsSection);
            let section = nav.settings_section();
            if section == SettingsSection::Cloud && section.is_available() {
                stack.push(MobileOver::FluxMailAccount);
            }
        }
    }
    if let Some(ext) = nav.extension_page() {
        stack.push(MobileOver::Extension(ext));
    }
    stack
}

fn attachment_back(nav: Nav) {
    if nav.attachment_selecting.get_untracked() {
        nav.attachment_selecting.set(false);
    } else {
        nav.close_attachment_page();
    }
}

/// Closes the page on top of the others.
pub(super) fn close_over(nav: Nav, book: super::contacts::Book, item: MobileOver) {
    match item {
        MobileOver::Contacts => book.close(),
        MobileOver::ContactDetail => book.selected.set(None),
        MobileOver::Attachments => attachment_back(nav),
        MobileOver::Calendar => nav.close_calendar_page(),
        MobileOver::Settings => nav.close_settings_page(),
        MobileOver::SettingsSection => nav.close_settings_section_page(),
        MobileOver::FluxMailAccount => nav.select_settings_section(SettingsSection::Accounts),
        MobileOver::Extension(_) => nav.close_extension_page(),
    }
}

/// Which group a section is listed in, a card of [`settings_home`] or a run
/// of the desktop's sidebar: how mail comes in and is sorted, how the app
/// looks and speaks, what protects and keeps the mail, what extensions add,
/// and the app itself.
fn settings_group(section: SettingsSection) -> usize {
    match section {
        SettingsSection::Accounts
        | SettingsSection::Cloud
        | SettingsSection::Rules
        | SettingsSection::Triage => 0,
        SettingsSection::General
        | SettingsSection::Appearance
        | SettingsSection::Notifications
        | SettingsSection::Translation => 1,
        SettingsSection::Security | SettingsSection::Network | SettingsSection::Data => 2,
        SettingsSection::Extension(_) => 3,
        SettingsSection::About => 4,
    }
}

/// The settings' page off the desktops: a row per section, each opening
/// the section's own page, related ones on one card.
pub(super) fn settings_home(nav: Nav, extensions: Extensions) -> impl IntoElement {
    dynamic(move || {
        let mut cards: Vec<(usize, Vec<AnyElement>)> = Vec::new();
        for (section, glyph, label) in section_entries(extensions) {
            let card = settings_group(section);
            let row = ui::nav_row(glyph, move || label.resolve())
                .on_press(move || nav.open_settings(section))
                .into_element();
            match cards.last_mut() {
                Some((last, rows)) if *last == card => {
                    rows.push(ui::row_divider().into_element());
                    rows.push(row);
                }
                _ => cards.push((card, vec![row])),
            }
        }
        view().gap_4().children(
            cards
                .into_iter()
                .map(|(_, rows)| ui::group(view().children(rows))),
        )
    })
}

/// A section's page title off the desktops (tracked).
fn section_title(nav: Nav, extensions: Extensions) -> impl Fn() -> String + Copy {
    move || section_label(extensions, nav.settings_section().listed())
}

/// A workspace's page title: its label, or its id once it is gone.
fn workspace_title(extensions: Extensions, id: ExtensionId) -> impl Fn() -> String + Copy {
    move || {
        extensions.workspace(id).map_or_else(
            || id.as_str().to_string(),
            |w| w.label.resolve().to_string(),
        )
    }
}

fn workspace_content(extensions: Extensions, id: ExtensionId) -> AnyElement {
    dynamic(move || {
        extensions
            .render_workspace(id)
            .unwrap_or_else(|| view().into_element())
    })
    .into_element()
}

pub(super) fn mobile_attachments(nav: Nav) -> impl IntoElement {
    provide_surface_shown(move || {
        nav.attachment_page_open()
            && !nav.settings_page_open()
            && nav.extension_page().is_none()
            && nav.standalone_page().is_none()
    });
    super::attachment_center_with_picker(nav)
}

/// The compact pages pushed onto the welcome's (or a standalone sidebar's)
/// own navigation stack, bottom first: the settings, the contacts and a
/// contact's card, and extension workspaces. Empty where the regular
/// overlay shows.
pub(crate) fn compact_over_pages() -> AnyElement {
    let nav = ensure_nav();
    let extensions = ensure_extensions();
    let book = super::contacts::provide_book();
    let over = provide_over_pages();
    let items = computed(move || match over.wide.get() {
        Some(false) => over_stack(nav, book, false),
        _ => Vec::new(),
    });
    each(
        move || items.get(),
        |item: &MobileOver| *item,
        move |item, _| compact_page(item.get_untracked(), nav, book, extensions),
    )
    .into_element()
}

/// `item` as a page of a navigation stack, under the system's header.
pub(super) fn compact_page(
    item: MobileOver,
    nav: Nav,
    book: super::contacts::Book,
    extensions: Extensions,
) -> nsh_core::element::NavPage {
    match item {
        MobileOver::Contacts => ui::page(tr("contacts.title"))
            .back(move || book.close())
            .fill(super::contacts::contacts_surface())
            .on_dismiss(move || book.close()),
        MobileOver::ContactDetail => ui::page(tr("book.detail"))
            .back(move || book.selected.set(None))
            .fill(super::contacts::mobile_detail(book))
            .on_dismiss(move || book.selected.set(None)),
        MobileOver::Attachments => ui::page(tr("attachments.title"))
            .back(move || attachment_back(nav))
            .fill(mobile_attachments(nav))
            .pop_on_back(move || !nav.attachment_selecting.get())
            .on_back_press(move || nav.attachment_selecting.set(false))
            .on_dismiss(move || nav.close_attachment_page()),
        MobileOver::Calendar => ui::page(tr("calendar.title"))
            .back(move || nav.close_calendar_page())
            .fill(super::calendar::calendar_surface())
            .on_dismiss(move || nav.close_calendar_page()),
        MobileOver::Settings => ui::page(tr("settings.title"))
            .back(move || nav.close_settings_page())
            .fill(ui::reading_column(settings_home(nav, extensions)))
            .on_dismiss(move || nav.close_settings_page()),
        MobileOver::SettingsSection => ui::page(section_title(nav, extensions))
            .back(move || nav.close_settings_section_page())
            .fill(ui::reading_column(section_body(nav, extensions, false)))
            .pop_on_back(move || !nav.settings_guarded())
            .on_back_press(move || {
                if nav.settings_guarded() {
                    nav.close_settings_section_page();
                }
            })
            .on_dismiss(move || nav.close_settings_section_page()),
        MobileOver::FluxMailAccount => ui::page(tr("settings.cloud"))
            .back(move || close_over(nav, book, item))
            .fill(ui::reading_column(cloud_settings_surface()))
            .on_dismiss(move || close_over(nav, book, item)),
        MobileOver::Extension(id) => ui::page(workspace_title(extensions, id))
            .back(move || nav.close_extension_page())
            .fill(ui::reading_column(workspace_content(extensions, id)))
            .on_dismiss(move || nav.close_extension_page()),
    }
}

/// One page of the regular-width overlay: its custom header and Back over
/// the content, with no navigation stack under it for a native Back.
fn wide_over_page(
    item: MobileOver,
    nav: Nav,
    book: super::contacts::Book,
    extensions: Extensions,
) -> AnyElement {
    match item {
        MobileOver::Contacts => ui::page(tr("contacts.title"))
            .back(move || book.close())
            .overlay(super::contacts::wide_contacts(book)),
        MobileOver::ContactDetail => ui::page(tr("book.detail"))
            .back(move || book.selected.set(None))
            .overlay(super::contacts::mobile_detail(book)),
        MobileOver::Attachments => ui::page(tr("attachments.title"))
            .back(move || attachment_back(nav))
            .overlay(mobile_attachments(nav)),
        MobileOver::Calendar => ui::page(tr("calendar.title"))
            .back(move || nav.close_calendar_page())
            .overlay(super::calendar::calendar_surface()),
        MobileOver::Settings => ui::page(tr("settings.title"))
            .back(move || nav.close_settings_page())
            .overlay(ui::reading_column(settings_home(nav, extensions))),
        MobileOver::SettingsSection => ui::page(section_title(nav, extensions))
            .back(move || nav.close_settings_section_page())
            .overlay(ui::reading_column(section_body(nav, extensions, false))),
        MobileOver::FluxMailAccount => ui::page(tr("settings.cloud"))
            .back(move || close_over(nav, book, item))
            .overlay(ui::reading_column(cloud_settings_surface())),
        MobileOver::Extension(id) => ui::page(workspace_title(extensions, id))
            .back(move || nav.close_extension_page())
            .overlay(ui::reading_column(workspace_content(extensions, id))),
    }
}

/// The pages over the mail (or the welcome) off the desktops. Compact pages
/// live on the sidebar's or welcome's own stack; the regular-width overlay
/// here shows only the top page in a centred reading column, the contacts
/// directory beside the card. Keys bind only while a page shows: NSH gives
/// a key to the newest binding even when it does nothing, which would take
/// Escape from the mail under an empty stack.
pub(crate) fn over_pages() -> impl IntoElement {
    let nav = ensure_nav();
    let extensions = ensure_extensions();
    let book = super::contacts::provide_book();
    let over = provide_over_pages();
    let items = computed(move || match over.wide.get() {
        Some(wide) => over_stack(nav, book, wide),
        None => Vec::new(),
    });
    let showing =
        computed(move || nav.standalone_page().is_some() || items.with(|stack| !stack.is_empty()));
    // Page-local dialogs (preview, filters, retention) are not Nav routes.
    // Unbind the stack's Escape handler while they own cancellation.
    let notifications = crate::store::use_store().notifications();
    let modal_owns_input =
        move || nav.modal_owns_keyboard() || book.editing() || notifications.open_dialogs() > 0;
    // Going back closes the overlay and a standalone page here. A compact
    // page goes with its own stack: a listener would keep VoiceOver's escape
    // from it, which iOS gives the stack only while nothing listens.
    let takes_back =
        computed(move || nav.standalone_page().is_some() || showing.get() && over.covering());
    let back = when(
        move || takes_back.get() && !modal_owns_input(),
        move || {
            on_back_press(move || {
                untracked(|| {
                    if modal_owns_input() {
                        return;
                    }
                    if let Some(key) = nav.standalone_page() {
                        nav.close_mail_page(key);
                    } else if let Some(top) = items.with(|stack| stack.last().copied()) {
                        close_over(nav, book, top);
                    }
                });
                true
            });
            view()
        },
    );
    let keys = when(
        move || showing.get() && !modal_owns_input(),
        move || {
            // Escape closes the page on top while it is visible; a modal
            // owns Escape, and a page from the mail over the stack closes
            // like Android's back does.
            on_key("escape", move |_| {
                untracked(|| {
                    if modal_owns_input() {
                        return;
                    }
                    if let Some(key) = nav.standalone_page() {
                        nav.close_mail_page(key);
                        return;
                    }
                    if let Some(top) = items.with_untracked(|stack| stack.last().copied()) {
                        close_over(nav, book, top);
                    }
                });
            });
            view()
        },
    );
    let list = when(
        move || over.wide.get() == Some(true),
        move || {
            // Every stacked page stays mounted, so going back to it keeps
            // its unsaved edits; only the top page shows.
            each(
                move || items.get(),
                |item: &MobileOver| *item,
                move |item, _| {
                    let id = item.get_untracked();
                    let hidden = move || items.with(|stack| stack.last() != Some(&id));
                    view()
                        .size_full()
                        .style_when(hidden, |style| style.hidden())
                        .accessibility_elements_hidden(hidden)
                        .child(untracked(|| wide_over_page(id, nav, book, extensions)))
                },
            )
        },
    );
    view()
        .absolute()
        .inset_0()
        .style_when(
            move || over.wide.get() != Some(true),
            |style| style.pointer_events(PointerEvents::None),
        )
        .child(back)
        .child(keys)
        .child(list)
}

/// The current section. The workbench shows it with a heading; a section's
/// own page off the desktops shows it under the page's title, the platform's
/// push bringing it in.
fn section_body(nav: Nav, extensions: Extensions, titled: bool) -> impl IntoElement {
    // The accounts stay mounted while the FluxMail account shows with them.
    let listed = computed(move || nav.settings_section().listed());
    dynamic(move || {
        let shown = listed.get();
        if !shown.is_available() {
            nav.select_settings_section(SettingsSection::Accounts);
            return accounts_settings_surface().into_element();
        }
        if let SettingsSection::Extension(id) = shown
            && extensions.settings_section(id).is_none()
        {
            nav.select_settings_section(SettingsSection::Accounts);
            return accounts_settings_surface().into_element();
        }
        untracked(|| {
            let (heading, body) = match shown {
                SettingsSection::Accounts | SettingsSection::Cloud => (
                    SharedString::from(nsh_core::t!("settings.accounts")),
                    accounts_settings_surface().into_element(),
                ),
                SettingsSection::General => (
                    SharedString::from(nsh_core::t!("settings.general")),
                    general_settings_surface().into_element(),
                ),
                SettingsSection::Rules => (
                    SharedString::from(nsh_core::t!("settings.rules")),
                    rules::rules_settings_view(nav).into_element(),
                ),
                SettingsSection::Appearance => (
                    SharedString::from(nsh_core::t!("settings.appearance")),
                    appearance_settings_surface().into_element(),
                ),
                SettingsSection::Notifications => (
                    SharedString::from(nsh_core::t!("settings.notifications")),
                    notifications_settings_surface().into_element(),
                ),
                SettingsSection::Translation => (
                    SharedString::from(nsh_core::t!("settings.translation")),
                    translation_settings_surface().into_element(),
                ),
                SettingsSection::Triage => (
                    SharedString::from(nsh_core::t!("settings.triage")),
                    triage::triage_settings_surface().into_element(),
                ),
                SettingsSection::Security => (
                    SharedString::from(nsh_core::t!("settings.security")),
                    security::security_settings_surface().into_element(),
                ),
                SettingsSection::Network => (
                    SharedString::from(nsh_core::t!("settings.network")),
                    network::network_settings_surface().into_element(),
                ),
                SettingsSection::Data => (
                    SharedString::from(nsh_core::t!("settings.data")),
                    data::data_settings_surface().into_element(),
                ),
                SettingsSection::About => (
                    SharedString::from(nsh_core::t!("settings.about")),
                    about::about_settings_surface().into_element(),
                ),
                SettingsSection::Extension(id) => {
                    let title = extensions
                        .settings_section(id)
                        .map_or_else(|| id.as_str(), |s| s.label.resolve());
                    let rendered = extensions.render_settings_section(id);
                    (title, rendered)
                }
            };
            if !titled {
                body
            } else if shown == SettingsSection::Accounts {
                // Its columns reach the sheet's edges, titled themselves.
                view().flex_1().min_h(px(0.0)).child(body).into_element()
            } else {
                ui::reading_column(
                    view()
                        .pt(ui::accounts::PAGE_TITLE_DROP)
                        .gap_5()
                        .child(ui::page_title(heading))
                        .child(body),
                )
                .into_element()
            }
        })
    })
}
