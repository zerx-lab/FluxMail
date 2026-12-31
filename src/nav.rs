//! Where the person is in the app: the workbench's tabs and the one shown
//! (desktops), the mailbox the mail columns show, which of those columns
//! show where the room is compact, the settings' section, and which of the
//! window's overlays are open (adding an account, the command palette).

use std::collections::HashMap;
use std::rc::Rc;

use fluxmail_proto::{
    Account, AccountId, ComposeId, Correspondent, Draft, GmailView, MailCategory, MailView,
    MailboxId, MailboxRole, MessageId, MessageScope, NewAttachment, QuotedBody, SavedSearchId,
    TagId,
};
use nsh_base::ColumnVisibility;
use nsh_core::prelude::*;

use crate::{
    extensions::{ExtensionId, Extensions},
    store::{AddMethod, ComposeSender, Store, next_compose_id},
    ui::{Icon, UiLabel},
};

/// A new composition has no quoted message, invitation, or delivery options.
pub(crate) fn new_draft(compose: ComposeId, account: AccountId) -> Draft {
    Draft {
        compose,
        account,
        identity: None,
        expected_sender: None,
        expected_mailbox: None,
        to: Vec::new(),
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: String::new(),
        text: None,
        html: None,
        attachments: Vec::new(),
        reply_of: None,
        forward_of: None,
        request_receipt: false,
        protection: None,
        dsn: None,
        require_tls: false,
        priority: None,
        sensitivity: None,
        reply_to: None,
        headers: Vec::new(),
        invitation: None,
        deliver_by: None,
    }
}

fn authored_draft(sender: &ComposeSender) -> Draft {
    Draft {
        identity: Some(sender.identity),
        expected_sender: Some(sender.address.to_string()),
        ..new_draft(next_compose_id(), sender.account)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MeetingSource {
    Event(fluxmail_proto::CalendarEventId, i64),
    Hold(i64),
}

/// Local provenance never travels in the draft, saved MIME or outbox.
#[derive(PartialEq, Eq)]
pub(crate) enum ReviewSource {
    Letter,
    FollowUp(MessageId),
    MergeFollowUp(fluxmail_proto::OutboxId),
    /// Exclude the original occurrence from conflict warnings.
    Meeting(MeetingSource),
    Receipts(Rc<[ReceiptSource]>, Option<crate::store::claims::Tracking>),
}

#[derive(PartialEq, Eq)]
pub(crate) struct ReceiptSource {
    pub(crate) message: MessageId,
    pub(crate) date: i64,
    pub(crate) receipt: fluxmail_proto::Expense,
    pub(crate) invoice_count: usize,
    pub(crate) notes_included: bool,
    /// A returned invoice may already be marked submitted on the source.
    pub(crate) supplement: bool,
}

/// A message to resume in the full editor, including a local handoff.
#[derive(PartialEq, Eq)]
pub(crate) struct EditedDraft {
    /// The local mailbox generation reviewed before opening the editor.
    pub(crate) mailbox: u64,
    /// Everything but the files and what was written: its texts hold only
    /// the message it quotes.
    pub(crate) draft: Rc<Draft>,
    /// `draft` for another sender: its quote without the signature of the
    /// one who wrote it. `None` when the quote holds none.
    pub(crate) unsigned: Option<Rc<Draft>>,
    pub(crate) files: Vec<NewAttachment>,
    pub(crate) text: String,
    pub(crate) html: Option<String>,
    /// The saved draft it takes the place of.
    pub(crate) replaces: Option<MessageId>,
    /// It is kept nowhere else.
    pub(crate) unsaved: bool,
    pub(crate) source: ReviewSource,
}

/// The entry points for a new composition tab or modal.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum ComposeRequest {
    New,
    NewTo(String),
    NewToMany(Vec<Correspondent>),
    WithAttachments {
        sender: ComposeSender,
        files: Rc<[crate::attachment_transfer::Imported]>,
    },
    Reply(MessageId, Option<SharedString>),
    /// Answers the sender and everyone else the message went to.
    ReplyAll(MessageId, Option<SharedString>),
    Forward(MessageId),
    Edit(Rc<EditedDraft>),
}

impl ComposeRequest {
    pub(crate) fn fallback_title_key(&self) -> &'static str {
        match self {
            Self::New | Self::NewTo(_) | Self::NewToMany(_) | Self::WithAttachments { .. } => {
                "compose.new"
            }
            Self::Reply(_, _) => "compose.reply",
            Self::ReplyAll(_, _) => "compose.reply_all",
            Self::Forward(_) => "compose.forward",
            Self::Edit(_) => "compose.edit.title",
        }
    }
}

/// Lightweight metadata kept for an open desktop compose tab.
/// Stored as plain values inside [`Nav`]'s root-owned signal so switching tabs
/// never leaves disposed child signals behind.
#[derive(Clone, PartialEq)]
pub(crate) struct ComposeTabMeta {
    pub(crate) request: ComposeRequest,
    /// The place selected as it opened, whose account a new message is from.
    pub(crate) place: MailTarget,
    pub(crate) title: Option<SharedString>,
    pub(crate) dirty: bool,
    pub(crate) busy: bool,
}

/// A message being written off the desktops. The newest shows; the others
/// wait, their work kept, until it is sent or closed.
#[derive(Clone, PartialEq)]
pub(crate) struct MobileCompose {
    pub(crate) id: u64,
    pub(crate) request: ComposeRequest,
    /// The place selected as it opened, whose account a new message is from.
    pub(crate) place: MailTarget,
    /// Whether it holds edits a newer message must not replace.
    pub(crate) dirty: bool,
    /// Whether it is being sent or saved: it stays in front until that ends.
    pub(crate) busy: bool,
    /// Whether attachments are still being imported: it must not be switched
    /// away from or replaced, and sending waits until they arrive.
    pub(crate) importing: bool,
}
/// Where the dialog that adds an account opens: at the choice of how, or
/// at the form of a way already chosen (the welcome's choices).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AddStep {
    Choose,
    Form(AddMethod),
}

/// A mailbox of the sidebar: every account's mail of one kind, together, or
/// a unified view, tag or smart folder across every account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) enum Mailbox {
    #[default]
    Inbox,
    Drafts,
    Sent,
    Archive,
    Junk,
    Trash,
    Starred,
    Important,
    Snoozed,
    Pinned,
    /// Mail set aside for later.
    Aside,
    /// Mail of strangers that waits for a decision; opened from there, not
    /// listed in the sidebar.
    Screened,
    Reminders,
    AllMail,
    Category(MailCategory),
    Tag(TagId),
    SmartFolder(SavedSearchId),
}

impl Mailbox {
    /// The split inbox: Inbox followed by its categories, in the reference's
    /// order.
    pub(crate) const SPLIT_INBOX: [Mailbox; 6] = [
        Mailbox::Inbox,
        Mailbox::Category(MailCategory::Primary),
        Mailbox::Category(MailCategory::Updates),
        Mailbox::Category(MailCategory::Promotions),
        Mailbox::Category(MailCategory::Social),
        Mailbox::Category(MailCategory::Forums),
    ];

    /// The unified places under the split inbox.
    pub(crate) const PLACES: [Mailbox; 12] = [
        Mailbox::Pinned,
        Mailbox::Aside,
        Mailbox::Starred,
        Mailbox::Important,
        Mailbox::Snoozed,
        Mailbox::Reminders,
        Mailbox::Drafts,
        Mailbox::Sent,
        Mailbox::Archive,
        Mailbox::AllMail,
        Mailbox::Junk,
        Mailbox::Trash,
    ];

    /// The sidebar's fixed order for command palette entries.
    pub(crate) const ALL: [Mailbox; 18] = [
        Mailbox::Inbox,
        Mailbox::Category(MailCategory::Primary),
        Mailbox::Category(MailCategory::Updates),
        Mailbox::Category(MailCategory::Promotions),
        Mailbox::Category(MailCategory::Social),
        Mailbox::Category(MailCategory::Forums),
        Mailbox::Pinned,
        Mailbox::Aside,
        Mailbox::Starred,
        Mailbox::Important,
        Mailbox::Snoozed,
        Mailbox::Reminders,
        Mailbox::Drafts,
        Mailbox::Sent,
        Mailbox::Archive,
        Mailbox::AllMail,
        Mailbox::Junk,
        Mailbox::Trash,
    ];

