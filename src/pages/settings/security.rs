//! The settings' security section: the person's keys, their correspondents'
//! keys, who may load remote content, and the expert trust settings.

mod add;
mod advanced;
mod create;
mod detail;
mod files;
mod find;
mod remote;
mod transfer;

use std::rc::Rc;

use fluxmail_proto::{CryptoScheme, Directory, KeyId, KeyInfo, KeyPublication, Keyserver};
use nsh_base::ButtonElement;
use nsh_core::prelude::*;

use crate::{
    extensions::{SurfaceId, ensure_extensions},
    i18n::tr,
    nav::{Nav, Tab, ensure_nav},
    pages::accounts::guard::hold_settings,
    store::{Message, Store, security::Feed, use_store},
    ui::{self, ButtonSize, Icon, KeyTone, ModalPlacement, Variant},
};

/// A row of a virtual list here, and how many show before it scrolls.
const ROW_HEIGHT: f32 = 56.0;
const SHOWN_ROWS: u16 = 6;

/// The dialog over the section.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sheet {
    Key(KeyId),
    New { import: bool },
    Find,
    Transfer,
    Authority,
    Directory,
    Keyserver,
}

#[derive(Clone, Copy)]
struct Scope {
    store: Store,
    nav: Nav,
    /// The section's: confirmations outlive the control that asked.
    owner: Owner,
    keys: Feed<Vec<Rc<KeyInfo>>>,
    keyservers: Feed<Vec<Keyserver>>,
    directories: Feed<Vec<Directory>>,
    publications: Feed<Vec<KeyPublication>>,
    sheet: Signal<Option<Sheet>>,
    confirming: Stored<bool>,
}

impl Scope {
    fn open(self, sheet: Sheet) {
        self.sheet.set(Some(sheet));
    }

    fn close(self) {
        self.sheet.try_set(None);
    }

    /// Asks before `then`, which destroys something or loses edits.
    fn confirm(
        self,
        title: String,
        detail: &'static str,
        action: &'static str,
        then: impl FnOnce() + 'static,
    ) {
        if self.confirming.replace(true) {
            return;
        }
        self.owner.run(|| {
            spawn(async move {
                let answer = ui::confirm_destructive(title, detail, action).await;
                self.confirming.replace(false);
                match answer {
                    Ok(true) => then(),
                    Ok(false) => {}
                    Err(error) => self.store.report("security.failed", error),
                }
            });
        });
    }

    /// Runs `then` at once, or after the person agrees to lose what they
    /// typed.
    fn leave(self, dirty: bool, then: impl FnOnce() + 'static) {
        if dirty {
            self.confirm(
                nsh_core::t!("rules.discard.title"),
                "rules.discard.detail",
                "rules.discard.action",
                then,
            );
        } else {
            then();
        }
    }

    /// Keeps the open dialog behind another tab while `dirty` (tracked)
    /// holds, and asks as [`leave`](Self::leave) does before the settings
    /// close around it.
    fn hold(self, dirty: impl Fn() -> bool + 'static) {
        hold_settings(dirty, move |then| self.leave(true, then));
    }

    /// A change made from a row, whose failure is a notification: the row
    /// has no place for it, and may be gone.
    fn act(self, task: impl Future<Output = Result<(), Message>> + 'static) {
        self.store.run_operation(async move {
            if let Err(message) = task.await {
                self.store.report("security.failed", message);
            }
        });
    }
}

/// The passphrases and secret keys typed into one dialog. They go when an
/// operation fails, when the person turns to another task, and when the
/// dialog closes, even while its operation still runs.
#[derive(Clone, Copy)]
struct Secrets(Stored<Rc<dyn Fn()>>);

impl Secrets {
    fn new() -> Self {
        Self(stored(Rc::new(|| {}) as Rc<dyn Fn()>))
    }

    /// `wipe` clears them. It also runs as the dialog goes, when a signal
    /// may be gone already: it must use `try_set`.
    fn guard(self, wipe: impl Fn() + 'static) {
        let wipe: Rc<dyn Fn()> = Rc::new(wipe);
        self.0.replace(Rc::clone(&wipe));
        cleanup(move || wipe());
    }

