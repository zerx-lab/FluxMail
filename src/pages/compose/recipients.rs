//! Address entry, browsing entry points and recipient deduplication for the composer.

mod picker;
mod privacy;

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    time::Duration,
};

use fluxmail_proto::Correspondent;
use nsh_core::{keymap::When, prelude::*};

use crate::{
    i18n::tr,
    pages::people::{display_header, display_mailbox_address, person_card_with_trigger},
    recipient::{delimiters, recipient_address, split_display_address, tokens},
    store::{ComposeSender, ContactSuggestion, Domains, Store},
    ui::{self, ButtonSize},
};

use super::{Issue, Landing};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Field {
    To,
    Cc,
    Bcc,
}

impl Field {
    const ALL: [Self; 3] = [Self::To, Self::Cc, Self::Bcc];
    // Existing blind recipients must not be moved into visible headers.
    const DEDUP_ORDER: [Self; 3] = [Self::Bcc, Self::To, Self::Cc];

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::To => "compose.to",
            Self::Cc => "compose.cc",
            Self::Bcc => "compose.bcc",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Row {
    pub(super) chips: Signal<Vec<Correspondent>>,
    pub(super) input: Signal<String>,
}

#[derive(Clone, Copy)]
pub(super) struct Recipients {
    pub(super) to: Row,
    pub(super) cc: Row,
    pub(super) bcc: Row,
}

impl Recipients {
    fn row(self, field: Field) -> Row {
        match field {
            Field::To => self.to,
            Field::Cc => self.cc,
            Field::Bcc => self.bcc,
        }
    }

    /// Adds the people of `field` to `seen`, with `typed` those still being
    /// typed too (tracked).
    fn collect(self, field: Field, typed: bool, seen: &mut HashSet<String>) {
        let Row { chips, input } = self.row(field);
        chips.with(|list| {
            seen.extend(
                list.iter()
                    .map(|person| mailbox_key(&person.address).into_owned()),
            );
        });
        if typed {
            input.with(|raw| {
                // A valid mailbox in an unfinished list still belongs to this field.
                seen.extend(tokens(raw).filter_map(|token| {
                    let (_, address) = split_display_address(token)?;
                    let address = recipient_address(address)?;
                    Some(mailbox_key(address.as_str()).into_owned())
                }));
            });
        }
    }

    /// Whom an addition to `target` leaves where they are: its own people,
    /// and the blind ones, who never move into a header everyone reads.
    /// Anyone else moves to `target`.
    fn existing(self, target: Field, include_target_input: bool) -> HashSet<String> {
        let mut seen = HashSet::new();
        self.collect(target, include_target_input, &mut seen);
        if target != Field::Bcc {
            self.collect(Field::Bcc, true, &mut seen);
        }
        seen
    }

    /// Everyone in any field, those still being typed too (tracked).
    fn everyone(self) -> HashSet<String> {
        let mut seen = HashSet::new();
        for field in Field::ALL {
            self.collect(field, true, &mut seen);
        }
        seen
    }

    /// Whom the contact picker shows as added when it adds to `target`.
    /// Unlike an address typed there, a group chosen in it moves nobody
    /// between the visible fields.
    fn entered(self, target: Field) -> HashSet<String> {
        match target {
            Field::Bcc => self.existing(target, true),
            Field::To | Field::Cc => self.everyone(),
        }
    }

    /// The first of `people` who cannot join `field` because they get a
    /// blind copy (untracked).
    fn blind_among(self, field: Field, people: &[Correspondent]) -> Option<SharedString> {
        if field == Field::Bcc {
            return None;
        }
        let mut blind = HashSet::new();
        untracked(|| self.collect(Field::Bcc, true, &mut blind));
        people
            .iter()
            .find(|person| blind.contains(mailbox_key(&person.address).as_ref()))
            .map(|person| SharedString::from(display_mailbox_address(&person.address)))
    }