    /// The locale key of its name. Tags and smart folders carry their names as
    /// data, so their keys are generic fallbacks.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Mailbox::Inbox => "mailbox.inbox",
            Mailbox::Drafts => "mailbox.drafts",
            Mailbox::Sent => "mailbox.sent",
            Mailbox::Archive => "mailbox.done",
            Mailbox::Junk => "mailbox.junk",
            Mailbox::Trash => "mailbox.trash",
            Mailbox::Starred => "mailbox.flagged",
            Mailbox::Important => "mailbox.important",
            Mailbox::Snoozed => "mailbox.snoozed",
            Mailbox::Pinned => "mailbox.pinned",
            Mailbox::Aside => "mailbox.aside",
            Mailbox::Screened => "mailbox.screened",
            Mailbox::Reminders => "mailbox.reminders",
            Mailbox::AllMail => "mailbox.all",
            Mailbox::Category(category) => mail_category_label(category),
            Mailbox::Tag(_) => "mailbox.tag",
            Mailbox::SmartFolder(_) => "mailbox.smart",
        }
    }

    /// The locale key of what shows up in it, said while it is empty.
    pub(crate) fn empty_hint(self) -> &'static str {
        match self {
            Mailbox::Inbox => "mailbox.inbox.empty",
            Mailbox::Drafts => "mailbox.drafts.empty",
            Mailbox::Sent => "mailbox.sent.empty",
            Mailbox::Archive => "mailbox.archive.empty",
            Mailbox::Junk => "mailbox.junk.empty",
            Mailbox::Trash => "mailbox.trash.empty",
            Mailbox::Starred => "mailbox.flagged.empty",
            Mailbox::Important => "mailbox.important.empty",
            Mailbox::Snoozed => "mailbox.snoozed.empty",
            Mailbox::Pinned => "mailbox.pinned.empty",
            Mailbox::Aside => "mailbox.aside.empty",
            Mailbox::Screened => "mailbox.screened.empty",
            Mailbox::Reminders => "mailbox.reminders.empty",
            Mailbox::AllMail => "mailbox.all.empty",
            Mailbox::Category(category) => mail_category_empty_hint(category),
            Mailbox::Tag(_) => "mail.tag.empty",
            Mailbox::SmartFolder(_) => "mail.smart.empty",
        }
    }

    /// The folder role this place lists, when it lists one role.
    pub(crate) fn role(self) -> Option<MailboxRole> {
        match self {
            Self::Inbox => Some(MailboxRole::Inbox),
            Self::Drafts => Some(MailboxRole::Drafts),
            Self::Sent => Some(MailboxRole::Sent),
            Self::Archive => Some(MailboxRole::Archive),
            Self::Junk => Some(MailboxRole::Junk),
            Self::Trash => Some(MailboxRole::Trash),
            Self::Starred
            | Self::Important
            | Self::Snoozed
            | Self::Pinned
            | Self::Aside
            | Self::Screened
            | Self::Reminders
            | Self::AllMail
            | Self::Category(_)
            | Self::Tag(_)
            | Self::SmartFolder(_) => None,
        }
    }

    /// The view this place lists, when the engine serves it as one.
    pub(crate) fn view(self) -> Option<MailView> {
        match self {
            Self::Starred => Some(MailView::Starred),
            Self::Important => Some(MailView::Important),
            Self::Snoozed => Some(MailView::Snoozed),
            Self::Pinned => Some(MailView::Pinned),
            Self::Aside => Some(MailView::SetAside),
            Self::Screened => Some(MailView::Screened),
            Self::Reminders => Some(MailView::Reminders),
            Self::AllMail => Some(MailView::Everything),
            Self::Category(category) => Some(MailView::Category(category)),
            Self::Tag(id) => Some(MailView::Tag(id)),
            Self::Inbox
            | Self::Drafts
            | Self::Sent
            | Self::Archive
            | Self::Junk
            | Self::Trash
            | Self::SmartFolder(_) => None,
        }
    }

    /// The messages this place lists across every account; `None` for a
    /// smart folder, which lists a search.
    pub(crate) fn scope(self) -> Option<MessageScope> {
        self.view()
            .map(MessageScope::View)
            .or_else(|| self.role().map(MessageScope::Role))
    }

    /// What "mark all as read" on this place marks. `None` where the person
    /// reads no incoming mail (drafts, sent mail and its reminders), where
    /// the list joins folders the scope does not name (archives chosen in
    /// the preferences) and for a smart folder.
    pub(crate) fn read_scope(self) -> Option<MessageScope> {
        match self {
            Self::Drafts | Self::Sent | Self::Reminders | Self::Archive | Self::SmartFolder(_) => {
                None
            }
            _ => self.scope(),
        }
    }

    /// Stable identifier used in slot contexts and TSX navigation helpers.
    pub(crate) fn key(self) -> String {
        match self {
            Self::Inbox => "inbox".to_owned(),
            Self::Drafts => "drafts".to_owned(),
            Self::Sent => "sent".to_owned(),
            Self::Archive => "archive".to_owned(),
            Self::Junk => "junk".to_owned(),
            Self::Trash => "trash".to_owned(),
            Self::Starred => "starred".to_owned(),
            Self::Important => "important".to_owned(),
            Self::Snoozed => "snoozed".to_owned(),
            Self::Pinned => "pinned".to_owned(),
            Self::Aside => "aside".to_owned(),
            Self::Screened => "screened".to_owned(),
            Self::Reminders => "reminders".to_owned(),
            Self::AllMail => "all".to_owned(),
            Self::Category(category) => format!("category.{}", mail_category_key(category)),
            Self::Tag(id) => format!("tag.{}", id.get()),
            Self::SmartFolder(id) => format!("smart.{}", id.get()),
        }
    }

    /// Parses a unified mailbox key.
    pub(crate) fn from_key(key: &str) -> Option<Self> {
        let key = key.trim().to_ascii_lowercase();
        match key.as_str() {
            "inbox" => Some(Self::Inbox),
            "drafts" | "draft" => Some(Self::Drafts),
            "sent" => Some(Self::Sent),
            "archive" | "done" => Some(Self::Archive),
            "junk" | "spam" => Some(Self::Junk),
            "trash" => Some(Self::Trash),
            "starred" | "flagged" => Some(Self::Starred),
            "important" => Some(Self::Important),
            "snoozed" => Some(Self::Snoozed),
            "pinned" => Some(Self::Pinned),
            "aside" | "set_aside" => Some(Self::Aside),
            "screened" => Some(Self::Screened),
            "reminders" => Some(Self::Reminders),
            "all" | "all_mail" | "all-mail" | "all mail" => Some(Self::AllMail),
            "primary" | "category.primary" => Some(Self::Category(MailCategory::Primary)),
            "updates" | "category.updates" => Some(Self::Category(MailCategory::Updates)),
            "promotions" | "category.promotions" => Some(Self::Category(MailCategory::Promotions)),
            "social" | "category.social" => Some(Self::Category(MailCategory::Social)),
            "forums" | "category.forums" => Some(Self::Category(MailCategory::Forums)),
            _ => {
                if let Some(rest) = key
                    .strip_prefix("tag.")
                    .or_else(|| key.strip_prefix("tag:"))
                {
                    return rest.parse::<i64>().ok().map(|id| Self::Tag(TagId::new(id)));
                }
                if let Some(rest) = key
                    .strip_prefix("smart.")
                    .or_else(|| key.strip_prefix("smart:"))
                {
                    return rest
                        .parse::<i64>()
                        .ok()
                        .map(|id| Self::SmartFolder(SavedSearchId::new(id)));
                }
                None
            }
        }
    }

    /// Icon shown for `self` in sidebars and empty-state placeholders.
    pub(crate) fn glyph(self) -> Icon {
        match self {
            Self::Inbox => Icon::Inbox,
            Self::Drafts => Icon::Drafts,
            Self::Sent => Icon::Send,
            Self::Archive => Icon::Archive,
            Self::Junk => Icon::Junk,
            Self::Trash => Icon::Trash,
            Self::Starred => Icon::Star,
            Self::Important => Icon::Bookmark,
            Self::Snoozed => Icon::Clock,
            Self::Pinned => Icon::Pin,
            Self::Aside => Icon::Layers,
            Self::Screened => Icon::ShieldAlert,
            Self::Reminders => Icon::Bell,
            Self::AllMail => Icon::Mail,
            Self::Category(category) => match category {
                MailCategory::Primary => Icon::Account,
                MailCategory::Updates => Icon::Bell,
                MailCategory::Promotions => Icon::Megaphone,
                MailCategory::Social => Icon::Users,
                MailCategory::Forums => Icon::MessagesSquare,
            },
            Self::Tag(_) => Icon::Tag,
            Self::SmartFolder(_) => Icon::Filter,
        }
    }
}

fn mail_category_key(category: MailCategory) -> &'static str {
    match category {
        MailCategory::Primary => "primary",
        MailCategory::Updates => "updates",
        MailCategory::Promotions => "promotions",
        MailCategory::Social => "social",
        MailCategory::Forums => "forums",
    }
}

fn mail_category_label(category: MailCategory) -> &'static str {
    match category {
        MailCategory::Primary => "mail.gmail.primary",
        MailCategory::Updates => "mail.gmail.updates",
        MailCategory::Promotions => "mail.gmail.promotions",
        MailCategory::Social => "mail.gmail.social",
        MailCategory::Forums => "mail.gmail.forums",
    }
}

fn mail_category_empty_hint(category: MailCategory) -> &'static str {
    match category {
        MailCategory::Primary => "mailbox.category.primary.empty",
        MailCategory::Updates => "mailbox.category.updates.empty",
        MailCategory::Promotions => "mailbox.category.promotions.empty",
        MailCategory::Social => "mailbox.category.social.empty",
        MailCategory::Forums => "mailbox.category.forums.empty",
    }
}

/// The icon of a Gmail view, shared by the sidebar's category rows and the
/// list's category chips.
pub(crate) fn gmail_view_glyph(view: GmailView) -> Icon {
    match view {
        GmailView::Archive => Icon::Archive,
        GmailView::Important => Icon::Bookmark,
        GmailView::Starred => Icon::Star,
        GmailView::Personal => Icon::Account,
        GmailView::Social => Icon::Users,
        GmailView::Promotions => Icon::Megaphone,
        GmailView::Updates => Icon::Bell,
        GmailView::Forums => Icon::MessagesSquare,
    }
}

pub(crate) fn gmail_view_label(view: GmailView) -> &'static str {
    match view {
        GmailView::Archive => "mailbox.archive",
        GmailView::Starred => "mailbox.flagged",
        GmailView::Important => "mailbox.important",
        GmailView::Personal => "mail.gmail.personal",
        GmailView::Social => "mail.gmail.social",
        GmailView::Promotions => "mail.gmail.promotions",
        GmailView::Updates => "mail.gmail.updates",
        GmailView::Forums => "mail.gmail.forums",
    }
}

/// Localized display name for an account folder.
///
/// Maps well-known [`MailboxRole`]s (and common standard English folder names
/// when the server left the role as [`MailboxRole::Other`]) to the active UI
/// locale; custom user folders keep their original path.
pub(crate) fn folder_display_name(folder: &fluxmail_proto::Mailbox) -> String {
    if let Some(key) = role_locale_key(folder.role) {
        return nsh_core::t!(key);
    }
    if folder.path.len() == 1
        && let Some(leaf) = folder.path.first()
        && let Some(key) = standard_name_locale_key(leaf)
    {
        return nsh_core::t!(key);
    }
    folder.path.join(" / ")
}

/// Sort rank for an account's folders in the sidebar: well-known folders first
/// in standard order, followed by custom folders alphabetically.
pub(crate) fn folder_sort_rank(folder: &fluxmail_proto::Mailbox) -> u8 {
    match folder.role {
        MailboxRole::Inbox => 0,
        MailboxRole::Drafts => 1,
        MailboxRole::Sent => 2,
        MailboxRole::Archive => 3,
        MailboxRole::All => 4,
        MailboxRole::Important => 5,
        MailboxRole::Flagged => 6,
        MailboxRole::Snoozed => 7,
        MailboxRole::Scheduled => 8,
        MailboxRole::Memos => 9,
        MailboxRole::Junk => 10,
        MailboxRole::Trash => 11,
        MailboxRole::Other => 12,
    }
}

fn role_locale_key(role: MailboxRole) -> Option<&'static str> {
    match role {
        MailboxRole::Inbox => Some("mailbox.inbox"),
        MailboxRole::Drafts => Some("mailbox.drafts"),
        MailboxRole::Sent => Some("mailbox.sent"),
        MailboxRole::Archive => Some("mailbox.archive"),
        MailboxRole::Junk => Some("mailbox.junk"),
        MailboxRole::Trash => Some("mailbox.trash"),
        MailboxRole::All => Some("mailbox.all"),
        MailboxRole::Important => Some("mailbox.important"),
        MailboxRole::Flagged => Some("mailbox.flagged"),
        MailboxRole::Snoozed => Some("mailbox.snoozed"),
        MailboxRole::Scheduled => Some("mailbox.scheduled"),
        MailboxRole::Memos => Some("mailbox.memos"),
        MailboxRole::Other => None,
    }
}

fn standard_name_locale_key(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        "inbox" => Some("mailbox.inbox"),
        "draft" | "drafts" => Some("mailbox.drafts"),
        "sent" | "sent messages" | "sent items" | "sent mail" => Some("mailbox.sent"),
        "archive" | "archives" => Some("mailbox.archive"),
        "junk" | "junk e-mail" | "junk mail" | "spam" | "bulk mail" => Some("mailbox.junk"),
        "trash" | "deleted" | "deleted messages" | "deleted items" | "bin" => Some("mailbox.trash"),
        "all mail" | "all" => Some("mailbox.all"),
        "important" => Some("mailbox.important"),
        "starred" | "flagged" => Some("mailbox.flagged"),
        _ => None,
    }
}

/// A section of the settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) enum SettingsSection {
    #[default]
    Accounts,
    /// The app's lifecycle on the desktops: what closing the window does
    /// and opening at login.
    General,
    Appearance,
    Notifications,
    Translation,
    Rules,
    /// How incoming mail is sorted and handled: screening, junk, swipes.
    Triage,
    /// Encryption keys, certificates and what remote content may load.
    Security,
    /// Proxies, trusted server certificates and key servers.
    Network,
    /// Backups, import, export and how long mail is kept.
    Data,
    /// The FluxMail account, a place of the accounts' section
    /// ([`Self::listed`]).
    Cloud,
    /// App version and self-update.
    About,
    /// Dynamically registered settings panel (`<SettingsExtension />` or Rust).
    Extension(ExtensionId),
}

impl SettingsSection {
    /// Built-in sections, in their default order.
    pub(crate) const ALL: [SettingsSection; 12] = [
        SettingsSection::Accounts,
        SettingsSection::General,
        SettingsSection::Triage,
        SettingsSection::Rules,
        SettingsSection::Notifications,
        SettingsSection::Appearance,
        SettingsSection::Security,
        SettingsSection::Network,
        SettingsSection::Data,
        SettingsSection::Translation,
        SettingsSection::Cloud,
        SettingsSection::About,
    ];