    fn wipe(self) {
        if let Some(wipe) = self.0.try_with(|wipe| Rc::clone(wipe)) {
            wipe();
        }
    }
}

/// One dialog's operation: never two at once, its outcome beside the
/// buttons. A change goes on when the person turns to another step or closes
/// the dialog. Its outcome is a notification then, and touches nothing of
/// what they turned to.
#[derive(Clone, Copy)]
struct Work {
    store: Store,
    busy: Signal<bool>,
    /// The step that started the operation is still the one shown.
    here: Signal<bool>,
    error: Signal<Option<Message>>,
    notice: Signal<Option<&'static str>>,
    secrets: Secrets,
}

impl Work {
    fn new(store: Store) -> Self {
        Self {
            store,
            busy: signal(false),
            here: signal(false),
            error: signal(None),
            notice: signal(None),
            secrets: Secrets::new(),
        }
    }

    fn clear(self) {
        batch(|| {
            self.error.set(None);
            self.notice.set(None);
        });
    }

    /// The person turns to another step: what still runs is not of it.
    fn turn(self) {
        self.clear();
        self.here.set(false);
    }

    /// Shows a problem found before anything was sent.
    fn refuse(self, message: Message) {
        self.clear();
        self.error.set(Some(message));
    }

    /// `done` changes the step that asked, and runs only while it is shown.
    fn run<T: 'static>(
        self,
        task: impl Future<Output = Result<T, Message>> + 'static,
        done: impl FnOnce(T) + 'static,
    ) {
        self.run_telling(task, |_| None, done);
    }

    /// [`run`](Self::run) for a task that says so when it is done, with the
    /// text `told` picks.
    fn run_telling<T: 'static>(
        self,
        task: impl Future<Output = Result<T, Message>> + 'static,
        told: impl FnOnce(&T) -> Option<&'static str> + 'static,
        done: impl FnOnce(T) + 'static,
    ) {
        if self.busy.get_untracked() {
            return;
        }
        self.clear();
        self.busy.set(true);
        self.here.set(true);
        self.store.run_operation(async move {
            let result = task.await;
            let here = self.busy.try_set(false) && self.here.try_get() == Some(true);
            match result {
                Ok(value) => {
                    let notice = told(&value);
                    if here {
                        done(value);
                        if notice.is_some() {
                            self.notice.try_set(notice);
                        }
                    } else if let Some(notice) = notice {
                        self.store.notifications().done(nsh_core::t!(notice));
                    }
                }
                Err(message) if here => {
                    self.secrets.wipe();
                    self.error.try_set(Some(message));
                }
                Err(message) => self.store.report("security.failed", message),
            }
        });
    }

    /// [`run`](Self::run) for a task with nothing to change but what it says.
    fn run_notice(
        self,
        notice: &'static str,
        task: impl Future<Output = Result<(), Message>> + 'static,
    ) {
        self.run_telling(task, move |()| Some(notice), |()| {});
    }

    /// Whether it runs now (tracked), as the text fields take it.
    fn locks(self) -> impl Fn() -> bool + Copy + 'static {
        move || self.busy.get()
    }

    fn settled(self) -> bool {
        self.error.with(Option::is_some) || self.notice.with(Option::is_some)
    }

    fn outcome(self) -> impl IntoElement {
        dynamic(move || {
            if self.error.with(Option::is_some) {
                return Some(
                    ui::inline_error(move || {
                        self.error
                            .with(|error| error.as_ref().map(Message::text).unwrap_or_default())
                    })
                    .into_element(),
                );
            }
            self.notice
                .get()
                .map(|notice| ui::cross_fade(ui::note(tr(notice))).into_element())
        })
    }
}

/// Two entries of a new passphrase, which must agree: a typo would lock the
/// person out.
#[derive(Clone, Copy)]
struct NewPassphrase {
    first: Signal<String>,
    again: Signal<String>,
}

impl NewPassphrase {
    fn new() -> Self {
        Self {
            first: signal(String::new()),
            again: signal(String::new()),
        }
    }