    /// Everyone the message would go to now, tracked: committed people and the
    /// complete addresses still being typed, lowercase and in a stable order.
    pub(super) fn mailboxes(self) -> Vec<String> {
        let mut all: Vec<String> = self.everyone().into_iter().collect();
        all.sort_unstable();
        all
    }

    /// Adds `people` to `field`, taking them out of the visible field they
    /// were in. Returns how many were not there already.
    fn add(
        self,
        field: Field,
        mut people: Vec<Correspondent>,
        include_target_input: bool,
    ) -> usize {
        untracked(|| {
            let mut used = self.existing(field, include_target_input);
            people.retain(|person| used.insert(mailbox_key(&person.address).into_owned()));
            let count = people.len();
            if count == 0 {
                return count;
            }
            let added: HashSet<String> = people
                .iter()
                .map(|person| mailbox_key(&person.address).into_owned())
                .collect();
            let moves =
                |person: &Correspondent| added.contains(mailbox_key(&person.address).as_ref());
            batch(|| {
                let mut names = HashMap::new();
                for other in [Field::To, Field::Cc] {
                    let chips = self.row(other).chips;
                    if other == field || !chips.with(|list| list.iter().any(moves)) {
                        continue;
                    }
                    chips.update(|list| {
                        list.retain(|person| {
                            let leaves = moves(person);
                            if leaves && let Some(name) = &person.name {
                                names.insert(
                                    mailbox_key(&person.address).into_owned(),
                                    name.clone(),
                                );
                            }
                            !leaves
                        });
                    });
                }
                // An address typed on its own keeps the name it was known by.
                for person in &mut people {
                    if person.name.is_none() {
                        person.name = names.remove(mailbox_key(&person.address).as_ref());
                    }
                }
                self.row(field).chips.update(|list| list.extend(people));
            });
            count
        })
    }

    pub(super) fn for_draft(
        self,
        quote: Option<&fluxmail_proto::Draft>,
    ) -> Result<RecipientLists, Issue> {
        RecipientLists {
            to: self.to.chips.get_untracked(),
            cc: self.cc.chips.get_untracked(),
            bcc: self.bcc.chips.get_untracked(),
        }
        .with_pending(|field| {
            let original = quote.map_or(&[][..], |draft| match field {
                Field::To => draft.to.as_slice(),
                Field::Cc => draft.cc.as_slice(),
                Field::Bcc => draft.bcc.as_slice(),
            });
            self.row(field)
                .input
                .with_untracked(|raw| parse_recipient_tokens(raw, original, field.label()))
        })
    }

