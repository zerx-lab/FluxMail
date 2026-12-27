//! Decisions about senders: the question before blocking, the strip over the
//! inbox that says strangers wait, and the dialog that goes through them.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    rc::Rc,
};

use fluxmail_proto::{ScreenedSender, sender_key};
use nsh_base::{ButtonElement, theme};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    nav::{Mailbox, Nav},
    store::{Message, Store, triage::Decided, use_store},
    ui::{self, ButtonSize, Icon, IconSize, ModalPlacement, Variant},
};

/// The most the list of senders to block takes of the dialog.
const ADDRESSES_HEIGHT: f32 = 240.0;

/// Asks before blocking the senders [`Store::ask_block`] names. The window
/// holds one, over every tab and page.
pub(crate) fn block_sender_dialog() -> impl IntoElement {
    let store = use_store();
    dynamic(move || {
        let senders = store.block_request()?;
        Some(untracked(|| block_dialog(store, senders).into_element()))
    })
}

fn block_dialog(store: Store, senders: Rc<[String]>) -> impl IntoElement {
    let existing = signal(false);
    let busy = signal(false);
    let issue = signal(None::<Message>);
    // Those left out again, of several.
    let spared = signal(HashSet::<String>::new());
    let several = senders.len() > 1;
    let title = {
        let senders = Rc::clone(&senders);
        move || {
            spared.with(|spared| {
                let mut asked = senders.iter().filter(|sender| !spared.contains(*sender));
                match (asked.next(), asked.count()) {
                    (Some(sender), 0) => nsh_core::t!("triage.block.title", sender = sender),
                    (None, _) => nsh_core::t!("triage.block.title_many", count = 0),
                    (Some(_), others) => {
                        nsh_core::t!("triage.block.title_many", count = others.saturating_add(1))
                    }
                }
            })
        }
    };
    let nobody = {
        let count = senders.len();
        move || spared.with(HashSet::len) >= count
    };
    let close = move || {
        if !busy.get_untracked() {
            store.close_block_request();
        }
    };
    let addresses = several.then(|| address_list(Rc::clone(&senders), spared, busy));
    let block = move || {
        let senders: Vec<String> = spared.with_untracked(|spared| {
            senders
                .iter()
                .filter(|sender| !spared.contains(*sender))
                .cloned()
                .collect()
        });
        if busy.get_untracked() || senders.is_empty() {
            return;
        }
        batch(|| {
            busy.set(true);
            issue.set(None);
        });
        let move_existing = existing.get_untracked();
        store.run_operation(async move {
            match block_now(store, senders, move_existing).await {
                Ok(()) => store.close_block_request(),
                Err(error) => {
                    // The dialog is gone with its window: say it there.
                    if !issue.try_set(Some(error.clone())) {
                        store.report("triage.block.failed", error);
                    }
                }
            }
            busy.try_set(false);
        });
    };
    let name = title.clone();
    let content = view()
        .child(ui::dialog_title_with_disabled_close(
            title,
            move || busy.get(),
            close,
        ))
        .child(
            ui::dialog_body()
                .gap_4()
                .child(ui::note(move || {
                    nsh_core::t!(if existing.get() {
                        "triage.block.consequence_moving"
                    } else {
                        "triage.block.consequence"
                    })
                }))
                .child(addresses)
                .child(
                    ui::switch_row(
                        "triage.block.existing",
                        Some("triage.block.existing_hint"),
                        move || existing.get(),
                        move |next| existing.set(next),
                    )
                    .disabled(busy),
                )
                .child(dynamic(move || {
                    issue
                        .get()
                        .map(|message| ui::inline_error(move || message.text()).into_element())
                })),
        )
        .child(ui::dialog_footer(
            view()
                .flex_1()
                .flex_row()
                .justify_end()
                .gap_2()
                .child(
                    ui::button(Variant::Outline, tr("common.cancel"))
                        .disabled(busy)
                        .on_press(close),
                )
                .child(
                    ui::button(Variant::Danger, tr("triage.block.confirm"))
                        .busy(busy)
                        .disabled(move || busy.get() || nobody())
                        .on_press(block),
                ),
        ));
    ui::modal(
        name,
        ui::DIALOG_WIDTH,
        ModalPlacement::Center,
        close,
        content,
    )
}