    fn typed(self) -> bool {
        self.first.with(|text| !text.is_empty()) || self.again.with(|text| !text.is_empty())
    }

    fn clear(self) {
        self.first.try_set(String::new());
        self.again.try_set(String::new());
    }

    fn value(self) -> Result<String, Message> {
        let first = self.first.get_untracked();
        if first.is_empty() {
            Err(Message::Label("security.passphrase.empty"))
        } else if self.again.with_untracked(|again| *again != first) {
            Err(Message::Label("security.passphrase.mismatch"))
        } else {
            Ok(first)
        }
    }

    fn first_field(self, label: &'static str) -> impl IntoElement {
        ui::text_field(label, self.first).masked().inline()
    }

    fn again_field(self) -> impl IntoElement {
        ui::text_field("security.passphrase.again", self.again)
            .masked()
            .inline()
    }

    /// `form` with both entries as its next rows.
    fn rows(self, form: ui::Form, label: &'static str) -> ui::Form {
        form.row(self.first_field(label)).row(self.again_field())
    }
}

/// What a typed field holds, when it holds something.
fn entered(field: Signal<String>) -> Option<String> {
    field.with_untracked(|text| (!text.is_empty()).then(|| text.clone()))
}

pub(super) fn security_settings_surface() -> impl IntoElement {
    ensure_extensions().render_surface(SurfaceId::SETTINGS_SECURITY, security_settings_view)
}

fn security_settings_view() -> impl IntoElement {
    let store = use_store();
    let scope = Scope {
        store,
        nav: ensure_nav(),
        owner: Owner::current(),
        keys: store.watch_keys(),
        keyservers: store.watch_keyservers(),
        directories: store.watch_directories(),
        publications: store.watch_key_publications(),
        sheet: signal(None),
        confirming: stored(false),
    };
    view()
        .gap_6()
        .child(ui::section(tr("security.mine.title"), my_keys(scope)))
        .child(ui::section(
            tr("security.contacts.title"),
            contact_keys(scope),
        ))
        .child(ui::section(
            tr("security.remote.title"),
            remote::content(scope),
        ))
        .child(advanced::content(scope))
        .child(dynamic(move || {
            let sheet = scope.sheet.get();
            untracked(|| {
                sheet.map(|sheet| match sheet {
                    Sheet::Key(id) => detail::sheet(scope, id).into_element(),
                    Sheet::New { import } => create::sheet(scope, import).into_element(),
                    Sheet::Find => find::sheet(scope).into_element(),
                    Sheet::Transfer => transfer::sheet(scope).into_element(),
                    Sheet::Authority => add::authority(scope).into_element(),
                    Sheet::Directory => add::directory(scope).into_element(),
                    Sheet::Keyserver => add::keyserver(scope).into_element(),
                })
            })
        }))
}

