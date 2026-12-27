//! The rarely needed settings of an account: what its server can do, offered
//! in a menu (desktops) or a list (phones and tablets), and the dialog of
//! each.

use fluxmail_proto::{Account, AccountId, MailboxId, Query, ServerSettings};
use nsh_base::MenuEvent;
use nsh_core::prelude::*;

use super::{
    dkim::dkim_dialog, limits::limits_dialog, mailboxes::mailboxes_dialog, profile::profile_dialog,
    sharing, shell::tool_dialog, sieve::sieve_dialog,
};
use crate::{
    i18n::tr,
    store::{ServerData, Store},
    ui::{self, Icon, Variant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tool {
    /// The list of the ones below it (phones and tablets).
    List,
    Profile,
    Sieve,
    Sharing,
    Limits,
    Mailboxes,
    Dkim,
}

/// A tool as the menu and the list offer it: its glyph and its name's key.
type Entry = (Tool, Icon, &'static str);

const MAILBOXES: Entry = (Tool::Mailboxes, Icon::Inbox, "accounts.mailboxes.title");
const SIEVE: Entry = (Tool::Sieve, Icon::Code, "accounts.sieve.title");
const SHARING: Entry = (Tool::Sharing, Icon::Users, "accounts.sharing.title");
const LIMITS: Entry = (Tool::Limits, Icon::Database, "accounts.limits.title");
const DKIM: Entry = (Tool::Dkim, Icon::ShieldCheck, "accounts.dkim.title");

/// Whether the account's server has a feature; `None` until it answered.
type Offered = Signal<Option<bool>>;

/// What the answers depend on: the server, and the folder it is asked about
/// sharing.
#[derive(Clone, PartialEq)]
struct Asked {
    settings: ServerSettings,
    folder: Option<MailboxId>,
}

/// What only the server can tell, asked when the menu or the list opens and
/// again when the server or the account's folders changed.
#[derive(Clone, Copy)]
struct Support {
    asked: Signal<Option<Asked>>,
    sieve: Offered,
    sharing: Offered,
    limits: Offered,
}

impl Support {
    /// Asks `account`'s server while `wanted` (tracked) holds.
    fn asking(
        store: Store,
        account: ReadSignal<Account>,
        wanted: impl Fn() -> bool + 'static,
    ) -> Self {
        let support = Self {
            asked: signal(None),
            sieve: signal(None),
            sharing: signal(None),
            limits: signal(None),
        };
        effect(move || {
            if !wanted() {
                return;
            }
            let (id, settings) = account.with(|account| (account.id, account.settings.clone()));
            if let Some(settings) = settings {
                let folder = sharing::first_folder(store, id);
                support.ask(store, id, Asked { settings, folder });
            }
        });
        support
    }

    /// Asks whatever `now` leaves open: a new server everything, another
    /// folder only what it can share.
    fn ask(self, store: Store, account: AccountId, now: Asked) {
        let before = self.asked.get_untracked();
        if before.as_ref() == Some(&now) {
            return;
        }
        let same_server = before.is_some_and(|before| before.settings == now.settings);
        self.asked.set(Some(now.clone()));
        let Asked { settings, folder } = now.clone();
        // Only these two protocols have access lists. Without a folder to
        // ask about, whether this server has them is not known yet.
        self.sharing.set(match settings {
            ServerSettings::Imap(_) | ServerSettings::Jmap(_) => None,
            _ => Some(false),
        });
        if let (None, Some(mailbox)) = (self.sharing.get_untracked(), folder) {
            store.run_operation(async move {
                let offered = store.offers(Query::MailboxAcl { account, mailbox }).await;
                // The answer about a server or folder left meanwhile says
                // nothing about this one.
                if self.asked.try_get() == Some(Some(now)) {
                    self.sharing.set(Some(offered));
                }
            });
        }
        if same_server {
            return;
        }
        self.sieve.set(None);
        let server = settings.clone();
        store.run_operation(async move {
            let offered = store.offers(Query::SieveScripts { account }).await;
            if self.still_asks(&server) {
                self.sieve.set(Some(offered));
            }
        });
        // Limits are only set on IMAP servers.
        if !matches!(settings, ServerSettings::Imap(_)) {
            self.limits.set(Some(false));
            return;
        }
        self.limits.set(None);
        store.run_operation(async move {
            let offered = match store.quota_roots(account).await {
                ServerData::Ready(roots) => !roots.is_empty(),
                ServerData::Unsupported => false,
                ServerData::Failed(_) | ServerData::Loading => true,
            };
            if self.still_asks(&settings) {
                self.limits.set(Some(offered));
            }
        });
    }

    /// Whether the answers are still about the server with `settings`;
    /// `false` once the page is gone.
    fn still_asks(self, settings: &ServerSettings) -> bool {
        matches!(self.asked.try_get(), Some(Some(asked)) if asked.settings == *settings)
    }

    /// Whether sharing stays unknown until the folders arrive (tracked).
    fn lacks_folder(self) -> bool {
        self.sharing.get().is_none()
            && self
                .asked
                .with(|asked| asked.as_ref().is_some_and(|asked| asked.folder.is_none()))
    }

    /// Whether an answer is under way (tracked).
    fn pending(self) -> bool {
        self.sieve.get().is_none()
            || self.limits.get().is_none()
            || (self.sharing.get().is_none() && !self.lacks_folder())
    }
}

/// Whether the account has any of the tools. Gmail and Outlook accounts have
/// none: these services filter, share and sign mail in their own settings.
pub(super) fn has_tools(account: &Account) -> bool {
    matches!(
        account.settings,
        Some(ServerSettings::Imap(_) | ServerSettings::Pop3(_) | ServerSettings::Jmap(_))
    )
}

/// The account row's tools on the desktops: a menu of what the account's
/// server can do, each item opening its dialog through `open`.
pub(super) fn tools_menu(
    store: Store,
    account: ReadSignal<Account>,
    open: Signal<Option<Tool>>,
) -> impl IntoElement {
    let shown = signal(false);
    let support = Support::asking(store, account, move || shown.get());
    let jmap =
        move || account.with(|account| matches!(account.settings, Some(ServerSettings::Jmap(_))));
    let any_offered = move || {
        [support.sieve, support.sharing, support.limits]
            .iter()
            .any(|offered| offered.get() == Some(true))
    };
    let item = move |(tool, glyph, label): Entry| {
        ui::menu_item(Some(glyph), tr(label), move || open.set(Some(tool)))
    };
    let offered = move |offered: Offered, entry: Entry| {
        when(move || offered.get() == Some(true), move || item(entry))
    };
    ui::trailing_menu(ui::menu_button(
        ui::ButtonSize::Md,
        tr("accounts.tools.title"),
        tr("accounts.tools.title"),
    ))
    .on_open_change(move |event: &MenuEvent| {
        if let MenuEvent::OpenChange(next, _) = event {
            shown.set(*next);
        }
    })
    .child(when(jmap, move || item(MAILBOXES)))
    .child(when(jmap, ui::menu_separator))
    .child(offered(support.sieve, SIEVE))
    .child(offered(support.sharing, SHARING))
    .child(offered(support.limits, LIMITS))
    .child(when(any_offered, ui::menu_separator))
    .child(item(DKIM))
    .child(when(
        move || support.pending(),
        || ui::loading_banner("accounts.tools.loading"),
    ))
    .child(when(
        move || support.lacks_folder(),
        || {
            view()
                .max_w(px(ui::DIALOG_WIDTH.0 * 0.5))
                .px_2()
                .py_1()
                .child(ui::note(tr("accounts.tools.no_folders")))
        },
    ))
}

/// The dialog `open` names, while it names one. On phones and tablets,
/// closing a tool returns to the list it was opened from.
pub(super) fn tool_host(
    store: Store,
    account: ReadSignal<Account>,
    open: Signal<Option<Tool>>,
) -> impl IntoElement {
    // The desktops' menu asks for itself.
    let support = Support::asking(store, account, move || {
        !is_desktop() && open.get().is_some()
    });
    let close = move || open.set(None);
    let back = move || open.set((!is_desktop()).then_some(Tool::List));
    dynamic(move || {
        let tool = open.get()?;
        let settings = account.with_untracked(|account| account.settings.clone());
        Some(match (tool, settings) {
            (Tool::Profile, _) => profile_dialog(store, account, close).into_element(),
            (Tool::Sieve, _) => sieve_dialog(store, account, back).into_element(),
            (Tool::Sharing, _) => sharing::sharing_dialog(store, account, back).into_element(),
            (Tool::Limits, _) => limits_dialog(store, account, back).into_element(),
            (Tool::Dkim, _) => dkim_dialog(store, account, back).into_element(),
            (Tool::Mailboxes, Some(ServerSettings::Jmap(settings))) => {
                mailboxes_dialog(store, account, settings, back).into_element()
            }
            (Tool::List | Tool::Mailboxes, settings) => {
                list_dialog(account, settings.as_ref(), support, open).into_element()
            }
        })
    })
}

fn list_dialog(
    account: ReadSignal<Account>,
    settings: Option<&ServerSettings>,
    support: Support,
    open: Signal<Option<Tool>>,
) -> impl IntoElement {
    let jmap = matches!(settings, Some(ServerSettings::Jmap(_)));
    let close = move || open.set(None);
    let row = move |(tool, glyph, label): Entry| {
        ui::nav_row(glyph, tr(label)).on_press(move || open.set(Some(tool)))
    };
    let offered = move |offered: Offered, entry: Entry| {
        when(
            move || offered.get() == Some(true),
            move || view().child(row(entry)).child(ui::row_divider()),
        )
    };
    let body = ui::dialog_body()
        .gap_4()
        .child(ui::note(move || {
            account.with(|account| account.address.to_string())
        }))
        .child(ui::group(
            view()
                .child(jmap.then(|| view().child(row(MAILBOXES)).child(ui::row_divider())))
                .child(offered(support.sieve, SIEVE))
                .child(offered(support.sharing, SHARING))
                .child(offered(support.limits, LIMITS))
                .child(row(DKIM)),
        ))
        .child(when(
            move || support.pending(),
            || ui::loading_banner("accounts.tools.loading"),
        ))
        .child(when(
            move || support.lacks_folder(),
            || ui::note(tr("accounts.tools.no_folders")),
        ));
    let footer = ui::dialog_footer(
        view()
            .flex_1()
            .flex_row()
            .justify_end()
            .child(ui::button(Variant::Ghost, tr("common.close")).on_press(close)),
    );
    tool_dialog(
        tr("accounts.tools.title"),
        ui::DIALOG_WIDTH,
        close,
        body,
        footer,
    )
}
