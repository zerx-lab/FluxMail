//! Built-in writing prompts, separate from saved templates. Only the
//! reviewed text is placed in the composer. Nothing adds recipients,
//! attachments or deadlines, even when a field contains an address.

use super::{ButtonSize, Dialog, Error, Panel, Typed, Variant, tr, ui};
use nsh_core::prelude::*;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Kind {
    Approval,
    Review,
    Notice,
    Minutes,
}

impl Kind {
    const ALL: [Self; 4] = [Self::Approval, Self::Review, Self::Notice, Self::Minutes];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Approval => "office.forms.approval",
            Self::Review => "office.forms.review",
            Self::Notice => "office.forms.notice",
            Self::Minutes => "office.forms.minutes",
        }
    }

    fn opening(self) -> &'static str {
        match self {
            Self::Approval => "office.forms.approval_start",
            Self::Review => "office.forms.review_start",
            Self::Notice => "office.forms.notice_start",
            Self::Minutes => "office.forms.minutes_start",
        }
    }

    fn labels(self) -> [&'static str; 4] {
        match self {
            Self::Approval => [
                "office.forms.approval_topic",
                "office.forms.approval_why",
                "office.forms.approval_ask",
                "office.forms.deadline",
            ],
            Self::Review => [
                "office.forms.review_topic",
                "office.forms.review_change",
                "office.forms.review_ask",
                "office.forms.deadline",
            ],
            Self::Notice => [
                "office.forms.notice_topic",
                "office.forms.notice_info",
                "office.forms.notice_ask",
                "office.forms.deadline",
            ],
            Self::Minutes => [
                "office.forms.minutes_topic",
                "office.forms.minutes_results",
                "office.forms.minutes_steps",
                "office.forms.minutes_extra",
            ],
        }
    }
}

struct Letter {
    subject: String,
    body: String,
}

