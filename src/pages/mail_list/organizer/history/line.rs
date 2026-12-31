use super::*;

impl Panel {
    fn revise(
        self,
        held: Stored<Rc<Batch>>,
        index: usize,
        f: impl FnOnce(&mut Line) -> Result<(), Message>,
    ) {
        if !untracked(|| self.current()) || self.busy.get_untracked() {
            return;
        }
        let result = self.state.store.revise_claim(&held.get(), move |lines| {
            let line = lines.get_mut(index).ok_or(Message::Conflict)?;
            f(line)
        });
        self.error.set(result.err());
    }

    pub(super) fn detail(self, held: Stored<Rc<Batch>>, index: usize) -> impl IntoElement {
        let batch = held.get();
        let Some(line) = batch.lines.get(index) else {
            return ui::note(tr("finance.history.changed")).into_element();
        };
        let returned = line.returned;
        let complete = line.completed();
        let remaining = line.outstanding();
        let amount = signal(String::new());
        let date = signal(ui::now_seconds());
        let record = move || {
            let amount = records::amount(&amount.get_untracked())
                .and_then(|v| v.ok_or(Message::Label("finance.history.invalid")));
            let Some(date) = date.get_untracked().filter(|&d| {
                ui::now_seconds()
                    .is_some_and(|now| records::date_text(d) <= records::date_text(now))
            }) else {
                self.error
                    .set(Some(Message::Label("finance.history.date_error")));
                return;
            };
            self.revise(held, index, move |line| line.pay(amount?, date));
        };
        let undo = move || {
            let prior = held.get();
            self.busy.set(true);
            self.state.store.run_operation(async move {
                let answer = ui::confirm_destructive(
                    nsh_core::t!("finance.history.undo"),
                    "finance.history.undo_hint",
                    "finance.history.undo",
                )
                .await;
                if self.busy.try_get() != Some(true) {
                    return;
                }
                self.busy.set(false);
                match answer {
                    Ok(true) if self.current() => {
                        let result = self.state.store.revise_claim(&prior, |lines| {
                            lines
                                .get_mut(index)
                                .and_then(|line| line.payments.pop())
                                .ok_or(Message::Conflict)?;
                            Ok(())
                        });
                        self.error.set(result.err());
                    }
                    Err(e) => self.error.set(Some(e)),
                    _ => {}
                }
            });
        };
        let names = line
            .receipt
            .originals
            .iter()
            .map(|file| file.name.as_str())
            .collect::<Vec<_>>()
            .join(" · ");
        let payments = line
            .payments
            .iter()
            .rev()
            .map(|p| format!("{} · {}", records::date_text(p.date), money(line, p.amount)))
            .collect::<Vec<_>>()
            .join("\n");
        let header = format!(
            "{} · {} · {}",
            number(line),
            money(line, line.receipt.hundredths.unwrap_or_default()),
            records::date_text(line.date)
        );
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(
                scroll()
                    .flex_1()
                    .min_h(px(0.0))
                    .test_id("claim-line-details")
                    .child(
                        ui::dialog_body()
                            .gap_3()
                            .child(ui::group_heading(header))
                            .child(ui::caption(label(line)))
                            .child((!names.is_empty()).then(|| {
                                ui::note(nsh_core::t!("finance.history.originals", names = names))
                            }))
                            .child((!complete).then(|| {
                                ui::form().row(
                                    ui::switch_row(
                                        "finance.history.needs",
                                        Some("finance.history.needs_hint"),
                                        move || returned,
                                        move |on| {
                                            self.revise(held, index, |line| {
                                                line.returned = on;
                                                Ok(())
                                            })
                                        },
                                    )
                                    .disabled(move || self.busy.get()),
                                )
                            }))
                            .child((remaining > 0).then(|| {
                                ui::form()
                                    .row(
                                        ui::text_field("finance.history.amount", amount)
                                            .code()
                                            .inline()
                                            .disabled(move || self.busy.get()),
                                    )
                                    .row(
                                        ui::date_time_field(
                                            "finance.history.date",
                                            date,
                                            "calendar.pick_time",
                                        )
                                        .date_only(|| true)
                                        .past()
                                        .inline()
                                        .disabled(move || self.busy.get()),
                                    )
                                    .footer(tr("finance.history.amount_hint"))
                            }))
                            .child((!payments.is_empty()).then(|| {
                                view()
                                    .gap_2()
                                    .child(ui::group_heading(tr("finance.history.payments")))
                                    .child(ui::note(payments))
                                    .child(
                                        ui::sized_button(
                                            Variant::Outline,
                                            ButtonSize::Sm,
                                            tr("finance.history.undo"),
                                        )
                                        .disabled(move || self.busy.get())
                                        .on_press(undo),
                                    )
                            }))
                            .child(ui::note(tr("finance.history.independent"))),
                    ),
            )
            .child(ui::dialog_footer(
                view()
                    .flex_row()
                    .gap_2()
                    .flex_1()
                    .items_center()
                    .flex_wrap()
                    .child(
                        ui::button(Variant::Outline, tr("nav.back"))
                            .disabled(move || self.busy.get())
                            .on_press(move || self.back()),
                    )
                    .child(view().flex_1())
                    .child((remaining > 0).then(|| {
                        ui::button(Variant::Primary, tr("finance.history.record"))
                            .disabled(move || {
                                self.busy.get() || amount.with(|v| v.trim().is_empty())
                            })
                            .on_press(record)
                    })),
            ))
            .into_element()
    }
}
