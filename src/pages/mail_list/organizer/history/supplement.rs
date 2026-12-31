use super::*;
use crate::{nav::ReceiptSource, pages::mail_list::organizer::handoff};

impl Panel {
    pub(super) fn supplement(self, held: Stored<Rc<Batch>>) -> impl IntoElement {
        let store = self.state.store;
        let disabled = move || self.busy.get() || !self.current();
        let (sender, choices) = handoff::sender_picker(store, self.account, disabled);
        let selected = held
            .get()
            .lines
            .iter()
            .filter(|line| line.returned && !line.completed())
            .map(|line| ReceiptSource {
                message: line.message,
                date: line.date,
                invoice_count: line.invoice_count,
                receipt: line.receipt.standalone(),
                notes_included: false,
                supplement: true,
            })
            .collect::<Rc<[_]>>();
        let mut body = vec![nsh_core::t!(
            "finance.history.supplement_head",
            count = selected.len()
        )];
        for (i, item) in selected.iter().enumerate() {
            let number = handoff::line(&item.receipt.number);
            body.push(nsh_core::t!(
                "office.claim.row",
                index = i + 1,
                date = records::date_text(item.date),
                number = if number.is_empty() {
                    nsh_core::t!("office.claim.no_number")
                } else {
                    number
                },
                currency = item.receipt.currency.clone(),
                amount = records::amount_text(item.receipt.hundredths.unwrap_or_default())
            ));
        }
        let text = body.join("\n\n");
        let preview = text.clone();
        let none = selected.is_empty();
        let open = move || {
            if untracked(disabled) || none {
                return;
            }
            let Some(from) = sender.get_untracked() else {
                return;
            };
            let prior = held.get();
            let selected = Rc::clone(&selected);
            let text = text.clone();
            self.busy.set(true);
            store.run_operation(async move {
                let available = handoff::senders(store, self.account).await;
                if self.busy.try_get() != Some(true) {
                    return;
                }
                self.busy.set(false);
                if !self.current()
                    || !available.is_ok_and(|options| options.contains(&from))
                    || !store.claim_batches(self.account).is_ok_and(|list| {
                        list.iter()
                            .any(|b| b.id == prior.id && b.lines == prior.lines)
                    })
                {
                    self.error
                        .set(Some(Message::Label("finance.history.changed")));
                    return;
                }
                self.state.open.set(None);
                self.state.nav.open_claim_draft(
                    from,
                    nsh_core::t!("finance.history.subject"),
                    text,
                    Vec::new(),
                    selected,
                    Some(prior.track(true)),
                );
            });
        };
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(
                scroll().flex_1().min_h(px(0.0)).child(
                    ui::dialog_body()
                        .gap_3()
                        .child(ui::form().row(choices))
                        .child(ui::note(tr("finance.history.preview")))
                        .child(ui::caption(preview)),
                ),
            )
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .child(
                        ui::button(Variant::Outline, tr("nav.back"))
                            .disabled(self.busy)
                            .on_press(move || self.back()),
                    )
                    .child(view().flex_1())
                    .child(
                        ui::button(Variant::Primary, tr("organizer.team.handoff_draft"))
                            .disabled(move || disabled() || none || sender.get().is_none())
                            .on_press(open),
                    ),
            ))
    }
}