    pub(super) fn editor(
        self,
        store: Store,
        sender: Signal<ComposeSender>,
        session: RecipientSession<impl Fn() + Copy + 'static>,
    ) -> impl IntoElement {
        let to_ref = element_ref();
        let cc_ref = element_ref();
        let bcc_ref = element_ref();
        let hidden = signal(HashSet::<String>::new());
        let domains = computed(move || {
            store
                .recipient_policy(sender.with(|s| s.account))
                .map(|policy| policy.domains)
                .unwrap_or_default()
        });
        let open = session.picker;
        let busy = session.busy;
        let show_cc = session.show_cc;
        let show_bcc = session.show_bcc;
        let moved = signal(None);
        let edit = move || {
            moved.set(None);
            (session.edit)();
        };
        let issue = session.issue;
        let landing = session.landing;
        // The pressed button goes away with its press: the keyboard goes on
        // in the row it opened.
        let open_row = move |field, shown: Signal<bool>| {
            landing.with(|at| *at = Some(Landing::Recipients(field)));
            shown.set(true);
        };
        let recipient_row = move |field, anchor| {
            let row = self.row(field);
            let picker_trigger = ui::composer::recipient_picker_button(move || {
                nsh_core::t!(
                    "compose.browse_recipients",
                    field = nsh_core::t!(field.label())
                )
            })
            .element_ref(&anchor)
            .has_popup(true)
            .expanded(move || Some(open.get() == Some(field)))
            .disabled(busy)
            .on_press(move || open.set(Some(field)));
            let trailing = view()
                .flex_row()
                .items_center()
                .gap_1()
                .child(picker_trigger)
                .child((field == Field::To).then(|| {
                    view()
                        .flex_row()
                        .gap_1()
                        .child(when(
                            move || !show_cc.get(),
                            move || {
                                ui::sized_button(
                                    ui::Variant::Ghost,
                                    ButtonSize::Xs,
                                    tr("compose.cc"),
                                )
                                .disabled(busy)
                                .on_press(move || open_row(Field::Cc, show_cc))
                            },
                        ))
                        .child(when(
                            move || !show_bcc.get() && !session.meeting.active(),
                            move || {
                                ui::sized_button(
                                    ui::Variant::Ghost,
                                    ButtonSize::Xs,
                                    tr("compose.bcc"),
                                )
                                .disabled(busy)
                                .on_press(move || open_row(Field::Bcc, show_bcc))
                            },
                        ))
                }))
                .into_element();
            recipient_header_row(
                self,
                field,
                row,
                Autocomplete {
                    store,
                    sender,
                    domains,
                    busy,
                    picker: open,
                    hidden,
                    edit,
                    issue,
                    auto_focus: Landing::Recipients(field).take(landing),
                },
                trailing,
            )
        };
        view()
            .child(recipient_row(Field::To, to_ref))
            .child(when(show_cc, move || recipient_row(Field::Cc, cc_ref)))
            .child(when(show_bcc, move || recipient_row(Field::Bcc, bcc_ref)))
            .child(dynamic(move || {
                // Count complete addresses still being typed as well as chips.
                let count = domains.with(|domains| {
                    if domains.count() == 0 {
                        return 0;
                    }
                    self.everyone()
                        .iter()
                        .filter(|address| domains.external(address))
                        .count()
                });
                (count > 0).then(|| {
                    ui::compose_header_row(
                        tr("office.review.label"),
                        ui::note(move || nsh_core::t!("office.review.live", count = count)),
                        None,
                    )
                })
            }))
            .child(privacy::action(self, session, moved))
            .child(dynamic(move || {
                open.get().map(|field| {
                    let anchor = match field {
                        Field::To => to_ref,
                        Field::Cc => cc_ref,
                        Field::Bcc => bcc_ref,
                    };
                    picker::recipient_picker(store, sender, self, field, edit, move || {
                        open.set(None);
                        if is_desktop() {
                            anchor.focus();
                        }
                    })
                })
            }))
    }
}

#[derive(Clone, Copy)]
pub(super) struct RecipientSession<E> {
    pub(super) quote: Signal<Option<std::rc::Rc<fluxmail_proto::Draft>>>,
    pub(super) meeting: super::meeting::Control,
    pub(super) show_cc: Signal<bool>,
    pub(super) show_bcc: Signal<bool>,
    pub(super) busy: Signal<bool>,
    pub(super) picker: Signal<Option<Field>>,
    pub(super) edit: E,
    pub(super) issue: Signal<Option<Issue>>,
    pub(super) landing: Stored<Option<Landing>>,
}

#[derive(Clone, PartialEq)]
pub(super) struct RecipientLists {
    pub(super) to: Vec<Correspondent>,
    pub(super) cc: Vec<Correspondent>,
    pub(super) bcc: Vec<Correspondent>,
}

impl RecipientLists {
    fn get_mut(&mut self, field: Field) -> &mut Vec<Correspondent> {
        match field {
            Field::To => &mut self.to,
            Field::Cc => &mut self.cc,
            Field::Bcc => &mut self.bcc,
        }
    }

    pub(super) fn dedup(&mut self) -> HashSet<String> {
        let mut used = HashSet::new();
        for field in Field::DEDUP_ORDER {
            self.get_mut(field)
                .retain(|person| used.insert(mailbox_key(&person.address).into_owned()));
        }
        used
    }