    /// The section that leads to `self` in the list of sections: itself,
    /// but for one that shows inside another.
    pub(crate) fn listed(self) -> Self {
        match self {
            SettingsSection::Cloud => SettingsSection::Accounts,
            section => section,
        }
    }

    /// Whether `self` should be presented on the active platform.
    pub(crate) fn is_available(self) -> bool {
        match self {
            SettingsSection::General => is_desktop(),
            SettingsSection::Cloud => crate::store::CLOUD_URL.is_some(),
            _ => true,
        }
    }

    /// Locale key for built-in sections (`None` for dynamic extension sections).
    pub(crate) fn builtin_label(self) -> Option<&'static str> {
        match self {
            SettingsSection::Accounts => Some("settings.accounts"),
            SettingsSection::General => Some("settings.general"),
            SettingsSection::Rules => Some("settings.rules"),
            SettingsSection::Appearance => Some("settings.appearance"),
            SettingsSection::Notifications => Some("settings.notifications"),
            SettingsSection::Translation => Some("settings.translation"),
            SettingsSection::Triage => Some("settings.triage"),
            SettingsSection::Security => Some("settings.security"),
            SettingsSection::Network => Some("settings.network"),
            SettingsSection::Data => Some("settings.data"),
            SettingsSection::Cloud => Some("settings.cloud"),
            SettingsSection::About => Some("settings.about"),
            SettingsSection::Extension(_) => None,
        }
    }

    /// Resolves the display label for built-in or dynamic sections.
    pub(crate) fn title(self, extensions: Extensions) -> UiLabel {
        match self {
            SettingsSection::Accounts => UiLabel::Key("settings.accounts"),
            SettingsSection::General => UiLabel::Key("settings.general"),
            SettingsSection::Rules => UiLabel::Key("settings.rules"),
            SettingsSection::Appearance => UiLabel::Key("settings.appearance"),
            SettingsSection::Notifications => UiLabel::Key("settings.notifications"),
            SettingsSection::Translation => UiLabel::Key("settings.translation"),
            SettingsSection::Triage => UiLabel::Key("settings.triage"),
            SettingsSection::Security => UiLabel::Key("settings.security"),
            SettingsSection::Network => UiLabel::Key("settings.network"),
            SettingsSection::Data => UiLabel::Key("settings.data"),
            SettingsSection::Cloud => UiLabel::Key("settings.cloud"),
            SettingsSection::About => UiLabel::Key("settings.about"),
            SettingsSection::Extension(id) => extensions
                .settings_section(id)
                .map_or_else(|| UiLabel::Text(id.as_str()), |sec| sec.label),
        }
    }
}

/// A tab of the workbench (desktops): a long-lived place the person keeps
/// open beside the others. The mail is always open, first; the others open
/// on demand and close again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Tab {
    Mail,
    Calendar,
    Contacts,
    Attachments,
    Settings,
    Compose(u64),
    MailPage(u64),
    /// Dynamically registered workspace tab (`<WorkspaceExtension />` or Rust).
    Extension(ExtensionId),
}

impl Tab {
    /// Whether the person can close `self` given the registered workspaces.
    pub(crate) fn closable_with(self, extensions: Extensions) -> bool {
        match self {
            Tab::Mail => false,
            Tab::Extension(id) => extensions.workspace_closable(id),
            Tab::Calendar
            | Tab::Contacts
            | Tab::Attachments
            | Tab::Settings
            | Tab::Compose(_)
            | Tab::MailPage(_) => true,
        }
    }
}

/// A search is scoped by normalized addresses, a reader by the stable message ID.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum MailPage {
    Search(Rc<[String]>),
    Reader(MessageId),
}

#[derive(Clone, PartialEq)]
pub(crate) struct MailRoute {
    pub(crate) key: u64,
    pub(crate) page: MailPage,
    pub(crate) title: Option<SharedString>,
    origin: Option<Tab>,
}

/// An account is a destination even before its first folder snapshot arrives.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MailTarget {
    Unified(Mailbox),
    Account(AccountId),
    Folder(MailboxId, Option<GmailView>),
}

impl MailTarget {
    /// The account it belongs to; `None` for one of every account (tracked).
    pub(crate) fn account(self, store: Store) -> Option<AccountId> {
        match self {
            Self::Unified(_) => None,
            Self::Account(id) => Some(id),
            Self::Folder(id, _) => store.folder_account(id),
        }
    }
}

/// How deep the settings' pages stand off the desktops: closed, the list of
/// sections, or a section's page pushed over that list.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsPage {
    Closed,
    Home,
    Section,
}

/// Installed by a settings section, or a dialog over it, only while leaving
/// would lose edits.
type SettingsGuard = Rc<dyn Fn(Box<dyn FnOnce()>)>;

/// A `Copy` handle to where the person is: the root makes it and hands it
/// to the surfaces that read or change it.
#[derive(Clone, Copy)]
pub(crate) struct Nav {
    mail_target: Signal<MailTarget>,
    attachment_account: Signal<Option<AccountId>>,
    attachment_page: Signal<bool>,
    calendar_page: Signal<bool>,
    /// A press can start the app before the calendar or its store are ready.
    pending_calendar_reminder: Signal<Option<String>>,
    pub(crate) attachment_selecting: Signal<bool>,
    sidebar_open: Signal<bool>,
    columns: Signal<ColumnVisibility>,
    /// Whether `columns` was last chosen for a compact window.
    columns_compact: Stored<bool>,
    tabs: Signal<Vec<Tab>>,
    active: Signal<Tab>,
    section: Signal<SettingsSection>,
    /// The one installed last asks for all of them.
    settings_guards: Signal<Vec<SettingsGuard>>,
    settings_account: Signal<Option<AccountId>>,
    settings_page: Signal<SettingsPage>,
    extension_page: Signal<Option<ExtensionId>>,
    add_account: Signal<Option<AddStep>>,
    palette: Signal<bool>,
    compose_tabs: Signal<HashMap<u64, ComposeTabMeta>>,
    mobile_compose: Signal<Vec<MobileCompose>>,
    composer_hold: Signal<Option<u64>>,
    outbox_open: Signal<bool>,
    pressed_in_reader: Signal<bool>,
    mail_requests: Signal<u64>,
    pending_message: Signal<Option<MessageId>>,
    mail_routes: Signal<Vec<MailRoute>>,
    next_route: Stored<u64>,
    workbench: Stored<bool>,
    confirming_close: Stored<bool>,
}

/// Returns the ambient [`Nav`] or creates and provides one when a standalone
/// UI module is mounted outside the full shell.
pub(crate) fn ensure_nav() -> Nav {
    if let Some(existing) = use_context::<Nav>().or_else(crate::bridge::active_nav) {
        existing
    } else {
        let created = Nav::new();
        provide_context(created);
        created
    }
}

impl Nav {
    pub(crate) fn new() -> Self {
        Self {
            mail_target: signal(MailTarget::Unified(Mailbox::Inbox)),
            attachment_account: signal(None),
            attachment_page: signal(false),
            calendar_page: signal(false),
            pending_calendar_reminder: signal(None),
            attachment_selecting: signal(false),
            sidebar_open: signal(true),
            // One column at a time: the app opens on the unified inbox's
            // list, the sidebar a back away.
            columns: signal(if crate::ui::is_compact() {
                ColumnVisibility::DoubleColumn
            } else {
                ColumnVisibility::All
            }),
            columns_compact: stored(untracked(crate::ui::is_compact)),
            tabs: signal(vec![Tab::Mail]),
            active: signal(Tab::Mail),
            section: signal(SettingsSection::default()),
            settings_guards: signal_with(Vec::new(), SignalEquals::Never),
            settings_account: signal(None),
            settings_page: signal(SettingsPage::Closed),
            extension_page: signal(None),
            add_account: signal(None),
            palette: signal(false),
            compose_tabs: signal(HashMap::new()),
            mobile_compose: signal(Vec::new()),
            composer_hold: signal(None),
            outbox_open: signal(false),
            pressed_in_reader: signal(false),
            mail_requests: signal(0),
            pending_message: signal(None),
            mail_routes: signal(Vec::new()),
            next_route: stored(0),
            workbench: stored(false),
            confirming_close: stored(false),
        }
    }
    /// The mailbox shown (tracked).
    pub(crate) fn mailbox(self) -> Mailbox {
        self.unified_mailbox().unwrap_or(Mailbox::Inbox)
    }

    /// The unified place shown, when the mail target is one (tracked).
    pub(crate) fn unified_mailbox(self) -> Option<Mailbox> {
        match self.mail_target.get() {
            MailTarget::Unified(mailbox) => Some(mailbox),
            _ => None,
        }
    }

    pub(crate) fn mail_account(self, store: Store) -> Option<AccountId> {
        self.mail_target.get().account(store)
    }

    /// The place selected in the activity bar (untracked).
    fn compose_place(self) -> MailTarget {
        untracked(|| match self.active.get() {
            Tab::Attachments => self
                .attachment_account
                .get()
                .map_or(MailTarget::Unified(Mailbox::Inbox), MailTarget::Account),
            _ => self.mail_target.get(),
        })
    }

    /// Opening the center takes a snapshot of the rail's scope. The mail
    /// and attachment tabs can then change accounts independently.
    fn inherit_attachment_account(self) {
        let store = crate::store::use_store();
        self.select_attachment_account(untracked(|| self.mail_account(store)));
    }

    pub(crate) fn attachment_account(self, store: Store) -> Option<AccountId> {
        self.attachment_account
            .get()
            .filter(|id| store.folder_support(*id).is_some())
    }

    pub(crate) fn select_attachment_account(self, account: Option<AccountId>) {
        self.attachment_account.set(account);
    }

    pub(crate) fn attachment_page_open(self) -> bool {
        self.attachment_page.get()
    }

    pub(crate) fn calendar_page_open(self) -> bool {
        self.calendar_page.get()
    }

    pub(crate) fn open_calendar_reminder(self, token: String) {
        self.pending_calendar_reminder.set(Some(token));
    }

    pub(crate) fn pending_calendar_reminder(self) -> Option<String> {
        self.pending_calendar_reminder.get()
    }

    /// Only the latest press may switch pages or present an error.
    pub(crate) fn take_calendar_reminder(self, token: &str) -> bool {
        if self.pending_calendar_reminder.get_untracked().as_deref() != Some(token) {
            return false;
        }
        self.pending_calendar_reminder.set(None);
        true
    }

    pub(crate) fn close_calendar_page(self) {
        self.calendar_page.set(false);
    }

    /// A new event must wait for the person to agree to leave unsaved settings.
    pub(crate) fn show_calendar(self, then: impl FnOnce() + 'static) {
        if is_desktop() {
            self.activate(Tab::Calendar);
            then();
        } else {
            self.leave_settings_page(move || {
                batch(|| {
                    self.open_over_page();
                    self.settings_page.set(SettingsPage::Closed);
                    self.close_extension_page();
                    self.close_attachment_page();
                    self.calendar_page.set(true);
                    then();
                })
            });
        }
    }

    pub(crate) fn close_attachment_page(self) {
        batch(|| {
            self.attachment_selecting.set(false);
            self.attachment_page.set(false);
        });
    }

    pub(crate) fn folder(self, store: Store) -> Option<MailboxId> {
        match self.mail_target.get() {
            MailTarget::Unified(_) => None,
            MailTarget::Account(id) => store.first_visible_folder(id),
            MailTarget::Folder(id, _) => Some(id),
        }
    }

