//! The steps of a merge as they are shown, one at a time in one dialog.

use std::{cell::Cell, cmp::Ordering, rc::Rc};

use fluxmail_proto::{Template, TemplateRequest};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    store::{Message, reserve_compose_ids},
    ui::{self, ButtonSize, Icon, IconSize, ModalPlacement, RichDocSession, Variant},
};

use super::{MAX_ROWS, Merge, Step, plan::Mapping, run::Outcome};
use crate::csv;

/// How many line numbers a message lists before it stops.
const LISTED: usize = 5;

#[derive(Clone, PartialEq)]
struct Preview {
    subject: String,
    body: String,
    attachments: usize,
}

impl Merge {
    pub(in crate::pages::compose) fn dialog(self) -> impl IntoElement {
        when(self.open, move || {
            self.load();
            let title = tr("compose.merge.title");
            let placement = if ui::is_cramped() {
                ModalPlacement::Fill
            } else {
                ModalPlacement::Center
            };
            let fill = placement == ModalPlacement::Fill;
            let close = move || self.close();
            let before = Cell::new(None::<Step>);
            ui::modal(
                title,
                px(680.0),
                placement,
                close,
                view()
                    .when(fill, |body| body.flex_1())
                    // Only the results' footer has a button that closes.
                    .child(ui::dialog_title_when(
                        title,
                        move || self.step.get() == Step::Results,
                        close,
                    ))
                    .child(dynamic(move || {
                        let step = self.step.get();
                        // The first one comes with the dialog's own entrance.
                        let distance = match before.replace(Some(step)).map(|last| step.cmp(&last))
                        {
                            Some(Ordering::Greater) => ui::SLIDE_LG,
                            Some(Ordering::Less) => -ui::SLIDE_LG,
                            _ => 0.0,
                        };
                        Some(untracked(move || {
                            let page = view()
                                .min_h(px(0.0))
                                .when(fill, |body| body.flex_1())
                                .child(self.content(step, fill))
                                .child(when(
                                    move || self.issue.with(Option::is_some),
                                    move || {
                                        view().px_5().pb_4().child(ui::inline_error(move || {
                                            self.issue.get().unwrap_or_default()
                                        }))
                                    },
                                ))
                                .child(self.footer(step));
                            if distance == 0.0 {
                                page
                            } else {
                                ui::slide(page, distance)
                                    .min_h(px(0.0))
                                    .when(fill, |body| body.flex_1())
                            }
                        }))
                    })),
            )
        })
    }

    fn content(self, step: Step, fill: bool) -> AnyElement {
        match step {
            // These steps scroll by themselves.
            Step::Template => self.template_step(fill),
            Step::History => self.history_step(fill),
            Step::Delivery => self.delivery_step(fill),
            Step::Results => self.results_step(fill),
            Step::RetryPeople => self.retry_people_step(fill),
            Step::Team | Step::Groups | Step::People => self.directory_step(step, fill),
            _ => scroll()
                .when(fill, |body| body.flex_1().min_h(px(0.0)))
                .when(!fill, |body| {
                    body.max_h(move || px(window().height.0 * 0.55))
                })
                .child(ui::dialog_body().gap_4().child(match step {
                    Step::Table => self.table_step(),
                    Step::Columns => self.columns_step(),
                    Step::Preview => self.preview_step(),
                    _ => self.confirm_step(),
                }))
                .into_element(),
        }
    }