fn validate([topic, details, action, extra]: [&str; 4]) -> Result<(), &'static str> {
    if [topic, details, action]
        .into_iter()
        .any(|s| s.trim().is_empty())
    {
        return Err("office.forms.required");
    }
    if topic.chars().count() > 240
        || topic
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return Err("office.forms.line");
    }
    if [topic, details, action, extra].into_iter().any(|s| {
        s.chars().any(|c| {
            c.is_control() && !matches!(c, '\n' | '\r' | '\t')
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    }) {
        return Err("office.forms.control");
    }
    Ok(())
}

impl<E: Fn() + Copy + 'static> Dialog<E> {
    pub(super) fn office_choices(self) -> impl IntoElement {
        view().px_5().pb_2().child(
            ui::menu(
                ui::sized_button(Variant::Outline, ButtonSize::Md, tr("office.forms.open"))
                    .disabled(self.busy),
                false,
            )
            .children(Kind::ALL.map(|kind| {
                ui::menu_item(None, tr(kind.name()), move || {
                    self.show(Panel::Office(kind))
                })
                .disabled(self.busy)
            })),
        )
    }

    fn office_values(self, kind: Kind) -> [Signal<String>; 4] {
        kind.labels()
            .map(|label| self.typed(Typed::Office(kind, label), String::new))
    }

    fn letter(self, kind: Kind) -> Result<Letter, &'static str> {
        let values = self
            .office_values(kind)
            .map(|value| value.get_untracked().trim().to_owned());
        let [topic, details, action, extra] = values.each_ref().map(String::as_str);
        validate([topic, details, action, extra])?;
        let existing = self.context.with(|ctx| ctx.fields.subject.get_untracked());
        let subject = if existing.trim().is_empty() {
            nsh_core::t!(
                "office.forms.subject",
                kind = tr(kind.name())(),
                topic = topic
            )
        } else {
            existing
        };
        let [_, about, requested, more] = kind.labels();
        let mut parts = vec![nsh_core::t!(kind.opening(), topic = topic)];
        for (label, value) in [(about, details), (requested, action), (more, extra)] {
            if !value.is_empty() {
                parts.push(format!(
                    "{}\n{}",
                    tr(label)(),
                    value.replace("\r\n", "\n").replace('\r', "\n")
                ));
            }
        }
        Ok(Letter {
            subject,
            body: parts.join("\n\n"),
        })
    }

    pub(super) fn office_fields(self, kind: Kind) -> impl IntoElement {
        let values = self.office_values(kind);
        let [topic, details, action, extra] = kind.labels();
        let [a, b, c, d] = values;
        let edit = move || self.issue.set(None);
        let disabled = move || self.busy.get();
        let last = ui::text_field(extra, d)
            .optional()
            .disabled(disabled)
            .on_edit(edit);
        let last = if kind == Kind::Minutes {
            last.multiline()
        } else {
            last
        };
        let fields = ui::dialog_body()
            .gap_3()
            .child(ui::note(tr("office.forms.hint")))
            .child(
                ui::text_field(topic, a)
                    .disabled(disabled)
                    .on_edit(edit)
                    .auto_focus(),
            )
            .child(
                ui::text_field(details, b)
                    .disabled(disabled)
                    .on_edit(edit)
                    .multiline(),
            )
            .child(
                ui::text_field(action, c)
                    .disabled(disabled)
                    .on_edit(edit)
                    .multiline(),
            )
            .child(last);
        let preview = move || match self.letter(kind) {
            Ok(_) => self.show(Panel::Preview(kind)),
            Err(key) => self.issue.set(Some(Error::Label(key))),
        };
        view()
            .min_h(px(0.0))
            .child(
                scroll()
                    .test_id("office-fields")
                    .max_h(move || px(window().height.0 * 0.53))
                    .child(fields),
            )
            .child(self.form_footer("office.forms.preview", preview))
    }

    pub(super) fn office_preview(self, kind: Kind) -> impl IntoElement {
        let display = match self.letter(kind) {
            Ok(letter) => ui::dialog_body()
                .gap_3()
                .child(ui::group_heading(letter.subject))
                .child(ui::note(letter.body))
                .child(ui::caption(tr("office.forms.preview_hint"))),
            Err(key) => ui::dialog_body().child(ui::inline_error(tr(key))),
        };
        view()
            .min_h(px(0.0))
            .child(
                scroll()
                    .test_id("office-preview")
                    .max_h(move || px(window().height.0 * 0.53))
                    .child(display),
            )
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::button(Variant::Outline, tr("office.forms.edit"))
                            .disabled(self.busy)
                            .on_press(move || self.show(Panel::Office(kind))),
                    )
                    .child(
                        ui::button(Variant::Primary, tr("office.forms.use"))
                            .busy(self.busy)
                            .disabled(self.busy)
                            .on_press(move || self.use_office(kind)),
                    ),
            ))
    }

    fn use_office(self, kind: Kind) {
        if self.busy.get_untracked() || !self.check_sender() {
            return;
        }
        let letter = match self.letter(kind) {
            Ok(value) => value,
            Err(key) => {
                self.issue.set(Some(Error::Label(key)));
                return;
            }
        };
        self.busy.set(true);
        self.issue.set(None);
        self.spawn(async move {
            if self.context.with(|context| context.has_entered_body()) {
                let answer = ui::confirm_destructive(
                    tr("office.forms.replace_title")(),
                    "office.forms.replace_note",
                    "office.forms.replace",
                )
                .await;
                if !self.owner.is_live() {
                    return;
                }
                match answer {
                    Ok(true) => {}
                    other => {
                        self.busy.set(false);
                        self.issue.set(other.err().map(Error::Message));
                        return;
                    }
                }
            }
            if !self.check_sender() {
                return;
            }
            batch(|| {
                self.context.with(|context| {
                    context.apply_text(letter.subject, Some(&letter.body), None);
                    (context.mark_dirty)();
                });
                self.busy.set(false);
                self.open.set(false);
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn office_templates_require_the_topic_and_decision_context_without_accepting_header_lines() {
        for fields in [
            ["", "why", "what", ""],
            ["request", " ", "what", ""],
            ["request", "why", "", "whenever"],
        ] {
            assert_eq!(validate(fields), Err("office.forms.required"));
        }
        for invalid in [
            "Subject\nTo: guest@example.org",
            "A\u{2028}B",
            &"字".repeat(241),
        ] {
            assert_eq!(
                validate([invalid, "why", "what", ""]),
                Err("office.forms.line")
            );
        }
        assert_eq!(validate(["申请", "预算\n交付", "确认时间", ""]), Ok(()));
        assert_eq!(
            validate(["A", "why", "what", "bad\u{202e}"]),
            Err("office.forms.control")
        );
    }
}
