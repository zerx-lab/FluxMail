//! Sharing an account's folders with other people of the same server.
//!
//! What a person may do is changed from the rights the page last read: those
//! this app has no name for stay, and when somebody else changed them
//! meanwhile, the page shows the new ones and has the change confirmed
//! again.

use fluxmail_proto::{
    Account, AccountId, AclEntry, AclRights, Mailbox, MailboxId, MailboxRole, ServerSettings,
    SharingPrincipal,
};
use nsh_core::prelude::*;

use super::{
    guard::{Guard, error_line},
    shell::{server_view, tool_dialog},
};
use crate::{
    i18n::tr,
    store::{AccessRefusal, Message, ServerData, Store, same_rights},
    ui::{self, Icon, Variant},
};

/// The rights of RFC 4314 in the order servers list them.
const LETTERS: &str = "lrswipkxtea";

/// What a person can be allowed, in the words of the custom choice.
const ABILITIES: [(&str, &str); 9] = [
    ("lr", "accounts.sharing.can_read"),
    ("s", "accounts.sharing.can_mark_read"),
    ("w", "accounts.sharing.can_label"),
    ("i", "accounts.sharing.can_add"),
    ("p", "accounts.sharing.can_post"),
    ("te", "accounts.sharing.can_delete"),
    ("k", "accounts.sharing.can_create"),
    ("x", "accounts.sharing.can_remove"),
    ("a", "accounts.sharing.can_manage"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Access {
    View,
    Edit,
    Manage,
    Custom,
}

impl Access {
    fn letters(self) -> &'static str {
        match self {
            Self::View => "lrs",
            Self::Edit => "lrswite",
            Self::Manage | Self::Custom => LETTERS,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::View => "accounts.sharing.view",
            Self::Edit => "accounts.sharing.edit",
            Self::Manage => "accounts.sharing.manage",
            Self::Custom => "accounts.sharing.custom",
        }
    }

    /// The preset that grants `rights`, going by the rights of RFC 4314: a
    /// server may add letters of its own.
    fn of(rights: &str) -> Self {
        let granted = known(rights);
        if granted == "lr" {
            return Self::View;
        }
        [Self::View, Self::Edit, Self::Manage]
            .into_iter()
            .find(|preset| known(preset.letters()) == granted)
            .unwrap_or(Self::Custom)
    }

    /// The rights the preset gives where the server grants `rights`: each
    /// group whole, and none that would give more than the preset says.
    fn granted(self, rights: &AclRights) -> String {
        let allowed = self.letters();
        let groups = rights.optional.iter().filter(|group| {
            let known = known(group);
            !known.is_empty() && known.chars().all(|letter| allowed.contains(letter))
        });
        join(&rights.required, groups.map(String::as_str))
    }
}

/// The letters of RFC 4314 in `rights`, in the servers' order.
fn known(rights: &str) -> String {
    LETTERS
        .chars()
        .filter(|letter| rights.contains(*letter))
        .collect()
}

/// `first` and the letters of `rest`, each once.
fn join<'a>(first: &str, rest: impl Iterator<Item = &'a str>) -> String {
    let mut all = first.to_owned();
    for letter in rest.flat_map(str::chars) {
        if !all.contains(letter) {
            all.push(letter);
        }
    }
    all
}

/// Whether the server lets the person be given `ability` at all.
fn offered(rights: &AclRights, ability: &str) -> bool {
    ability.chars().all(|letter| {
        rights.required.contains(letter)
            || rights.optional.iter().any(|group| group.contains(letter))
    })
}

fn has(granted: &str, ability: &str) -> bool {
    ability.chars().all(|letter| granted.contains(letter))
}

