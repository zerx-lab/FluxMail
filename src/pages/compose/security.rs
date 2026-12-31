//! Whether the message being written can be encrypted, said beside its
//! recipients and assessed again whenever they, the sender or the keys change.
//!
//! Nothing here takes protection off a message: that is always the writer's
//! own press, and the engine refuses to queue a message it cannot encrypt to
//! everyone. A message nobody chose the protection of waits for its
//! assessment before it is sent, and one made from an encrypted message is
//! not sent or saved in the clear without asking ([`Check`]).

use std::{borrow::Cow, rc::Rc, time::Duration};

use fluxmail_proto::{
    AccountId, CryptoScheme, Draft, EmailAddress, EncryptionRecommendation, Event, KeyInfo,
    KeyOrigin, MessageId, Protection,
};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    store::{ComposeSender, Message, Store},
    ui::{self, ButtonSize, Icon, IconSize, Variant},
};

use super::{delivery, recipients::Recipients};

/// Long enough for a word being typed, short enough to read as at once.
const SETTLE: Duration = Duration::from_millis(125);
/// How many people a status names before it counts the rest.
const NAMED: usize = 3;

/// Everything an assessment depends on besides the keys themselves.
#[derive(Clone, PartialEq)]
struct Subject {
    account: AccountId,
    from: String,
    /// Lowercase, without the sender.
    recipients: Vec<String>,
    /// The message this one answers or forwards.
    original: Option<MessageId>,
}

/// Who one standard can protect the message for.
#[derive(Clone, PartialEq)]
struct Coverage {
    scheme: CryptoScheme,
    /// The sender has a key of their own.
    own: bool,
    /// The recipients without a usable key.
    missing: Vec<String>,
}

#[derive(Clone, PartialEq)]
struct Assessment {
    openpgp: Coverage,
    smime: Coverage,
    advice: EncryptionRecommendation,
}

impl Assessment {
    fn coverage(&self, scheme: CryptoScheme) -> &Coverage {
        match scheme {
            CryptoScheme::OpenPgp => &self.openpgp,
            CryptoScheme::Smime => &self.smime,
        }
    }

    /// The standard that leaves the fewest people out, among those the sender
    /// has a key for. OpenPGP when both do as well.
    fn best(&self) -> Option<&Coverage> {
        [&self.openpgp, &self.smime]
            .into_iter()
            .filter(|coverage| coverage.own)
            .min_by_key(|coverage| coverage.missing.len())
    }

    /// The protection to turn on by itself: encryption, when it is
    /// recommended and one standard reaches everyone. OpenPGP when both do.
    fn advised(&self) -> Option<Protection> {
        if self.advice != EncryptionRecommendation::Encrypt {
            return None;
        }
        [&self.openpgp, &self.smime]
            .into_iter()
            .find(|coverage| coverage.own && coverage.missing.is_empty())
            .map(|coverage| encrypted(coverage.scheme, None))
    }

    /// Encryption that reaches the sender and every recipient, whether or
    /// not anyone recommends it: the standard of `current` first. It is not
    /// signed, which would need the sender's private key unlocked.
    fn sealing(&self, current: Option<Protection>) -> Option<Protection> {
        current
            .map(|option| option.scheme)
            .into_iter()
            .chain([CryptoScheme::OpenPgp, CryptoScheme::Smime])
            .map(|scheme| self.coverage(scheme))
            .find(|coverage| coverage.own && coverage.missing.is_empty())
            .map(|coverage| Protection {
                sign: false,
                ..encrypted(coverage.scheme, current)
            })
    }
}

/// What is to be found out before a message that goes unencrypted leaves the
/// composer. It outlives the editor it was taken from.
pub(super) struct Check {
    store: Store,
    subject: Subject,
    known: Option<Assessment>,
    protection: Option<Protection>,
    /// It is sent, not saved.
    sends: bool,
    /// Nobody chose the protection, so a recommendation may.
    advise: bool,
    /// Its quote may be of an encrypted message that cannot be told.
    sealed: bool,
    /// Whether an original that cannot be read counts as encrypted.
    doubts: bool,
}