/// The addresses about to be blocked, each of which can be left out.
fn address_list(
    senders: Rc<[String]>,
    spared: Signal<HashSet<String>>,
    busy: Signal<bool>,
) -> impl IntoElement {
    let row_height = if is_desktop() { 36.0_f32 } else { 48.0 };
    let shown = u16::try_from(senders.len()).unwrap_or(u16::MAX);
    let checks = signal(true);
    let count = senders.len();
    let keys = Rc::clone(&senders);
    nsh_core::element::list(
        move || count,
        move |at| {
            let senders = Rc::clone(&senders);
            let address = computed(move || senders.get(at.index()).cloned().unwrap_or_default());
            let checked =
                move || address.with(|address| !spared.with(|spared| spared.contains(address)));
            let toggle = move || {
                let address = address.get_untracked();
                spared.update(|spared| {
                    if !spared.remove(&address) {
                        spared.insert(address);
                    }
                });
            };
            let row = nsh_base::button()
                .flex_1()
                .min_w(px(0.0))
                .h(px(row_height))
                .items_start()
                .justify_center()
                .px_2()
                .rounded(move || theme().radius)
                .hover(|s| s.bg(move || theme().accent))
                .focus_visible(|s| s.ring(px(2.0)).ring_color(move || theme().ring))
                .disabled(busy)
                .on_press(toggle)
                .child(
                    text(move || address.get())
                        .truncate()
                        .text_sm()
                        .text_color(move || theme().foreground),
                );
            ui::row_selection(
                row,
                move || Some(address.get().into()),
                checks,
                checked,
                busy,
                toggle,
            )
        },
    )
    .keys(move || keys.to_vec())
    .estimated_item_size(px(row_height))
    .test_id("block-addresses")
    .h(px((f32::from(shown) * row_height).min(ADDRESSES_HEIGHT)))
}

/// Blocks `senders`, moves what they have in the inbox to junk when asked,
/// and offers to take both back.
async fn block_now(store: Store, senders: Vec<String>, move_existing: bool) -> Result<(), Message> {
    let decided = store.block_senders(senders).await?;
    let mut text = match decided.changed.as_slice() {
        [] => nsh_core::t!("triage.block.already"),
        [sender] => nsh_core::t!("triage.block.done", sender = sender),
        senders => nsh_core::t!("triage.block.done_many", count = senders.len()),
    };
    let mut receipt = None;
    if move_existing {
        let all = decided.changed.iter().chain(&decided.known).cloned();
        let junked = store.junk_existing(all.collect()).await;
        if let Some(receipt) = &junked.receipt {
            text.push_str(&nsh_core::t!(
                "triage.block.moved",
                count = receipt.moves.len()
            ));
        }
        if junked.left > 0 {
            text.push_str(&nsh_core::t!("triage.block.left", count = junked.left));
        }
        receipt = junked.receipt;
        // The senders are blocked all the same.
        match junked.failure {
            Some((error, 0)) => store.report("triage.block.existing_failed", error),
            Some((error, count)) => store.report_for(
                "triage.block.existing_failed",
                nsh_core::t!("triage.unhandled", count = count).into(),
                error,
            ),
            None => {}
        }
    }
    if !decided.own.is_empty() {
        text.push_str(&nsh_core::t!("triage.block.own_skipped"));
    }
    if receipt.is_none() && decided.changed.is_empty() {
        store.notifications().done(text);
        return Ok(());
    }
    let decided = Rc::new(decided);
    store.notifications().offer_undo(text, move || {
        if let Some(receipt) = &receipt {
            store.undo_move(receipt);
        }
        if !decided.changed.is_empty() {
            take_back(
                store,
                Rc::from([Rc::clone(&decided)]),
                "triage.block.undone",
            );
        }
    });
    Ok(())
}

/// Takes decisions back, and says with `done` what stays as it is.
fn take_back(store: Store, decisions: Rc<[Rc<Decided>]>, done: &'static str) {
    store.run_operation(async move {
        for decided in decisions.iter() {
            if let Err(error) = store.take_back(decided).await {
                store.report("triage.screen.failed", error);
                return;
            }
        }
        store.notifications().done(nsh_core::t!(done));
    });
}

