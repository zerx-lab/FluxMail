//! The notices above a message, as one stack: warnings always show, of the
//! rest only the one that matters most, and a row unfolds the others below
//! it. Once a notice is dealt with, the keyboard focus goes on to the next
//! one, or to the message.

use std::rc::Rc;

use fluxmail_proto::VerificationCode;
use nsh_core::{
    element::{AnyElement, after_answer},
    prelude::*,
};

use crate::{
    i18n::tr,
    ui::{self, reader as styled, reader::security::landing},
};

/// How much a notice matters, least first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Weight {
    /// States something that needs no answer.
    Fact,
    /// Offers something the message can do without.
    Offer,
    /// Someone waits for an answer.
    Request,
    /// The message cannot be read, or did not arrive.
    Problem,
    /// What the person has just asked for, or why it failed.
    Active,
    /// A security warning.
    Warning,
}

/// In the order they show in, which also decides between equal weights.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Phishing,
    Protection,
    Unsubscribe,
    Invitation,
    Receipt,
    Outcome,
    Translation,
}

const KINDS: usize = Kind::Translation as usize + 1;

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Phishing => "mail.reader.notices.phishing",
            Self::Protection => "mail.reader.notices.protection",
            Self::Unsubscribe => "mail.reader.notices.unsubscribe",
            Self::Invitation => "mail.reader.notices.invitation",
            Self::Receipt => "mail.reader.notices.receipt",
            Self::Outcome => "mail.reader.notices.outcome",
            Self::Translation => "mail.reader.notices.translation",
        }
    }
}

/// One notice: nothing while `weight` is `None`. `view` draws it where it is
/// unfolded, so its state must live outside.
pub(super) struct Notice {
    kind: Kind,
    weight: Memo<Option<Weight>>,
    view: Rc<dyn Fn() -> AnyElement>,
}