/// How a message may leave the composer.
pub(super) enum Verdict {
    AsWritten,
    /// Encrypted because everyone asked for it, and shown so.
    Advised(Protection),
    /// The copy to save is encrypted; the writer's choice stands.
    Sealed(Protection),
    /// It holds what was encrypted and would leave in the clear: the writer
    /// decides. With why its keys could not be checked, if they could not.
    Exposes(Option<Message>),
}

impl Check {
    /// Before asking someone to approve an optional warning, surface any
    /// known reason their explicit protection choice cannot be met. The
    /// engine still makes its own decision on the final draft.
    pub(super) async fn blocker(self, option: Protection) -> Option<String> {
        let assessment = self.assessment().await.ok()?;
        let coverage = assessment.coverage(option.scheme);
        if (option.sign || option.encrypt) && !coverage.own {
            return Some(
                Status::NoOwnKey {
                    scheme: option.scheme,
                    from: self.subject.from,
                }
                .text(),
            );
        }
        if option.encrypt && !coverage.missing.is_empty() {
            return Some(
                Status::Blocked {
                    scheme: option.scheme,
                    missing: coverage.missing.clone(),
                }
                .text(),
            );
        }
        None
    }

    pub(super) async fn run(self) -> Verdict {
        let mut unknown = None;
        if self.advise {
            match self.assessment().await {
                Ok(assessment) => {
                    if let Some(advised) = assessment.advised() {
                        return Verdict::Advised(advised);
                    }
                }
                Err(error) => unknown = Some(error),
            }
        }
        let exposes = match self.subject.original {
            _ if self.sealed => true,
            Some(original) => self
                .store
                .message_was_encrypted(original)
                .await
                .unwrap_or(self.doubts),
            None => false,
        };
        if !exposes {
            return Verdict::AsWritten;
        }
        if !self.sends {
            match self.assessment().await {
                Ok(assessment) => {
                    if let Some(sealing) = assessment.sealing(self.protection) {
                        return Verdict::Sealed(sealing);
                    }
                }
                Err(error) => unknown = Some(error),
            }
        }
        Verdict::Exposes(unknown)
    }

    async fn assessment(&self) -> Result<Assessment, Message> {
        match &self.known {
            Some(assessment) => Ok(assessment.clone()),
            None => assess(self.store, &self.subject).await,
        }
    }
}

/// What the status row says.
#[derive(Clone, PartialEq)]
enum Status {
    /// Not encrypted, and there is nothing to offer.
    Off {
        signed: bool,
    },
    /// Not encrypted, and one press encrypts it.
    Ready {
        scheme: CryptoScheme,
        stale: bool,
    },
    /// Not encrypted, and these people stand in the way.
    Lacking {
        scheme: CryptoScheme,
        missing: Vec<String>,
    },
    /// Encryption is on and its keys are being looked at.
    Checking,
    On {
        anyone: bool,
    },
    /// Encryption is on and these people have no key: it will not be sent.
    Blocked {
        scheme: CryptoScheme,
        missing: Vec<String>,
    },
    /// The chosen protection needs a key the sender does not have.
    NoOwnKey {
        scheme: CryptoScheme,
        from: String,
    },
    Unknown(Message),
}

impl Status {
    fn text(&self) -> String {
        match self {
            Self::Off { signed: false } => nsh_core::t!("compose.security.off"),
            Self::Off { signed: true } => nsh_core::t!("compose.security.signed"),
            Self::Ready { stale: false, .. } => nsh_core::t!("compose.security.ready"),
            Self::Ready { stale: true, .. } => nsh_core::t!("compose.security.ready_stale"),
            Self::Lacking { missing, .. } => {
                nsh_core::t!("compose.security.lacking", names = names(missing))
            }
            Self::Checking => nsh_core::t!("compose.security.checking"),
            Self::On { anyone: true } => nsh_core::t!("compose.security.on"),
            Self::On { anyone: false } => nsh_core::t!("compose.security.on_empty"),
            Self::Blocked { missing, .. } => {
                nsh_core::t!("compose.security.blocked", names = names(missing))
            }
            Self::NoOwnKey { scheme, from } => nsh_core::t!(
                "compose.security.no_own_key",
                scheme = scheme_name(*scheme),
                address = from
            ),
            Self::Unknown(message) => {
                nsh_core::t!("compose.security.unknown", detail = message.text())
            }
        }
    }