    pub(crate) fn gmail_view(self) -> Option<GmailView> {
        match self.mail_target.get() {
            MailTarget::Folder(_, view) => view,
            _ => None,
        }
    }

    pub(crate) fn select_mail_account(self, id: AccountId) {
        self.select_target(MailTarget::Account(id));
    }

    pub(crate) fn select_folder(self, folder: MailboxId) {
        self.select_folder_view(folder, None);
    }

    pub(crate) fn select_folder_view(self, folder: MailboxId, view: Option<GmailView>) {
        self.select_target(MailTarget::Folder(folder, view));
    }

    pub(crate) fn select_mailbox(self, mailbox: Mailbox) {
        self.select_target(MailTarget::Unified(mailbox));
    }

    /// Back to every account's inbox once the mailbox shown is gone (its
    /// account or folder removed). Not the person's request: what is open
    /// over the mail stays open.
    pub(crate) fn fall_back_to_inbox(self) {
        batch(|| {
            self.clear_pending_message();
            self.mail_target.set(MailTarget::Unified(Mailbox::Inbox));
        });
    }

    /// How many times the person (or a notification, a command, an
    /// extension) asked to see mail (tracked): pages over the whole window
    /// step aside for it.
    pub(crate) fn mail_requests(self) -> u64 {
        self.mail_requests.get()
    }

    fn request_mail(self) {
        self.mail_requests
            .update(|count| *count = count.wrapping_add(1));
    }

    fn select_target(self, target: MailTarget) {
        self.leave_settings_page(move || {
            batch(|| {
                self.dismiss_standalone_pages();
                self.settings_page.set(SettingsPage::Closed);
                self.show_target(target);
                self.request_mail();
            });
        });
    }

    /// Where one column shows at a time, the list replaces the sidebar.
    fn show_target(self, target: MailTarget) {
        batch(|| {
            self.clear_pending_message();
            self.mail_target.set(target);
            self.extension_page.set(None);
            self.active.set(Tab::Mail);
            self.show_message_list();
        });
    }

    /// Navigates to `message` (switching to `mailbox` if known, else Inbox) and
    /// schedules it for selection in the mail list.
    pub(crate) fn open_message(self, mailbox: Option<MailboxId>, message: MessageId) {
        self.leave_settings_page(move || {
            batch(|| {
                self.dismiss_standalone_pages();
                self.mail_target.set(match mailbox {
                    Some(folder) => MailTarget::Folder(folder, None),
                    None => MailTarget::Unified(Mailbox::Inbox),
                });
                self.extension_page.set(None);
                self.settings_page.set(SettingsPage::Closed);
                self.active.set(Tab::Mail);
                self.show_message_list();
                self.pending_message.set(Some(message));
                self.request_mail();
            });
        });
    }

    /// AppProvider can also host mail and contacts without a tab strip.
    pub(crate) fn attach_workbench(self) {
        self.workbench.replace(true);
        cleanup(move || {
            self.workbench.replace(false);
        });
    }

    pub(crate) fn has_account_rail(self) -> bool {
        self.workbench.with(|attached| *attached)
    }

    pub(crate) fn open_reader(self, id: MessageId, title: SharedString) {
        self.open_mail_page(MailPage::Reader(id), Some(title));
    }

    pub(crate) fn open_attachment_message(self, id: MessageId) {
        self.open_mail_page(MailPage::Reader(id), None);
    }

    pub(crate) fn open_search(self, addresses: Rc<[String]>) {
        self.open_mail_page(MailPage::Search(addresses), None);
    }

    fn open_mail_page(self, page: MailPage, title: Option<SharedString>) {
        let tabbed = self.workbench.get();
        let origin = tabbed.then(|| self.active.get_untracked());
        let existing = self.mail_routes.with_untracked(|routes| {
            if tabbed {
                routes.iter().find(|route| route.page == page)
            } else {
                routes.last().filter(|route| route.page == page)
            }
            .map(|route| route.key)
        });
        batch(|| {
            let key = if let Some(key) = existing {
                if tabbed && origin != Some(Tab::MailPage(key)) {
                    self.mail_routes.update(|routes| {
                        if let Some(route) = routes.iter_mut().find(|route| route.key == key) {
                            route.origin = origin;
                        }
                    });
                }
                key
            } else {
                let key = self.next_route.get();
                self.next_route.replace(key.wrapping_add(1));
                self.mail_routes.update(|routes| {
                    routes.push(MailRoute {
                        key,
                        page,
                        title,
                        origin,
                    })
                });
                key
            };
            if tabbed {
                self.activate(Tab::MailPage(key));
            }
        });
    }

    pub(crate) fn mail_routes(self) -> Vec<MailRoute> {
        self.mail_routes.get()
    }

    pub(crate) fn mail_route(self, key: u64) -> Option<MailRoute> {
        self.mail_routes
            .with(|routes| routes.iter().find(|route| route.key == key).cloned())
    }

    pub(crate) fn standalone_page(self) -> Option<u64> {
        self.mail_routes.with(|routes| {
            routes
                .last()
                .filter(|route| route.origin.is_none())
                .map(|route| route.key)
        })
    }

    pub(crate) fn close_mail_page(self, key: u64) {
        if self.workbench.get() {
            self.close(Tab::MailPage(key));
        } else if untracked(|| self.standalone_page()) == Some(key) {
            self.mail_routes.update(|routes| {
                routes.pop();
            });
        }
    }

    fn dismiss_standalone_pages(self) {
        if !self.workbench.get() {
            self.mail_routes.set(Vec::new());
        }
    }

    /// Explicit navigation to a page shown over the mail off the desktops:
    /// a standalone mail page steps aside, an open composer stays
    /// suspended under the page until every page closes, and a phone
    /// leaves the open message or the drawer for its places.
    pub(crate) fn open_over_page(self) {
        self.dismiss_standalone_pages();
        self.attachment_selecting.set(false);
        if let Some(id) = self
            .mobile_compose
            .with_untracked(|stack| stack.last().map(|compose| compose.id))
        {
            self.composer_hold.set(Some(id));
        }
        self.show_message_list();
    }

    /// Whether the mobile composer is hidden while a standalone mail page or
    /// an over page opened over it shows (tracked). A composer opened while
    /// a page already shows is not suspended.
    pub(crate) fn composer_suspended(self) -> bool {
        if self.standalone_page().is_some() {
            return true;
        }
        let held = self.composer_hold.get();
        held.is_some() && self.mobile_composer_id() == held
    }

    /// Lets a composer held under an over page show again once every page
    /// over the mail has closed.
    pub(crate) fn release_composer(self) {
        if self.composer_hold.get_untracked().is_some() {
            self.composer_hold.set(None);
        }
    }

    /// Whether a modal dialog owns the keyboard: an Escape or shortcut then
    /// acts on the dialog, not on the page or list under it.
    pub(crate) fn modal_owns_keyboard(self) -> bool {
        self.palette_open() || self.dialog_over_page()
    }

    /// Whether a dialog other than the command palette covers the page.
    pub(crate) fn dialog_over_page(self) -> bool {
        (self.mobile_composer_id().is_some() && !self.composer_suspended())
            || self.adding_account().is_some()
            || self.outbox_dialog_open()
    }

    /// Whether the outbox's dialog is open (tracked): the dialog's state
    /// belongs to the mail workspace, mirrored here for the window's keys.
    pub(crate) fn outbox_dialog_open(self) -> bool {
        self.outbox_open.get()
    }

    /// Mirrors the outbox dialog's open state from the mail workspace.
    pub(crate) fn set_outbox_dialog_open(self, open: bool) {
        self.outbox_open.set(open);
    }

    /// Whether the pointer was last pressed in the message being read rather
    /// than in the mail list (tracked): Select All is then its text's.
    pub(crate) fn pressed_in_reader(self) -> bool {
        self.pressed_in_reader.get()
    }

    /// Records where the pointer was last pressed, for the window's keys.
    pub(crate) fn set_pressed_in_reader(self, pressed: bool) {
        self.pressed_in_reader.set(pressed);
    }

    /// Target message requested by a notification or external jump (tracked).
    pub(crate) fn pending_message(self) -> Option<MessageId> {
        self.pending_message.get()
    }

    /// Clears an applied or superseded navigation request.
    pub(crate) fn clear_pending_message(self) {
        self.pending_message.set(None);
    }

    pub(crate) fn show_message_list(self) {
        if crate::ui::is_compact() {
            self.columns.set(ColumnVisibility::DoubleColumn);
        }
    }

    pub(crate) fn show_message(self) {
        if crate::ui::is_compact() {
            self.columns.set(ColumnVisibility::DetailOnly);
        }
    }

    /// Refits the columns once the window's width class changes: room for
    /// several shows them all, and one at a time shows the open message, or
    /// the list without one or while `page_open` pages are over it.
    pub(crate) fn fit_columns(self, message_open: bool, page_open: bool) {
        let compact = untracked(crate::ui::is_compact);
        if self.columns_compact.replace(compact) == compact {
            return;
        }
        self.columns.set(if !compact {
            ColumnVisibility::All
        } else if message_open && !page_open {
            ColumnVisibility::DetailOnly
        } else {
            ColumnVisibility::DoubleColumn
        });
    }

    /// Whether the desktops' sidebar is expanded, in every tab that has one
    /// (tracked).
    pub(crate) fn sidebar_open(self) -> bool {
        self.sidebar_open.get()
    }

    /// Toggles the desktops' sidebar without changing what is chosen in it.
    pub(crate) fn toggle_sidebar(self) {
        self.sidebar_open.update(|open| *open = !*open);
    }