impl Notice {
    pub(super) fn new<E: IntoElement>(
        kind: Kind,
        weight: impl Fn() -> Option<Weight> + 'static,
        view: impl Fn() -> E + 'static,
    ) -> Self {
        Self {
            kind,
            weight: computed(weight),
            view: Rc::new(move || view().into_element()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Notice(Kind),
    Body,
}

/// Where the keyboard focus goes once a notice is dealt with.
#[derive(Clone, Copy)]
pub(super) struct Focus {
    /// The notice the person settled, and its weight before that.
    settled: Signal<Option<(Kind, Weight)>>,
    /// The person asked for more of the message itself.
    reading: Signal<bool>,
    /// What takes the focus for now. Tab stops at nothing else of the stack
    /// but its controls.
    target: Signal<Option<Target>>,
    notices: [ElementRef; KINDS],
    body: ElementRef,
}

impl Focus {
    pub(super) fn new() -> Self {
        Self {
            settled: signal(None),
            reading: signal(false),
            target: signal(None),
            notices: std::array::from_fn(|_| element_ref()),
            body: element_ref(),
        }
    }

    /// The person dealt with `kind`, whose weight `was` this: the focus
    /// moves on as soon as it has another, which can take a reload. Safe to
    /// call once the message is left.
    pub(super) fn settled(self, kind: Kind, was: Weight) {
        self.settled.try_set(Some((kind, was)));
    }

    /// The person had the message show more: the focus goes to its text.
    /// Safe to call once the message is left.
    pub(super) fn read_message(self) {
        self.reading.try_set(true);
    }

    /// Wraps the message's text, where the focus goes after the last notice.
    /// It fills the column only while `loading`: what follows the message
    /// stays right below it.
    pub(super) fn body(
        self,
        loading: impl Fn() -> bool + 'static,
        content: impl IntoElement,
    ) -> View {
        self.region(Target::Body, self.body, "mail.reader.body")
            .w_full()
            .style_when(loading, |style| style.flex_grow(1.0))
            .child(content)
    }

    fn region(self, target: Target, element: ElementRef, name: &'static str) -> View {
        landing(tr(name), move || self.target.get() == Some(target))
            .element_ref(&element)
            .on_blur(move || {
                if self.target.get_untracked() == Some(target) {
                    self.target.set(None);
                }
            })
    }

    fn notice(self, kind: Kind) -> ElementRef {
        let [
            phishing,
            protection,
            unsubscribe,
            invitation,
            receipt,
            outcome,
            translation,
        ] = self.notices;
        match kind {
            Kind::Phishing => phishing,
            Kind::Protection => protection,
            Kind::Unsubscribe => unsubscribe,
            Kind::Invitation => invitation,
            Kind::Receipt => receipt,
            Kind::Outcome => outcome,
            Kind::Translation => translation,
        }
    }

    fn go(self, target: Target) {
        self.target.set(Some(target));
        let element = match target {
            Target::Notice(kind) => self.notice(kind),
            Target::Body => self.body,
        };
        // The target is on the screen, and takes the focus, only after this
        // update.
        after_answer(move || element.focus());
    }
}

/// `code` is the sign-in code the message carries.
pub(super) fn stack(
    focus: Focus,
    notices: Vec<Notice>,
    code: impl Fn() -> Option<VerificationCode> + 'static,
) -> View {
    // The notices the row unfolded, while it is open. They stay below it
    // even if their weight changes, so none moves while it is being used.
    let unfolded = signal(None::<Vec<Kind>>);
    let below = move |kind: Kind| {
        unfolded.with(|unfolded| unfolded.as_ref().is_some_and(|kinds| kinds.contains(&kind)))
    };
    let weights: Vec<_> = notices
        .iter()
        .map(|notice| (notice.kind, notice.weight))
        .collect();
    let present = computed(move || {
        weights
            .iter()
            .filter_map(|(kind, weight)| Some((*kind, weight.get()?)))
            .collect::<Vec<_>>()
    });
    let folded = computed(move || present.with(|present| foldable(present)));
    // From top to bottom.
    let open = computed(move || {
        let all = unfolded.with(Option::is_some);
        let mut open = folded.with(|folded| {
            present.with(|present| {
                present
                    .iter()
                    .map(|(kind, _)| *kind)
                    .filter(|kind| all || !folded.contains(kind))
                    .collect::<Vec<_>>()
            })
        });
        open.sort_by_key(|kind| below(*kind));
        open
    });
    effect(move || {
        let Some((kind, was)) = focus.settled.get() else {
            return;
        };
        let now = present.with(|present| {
            present
                .iter()
                .find_map(|(other, weight)| (*other == kind).then_some(*weight))
        });
        if now == Some(was) {
            return;
        }
        let next = open.with(|open| {
            open.iter()
                .copied()
                .find(|other| *other != kind || now == Some(Weight::Warning))
        });
        focus.settled.set(None);
        focus.go(next.map_or(Target::Body, Target::Notice));
    });

    effect(move || {
        if focus.reading.get() {
            focus.reading.set(false);
            focus.go(Target::Body);
        }
    });

    let title = move || {
        folded.with(|folded| match folded.len() {
            1 => nsh_core::t!("mail.reader.notices.more_one"),
            count => nsh_core::t!("mail.reader.notices.more_many", count = count),
        })
    };
    let names = move || {
        folded.with(|folded| {
            let names: Vec<_> = folded.iter().map(|kind| tr(kind.name())()).collect();
            names.join(" · ")
        })
    };
    let part = |under: bool| {
        notices
            .iter()
            .map(|notice| {
                let kind = notice.kind;
                let view = Rc::clone(&notice.view);
                when(
                    move || open.with(|open| open.contains(&kind)) && below(kind) == under,
                    move || {
                        focus
                            .region(Target::Notice(kind), focus.notice(kind), kind.name())
                            .child(view())
                    },
                )
            })
            .collect::<Vec<_>>()
    };
    view()
        .gap_2()
        .children(part(false))
        .child(dynamic(move || code().map(styled::verification_row)))
        .child(when(
            move || folded.with(|folded| !folded.is_empty()),
            move || {
                ui::compact_disclosure_button(title, names, move || unfolded.with(Option::is_some))
                    .test_id("reader-more-notices")
                    .on_press(move || {
                        let kinds = folded.get_untracked();
                        unfolded.update(|unfolded| {
                            *unfolded = if unfolded.is_some() {
                                None
                            } else {
                                Some(kinds)
                            };
                        });
                    })
            },
        ))
        .children(part(true))
}

/// The notices that make way: all but the warnings and what the person is
/// at, or but the first of the greatest weight when there are none of those.
fn foldable(present: &[(Kind, Weight)]) -> Vec<Kind> {
    let top = present.iter().map(|(_, weight)| *weight).max();
    let lead = present
        .iter()
        .find(|(_, weight)| Some(*weight) == top)
        .map(|(kind, _)| *kind);
    present
        .iter()
        .filter(|(kind, weight)| *weight < Weight::Active && Some(*kind) != lead)
        .map(|(kind, _)| *kind)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_weightiest_notice_stays_open_and_warnings_never_fold() {
        use Kind::{Outcome, Phishing, Protection, Receipt, Translation};
        use Weight::{Active, Fact, Offer, Problem, Request, Warning};
        for (present, expected) in [
            (vec![], vec![]),
            (vec![(Outcome, Fact)], vec![]),
            (
                vec![(Receipt, Request), (Translation, Offer)],
                vec![Translation],
            ),
            (
                vec![(Protection, Problem), (Receipt, Request)],
                vec![Receipt],
            ),
            // The first of two equals.
            (
                vec![(Outcome, Offer), (Translation, Offer)],
                vec![Translation],
            ),
            (
                vec![
                    (Phishing, Warning),
                    (Receipt, Request),
                    (Translation, Offer),
                ],
                vec![Receipt, Translation],
            ),
            (
                vec![
                    (Phishing, Warning),
                    (Protection, Warning),
                    (Receipt, Active),
                    (Outcome, Fact),
                ],
                vec![Outcome],
            ),
        ] {
            assert_eq!(foldable(&present), expected, "{present:?}");
        }
    }
}
