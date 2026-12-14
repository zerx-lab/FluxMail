//! The automatic reply draft; retain server fields the form doesn't edit.

use fluxmail_proto::Vacation;
use jiff::Timestamp;
use nsh_core::prelude::*;

use super::{EditorScope, Load, Provider, feedback, reload_button};
use crate::{
    i18n::tr,
    store::Message,
    ui::{self, Variant},
};

#[derive(Clone, Copy)]
struct ReplyPane {
    scope: EditorScope,
    original: Signal<Load<Vacation>>,
    enabled: Signal<bool>,
    subject: Signal<String>,
    text: Signal<String>,
    from: Signal<String>,
    until: Signal<String>,
    error: Signal<Option<Message>>,
}

pub(super) fn section(scope: EditorScope, dirty: Signal<bool>) -> impl IntoElement {
    let pane = ReplyPane {
        scope,
        original: signal(Load::Loading),
        enabled: signal(false),
        subject: signal(String::new()),
        text: signal(String::new()),
        from: signal(String::new()),
        until: signal(String::new()),
        error: signal(None),
    };
    effect(move || dirty.set(pane.dirty()));
    pane.reload();
    let presentation = computed(move || {
        pane.original.with(|reply| match reply {
            Load::Loading => Load::Loading,
            Load::Failed(error) => Load::Failed(error.clone()),
            Load::Ready(_) => Load::Ready(()),
        })
    });
    ui::section(
        tr("rules.reply"),
        dynamic(move || match presentation.get() {
            Load::Loading => ui::loading_state("rules.reply.loading").into_element(),
            Load::Failed(error) => view()
                .gap_2()
                .child(ui::note(tr("rules.reply.load_failed")))
                .child(ui::inline_error(move || error.text()))
                .child(
                    ui::button(Variant::Ghost, tr("common.retry")).on_press(move || pane.reload()),
                )
                .into_element(),
            Load::Ready(()) => untracked(|| pane.body().into_element()),
        }),
    )
}

impl ReplyPane {
    fn reload(self) {
        batch(|| {
            self.original.set(Load::Loading);
            self.error.set(None);
        });
        spawn(async move {
            let reply = self.scope.store.automatic_reply(self.scope.account).await;
            match reply {
                Ok(reply) => self.receive(reply),
                Err(error) => self.original.set(Load::Failed(error)),
            }
        });
    }

    fn receive(self, reply: Vacation) {
        batch(|| {
            self.enabled.set(reply.enabled);
            self.subject.set(reply.subject.clone().unwrap_or_default());
            self.text.set(reply.text.clone());
            self.from.set(format_stamp(reply.from));
            self.until.set(format_stamp(reply.until));
            self.original.set(Load::Ready(reply));
        });
    }

    fn dirty(self) -> bool {
        self.original.with(|state| {
            let Load::Ready(reply) = state else {
                return false;
            };
            self.enabled.get() != reply.enabled
                || self
                    .subject
                    .with(|value| value != reply.subject.as_deref().unwrap_or_default())
                || self.text.with(|value| *value != reply.text)
                || self.from.with(|value| *value != format_stamp(reply.from))
                || self.until.with(|value| *value != format_stamp(reply.until))
        })
    }