/// The strip over the inbox while strangers wait for a decision.
pub(in crate::pages) fn strip(
    store: Store,
    shown: impl Fn() -> bool + 'static,
    reviewing: Signal<bool>,
) -> impl IntoElement {
    let count = move || store.screened_senders().len();
    when(
        move || shown() && count() > 0,
        move || {
            view()
                .test_id("screening-strip")
                .flex_row()
                .items_center()
                .gap_2()
                .mx(ui::GUTTER)
                .mb_2()
                .ps_3()
                .pe_1()
                .py_1()
                .rounded(move || theme().radius)
                .bg(move || theme().muted)
                .child(
                    ui::icon(Icon::ShieldAlert, IconSize::Sm)
                        .text_color(move || theme().muted_foreground),
                )
                .child(
                    text(move || match count() {
                        1 => nsh_core::t!("triage.screen.waiting_one"),
                        count => nsh_core::t!("triage.screen.waiting", count = count),
                    })
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_sm()
                    .text_color(move || theme().foreground),
                )
                .child(
                    ui::sized_button(
                        Variant::Ghost,
                        ButtonSize::Sm,
                        tr("triage.screen.review_short"),
                    )
                    .on_press(move || reviewing.set(true)),
                )
        },
    )
}

/// Goes through the strangers who wait, one by one or several at once.
pub(in crate::pages) fn review_dialog(
    store: Store,
    nav: Nav,
    open: Signal<bool>,
) -> impl IntoElement {
    when(open, move || review(store, nav, open))
}

/// A stranger in the open dialog. It keeps its place whatever arrives.
#[derive(Clone, PartialEq)]
struct Stranger {
    sender: ScreenedSender,
    /// Whether it still waits: it can be decided about elsewhere meanwhile.
    waiting: bool,
}

/// The decisions of one dialog that went through, in order, each with whether
/// it accepted.
type Applied = Rc<RefCell<Vec<(bool, Rc<Decided>)>>>;

/// The dialog's own state: nothing is sent before it is applied.
#[derive(Clone, Copy)]
struct Review {
    rows: Signal<Rc<Vec<Stranger>>>,
    /// The answers chosen so far, by address: whether to accept.
    choices: Signal<BTreeMap<String, bool>>,
    /// Why the last answer to an address did not go through.
    failed: Signal<HashMap<String, Message>>,
    busy: Signal<bool>,
    applied: Stored<Applied>,
}

impl Review {
    fn new() -> Self {
        Self {
            rows: signal(Rc::default()),
            choices: signal(BTreeMap::new()),
            failed: signal(HashMap::new()),
            busy: signal(false),
            applied: stored(Applied::default()),
        }
    }

    /// Takes in who waits `now`: known rows stay where they are, new ones
    /// follow at the end.
    fn follow(self, now: &[ScreenedSender]) {
        let mut fresh: HashMap<&str, &ScreenedSender> = now
            .iter()
            .map(|sender| (sender.address.as_str(), sender))
            .collect();
        let mut rows = self.rows.with_untracked(|rows| (**rows).clone());
        for row in &mut rows {
            match fresh.remove(row.sender.address.as_str()) {
                Some(sender) => {
                    row.sender = sender.clone();
                    row.waiting = true;
                }
                None => row.waiting = false,
            }
        }
        rows.extend(
            now.iter()
                .filter(|sender| fresh.contains_key(sender.address.as_str()))
                .map(|sender| Stranger {
                    sender: sender.clone(),
                    waiting: true,
                }),
        );
        // An answer to someone decided about elsewhere has nothing to do.
        let choices = {
            let waiting: HashSet<&str> = rows
                .iter()
                .filter(|row| row.waiting)
                .map(|row| row.sender.address.as_str())
                .collect();
            let mut choices = self.choices.get_untracked();
            let before = choices.len();
            choices.retain(|address, _| waiting.contains(address.as_str()));
            (choices.len() != before).then_some(choices)
        };
        let rows = Rc::new(rows);
        let settled = |address: &String| {
            rows.iter()
                .any(|row| !row.waiting && row.sender.address == *address)
        };
        batch(|| {
            if self
                .failed
                .with_untracked(|failed| failed.keys().any(settled))
            {
                self.failed
                    .update(|failed| failed.retain(|address, _| !settled(address)));
            }
            if let Some(choices) = choices {
                self.choices.set(choices);
            }
            self.rows.set(Rc::clone(&rows));
        });
    }

