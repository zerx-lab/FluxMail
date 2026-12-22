//! The notices about the message's own content: phishing, blocked remote
//! content and the translation shown.

use std::rc::Rc;

use fluxmail_proto::{MessageId, RemoteContentRule, VerificationCode};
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
    trackers: u32,
    hidden_images: u32,
    can_inspect: bool,
}

/// What the notice about remote content reads and changes.
#[derive(Clone, Copy)]
pub(super) struct RemoteContent {
    pub(super) store: Store,
    /// The message shown: leaving it cancels a load.
    pub(super) owner: Owner,
    pub(super) id: MessageId,
    pub(super) body: BodyHandle,
    pub(super) prepared_html: Memo<Option<Rc<PreparedHtml>>>,
    pub(super) sender_address: Memo<Option<String>>,
    pub(super) web_unavailable: Signal<bool>,
    pub(super) once_remote_html: Signal<Option<String>>,
    pub(super) loading: Signal<bool>,
    pub(super) inspecting: Signal<bool>,
}

impl RemoteContent {
    /// `code` shares the notice's line.
    pub(super) fn notice(
        self,
        focus: Focus,
        code: impl Fn() -> Option<VerificationCode> + 'static,
    ) -> Notice {
        let blocked = computed(move || self.blocked());
        Notice::new(
            Kind::Remote,
            move || {
                blocked.get().map(|blocked| {
                    if blocked.remote > 0 {
                        Weight::Offer
                    } else {
                        Weight::Fact
                    }
                })
            },
            {
                let code = Rc::new(code);
                move || {
                    let code = Rc::clone(&code);
                    dynamic(move || {
                        let banner = self.banner(focus, blocked.get()?).into_element();
                        Some(styled::notice_row(Some(banner), code()))
                    })
                }
            },
        )
    }

    fn blocked(self) -> Option<Blocked> {
        let (allowed, remote, raw_trackers, can_inspect) = self.body.with(|body| {
            let body = body?;
            body.safe_html.as_ref()?;
            Some((
                body.remote_allowed,
                body.blocked_remote,
                body.html.as_deref().map_or(0, count_raw_tracking_pixels),
                body.html.is_some() || body.safe_html.is_some(),
            ))
        })?;
        if self.web_unavailable.get() {
            return None;
        }
        let blocked = if allowed || self.once_remote_html.with(Option::is_some) {
            let (trackers, hidden_images) = self.prepared_html.with(|html| {
                html.as_ref().map_or((0, 0), |html| {
                    (html.trackers_blocked, html.hidden_images_blocked)
                })
            });
            Blocked {
                remote: 0,
                trackers,
                hidden_images,
                can_inspect,
            }
        } else {
            Blocked {
                remote,
                trackers: raw_trackers,
                hidden_images: 0,
                can_inspect,
            }
        };
        (blocked.remote > 0 || blocked.trackers > 0 || blocked.hidden_images > 0).then_some(blocked)
    }

    fn banner(self, focus: Focus, blocked: Blocked) -> impl IntoElement {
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
        styled::remote_content_banner(
            blocked.remote,
            blocked.trackers,
            blocked.hidden_images,
            move || loading.get(),
            sender.is_some(),
            blocked.can_inspect,
            move || inspecting.set(true),
            move || {
                if loading.get_untracked() {
                    return;
                }
                loading.set(true);
                // Drawing the notice again must not cancel this request.
                // Leaving the message still cancels it.
                owner.run(|| {
                    spawn(async move {
                        match store.remote_html(id).await {
                            Ok(Some(html)) => batch(|| {
                                once_remote_html.set(Some(html));
                                focus.settled(Kind::Remote, Weight::Offer);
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
                        Ok(()) => focus.settled(Kind::Remote, Weight::Offer),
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