    fn template_step(self, fill: bool) -> AnyElement {
        let entries = self.templates;
        let rows = move || {
            list(
                move || entries.with(|entries| entries.as_ref().map_or(0, Vec::len)),
                move |at| {
                    let read = move |read: fn(&Template) -> String| {
                        entries.with(|entries| {
                            entries
                                .as_ref()
                                .and_then(|entries| entries.get(at.index()))
                                .map(read)
                                .unwrap_or_default()
                        })
                    };
                    let id =
                        move || entries.with(|entries| Some(entries.as_ref()?.get(at.index())?.id));
                    view().px_3().child(ui::composer::recipient_choice_row(
                        move || read(|entry| entry.name.clone()),
                        move || read(|entry| entry.draft.subject.clone()),
                        move || {
                            self.template.with(|chosen| {
                                chosen
                                    .as_ref()
                                    .is_some_and(|chosen| Some(chosen.id) == id())
                            })
                        },
                        || false,
                        move || {
                            let entry = entries.with_untracked(|entries| {
                                entries.as_ref()?.get(at.index()).cloned()
                            });
                            self.template.set(entry);
                        },
                    ))
                },
            )
            .keys(move || {
                entries.with(|entries| {
                    entries
                        .as_ref()
                        .map(|entries| {
                            entries
                                .iter()
                                .map(|entry| entry.id.get())
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default()
                })
            })
            .estimated_item_size(px(48.0))
            .when(fill, |rows| rows.flex_1().min_h(px(0.0)))
            .when(!fill, |rows| {
                rows.h(move || px((window().height.0 * 0.38).clamp(120.0, 310.0)))
            })
        };
        view()
            .min_h(px(0.0))
            .when(fill, |body| body.flex_1())
            .child(
                view()
                    .px_5()
                    .pt_4()
                    .pb_2()
                    .child(ui::note(tr("compose.merge.template.hint"))),
            )
            .child(
                when(
                    move || entries.with(Option::is_none),
                    move || {
                        ui::dialog_body().child(
                            when(
                                move || self.issue.with(Option::is_some),
                                move || {
                                    ui::sized_button(
                                        Variant::Outline,
                                        ButtonSize::Md,
                                        tr("common.retry"),
                                    )
                                    .on_press(move || {
                                        self.issue.set(None);
                                        self.load();
                                    })
                                },
                            )
                            .otherwise(|| ui::loading_state("compose.templates.loading")),
                        )
                    },
                )
                .otherwise(move || {
                    when(
                        move || entries.with(|entries| entries.as_ref().is_some_and(Vec::is_empty)),
                        || {
                            ui::dialog_body().child(ui::empty_state(
                                "compose.templates.empty",
                                "compose.merge.template.empty_hint",
                            ))
                        },
                    )
                    .otherwise(rows)
                }),
            )
            .into_element()
    }

    fn table_step(self) -> AnyElement {
        view()
            .gap_4()
            .child(ui::note(tr("compose.merge.table.hint")))
            .child(
                view().flex_row().child(
                    ui::sized_icon_label_button(
                        Variant::Outline,
                        ButtonSize::Md,
                        Icon::Table,
                        tr("compose.merge.table.choose"),
                    )
                    .busy(self.busy)
                    .disabled(self.busy)
                    .on_press(move || self.choose_file()),
                ),
            )
            .child(when(
                move || self.keeps_file(),
                move || ui::note(move || self.origin()),
            ))
            .child(
                ui::text_field("compose.merge.table.paste", self.pasted)
                    .code()
                    .placeholder("compose.merge.table.example")
                    .multiline()
                    .disabled(move || self.busy.get())
                    .on_edit(move || self.issue.set(None)),
            )
            .child(self.directory_buttons())
            .into_element()
    }

    /// Whether the table is still the one read from a file (tracked).
    fn keeps_file(self) -> bool {
        self.source.with(Option::is_some) && self.pasted.with(|text| text.trim().is_empty())
    }

    /// Where the recipients come from, and how many rows there are (tracked).
    fn origin(self) -> String {
        if let Some(origin) = self.directory.origin() {
            return origin;
        }
        let count = self
            .table
            .with(|table| table.as_ref().map_or(0, |table| table.rows.len()));
        self.source.with(|source| match source {
            Some(name) => {
                nsh_core::t!("compose.merge.origin.file", name = name, count = count)
            }
            None => nsh_core::t!("compose.merge.origin.text", count = count),
        })
    }

    fn columns_step(self) -> AnyElement {
        let contacts = self.directory.active();
        let names: Vec<String> = self
            .mapping
            .with_untracked(|mapping| mapping.values.keys().cloned().collect());
        let count = self
            .table
            .with_untracked(|table| table.as_ref().map_or(0, |table| table.rows.len()));
        view()
            .gap_4()
            .child(ui::note(move || {
                if let Some(origin) = self.directory.origin() {
                    return origin;
                }
                self.source.with(|source| match source {
                    Some(name) => {
                        nsh_core::t!(
                            "compose.merge.columns.from_file",
                            name = name,
                            count = count
                        )
                    }
                    None => nsh_core::t!("compose.merge.columns.from_text", count = count),
                })
            }))
            .child(contacts.then(|| ui::note(tr("contacts.team.merge_columns"))))
            .child(
                view()
                    .child((!contacts).then(|| {
                        self.column(
                            nsh_core::t!("compose.merge.columns.address").into(),
                            false,
                            |mapping| mapping.address,
                            |mapping, column| mapping.address = column,
                        )
                    }))
                    .child((!contacts).then(|| {
                        self.column(
                            nsh_core::t!("compose.merge.columns.name").into(),
                            true,
                            |mapping| mapping.name,
                            |mapping, column| mapping.name = column,
                        )
                    }))
                    .children(names.into_iter().map(|name| {
                        let key = name.clone();
                        self.column(
                            format!("{{{{{name}}}}}").into(),
                            false,
                            move |mapping| mapping.values.get(&name).copied().flatten(),
                            move |mapping, column| {
                                mapping.values.insert(key.clone(), column);
                            },
                        )
                    }))
                    .child((!contacts).then(|| {
                        self.column(
                            nsh_core::t!("compose.merge.individual.field").into(),
                            true,
                            |mapping| mapping.attachment,
                            |mapping, column| mapping.attachment = column,
                        )
                    })),
            )
            .child(when(
                move || self.mapping.with(|m| m.attachment.is_some()),
                || ui::note(tr("compose.merge.individual.hint")),
            ))
            .into_element()
    }

    /// The choice of the column that fills `label`.
    fn column(
        self,
        label: SharedString,
        optional: bool,
        read: impl Fn(&Mapping) -> Option<usize> + 'static,
        write: impl Fn(&mut Mapping, Option<usize>) + 'static,
    ) -> AnyElement {
        let read = Rc::new(read);
        let write = Rc::new(write);
        let shown = Rc::clone(&read);
        let name = label.clone();
        let trigger = ui::dropdown_field_trigger(
            move || match self.mapping.with(|mapping| shown(mapping)) {
                Some(at) => self.header(at).into(),
                None if optional => nsh_core::t!("compose.merge.columns.none").into(),
                None => nsh_core::t!("compose.merge.columns.choose").into(),
            },
            move || name.to_string(),
            || true,
        );
        let columns = self
            .table
            .with_untracked(|table| table.as_ref().map_or(0, |table| table.headers.len()));
        let choices = optional
            .then_some(None)
            .into_iter()
            .chain((0..columns).map(Some));
        let menu = ui::menu(trigger, false).children(choices.map(|choice| {
            let read = Rc::clone(&read);
            let write = Rc::clone(&write);
            ui::check_menu_item(
                move || match choice {
                    Some(at) => self.header(at),
                    None => nsh_core::t!("compose.merge.columns.none"),
                },
                move || self.mapping.with(|mapping| read(mapping)) == choice,
                move || {
                    self.issue.set(None);
                    self.mapping.update(|mapping| write(mapping, choice));
                },
            )
        }));
        ui::composer::placeholder_row(label, menu).into_element()
    }

    /// A column's header, with the first row's cell to tell columns apart.
    fn header(self, at: usize) -> String {
        self.table.with(|table| {
            let Some(table) = table else {
                return String::new();
            };
            let header = table
                .headers
                .get(at)
                .filter(|header| !header.is_empty())
                .cloned()
                .unwrap_or_else(|| nsh_core::t!("compose.merge.columns.unnamed", number = at + 1));
            match table.rows.first().and_then(|row| row.cells.get(at)) {
                Some(cell) if !cell.trim().is_empty() => {
                    nsh_core::t!(
                        "compose.merge.columns.sample",
                        header = header,
                        sample = cell.trim()
                    )
                }
                _ => header,
            }
        })
    }

    fn preview_step(self) -> AnyElement {
        let preview = signal(None::<Result<Preview, Message>>);
        let asked = signal(0_u64);
        effect(move || {
            asked.get();
            let at = self.shown.get();
            preview.set(None);
            let request = untracked(|| {
                let (template, reviewed) = self.reviewed_template()?;
                let sender = self.sender.get();
                Some(TemplateRequest {
                    template,
                    expected_template: Some(reviewed),
                    account: sender.account,
                    compose: reserve_compose_ids(1),
                    identity: Some(sender.identity),
                    values: self
                        .plan
                        .with(|plan| Some(plan.rows.get(at)?.values.clone()))?,
                })
            });
            let Some(request) = request else { return };
            // Dropped when another message is shown first.
            spawn(async move {
                let result = self.store.template_draft(request).await;
                // A changed template may already be on disk while its event
                // is still in flight. Never preview an unreviewed version.
                if matches!(result, Err(Message::Conflict | Message::NotFound))
                    || result.as_ref().is_ok_and(|draft| {
                        self.template.with_untracked(|selected| {
                            selected.as_ref().is_none_or(|template| {
                                template.draft.attachments != draft.attachments
                            })
                        })
                    })
                {
                    batch(|| {
                        self.template.set(None);
                        self.templates.set(None);
                        self.go(Step::Template);
                        self.issue
                            .set(Some(nsh_core::t!("office.review.merge_changed").into()));
                    });
                    self.load();
                    return;
                }
                let result = result.map(|draft| {
                    let body = RichDocSession::new(None);
                    body.load_template_body(draft.text.as_deref(), draft.html.as_deref());
                    Preview {
                        subject: draft.subject,
                        body: body.to_plain_text(),
                        attachments: draft.attachments.len()
                            + usize::from(self.plan.with(|plan| {
                                plan.rows
                                    .get(at)
                                    .is_some_and(|row| row.personal_file.is_some())
                            })),
                    }
                });
                preview.set(Some(result));
            });
        });
        let count = self.plan.with_untracked(|plan| plan.rows.len());
        let recipient = move || {
            self.plan.with(|plan| {
                plan.rows
                    .get(self.shown.get())
                    .map(|row| {
                        let shown = match &row.to.name {
                            Some(name) => format!("{name} <{}>", row.to.address),
                            None => row.to.address.clone(),
                        };
                        if self
                            .store
                            .recipient_policy(self.sender.with(|s| s.account))
                            .is_some_and(|policy| policy.domains.external(&row.to.address))
                        {
                            nsh_core::t!("office.review.badge", name = shown)
                        } else {
                            shown
                        }
                    })
                    .unwrap_or_default()
            })
        };
        view()
            .gap_4()
            .children(self.warnings())
            .child(
                self.plan
                    .with_untracked(|plan| plan.files.skipped())
                    .then(|| {
                        ui::switch_row(
                            "compose.merge.individual.skip",
                            None,
                            move || self.skip_missing.get(),
                            move |yes| self.skip_missing.set(yes),
                        )
                    }),
            )
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        ui::header_button(
                            Icon::ChevronLeft,
                            "compose.merge.preview.previous",
                            || false,
                        )
                        .disabled(move || self.shown.get() == 0)
                        .on_press(move || {
                            self.shown.update(|at| *at = at.saturating_sub(1));
                        }),
                    )
                    .child(
                        text(move || {
                            nsh_core::t!(
                                "compose.merge.preview.position",
                                number = self.shown.get() + 1,
                                count = count
                            )
                        })
                        .text_sm()
                        .text_color(move || nsh_base::theme().muted_foreground),
                    )
                    .child(
                        ui::header_button(Icon::ChevronRight, "compose.merge.preview.next", || {
                            false
                        })
                        .disabled(move || self.shown.get() + 1 >= count)
                        .on_press(move || {
                            self.shown.update(|at| *at = (*at + 1).min(count - 1));
                        }),
                    ),
            )
            .child(
                view()
                    .gap_2()
                    .p_4()
                    .rounded(move || nsh_base::theme().radius)
                    .border(px(1.0))
                    .border_color(move || nsh_base::theme().border)
                    .child(
                        text(recipient)
                            .text_sm()
                            .text_color(move || nsh_base::theme().muted_foreground),
                    )
                    .child(dynamic(move || {
                        self.plan.with(|plan| {
                            let file = plan.rows.get(self.shown.get())?.personal_file.as_ref()?;
                            Some(ui::group_heading(nsh_core::t!(
                                "compose.merge.individual.preview",
                                name = file.name,
                                bytes = file.data.0.len()
                            )))
                        })
                    }))
                    .child(dynamic(move || {
                        Some(match preview.get() {
                            None => {
                                ui::loading_banner("compose.merge.preview.loading").into_element()
                            }
                            Some(Err(error)) => view()
                                .gap_2()
                                .items_start()
                                .child(ui::inline_error(move || error.text()))
                                .child(
                                    ui::sized_button(
                                        Variant::Outline,
                                        ButtonSize::Sm,
                                        tr("common.retry"),
                                    )
                                    .on_press(move || {
                                        asked.update(|asked| *asked = asked.wrapping_add(1));
                                    }),
                                )
                                .into_element(),
                            Some(Ok(message)) => message_preview(message),
                        })
                    })),
            )
            .into_element()
    }

