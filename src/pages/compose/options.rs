//! The delivery options an account's server offers for a message. One the
//! server lacks is not shown; one already chosen stays visible, with a way to
//! take it off, because the engine never sends a message without it.

use fluxmail_proto::{
    AccountId, DeliverBy, DeliverByMode, Draft, DsnNotify, DsnRequest, HoldLimit,
    SubmissionCapabilities,
};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    mail_security::format_file_size,
    store::{ComposeSender, Message, Store},
    ui::{self, ButtonSize, Icon, IconSize, Variant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SizeNotice {
    Unknown,
    Advertised(u64),
}

fn size_notice(bytes: u64, limit: Option<u64>) -> Option<SizeNotice> {
    match limit {
        // MIME base64 wraps every 76 characters. Headers, body, signature and
        // encryption add more; only the final encoded message is authoritative.
        Some(limit) => {
            let base64 = bytes.div_ceil(3).saturating_mul(4);
            let encoded = base64.saturating_add(base64.div_ceil(76).saturating_mul(2));
            (encoded > limit).then_some(SizeNotice::Advertised(limit))
        }
        None => (bytes > 20 * 1024 * 1024).then_some(SizeNotice::Unknown),
    }
}

const HOUR: u32 = 3_600;
/// The deadlines offered, in seconds.
const DEADLINES: [(u32, &str); 3] = [
    (HOUR, "compose.options.within_hour"),
    (4 * HOUR, "compose.options.within_four_hours"),
    (24 * HOUR, "compose.options.within_day"),
];

/// What the writer asked of the servers on the way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct DeliveryChoice {
    report: bool,
    require_tls: bool,
    within: Option<u32>,
}

impl DeliveryChoice {
    /// What was asked for `draft`.
    pub(super) fn of(draft: &Draft) -> Self {
        Self {
            report: draft.dsn.is_some(),
            require_tls: draft.require_tls,
            within: draft.deliver_by.map(|deadline| deadline.seconds),
        }
    }

    pub(super) fn apply(self, draft: &mut Draft) {
        draft.dsn = self.report.then_some(DsnRequest {
            notify: DsnNotify::On {
                success: true,
                failure: true,
                delay: true,
            },
            ret: None,
            envelope_id: None,
        });
        draft.require_tls = self.require_tls;
        draft.deliver_by = self.within.map(|seconds| DeliverBy {
            seconds,
            mode: DeliverByMode::Return,
            trace: false,
        });
    }

    /// What is left of the choice on a server with `offered`.
    fn supported(self, offered: &SubmissionCapabilities) -> Self {
        Self {
            report: self.report && offered.dsn,
            require_tls: self.require_tls && offered.require_tls,
            within: self
                .within
                .filter(|seconds| offered.deliver_by.is_some_and(|least| least <= *seconds)),
        }
    }
}

type Answer = Result<SubmissionCapabilities, Message>;

#[derive(Clone, Copy)]
pub(super) struct Options<E: 'static> {
    store: Store,
    sender: Signal<ComposeSender>,
    choice: Signal<DeliveryChoice>,
    answer: Signal<Option<(AccountId, Answer)>>,
    asked: Signal<u64>,
    busy: Signal<bool>,
    edit: E,
}