    fn with_pending(
        mut self,
        mut pending: impl FnMut(Field) -> Result<Vec<Correspondent>, Issue>,
    ) -> Result<Self, Issue> {
        // Blind recipients take precedence even while their field is uncommitted.
        // Between visible fields, keep placements the user has already committed.
        self.bcc.extend(pending(Field::Bcc)?);
        let mut used = self.dedup();
        for field in [Field::To, Field::Cc] {
            self.get_mut(field).extend(
                pending(field)?
                    .into_iter()
                    .filter(|person| used.insert(mailbox_key(&person.address).into_owned())),
            );
        }
        Ok(self)
    }
}

/// Use the delivery envelope's case-insensitive identity without changing
/// the spelling of the address we actually send.
fn mailbox_key(address: &str) -> Cow<'_, str> {
    let address = address.trim();
    if !address.is_ascii() {
        Cow::Owned(crate::recipient::mailbox_key(address).unwrap_or_else(|| address.to_lowercase()))
    } else if address.bytes().any(|byte| byte.is_ascii_uppercase()) {
        Cow::Owned(address.to_lowercase())
    } else {
        Cow::Borrowed(address)
    }
}

pub(super) fn parse_recipient_tokens(
    input: &str,
    original: &[Correspondent],
    field: &'static str,
) -> Result<Vec<Correspondent>, Issue> {
    tokens(input)
        .map(|token| {
            let (explicit_name, raw_address) =
                split_display_address(token).ok_or(Issue::InvalidAddress(field))?;
            let address = recipient_address(raw_address).ok_or(Issue::InvalidAddress(field))?;
            let name = explicit_name.map(ToOwned::to_owned).or_else(|| {
                if original.is_empty() {
                    return None;
                }
                let key = mailbox_key(address.as_str());
                original
                    .iter()
                    .find(|person| mailbox_key(&person.address) == key)
                    .and_then(|person| person.name.clone())
            });
            Ok(Correspondent {
                name,
                address: address.into(),
            })
        })
        .collect()
}

struct Autocomplete<E> {
    store: Store,
    sender: Signal<ComposeSender>,
    domains: Memo<Domains>,
    busy: Signal<bool>,
    picker: Signal<Option<Field>>,
    hidden: Signal<HashSet<String>>,
    edit: E,
    issue: Signal<Option<Issue>>,
    auto_focus: bool,
}