    fn stops_sending(&self) -> bool {
        matches!(self, Self::Blocked { .. } | Self::NoOwnKey { .. })
    }

    fn glyph(&self) -> Icon {
        match self {
            Self::On { .. } => Icon::ShieldCheck,
            Self::Blocked { .. } | Self::NoOwnKey { .. } | Self::Unknown(_) => Icon::ShieldAlert,
            Self::Off { signed: true } | Self::Ready { .. } | Self::Checking => Icon::ShieldCheck,
            Self::Off { signed: false } | Self::Lacking { .. } => Icon::ShieldOff,
        }
    }

    /// The standard to look keys up for, when that could help.
    fn lookup(&self) -> Option<CryptoScheme> {
        match self {
            Self::Lacking { scheme, .. } | Self::Blocked { scheme, .. } => Some(*scheme),
            _ => None,
        }
    }
}

pub(super) const fn scheme_name(scheme: CryptoScheme) -> &'static str {
    match scheme {
        CryptoScheme::OpenPgp => "OpenPGP",
        CryptoScheme::Smime => "S/MIME",
    }
}

fn names(people: &[String]) -> String {
    let shown = people
        .iter()
        .take(NAMED)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(&nsh_core::t!("compose.security.separator"));
    match people.len().saturating_sub(NAMED) {
        0 => shown,
        rest => nsh_core::t!("compose.security.and_more", names = shown, count = rest),
    }
}

/// What the editor shares with the status row.
#[derive(Clone, Copy)]
pub(super) struct Parts<E> {
    pub(super) store: Store,
    pub(super) sender: Signal<ComposeSender>,
    pub(super) recipients: Recipients,
    pub(super) quote: Signal<Option<Rc<Draft>>>,
    pub(super) protection: Signal<Option<Protection>>,
    /// The writer chose the protection: a recommendation no longer may.
    pub(super) chosen: Signal<bool>,
    /// The quote may hold what was encrypted, and no message here says so:
    /// that of an encrypted draft taken up again, or of an original that a
    /// mailbox switch took.
    pub(super) sealed: Signal<bool>,
    /// Whether a draft was encrypted when it was taken up again: one that was
    /// not has been in the clear already. `None` for a new message.
    pub(super) was_encrypted: Option<bool>,
    pub(super) busy: Signal<bool>,
    pub(super) edit: E,
}