    /// Chooses an answer, or takes the same one back.
    fn choose(self, address: String, accept: bool) {
        batch(|| {
            self.failed.update(|failed| {
                failed.remove(&address);
            });
            self.choices.update(|choices| {
                if choices.get(&address) == Some(&accept) {
                    choices.remove(&address);
                } else {
                    choices.insert(address, accept);
                }
            });
        });
    }

    /// Chooses `accept` for everyone without an answer yet.
    fn choose_rest(self, accept: bool) {
        let rows = self.rows.get_untracked();
        self.choices.update(|choices| {
            for row in rows.iter().filter(|row| row.waiting) {
                choices.entry(row.sender.address.clone()).or_insert(accept);
            }
        });
    }

    /// Sends the answers chosen. What fails stays in the dialog, which closes
    /// only when nothing did, and then offers one Undo for all that went
    /// through since it opened.
    fn apply(self, store: Store, open: Signal<bool>) {
        if self.busy.get_untracked() || self.choices.with_untracked(BTreeMap::is_empty) {
            return;
        }
        batch(|| {
            self.busy.set(true);
            self.failed.set(HashMap::new());
        });
        let (accept, block): (Vec<_>, Vec<_>) = self
            .choices
            .get_untracked()
            .into_iter()
            .partition(|(_, accept)| *accept);
        let addresses =
            |chosen: Vec<(String, bool)>| chosen.into_iter().map(|(address, _)| address).collect();
        let (accept, block): (Vec<String>, Vec<String>) = (addresses(accept), addresses(block));
        let applied = self.applied.get();
        store.run_operation(async move {
            let mut failed = HashMap::new();
            let went_through = |accept, decided: Decided| {
                if !decided.changed.is_empty() {
                    applied.borrow_mut().push((accept, Rc::new(decided)));
                }
            };
            if !accept.is_empty() {
                match store.accept_senders(accept.clone()).await {
                    Ok(decided) => went_through(true, decided),
                    Err(error) => {
                        failed.extend(accept.into_iter().map(|address| (address, error.clone())));
                    }
                }
            }
            if !block.is_empty() {
                match store.block_senders(block.clone()).await {
                    Ok(decided) => {
                        failed.extend(
                            block
                                .into_iter()
                                .filter(|address| decided.own.contains(&sender_key(address)))
                                .map(|address| (address, Message::Label("triage.block.own"))),
                        );
                        went_through(false, decided);
                    }
                    Err(error) => {
                        failed.extend(block.into_iter().map(|address| (address, error.clone())));
                    }
                }
            }
            let kept = self.choices.try_get();
            if kept.is_none() {
                // The dialog is gone with its window, and what it offered
                // lacks these.
                offer_undo(store, &applied.borrow());
            }
            if failed.is_empty() {
                open.try_set(false);
            } else if let Some(mut choices) = kept {
                choices.retain(|address, _| failed.contains_key(address));
                batch(|| {
                    self.choices.try_set(choices);
                    self.failed.try_set(failed);
                });
            } else if let Some(error) = failed.into_values().next() {
                store.report("triage.screen.failed", error);
            }
            self.busy.try_set(false);
        });
    }
}

/// Says what was decided, with one Undo for all of it.
fn offer_undo(store: Store, applied: &[(bool, Rc<Decided>)]) {
    let senders = |accepted: bool| -> Vec<&String> {
        applied
            .iter()
            .filter(|(accept, _)| *accept == accepted)
            .flat_map(|(_, decided)| &decided.changed)
            .collect()
    };
    let (text, undone) = match (senders(true).as_slice(), senders(false).as_slice()) {
        ([], []) => return,
        ([sender], []) => (
            nsh_core::t!("triage.screen.accepted", sender = sender),
            "triage.screen.undone",
        ),
        (all, []) => (
            nsh_core::t!("triage.screen.accepted_many", count = all.len()),
            "triage.screen.undone",
        ),
        ([], [sender]) => (
            nsh_core::t!("triage.block.done", sender = sender),
            "triage.block.undone",
        ),
        ([], all) => (
            nsh_core::t!("triage.block.done_many", count = all.len()),
            "triage.block.undone",
        ),
        (accepted, blocked) => (
            nsh_core::t!(
                "triage.screen.applied",
                accepted = accepted.len(),
                blocked = blocked.len()
            ),
            "triage.screen.applied_undone",
        ),
    };
    // The latest first: each puts back what held before it.
    let decisions: Rc<[Rc<Decided>]> = applied
        .iter()
        .rev()
        .map(|(_, decided)| Rc::clone(decided))
        .collect();
    store.notifications().offer_undo(text, move || {
        take_back(store, Rc::clone(&decisions), undone);
    });
}