    /// What the table leaves to notice before sending.
    fn warnings(self) -> Vec<AnyElement> {
        self.plan.with_untracked(|plan| {
            [
                (&plan.unusable, "compose.merge.warning.unusable"),
                (&plan.repeated, "compose.merge.warning.repeated"),
                (&plan.blank, "compose.merge.warning.blank"),
                (&plan.files.missing, "compose.merge.individual.missing"),
                (&plan.files.ambiguous, "compose.merge.individual.ambiguous"),
                (
                    &plan.files.unreadable,
                    "compose.merge.individual.unreadable",
                ),
            ]
            .into_iter()
            .filter(|(lines, _)| !lines.is_empty())
            .map(|(lines, key)| {
                let count = lines.len();
                let mut listed = lines
                    .iter()
                    .take(LISTED)
                    .map(usize::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                if count > LISTED {
                    listed.push('…');
                }
                view()
                    .flex_row()
                    .gap_2()
                    .child(
                        ui::icon(Icon::CircleAlert, IconSize::Sm)
                            .text_color(move || nsh_base::theme().muted_foreground),
                    )
                    .child(view().flex_1().min_w(px(0.0)).child(ui::note(move || {
                        nsh_core::t!(key, count = count, lines = listed)
                    })))
                    .into_element()
            })
            .collect()
        })
    }

    fn confirm_step(self) -> AnyElement {
        let count = self.plan.with_untracked(|plan| plan.rows.len());
        let template = self
            .template
            .with_untracked(|template| template.as_ref().map(|template| template.name.clone()))
            .unwrap_or_default();
        view()
            .gap_4()
            .child(
                text(move || nsh_core::t!("compose.merge.confirm.count", count = count))
                    .text_base()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || nsh_base::theme().foreground),
            )
            .child(ui::note(move || {
                nsh_core::t!(
                    "compose.merge.confirm.detail",
                    template = template,
                    address = self.sender.with(|sender| sender.address.clone())
                )
            }))
            .child(ui::note(move || self.origin()))
            .child(dynamic(move || {
                let policy = self
                    .store
                    .recipient_policy(self.sender.with(|s| s.account))?;
                let review = self.plan.with(|plan| {
                    policy.review(
                        plan.rows.iter().map(|row| row.to.address.as_str()),
                        std::iter::empty(),
                    )
                })?;
                Some(ui::note(move || super::merge_summary(&review)))
            }))
            .children(self.warnings())
            .child(
                self.plan
                    .with_untracked(|plan| plan.rows.iter().any(|row| row.personal_file.is_some()))
                    .then(|| ui::note(tr("compose.merge.individual.confirm"))),
            )
            // The merge has no protection to carry. Whoever turned it on for
            // the draft beside it must not take these to be encrypted too.
            .child(if self.draft_is_encrypted() {
                ui::inline_error(tr("compose.merge.confirm.not_encrypted")).into_element()
            } else {
                ui::note(tr("compose.merge.confirm.plain")).into_element()
            })
            .into_element()
    }