fn my_keys(scope: Scope) -> impl IntoElement {
    let mine = computed(move || {
        let mut keys = scope
            .keys
            .ready(|keys| {
                keys.iter()
                    .filter(|key| key.secret)
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        // The keys in use first, then the newest.
        keys.sort_by_key(|key| (standing(key).1 == KeyTone::Bad, -key.created));
        keys
    });
    view()
        .gap_3()
        .child(fed(scope.keys, move || {
            view()
                .child(when(
                    move || mine.with(Vec::is_empty),
                    || ui::empty_state("security.mine.empty", "security.mine.empty_hint"),
                ))
                .child(each(
                    move || mine.get(),
                    |key: &Rc<KeyInfo>| key.id,
                    move |key, _| {
                        let id = key.with_untracked(|key| key.id);
                        info_row(move || Some(key.get()))
                            .on_press(move || scope.open(Sheet::Key(id)))
                    },
                ))
                .into_element()
        }))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .gap_2()
                .child(
                    ui::icon_label_button(Variant::Primary, Icon::Plus, tr("security.mine.add"))
                        .on_press(move || scope.open(Sheet::New { import: false })),
                )
                .child(
                    ui::button(Variant::Ghost, tr("security.transfer.open"))
                        .on_press(move || scope.open(Sheet::Transfer)),
                ),
        )
}

fn contact_keys(scope: Scope) -> impl IntoElement {
    let filter = signal(String::new());
    let any = computed(move || {
        scope
            .keys
            .ready(|keys| keys.iter().any(|key| !key.secret))
            .unwrap_or(false)
    });
    let shown = computed(move || {
        let wanted = filter.with(|text| text.trim().to_lowercase());
        let mut keys = scope
            .keys
            .ready(|keys| {
                keys.iter()
                    .filter(|key| !key.secret && matches(key, &wanted))
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        keys.sort_by_cached_key(|key| owner_name(key).to_lowercase());
        keys
    });
    let rows = move || {
        nsh_core::element::list(
            move || shown.with(Vec::len),
            move |at| {
                let key = move || shown.with(|keys| keys.get(at.index()).cloned());
                view()
                    .min_h(px(ROW_HEIGHT))
                    .justify_center()
                    .child(info_row(key).on_press(move || {
                        if let Some(key) = untracked(key) {
                            scope.open(Sheet::Key(key.id));
                        }
                    }))
            },
        )
        .keys(move || shown.with(|keys| keys.iter().map(|key| key.id.get()).collect::<Vec<_>>()))
        .estimated_item_size(px(ROW_HEIGHT))
        .h(move || list_height(shown.with(Vec::len)))
    };
    view()
        .gap_3()
        .child(fed(scope.keys, move || {
            when(any, move || {
                view()
                    .gap_3()
                    .child(search("security.contacts.search", filter))
                    .child(
                        when(
                            move || shown.with(Vec::is_empty),
                            || ui::note(tr("security.no_match")),
                        )
                        .otherwise(rows),
                    )
            })
            .otherwise(|| {
                ui::empty_state("security.contacts.empty", "security.contacts.empty_hint")
            })
            .into_element()
        }))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .gap_2()
                .child(
                    ui::icon_label_button(
                        Variant::Outline,
                        Icon::Search,
                        tr("security.contacts.find"),
                    )
                    .on_press(move || scope.open(Sheet::Find)),
                )
                .child(
                    ui::button(Variant::Ghost, tr("security.contacts.import"))
                        .on_press(move || scope.open(Sheet::New { import: true })),
                ),
        )
}

/// A key's row. `key` is `None` only while a recycled cell waits for its
/// next item.
fn info_row(key: impl Fn() -> Option<Rc<KeyInfo>> + Copy + 'static) -> ButtonElement {
    let read =
        move |part: fn(&KeyInfo) -> String| move || key().map(|key| part(&key)).unwrap_or_default();
    ui::key_row(
        move || key().map_or(Icon::Key, |key| glyph(&key)),
        read(owner_name),
        read(summary),
        read(|key| nsh_core::t!(standing(key).0)),
        move || key().map_or(KeyTone::Quiet, |key| standing(&key).1),
    )
}

fn glyph(key: &KeyInfo) -> Icon {
    if key.protected {
        Icon::Lock
    } else {
        match key.scheme {
            CryptoScheme::OpenPgp => Icon::Key,
            CryptoScheme::Smime => Icon::ShieldCheck,
        }
    }
}

/// Whose key it is: its addresses, else the names it carries.
fn owner_name(key: &KeyInfo) -> String {
    if key.addresses.is_empty() {
        key.names.join(", ")
    } else {
        key.addresses.join(", ")
    }
}

fn matches(key: &KeyInfo, wanted: &str) -> bool {
    wanted.is_empty()
        || key.addresses.iter().any(|text| text.contains(wanted))
        || key
            .names
            .iter()
            .any(|text| text.to_lowercase().contains(wanted))
        || key.fingerprint.to_lowercase().contains(wanted)
}

fn scheme_label(scheme: CryptoScheme) -> &'static str {
    match scheme {
        CryptoScheme::OpenPgp => "security.type.openpgp",
        CryptoScheme::Smime => "security.type.smime",
    }
}

fn has_expired(key: &KeyInfo) -> bool {
    key.expires
        .zip(ui::now_seconds())
        .is_some_and(|(expires, now)| expires <= now)
}

fn expiry(key: &KeyInfo) -> String {
    match key.expires {
        None => nsh_core::t!("security.key.never"),
        Some(at) if has_expired(key) => {
            nsh_core::t!("security.key.expired_on", date = ui::full_date(at))
        }
        Some(at) => nsh_core::t!("security.key.until", date = ui::full_date(at)),
    }
}

fn summary(key: &KeyInfo) -> String {
    let kind = nsh_core::t!(scheme_label(key.scheme));
    if key.pending {
        kind
    } else {
        format!("{kind} · {}", expiry(key))
    }
}

/// How a key stands: the one thing about it that matters most.
fn standing(key: &KeyInfo) -> (&'static str, KeyTone) {
    if key.revoked {
        ("security.state.revoked", KeyTone::Bad)
    } else if key.pending {
        ("security.state.pending", KeyTone::Quiet)
    } else if has_expired(key) {
        ("security.state.expired", KeyTone::Bad)
    } else if key.verification.is_verified() {
        ("security.state.verified", KeyTone::Good)
    } else {
        ("security.state.unverified", KeyTone::Quiet)
    }
}

/// A fingerprint in blocks of four, as people read them to each other.
fn grouped(fingerprint: &str) -> String {
    let mut text = String::with_capacity(fingerprint.len() + fingerprint.len() / 4);
    for (index, ch) in fingerprint.chars().enumerate() {
        if index > 0 && index % 4 == 0 {
            text.push(' ');
        }
        text.push(ch);
    }
    text
}

fn list_height(rows: usize) -> Points {
    let rows = u16::try_from(rows).unwrap_or(SHOWN_ROWS).min(SHOWN_ROWS);
    px(f32::from(rows) * ROW_HEIGHT)
}

fn search(label: &'static str, filter: Signal<String>) -> impl IntoElement {
    ui::search_field(
        label,
        filter,
        move || filter.with(|text| !text.is_empty()),
        || {},
        move || filter.set(String::new()),
    )
}

/// `content` once `feed` is here; its loading and its failure until then.
fn fed<T: Clone + PartialEq + 'static>(
    feed: Feed<T>,
    content: impl Fn() -> AnyElement + 'static,
) -> impl IntoElement {
    let phase = computed(move || (feed.loading(), feed.failure().is_some()));
    dynamic(move || match phase.get() {
        (true, _) => ui::loading_banner("security.loading").into_element(),
        (_, true) => ui::error_state(
            "security.load_failed",
            move || {
                feed.failure()
                    .map(|message| message.text())
                    .unwrap_or_default()
            },
            "common.retry",
            move || feed.reload(),
        )
        .into_element(),
        _ => untracked(&content),
    })
}