    fn draft(self, original: &Vacation) -> Result<Vacation, &'static str> {
        let enabled = self.enabled.get_untracked();
        let text = self.text.get_untracked();
        let subject = self.subject.with_untracked(|subject| {
            if subject == original.subject.as_deref().unwrap_or_default() {
                original.subject.clone()
            } else {
                let value = subject.trim();
                (!value.is_empty()).then(|| value.to_owned())
            }
        });
        let read_date = |field: Signal<String>, old| {
            field.with_untracked(|raw| {
                if *raw == format_stamp(old) {
                    Ok(old)
                } else {
                    parse_stamp(raw)
                }
            })
        };
        let outlook = self.scope.provider == Provider::Outlook;
        let (from, until) = if outlook && !enabled {
            (None, None)
        } else {
            (
                read_date(self.from, original.from)?,
                read_date(self.until, original.until)?,
            )
        };
        if matches!((from, until), (Some(from), Some(until)) if until <= from) {
            return Err("rules.reply.error_range");
        }
        if outlook && from.is_some() != until.is_some() {
            return Err("rules.reply.error_pair");
        }
        if enabled && text.trim().is_empty() && (original.html.is_none() || text != original.text) {
            return Err("rules.reply.error_text");
        }
        Ok(Vacation {
            enabled,
            subject,
            html: if text == original.text {
                original.html.clone()
            } else {
                None
            },
            text,
            from,
            until,
            days: original.days,
            identity: original.identity,
            seconds: original.seconds,
            fcc: original.fcc,
        })
    }

    fn save(self) {
        if self.scope.saving.get_untracked() || !untracked(|| self.dirty()) {
            return;
        }
        let Load::Ready(original) = self.original.get_untracked() else {
            return;
        };
        let reply = match self.draft(&original) {
            Ok(reply) => reply,
            Err(key) => {
                self.error.set(Some(Message::Label(key)));
                return;
            }
        };
        batch(|| {
            self.scope.saving.set(true);
            self.error.set(None);
        });
        spawn(async move {
            let result = self
                .scope
                .store
                .save_automatic_reply(self.scope.account, &original, reply)
                .await;
            batch(|| {
                self.scope.saving.set(false);
                match result {
                    Ok(reply) => self.receive(reply),
                    Err(error) => self.error.set(Some(error)),
                }
            });
        });
    }

    fn body(self) -> impl IntoElement {
        let clear_error = move || self.error.set(None);
        let busy = move || self.scope.saving.get();
        let outlook = self.scope.provider == Provider::Outlook;
        view()
            .gap_3()
            .child(
                view()
                    .gap_1()
                    .child(ui::caption(tr("rules.reply.state")))
                    .child(
                        ui::choice(
                            "rules.reply.state",
                            vec![
                                ui::option(false, "rules.reply.off"),
                                ui::option(true, "rules.reply.on"),
                            ],
                            move || self.enabled.get(),
                            move |next| {
                                self.enabled.set(next);
                                clear_error();
                            },
                        )
                        .disabled(busy),
                    ),
            )
            .child((!outlook).then(|| {
                ui::text_field("rules.reply.subject", self.subject)
                    .optional()
                    .disabled(busy)
                    .on_edit(clear_error)
            }))
            .child(
                ui::text_field("rules.reply.text", self.text)
                    .multiline()
                    .disabled(busy)
                    .on_edit(clear_error),
            )
            .child(when(
                move || !outlook || self.enabled.get(),
                move || {
                    view()
                        .gap_3()
                        .child(
                            ui::text_field("rules.reply.from", self.from)
                                .optional()
                                .placeholder("rules.reply.date_example")
                                .disabled(busy)
                                .on_edit(clear_error),
                        )
                        .child(
                            ui::text_field("rules.reply.until", self.until)
                                .optional()
                                .placeholder("rules.reply.date_example")
                                .disabled(busy)
                                .on_edit(clear_error),
                        )
                },
            ))
            .child(ui::note(tr(if outlook {
                "rules.reply.outlook_dates"
            } else {
                "rules.reply.dates"
            })))
            .child(feedback(self.error))
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .gap_2()
                    .child(reload_button(
                        self.scope,
                        move || self.dirty(),
                        move || self.reload(),
                    ))
                    .child(
                        ui::button(Variant::Primary, tr("rules.reply.save"))
                            .disabled(move || busy() || !self.dirty())
                            .on_press(move || self.save()),
                    ),
            )
    }
}

fn format_stamp(stamp: Option<i64>) -> String {
    stamp
        .map(|seconds| {
            Timestamp::from_second(seconds)
                .map_or_else(|_| seconds.to_string(), |time| time.to_string())
        })
        .unwrap_or_default()
}

fn parse_stamp(raw: &str) -> Result<Option<i64>, &'static str> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let stamp = raw
        .parse::<Timestamp>()
        .map_err(|_| "rules.reply.error_date")?;
    if stamp.subsec_nanosecond() != 0 {
        return Err("rules.reply.error_date");
    }
    Ok(Some(stamp.as_second()))
}
