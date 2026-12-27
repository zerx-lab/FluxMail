//! Condition fields and provider-specific choices.

use std::rc::Rc;

use fluxmail_proto::{MatchKind, RuleCondition, TextMatch};
use nsh_core::prelude::*;

use super::{RuleSupport, match_picker};
use crate::{
    i18n::tr,
    mail_security::format_file_size,
    ui::{self, Variant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    From,
    To,
    Subject,
    Body,
    Header,
    Larger,
    Smaller,
    Attachment,
    EnvelopeFrom,
    EnvelopeTo,
    Spam,
    Virus,
    Duplicate,
}

impl Kind {
    const ALL: [Self; 13] = [
        Self::From,
        Self::To,
        Self::Subject,
        Self::Body,
        Self::Header,
        Self::Larger,
        Self::Smaller,
        Self::Attachment,
        Self::EnvelopeFrom,
        Self::EnvelopeTo,
        Self::Spam,
        Self::Virus,
        Self::Duplicate,
    ];

    fn key(self) -> &'static str {
        match self {
            Self::From => "rules.from",
            Self::To => "rules.to",
            Self::Subject => "rules.subject",
            Self::Body => "rules.body",
            Self::Header => "rules.header",
            Self::Larger => "rules.larger",
            Self::Smaller => "rules.smaller",
            Self::Attachment => "rules.attachment",
            Self::EnvelopeFrom => "rules.envelope_from",
            Self::EnvelopeTo => "rules.envelope_to",
            Self::Spam => "rules.spam",
            Self::Virus => "rules.virus",
            Self::Duplicate => "rules.duplicate",
        }
    }

    fn supported(self, host: RuleSupport) -> bool {
        match self {
            Self::Header => host != RuleSupport::Outlook,
            Self::EnvelopeFrom | Self::EnvelopeTo | Self::Spam | Self::Virus | Self::Duplicate => {
                matches!(host, RuleSupport::Local | RuleSupport::Sieve)
            }
            _ => true,
        }
    }

    fn modes(self, host: RuleSupport) -> &'static [MatchKind] {
        if matches!(host, RuleSupport::Local | RuleSupport::Sieve) {
            &[
                MatchKind::Contains,
                MatchKind::Is,
                MatchKind::Matches,
                MatchKind::Regex,
            ]
        } else if matches!(self, Self::From | Self::To) {
            &[MatchKind::Contains, MatchKind::Is]
        } else {
            &[MatchKind::Contains]
        }
    }
}

fn parts(condition: &RuleCondition) -> (Kind, Option<&TextMatch>) {
    match condition {
        RuleCondition::From(m) => (Kind::From, Some(m)),
        RuleCondition::To(m) => (Kind::To, Some(m)),
        RuleCondition::Subject(m) => (Kind::Subject, Some(m)),
        RuleCondition::Body(m) => (Kind::Body, Some(m)),
        RuleCondition::Header { value, .. } => (Kind::Header, Some(value)),
        RuleCondition::LargerThan(_) => (Kind::Larger, None),
        RuleCondition::SmallerThan(_) => (Kind::Smaller, None),
        RuleCondition::HasAttachment => (Kind::Attachment, None),
        RuleCondition::EnvelopeFrom(m) => (Kind::EnvelopeFrom, Some(m)),
        RuleCondition::EnvelopeTo(m) => (Kind::EnvelopeTo, Some(m)),
        RuleCondition::SpamScore { .. } => (Kind::Spam, None),
        RuleCondition::Virus { .. } => (Kind::Virus, None),
        RuleCondition::Duplicate { .. } => (Kind::Duplicate, None),
    }
}