impl<E: Fn() + Copy + 'static> Options<E> {
    /// Asks what the sender's account offers, again whenever it changes.
    pub(super) fn start(
        store: Store,
        sender: Signal<ComposeSender>,
        choice: Signal<DeliveryChoice>,
        busy: Signal<bool>,
        edit: E,
    ) -> Self {
        let options = Self {
            store,
            sender,
            choice,
            answer: signal(None),
            asked: signal(0),
            busy,
            edit,
        };
        let account = computed(move || sender.with(|sender| sender.account));
        effect(move || {
            let revision = options.asked.get();
            let account = account.get();
            spawn(async move {
                let answer = store.submission_capabilities(account).await;
                if options.asked.get_untracked() == revision
                    && sender.with_untracked(|current| current.account == account)
                {
                    options.answer.set(Some((account, answer)));
                }
            });
        });
        options
    }

    /// The answer for the account sending now (tracked).
    fn offers<R>(self, read: impl FnOnce(&SubmissionCapabilities) -> R) -> Option<R> {
        let account = self.sender.with(|sender| sender.account);
        self.answer.with(|answer| match answer {
            Some((about, Ok(offered))) if *about == account => Some(read(offered)),
            _ => None,
        })
    }

    /// How long the server holds mail it cannot give back; `None` when it does
    /// not, or when it gives mail back and there is nothing to choose.
    pub(super) fn hold_limit(self) -> Option<HoldLimit> {
        let account = self.sender.with(|sender| sender.account);
        if self.store.server_returns_held_mail(account) {
            return None;
        }
        self.offers(|offered| offered.future_release).flatten()
    }

    fn update(self, change: impl FnOnce(&mut DeliveryChoice)) {
        self.choice.update(change);
        (self.edit)();
    }

    /// Rows for the menu that holds the message's other options.
    pub(super) fn items(self) -> Vec<AnyElement> {
        let choice = self.choice;
        let toggle = move |shown: fn(&SubmissionCapabilities) -> bool,
                           label: &'static str,
                           on: fn(&DeliveryChoice) -> bool,
                           flip: fn(&mut DeliveryChoice)| {
            when(
                move || choice.with(on) || self.offers(shown).unwrap_or(false),
                move || {
                    ui::check_menu_item(
                        tr(label),
                        move || choice.with(on),
                        move || self.update(flip),
                    )
                    .disabled(self.busy)
                },
            )
            .into_element()
        };
        let mut items = vec![
            toggle(
                |offered| offered.dsn,
                "compose.options.report",
                |choice| choice.report,
                |choice| choice.report = !choice.report,
            ),
            toggle(
                |offered| offered.require_tls,
                "compose.options.require_tls",
                |choice| choice.require_tls,
                |choice| choice.require_tls = !choice.require_tls,
            ),
        ];
        items.extend(DEADLINES.map(|(seconds, label)| {
            let chosen = move || choice.with(|choice| choice.within == Some(seconds));
            when(
                move || {
                    chosen()
                        || self
                            .offers(|offered| {
                                offered.deliver_by.is_some_and(|least| least <= seconds)
                            })
                            .unwrap_or(false)
                },
                move || {
                    ui::check_menu_item(tr(label), chosen, move || {
                        self.update(|choice| {
                            choice.within = (choice.within != Some(seconds)).then_some(seconds);
                        });
                    })
                    .disabled(self.busy)
                },
            )
            .into_element()
        }));
        // A server nobody has talked to yet may offer more: say so rather than
        // leave the options out without a word.
        items.push(
            when(
                move || {
                    self.offers(|offered| offered.observed_at.is_none())
                        .unwrap_or(false)
                        && self
                            .store
                            .sends_by_smtp(self.sender.with(|sender| sender.account))
                },
                || ui::menu_item(None, tr("compose.options.unobserved"), || {}).disabled(true),
            )
            .into_element(),
        );
        items.push(
            when(
                move || {
                    self.answer
                        .with(|answer| matches!(answer, Some((_, Err(_)))))
                },
                move || {
                    ui::menu_item(
                        Some(Icon::Refresh),
                        tr("compose.options.ask_again"),
                        move || {
                            self.asked.update(|asked| *asked = asked.wrapping_add(1));
                        },
                    )
                },
            )
            .into_element(),
        );
        items
    }

    /// Says what stands between the message and this account's server: chosen
    /// options it lacks, or `size` (in bytes, as attached) over its limit.
    pub(super) fn notice(self, size: impl Fn() -> u64 + Copy + 'static) -> impl IntoElement {
        let choice = self.choice;
        let unsupported = computed(move || {
            let choice = choice.get();
            self.offers(|offered| choice.supported(offered) != choice)
                .unwrap_or(false)
        });
        let limit = computed(move || {
            size_notice(size(), self.offers(|offered| offered.max_size).flatten())
        });
        view()
            .child(when(unsupported, move || {
                ui::compose_header_row(
                    SharedString::default(),
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(180.0))
                                .child(ui::inline_error(tr("compose.options.unsupported"))),
                        )
                        .child(
                            ui::sized_button(
                                Variant::Outline,
                                ButtonSize::Sm,
                                tr("compose.options.drop"),
                            )
                            .disabled(self.busy)
                            .on_press(move || {
                                let kept = untracked(|| {
                                    self.offers(|offered| choice.get().supported(offered))
                                });
                                if let Some(kept) = kept {
                                    self.update(|choice| *choice = kept);
                                }
                            }),
                        ),
                    None,
                )
            }))
            .child(when(
                move || limit.get().is_some(),
                move || {
                    ui::compose_header_row(
                        SharedString::default(),
                        view()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(
                                ui::icon(Icon::CircleAlert, IconSize::Sm)
                                    .text_color(move || nsh_base::theme().muted_foreground),
                            )
                            .child(ui::note(move || match limit.get() {
                                Some(SizeNotice::Advertised(bytes)) => nsh_core::t!(
                                    "compose.options.too_large",
                                    limit = format_file_size(bytes)
                                ),
                                Some(SizeNotice::Unknown) => {
                                    nsh_core::t!("compose.files.unknown_limit")
                                }
                                None => String::new(),
                            })),
                        None,
                    )
                },
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::{SizeNotice, size_notice};

    #[test]
    fn warning_uses_wire_overhead_and_only_falls_back_when_unknown() {
        let large = 20 * 1024 * 1024;
        assert_eq!(size_notice(large, None), None);
        assert_eq!(size_notice(large + 1, None), Some(SizeNotice::Unknown));
        assert_eq!(size_notice(large + 1, Some(40 * 1024 * 1024)), None);
        assert_eq!(size_notice(57, Some(78)), None);
        assert_eq!(size_notice(58, Some(78)), Some(SizeNotice::Advertised(78)));
        assert_eq!(
            size_notice(u64::MAX, Some(100)),
            Some(SizeNotice::Advertised(100))
        );
    }
}