impl<E> Parts<E> {
    fn subject(&self) -> Subject {
        let (account, from) = self
            .sender
            .with(|sender| (sender.account, sender.address.to_lowercase()));
        let mut recipients = self.recipients.mailboxes();
        recipients.retain(|address| *address != from);
        Subject {
            account,
            from,
            recipients,
            original: self.quote.with(|quote| {
                quote
                    .as_ref()
                    .and_then(|draft| draft.reply_of.or(draft.forward_of))
            }),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Security<E: 'static> {
    parts: Parts<E>,
    subject: Signal<Subject>,
    assessed: Signal<Option<(Subject, Result<Assessment, Message>)>>,
    keys_revision: Signal<u64>,
    /// The `keys_revision` that `assessed` is of.
    assessed_revision: Stored<u64>,
    /// The standard whose missing keys are being looked up.
    pub(super) lookup: Signal<Option<CryptoScheme>>,
}

impl<E: Fn() + Copy + 'static> Security<E> {
    /// Starts assessing for as long as the calling owner lives.
    pub(super) fn start(parts: Parts<E>) -> Self {
        let security = Self {
            parts,
            subject: signal(untracked(|| parts.subject())),
            assessed: signal(None),
            keys_revision: signal(0),
            assessed_revision: stored(0),
            lookup: signal(None),
        };
        effect(move || {
            let next = parts.subject();
            if security.subject.with_untracked(|current| *current != next) {
                security.subject.set(next);
            }
        });
        let subscription = parts.store.subscribe_events(move |event| {
            if matches!(event, Event::KeysChanged(_)) {
                security.reassess();
            }
        });
        cleanup(move || parts.store.unsubscribe_event(subscription));
        effect(move || {
            let revision = security.keys_revision.get();
            let subject = security.subject.get();
            // Replaced, and so dropped, when anything above changes: an answer
            // about earlier recipients never arrives late.
            spawn(async move {
                timer(SETTLE).await;
                let result = assess(parts.store, &subject).await;
                if let Ok(assessment) = &result {
                    security.follow_advice(assessment);
                }
                security.assessed_revision.with(|known| *known = revision);
                security.assessed.set(Some((subject, result)));
            });
        });
        security
    }

    fn reassess(self) {
        self.keys_revision
            .update(|revision| *revision = revision.wrapping_add(1));
    }

    /// Encrypts by default when everyone asked for it. It only ever turns
    /// encryption on.
    fn follow_advice(self, assessment: &Assessment) {
        let Parts {
            protection, chosen, ..
        } = self.parts;
        if let Some(advised) = assessment.advised()
            && !chosen.get_untracked()
            && protection.get_untracked().is_none()
        {
            protection.set(Some(advised));
        }
    }

    /// What is still to be found out before the message as it stands may be
    /// sent or, without sends, saved. Keep explicit key checks separate
    /// from the recommendation and encrypted-quote review.
    pub(super) fn check(self, sends: bool) -> Option<Check> {
        let check = self.snapshot(sends);
        if check.protection.is_some_and(|option| option.encrypt)
            || (!check.advise && check.subject.original.is_none() && !check.sealed)
        {
            return None;
        }
        Some(check)
    }

    pub(super) fn snapshot(self, sends: bool) -> Check {
        untracked(|| {
            let protection = self.parts.protection.get();
            let subject = self.parts.subject();
            let sealed = self.parts.sealed.get();
            let advise = sends && protection.is_none() && !self.parts.chosen.get();
            let quotes = self.parts.quote.with(|quote| {
                quote
                    .as_ref()
                    .is_some_and(|draft| draft.text.is_some() || draft.html.is_some())
            });
            let current = self.assessed_revision.with(|known| *known) == self.keys_revision.get();
            let known = self.assessed.with(|assessed| match assessed {
                Some((about, Ok(assessment))) if current && *about == subject => {
                    Some(assessment.clone())
                }
                _ => None,
            });
            Check {
                store: self.parts.store,
                subject,
                known,
                protection,
                sends,
                advise,
                sealed,
                doubts: self.parts.was_encrypted.unwrap_or(quotes),
            }
        })
    }

    /// The addresses `scheme` has no key for, as last assessed.
    pub(super) fn missing(self, scheme: CryptoScheme) -> Vec<String> {
        self.assessed.with_untracked(|assessed| match assessed {
            Some((_, Ok(assessment))) => assessment.coverage(scheme).missing.clone(),
            _ => Vec::new(),
        })
    }

    pub(super) fn store(self) -> Store {
        self.parts.store
    }

    fn status(self) -> Status {
        let protection = self.parts.protection.get();
        let encrypting = protection.is_some_and(|option| option.encrypt);
        let signed = protection.is_some_and(|option| option.sign);
        let off = Status::Off { signed };
        self.subject.with(|subject| {
            self.assessed.with(|assessed| {
                // With encryption on, only an answer about exactly these
                // people counts. With it off the last one stands until the
                // next is in, so the row does not come and go while typing.
                let (about, assessment) = match assessed {
                    Some((about, _)) if encrypting && about != subject => return Status::Checking,
                    None if encrypting => return Status::Checking,
                    Some((about, Ok(assessment))) => (about, assessment),
                    Some((_, Err(error))) => return Status::Unknown(error.clone()),
                    None => return off,
                };
                if let Some(option) = protection.filter(|option| option.sign || option.encrypt) {
                    let coverage = assessment.coverage(option.scheme);
                    if !coverage.own {
                        return Status::NoOwnKey {
                            scheme: option.scheme,
                            from: about.from.clone(),
                        };
                    }
                    if option.encrypt {
                        return if coverage.missing.is_empty() {
                            Status::On {
                                anyone: !subject.recipients.is_empty(),
                            }
                        } else {
                            Status::Blocked {
                                scheme: option.scheme,
                                missing: coverage.missing.clone(),
                            }
                        };
                    }
                }
                if subject.recipients.is_empty() {
                    return off;
                }
                match assessment.best() {
                    None => off,
                    Some(best) if best.missing.is_empty() => Status::Ready {
                        scheme: best.scheme,
                        stale: assessment.advice == EncryptionRecommendation::Discourage,
                    },
                    Some(best) => Status::Lacking {
                        scheme: best.scheme,
                        missing: best.missing.clone(),
                    },
                }
            })
        })
    }

    /// Records a choice of the writer's own.
    pub(super) fn chose(self) {
        self.parts.chosen.set(true);
        (self.parts.edit)();
    }

    fn toggle(self, status: &Status) {
        let Parts {
            protection, busy, ..
        } = self.parts;
        if busy.get_untracked() {
            return;
        }
        let current = protection.get_untracked();
        let next = match (current, status) {
            (Some(option), _) if option.encrypt => option.sign.then_some(Protection {
                encrypt: false,
                ..option
            }),
            (current, Status::Ready { scheme, .. }) => Some(encrypted(*scheme, current)),
            _ => return,
        };
        protection.set(next);
        self.chose();
    }

    /// The status row. On a phone, whose message needs the height, it is there
    /// only while it has something to say; the choice itself is in the menu.
    pub(super) fn row(self, compact: bool) -> impl IntoElement {
        let status = computed(move || self.status());
        let encrypting = move || {
            self.parts
                .protection
                .get()
                .is_some_and(|option| option.encrypt)
        };
        let shown = move || !compact || status.with(|status| !matches!(status, Status::Off { .. }));
        when(shown, move || {
            let content = view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(status_text(move || status.get()))
                .child(when(
                    move || status.with(|status| status.lookup().is_some()),
                    move || {
                        ui::sized_button(
                            Variant::Outline,
                            ButtonSize::Sm,
                            tr("compose.security.find_keys"),
                        )
                        .disabled(self.parts.busy)
                        .on_press(move || {
                            self.lookup
                                .set(status.with_untracked(|status| status.lookup()));
                        })
                    },
                ))
                .child(when(
                    move || status.with(|status| matches!(status, Status::Unknown(_))),
                    move || {
                        ui::sized_button(Variant::Outline, ButtonSize::Sm, tr("common.retry"))
                            .on_press(move || self.reassess())
                    },
                ))
                // One button for both ways, so the keyboard's focus stays on it.
                .child(when(
                    move || {
                        encrypting() || status.with(|status| matches!(status, Status::Ready { .. }))
                    },
                    move || {
                        ui::sized_button(Variant::Outline, ButtonSize::Sm, move || {
                            if encrypting() {
                                nsh_core::t!("compose.security.turn_off")
                            } else {
                                nsh_core::t!("compose.security.encrypt")
                            }
                        })
                        .disabled(self.parts.busy)
                        .on_press(move || self.toggle(&status.get_untracked()))
                    },
                ));
            let menu = (!compact).then(|| {
                delivery::protection_menu(self.parts.protection, self.parts.busy, move || {
                    self.chose();
                })
                .into_element()
            });
            let row = ui::compose_header_row(tr("compose.security.label"), content, menu);
            if compact {
                ui::cross_fade(row).into_element()
            } else {
                row.into_element()
            }
        })
    }
}

/// Encryption with `scheme`, signed unless the writer asked otherwise.
fn encrypted(scheme: CryptoScheme, current: Option<Protection>) -> Protection {
    Protection {
        scheme,
        sign: true,
        encrypt: true,
        inline: current.is_some_and(|option| option.scheme == scheme && option.inline),
    }
}

/// The glyph and sentence of a status; one that stops the message is an alert.
fn status_text(status: impl Fn() -> Status + Copy + 'static) -> impl IntoElement {
    let stopped = computed(move || status().stops_sending());
    let color = move || {
        if stopped.get() {
            nsh_base::theme().destructive
        } else if matches!(status(), Status::On { .. }) {
            nsh_base::theme().foreground
        } else {
            nsh_base::theme().muted_foreground
        }
    };
    let glyph = computed(move || status().glyph());
    view()
        .flex_1()
        .min_w(px(180.0))
        .flex_row()
        .items_center()
        .gap_2()
        .child(dynamic(move || {
            let glyph = ui::icon(glyph.get(), IconSize::Sm).text_color(color);
            Some(ui::cross_fade(glyph))
        }))
        .child(dynamic(move || {
            let line = text(move || status().text())
                .flex_1()
                .min_w(px(0.0))
                .text_sm()
                .text_color(color);
            Some(if stopped.get() {
                line.role(AccessibilityRole::Alert)
            } else {
                line
            })
        }))
}

/// Whether two lowercase spellings are one address: an international domain
/// is written in its own script or in ASCII. As the engine finds keys.
fn same_address(one: &str, other: &str) -> bool {
    fn wire(address: &str) -> Cow<'_, str> {
        if let Some((local, domain)) = address.rsplit_once('@')
            && local.is_ascii()
            && !domain.is_ascii()
            && let Ok(url::Host::Domain(domain)) = url::Host::parse(domain)
        {
            return Cow::Owned(format!("{local}@{domain}"));
        }
        Cow::Borrowed(address)
    }
    one == other || wire(one) == wire(other)
}

