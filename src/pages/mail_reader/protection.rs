//! How the message was protected on its way: encrypted, signed, and the
//! passphrase that opens it when its key is locked.

use std::rc::Rc;

use fluxmail_proto::{
    CryptoScheme, Event, KeyId, KeyInfo, MessageId, MessageSecurity, MessageSummary,
    SignatureStatus,
};
use nsh_core::prelude::*;

use super::{
    BodyHandle,
    stack::{Focus, Kind, Notice, Weight},
};
use crate::{
    i18n::tr,
    mail_security::clean_invisible_text,
    nav::{Nav, SettingsSection},
    store::{Message, Store},
    ui::{
        self, ButtonSize, Icon, UiLabel, Variant,
        reader::security::{Tone, fine_print, notice, notice_actions, warning},
    },
};

/// Protection that worked, which the mark beside the sender tells of.
#[derive(Clone, PartialEq)]
pub(super) struct Protected {
    pub(super) title: &'static str,
    pub(super) hint: &'static str,
    pub(super) facts: Vec<String>,
}

fn security(id: MessageId, body: BodyHandle) -> Memo<Option<MessageSecurity>> {
    computed(move || {
        body.with(|body| {
            body.filter(|body| body.id == id)
                .and_then(|body| body.security.clone())
        })
    })
}

pub(super) fn protected(id: MessageId, body: BodyHandle) -> Memo<Option<Protected>> {
    let security = security(id, body);
    computed(move || security.with(|security| settled(security.as_ref()?)))
}

/// `None` where something is wrong, unknown or still to be done: the bar
/// says it.
fn settled(security: &MessageSecurity) -> Option<Protected> {
    if security.encrypted && !security.decrypted {
        return None;
    }
    let valid = match &security.signature {
        Some(signature) if signature.status == SignatureStatus::Valid => true,
        Some(_) => return None,
        None => false,
    };
    let (title, hint) = match (security.encrypted, valid) {
        (true, true) => (
            "mail.reader.protection.encrypted_signed",
            "mail.reader.protection.valid_hint",
        ),
        (true, false) => (
            "mail.reader.protection.encrypted",
            "mail.reader.protection.unsigned_hint",
        ),
        (false, true) => (
            "mail.reader.protection.valid",
            "mail.reader.protection.valid_hint",
        ),
        (false, false) => return None,
    };
    Some(Protected {
        title,
        hint,
        facts: facts(security),
    })
}

/// The secret keys that might open a closed message.
struct Keys {
    /// Those of the message's account that a passphrase locks.
    lockable: Vec<KeyInfo>,
    /// The account has none, but another account does: the engine never
    /// tries those.
    elsewhere: bool,
}