    /// Opens the drawer of mailboxes over the list, where one column shows
    /// at a time.
    pub(crate) fn show_mailboxes(self) {
        batch(|| {
            self.clear_pending_message();
            self.columns.set(ColumnVisibility::All);
        });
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

    pub(crate) fn tab_open(self, tab: Tab) -> bool {
        self.tabs.with(|tabs| tabs.contains(&tab))
    }

    /// The tab shown (tracked).
    pub(crate) fn active(self) -> Tab {
        self.active.get()
    }

    /// Shows `tab`, opening it at the end of the strip if it is closed.
    /// Phones and tablets have no tabs: a workspace opens as a page over the
    /// mail, and the mail stays the place shown under it.
    pub(crate) fn activate(self, tab: Tab) {
        if !is_desktop() {
            match tab {
                Tab::Calendar => self.show_calendar(|| {}),
                Tab::Attachments => self.leave_settings_page(move || {
                    batch(|| {
                        self.open_over_page();
                        self.settings_page.set(SettingsPage::Closed);
                        self.extension_page.set(None);
                        self.close_calendar_page();
                        if !self.attachment_page.get_untracked() {
                            self.inherit_attachment_account();
                            self.attachment_page.set(true);
                        }
                    });
                }),
                Tab::Extension(id) => batch(|| {
                    self.open_over_page();
                    self.extension_page.set(Some(id));
                }),
                _ => {}
            }
            return;
        }
        batch(|| {
            if matches!(tab, Tab::Extension(_)) {
                self.dismiss_standalone_pages();
            }
            if tab != Tab::Mail {
                self.clear_pending_message();
            }
            if !self.tab_open(tab) {
                if tab == Tab::Attachments {
                    self.inherit_attachment_account();
                }
                self.tabs.update(|tabs| tabs.push(tab));
            }
            self.active.set(tab);
        });
    }

    /// Closes `tab` (never the mail), checking for unsaved changes before
    /// removing it. The strip restores focus only after removal succeeds.
    pub(crate) fn close(self, tab: Tab) {
        if tab == Tab::Mail {
            return;
        }
        if tab == Tab::Settings {
            self.leave_settings(move || self.remove_tab(Tab::Settings));
            return;
        }
        if let Tab::Extension(id) = tab
            && let Some(ext) = use_context::<Extensions>()
            && !ext.workspace_closable(id)
        {
            return;
        }
        if let Tab::Compose(id) = tab {
            let (busy, dirty) = self.compose_tabs.with_untracked(|map| {
                map.get(&id)
                    .map(|meta| (meta.busy, meta.dirty))
                    .unwrap_or((false, false))
            });
            if busy || self.confirming_close.get() {
                return;
            }
            if dirty {
                self.confirming_close.replace(true);
                spawn(async move {
                    let discard = crate::ui::confirm_destructive(
                        nsh_core::t!("compose.discard_title"),
                        "compose.discard_hint",
                        "compose.discard",
                    )
                    .await;
                    self.confirming_close.replace(false);
                    if let Ok(true) = discard {
                        self.force_close_compose(id);
                    }
                });
                return;
            }
            self.force_close_compose(id);
            return;
        }
        self.remove_tab(tab);
    }

    /// Immediately closes a compose tab without prompting (e.g. after send).
    pub(crate) fn force_close_compose(self, id: u64) {
        batch(|| {
            self.compose_tabs.update(|map| {
                map.remove(&id);
            });
            self.remove_tab(Tab::Compose(id));
        });
    }

    fn remove_tab(self, tab: Tab) {
        batch(|| {
            let Some(index) = self
                .tabs
                .with(|tabs| tabs.iter().position(|open| *open == tab))
            else {
                return;
            };
            let mut origin = None;
            if let Tab::MailPage(key) = tab {
                self.mail_routes.update(|routes| {
                    if let Some(at) = routes.iter().position(|route| route.key == key) {
                        origin = routes.remove(at).origin;
                    }
                });
            }
            self.tabs.update(|tabs| {
                tabs.remove(index);
            });
            if self.active.get_untracked() == tab {
                let before = self.tabs.with(|tabs| {
                    origin
                        .filter(|tab| tabs.contains(tab))
                        .or_else(|| tabs.get(index.saturating_sub(1)).copied())
                        .unwrap_or(Tab::Mail)
                });
                self.active.set(before);
            }
        });
    }

    /// Opens a compose session: as an independent workbench tab on desktop,
    /// or as a modal sheet on mobile/compact targets. Off the desktops a
    /// message already being written waits under the new one, its work
    /// kept; one left untouched gives way to it.
    pub(crate) fn open_compose(self, request: ComposeRequest) {
        self.open_compose_as(next_compose_id(), request);
    }

    /// Start an editable message for an explicitly chosen identity. The
    /// writer can change anything before sending. No reply metadata or
    /// calendar instructions are inferred from the workspace it came from.
    pub(crate) fn open_work_draft(
        self,
        sender: ComposeSender,
        to: Vec<Correspondent>,
        subject: String,
        text: String,
        files: Vec<NewAttachment>,
    ) -> ComposeId {
        let draft = Draft {
            to,
            subject,
            attachments: files,
            ..authored_draft(&sender)
        };
        let compose = draft.compose;
        self.review_draft(draft, None, text, sender.mailbox);
        compose
    }

    /// A follow-up is addressed only to the chosen person. Going back to
    /// the same request must preserve any edits already made in its tab.
    pub(crate) fn open_recipient_follow_up(
        self,
        message: MessageId,
        sender: ComposeSender,
        address: String,
        subject: String,
        text: String,
    ) {
        self.open_follow_up(
            ReviewSource::FollowUp(message),
            sender,
            address,
            subject,
            text,
        );
    }

    pub(crate) fn open_merge_follow_up(
        self,
        id: fluxmail_proto::OutboxId,
        sender: ComposeSender,
        address: String,
        subject: String,
        text: String,
    ) {
        self.open_follow_up(
            ReviewSource::MergeFollowUp(id),
            sender,
            address,
            subject,
            text,
        );
    }

    fn open_follow_up(
        self,
        source: ReviewSource,
        sender: ComposeSender,
        address: String,
        subject: String,
        text: String,
    ) {
        let same = |request: &ComposeRequest| {
            matches!(request, ComposeRequest::Edit(edit)
                if edit.source == source
                    && edit.draft.account == sender.account
                    && edit.mailbox == sender.mailbox
                    && edit.draft.identity == Some(sender.identity)
                    && edit.draft.to.first().is_some_and(|to| to.address == address))
        };
        let existing = if is_desktop() {
            self.compose_tabs.with_untracked(|tabs| {
                tabs.iter()
                    .find_map(|(id, tab)| same(&tab.request).then_some(*id))
            })
        } else {
            self.mobile_compose.with_untracked(|stack| {
                stack
                    .iter()
                    .find_map(|tab| same(&tab.request).then_some(tab.id))
            })
        };
        if existing.is_some_and(|id| self.focus_composer(|open| open.0 == id)) {
            return;
        }
        let draft = Draft {
            subject,
            to: vec![Correspondent {
                name: None,
                address,
            }],
            ..authored_draft(&sender)
        };
        self.open_review(draft, None, text, sender.mailbox, source);
    }

    /// No addresses or original files are inferred from a claim.
    pub(crate) fn open_claim_draft(
        self,
        sender: ComposeSender,
        subject: String,
        text: String,
        files: Vec<NewAttachment>,
        sources: Rc<[ReceiptSource]>,
        batch: Option<crate::store::claims::Tracking>,
    ) {
        let draft = Draft {
            subject,
            attachments: files,
            ..authored_draft(&sender)
        };
        self.open_review(
            draft,
            None,
            text,
            sender.mailbox,
            ReviewSource::Receipts(sources, batch),
        );
    }

    /// A reviewed directory selection goes to exactly one address field.
    /// The blind case must never pass through a visible recipient list.
    pub(crate) fn open_addressed_draft(
        self,
        sender: ComposeSender,
        recipients: Vec<Correspondent>,
        blind: bool,
    ) {
        let mut draft = authored_draft(&sender);
        if blind {
            draft.bcc = recipients;
        } else {
            draft.to = recipients;
        }
        self.review_draft(draft, None, String::new(), sender.mailbox);
    }

    /// Invite people to an independent meeting, never update or cancel a
    /// calendar entry. The composer rebuilds the final roster at submission.
    pub(crate) fn open_meeting_draft(
        self,
        sender: ComposeSender,
        subject: String,
        mut invitation: fluxmail_proto::NewInvitation,
        source: MeetingSource,
    ) {
        let mut draft = authored_draft(&sender);
        for person in &invitation.attendees {
            let recipients = match person.role {
                fluxmail_proto::ParticipantRole::Optional => &mut draft.cc,
                fluxmail_proto::ParticipantRole::Required
                | fluxmail_proto::ParticipantRole::Chair => &mut draft.to,
                fluxmail_proto::ParticipantRole::NonParticipant => continue,
            };
            recipients.push(Correspondent {
                name: person.name.clone(),
                address: person.address.clone(),
            });
        }
        invitation.uid = None;
        invitation.sequence = 0;
        invitation.method = fluxmail_proto::InvitationMethod::Request;
        invitation.recurrence = None;
        draft.subject = subject;
        draft.invitation = Some(invitation);
        self.open_review(
            draft,
            None,
            String::new(),
            sender.mailbox,
            ReviewSource::Meeting(source),
        );
    }

    /// Preserve the reviewed recipients, selected identity, quote and the
    /// writer's unsaved text when moving into the full editor. `unsigned` is
    /// the quote without its signature, for another sender.
    pub(crate) fn review_draft(
        self,
        draft: Draft,
        unsigned: Option<QuotedBody>,
        text: String,
        mailbox: u64,
    ) {
        self.open_review(draft, unsigned, text, mailbox, ReviewSource::Letter);
    }

    fn open_review(
        self,
        mut draft: Draft,
        unsigned: Option<QuotedBody>,
        text: String,
        mailbox: u64,
        source: ReviewSource,
    ) {
        let files = std::mem::take(&mut draft.attachments);
        let unsigned = unsigned.map(|quote| {
            Rc::new(Draft {
                text: Some(quote.text),
                html: Some(quote.html),
                ..draft.clone()
            })
        });
        self.open_compose_as(
            draft.compose,
            ComposeRequest::Edit(Rc::new(EditedDraft {
                mailbox,
                draft: Rc::new(draft),
                unsigned,
                files,
                text,
                html: None,
                replaces: None,
                unsaved: true,
                source,
            })),
        );
    }

    /// Returns to a message being written without replacing the writer's
    /// unsaved work with an older copy from the mailbox or outbox.
    pub(crate) fn focus_composer(self, matches: impl Fn(ComposeId) -> bool) -> bool {
        if is_desktop() {
            let id = self
                .compose_tabs
                .with_untracked(|tabs| tabs.keys().copied().find(|id| matches(ComposeId(*id))));
            let Some(id) = id else { return false };
            self.activate(Tab::Compose(id));
            return true;
        }
        let Some(at) = self
            .mobile_compose
            .with_untracked(|stack| stack.iter().rposition(|entry| matches(ComposeId(entry.id))))
        else {
            return false;
        };
        batch(|| {
            self.dismiss_standalone_pages();
            self.release_composer();
            self.mobile_compose.update(|stack| {
                if at + 1 < stack.len() {
                    let composer = stack.remove(at);
                    // An import or send finishes on top, just as when a new
                    // composer opens while it is running.
                    if stack.last().is_some_and(|top| top.busy || top.importing) {
                        stack.insert(stack.len().saturating_sub(1), composer);
                    } else {
                        stack.push(composer);
                    }
                }
            });
        });
        true
    }

    /// As [`Self::open_compose`], for a session whose id the caller needs.
    pub(crate) fn open_compose_as(self, compose: ComposeId, request: ComposeRequest) {
        let id = compose.0;
        let place = self.compose_place();
        let dirty = matches!(request, ComposeRequest::WithAttachments { .. })
            || matches!(&request, ComposeRequest::Edit(edited) if edited.unsaved);
        if !is_desktop() {
            batch(|| {
                self.dismiss_standalone_pages();
                self.release_composer();
                self.mobile_compose.update(|stack| {
                    let compose = MobileCompose {
                        id,
                        request,
                        place,
                        dirty,
                        busy: false,
                        importing: false,
                    };
                    match stack.last() {
                        // Sending or importing must finish where it started;
                        // the new message waits under it until then.
                        Some(top) if top.busy || top.importing => {
                            let under = stack.len().saturating_sub(1);
                            stack.insert(under, compose);
                        }
                        Some(top) if !top.dirty && !dirty => {
                            stack.pop();
                            stack.push(compose);
                        }
                        _ => stack.push(compose),
                    }
                });
            });
            return;
        }
        let meta = ComposeTabMeta {
            request,
            place,
            title: None,
            dirty,
            busy: false,
        };
        batch(|| {
            self.dismiss_standalone_pages();
            self.compose_tabs.update(|map| {
                map.insert(id, meta);
            });
            let tab = Tab::Compose(id);
            self.tabs.update(|tabs| tabs.push(tab));
            self.active.set(tab);
        });
    }

    /// The mounted editor now owns the files. Keeping a second copy in the
    /// navigation would hold removed attachments until the tab is closed.
    pub(crate) fn finish_attachment_handoff(self, id: u64) {
        if is_desktop() {
            self.compose_tabs.update(|tabs| {
                if let Some(tab) = tabs.get_mut(&id) {
                    tab.request = ComposeRequest::New;
                }
            });
        } else {
            self.mobile_compose.update(|stack| {
                if let Some(entry) = stack.iter_mut().find(|entry| entry.id == id) {
                    entry.request = ComposeRequest::New;
                }
            });
        }
    }
    /// Whether an open compose tab holds unsaved work, or is sending or
    /// saving it: quitting now would lose it.
    pub(crate) fn compose_at_stake(self) -> bool {
        self.compose_tabs
            .with_untracked(|tabs| tabs.values().any(|meta| meta.dirty || meta.busy))
    }

    /// Looks up the metadata for an open desktop compose tab (tracked).
    pub(crate) fn compose_meta(self, id: u64) -> Option<ComposeTabMeta> {
        self.compose_tabs.with(|map| map.get(&id).cloned())
    }

    /// Updates the displayed tab title for an open desktop compose tab.
    pub(crate) fn set_compose_title(self, id: u64, title: Option<SharedString>) {
        self.compose_tabs.update(|map| {
            if let Some(meta) = map.get_mut(&id) {
                meta.title = title;
            }
        });
    }

    /// Updates the dirty flag for an open desktop compose tab.
    pub(crate) fn set_compose_dirty(self, id: u64, dirty: bool) {
        self.compose_tabs.update(|map| {
            if let Some(meta) = map.get_mut(&id) {
                meta.dirty = dirty;
            }
        });
    }

    /// Updates the busy flag for an open desktop compose tab.
    pub(crate) fn set_compose_busy(self, id: u64, busy: bool) {
        self.compose_tabs.update(|map| {
            if let Some(meta) = map.get_mut(&id) {
                meta.busy = busy;
            }
        });
    }

    /// The message being written off the desktops, if any (tracked).
    pub(crate) fn mobile_composer(self) -> Option<MobileCompose> {
        self.mobile_compose.with(|stack| stack.last().cloned())
    }

    /// The id of the message being written off the desktops (tracked;
    /// changes only when another message comes to the front).
    pub(crate) fn mobile_composer_id(self) -> Option<u64> {
        self.mobile_compose
            .with(|stack| stack.last().map(|compose| compose.id))
    }

    /// How many messages wait under the one being written (tracked).
    pub(crate) fn waiting_composers(self) -> usize {
        self.mobile_compose
            .with(|stack| stack.len().saturating_sub(1))
    }

    /// Whether message `id` is still open, shown or waiting (untracked).
    pub(crate) fn mobile_composer_open(self, id: u64) -> bool {
        self.mobile_compose
            .with_untracked(|stack| stack.iter().any(|compose| compose.id == id))
    }

    /// Notes whether message `id` holds edits, is being sent and is importing
    /// attachments.
    pub(crate) fn set_mobile_composer_state(
        self,
        id: u64,
        dirty: bool,
        busy: bool,
        importing: bool,
    ) {
        let changed = self.mobile_compose.with_untracked(|stack| {
            stack.iter().any(|compose| {
                compose.id == id
                    && (compose.dirty != dirty
                        || compose.busy != busy
                        || compose.importing != importing)
            })
        });
        if changed {
            self.mobile_compose.update(|stack| {
                if let Some(compose) = stack.iter_mut().find(|compose| compose.id == id) {
                    compose.dirty = dirty;
                    compose.busy = busy;
                    compose.importing = importing;
                }
            });
        }
    }

    /// Closes message `id` (sent, or its work discarded); the one waiting
    /// under it shows again.
    pub(crate) fn close_mobile_composer(self, id: u64) {
        if self.mobile_composer_open(id) {
            self.mobile_compose
                .update(|stack| stack.retain(|compose| compose.id != id));
        }
    }

    /// Puts the message being written to wait under the others and brings
    /// back the one written just before it.
    pub(crate) fn cycle_mobile_composers(self) {
        if self.mobile_compose.with_untracked(|stack| {
            stack.len() > 1 && stack.last().is_some_and(|top| !top.busy && !top.importing)
        }) {
            self.mobile_compose.update(|stack| stack.rotate_right(1));
        }
    }
    /// The settings' section (tracked).
    pub(crate) fn settings_section(self) -> SettingsSection {
        self.section.get()
    }

    /// Keep the current page mounted until its owner approves leaving.
    pub(crate) fn guard_settings(self, guard: impl Fn(Box<dyn FnOnce()>) + 'static) {
        let guard: SettingsGuard = Rc::new(guard);
        self.settings_guards
            .update(|guards| guards.push(Rc::clone(&guard)));
        cleanup(move || {
            // Only its own: a page's guard outlives that of a dialog over
            // it, and a new placement can mount before the old one is
            // disposed.
            if let Some(mut guards) = self.settings_guards.try_get() {
                guards.retain(|installed| !Rc::ptr_eq(installed, &guard));
                self.settings_guards.try_set(guards);
            }
        });
    }

    pub(crate) fn settings_guarded(self) -> bool {
        self.settings_guards.with(|guards| !guards.is_empty())
    }

    fn leave_settings(self, leave: impl FnOnce() + 'static) {
        let guard = self
            .settings_guards
            .with_untracked(|guards| guards.last().cloned());
        if let Some(guard) = guard {
            guard(Box::new(move || {
                batch(|| {
                    // A hidden settings tab stays mounted only while guarded.
                    self.settings_guards.set(Vec::new());
                    leave();
                });
            }));
        } else {
            leave();
        }
    }

    /// Runs `leave` at once, or once the person agrees to lose the edits of
    /// the settings page open over the mail (phones and tablets).
    pub(crate) fn leave_settings_page(self, leave: impl FnOnce() + 'static) {
        if self.settings_page.get_untracked() == SettingsPage::Closed {
            leave();
        } else {
            self.leave_settings(leave);
        }
    }

    /// Turns the settings to `section` where they are already open.
    pub(crate) fn select_settings_section(self, section: SettingsSection) {
        if self.section.get_untracked() != section {
            self.leave_settings(move || self.section.set(section));
        }
    }

    /// Opens the settings at `section`: their tab on the desktops; off them
    /// the section's page, pushed over the settings' list of sections.
    pub(crate) fn open_settings(self, section: SettingsSection) {
        self.open_settings_at(section, None);
    }

    /// Taking the place of another account's details closes their dialogs,
    /// so it asks as leaving the section does.
    pub(crate) fn open_account_settings(self, account: AccountId) {
        self.open_settings_at(SettingsSection::Accounts, Some(account));
    }

    fn open_settings_at(self, section: SettingsSection, account: Option<AccountId>) {
        let desktop = is_desktop();
        // A general visit keeps the desktop selection but opens the entire
        // list on phones and tablets. A direct visit names an exact account.
        let stays = self.section.get_untracked() == section
            && if desktop {
                account.is_none_or(|id| {
                    untracked(|| {
                        crate::store::try_use_store()
                            .and_then(|store| self.shown_settings_account(&store.accounts()))
                    }) == Some(id)
                })
            } else {
                self.settings_account.get_untracked() == account
            };
        let open = move || {
            batch(|| {
                self.section.set(section);
                if !desktop || account.is_some() {
                    self.select_settings_account(account);
                }
                if desktop {
                    self.dismiss_standalone_pages();
                    self.activate(Tab::Settings);
                } else {
                    self.open_over_page();
                    self.extension_page.set(None);
                    self.settings_page.set(SettingsPage::Section);
                }
            });
        };
        if stays {
            open();
        } else {
            self.leave_settings(open);
        }
    }

    /// Opens the settings where they start: their tab on the desktops, at
    /// the section last shown; off them the list of sections.
    pub(crate) fn open_settings_home(self) {
        if is_desktop() {
            self.open_settings(self.section.get_untracked());
            return;
        }
        self.leave_settings(move || {
            batch(|| {
                self.open_over_page();
                self.extension_page.set(None);
                self.settings_page.set(SettingsPage::Home);
            });
        });
    }

    /// The requested account in the inspector or on its own card (tracked).
    pub(crate) fn settings_account(self) -> Option<AccountId> {
        self.settings_account.get()
    }

    /// The one of `accounts` the desktop inspector shows: the requested
    /// one, else the first (tracked).
    pub(crate) fn shown_settings_account(self, accounts: &[Account]) -> Option<AccountId> {
        self.settings_account()
            .filter(|id| accounts.iter().any(|account| account.id == *id))
            .or_else(|| accounts.first().map(|account| account.id))
    }

    pub(crate) fn select_settings_account(self, account: Option<AccountId>) {
        self.settings_account.set(account);
    }

    /// Whether the settings' page is open over the others (phones and
    /// tablets; tracked).
    pub(crate) fn settings_page_open(self) -> bool {
        self.settings_page.get() != SettingsPage::Closed
    }

    /// Whether a section's page is pushed over the settings' list of
    /// sections (phones and tablets; tracked).
    pub(crate) fn settings_section_page_open(self) -> bool {
        self.settings_page.get() == SettingsPage::Section
    }

    /// Closes the settings' pages (phones and tablets).
    pub(crate) fn close_settings_page(self) {
        if self.settings_page.get_untracked() != SettingsPage::Closed {
            self.leave_settings(move || self.settings_page.set(SettingsPage::Closed));
        }
    }

    /// Goes back from a section's page to the list of sections (phones and
    /// tablets).
    pub(crate) fn close_settings_section_page(self) {
        if self.settings_page.get_untracked() == SettingsPage::Section {
            self.leave_settings(move || self.settings_page.set(SettingsPage::Home));
        }
    }

    /// Active dynamic workspace overlay on phones and tablets (tracked).
    pub(crate) fn extension_page(self) -> Option<ExtensionId> {
        self.extension_page.get()
    }

    /// Closes the dynamic workspace overlay on phones and tablets.
    pub(crate) fn close_extension_page(self) {
        self.extension_page.set(None);
    }

    /// Where the dialog that adds an account opened, while it is open
    /// (tracked).
    pub(crate) fn adding_account(self) -> Option<AddStep> {
        self.add_account.get()
    }

    /// Opens the dialog that adds an account at `step`, over the palette.
    /// One already open stays as it is, with what was typed and its sign-in.
    pub(crate) fn open_add_account(self, step: AddStep) {
        batch(|| {
            self.palette.set(false);
            if self.add_account.get_untracked().is_none() {
                self.add_account.set(Some(step));
            }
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
            assert!(
                english.contains_key(section.builtin_label().unwrap()),
                "{section:?}"
            );
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn message_jump_reveals_filtered_and_older_mail_in_both_layouts() -> Result<(), String> {
        use fluxmail_engine::{MailboxRecord, NewMessage, Storage};
        use fluxmail_proto::{EmailAddress, MessageFlags, NewAccount};
        use fluxmail_store_sqlite::SqliteStorage;
        use nsh_core::platform::{Idiom, Os};
        use nsh_engine::EngineConfig;
        use nsh_testing::Headless;

        use crate::extensions::SlotId;

        const SUBJECT: &str = "Older destination message";
        const BODY: &str = "Exact destination message body.";
        const FOLDER: &str = "Filed correspondence";
        const TRIGGER: &str = "Open filed message";
        const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

        let dir = tempfile::tempdir().unwrap();
        let (folder, target) = {
            let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
            let (account, _) = storage
                .insert_account_with_identity(&NewAccount {
                    display_name: "Ada".to_owned(),
                    address: EmailAddress::parse("ada@example.org").unwrap(),
                })
                .unwrap();
            let folder = storage
                .insert_mailbox(
                    account.id,
                    &MailboxRecord {
                        remote: FOLDER.to_owned(),
                        path: vec![FOLDER.to_owned()],
                        role: MailboxRole::Other,
                        selectable: true,
                        subscribed: true,
                        parent_remote: None,
                    },
                )
                .unwrap()
                .mailbox
                .id;
            let target = storage
                .insert_messages(
                    folder,
                    vec![NewMessage {
                        uid: 1,
                        subject: SUBJECT.to_owned(),
                        date: 1,
                        flags: MessageFlags {
                            seen: true,
                            ..MessageFlags::default()
                        },
                        raw: Some(
                            format!(
                                "From: Sender <sender@example.org>\r\n\
                                 Subject: {SUBJECT}\r\n\
                                 MIME-Version: 1.0\r\n\
                                 Content-Type: text/plain; charset=utf-8\r\n\r\n\
                                 {BODY}"
                            )
                            .into_bytes(),
                        ),
                        ..NewMessage::default()
                    }],
                )
                .unwrap()
                .added
                .first()
                .unwrap()
                .id;
            storage
                .insert_messages(
                    folder,
                    (2..=55)
                        .map(|uid| NewMessage {
                            uid,
                            subject: "A newer starred message".to_owned(),
                            date: i64::from(uid),
                            flags: MessageFlags {
                                seen: true,
                                flagged: true,
                                ..MessageFlags::default()
                            },
                            ..NewMessage::default()
                        })
                        .collect(),
                )
                .unwrap();
            (folder, target)
        };
        let root = crate::test_root_with_extensions(move |extensions| {
            extensions
                .register_slot(
                    SlotId::TitlebarEnd,
                    ExtensionId::new("test.message-jump"),
                    0,
                    move || {
                        let nav = ensure_nav();
                        nsh_base::button()
                            .child(text(TRIGGER))
                            .on_press(move || nav.open_message(Some(folder), target))
                    },
                )
                .leak();
        });
        let mut config = EngineConfig {
            viewport: Size::new(px(1200.0), px(800.0)),
            ..EngineConfig::new(root)
        };
        config.data_dir = Some(dir.path().to_owned());
        config.environment.os = Os::MacOs;
        config.environment.idiom = Idiom::Desktop;
        let mut app = Headless::start(config).unwrap();

        app.wait_for("role:button[ada@example.org]")?;
        app.press("role:button[ada@example.org]")?;
        app.wait_for(&format!("role:button[{FOLDER}]"))?;
        app.press(&format!("role:button[{FOLDER}]"))?;
        app.wait_for("A newer starred message")?;
        app.press("text:Starred")?;
        if app.screen().shows(SUBJECT) {
            return Err("The unstarred destination was not filtered out".into());
        }

        app.press(TRIGGER)?;
        app.wait_for(BODY)?;
        // The split reader opens the exact message without replacing the
        // visible page. Only the list-only layout pins the detached row.
        if !app.screen().matches("role:button[ada@example.org]")?
            || !app
                .screen()
                .matches("id:pane-mailbox >> text:A newer starred message")?
            || app
                .screen()
                .matches(&format!("id:pane-mailbox >> text:{SUBJECT}"))?
        {
            return Err("The split reader changed the account or replaced the visible page".into());
        }

        app.press("role:button[Switch to list layout]")?;
        app.wait_for_gone(BODY, TIMEOUT)?;
        app.press("role:button[All accounts]")?;
        app.wait_for("role:tab[Inbox]")?;

        app.press(TRIGGER)?;
        app.wait_for(&format!("role:tab[{SUBJECT}]"))?;
        app.wait_for(BODY)?;
        app.press(&format!("role:button[Close {SUBJECT}]"))?;
        app.wait_for(&format!("id:pane-mailbox >> text:{SUBJECT}"))?;
        if !app.screen().matches("role:button[ada@example.org]")?
            || !app.screen().matches(&format!("role:button[{FOLDER}]"))?
        {
            return Err("The jump from All accounts did not select the destination folder".into());
        }
        Ok(())
    }

    /// What a pressed new mail alert does, while a dialog of the settings
    /// holds something typed.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn opening_a_mail_alert_keeps_what_was_typed_in_a_settings_dialog() {
        use fluxmail_engine::{MailboxRecord, NewMessage, Storage};
        use fluxmail_proto::{EmailAddress, NewAccount};
        use fluxmail_store_sqlite::SqliteStorage;
        use nsh_core::platform::{Idiom, Os};
        use nsh_engine::EngineConfig;
        use nsh_testing::{DialogAnswer, Headless};

        use crate::extensions::SlotId;

        const BODY: &str = "The alerted message body.";
        const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

        let dir = tempfile::tempdir().unwrap();
        let (folder, target) = {
            let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
            let (account, _) = storage
                .insert_account_with_identity(&NewAccount {
                    display_name: "Ada".to_owned(),
                    address: EmailAddress::parse("ada@example.org").unwrap(),
                })
                .unwrap();
            let folder = storage
                .insert_mailbox(
                    account.id,
                    &MailboxRecord {
                        remote: "INBOX".to_owned(),
                        path: vec!["INBOX".to_owned()],
                        role: MailboxRole::Inbox,
                        selectable: true,
                        subscribed: true,
                        parent_remote: None,
                    },
                )
                .unwrap()
                .mailbox
                .id;
            let message = NewMessage {
                uid: 1,
                subject: "Alerted".to_owned(),
                date: 1,
                raw: Some(
                    format!(
                        "From: Sender <sender@example.org>\r\n\
                         Subject: Alerted\r\n\
                         MIME-Version: 1.0\r\n\
                         Content-Type: text/plain; charset=utf-8\r\n\r\n\
                         {BODY}"
                    )
                    .into_bytes(),
                ),
                ..NewMessage::default()
            };
            let added = storage.insert_messages(folder, vec![message]).unwrap();
            (folder, added.added.first().unwrap().id)
        };
        let root = crate::test_root_with_extensions(move |extensions| {
            extensions
                .register_slot(
                    SlotId::TitlebarEnd,
                    ExtensionId::new("test.mail-alert"),
                    0,
                    move || {
                        let nav = ensure_nav();
                        on_host_event("open-alert", move |_| {
                            nav.open_message(Some(folder), target);
                        });
                        view()
                    },
                )
                .leak();
        });
        let mut config = EngineConfig {
            viewport: Size::new(px(1200.0), px(850.0)),
            ..EngineConfig::new(root)
        };
        config.data_dir = Some(dir.path().to_owned());
        config.environment.os = Os::MacOs;
        config.environment.idiom = Idiom::Desktop;
        let mut app = Headless::start(config).unwrap();
        app.wait_for("role:tab[Inbox]").unwrap();
        app.press_key("Meta+,").unwrap();
        app.on_dialog(|_| DialogAnswer::Press("Discard changes".to_owned()));

        let dialogs: [(&str, &[&str], &str, &str); 3] = [
            (
                "role:tab[Data]",
                &["role:button[Add rule…]"],
                "label:Older than (days)",
                "45",
            ),
            (
                "role:tab[Security]",
                &["role:button[Advanced]", "role:button[Add keyserver…]"],
                "label:Server address",
                "keys.example.net",
            ),
            (
                "role:tab[Network]",
                &[
                    "role:button[Connection for ada@example.org]",
                    "role:menuitemradio[Custom proxy]",
                ],
                "label:Proxy host",
                "proxy.example.net",
            ),
        ];
        for (section, openers, field, typed) in dialogs {
            for control in [section].iter().chain(openers) {
                app.wait_for(control).unwrap();
                app.press(control).unwrap();
            }
            app.wait_for(field).unwrap();
            app.clear(field).unwrap();
            app.type_text(field, typed).unwrap();
            let asked = app.screen().dialogs().len();

            app.send_host_event("open-alert", nsh_core::JsonValue::Null)
                .unwrap();
            app.wait_for(BODY).unwrap();
            app.press("role:tab[Settings] >> nth=0").unwrap();
            app.wait_for(field).unwrap();
            assert_eq!(app.screen().dialogs().len(), asked, "{section}");
            assert_eq!(
                app.screen().input_text(field).unwrap(),
                Some(typed),
                "{section}"
            );

            app.press_key("Escape").unwrap();
            app.wait_for_gone(field, TIMEOUT).unwrap();
        }
    }

    /// A dialog of one account, held behind the mail, is not closed by
    /// going to the settings of another without a question.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn going_to_another_accounts_settings_asks_about_a_held_dialog() {
        use fluxmail_engine::Storage;
        use fluxmail_proto::{EmailAddress, NewAccount};
        use fluxmail_store_sqlite::SqliteStorage;
        use nsh_core::{
            JsonValue,
            platform::{Idiom, Os},
        };
        use nsh_engine::EngineConfig;
        use nsh_testing::{DialogAnswer, Headless};

        use crate::extensions::SlotId;

        const EDIT_ADA: &str = "role:button[Edit the name and color of ada@example.org]";
        const EDIT_GRACE: &str = "role:button[Edit the name and color of grace@example.org]";
        const NAME: &str = "label:Display name";
        const TYPED: &str = "Ada Lovelace";
        const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

        let dir = tempfile::tempdir().unwrap();
        let [ada, grace] = {
            let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
            [("Ada", "ada@example.org"), ("Grace", "grace@example.org")].map(|(name, address)| {
                storage
                    .insert_account_with_identity(&NewAccount {
                        display_name: name.to_owned(),
                        address: EmailAddress::parse(address).unwrap(),
                    })
                    .unwrap()
                    .0
                    .id
            })
        };
        let root = crate::test_root_with_extensions(move |extensions| {
            extensions
                .register_slot(
                    SlotId::TitlebarEnd,
                    ExtensionId::new("test.account-settings"),
                    0,
                    move || {
                        let nav = ensure_nav();
                        on_host_event("open-mail", move |_| nav.select_mailbox(Mailbox::Inbox));
                        on_host_event("open-ada", move |_| nav.open_account_settings(ada));
                        on_host_event("open-grace", move |_| nav.open_account_settings(grace));
                        view()
                    },
                )
                .leak();
        });
        let mut config = EngineConfig {
            viewport: Size::new(px(1200.0), px(850.0)),
            ..EngineConfig::new(root)
        };
        config.data_dir = Some(dir.path().to_owned());
        config.environment.os = Os::MacOs;
        config.environment.idiom = Idiom::Desktop;
        let mut app = Headless::start(config).unwrap();
        app.wait_for("role:tab[Inbox]").unwrap();
        // No account was picked: the first one shows.
        app.press_key("Meta+,").unwrap();
        app.wait_for("role:tab[Accounts]").unwrap();
        app.press("role:tab[Accounts]").unwrap();
        app.wait_for(EDIT_ADA).unwrap();
        app.press(EDIT_ADA).unwrap();
        app.wait_for(NAME).unwrap();
        app.clear(NAME).unwrap();
        app.type_text(NAME, TYPED).unwrap();

        // Its own account's settings are where the dialog is.
        app.send_host_event("open-mail", JsonValue::Null).unwrap();
        app.wait_for("role:tab[Inbox]").unwrap();
        app.send_host_event("open-ada", JsonValue::Null).unwrap();
        app.wait_for(NAME).unwrap();
        assert!(app.screen().dialogs().is_empty());
        assert_eq!(app.screen().input_text(NAME).unwrap(), Some(TYPED));

        app.send_host_event("open-mail", JsonValue::Null).unwrap();
        app.wait_for("role:tab[Inbox]").unwrap();
        app.on_dialog(|dialog| {
            assert_eq!(dialog.title.as_deref(), Some("Discard your changes?"));
            DialogAnswer::Press("Cancel".to_owned())
        });
        app.send_host_event("open-grace", JsonValue::Null).unwrap();
        assert_eq!(app.screen().dialogs().len(), 1);
        app.press("role:tab[Settings] >> nth=0").unwrap();
        app.wait_for(NAME).unwrap();
        assert_eq!(app.screen().input_text(NAME).unwrap(), Some(TYPED));

        app.send_host_event("open-mail", JsonValue::Null).unwrap();
        app.wait_for("role:tab[Inbox]").unwrap();
        app.on_dialog(|_| DialogAnswer::Press("Discard changes".to_owned()));
        app.send_host_event("open-grace", JsonValue::Null).unwrap();
        app.wait_for(EDIT_GRACE).unwrap();
        app.wait_for_gone(NAME, TIMEOUT).unwrap();
        assert_eq!(app.screen().dialogs().len(), 2);
    }

    /// Off the desktops a message started over another keeps the other's
    /// work under it; one left untouched gives way instead of waiting.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_phone_keeps_the_message_being_written_under_a_new_one() -> Result<(), String> {
        use fluxmail_engine::Storage;
        use fluxmail_proto::{EmailAddress, GmailSettings, NewAccount, ServerSettings};
        use fluxmail_store_sqlite::SqliteStorage;
        use nsh_core::platform::Os;
        use nsh_engine::EngineConfig;
        use nsh_testing::Headless;

        use crate::extensions::SlotId;

        const SUBJECT: &str = "label:Subject";
        const ANOTHER: &str = "role:button[Write another]";
        const ONE_WAITING: &str = "1 more message in progress";

        let dir = tempfile::tempdir().unwrap();
        {
            let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
            let (account, _) = storage
                .insert_account_with_identity(&NewAccount {
                    display_name: "Ada".to_owned(),
                    address: EmailAddress::parse("ada@example.org").unwrap(),
                })
                .unwrap();
            storage
                .set_account_settings(account.id, &ServerSettings::Gmail(GmailSettings::default()))
                .unwrap();
        }
        let root = crate::test_root_with_extensions(|extensions| {
            extensions
                .register_slot(
                    SlotId::ComposeToolbar,
                    ExtensionId::new("test.write-another"),
                    0,
                    || {
                        let nav = ensure_nav();
                        on_host_event("resume-first-draft", move |_| {
                            let first = nav.mobile_compose.with_untracked(|stack| {
                                stack.first().map(|entry| ComposeId(entry.id))
                            });
                            nav.focus_composer(|compose| Some(compose) == first);
                        });
                        nsh_base::button()
                            .child(text("Write another"))
                            .on_press(move || {
                                nav.open_compose(ComposeRequest::NewTo(
                                    "grace@example.org".to_owned(),
                                ));
                            })
                    },
                )
                .leak();
        });
        let mut config = EngineConfig::new(root);
        config.data_dir = Some(dir.path().to_owned());
        config.environment.os = Os::Android;
        let mut app = Headless::start(config).unwrap();
        app.wait_for("label:Search mail")?;

        // A keyboard reaches the composer on a phone too.
        app.press_key("Control+n")?;
        app.wait_for(SUBJECT)?;
        app.type_text(SUBJECT, "First draft")?;

        app.press(ANOTHER)?;
        app.wait_for(ONE_WAITING)?;
        if app.screen().input_text(SUBJECT)? != Some("") {
            return Err("The new message did not start empty".into());
        }

        app.send_host_event("resume-first-draft", nsh_core::JsonValue::Null)?;
        app.wait_for(ONE_WAITING)?;
        if app.screen().input_text(SUBJECT)? != Some("First draft") {
            return Err("The waiting message lost its subject".into());
        }

        // Back to the untouched message: a newer one replaces it rather than
        // piling up behind it.
        app.press("role:button[Switch]")?;
        app.press(ANOTHER)?;
        app.wait_for(ONE_WAITING)?;
        if app.screen().shows("2 more messages in progress") {
            return Err("An untouched message waited instead of giving way".into());
        }

        // Closing it brings back the first, whose work is kept.
        app.press("role:button[Close]")?;
        app.wait_for_gone(ONE_WAITING, std::time::Duration::from_secs(5))?;
        if app.screen().input_text(SUBJECT)? != Some("First draft") {
            return Err("The first message did not come back".into());
        }
        Ok(())
    }

    #[test]
    fn folder_display_name_maps_roles_and_standard_names() {
        let english: std::collections::HashMap<String, String> =
            serde_json::from_str(include_str!("../locales/en.json")).unwrap();
        for role in [
            MailboxRole::Inbox,
            MailboxRole::Drafts,
            MailboxRole::Sent,
            MailboxRole::Archive,
            MailboxRole::Junk,
            MailboxRole::Trash,
            MailboxRole::All,
            MailboxRole::Important,
            MailboxRole::Flagged,
            MailboxRole::Snoozed,
            MailboxRole::Scheduled,
            MailboxRole::Memos,
        ] {
            let key = role_locale_key(role).expect("role should map to locale key");
            assert!(english.contains_key(key), "missing key {key}");
        }
        assert_eq!(standard_name_locale_key("INBOX"), Some("mailbox.inbox"));
        assert_eq!(standard_name_locale_key("All Mail"), Some("mailbox.all"));
        assert_eq!(
            standard_name_locale_key("Deleted Messages"),
            Some("mailbox.trash")
        );
        assert_eq!(
            standard_name_locale_key("Sent Messages"),
            Some("mailbox.sent")
        );
        assert_eq!(standard_name_locale_key("SPAM"), Some("mailbox.junk"));
        assert_eq!(standard_name_locale_key("DRAFT"), Some("mailbox.drafts"));
        assert_eq!(standard_name_locale_key("Work"), None);
    }

    /// A folder vanishing is not the person's navigation: the automatic
    /// fallback to the inbox must keep the workspace page open over it.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_disappearing_folder_keeps_a_mobile_workspace_open() -> Result<(), String> {
        use fluxmail_engine::Storage;
        use fluxmail_proto::{EmailAddress, GmailSettings, NewAccount, ServerSettings};
        use fluxmail_store_sqlite::SqliteStorage;
        use nsh_core::platform::{Idiom, Os};
        use nsh_engine::EngineConfig;
        use nsh_testing::Headless;

        use crate::extensions::WorkspaceRegistration;

        const PROJECTS: &str = "id:pane-sidebar >> text:Projects";
        const PALETTE: &str = "text:Type a command";
        const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

        let dir = tempfile::tempdir().unwrap();
        let (account_id, folder_id) = {
            let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
            let (account, _) = storage
                .insert_account_with_identity(&NewAccount {
                    display_name: "Ada".to_owned(),
                    address: EmailAddress::parse("ada@example.org").unwrap(),
                })
                .unwrap();
            storage
                .set_account_settings(account.id, &ServerSettings::Gmail(GmailSettings::default()))
                .unwrap();
            let folder_id = storage
                .create_local_mailbox(account.id, vec!["Projects".to_owned()], MailboxRole::Other)
                .unwrap()
                .mailbox
                .id;
            (account.id, folder_id)
        };
        let root = crate::test_root_with_extensions(move |extensions| {
            extensions
                .register_slot(
                    crate::extensions::SlotId::SidebarTop,
                    ExtensionId::new("test.select-projects"),
                    0,
                    move || {
                        let nav = ensure_nav();
                        nsh_base::button()
                            .child(text("Select Projects"))
                            .on_press(move || nav.select_folder(folder_id))
                    },
                )
                .leak();
            extensions
                .register_workspace(WorkspaceRegistration::new(
                    ExtensionId::new("test.projects"),
                    "Projects workspace",
                    Icon::Folder,
                    move || {
                        let store = crate::store::use_store();
                        view()
                            .p_4()
                            .gap_2()
                            .child(text(move || {
                                let present = store
                                    .account_folders(account_id)
                                    .iter()
                                    .any(|folder| folder.id == folder_id);
                                if present {
                                    "Folder present"
                                } else {
                                    "Folder gone"
                                }
                            }))
                            .child(nsh_base::button().child(text("Delete folder")).on_press(
                                move || {
                                    store.run_operation(async move {
                                        let _deleted = store.delete_folder(folder_id).await;
                                    });
                                },
                            ))
                    },
                ))
                .leak();
        });
        let mut config = EngineConfig {
            viewport: Size::new(px(390.0), px(844.0)),
            ..EngineConfig::new(root)
        };
        config.data_dir = Some(dir.path().to_owned());
        config.environment.os = Os::Android;
        config.environment.idiom = Idiom::Phone;
        let mut app = Headless::start(config).unwrap();

        // The app opens on the inbox list, the mailboxes in a drawer.
        app.wait_for("label:Search mail")?;
        app.press("role:button[Mailboxes]")?;

        app.wait_for("Select Projects")?;
        app.press("Select Projects")?;
        app.wait_for_gone(PROJECTS, TIMEOUT)?;
        app.press_key("Control+k")?;
        app.wait_for(PALETTE)?;
        app.type_text(PALETTE, "Projects workspace")?;
        app.press("role:option[Projects workspace]")?;
        app.wait_for("Folder present")?;

        app.press("Delete folder")?;
        // The page stays open while the target falls back to the inbox.
        app.wait_for("Folder gone")?;
        app.back()?;
        app.wait_for_gone("Folder gone", TIMEOUT)?;
        // Back on the list the page was pushed over; the drawer shows the
        // inbox chosen.
        app.press("role:button[Mailboxes]")?;
        app.wait_for("id:pane-sidebar >> role:tab[Inbox]")?;
        if !app
            .screen()
            .selected("id:pane-sidebar >> role:tab[Inbox]")?
        {
            return Err("The automatic fallback did not select the inbox".into());
        }
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[component]
    fn ProviderProbe() -> impl IntoElement {
        let store = crate::store::use_store();
        view().child(text(move || {
            if matches!(store.load(), crate::store::Load::Ready) {
                "Store ready"
            } else {
                "Store loading"
            }
        }))
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[component]
    fn ShortcutProbe() -> impl IntoElement {
        let ran = signal(false);
        on_key("mod+w", move |_| ran.set(true));
        view().child(text(move || {
            if ran.get() {
                "Shortcut ran"
            } else {
                "Shortcut idle"
            }
        }))
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[component]
    fn ProviderShell() -> impl IntoElement {
        nsh_core::element::desktop::window().id("main").content(|| {
            crate::app_provider().ephemeral(true).child(
                view()
                    .flex_1()
                    .child(provider_probe())
                    .child(shortcut_probe())
                    .child(crate::welcome_module()),
            )
        })
    }

    /// A provider's children sit under a wide over-page: they must leave the
    /// layout and accessibility tree, and the provider must host the mobile
    /// command palette like the full app shell.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_provider_hides_children_under_wide_pages_and_hosts_mobile_commands() -> Result<(), String>
    {
        use nsh_core::{
            element::Root,
            platform::{Idiom, Os},
        };
        use nsh_engine::EngineConfig;
        use nsh_testing::Headless;

        const PALETTE: &str = "text:Type a command";
        const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

        let dir = tempfile::tempdir().unwrap();
        let mut config = EngineConfig {
            viewport: Size::new(px(1024.0), px(768.0)),
            ..EngineConfig::new(crate::configure_root(Root::of::<ProviderShell>()))
        };
        config.data_dir = Some(dir.path().to_owned());
        config.environment.os = Os::Android;
        config.environment.idiom = Idiom::Pad;
        let mut app = Headless::start(config).unwrap();

        app.wait_for("Store ready")?;
        app.press_key("Control+k")?;
        app.wait_for(PALETTE)?;
        app.press_key("escape")?;
        app.wait_for_gone(PALETTE, TIMEOUT)?;

        // A desktop-only close shortcut is not bound off the desktop, so an
        // extension's own mod+w shortcut still runs.
        app.press_key("Control+w")?;
        app.wait_for("Shortcut ran")?;

        app.press("role:button[Settings]")?;
        app.wait_for("Accent color")?;
        if app.screen().matches("text:Welcome to FluxMail")? {
            return Err("The provider's children stayed under the wide page".into());
        }
        // The section's page goes back to the list of sections, and that to
        // the welcome.
        app.press("role:button[Back]")?;
        app.wait_for("role:button[Appearance]")?;
        app.press("role:button[Back]")?;
        app.wait_for("Welcome to FluxMail")?;
        Ok(())
    }
}