    pub(super) fn draft_is_encrypted(self) -> bool {
        self.protection
            .get_untracked()
            .is_some_and(|option| option.encrypt)
    }

    fn results_step(self, fill: bool) -> AnyElement {
        let tally = computed(move || {
            self.run.with(|run| {
                let mut tally = [0_usize; 5];
                let [waiting, sent, failed, canceled, unsure] = &mut tally;
                for outcome in run.iter().flat_map(|run| &run.outcomes) {
                    let count = match outcome {
                        Outcome::Pending | Outcome::Queued(_) | Outcome::Sending(_) => {
                            &mut *waiting
                        }
                        Outcome::Sent | Outcome::SentUnfiled(_) => &mut *sent,
                        Outcome::Unsure => &mut *unsure,
                        Outcome::Failed(..) | Outcome::NotQueued => &mut *failed,
                        Outcome::Canceled => &mut *canceled,
                    };
                    *count += 1;
                }
                tally
            })
        });
        let read = move |at: usize, read: fn(&Outcome) -> bool| {
            self.run.with(|run| {
                run.as_ref()
                    .and_then(|run| run.outcomes.get(at))
                    .is_some_and(read)
            })
        };
        let rows = list(
            move || {
                self.run
                    .with(|run| run.as_ref().map_or(0, |run| run.outcomes.len()))
            },
            move |at| {
                let address = move || {
                    self.run.with(|run| {
                        run.as_ref()
                            .and_then(|run| run.address(at.index()))
                            .unwrap_or_default()
                            .to_owned()
                    })
                };
                let state = move || {
                    self.run.with(|run| {
                        run.as_ref()
                            .and_then(|run| run.outcomes.get(at.index()))
                            .map(Outcome::text)
                            .unwrap_or_default()
                    })
                };
                let failed = move || {
                    read(at.index(), |outcome| {
                        matches!(outcome, Outcome::Failed(..) | Outcome::NotQueued)
                    })
                };
                view()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .px_5()
                    .py_1p5()
                    .min_h(px(48.0))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(
                                text(address)
                                    .truncate()
                                    .text_sm()
                                    .text_color(move || nsh_base::theme().foreground),
                            )
                            .child(text(state).text_xs().text_color(move || {
                                if failed() {
                                    nsh_base::theme().destructive
                                } else {
                                    nsh_base::theme().muted_foreground
                                }
                            })),
                    )
                    .child(when(
                        move || {
                            self.run.with(|run| {
                                run.as_ref()
                                    .is_some_and(|run| run.cancelable(at.index()).is_some())
                            })
                        },
                        move || {
                            ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("common.cancel"))
                                .accessibility_label(move || {
                                    Some(SharedString::from(nsh_core::t!(
                                        "compose.merge.results.cancel_one",
                                        address = address()
                                    )))
                                })
                                .on_press(move || self.cancel(vec![at.index()]))
                        },
                    ))
            },
        )
        .keys(move || {
            self.run.with(|run| {
                (0..run.as_ref().map_or(0, |run| run.outcomes.len() as u64)).collect::<Vec<_>>()
            })
        })
        .estimated_item_size(px(48.0))
        .when(fill, |rows| rows.flex_1().min_h(px(0.0)))
        .when(!fill, |rows| {
            rows.h(move || px((window().height.0 * 0.45).clamp(120.0, 420.0)))
        });
        let summary = move || {
            if self.busy.get() {
                return nsh_core::t!("compose.merge.results.queuing");
            }
            let [waiting, sent, failed, canceled, unsure] = tally.get();
            let tally = nsh_core::t!(
                "compose.merge.results.tally",
                waiting = waiting,
                sent = sent,
                failed = failed,
                canceled = canceled
            );
            if unsure == 0 {
                return tally;
            }
            nsh_core::t!(
                "compose.merge.results.unsure",
                tally = tally,
                count = unsure
            )
        };
        // Read out once, when nothing is left to come: every change on the
        // way there would talk over the person.
        let finished = computed(move || !self.busy.get() && tally.get()[0] == 0);
        view()
            .min_h(px(0.0))
            .when(fill, |body| body.flex_1())
            .child(view().px_5().pt_4().pb_2().child(dynamic(move || {
                view()
                    .when(finished.get(), |line| line.role(AccessibilityRole::Status))
                    .child(ui::note(summary))
            })))
            .child(rows)
            .into_element()
    }

    fn footer(self, step: Step) -> impl IntoElement {
        let back = match step {
            Step::Template | Step::Results => None,
            Step::History => Some(self.history.back.get_untracked()),
            Step::Delivery => Some(Step::History),
            Step::RetryPeople => Some(Step::Results),
            Step::Table => Some(Step::Template),
            Step::Team | Step::Groups => Some(Step::Table),
            Step::People => Some(self.directory.previous()),
            Step::Columns if self.directory.active() => Some(Step::People),
            Step::Columns => Some(Step::Table),
            Step::Preview => Some(Step::Columns),
            Step::Confirm => Some(Step::Preview),
        };
        let next =
            |label: &'static str| ui::sized_button(Variant::Primary, ButtonSize::Md, tr(label));
        let forward = match step {
            Step::History => self.history_controls(),
            Step::Delivery => self.delivery_controls(),
            Step::Template => next("compose.merge.next")
                .disabled(move || self.template.with(Option::is_none))
                .on_press(move || self.go(Step::Table))
                .into_element(),
            Step::Table => next("compose.merge.next")
                .disabled(move || {
                    self.busy.get()
                        || !self.keeps_file() && self.pasted.with(|text| text.trim().is_empty())
                })
                .on_press(move || {
                    if untracked(|| self.keeps_file()) {
                        self.keep_table();
                    } else {
                        self.read_table(self.pasted.with_untracked(|text| csv::parse(text)), None);
                    }
                })
                .into_element(),
            Step::Team | Step::Groups => {
                when(self.busy, || ui::loading_banner("contacts.loading")).into_element()
            }
            Step::People => self.use_contacts_button(),
            Step::RetryPeople => self.retry_people_button(),
            Step::Columns => ui::sized_button(Variant::Primary, ButtonSize::Md, move || {
                tr(if self.mapping.with(|m| m.attachment.is_some()) {
                    "compose.merge.individual.choose"
                } else {
                    "compose.merge.preview.open"
                })()
            })
            .disabled(move || self.busy.get() || !self.mapping.with(Mapping::complete))
            .busy(self.busy)
            .on_press(move || self.prepare())
            .into_element(),
            Step::Preview => next("compose.merge.next")
                .disabled(move || {
                    self.plan.with(|plan| plan.files.skipped()) && !self.skip_missing.get()
                })
                .on_press(move || self.go(Step::Confirm))
                .into_element(),
            Step::Confirm => {
                let count = self.plan.with_untracked(|plan| plan.rows.len());
                let key = if self.draft_is_encrypted() {
                    "compose.merge.confirm.send_unencrypted"
                } else {
                    "compose.merge.confirm.send"
                };
                ui::sized_button(Variant::Primary, ButtonSize::Md, move || {
                    nsh_core::t!(key, count = count)
                })
                .disabled(self.busy)
                .busy(self.busy)
                .on_press(move || self.send())
                .into_element()
            }
            Step::Results => view()
                .flex_row()
                .flex_wrap()
                .justify_end()
                .gap_2()
                .child(
                    ui::sized_button(
                        Variant::Outline,
                        ButtonSize::Md,
                        tr("compose.merge.results.new"),
                    )
                    .disabled(self.busy)
                    .on_press(move || self.restart()),
                )
                .child(when(
                    move || !self.busy.get() && self.has_unqueued(),
                    move || {
                        ui::sized_button(
                            Variant::Outline,
                            ButtonSize::Md,
                            tr("compose.merge.results.retry"),
                        )
                        .on_press(move || self.retry())
                    },
                ))
                .child(when(
                    move || {
                        self.run.with(|run| {
                            run.as_ref().is_some_and(|run| {
                                (0..run.outcomes.len()).any(|at| run.cancelable(at).is_some())
                            })
                        })
                    },
                    move || {
                        ui::sized_button(
                            Variant::Outline,
                            ButtonSize::Md,
                            tr("compose.merge.results.cancel_all"),
                        )
                        .disabled(self.busy)
                        .on_press(move || self.cancel((0..MAX_ROWS).collect()))
                    },
                ))
                .child(
                    next("compose.merge.results.done")
                        .disabled(self.busy)
                        .on_press(move || self.close()),
                )
                .into_element(),
        };
        ui::dialog_footer(
            view()
                .flex_row()
                .flex_wrap()
                .justify_end()
                .flex_1()
                .gap_2()
                .child(matches!(step, Step::Template | Step::Results).then(|| {
                    ui::sized_button(Variant::Outline, ButtonSize::Md, tr("compose.history.open"))
                        .disabled(self.busy)
                        .on_press(move || self.open_history(step))
                        .into_element()
                }))
                .child(back.map(|step| {
                    ui::sized_button(Variant::Outline, ButtonSize::Md, tr("compose.merge.back"))
                        .disabled(self.busy)
                        .on_press(move || self.go(step))
                        .into_element()
                }))
                .child(forward),
        )
    }
}

fn message_preview(message: Preview) -> AnyElement {
    let Preview {
        subject,
        body,
        attachments,
    } = message;
    view()
        .gap_2()
        .child(
            text(if subject.trim().is_empty() {
                nsh_core::t!("compose.merge.preview.no_subject")
            } else {
                subject
            })
            .text_sm()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(move || nsh_base::theme().foreground),
        )
        .child(
            text(body)
                .text_sm()
                .text_color(move || nsh_base::theme().foreground),
        )
        .child((attachments > 0).then(|| {
            ui::note(move || nsh_core::t!("compose.merge.preview.attachments", count = attachments))
                .into_element()
        }))
        .into_element()
}