/// A row's command, named with its object for screen readers.
fn row_button(
    label: &'static str,
    name: impl Fn() -> String + 'static,
    on_press: impl Fn() + 'static,
) -> ButtonElement {
    ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr(label))
        .accessibility_label(move || {
            Some(SharedString::from(format!(
                "{} {}",
                nsh_core::t!(label),
                name()
            )))
        })
        .on_press(on_press)
}

/// A form's row whose menu picks one of `options`.
fn select<T: Copy + PartialEq + 'static>(
    label: &'static str,
    options: impl Fn() -> Vec<(T, String)> + Copy + 'static,
    selected: impl Fn() -> Option<T> + Copy + 'static,
    on_select: impl Fn(T) + Copy + 'static,
) -> impl IntoElement {
    let current = move || {
        let selected = selected();
        options()
            .into_iter()
            .find(|(value, _)| Some(*value) == selected)
            .map(|(_, text)| SharedString::from(text))
            .unwrap_or_default()
    };
    ui::setting(tr(label)).field(dynamic(move || {
        let trigger = ui::dropdown_field_trigger(current, tr(label), || true);
        ui::menu(trigger, false).children(
            options()
                .into_iter()
                .map(|(value, text)| {
                    ui::check_menu_item(
                        move || text.clone(),
                        move || selected() == Some(value),
                        move || on_select(value),
                    )
                })
                .collect::<Vec<_>>(),
        )
    }))
}

