//! Where the person is in the app: the workbench's tabs and the one shown
//! (desktops), the mailbox the mail columns show, which of those columns
//! show where the room is compact, the settings' section, and which of the
//! window's overlays are open (adding an account, the command palette).

use fluxmail_proto::{AccountId, MailboxId, MailboxRole};
use nsh_base::ColumnVisibility;
use nsh_core::prelude::*;

use crate::store::AddMethod;

/// Where the dialog that adds an account opens: at the choice of how, or
/// at the form of a way already chosen (the welcome's choices).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AddStep {
    Choose,
    Form(AddMethod),
}

/// A mailbox of the sidebar: every account's mail of one kind, together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) enum Mailbox {
    #[default]
    Inbox,
    Drafts,
    Sent,
    Archive,
    Trash,
}

impl Mailbox {
    /// The sidebar's order.
    pub(crate) const ALL: [Mailbox; 5] = [
        Mailbox::Inbox,
        Mailbox::Drafts,
        Mailbox::Sent,
        Mailbox::Archive,
        Mailbox::Trash,
    ];

    /// The locale key of its name.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Mailbox::Inbox => "mailbox.inbox",
            Mailbox::Drafts => "mailbox.drafts",
            Mailbox::Sent => "mailbox.sent",
            Mailbox::Archive => "mailbox.archive",
            Mailbox::Trash => "mailbox.trash",
        }
    }

    /// The locale key of what shows up in it, said while it is empty.
    pub(crate) fn empty_hint(self) -> &'static str {
        match self {
            Mailbox::Inbox => "mailbox.inbox.empty",
            Mailbox::Drafts => "mailbox.drafts.empty",
            Mailbox::Sent => "mailbox.sent.empty",
            Mailbox::Archive => "mailbox.archive.empty",
            Mailbox::Trash => "mailbox.trash.empty",
        }
    }

    pub(crate) fn role(self) -> MailboxRole {
        match self {
            Self::Inbox => MailboxRole::Inbox,
            Self::Drafts => MailboxRole::Drafts,
            Self::Sent => MailboxRole::Sent,
            Self::Archive => MailboxRole::Archive,
            Self::Trash => MailboxRole::Trash,
        }
    }
}

/// A section of the settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) enum SettingsSection {
    #[default]
    Accounts,
    Appearance,
}

impl SettingsSection {
    /// The settings' order.
    pub(crate) const ALL: [SettingsSection; 2] =
        [SettingsSection::Accounts, SettingsSection::Appearance];

    /// The locale key of its name.
    pub(crate) fn label(self) -> &'static str {
        match self {
            SettingsSection::Accounts => "settings.accounts",
            SettingsSection::Appearance => "settings.appearance",
        }
    }
}

/// A tab of the workbench (desktops): a long-lived place the person keeps
/// open beside the others. The mail is always open, first; the others open
/// on demand and close again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Tab {
    Mail,
    Contacts,
    Settings,
}

impl Tab {
    /// Whether the person can close it: every tab but the mail.
    pub(crate) fn closable(self) -> bool {
        self != Tab::Mail
    }
}

/// A `Copy` handle to where the person is: the root makes it and hands it
/// to the surfaces that read or change it.
#[derive(Clone, Copy)]
pub(crate) struct Nav {
    mailbox: Signal<Mailbox>,
    folder: Signal<Option<MailboxId>>,
    account_filter: Signal<Option<AccountId>>,
    mail_sidebar_open: Signal<bool>,
    columns: Signal<ColumnVisibility>,
    tabs: Signal<Vec<Tab>>,
    active: Signal<Tab>,
    section: Signal<SettingsSection>,
    settings_page: Signal<bool>,
    add_account: Signal<Option<AddStep>>,
    palette: Signal<bool>,
}

impl Nav {
    pub(crate) fn new() -> Self {
        Self {
            mailbox: signal(Mailbox::default()),
            folder: signal(None),
            account_filter: signal(None),
            mail_sidebar_open: signal(true),
            columns: signal(ColumnVisibility::All),
            tabs: signal(vec![Tab::Mail]),
            active: signal(Tab::Mail),
            section: signal(SettingsSection::default()),
            settings_page: signal(false),
            add_account: signal(None),
            palette: signal(false),
        }
    }

    /// The mailbox shown (tracked).
    pub(crate) fn mailbox(self) -> Mailbox {
        self.mailbox.get()
    }

    pub(crate) fn folder(self) -> Option<MailboxId> {
        self.folder.get()
    }

    /// The account currently selected in the top account switcher or activity
    /// rail (`None` means all accounts).
    pub(crate) fn account_filter(self) -> Option<AccountId> {
        self.account_filter.get()
    }

    /// Filters unified mailboxes to `account` (or clears the filter when `None`)
    /// and focuses the mail tab.
    pub(crate) fn select_account_filter(self, account: Option<AccountId>) {
        batch(|| {
            self.folder.set(None);
            self.account_filter.set(account);
            self.active.set(Tab::Mail);
            self.show_message_list();
        });
    }