async fn assess(store: Store, subject: &Subject) -> Result<Assessment, Message> {
    let keys = store.compose_keys().await?;
    let now = delivery::now().map(|now| now.as_second());
    let usable: Vec<&KeyInfo> = keys
        .iter()
        .filter(|key| {
            !key.pending
                && !key.revoked
                && match (key.expires, now) {
                    (Some(expires), Some(now)) => expires > now,
                    _ => true,
                }
        })
        .collect();
    let held = |scheme, address: &str, test: fn(&KeyInfo) -> bool| {
        usable.iter().any(|key| {
            key.scheme == scheme
                && key.addresses.iter().any(|name| same_address(name, address))
                && test(key)
        })
    };
    let coverage = |scheme| Coverage {
        scheme,
        own: usable.iter().any(|key| {
            key.scheme == scheme
                && key.secret
                && key.account.is_none_or(|account| account == subject.account)
                && key
                    .addresses
                    .iter()
                    .any(|name| same_address(name, &subject.from))
        }),
        missing: Vec::new(),
    };
    let mut openpgp = coverage(CryptoScheme::OpenPgp);
    let mut smime = coverage(CryptoScheme::Smime);
    // Without a key of the sender's own the engine recommends nothing, and
    // there is nothing to offer either.
    let able = openpgp.own || smime.own;
    for address in &subject.recipients {
        let pgp_held = held(CryptoScheme::OpenPgp, address, |_| true);
        let certificate = held(CryptoScheme::Smime, address, |_| true);
        // One that only came with a signature needs someone to vouch for it.
        let vouched = held(CryptoScheme::Smime, address, |key| {
            key.origin != KeyOrigin::Signature || key.verification.is_verified()
        });
        // The engine also knows keys that do not name the address, such as
        // what a correspondent's mail advertised.
        let reachable = able
            && !pgp_held
            && !vouched
            && match EmailAddress::parse(address) {
                Ok(address) => {
                    store
                        .encryption_recommendation(subject.account, vec![address], None)
                        .await?
                        != EncryptionRecommendation::Disable
                }
                Err(_) => false,
            };
        if !(pgp_held || reachable && !certificate) {
            openpgp.missing.push(address.clone());
        }
        if !(vouched || certificate && (pgp_held || reachable)) {
            smime.missing.push(address.clone());
        }
    }
    let everyone: Option<Vec<EmailAddress>> = subject
        .recipients
        .iter()
        .map(|address| EmailAddress::parse(address).ok())
        .collect();
    let advice = match everyone {
        Some(everyone) if able && !everyone.is_empty() => {
            store
                .encryption_recommendation(subject.account, everyone, subject.original)
                .await?
        }
        _ => EncryptionRecommendation::Disable,
    };
    Ok(Assessment {
        openpgp,
        smime,
        advice,
    })
}