fn recipient_header_row(
    recipients: Recipients,
    field: Field,
    Row { chips, input }: Row,
    settings: Autocomplete<impl Fn() + Copy + 'static>,
    trailing: AnyElement,
) -> impl IntoElement {
    let Autocomplete {
        store,
        sender,
        domains,
        busy,
        picker,
        hidden,
        edit,
        issue,
        auto_focus,
    } = settings;
    let suggestions = signal(None);
    let highlighted = signal(None::<String>);
    let focused = signal(false);
    let editing = signal(false);
    let composing = signal(false);
    let dismissed = signal(false);
    let input_ref = element_ref();
    let chip_row_ref = element_ref();
    let row_ref = element_ref();
    row_ref.on_focus_out(move || editing.set(false));

    let query = computed(move || {
        if !editing.get()
            || busy.get()
            || picker.get().is_some()
            || composing.get()
            || dismissed.get()
        {
            return None;
        }
        let query = input.with(|raw| {
            let raw = raw.trim();
            (!raw.is_empty()).then(|| raw.to_owned())
        })?;
        Some((
            query,
            sender.with(|sender| sender.account),
            store.contacts_revision(),
        ))
    });
    effect(move || {
        let current = query.get();
        highlighted.set(None);
        suggestions.set(None);
        if let Some((query, account, revision)) = current {
            spawn(async move {
                timer(Duration::from_millis(125)).await;
                let found = store
                    .suggest_contacts(query.clone(), 8, Some(account))
                    .await;
                suggestions.set(Some(((query, account, revision), found)));
            });
        }
    });
    let available = computed(move || {
        let Some(current) = query.get() else {
            return Vec::new();
        };
        suggestions.with(|result: &Option<(_, Vec<ContactSuggestion>)>| {
            let Some((_, found)) = result.as_ref().filter(|(key, _)| *key == current) else {
                return Vec::new();
            };
            let mut used = recipients.existing(field, false);
            hidden.with(|hidden| {
                found
                    .iter()
                    .filter(|candidate| {
                        let key = mailbox_key(&candidate.address);
                        !hidden.contains(key.as_ref())
                            && recipient_address(&candidate.address).is_some()
                            && used.insert(key.into_owned())
                    })
                    .cloned()
                    .collect()
            })
        })
    });
    let opts = KeyOptions {
        when: When::Always,
        repeat: true,
        for_focus: true,
        ..Default::default()
    };
    effect(move || {
        if !focused.get() || available.with(Vec::is_empty) {
            return;
        }
        let step = move |forward: bool| {
            let next = available.with_untracked(|list| {
                let last = list.len().checked_sub(1)?;
                let index = highlighted.with_untracked(|current| {
                    let current = current.as_deref()?;
                    list.iter().position(|item| item.address == current)
                });
                let next = match (index, forward) {
                    (None, true) => 0,
                    (None | Some(0), false) => last,
                    (Some(index), true) => (index + 1) % list.len(),
                    (Some(index), false) => index - 1,
                };
                list.get(next).map(|item| item.address.clone())
            });
            highlighted.set(next);
        };
        for key in ["down", "ctrl+n"] {
            on_key_with(key, opts, move |_| step(true));
        }
        for key in ["up", "ctrl+p"] {
            on_key_with(key, opts, move |_| step(false));
        }
    });
    let animate_chips = move || ui::composer::animate_recipient_chips(chip_row_ref);
    effect(move || {
        if !focused.get()
            || busy.get()
            || picker.get().is_some()
            || composing.get()
            || !input.with(String::is_empty)
            || chips.with(Vec::is_empty)
        {
            return;
        }
        on_key_with("backspace", opts, move |_| {
            animate_chips();
            chips.update(|list| {
                list.pop();
            });
            edit();
        });
    });

    let on_change = move |next: String| {
        batch(|| {
            dismissed.set(false);
            let mut blind = None;
            if !composing.get_untracked()
                && let Some((at, sep)) = delimiters(&next).last()
                && let Some(head) = next.get(..at)
                && let Ok(parsed) = parse_recipient_tokens(head, &[], field.label())
            {
                blind = recipients.blind_among(field, &parsed);
                if blind.is_some() {
                    input.set(next);
                } else {
                    if !parsed.is_empty() {
                        animate_chips();
                        recipients.add(field, parsed, false);
                    }
                    input.set(
                        next.get(at + sep.len_utf8()..)
                            .unwrap_or_default()
                            .to_owned(),
                    );
                }
            } else {
                input.set(next);
            }
            edit();
            if let Some(address) = blind {
                issue.set(Some(Issue::AlreadyBlind(address)));
            }
        });
    };
    let commit = move |people: Vec<Correspondent>| {
        if let Some(address) = recipients.blind_among(field, &people) {
            issue.set(Some(Issue::AlreadyBlind(address)));
            return;
        }
        animate_chips();
        batch(|| {
            recipients.add(field, people, false);
            input.set(String::new());
            edit();
        });
        input_ref.focus();
    };
    let pick = move |candidate: ContactSuggestion| {
        if let Some(address) = recipient_address(&candidate.address) {
            commit(vec![Correspondent {
                name: candidate.name,
                address: address.into(),
            }]);
        }
    };
    let on_submit = move || {
        if busy.get_untracked() || picker.get_untracked().is_some() || composing.get_untracked() {
            return;
        }
        let typed = input.with_untracked(|raw| parse_recipient_tokens(raw, &[], field.label()));
        if let Ok(people) = typed {
            if !people.is_empty() {
                commit(people);
            }
            return;
        }
        // An address the user started typing is never replaced by a different
        // suggestion on Return, even if the user moved through the options.
        if input.with_untracked(|raw| raw.contains(['@', '<', '>'])) {
            return;
        }
        if let Some(candidate) = available.with_untracked(|list| {
            highlighted.with_untracked(|current| {
                let current = current.as_deref()?;
                list.iter().find(|item| item.address == current).cloned()
            })
        }) {
            pick(candidate);
        }
    };
    let chips_and_input = view()
        .element_ref(&chip_row_ref)
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_1p5()
        .child(each(
            chips,
            |person: &Correspondent| mailbox_key(&person.address).into_owned(),
            move |person, _| {
                dynamic(move || {
                    let person = person.get();
                    let display_address = display_mailbox_address(&person.address);
                    let name = person.name.as_deref().map(display_header);
                    let (label, detail) = match name.filter(|name| !name.trim().is_empty()) {
                        Some(name) => {
                            let detail = SharedString::from(format!("{name} <{display_address}>"));
                            (SharedString::from(name), detail)
                        }
                        None => {
                            let address = SharedString::from(display_address);
                            (address.clone(), address)
                        }
                    };
                    let address = person.address.clone();
                    let (label, detail) = if domains.with(|domains| domains.external(&address)) {
                        (
                            SharedString::from(nsh_core::t!("office.review.badge", name = label)),
                            SharedString::from(nsh_core::t!("office.review.badge", name = detail)),
                        )
                    } else {
                        (label, detail)
                    };
                    let trigger = ui::composer::recipient_chip_trigger(
                        label.clone(),
                        detail.clone(),
                        move || busy.get(),
                    );
                    ui::recipient_chip(
                        label,
                        detail,
                        person_card_with_trigger(person, trigger),
                        move || busy.get(),
                        move || {
                            animate_chips();
                            chips.update(|list| list.retain(|item| item.address != address));
                            edit();
                        },
                    )
                })
            },
        ))
        .child(
            ui::inline_header_input(
                input,
                field.label(),
                Some("compose.recipient_placeholder"),
                move || busy.get(),
                on_change,
                on_submit,
            )
            .element_ref(&input_ref)
            .auto_focus(auto_focus)
            .submit_behavior(SubmitBehavior::Submit)
            .auto_capitalize(AutoCapitalize::None)
            .auto_correct(false)
            .on_composition_change(move |event: &Composition| composing.set(event.composing))
            .on_focus(move || {
                batch(|| {
                    if !editing.get_untracked() {
                        dismissed.set(false);
                    }
                    editing.set(true);
                    focused.set(true);
                });
            })
            .on_blur(move || focused.set(false)),
        );

    view()
        .element_ref(&row_ref)
        .child(ui::compose_header_row(
            tr(field.label()),
            chips_and_input,
            Some(trailing),
        ))
        .child(ui::recipient_suggestions_popover(
            input_ref,
            move || !available.with(Vec::is_empty),
            move || dismissed.set(true),
            each(
                move || available.get(),
                |item: &ContactSuggestion| mailbox_key(&item.address).into_owned(),
                move |item, _| {
                    let picked = move || {
                        // A closing popover may still be mounted for its exit motion.
                        let candidate = item.get_untracked();
                        if available.with_untracked(|items| items.contains(&candidate)) {
                            pick(candidate);
                        }
                    };
                    let hide = move || {
                        let candidate = item.get_untracked();
                        if available.with_untracked(|items| items.contains(&candidate)) {
                            hidden.update(|addresses| {
                                addresses.insert(mailbox_key(&candidate.address).into_owned());
                            });
                            highlighted.set(None);
                            store.hide_suggestion(candidate.address);
                            input_ref.focus();
                        }
                    };
                    ui::recipient_suggestion_option(
                        move || {
                            item.with(|candidate| {
                                candidate
                                    .name
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|name| !name.is_empty())
                                    .map(|name| SharedString::from(name.to_owned()))
                            })
                        },
                        move || {
                            item.with(|candidate| SharedString::from(candidate.address.clone()))
                        },
                        move || {
                            highlighted.with(|current| {
                                item.with(|candidate| {
                                    current.as_deref() == Some(candidate.address.as_str())
                                })
                            })
                        },
                        picked,
                        Some(hide),
                    )
                },
            ),
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pending_blind_copy_hides_both_spellings_of_an_international_domain() {
        for (shown, hidden) in [
            ("Guest@bücher.de", "guest@xn--bcher-kva.de"),
            ("Guest@xn--bcher-kva.de", "guest@bücher.de"),
        ] {
            let lists = RecipientLists {
                to: parse_recipient_tokens(shown, &[], "compose.to").unwrap(),
                cc: Vec::new(),
                bcc: Vec::new(),
            }
            .with_pending(|field| {
                let raw = match field {
                    Field::To | Field::Cc => shown,
                    Field::Bcc => hidden,
                };
                parse_recipient_tokens(raw, &[], field.label())
            })
            .unwrap();
            assert!(lists.to.is_empty() && lists.cc.is_empty());
            assert_eq!(lists.bcc.len(), 1);
            assert_eq!(lists.bcc.first().unwrap().address, hidden);
        }
    }

    #[test]
    fn prefilled_blind_recipient_keeps_exact_spelling_and_suppresses_visible_variants() {
        let person = |address: &str| Correspondent {
            name: None,
            address: address.to_owned(),
        };
        let mut lists = RecipientLists {
            to: vec![person("team@example.org"), person("other@example.org")],
            cc: vec![person("Team@Example.ORG"), person("équipe@example.org")],
            bcc: vec![person("team@EXAMPLE.ORG"), person("Équipe@example.org")],
        };
        lists.dedup();
        assert_eq!(
            lists.bcc,
            vec![person("team@EXAMPLE.ORG"), person("Équipe@example.org")]
        );
        assert_eq!(lists.to, vec![person("other@example.org")]);
        assert!(lists.cc.is_empty());
    }

    #[test]
    fn uncommitted_bcc_entry_overrides_visible_chips_and_pending_addresses() {
        let person = |address: &str| Correspondent {
            name: None,
            address: address.to_owned(),
        };
        let lists = RecipientLists {
            to: vec![person("Team@example.org")],
            cc: vec![person("work@example.org"), person("Keep@example.org")],
            bcc: vec![person("Blind@example.org")],
        }
        .with_pending(|field| {
            let raw = match field {
                Field::To => "blind@example.org; stay@example.org; keep@example.org",
                Field::Cc => "team@example.org",
                Field::Bcc => "TEAM@EXAMPLE.ORG; Work@example.org",
            };
            parse_recipient_tokens(raw, &[], field.label())
        })
        .unwrap();

        assert_eq!(lists.to, vec![person("stay@example.org")]);
        assert_eq!(lists.cc, vec![person("Keep@example.org")]);
        assert_eq!(
            lists.bcc,
            vec![
                person("Blind@example.org"),
                person("TEAM@example.org"),
                person("Work@example.org")
            ]
        );
    }

    #[test]
    fn quoted_delimiters_are_not_recipient_separators() {
        let parsed = parse_recipient_tokens(
            "\"Doe, Ada <Support>\" <Ada@EXAMPLE.ORG>；B@example.org",
            &[],
            "compose.to",
        )
        .unwrap();
        assert_eq!(
            parsed.first().and_then(|person| person.name.as_deref()),
            Some("Doe, Ada <Support>")
        );
        assert_eq!(
            parsed.first().map(|person| person.address.as_str()),
            Some("Ada@example.org")
        );
        assert_eq!(
            parsed.get(1).map(|person| person.address.as_str()),
            Some("B@example.org")
        );
    }

    #[test]
    fn trailing_junk_and_invalid_completed_tokens_are_rejected() {
        for raw in [
            "Ada <ada@example.org> tail",
            "Ada <ada@example.org>; bad; B@example.org",
            "Alice <alice@example.org> Bob <bob@example.net>",
            "\"Alice <alice@example.org>",
            "Alice\" <alice@example.org>",
            "Alice > <alice@example.org>",
        ] {
            assert!(matches!(
                parse_recipient_tokens(raw, &[], "compose.cc"),
                Err(Issue::InvalidAddress("compose.cc"))
            ));
        }
    }
}