/// `granted` with `ability` given or taken away, along with whatever the
/// server only grants together with it.
fn toggled(rights: &AclRights, granted: &str, ability: &str, on: bool) -> String {
    let mut groups = rights
        .optional
        .iter()
        .filter(|group| ability.chars().any(|letter| group.contains(letter)));
    if on {
        return join(granted, groups.map(String::as_str));
    }
    let gone: String = groups.by_ref().map(String::as_str).collect();
    granted
        .chars()
        .filter(|letter| rights.required.contains(*letter) || !gone.contains(*letter))
        .collect()
}

/// The rights in `current` this app has no name for and the server does not
/// tie to one it has. No choice here changes them.
fn foreign(offers: &AclRights, current: &str) -> String {
    let tied = |letter: char| {
        offers
            .optional
            .iter()
            .any(|group| group.contains(letter) && !known(group).is_empty())
    };
    current
        .chars()
        .filter(|letter| !LETTERS.contains(*letter) && !tied(*letter))
        .collect()
}

/// The rights to end up with when `access` is chosen (`custom` for
/// [`Access::Custom`]) for someone who has `current`; `None` for someone
/// not on the list. The preset they have already changes nothing.
fn wanted(offers: &AclRights, access: Access, custom: &str, current: Option<&str>) -> String {
    let chosen = match (access, current) {
        (Access::Custom, _) => custom.to_owned(),
        (preset, Some(current)) if Access::of(current) == preset => return current.to_owned(),
        (preset, _) => preset.granted(offers),
    };
    let kept = foreign(offers, current.unwrap_or_default());
    join(&chosen, std::iter::once(kept.as_str()))
}

/// What the custom choice starts from: `rights` without the foreign ones,
/// which are added to whatever is chosen.
fn customizable(offers: &AclRights, rights: &str) -> String {
    let kept = foreign(offers, rights);
    rights
        .chars()
        .filter(|letter| !kept.contains(*letter))
        .collect()
}

/// The names of what `rights` allow and `others` do not.
fn gained(rights: &str, others: &str) -> String {
    let names: Vec<String> = ABILITIES
        .into_iter()
        .filter(|(ability, _)| has(rights, ability) && !has(others, ability))
        .map(|(_, label)| nsh_core::t!(label))
        .collect();
    names.join(&nsh_core::t!("accounts.sharing.separator"))
}

/// Whether an entry is the account's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Whose {
    Own,
    Other,
    /// The server names people by IDs and did not say whose this one is.
    Unknown,
}

impl Whose {
    /// What to say before the entry loses the right to manage the folder.
    fn warning(self) -> Option<&'static str> {
        match self {
            Self::Own => Some("accounts.sharing.lose_own_hint"),
            Self::Unknown => Some("accounts.sharing.lose_unknown_hint"),
            Self::Other => None,
        }
    }
}

/// Whether `name` is one of the names in `own`. Servers of one domain often
/// leave it out.
fn is_own(own: &[String], name: &str) -> bool {
    own.iter().any(|own| {
        own.eq_ignore_ascii_case(name)
            || own
                .split_once('@')
                .is_some_and(|(local, _)| local.eq_ignore_ascii_case(name))
    })
}

#[derive(Clone, PartialEq)]
enum Mode {
    /// The people a folder is shared with.
    People,
    /// Whom to share it with.
    Pick,
    /// What the person with this identifier may do.
    Person(String),
}

#[derive(Clone, Copy)]
struct Panel {
    store: Store,
    account: AccountId,
    folder: Signal<Option<MailboxId>>,
    mode: Signal<Mode>,
    people: Signal<ServerData<Vec<AclEntry>>>,
    /// Whether the server lists whom to share with (JMAP) and names them by
    /// IDs; on others people are known by their user names.
    lists: bool,
    principals: Signal<ServerData<Vec<SharingPrincipal>>>,
    /// The names the account itself goes by.
    own: Stored<Vec<String>>,
    dirty: Signal<bool>,
    busy: Signal<bool>,
    error: Signal<Option<Message>>,
}

