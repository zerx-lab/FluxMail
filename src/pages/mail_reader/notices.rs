//! What the reader says about the message's own content: the phishing and
//! translation notices, and the corner mark for blocked remote content.

use std::rc::Rc;

use fluxmail_proto::{MessageId, RemoteContentRule};
use nsh_core::prelude::*;

use super::{
    BodyHandle, TranslatedMessage,
    stack::{Focus, Kind, Notice, Weight},
};
use crate::{
    mail_security::{PreparedHtml, count_raw_tracking_pixels},
    store::{Message, Store, TranslationTarget},
    ui::reader as styled,
};

pub(super) fn phishing(is_phishing: Memo<bool>) -> Notice {
    Notice::new(
        Kind::Phishing,
        move || is_phishing.get().then_some(Weight::Warning),
        styled::phishing_banner,
    )
}

/// What the reader kept from loading.
#[derive(Clone, Copy, PartialEq)]
struct Blocked {
    remote: u32,
    /// Some of it loads once the person allows it.
    can_load: bool,
    trackers: u32,
    hidden_images: u32,
    can_inspect: bool,
}

/// What the mark for remote content reads and changes.
#[derive(Clone, Copy)]
pub(super) struct RemoteContent {
    pub(super) store: Store,
    /// The message shown: leaving it cancels a load.
    pub(super) owner: Owner,
    pub(super) id: MessageId,
    pub(super) body: BodyHandle,
    pub(super) prepared_html: Memo<Option<Rc<PreparedHtml>>>,
    pub(super) sender_address: Memo<Option<String>>,
    /// Marked as phishing, or its sender is not who it claims to be.
    pub(super) suspicious: Memo<bool>,
    /// A rule for the sender would cover this message, and there is none yet.
    pub(super) can_allow_sender: Memo<bool>,
    pub(super) web_unavailable: Signal<bool>,
    /// What can load does.
    pub(super) shows_remote: Memo<bool>,
    /// The sender is allowed, and only the check of who they are is awaited.
    pub(super) awaits_sender: Memo<bool>,
    pub(super) once_remote_html: Signal<Option<String>>,
    pub(super) loading: Signal<bool>,
    pub(super) inspecting: Signal<bool>,
}

impl RemoteContent {
    /// Floats over the message while something is blocked or was stripped.
    pub(super) fn mark(self, focus: Focus) -> impl IntoElement {
        let blocked = computed(move || self.blocked());
        dynamic(move || Some(self.styled_mark(focus, blocked.get()?).into_element()))
    }

    fn blocked(self) -> Option<Blocked> {
        let (remote, unloadable, raw_trackers, can_inspect) = self.body.with(|body| {
            let body = body?;
            body.safe_html.as_ref()?;
            Some((
                // The engine blocks nothing for an allowed sender, but the
                // reader does until the sender is checked.
                body.blocked_remote
                    .max(body.loadable_remote.saturating_add(body.unloadable_remote)),
                body.unloadable_remote,
                body.html.as_deref().map_or(0, count_raw_tracking_pixels),
                body.html.is_some() || body.safe_html.is_some(),
            ))
        })?;
        if self.web_unavailable.get() || self.awaits_sender.get() {
            return None;
        }
        let blocked = if self.shows_remote.get() {
            let (trackers, hidden_images) = self.prepared_html.with(|html| {
                html.as_ref().map_or((0, 0), |html| {
                    (html.trackers_blocked, html.hidden_images_blocked)
                })
            });
            Blocked {
                remote: unloadable,
                can_load: false,
                trackers,
                hidden_images,
                can_inspect,
            }
        } else {
            Blocked {
                remote,
                can_load: remote > unloadable,
                trackers: raw_trackers,
                hidden_images: 0,
                can_inspect,
            }
        };
        (blocked.remote > 0 || blocked.trackers > 0 || blocked.hidden_images > 0).then_some(blocked)
    }

