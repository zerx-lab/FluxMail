//! Where the person is in the app: the mailbox the mail window shows, which
//! of its columns show where the room is compact, and whether the settings
//! are open (in their own window on the desktops, a page over the sidebar
//! elsewhere) and at which tab.

use nsh_base::ColumnVisibility;
use nsh_core::prelude::*;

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
}

/// A tab of the settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) enum SettingsTab {
    #[default]
    Accounts,
    Appearance,
}

/// A `Copy` handle to where the person is: the root makes it and hands it
/// to the surfaces that read or change it.
#[derive(Clone, Copy)]
pub(crate) struct Nav {
    mailbox: Signal<Mailbox>,
    columns: Signal<ColumnVisibility>,
    settings: Signal<Option<SettingsTab>>,
}

impl Nav {
    pub(crate) fn new() -> Self {
        Self {
            mailbox: signal(Mailbox::default()),
            columns: signal(ColumnVisibility::All),
            settings: signal(None),
        }
    }

    /// The mailbox shown (tracked).
    pub(crate) fn mailbox(self) -> Mailbox {
        self.mailbox.get()
    }

    /// Shows `mailbox`. Where one column shows at a time, its list comes
    /// forward in place of the sidebar.
    pub(crate) fn select_mailbox(self, mailbox: Mailbox) {
        self.mailbox.set(mailbox);
        if horizontal_size_class() == SizeClass::Compact {
            self.columns.set(ColumnVisibility::DoubleColumn);
        }
    }

    /// Back from a mailbox's list to the sidebar, where one column shows at
    /// a time.
    pub(crate) fn show_mailboxes(self) {
        self.columns.set(ColumnVisibility::All);
    }

    /// Which columns of the mail window show (tracked).
    pub(crate) fn columns(self) -> ColumnVisibility {
        self.columns.get()
    }

    /// Follows the platform: the user or the system changed which columns
    /// show (iOS's back from a column, its sidebar button).
    pub(crate) fn set_columns(self, columns: ColumnVisibility) {
        self.columns.set(columns);
    }

    /// The settings' tab while they are open, `None` while closed (tracked).
    pub(crate) fn settings(self) -> Option<SettingsTab> {
        self.settings.get()
    }

    /// Opens the settings at `tab`, or turns open ones to it.
    pub(crate) fn open_settings(self, tab: SettingsTab) {
        self.settings.set(Some(tab));
    }

    pub(crate) fn close_settings(self) {
        self.settings.set(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key with no text shows itself; the `locales/` files hold the same
    /// keys (`i18n`'s tests), so English is enough to check.
    #[test]
    fn every_mailbox_text_is_translated() {
        let english: std::collections::HashMap<String, String> =
            serde_json::from_str(include_str!("../locales/en.json")).unwrap();
        for mailbox in Mailbox::ALL {
            assert!(english.contains_key(mailbox.label()), "{mailbox:?}");
            assert!(english.contains_key(mailbox.empty_hint()), "{mailbox:?}");
        }
    }
}