impl Panel {
    /// Reads who has access; an answer for a folder left meanwhile is
    /// dropped.
    fn load(self) {
        let Some(folder) = self.folder.get_untracked() else {
            return;
        };
        self.people.set(ServerData::Loading);
        self.store.run_operation(async move {
            let answer = self.store.folder_access(self.account, folder).await;
            if self.folder.try_get() == Some(Some(folder)) {
                self.people.set(answer);
            }
        });
    }

    /// Reads whom the server offers to share with, where it lists them.
    fn load_principals(self) {
        if !self.lists {
            return;
        }
        self.principals.set(ServerData::Loading);
        self.store.run_operation(async move {
            let answer = self.store.sharing_principals(self.account).await;
            self.principals.try_set(answer);
        });
    }

    /// The rights `identifier` has as last read (tracked); `None` when they
    /// are not on the list.
    fn rights(self, identifier: &str) -> Option<String> {
        self.people.with(|people| match people {
            ServerData::Ready(entries) => entries
                .iter()
                .find(|entry| entry.identifier == identifier)
                .map(|entry| entry.rights.clone()),
            _ => None,
        })
    }

    /// The rights of `identifier` no letter stands for, as last read
    /// (tracked).
    fn others(self, identifier: &str) -> Vec<String> {
        self.people.with(|people| match people {
            ServerData::Ready(entries) => entries
                .iter()
                .find(|entry| entry.identifier == identifier)
                .map(|entry| entry.others.clone())
                .unwrap_or_default(),
            _ => Vec::new(),
        })
    }

    /// Reads `f` of the listed person `identifier` stands for (tracked).
    fn principal<T>(self, identifier: &str, f: impl FnOnce(&SharingPrincipal) -> T) -> Option<T> {
        self.principals.with(|principals| match principals {
            ServerData::Ready(principals) => principals
                .iter()
                .find(|principal| principal.id == identifier)
                .map(f),
            _ => None,
        })
    }

    /// Whose entry `identifier` is (tracked).
    fn whose(self, identifier: &str) -> Whose {
        let own = self.own.get();
        let is_mine = if self.lists {
            self.principal(identifier, |principal| {
                principal
                    .email
                    .as_deref()
                    .is_some_and(|email| own.iter().any(|own| own.eq_ignore_ascii_case(email)))
            })
        } else {
            Some(is_own(&own, identifier))
        };
        match is_mine {
            Some(true) => Whose::Own,
            Some(false) => Whose::Other,
            None => Whose::Unknown,
        }
    }

    fn show(self, mode: Mode) {
        batch(|| {
            self.dirty.set(false);
            self.error.set(None);
            self.mode.set(mode);
        });
    }

    /// The name of whom `identifier` stands for (tracked).
    fn name(self, identifier: &str) -> String {
        let name = self
            .principal(identifier, principal_name)
            .unwrap_or_else(|| identifier.to_owned());
        if self.whose(identifier) == Whose::Own {
            nsh_core::t!("accounts.sharing.you", name = name)
        } else {
            name
        }
    }

    /// The name of `identifier` and what they may do with `rights`.
    fn entry(self, identifier: &str, rights: &str) -> String {
        nsh_core::t!(
            "accounts.sharing.entry",
            name = self.name(identifier),
            access = nsh_core::t!(Access::of(rights).label())
        )
    }

    /// Runs a change, then shows the people again.
    fn change(self, change: impl Future<Output = Result<bool, AccessRefusal>> + 'static) {
        if self.busy.get_untracked() {
            return;
        }
        batch(|| {
            self.busy.set(true);
            self.error.set(None);
        });
        self.store.run_operation(async move {
            let result = change.await;
            let open = self.busy.try_set(false);
            match result {
                Ok(true) if open => {
                    self.show(Mode::People);
                    self.load();
                }
                Ok(_) => {}
                Err(refusal) if open => batch(|| {
                    if let Some(now) = refusal.now {
                        self.people.set(ServerData::Ready(now));
                    }
                    self.error.set(Some(refusal.message));
                }),
                Err(refusal) => self.store.report("notifications.sharing", refusal.message),
            }
        });
    }
}

