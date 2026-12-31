//! The phone has an open dialog but no save dialog. A large export is a
//! series of independently importable documents. Each clipboard write is
//! requested by the person and rechecks the whole reviewed set.
use std::rc::Rc;

use fluxmail_proto::{AccountId, RecordArchive, RecordStateCounts};
use nsh_core::{element::ClipboardWrite, prelude::*};

use super::{Message, Picker, Store, Variant, check, state_counts, tr, ui};

#[derive(Clone, PartialEq)]
struct Batch {
    account: AccountId,
    epoch: u64,
    address: String,
    parts: Rc<Vec<RecordArchive>>,
    index: usize,
    status: Option<&'static str>,
}

#[derive(Clone, Copy)]
pub(super) struct Copies {
    store: Store,
    active: Signal<Option<Batch>>,
}

impl Copies {
    pub(super) fn new(store: Store) -> Self {
        let active = signal(None::<Batch>);
        effect(move || {
            let stale = active.with(|v| {
                v.as_ref().is_some_and(|b| {
                    store.sender_epoch(b.account) != b.epoch
                        || store.folder_account_address(b.account) != b.address
                })
            });
            if stale {
                active.set(None);
            }
        });
        Self { store, active }
    }

    pub(super) async fn choose(
        self,
        account: AccountId,
        epoch: u64,
        address: String,
    ) -> Result<(), Message> {
        self.active.try_set(None);
        let parts = self.store.record_parts(account, epoch).await?;
        check(parts.first().ok_or(Message::MailOperation)?)?;
        if self.active.try_get().is_none() {
            return Ok(());
        }
        if self.store.folder_account_address(account) != address {
            return Err(Message::Label("data.records.state.export_changed"));
        }
        let batch = Batch {
            account,
            epoch,
            address,
            parts: Rc::new(parts),
            index: 0,
            status: None,
        };
        if batch.parts.len() == 1 {
            self.copy(batch).await
        } else {
            self.active.set(Some(batch));
            Ok(())
        }
    }

    async fn copy(self, batch: Batch) -> Result<(), Message> {
        let part = batch.parts.get(batch.index).ok_or(Message::MailOperation)?;
        let title = nsh_core::t!("data.records.copy.title", address = &batch.address);
        let mut lines = Vec::from_iter(super::destination(part.delegate.as_ref()));
        if batch.parts.len() > 1 {
            lines.push(nsh_core::t!(
                "data.records.copy.position",
                current = batch.index + 1,
                total = batch.parts.len()
            ));
        }
        lines.push(nsh_core::t!(
            "data.records.copy.messages",
            count = part.written
        ));
        if part.states != RecordStateCounts::default() {
            lines.push(state_counts(part.states));
        }
        if part.skipped > 0 {
            lines.push(nsh_core::t!(
                "data.records.copy.skipped",
                count = part.skipped
            ));
        }
        if part.parked > 0 {
            lines.push(nsh_core::t!("data.records.parked", count = part.parked));
        }
        lines.push(nsh_core::t!("data.records.copy.warning"));
        if !ui::confirm_text(title, lines.join("\n"), "data.records.copy.confirm").await? {
            return Ok(());
        }
        if self
            .store
            .record_parts(batch.account, batch.epoch)
            .await?
            .as_slice()
            != batch.parts.as_slice()
            || self.store.folder_account_address(batch.account) != batch.address
        {
            self.active.try_set(None);
            return Err(Message::Label("data.records.state.export_changed"));
        }
        if self.active.try_get().is_none() {
            return Ok(());
        }
        let text = std::str::from_utf8(&part.data.0).map_err(|_| Message::MailOperation)?;
        let key = match set_clipboard_text(text.to_owned()).await {
            ClipboardWrite::Failed => return Err(Message::Label("data.records.copy.failed")),
            ClipboardWrite::Written => "data.records.copy.ready",
            ClipboardWrite::Requested => "data.records.copy.requested",
        };
        if batch.parts.len() == 1 {
            self.store.notifications().done(nsh_core::t!(key));
        } else if self.active.try_get().flatten().is_some() {
            // A bottom notice would cover the next part on small screens.
            self.active.try_set(Some(Batch {
                status: Some(key),
                ..batch
            }));
        }
        Ok(())
    }

    fn step(self, forward: bool) {
        self.active.update(|item| {
            let Some(batch) = item else { return };
            batch.status = None;
            if forward && batch.index + 1 < batch.parts.len() {
                batch.index += 1;
            } else if !forward {
                batch.index = batch.index.saturating_sub(1);
            }
        });
    }

    pub(super) fn controls(self, picker: Picker) -> impl IntoElement {
        when(
            move || self.active.with(Option::is_some),
            move || {
                let blocked = move || picker.blocked();
                view()
                    .gap_2()
                    .child(ui::note(move || {
                        self.active.with(|value| {
                            value
                                .as_ref()
                                .map(|b| {
                                    nsh_core::t!(
                                        "data.records.copy.parts",
                                        address = &b.address,
                                        count = b.parts.len()
                                    )
                                })
                                .unwrap_or_default()
                        })
                    }))
                    .child(ui::note(move || {
                        self.active.with(|v| {
                            let key = v
                                .as_ref()
                                .and_then(|b| b.status)
                                .unwrap_or("data.records.copy.hint");
                            nsh_core::t!(key)
                        })
                    }))
                    .child(
                        view()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(
                                ui::button(Variant::Outline, tr("data.records.copy.previous"))
                                    .disabled(move || {
                                        blocked()
                                            || self
                                                .active
                                                .with(|v| v.as_ref().is_none_or(|b| b.index == 0))
                                    })
                                    .on_press(move || self.step(false)),
                            )
                            .child(
                                ui::button(Variant::Primary, move || {
                                    self.active.with(|v| {
                                        v.as_ref()
                                            .map(|b| {
                                                nsh_core::t!(
                                                    "data.records.copy.part",
                                                    current = b.index + 1,
                                                    total = b.parts.len()
                                                )
                                            })
                                            .unwrap_or_default()
                                    })
                                })
                                .disabled(blocked)
                                .on_press(move || {
                                    if let Some(batch) = self.active.get_untracked() {
                                        picker.run(self.copy(batch));
                                    }
                                }),
                            )
                            .child(
                                ui::button(Variant::Outline, tr("data.records.copy.next"))
                                    .disabled(move || {
                                        blocked()
                                            || self.active.with(|v| {
                                                v.as_ref()
                                                    .is_none_or(|b| b.index + 1 >= b.parts.len())
                                            })
                                    })
                                    .on_press(move || self.step(true)),
                            )
                            .child(
                                ui::button(Variant::Ghost, tr("data.records.copy.finish"))
                                    .disabled(blocked)
                                    .on_press(move || self.active.set(None)),
                            ),
                    )
            },
        )
    }
}