    fn styled_mark(self, focus: Focus, blocked: Blocked) -> impl IntoElement {
        let Self {
            store,
            owner,
            id,
            once_remote_html,
            loading,
            inspecting,
            ..
        } = self;
        let sender = self.sender_address.get();
        // Read where they show: the sender's check ending must not rebuild
        // the mark, which would close its open menu.
        let (suspicious, can_allow_sender) = (self.suspicious, self.can_allow_sender);
        styled::remote_content_mark(
            move || suspicious.get(),
            blocked.remote,
            blocked.can_load,
            blocked.trackers,
            blocked.hidden_images,
            move || loading.get(),
            move || can_allow_sender.get(),
            blocked.can_inspect,
            move || inspecting.set(true),
            move || {
                if loading.get_untracked() {
                    return;
                }
                loading.set(true);
                // Drawing the mark again must not cancel this request.
                // Leaving the message still cancels it.
                owner.run(|| {
                    spawn(async move {
                        match store.remote_html(id).await {
                            Ok(Some(html)) => batch(|| {
                                once_remote_html.set(Some(html));
                                focus.read_message();
                            }),
                            Ok(None) => {
                                store.report("notifications.message_action", Message::MailOperation)
                            }
                            Err(error) => store.report("notifications.message_action", error),
                        }
                        loading.set(false);
                    });
                });
            },
            move || {
                let Some(address) = sender.clone() else {
                    return;
                };
                if loading.get_untracked() {
                    return;
                }
                loading.set(true);
                store.run_operation(async move {
                    match store
                        .allow_remote_content(RemoteContentRule::Sender(address))
                        .await
                    {
                        Ok(()) => focus.read_message(),
                        Err(error) => store.report("notifications.message_action", error),
                    }
                    loading.try_set(false);
                });
            },
        )
    }
}

/// The translation shown instead of the message, or being made.
/// `default_target` is the code of the language to translate into.
pub(super) fn translation(
    focus: Focus,
    translated: Signal<Option<Rc<TranslatedMessage>>>,
    showing: Signal<bool>,
    translating: Signal<bool>,
    default_target: impl Fn() -> String + Copy + 'static,
    retranslate: impl Fn(String) + Copy + 'static,
    dismiss: impl Fn() + Copy + 'static,
) -> Notice {
    Notice::new(
        Kind::Translation,
        move || {
            if translating.get() {
                Some(Weight::Active)
            } else {
                translated.with(Option::is_some).then_some(Weight::Offer)
            }
        },
        move || {
            dynamic(move || {
                let loading = translating.get();
                let current = translated.get();
                if !loading && current.is_none() {
                    return None;
                }
                let summary = match &current {
                    Some(current) if !loading => translation_summary(current, showing.get()),
                    _ => nsh_core::t!("mail.reader.translating"),
                };
                let target =
                    current.map_or_else(default_target, |current| current.target_code.clone());
                Some(styled::translation_banner(
                    loading,
                    showing.get(),
                    summary.into(),
                    target,
                    move || showing.update(|showing| *showing = !*showing),
                    move |target| retranslate(target.resolved_code()),
                    move || {
                        batch(|| {
                            dismiss();
                            focus.settled(Kind::Translation, Weight::Offer);
                        });
                    },
                ))
            })
        },
    )
}

fn translation_summary(translation: &TranslatedMessage, showing: bool) -> String {
    let target = TranslationTarget::display_name(&translation.target_code);
    if !showing {
        return nsh_core::t!("mail.reader.original_shown", target = target);
    }
    let provider = translation.provider_label.as_ref();
    match translation.detected_source.as_deref() {
        Some(source) => nsh_core::t!(
            "mail.reader.translated_from_to",
            source = TranslationTarget::display_name(source),
            target = target,
            provider = provider
        ),
        None => nsh_core::t!(
            "mail.reader.translated_to",
            target = target,
            provider = provider
        ),
    }
}