fn principal_name(principal: &SharingPrincipal) -> String {
    match &principal.email {
        Some(email) if principal.name.is_empty() => email.clone(),
        Some(email) => format!("{} ({email})", principal.name),
        None if principal.name.is_empty() => principal.id.clone(),
        None => principal.name.clone(),
    }
}

fn folder_label(folder: &Mailbox) -> String {
    folder.path.join(" / ")
}

/// The folder the sharing starts at (tracked), and whether the server can
/// share it.
pub(super) fn first_folder(store: Store, account: AccountId) -> Option<MailboxId> {
    let folders = store.account_folders(account);
    folders
        .iter()
        .filter(|folder| folder.selectable)
        .find(|folder| folder.role == MailboxRole::Inbox)
        .or_else(|| folders.iter().find(|folder| folder.selectable))
        .map(|folder| folder.id)
}

pub(super) fn sharing_dialog(
    store: Store,
    account: ReadSignal<Account>,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let (id, lists, own) = account.with_untracked(|account| {
        let settings = account.settings.as_ref();
        let own = settings
            .and_then(ServerSettings::username)
            .map(str::to_owned)
            .into_iter()
            .chain([account.address.to_string()])
            .collect();
        let lists = matches!(settings, Some(ServerSettings::Jmap(_)));
        (account.id, lists, own)
    });
    let error = signal(None);
    let panel = Panel {
        store,
        account: id,
        folder: signal(untracked(|| first_folder(store, id))),
        mode: signal(Mode::People),
        people: signal(ServerData::Loading),
        lists,
        principals: signal(ServerData::Loading),
        own: stored(own),
        dirty: signal(false),
        busy: signal(false),
        error,
    };
    let guard = Guard::new(error);
    guard.hold(move || panel.dirty.get(), move || panel.busy.get());
    panel.load();
    panel.load_principals();
    // Escape and the close button step back to the people first.
    let dismiss = move || {
        if panel.busy.get_untracked() {
            return;
        }
        let nested = panel.mode.with_untracked(|mode| *mode != Mode::People);
        guard.leave(panel.dirty.get_untracked(), move || {
            if nested {
                panel.show(Mode::People);
            } else {
                close();
            }
        });
    };
    let body = ui::dialog_body().gap_4().child(dynamic(move || {
        ui::cross_fade(match panel.mode.get() {
            Mode::People => people(panel).into_element(),
            Mode::Pick => pick(panel).into_element(),
            Mode::Person(identifier) => person(panel, identifier).into_element(),
        })
    }));
    let footer = ui::dialog_footer(
        view().flex_1().gap_2().child(error_line(error)).child(
            view().flex_row().justify_end().child(
                ui::button(Variant::Ghost, move || {
                    if panel.mode.with(|mode| *mode == Mode::People) {
                        nsh_core::t!("common.close")
                    } else {
                        nsh_core::t!("nav.back")
                    }
                })
                .disabled(move || panel.busy.get())
                .on_press(dismiss),
            ),
        ),
    );
    tool_dialog(
        tr("accounts.sharing.title"),
        ui::DIALOG_WIDTH,
        dismiss,
        body,
        footer,
    )
}

fn folder_menu(panel: Panel) -> impl IntoElement {
    let folders = move || panel.store.account_folders(panel.account);
    let current = move || {
        let id = panel.folder.get();
        folders()
            .iter()
            .find(|folder| Some(folder.id) == id)
            .map(folder_label)
            .unwrap_or_default()
    };
    let trigger = ui::menu_button(ui::ButtonSize::Md, current, move || {
        nsh_core::t!("accounts.sharing.folder", folder = current())
    })
    // A change under way answers for the folder it was made in.
    .disabled(move || panel.busy.get());
    let items = untracked(folders)
        .into_iter()
        .filter(|folder| folder.selectable)
        .map(move |folder| {
            let id = folder.id;
            let label = folder_label(&folder);
            ui::check_menu_item(
                move || label.clone(),
                move || panel.folder.get() == Some(id),
                move || {
                    panel.folder.set(Some(id));
                    panel.load();
                },
            )
        })
        .collect::<Vec<_>>();
    ui::menu(trigger, false).children(items)
}