pub(in crate::pages::settings::rules) fn condition_label(condition: &RuleCondition) -> String {
    let (kind, matcher) = parts(condition);
    let field = match condition {
        RuleCondition::Header { name, .. } => name.clone(),
        _ => nsh_core::t!(kind.key()),
    };
    let value = match condition {
        RuleCondition::LargerThan(bytes) | RuleCondition::SmallerThan(bytes) => {
            Some(format_file_size(*bytes))
        }
        RuleCondition::SpamScore { at_least, .. } => Some(at_least.to_string()),
        _ => matcher.map(|matcher| matcher.value.clone()),
    };
    let negated = match condition {
        RuleCondition::SpamScore { negated, .. }
        | RuleCondition::Virus { negated }
        | RuleCondition::Duplicate { negated, .. } => *negated,
        _ => matcher.is_some_and(|matcher| matcher.negated),
    };
    let label = match value {
        Some(value) => nsh_core::t!("rules.condition_summary", field = field, value = value),
        None => field,
    };
    if negated {
        nsh_core::t!("rules.condition_negated", condition = label)
    } else {
        label
    }
}

pub(super) fn blank() -> RuleCondition {
    RuleCondition::Subject(TextMatch {
        how: MatchKind::Contains,
        value: String::new(),
        negated: false,
    })
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Line {
    key: u64,
    kind: Signal<Kind>,
    how: Signal<MatchKind>,
    header: Signal<String>,
    text: Signal<String>,
    amount: Signal<String>,
    negate: Signal<bool>,
}

impl Line {
    pub(super) fn new(key: u64, value: RuleCondition) -> Self {
        let (kind, matcher) = parts(&value);
        let how = matcher.map_or(MatchKind::Contains, |m| m.how);
        let mut negate = matcher.is_some_and(|m| m.negated);
        let mut text = matcher.map_or_else(String::new, |m| m.value.clone());
        let (header, amount) = match value {
            RuleCondition::Header { name, .. } => (name, String::new()),
            RuleCondition::LargerThan(bytes) | RuleCondition::SmallerThan(bytes) => {
                (String::new(), bytes.to_string())
            }
            RuleCondition::SpamScore { at_least, negated } => {
                negate = negated;
                (String::new(), at_least.to_string())
            }
            RuleCondition::Virus { negated } => {
                negate = negated;
                (String::new(), String::new())
            }
            RuleCondition::Duplicate {
                header,
                seconds,
                negated,
            } => {
                negate = negated;
                (
                    header.unwrap_or_default(),
                    seconds.map(|s| s.to_string()).unwrap_or_default(),
                )
            }
            RuleCondition::From(m)
            | RuleCondition::To(m)
            | RuleCondition::Subject(m)
            | RuleCondition::Body(m)
            | RuleCondition::EnvelopeFrom(m)
            | RuleCondition::EnvelopeTo(m) => {
                text = m.value;
                (String::new(), String::new())
            }
            RuleCondition::HasAttachment => (String::new(), String::new()),
        };
        Self {
            key,
            kind: signal(kind),
            how: signal(how),
            header: signal(header),
            text: signal(text),
            amount: signal(amount),
            negate: signal(negate),
        }
    }

    pub(super) fn key(&self) -> u64 {
        self.key
    }

    /// Raw editor state, including incomplete values. The validation binding
    /// subscribes to the text in place; only a discard check needs a copy.
    pub(super) fn inputs(self) -> (impl PartialEq, [Signal<String>; 3]) {
        (
            (self.kind.get(), self.how.get(), self.negate.get()),
            [self.header, self.text, self.amount],
        )
    }

    pub(super) fn value(&self) -> Result<RuleCondition, &'static str> {
        use RuleCondition as Condition;
        let negated = self.negate.get_untracked();
        let matching = || {
            let value = self.text.get_untracked();
            if value.trim().is_empty() {
                return Err("rules.error.value");
            }
            Ok(TextMatch {
                how: self.how.get_untracked(),
                value,
                negated,
            })
        };
        let bytes = || {
            self.amount
                .with_untracked(|amount| amount.trim().parse().map_err(|_| "rules.error.amount"))
        };
        let header = || self.header.with_untracked(|name| name.trim().to_owned());
        Ok(match self.kind.get_untracked() {
            Kind::From => Condition::From(matching()?),
            Kind::To => Condition::To(matching()?),
            Kind::Subject => Condition::Subject(matching()?),
            Kind::Body => Condition::Body(matching()?),
            Kind::Header => {
                let name = header();
                if name.is_empty() {
                    return Err("rules.error.header");
                }
                Condition::Header {
                    name,
                    value: matching()?,
                }
            }
            Kind::EnvelopeFrom => Condition::EnvelopeFrom(matching()?),
            Kind::EnvelopeTo => Condition::EnvelopeTo(matching()?),
            Kind::Larger => Condition::LargerThan(bytes()?),
            Kind::Smaller => Condition::SmallerThan(bytes()?),
            Kind::Attachment => Condition::HasAttachment,
            Kind::Spam => {
                let at_least = self
                    .amount
                    .with_untracked(|amount| amount.trim().parse::<u8>().ok())
                    .filter(|score| (1..=10).contains(score))
                    .ok_or("rules.error.spam")?;
                Condition::SpamScore { at_least, negated }
            }
            Kind::Virus => Condition::Virus { negated },
            Kind::Duplicate => {
                let header = header();
                let seconds = self.amount.with_untracked(|amount| {
                    let amount = amount.trim();
                    if amount.is_empty() {
                        return Ok(None);
                    }
                    amount
                        .parse::<u32>()
                        .map(Some)
                        .map_err(|_| "rules.error.amount")
                })?;
                Condition::Duplicate {
                    header: (!header.is_empty()).then_some(header),
                    seconds,
                    negated,
                }
            }
        })
    }
}