/// The bar of a message that is still closed or whose signature is not
/// known to be good, and the dialog that unlocks its key.
pub(super) fn protection(
    store: Store,
    nav: Nav,
    id: MessageId,
    body: BodyHandle,
    selected: Memo<Option<Rc<MessageSummary>>>,
    focus: Focus,
) -> (Notice, impl IntoElement) {
    let owner = Owner::current();
    let security = security(id, body);
    let closed = computed(move || {
        security.with(|security| {
            security
                .as_ref()
                .filter(|security| security.encrypted && !security.decrypted)
                .map(|security| security.scheme)
        })
    });
    let account =
        computed(move || selected.with(|message| message.as_ref().map(|message| message.account)));
    let keys = resource(
        move || closed.get().zip(account.get()),
        move |(scheme, account), _| async move {
            store.message_keys().await.map(|keys| {
                let (own, others): (Vec<_>, Vec<_>) = keys
                    .into_iter()
                    .filter(|key| key.secret && key.scheme == scheme)
                    .partition(|key| key.account.is_none_or(|owner| owner == account));
                Keys {
                    elsewhere: own.is_empty() && !others.is_empty(),
                    lockable: own.into_iter().filter(|key| key.protected).collect(),
                }
            })
        },
    );
    // A key imported, verified or locked elsewhere changes what opens and
    // what the signature is worth.
    let subscription = store.subscribe_events(move |event| {
        if matches!(event, Event::KeysChanged(_)) && security.with_untracked(Option::is_some) {
            keys.refetch();
            // Most changes are about other people's keys, which arrive with
            // their mail: they must not disturb what is being read.
            body.refresh(owner);
        }
    });
    cleanup(move || store.unsubscribe_event(subscription));
    let unlocking = signal(false);
    // A key was opened and the message still is not: another one is needed.
    let unlocked = signal(false);
    let weight = move || {
        if closed.with(Option::is_some) {
            return Some(Weight::Problem);
        }
        security.with(|security| {
            let security = security.as_ref()?;
            let signature = security.signature.as_ref()?;
            if settled(security).is_some() {
                return None;
            }
            Some(match signature_state(signature.status).2 {
                Tone::Alert => Weight::Warning,
                Tone::Quiet => Weight::Offer,
            })
        })
    };
    let closed_bar = move || {
        let failed = keys.with_error(|error| error.is_some());
        let lockable = keys.with(|keys| keys.is_some_and(|keys| !keys.lockable.is_empty()));
        let detail = if failed {
            "mail.reader.protection.keys_failed"
        } else if unlocked.get() && body.loading() {
            "mail.reader.protection.opening"
        } else if unlocked.get() {
            "mail.reader.protection.other_key"
        } else if lockable {
            "mail.reader.protection.locked_hint"
        } else if keys.with(|keys| keys.is_none()) {
            "mail.reader.protection.keys_loading"
        } else if keys.with(|keys| keys.is_some_and(|keys| keys.elsewhere)) {
            "mail.reader.protection.other_account_key"
        } else {
            "mail.reader.protection.no_key"
        };
        let actions = notice_actions()
            .child(failed.then(|| {
                ui::sized_button(Variant::Outline, ButtonSize::Sm, tr("common.retry"))
                    .on_press(move || keys.refetch())
            }))
            .child(lockable.then(|| {
                ui::sized_button(
                    Variant::Primary,
                    ButtonSize::Sm,
                    tr("mail.reader.protection.unlock"),
                )
                .on_press(move || unlocking.set(true))
            }))
            .child(
                ui::sized_button(
                    Variant::Ghost,
                    ButtonSize::Sm,
                    tr("mail.reader.protection.manage_keys"),
                )
                .on_press(move || nav.open_settings(SettingsSection::Security)),
            );
        notice(
            Tone::Quiet,
            Icon::Lock,
            tr("mail.reader.protection.closed"),
            fine_print(tr(detail)),
            actions,
        )
        .test_id("reader-protection")
    };
    let bar = move || {
        dynamic(move || {
            let security = security.get()?;
            if closed.with(Option::is_none) {
                return signature_bar(&security).map(IntoElement::into_element);
            }
            Some(closed_bar().into_element())
        })
    };
    let dialog = when(
        move || unlocking.get(),
        move || {
            unlock_dialog(
                store,
                untracked(|| keys.with(|keys| keys.map_or_else(Vec::new, |k| k.lockable.clone()))),
                move || unlocking.set(false),
                move || {
                    // The message may have been left while the key opened.
                    if !owner.is_live() {
                        return;
                    }
                    // Before the bar speaks of the key: it still opens the
                    // message.
                    body.refetch();
                    batch(|| {
                        unlocking.set(false);
                        unlocked.set(true);
                        focus.settled(Kind::Protection, Weight::Problem);
                    });
                },
            )
        },
    );
    (Notice::new(Kind::Protection, weight, bar), dialog)
}

/// A signature that is not known to be good. Nothing vouches for the
/// message then, so nothing about the bar may look as if.
fn signature_bar(security: &MessageSecurity) -> Option<View> {
    if settled(security).is_some() {
        return None;
    }
    let (title, hint, tone) = signature_state(security.signature.as_ref()?.status);
    let icon = match tone {
        Tone::Alert => Icon::ShieldAlert,
        Tone::Quiet => Icon::ShieldOff,
    };
    Some(
        notice(
            tone,
            icon,
            tr(title),
            view()
                .gap_0p5()
                .child(fine_print(tr(hint)))
                .children(facts(security).into_iter().map(fine_print)),
            view(),
        )
        .test_id("reader-protection")
        .when(tone == Tone::Alert, warning),
    )
}

fn signature_state(status: SignatureStatus) -> (&'static str, &'static str, Tone) {
    match status {
        SignatureStatus::Valid => (
            "mail.reader.protection.valid",
            "mail.reader.protection.valid_hint",
            Tone::Quiet,
        ),
        SignatureStatus::Unverified => (
            "mail.reader.protection.unverified",
            "mail.reader.protection.unverified_hint",
            Tone::Quiet,
        ),
        SignatureStatus::UnknownKey => (
            "mail.reader.protection.unknown_key",
            "mail.reader.protection.unknown_key_hint",
            Tone::Quiet,
        ),
        SignatureStatus::Unsupported => (
            "mail.reader.protection.unsupported",
            "mail.reader.protection.unsupported_hint",
            Tone::Quiet,
        ),
        SignatureStatus::Untrusted => (
            "mail.reader.protection.untrusted",
            "mail.reader.protection.untrusted_hint",
            Tone::Alert,
        ),
        SignatureStatus::Invalid => (
            "mail.reader.protection.invalid",
            "mail.reader.protection.invalid_hint",
            Tone::Alert,
        ),
        SignatureStatus::Revoked => (
            "mail.reader.protection.revoked",
            "mail.reader.protection.revoked_hint",
            Tone::Alert,
        ),
    }
}