fn people(panel: Panel) -> impl IntoElement {
    view()
        .gap_4()
        .child(ui::note(tr("accounts.sharing.hint")))
        .child(folder_menu(panel))
        .child(server_view(
            move || panel.people.get(),
            "accounts.sharing.loading",
            "accounts.sharing.failed",
            move || panel.load(),
            move |entries| {
                let nobody = entries.is_empty();
                let mut rows = Vec::with_capacity(entries.len());
                for entry in entries {
                    if !rows.is_empty() {
                        rows.push(ui::row_divider().into_element());
                    }
                    rows.push(entry_row(panel, entry).into_element());
                }
                view()
                    .gap_3()
                    .child(nobody.then(|| ui::note(tr("accounts.sharing.nobody"))))
                    .child((!nobody).then(|| ui::group(view().children(rows))))
                    .child(
                        ui::icon_label_button(
                            Variant::Outline,
                            Icon::Plus,
                            tr("accounts.sharing.add"),
                        )
                        .self_start()
                        .disabled(move || panel.busy.get())
                        .on_press(move || panel.show(Mode::Pick)),
                    )
            },
        ))
}

/// Who has access and how much; it opens what they may do. An entry that
/// takes rights away (`-name`) can only be removed.
fn entry_row(panel: Panel, entry: AclEntry) -> impl IntoElement {
    let AclEntry {
        identifier, rights, ..
    } = entry;
    let shown = identifier.clone();
    let label = move || match shown.strip_prefix('-') {
        Some(denied) => nsh_core::t!("accounts.sharing.denied", name = panel.name(denied)),
        None => panel.entry(&shown, &rights),
    };
    ui::nav_row(Icon::Account, label)
        .disabled(move || panel.busy.get())
        .on_press(move || {
            if identifier.starts_with('-') {
                remove(panel, identifier.clone());
            } else {
                panel.show(Mode::Person(identifier.clone()));
            }
        })
}

/// Asks, then takes `identifier` off the folder's list.
fn remove(panel: Panel, identifier: String) {
    let Some(folder) = panel.folder.get_untracked() else {
        return;
    };
    let (title, seen, whose) = untracked(|| {
        (
            nsh_core::t!(
                "accounts.sharing.remove_title",
                name = panel.name(&identifier)
            ),
            panel.rights(&identifier).unwrap_or_default(),
            panel.whose(&identifier),
        )
    });
    let hint = whose
        .warning()
        .filter(|_| seen.contains('a') && !identifier.starts_with('-'))
        .unwrap_or("accounts.sharing.remove_hint");
    panel.change(async move {
        let agreed = ui::confirm_destructive(title, hint, "accounts.sharing.remove").await?;
        if agreed {
            panel
                .store
                .remove_folder_access(panel.account, folder, identifier, seen)
                .await?;
        }
        Ok(agreed)
    });
}

/// Whom to share with. Someone who has access already opens with it.
fn pick(panel: Panel) -> impl IntoElement {
    if panel.lists {
        pick_listed(panel).into_element()
    } else {
        pick_named(panel).into_element()
    }
}