pub(super) fn row(
    line: Line,
    host: RuleSupport,
    submit: Rc<dyn Fn()>,
    remove: impl Fn() + 'static,
) -> impl IntoElement {
    let initial = line.kind.get_untracked();
    let options = Kind::ALL
        .into_iter()
        .filter(|kind| kind.supported(host) || *kind == initial)
        .map(|kind| (kind, kind.key()))
        .collect();
    view()
        .gap_2()
        .child(super::super::menu_option(
            "rules.condition_kind",
            line.kind,
            options,
            Kind::key,
        ))
        .child(dynamic(move || {
            let kind = line.kind.get();
            let body = view().gap_2();
            let field = |label: &'static str, value: Signal<String>| {
                let submit = Rc::clone(&submit);
                ui::text_field(label, value)
                    .inline()
                    .on_submit(move || submit())
            };
            match kind {
                Kind::Larger | Kind::Smaller => body.child(field("rules.bytes", line.amount)),
                Kind::Attachment => body,
                Kind::Spam => body
                    .child(field("rules.score", line.amount))
                    .child(negation(line)),
                Kind::Virus => body.child(negation(line)),
                Kind::Duplicate => body
                    .child(
                        field("rules.header_name", line.header)
                            .code()
                            .placeholder("common.optional"),
                    )
                    .child(field("rules.seconds", line.amount).placeholder("common.optional"))
                    .child(negation(line)),
                _ => {
                    let available = kind.modes(host);
                    if !available.contains(&line.how.get_untracked()) {
                        line.how.set(MatchKind::Contains);
                    }
                    body.when(kind == Kind::Header, |body| {
                        body.child(field("rules.header_name", line.header).code())
                            .child(
                                (host == RuleSupport::Gmail)
                                    .then(|| ui::note(tr("rules.gmail_headers"))),
                            )
                    })
                    .child(
                        (available.len() > 1)
                            .then(|| match_picker(line.how, available.iter().copied())),
                    )
                    .child(field("rules.value", line.text).code())
                    .child(negation(line))
                }
            }
        }))
        .child(
            ui::button(Variant::Ghost, tr("rules.remove_condition"))
                .self_end()
                .on_press(remove),
        )
}

fn negation(line: Line) -> impl IntoElement {
    ui::switch_row(
        "rules.negated",
        None,
        move || line.negate.get(),
        move |next| line.negate.set(next),
    )
}