fn facts(security: &MessageSecurity) -> Vec<String> {
    let mut who = match security.scheme {
        CryptoScheme::OpenPgp => "OpenPGP",
        CryptoScheme::Smime => "S/MIME",
    }
    .to_owned();
    let Some(signature) = &security.signature else {
        return vec![who];
    };
    // The title speaks of the signature alone.
    if security.encrypted && signature.status != SignatureStatus::Valid {
        who.push_str(" · ");
        who.push_str(&tr("mail.reader.protection.encrypted")());
    }
    if let Some(signer) = &signature.signer {
        who.push_str(" · ");
        who.push_str(&clean_invisible_text(signer));
    }
    let mut facts = vec![who];
    // Compared by eye with what the sender reads out.
    if signature.status != SignatureStatus::Valid {
        facts.extend(signature.fingerprint.as_deref().map(grouped));
    }
    facts.extend(signature.note.as_deref().map(clean_invisible_text));
    facts
}

/// A fingerprint in groups of four.
fn grouped(fingerprint: &str) -> String {
    let mut out = String::with_capacity(fingerprint.len() + fingerprint.len() / 4);
    for (at, c) in fingerprint.chars().enumerate() {
        if at > 0 && at % 4 == 0 {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// Names a key by its owner and the end of its fingerprint.
fn key_label(key: &KeyInfo) -> String {
    let owner = key
        .addresses
        .first()
        .or(key.names.first())
        .map(|owner| clean_invisible_text(owner))
        .unwrap_or_default();
    let tail = key.fingerprint.len().saturating_sub(8);
    let end = key.fingerprint.get(tail..).unwrap_or(&key.fingerprint);
    format!("{owner} · {}", grouped(end))
}

/// Takes the passphrase, which lives in this form alone.
fn unlock_dialog(
    store: Store,
    keys: Vec<KeyInfo>,
    close: impl Fn() + Copy + 'static,
    opened: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let picked = signal(keys.first().map(|key| key.id));
    let passphrase = signal(String::new());
    let working = signal(false);
    let failure = signal(None::<Message>);
    let busy = move || working.get();
    let dismiss = move || {
        if !working.get_untracked() {
            close();
        }
    };
    let submit = move || {
        let Some(key) = picked.get_untracked() else {
            return;
        };
        if working.get_untracked() || passphrase.with_untracked(String::is_empty) {
            return;
        }
        let secret = passphrase.get_untracked();
        batch(|| {
            working.set(true);
            failure.set(None);
        });
        store.run_operation(async move {
            let outcome = store.unlock_message_key(key, secret).await;
            working.try_set(false);
            match outcome {
                Ok(()) => opened(),
                Err(error) => {
                    // Only keys with a protected secret part are offered, so
                    // what the engine refuses is the passphrase.
                    failure.try_set(Some(match error {
                        Message::Invalid(_) => {
                            Message::Label("mail.reader.protection.wrong_passphrase")
                        }
                        error => error,
                    }));
                }
            }
        });
    };
    let owner = match keys.as_slice() {
        [key] => Some(ui::note(key_label(key)).into_element()),
        keys => Some(
            ui::choice(
                "mail.reader.protection.key",
                keys.iter()
                    .map(|key| ui::option_label(Some(key.id), UiLabel::from(key_label(key))))
                    .collect(),
                move || picked.get(),
                move |next: Option<KeyId>| picked.set(next),
            )
            .disabled(busy)
            .into_element(),
        ),
    };
    ui::modal(
        tr("mail.reader.protection.unlock_title"),
        ui::DIALOG_WIDTH,
        ui::ModalPlacement::Center,
        dismiss,
        view()
            .child(ui::dialog_header_with_disabled_close(
                tr("mail.reader.protection.unlock_title"),
                busy,
                dismiss,
            ))
            .child(
                ui::dialog_body()
                    .gap_4()
                    .child(ui::note(tr("mail.reader.protection.unlock_hint")))
                    .child(owner)
                    .child(
                        ui::text_field("mail.reader.protection.passphrase", passphrase)
                            .masked()
                            .auto_focus()
                            .disabled(busy)
                            .on_edit(move || failure.set(None))
                            .on_submit(submit),
                    )
                    .child(dynamic(move || {
                        failure
                            .get()
                            .map(|error| ui::inline_error(move || error.text()))
                    })),
            )
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::button(Variant::Outline, tr("common.cancel"))
                            .disabled(busy)
                            .on_press(dismiss),
                    )
                    .child(
                        ui::button(
                            Variant::Primary,
                            tr("mail.reader.protection.unlock_confirm"),
                        )
                        .disabled(move || busy() || passphrase.with(String::is_empty))
                        .on_press(submit),
                    ),
            )),
    )
}