fn pick_named(panel: Panel) -> impl IntoElement {
    let name = signal(String::new());
    let go_on = move || {
        let identifier = name.with_untracked(|name| name.trim().to_owned());
        if identifier.is_empty() || identifier.starts_with('-') {
            panel
                .error
                .set(Some(Message::Label("accounts.sharing.name_missing")));
            return;
        }
        // Servers take a user name in any case but list it in one.
        let listed = panel.people.with_untracked(|people| match people {
            ServerData::Ready(entries) => entries
                .iter()
                .find(|entry| entry.identifier.eq_ignore_ascii_case(&identifier))
                .map(|entry| entry.identifier.clone()),
            _ => None,
        });
        panel.show(Mode::Person(listed.unwrap_or(identifier)));
    };
    view()
        .gap_3()
        .child(
            ui::text_field("accounts.sharing.name", name)
                .email()
                .auto_focus()
                .on_edit(move || panel.error.set(None))
                .on_submit(go_on),
        )
        .child(ui::note(tr("accounts.sharing.name_hint")))
        .child(
            ui::button(Variant::Primary, tr("accounts.sharing.continue"))
                .self_start()
                .on_press(go_on),
        )
}

fn pick_listed(panel: Panel) -> impl IntoElement {
    server_view(
        move || panel.principals.get(),
        "accounts.sharing.people_loading",
        "accounts.sharing.people_failed",
        move || panel.load_principals(),
        move |principals| {
            if principals.is_empty() {
                return ui::note(tr("accounts.sharing.people_none")).into_element();
            }
            let mut rows = Vec::with_capacity(principals.len() * 2);
            for SharingPrincipal { id, .. } in principals {
                if !rows.is_empty() {
                    rows.push(ui::row_divider().into_element());
                }
                let shown = id.clone();
                let label = move || match panel.rights(&shown) {
                    Some(rights) => panel.entry(&shown, &rights),
                    None => panel.name(&shown),
                };
                rows.push(
                    ui::nav_row(Icon::Account, label)
                        .on_press(move || panel.show(Mode::Person(id.clone())))
                        .into_element(),
                );
            }
            view()
                .gap_3()
                .child(ui::note(tr("accounts.sharing.pick")))
                .child(ui::group(view().children(rows)))
                .into_element()
        },
    )
}

/// What `identifier` may do in the folder.
fn person(panel: Panel, identifier: String) -> impl IntoElement {
    let folder = panel.folder.get_untracked();
    let identifier = stored(identifier);
    let offers = signal(ServerData::<AclRights>::Loading);
    let load = move || {
        let Some(folder) = folder else { return };
        offers.set(ServerData::Loading);
        panel.store.run_operation(async move {
            let answer = panel
                .store
                .folder_access_rights(panel.account, folder, identifier.get())
                .await;
            offers.try_set(answer);
        });
    };
    load();
    view()
        .gap_4()
        .child(ui::caption(move || panel.name(&identifier.get())))
        .child(server_view(
            move || offers.get(),
            "accounts.sharing.rights_loading",
            "accounts.sharing.rights_failed",
            load,
            move |offers| rights_form(panel, folder, identifier, offers),
        ))
}

/// What saving would change: `before` and `after` are the rights.
fn change_lines(name: String, before: &str, after: &str) -> impl IntoElement + use<> {
    let (from, to) = (Access::of(before), Access::of(after));
    let mut lines = vec![nsh_core::t!(
        "accounts.sharing.change",
        name = name,
        before = nsh_core::t!(from.label()),
        after = nsh_core::t!(to.label())
    )];
    // The presets speak for themselves.
    if from == to || from == Access::Custom || to == Access::Custom {
        let more = gained(after, before);
        if !more.is_empty() {
            lines.push(nsh_core::t!("accounts.sharing.change_adds", rights = more));
        }
        let less = gained(before, after);
        if !less.is_empty() {
            lines.push(nsh_core::t!("accounts.sharing.change_takes", rights = less));
        }
    }
    view()
        .gap_1()
        .children(lines.into_iter().map(ui::note).collect::<Vec<_>>())
}