/// A dialog of the section: `body` scrolls between the title and a footer
/// with the outcome of `work` and the `actions`. The state behind them is
/// the caller's, so what was typed stays while another tab is in front.
fn sheet(
    scope: Scope,
    work: Work,
    width: Points,
    title: impl Fn() -> String + Copy + 'static,
    dismiss: impl Fn() + Copy + 'static,
    body: impl Fn() -> AnyElement + 'static,
    actions: impl Fn() -> Vec<AnyElement> + 'static,
) -> impl IntoElement {
    let body = Rc::new(body);
    let actions = Rc::new(actions);
    when(
        move || !scope.nav.has_account_rail() || scope.nav.active() == Tab::Settings,
        move || {
            let body = Rc::clone(&body);
            let buttons = Rc::clone(&actions);
            let filled = Rc::clone(&actions);
            // Every step with actions starts them with the way out.
            let acting = computed(move || !filled().is_empty());
            ui::modal(
                title,
                width,
                ModalPlacement::Adaptive,
                dismiss,
                view()
                    .min_h(px(0.0))
                    .style_when(ui::is_compact, |s| s.flex_1())
                    .style_when(
                        || !ui::is_compact(),
                        |s| s.max_h(move || px((window().height.0 - 48.0).clamp(0.0, 680.0))),
                    )
                    .child(ui::dialog_title_when(title, move || acting.get(), dismiss))
                    .child(
                        scroll()
                            .flex_shrink(1.0)
                            .min_h(px(0.0))
                            .style_when(ui::is_compact, |s| s.flex_1())
                            .keyboard_taps(KeyboardTaps::Handled)
                            .child(ui::dialog_body().child(dynamic(move || body()))),
                    )
                    .child(when(
                        move || work.settled() || acting.get(),
                        move || {
                            let buttons = Rc::clone(&buttons);
                            ui::dialog_footer(view().w_full().gap_2().child(work.outcome()).child(
                                dynamic(move || {
                                    let buttons = buttons();
                                    (!buttons.is_empty()).then(|| {
                                        view()
                                            .flex_row()
                                            .flex_wrap()
                                            .justify_end()
                                            .gap_2()
                                            .children(buttons)
                                    })
                                }),
                            ))
                        },
                    )),
            )
        },
    )
}

/// The one commit of a dialog: busy and locked while `work` runs.
fn commit(work: Work, label: &'static str, on_press: impl Fn() + 'static) -> AnyElement {
    ui::button(Variant::Primary, tr(label))
        .disabled(work.busy)
        .busy(move || work.busy.get() && work.here.get())
        .on_press(on_press)
        .into_element()
}

fn quiet(label: &'static str, on_press: impl Fn() + 'static) -> AnyElement {
    ui::button(Variant::Outline, tr(label))
        .on_press(on_press)
        .into_element()
}

#[cfg(test)]
mod tests {
    use nsh_core::element::create_root;
    use nsh_engine::{EngineConfig, Root};
    use nsh_testing::Headless;

    use super::*;

    /// Signals that outlive the dialog show what its closing did to them.
    #[component]
    fn Closing() -> impl IntoElement {
        let passphrase = signal("secret".to_owned());
        let new = NewPassphrase::new();
        new.first.set("secret".to_owned());
        new.again.set("secret".to_owned());
        let (dialog, ()) = create_root(|| {
            Secrets::new().guard(move || {
                passphrase.try_set(String::new());
                new.clear();
            });
        });
        let held = move || untracked(|| passphrase.with(|text| !text.is_empty()) && new.typed());
        let left = move || untracked(|| passphrase.with(|text| !text.is_empty()) || new.typed());
        let before = held();
        dialog.dispose();
        let after = left();
        text(format!("open {before}, closed {after}"))
    }

    #[test]
    fn closing_a_dialog_clears_its_secrets() {
        let mut app = Headless::start(EngineConfig::new(Root::of::<Closing>())).unwrap();
        app.wait_for("open true, closed false").unwrap();
    }
}