    pub(crate) fn select_folder(self, folder: MailboxId) {
        batch(|| {
            self.folder.set(Some(folder));
            self.show_message_list();
            self.active.set(Tab::Mail);
        });
    }
    /// Shows `mailbox`, turning the workbench to the mail. Where one column
    /// shows at a time, its list comes forward in place of the sidebar.
    pub(crate) fn select_mailbox(self, mailbox: Mailbox) {
        batch(|| {
            self.folder.set(None);
            self.mailbox.set(mailbox);
            self.active.set(Tab::Mail);
            self.show_message_list();
        });
    }

    pub(crate) fn show_message_list(self) {
        if horizontal_size_class() == SizeClass::Compact {
            self.columns.set(ColumnVisibility::DoubleColumn);
        }
    }

    pub(crate) fn show_message(self) {
        if horizontal_size_class() == SizeClass::Compact {
            self.columns.set(ColumnVisibility::DetailOnly);
        }
    }

    /// Whether the desktop mail sidebar is expanded (tracked).
    pub(crate) fn mail_sidebar_open(self) -> bool {
        self.mail_sidebar_open.get()
    }

    /// Toggles the desktop sidebar without changing the current mailbox.
    pub(crate) fn toggle_mail_sidebar(self) {
        self.mail_sidebar_open.update(|open| *open = !*open);
    }

    /// Back from a mailbox's list to the sidebar, where one column shows at
    /// a time.
    pub(crate) fn show_mailboxes(self) {
        self.columns.set(ColumnVisibility::All);
    }

    /// Which columns of the mail show (tracked).
    pub(crate) fn columns(self) -> ColumnVisibility {
        self.columns.get()
    }

    /// Follows the platform: the user or the system changed which columns
    /// show (iOS's back from a column, its sidebar button).
    pub(crate) fn set_columns(self, columns: ColumnVisibility) {
        self.columns.set(columns);
    }

    /// The open tabs, in the tab strip's order (tracked).
    pub(crate) fn tabs(self) -> Vec<Tab> {
        self.tabs.get()
    }

    /// The tab shown (tracked).
    pub(crate) fn active(self) -> Tab {
        self.active.get()
    }

    /// Shows `tab`, opening it at the end of the strip if it is closed.
    pub(crate) fn activate(self, tab: Tab) {
        batch(|| {
            if !self.tabs.with(|tabs| tabs.contains(&tab)) {
                self.tabs.update(|tabs| tabs.push(tab));
            }
            self.active.set(tab);
        });
    }

    /// Closes `tab` (never the mail). Closing the one shown shows its
    /// neighbour before it, as editors' tab strips do.
    pub(crate) fn close(self, tab: Tab) {
        if !tab.closable() {
            return;
        }
        batch(|| {
            let Some(index) = self
                .tabs
                .with(|tabs| tabs.iter().position(|open| *open == tab))
            else {
                return;
            };
            self.tabs.update(|tabs| {
                tabs.remove(index);
            });
            if self.active.get_untracked() == tab {
                let before = self.tabs.with(|tabs| {
                    tabs.get(index.saturating_sub(1))
                        .copied()
                        .unwrap_or(Tab::Mail)
                });
                self.active.set(before);
            }
        });
    }

    /// The settings' section (tracked).
    pub(crate) fn settings_section(self) -> SettingsSection {
        self.section.get()
    }

    /// Turns the settings to `section` where they are already open.
    pub(crate) fn select_settings_section(self, section: SettingsSection) {
        self.section.set(section);
    }

    /// Opens the settings at `section`: their tab on the desktops, their
    /// page over the sidebar or the welcome elsewhere.
    pub(crate) fn open_settings(self, section: SettingsSection) {
        batch(|| {
            self.section.set(section);
            if is_desktop() {
                self.activate(Tab::Settings);
            } else {
                self.settings_page.set(true);
            }
        });
    }

    /// Whether the settings' page is open over the others (phones and
    /// tablets; tracked).
    pub(crate) fn settings_page_open(self) -> bool {
        self.settings_page.get()
    }

    /// Closes the settings' page (phones and tablets).
    pub(crate) fn close_settings_page(self) {
        self.settings_page.set(false);
    }

    /// Where the dialog that adds an account opened, while it is open
    /// (tracked).
    pub(crate) fn adding_account(self) -> Option<AddStep> {
        self.add_account.get()
    }

    /// Opens the dialog that adds an account at `step`, over the palette.
    pub(crate) fn open_add_account(self, step: AddStep) {
        batch(|| {
            self.palette.set(false);
            self.add_account.set(Some(step));
        });
    }

    pub(crate) fn close_add_account(self) {
        self.add_account.set(None);
    }

    /// Whether the command palette is open (tracked).
    pub(crate) fn palette_open(self) -> bool {
        self.palette.get()
    }

    pub(crate) fn open_palette(self) {
        self.palette.set(true);
    }

    pub(crate) fn close_palette(self) {
        self.palette.set(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key with no text shows itself; the `locales/` files hold the same
    /// keys (`i18n`'s tests), so English is enough to check.
    #[test]
    fn every_mailbox_and_section_text_is_translated() {
        let english: std::collections::HashMap<String, String> =
            serde_json::from_str(include_str!("../locales/en.json")).unwrap();
        for mailbox in Mailbox::ALL {
            assert!(english.contains_key(mailbox.label()), "{mailbox:?}");
            assert!(english.contains_key(mailbox.empty_hint()), "{mailbox:?}");
        }
        for section in SettingsSection::ALL {
            assert!(english.contains_key(section.label()), "{section:?}");
        }
    }
}