fn review(store: Store, nav: Nav, open: Signal<bool>) -> impl IntoElement {
    let state = Review::new();
    let Review {
        rows,
        choices,
        failed,
        busy,
        applied,
    } = state;
    // However the dialog closes, what went through can be taken back.
    let applied = applied.get();
    cleanup(move || offer_undo(store, &applied.borrow()));
    // Once nobody waits any more there is nothing left to answer.
    effect(move || {
        let now = store.screened_senders();
        state.follow(&now);
        if now.is_empty() && !busy.get() {
            open.set(false);
        }
    });
    // Answers not applied are given up only when the person says so.
    let asking = stored(false);
    let leave = move |then: Option<Mailbox>| {
        if busy.get_untracked() || asking.get() {
            return;
        }
        let go = move || {
            batch(|| {
                if open.try_set(false)
                    && let Some(mailbox) = then
                {
                    nav.select_mailbox(mailbox);
                }
            });
        };
        let count = choices.with_untracked(BTreeMap::len);
        if count == 0 {
            go();
            return;
        }
        asking.replace(true);
        store.run_operation(async move {
            let title = if count == 1 {
                nsh_core::t!("triage.screen.discard_title_one")
            } else {
                nsh_core::t!("triage.screen.discard_title", count = count)
            };
            let answer = ui::confirm_destructive(
                title,
                "triage.screen.discard_hint",
                "triage.screen.discard",
            )
            .await;
            if asking.try_with(|asking| *asking = false).is_none() {
                return;
            }
            match answer {
                Ok(true) => go(),
                Ok(false) => {}
                Err(error) => store.report("triage.screen.failed", error),
            }
        });
    };
    let close = move || leave(None);
    let chosen = move || choices.with(BTreeMap::len);
    let undecided =
        move || rows.with(|rows| rows.iter().filter(|row| row.waiting).count()) > chosen();
    let list = nsh_core::element::list(
        move || rows.with(|rows| rows.len()),
        move |at| {
            let row = computed(move || rows.with(|rows| rows.get(at.index()).cloned()));
            sender_row(state, row)
        },
    )
    .keys(move || {
        rows.with(|rows| {
            rows.iter()
                .map(|row| row.sender.address.clone())
                .collect::<Vec<_>>()
        })
    })
    .estimated_item_size(px(if is_desktop() { 60.0 } else { 104.0 }))
    .test_id("screened-senders")
    .flex_1()
    .min_h(px(0.0));
    let compact = ui::is_compact();
    let rest = move |label, accept| {
        ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr(label))
            .disabled(move || busy.get() || !undecided())
            .on_press(move || state.choose_rest(accept))
    };
    let content = view()
        .when(compact, |body| body.flex_1())
        .when(!compact, |body| {
            body.h(move || px((window().height.0 - 48.0).clamp(0.0, 520.0)))
        })
        .min_h(px(0.0))
        .child(ui::dialog_header(tr("triage.screen.title"), close))
        .child(
            view()
                .px_5()
                .pt_3()
                .child(ui::note(tr("triage.screen.explain"))),
        )
        .child(
            view()
                .px_3()
                .py_1()
                .flex_row()
                .flex_wrap()
                .gap_1()
                .child(rest("triage.screen.accept_rest", true))
                .child(rest("triage.screen.block_rest", false)),
        )
        .child(list)
        .child(when(
            move || failed.with(|failed| !failed.is_empty()),
            move || {
                view().px_5().py_2().child(ui::inline_error(move || {
                    nsh_core::t!("triage.screen.partial", count = failed.with(HashMap::len))
                }))
            },
        ))
        .child(ui::dialog_footer(
            view()
                .flex_1()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    ui::button(Variant::Ghost, tr("triage.screen.read_mail"))
                        .disabled(busy)
                        .on_press(move || leave(Some(Mailbox::Screened))),
                )
                .child(view().flex_1())
                .child(
                    ui::button(Variant::Primary, move || match chosen() {
                        0 => nsh_core::t!("triage.screen.apply_none"),
                        1 => nsh_core::t!("triage.screen.apply_one"),
                        count => nsh_core::t!("triage.screen.apply", count = count),
                    })
                    .busy(busy)
                    .disabled(move || busy.get() || chosen() == 0)
                    .on_press(move || state.apply(store, open)),
                ),
        ));
    ui::modal(
        || nsh_core::t!("triage.screen.title"),
        px(560.0),
        if compact {
            ModalPlacement::Fill
        } else {
            ModalPlacement::Center
        },
        close,
        content,
    )
}