fn rights_form(
    panel: Panel,
    folder: Option<MailboxId>,
    identifier: Stored<String>,
    offers: AclRights,
) -> impl IntoElement {
    // The rights as last read: a refused save reads them again.
    let current = move || panel.rights(&identifier.get());
    let start = untracked(current);
    let access = signal(start.as_deref().map_or(Access::View, Access::of));
    let custom = signal(customizable(&offers, &start.unwrap_or_default()));
    let offers = stored(offers);
    let next = move || {
        custom.with(|custom| wanted(&offers.get(), access.get(), custom, current().as_deref()))
    };
    let shared = move || current().is_some();
    let changes = move || current().is_none_or(|current| !same_rights(&current, &next()));
    let unnamed = move || {
        let mut rights = foreign(&offers.get(), &current().unwrap_or_default());
        // The older names of rights that are listed too (RFC 4314 2.1.1).
        rights.retain(|letter| !matches!(letter, 'c' | 'd'));
        let mut names = panel.others(&identifier.get());
        if !rights.is_empty() {
            names.insert(0, rights);
        }
        names.join(&nsh_core::t!("accounts.sharing.separator"))
    };
    let locked = move || panel.busy.get();
    let edited = move || {
        batch(|| {
            panel.dirty.set(true);
            panel.error.set(None);
        });
    };
    let presets = [Access::View, Access::Edit, Access::Manage, Access::Custom]
        .into_iter()
        .map(|preset| ui::option(preset, preset.label()))
        .collect();
    let choice = ui::choice(
        "accounts.sharing.access",
        presets,
        move || access.get(),
        move |picked| {
            batch(|| {
                // Custom starts from the preset it was opened on.
                if picked == Access::Custom && access.get_untracked() != Access::Custom {
                    custom.set(customizable(&offers.get(), &untracked(next)));
                }
                access.set(picked);
            });
            edited();
        },
    )
    .stacked()
    .disabled(locked);
    let save = move || {
        let Some(folder) = folder else { return };
        let identifier = identifier.get();
        let (seen, rights) = untracked(|| (current().unwrap_or_default(), next()));
        if known(&rights).is_empty() {
            panel
                .error
                .set(Some(Message::Label("accounts.sharing.nothing_allowed")));
            return;
        }
        let (title, whose) = untracked(|| {
            let name = panel.name(&identifier);
            (
                nsh_core::t!("accounts.sharing.lose_title", name = name),
                panel.whose(&identifier),
            )
        });
        let warning = whose
            .warning()
            .filter(|_| seen.contains('a') && !rights.contains('a'));
        panel.change(async move {
            if let Some(warning) = warning
                && !ui::confirm_destructive(title, warning, "accounts.sharing.lose").await?
            {
                return Ok(false);
            }
            panel
                .store
                .change_folder_access(panel.account, folder, identifier, seen, rights)
                .await?;
            Ok(true)
        });
    };
    view()
        .gap_4()
        .child(choice)
        .child(when(
            move || access.get() == Access::Custom,
            move || {
                let switches = offers.get();
                let rows = ABILITIES
                    .into_iter()
                    .filter(|(ability, _)| offered(&switches, ability))
                    .map(|(ability, label)| {
                        let fixed = has(&switches.required, ability);
                        let switches = switches.clone();
                        ui::switch_row(
                            label,
                            None,
                            move || custom.with(|granted| has(granted, ability)),
                            move |on| {
                                custom.update(|granted| {
                                    *granted = toggled(&switches, granted, ability, on);
                                });
                                edited();
                            },
                        )
                        .disabled(move || fixed || locked())
                    })
                    .collect::<Vec<_>>();
                ui::cross_fade(view().gap_1().children(rows))
            },
        ))
        .child(when(
            move || !unnamed().is_empty(),
            move || {
                ui::note(move || {
                    nsh_core::t!("accounts.sharing.unknown_rights", rights = unnamed())
                })
            },
        ))
        .child(when(
            move || shared() && changes(),
            move || {
                ui::cross_fade(view().child(dynamic(move || {
                    let name = panel.name(&identifier.get());
                    Some(change_lines(name, &current()?, &next()))
                })))
            },
        ))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .gap_2()
                .child(
                    ui::button(Variant::Primary, move || {
                        if shared() {
                            nsh_core::t!("accounts.sharing.save")
                        } else {
                            nsh_core::t!("accounts.sharing.share")
                        }
                    })
                    .busy(locked)
                    .disabled(move || locked() || !changes())
                    .on_press(save),
                )
                .child(when(shared, move || {
                    ui::icon_label_button(
                        Variant::Danger,
                        Icon::Trash,
                        tr("accounts.sharing.remove"),
                    )
                    .disabled(locked)
                    .on_press(move || remove(panel, identifier.get()))
                })),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rights(required: &str, optional: &[&str]) -> AclRights {
        AclRights {
            required: required.to_owned(),
            optional: optional.iter().map(|&group| group.to_owned()).collect(),
        }
    }

    const JMAP: [&str; 9] = ["lr", "s", "w", "i", "p", "k", "x", "te", "a"];

    #[test]
    fn rights_a_server_lists_are_recognized_as_a_preset() {
        for (listed, access) in [
            ("lr", Access::View),
            ("lrs", Access::View),
            ("lrswite", Access::Edit),
            ("lrswitecd", Access::Edit),
            ("lrswipkxtea", Access::Manage),
            ("lrswipkxtecda", Access::Manage),
            ("l", Access::Custom),
            ("lrsp", Access::Custom),
        ] {
            assert_eq!(Access::of(listed), access, "{listed}");
        }
    }

    #[test]
    fn a_preset_gives_whole_groups_and_never_more_than_it_says() {
        let jmap = rights("", &JMAP);
        assert_eq!(Access::View.granted(&jmap), "lrs");
        assert_eq!(Access::Edit.granted(&jmap), "lrswite");
        assert_eq!(known(&Access::Manage.granted(&jmap)), LETTERS);
        // A server that ties deleting mail to deleting the folder.
        let coarse = rights("l", &["r", "s", "w", "i", "xte", "a"]);
        assert_eq!(Access::Edit.granted(&coarse), "lrswi");
    }

    #[test]
    fn rights_without_a_name_here_outlast_every_choice() {
        let server = rights("", &["l", "r", "s", "w", "i", "te", "a9", "0"]);
        let chosen = |access, current| wanted(&server, access, "lr", current);
        // The preset someone has already is no change, "s" or not.
        assert_eq!(chosen(Access::View, Some("lr0")), "lr0");
        assert_eq!(chosen(Access::Edit, Some("lr0")), "lrswite0");
        assert_eq!(chosen(Access::Custom, Some("lrs0")), "lr0");
        assert_eq!(chosen(Access::View, None), "lrs");
        // One the server ties to a right with a name goes with that right.
        assert_eq!(chosen(Access::View, Some("lrsa90")), "lrs0");
        assert_eq!(customizable(&server, "lrsa90"), "lrsa9");
    }

    #[test]
    fn the_accounts_own_entry_is_known_with_or_without_its_domain() {
        let own = ["ann@example.net".to_owned()];
        assert!(is_own(&own, "Ann@example.net"));
        assert!(is_own(&own, "ann"));
        for other in ["ann@example.org", "anna", "", "example.net"] {
            assert!(!is_own(&own, other), "{other}");
        }
    }

    #[test]
    fn custom_rights_change_with_whatever_the_server_ties_to_them() {
        let coarse = rights("l", &["r", "xte"]);
        assert_eq!(toggled(&coarse, "lr", "te", true), "lrxte");
        assert_eq!(toggled(&coarse, "lrxte", "x", false), "lr");
        assert_eq!(toggled(&coarse, "lr", "lr", false), "l");
        assert!(!offered(&coarse, "a"));
    }
}