/// A stranger: who, how much waits, the newest subject and the two answers.
fn sender_row(state: Review, row: Memo<Option<Stranger>>) -> View {
    let Review {
        choices,
        failed,
        busy,
        ..
    } = state;
    let address = computed(move || {
        row.with(|row| {
            row.as_ref()
                .map(|row| row.sender.address.clone())
                .unwrap_or_default()
        })
    });
    let waiting = move || row.with(|row| row.as_ref().is_some_and(|row| row.waiting));
    let who = move || {
        row.with(|row| {
            row.as_ref()
                .map_or_else(String::new, |Stranger { sender, .. }| {
                    if sender.name.trim().is_empty() {
                        sender.address.clone()
                    } else {
                        format!("{} <{}>", sender.name.trim(), sender.address)
                    }
                })
        })
    };
    let detail = move || {
        row.with(|row| {
            row.as_ref()
                .map_or_else(String::new, |Stranger { sender, waiting }| {
                    if !waiting {
                        return nsh_core::t!("triage.screen.settled");
                    }
                    let subject = if sender.latest.subject.trim().is_empty() {
                        nsh_core::t!("mail.no_subject")
                    } else {
                        sender.latest.subject.clone()
                    };
                    if sender.count > 1 {
                        nsh_core::t!(
                            "triage.screen.detail",
                            subject = subject,
                            count = sender.count
                        )
                    } else {
                        subject
                    }
                })
        })
    };
    let issue = move || address.with(|address| failed.with(|failed| failed.get(address).cloned()));
    let about = view()
        .flex_1()
        .min_w(px(0.0))
        .justify_center()
        .gap_0p5()
        .px_2()
        .py_2()
        .child(
            text(who)
                .truncate()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground),
        )
        .child(
            text(detail)
                .truncate()
                .text_xs()
                .text_color(move || theme().muted_foreground),
        )
        .child(when(
            move || issue().is_some(),
            move || {
                text(move || issue().map(|issue| issue.text()).unwrap_or_default())
                    .text_xs()
                    .text_color(move || theme().destructive)
            },
        ));
    let answer = move |accept: bool, label, name: &'static str| {
        let on = move || {
            address.with(|address| choices.with(|choices| choices.get(address) == Some(&accept)))
        };
        answer_button(label, on)
            .accessibility_label(move || Some(nsh_core::t!(name, sender = address.get()).into()))
            .disabled(move || busy.get() || !waiting())
            .on_press(move || state.choose(address.get_untracked(), accept))
    };
    let answers = view()
        .flex_row()
        .items_center()
        .gap_1()
        .flex_shrink(0.0)
        .child(answer(
            false,
            "triage.screen.block",
            "triage.screen.block_name",
        ))
        .child(answer(
            true,
            "triage.screen.accept",
            "triage.screen.accept_name",
        ));
    if is_desktop() {
        view()
            .px_3()
            .flex_row()
            .items_center()
            .gap_2()
            .child(about)
            .child(answers)
    } else {
        view()
            .px_3()
            .pb_2()
            .child(about)
            .child(answers.justify_end())
    }
}

/// One of a stranger's two answers, marked while it is the one chosen.
fn answer_button(label: &'static str, on: impl Fn() -> bool + Copy + 'static) -> ButtonElement {
    ui::sized_button(Variant::Outline, ButtonSize::Sm, tr(label))
        .selected(on)
        .gap_1()
        .style_when(on, |style| {
            style
                .bg(move || theme().accent)
                .border_color(move || theme().primary)
        })
        .child(when(on, || {
            ui::icon(Icon::Check, IconSize::Sm).text_color(move || theme().primary)
        }))
}
