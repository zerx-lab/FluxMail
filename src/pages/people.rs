//! A message address and the address-book cards and correspondence it matches.

use fluxmail_proto::{
    Account, Contact, ContactEmail, ContactFields, ContactId, ContactPageRequest, ContactSort,
    ContactSource, ContactSummary, Correspondent,
};
use nsh_core::{element::set_clipboard_text, prelude::*};

use super::{
    contact_editor::EditContact,
    contacts::provide_book,
    correspondence::{RECENT_BRIEF, correspondence},
};
use crate::{
    i18n::tr,
    mail_security::clean_invisible_text,
    nav::{ComposeRequest, ensure_nav},
    recipient::recipient_address,
    store::{Message, Store, use_store},
    ui::{self, ButtonSize, CopyState, Icon, ModalPlacement, Variant, reader as styled},
};

const PICKER_PAGE_SIZE: u32 = 24;

/// A correspondent as a compact, independently focusable person-card trigger.
pub(super) fn person_card(person: Correspondent) -> impl IntoElement {
    let label = mailbox_label(&person);
    if card_address(&person).is_none() {
        return styled::envelope_address(label, true).into_element();
    }
    let trigger = styled::person_trigger(label.clone(), styled::envelope_address(label, false));
    person_card_with_trigger(person, trigger).into_element()
}

/// The same card on an existing focusable address trigger. The trigger's native
/// press is installed by the popover. Keep other controls outside its bounds.
pub(super) fn person_card_with_trigger(
    person: Correspondent,
    trigger: impl IntoElement,
) -> impl IntoElement {
    if card_address(&person).is_none() {
        return trigger.into_element();
    }
    let open = signal(false);
    let first_action = element_ref();
    styled::person_popover(
        trigger,
        open,
        first_action,
        dynamic(move || card_contents(&person, open, first_action)),
    )
    .into_element()
}

fn card_contents(
    person: &Correspondent,
    open: Signal<bool>,
    first_action: ElementRef,
) -> impl IntoElement + use<> {
    let store = use_store();
    let nav = ensure_nav();
    let edit = provide_book().draft;
    let choosing = signal(false);
    let exact_address = person.address.trim();
    let address = SharedString::from(exact_address.to_owned());
    let name = person
        .name
        .as_deref()
        .map(display_header)
        .unwrap_or_default();
    let name = if name.eq_ignore_ascii_case(exact_address) {
        SharedString::default()
    } else {
        SharedString::from(name)
    };
    let can_write = recipient_address(exact_address).is_some();
    let address_for_copy = address.clone();
    let address_for_picker = address.clone();
    let write = can_write.then(|| {
        let recipient = Correspondent {
            name: (!name.is_empty()).then(|| name.to_string()),
            address: exact_address.to_owned(),
        };
        ui::sized_icon_label_button(
            Variant::Primary,
            ButtonSize::Sm,
            Icon::Compose,
            tr("contacts.compose"),
        )
        .element_ref(&first_action)
        .on_press(move || {
            open.set(false);
            nav.open_compose(ComposeRequest::NewToMany(vec![recipient.clone()]));
        })
    });
    let copy = styled::person_copy_button(move |done| {
        let address = address_for_copy.to_string();
        spawn(async move {
            done(CopyState::from_clipboard_write(
                set_clipboard_text(address).await,
            ))
        });
    })
    .when(!can_write, |copy| copy.element_ref(&first_action));

    view()
        .child(
            scroll()
                .max_h(move || px((window().height.0 * 0.65).min(560.0)))
                .child(
                    view()
                        .p_3()
                        .gap_3()
                        .child(
                            view()
                                .flex_row()
                                .items_start()
                                .gap_2()
                                .child(
                                    styled::person_identity(name.clone(), address.clone())
                                        .flex_1()
                                        .min_w(px(0.0)),
                                )
                                .child(
                                    ui::header_button(Icon::Close, "common.close", || false)
                                        .on_press(move || open.set(false)),
                                ),
                        )
                        .child(
                            view()
                                .flex_row()
                                .flex_wrap()
                                .gap_2()
                                .child(write)
                                .child(copy),
                        )
                        .child(matches_section(
                            store, name, address, can_write, edit, choosing,
                        ))
                        .child(styled::person_card_section().child(correspondence(
                            vec![exact_address.to_owned()],
                            RECENT_BRIEF,
                            move || open.set(false),
                        ))),
                ),
        )
        .child(when(choosing, move || {
            existing_contact_picker(store, address_for_picker.clone(), choosing, edit)
        }))
}

fn matches_section(
    store: Store,
    name: SharedString,
    address: SharedString,
    can_save: bool,
    edit: Signal<Option<EditContact>>,
    choosing: Signal<bool>,
) -> impl IntoElement {
    let accounts = computed(move || store.accounts());
    let lookup = address.clone();
    let matches = resource(
        move || Some(store.contacts_revision()),
        move |_, _| {
            let address = lookup.to_string();
            async move { store.contacts_by_email(address).await }
        },
    );
    // Every change in the address book reads the matches again. Compared by
    // what they show, unchanged ones keep their view and a press in progress.
    let failed = computed(move || matches.with_error(|error| error.is_some()));
    let cards = computed(move || {
        matches.with(|cards| cards.map(|cards| cards.iter().map(Match::new).collect::<Vec<_>>()))
    });
    styled::person_card_section()
        .child(ui::caption(tr("contacts.person.matches")))
        .child(dynamic(move || {
            if failed.get() {
                return ui::retry_state("contacts.load_failed", move || matches.refetch())
                    .into_element();
            }
            cards.with(|cards| {
                let Some(cards) = cards else {
                    return ui::loading_state("contacts.loading").into_element();
                };
                let create = (can_save && cards.is_empty()).then(|| {
                    let name = name.clone();
                    let address = address.clone();
                    ui::sized_icon_label_button(
                        Variant::Outline,
                        ButtonSize::Sm,
                        Icon::Plus,
                        tr("contacts.person.save"),
                    )
                    .on_press(move || {
                        edit.set(Some(EditContact {
                            fields: ContactFields {
                                name: name.to_string(),
                                emails: vec![new_email(address.as_str())],
                                ..ContactFields::default()
                            },
                            ..EditContact::default()
                        }));
                    })
                });
                accounts.with(|accounts| {
                    view()
                        .gap_2()
                        .child(
                            cards
                                .is_empty()
                                .then(|| ui::note(tr("contacts.person.no_match"))),
                        )
                        .children(cards.iter().map(|card| {
                            let id = card.id;
                            match_row(accounts, card, move || {
                                let selected = matches.with(|cards| {
                                    cards
                                        .and_then(|cards| cards.iter().find(|card| card.id == id))
                                        .cloned()
                                });
                                if let Some(card) = selected {
                                    edit.set(Some(edit_request(card)));
                                }
                            })
                        }))
                        .child(view().flex_row().flex_wrap().gap_2().child(create).child(
                            can_save.then(|| {
                                ui::sized_button(
                                    Variant::Ghost,
                                    ButtonSize::Sm,
                                    tr("contacts.person.add_existing"),
                                )
                                .on_press(move || choosing.set(true))
                            }),
                        ))
                        .into_element()
                })
            })
        }))
}

/// What a matching card shows.
#[derive(PartialEq)]
struct Match {
    id: ContactId,
    title: SharedString,
    organization: SharedString,
    collected: bool,
    source: Option<ContactSource>,
}

impl Match {
    fn new(card: &Contact) -> Self {
        let fields = &card.fields;
        let address = fields
            .emails
            .first()
            .map_or("", |email| email.address.as_str());
        Self {
            id: card.id,
            title: card_title(&fields.name, address, &fields.organization),
            organization: display_header(&fields.organization).into(),
            collected: card.collected,
            source: card.source.clone(),
        }
    }
}

fn match_row(accounts: &[Account], card: &Match, on_edit: impl Fn() + 'static) -> AnyElement {
    let title = card.title.clone();
    let label = if card.collected {
        "contacts.person.save"
    } else {
        "contacts.person.edit"
    };
    let details = card.organization.clone();
    let source = source_label(accounts, card.source.as_ref(), card.collected);
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .child(styled::person_match(title.clone(), details, source))
        .child(
            ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr(label))
                .accessibility_label(move || {
                    Some(SharedString::from(nsh_core::t!(
                        "contacts.person.card_action",
                        action = tr(label)(),
                        name = title.as_str()
                    )))
                })
                .on_press(on_edit),
        )
        .into_element()
}

/// A second tap supersedes the first, even after picking A, B, then A again.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct PickerChoice {
    contact: Option<ContactId>,
    revision: u64,
}

impl PickerChoice {
    fn choose(self, id: ContactId) -> Self {
        Self {
            contact: Some(id),
            revision: self.revision.wrapping_add(1),
        }
    }

    fn cancel(&mut self) {
        self.contact = None;
    }

    fn accepts(self, request: Self) -> bool {
        self.contact.is_some() && self == request
    }
}

fn existing_contact_picker(
    store: Store,
    address: SharedString,
    choosing: Signal<bool>,
    edit: Signal<Option<EditContact>>,
) -> impl IntoElement {
    let offset = signal(0_u32);
    let draft = signal(String::new());
    let submitted = signal(String::new());
    let choice = signal(PickerChoice::default());
    let pending = move || choice.with(|choice| choice.contact.is_some());
    let selection_error = signal(None::<Message>);
    let owner = Owner::current();
    let accounts = computed(move || store.accounts());
    let page = resource(
        move || Some((submitted.get(), offset.get(), store.contacts_revision())),
        move |(search, offset, _), _| async move {
            let page = store
                .contact_page(ContactPageRequest {
                    search: search.clone(),
                    sort: ContactSort::Name,
                    offset,
                    limit: PICKER_PAGE_SIZE,
                    ..ContactPageRequest::default()
                })
                .await?;
            Ok::<_, Message>((search, page))
        },
    );
    // Arriving mail reads the page again and counts its people's messages,
    // which no row shows: unchanged rows keep their place and focus.
    let failed = computed(move || page.with_error(|error| error.is_some()));
    let items = computed(move || {
        page.with(|page| {
            page.map(|(_, page)| {
                page.items
                    .iter()
                    .map(|item| ContactSummary {
                        uses: 0,
                        last_used: None,
                        ..item.clone()
                    })
                    .collect::<Vec<_>>()
            })
        })
    });
    let submit = move || {
        batch(|| {
            choice.update(PickerChoice::cancel);
            offset.set(0);
            submitted.set(draft.with_untracked(|term| term.trim().to_owned()));
            selection_error.set(None);
        })
    };
    let close = move || {
        choice.update(PickerChoice::cancel);
        choosing.set(false);
    };
    let card_list = dynamic(move || {
        if failed.get() {
            return ui::retry_state("contacts.load_failed", move || page.refetch()).into_element();
        }
        let rows = items.with(|items| {
            let items = items.as_ref()?;
            let rows = view()
                .gap_1()
                .child(
                    items
                        .is_empty()
                        .then(|| ui::note(tr("contacts.person.no_existing"))),
                )
                .children(items.iter().map(|item| {
                    let id = item.id;
                    let existing = has_address(&item.emails, address.as_str());
                    let address = address.clone();
                    let primary = item
                        .emails
                        .first()
                        .map_or("", |email| email.address.as_str());
                    let title = card_title(&item.name, primary, &item.organization);
                    let detail = if item.name.trim().is_empty() {
                        item.organization.as_str()
                    } else {
                        primary
                    };
                    let source = accounts.with(|accounts| {
                        source_label(accounts, item.source.as_ref(), item.collected)
                    });
                    styled::person_picker_row(
                        title.clone(),
                        view()
                            .child(styled::person_match(
                                title,
                                display_header(detail).into(),
                                source,
                            ))
                            .child(
                                existing.then(|| ui::caption(tr("contacts.person.already_added"))),
                            ),
                    )
                    .disabled(move || existing || choice.with(|pick| pick.contact == Some(id)))
                    .on_press(move || {
                        let request = choice.get_untracked().choose(id);
                        choice.set(request);
                        selection_error.set(None);
                        let address = address.clone();
                        owner.run(|| {
                            spawn(async move {
                                let result = store.contact(id).await;
                                if !choice.get_untracked().accepts(request) {
                                    return;
                                }
                                let next = result.and_then(|card| {
                                    add_email_request(card, address.as_str())
                                        .ok_or(Message::Label("contacts.person.already_added"))
                                });
                                match next {
                                    Ok(request) => batch(|| {
                                        edit.set(Some(request));
                                        close();
                                    }),
                                    Err(error) => batch(|| {
                                        selection_error.set(Some(error));
                                        choice.update(PickerChoice::cancel);
                                    }),
                                }
                            })
                        });
                    })
                }));
            Some(rows)
        });
        let Some(rows) = rows else {
            return ui::loading_state("contacts.loading").into_element();
        };
        scroll()
            .flex_grow(1.0)
            .min_h(px(0.0))
            .child(rows)
            .into_element()
    });
    let title = tr("contacts.person.choose_title");
    let body = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .style_when(
            || !ui::is_compact(),
            |s| s.max_h(move || px((window().height.0 - 48.0).min(560.0))),
        )
        .child(ui::dialog_header(title, close))
        .child(
            ui::dialog_body()
                .min_h(px(0.0))
                .flex_grow(1.0)
                .gap_3()
                .child(ui::search_field(
                    "contacts.search",
                    draft,
                    move || !draft.with(String::is_empty) || !submitted.with(String::is_empty),
                    submit,
                    move || {
                        draft.set(String::new());
                        submit();
                    },
                ))
                .child(card_list)
                .child(when(
                    move || selection_error.with(Option::is_some),
                    move || {
                        ui::inline_error(move || {
                            selection_error
                                .with(|error| error.as_ref().map(Message::text).unwrap_or_default())
                        })
                    },
                )),
        )
        .child(ui::dialog_footer(
            view()
                .flex_row()
                .justify_end()
                .gap_2()
                .child(
                    ui::sized_button(
                        Variant::Ghost,
                        ButtonSize::Sm,
                        tr("contacts.person.previous"),
                    )
                    .disabled(move || pending() || offset.get() == 0)
                    .on_press(move || {
                        offset.update(|old| *old = old.saturating_sub(PICKER_PAGE_SIZE))
                    }),
                )
                .child(
                    ui::sized_button(Variant::Outline, ButtonSize::Sm, tr("contacts.person.next"))
                        .disabled(move || {
                            pending()
                                || failed.get()
                                || page.with(|result| {
                                    result.is_none_or(|(search, page)| {
                                        submitted.with(|submitted| submitted != search)
                                            || offset.get().saturating_add(PICKER_PAGE_SIZE)
                                                >= page.total
                                    })
                                })
                        })
                        .on_press(move || {
                            offset.update(|old| *old = old.saturating_add(PICKER_PAGE_SIZE))
                        }),
                ),
        ));
    ui::modal(
        title,
        ui::DIALOG_WIDTH,
        ModalPlacement::Adaptive,
        close,
        body,
    )
}

fn source_label(
    accounts: &[Account],
    source: Option<&ContactSource>,
    collected: bool,
) -> impl Fn() -> SharedString + use<> {
    let remote = source.map(|source| {
        let account = accounts.iter().find(|account| account.id == source.account);
        let book = display_header(&source.addressbook);
        match (book.is_empty(), account) {
            (true, Some(account)) => SharedString::from(account.address.as_str().to_owned()),
            (false, Some(account)) => SharedString::from(format!("{book} · {}", account.address)),
            _ => SharedString::from(book),
        }
    });
    move || match &remote {
        Some(book) if !book.is_empty() => book.clone(),
        Some(_) => nsh_core::t!("contacts.person.synced").into(),
        None if collected => nsh_core::t!("contacts.person.collected").into(),
        None => nsh_core::t!("contacts.person.local").into(),
    }
}

fn card_title(name: &str, address: &str, organization: &str) -> SharedString {
    [name, address, organization]
        .into_iter()
        .map(display_header)
        .find(|name| !name.is_empty())
        .unwrap_or_else(|| nsh_core::t!("contacts.person.unnamed"))
        .into()
}

fn edit_request(card: Contact) -> EditContact {
    EditContact {
        fields: card.fields.clone(),
        account: card.source.as_ref().map(|source| source.account),
        existing: Some(card),
        ..EditContact::default()
    }
}

fn new_email(address: &str) -> ContactEmail {
    ContactEmail {
        address: address.to_owned(),
        label: None,
    }
}

fn has_address(emails: &[ContactEmail], address: &str) -> bool {
    emails
        .iter()
        .any(|email| email.address.trim().eq_ignore_ascii_case(address))
}

fn add_email_request(card: Contact, address: &str) -> Option<EditContact> {
    if has_address(&card.fields.emails, address) {
        return None;
    }
    let mut request = edit_request(card);
    request.fields.emails.push(new_email(address));
    Some(request)
}

pub(super) fn display_header(value: &str) -> String {
    let value = clean_invisible_text(value.trim());
    if value.chars().any(separates_header) {
        value
            .chars()
            .map(|ch| if separates_header(ch) { ' ' } else { ch })
            .collect()
    } else {
        value
    }
}

pub(super) fn card_address(person: &Correspondent) -> Option<&str> {
    let address = person.address.trim();
    (address.contains('@') && !address.chars().any(separates_header)).then_some(address)
}

fn separates_header(ch: char) -> bool {
    ch.is_control() || matches!(ch, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

pub(super) fn display_mailbox_address(address: &str) -> String {
    address
        .trim()
        .chars()
        .map(|ch| if separates_header(ch) { '\u{fffd}' } else { ch })
        .collect()
}

pub(super) fn mailbox_label(person: &Correspondent) -> SharedString {
    let name = person
        .name
        .as_deref()
        .map_or_else(String::new, display_header);
    let address = display_mailbox_address(&person.address);
    if name.is_empty() || name.eq_ignore_ascii_case(&address) {
        address.into()
    } else if address.is_empty() {
        name.into()
    } else {
        format!("{name} <{address}>").into()
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::RefCell,
        future::ready,
        rc::Rc,
        sync::atomic::{AtomicU32, Ordering},
        time::{Duration, SystemTime},
    };

    use async_channel::{Receiver, Sender};
    use fluxmail_proto::{
        AccountId, Command, ContactPage, Event, Failure, FailureKind, Query, Response,
    };
    use nsh_engine::{Clock, EngineConfig, Root};
    use nsh_testing::Headless;

    use super::*;
    use crate::{
        backend::{Backend, BoxFuture, SharedBackend},
        nav::Nav,
        store::{Load, Preferences},
    };

    static PAGES: AtomicU32 = AtomicU32::new(0);

    /// An address book of one person, written to between any two answers.
    struct OnePerson {
        sender: Sender<Event>,
        events: Receiver<Event>,
    }

    impl Backend for OnePerson {
        fn request(&self, query: Query) -> BoxFuture<Result<Response, Failure>> {
            Box::pin(ready(match query {
                Query::ContactPage { .. } => {
                    let uses = PAGES.fetch_add(1, Ordering::SeqCst);
                    Ok(Response::ContactPage(ContactPage {
                        items: vec![ContactSummary {
                            id: ContactId::new(1),
                            uid: "ada".to_owned(),
                            name: "Ada".to_owned(),
                            organization: String::new(),
                            department: String::new(),
                            title: String::new(),
                            book: Some("local".to_owned()),
                            emails: vec![new_email("ada@example.org")],
                            collected: false,
                            uses,
                            last_used: Some(i64::from(uses)),
                            source: None,
                        }],
                        total: 1,
                        initials: Vec::new(),
                        duplicate_addresses: Vec::new(),
                    }))
                }
                Query::Accounts => Ok(Response::Accounts(Vec::new())),
                Query::Outbox => Ok(Response::Outbox(Vec::new())),
                Query::Mailboxes => Ok(Response::Mailboxes(Vec::new())),
                Query::SyncStates => Ok(Response::SyncStates(Vec::new())),
                Query::SenderLogos => Ok(Response::SenderLogos(Vec::new())),
                Query::SiteIcons => Ok(Response::SiteIcons(Vec::new())),
                Query::Tags => Ok(Response::Tags(Vec::new())),
                Query::SavedSearches => Ok(Response::SavedSearches(Vec::new())),
                Query::ReplyReminders => Ok(Response::ReplyReminders(Vec::new())),
                Query::PendingOperations => Ok(Response::PendingOperations(Vec::new())),
                Query::SenderPolicies => Ok(Response::SenderPolicies(Default::default())),
                Query::ScreenedSenders => Ok(Response::ScreenedSenders(Vec::new())),
                _ => Err(Failure::new(FailureKind::Unavailable, "not scripted")),
            }))
        }

        fn send(&self, _: Command) -> BoxFuture<Result<(), Failure>> {
            Box::pin(ready(Ok(())))
        }

        fn subscribe(&self) -> Receiver<Event> {
            self.events.clone()
        }
    }

    thread_local! {
        /// The store opens its backend through a plain function.
        static BOOK: RefCell<Option<Rc<OnePerson>>> = const { RefCell::new(None) };
    }

    #[component]
    fn Picker() -> impl IntoElement {
        let (sender, events) = async_channel::unbounded();
        let book = Rc::new(OnePerson { sender, events });
        BOOK.set(Some(Rc::clone(&book)));
        let store = Store::start(|| {
            let book = BOOK.with_borrow(Clone::clone).unwrap();
            Box::pin(ready(Ok(book as SharedBackend)))
        });
        let prefs = Preferences::load();
        provide_context(store);
        provide_context(prefs);
        provide_context(Nav::new());
        provide_context(crate::extensions::Extensions::new());
        ui::appearance::apply(prefs);
        on_host_event("mail arrives", move |_| {
            book.sender.try_send(Event::ContactsChanged).unwrap();
        });
        // As in the app, where only a loaded store shows a person's card.
        when(
            move || store.load() == Load::Ready,
            move || {
                existing_contact_picker(
                    store,
                    "new@example.org".into(),
                    signal(true),
                    signal(None::<EditContact>),
                )
            },
        )
    }

    #[test]
    fn arriving_mail_leaves_the_pickers_rows_in_place() {
        let config = EngineConfig {
            clock: Clock::manual(SystemTime::UNIX_EPOCH),
            ..EngineConfig::new(Root::of::<Picker>().translations(crate::i18n::translations()))
        };
        let mut app = Headless::start(config).unwrap();
        app.wait_for("role:button[Ada]").unwrap();
        let row = app.screen().id("role:button[Ada]").unwrap();
        let before = PAGES.load(Ordering::SeqCst);
        app.send_host_event("mail arrives", nsh_core::JsonValue::Null)
            .unwrap();
        app.wait_until("the page read again", Duration::from_secs(5), |_| {
            PAGES.load(Ordering::SeqCst) > before
        })
        .unwrap();
        app.run_for(Duration::from_millis(100)).unwrap();
        // A row made again would have lost its focus and a press on it.
        assert_eq!(app.screen().id("role:button[Ada]").unwrap(), row);
    }

    #[test]
    fn dismissing_or_reselecting_discards_late_picker_results() {
        let ada = ContactId::new(1);
        let bob = ContactId::new(2);
        let first = PickerChoice::default().choose(ada);
        let second = first.choose(bob);
        assert!(!second.accepts(first));
        assert!(second.accepts(second));
        let mut current = second.choose(ada);
        assert!(!current.accepts(first));
        assert!(!current.accepts(second));
        let before_close = current;
        current.cancel();
        assert!(!current.accepts(before_close));
        assert!(!current.choose(ada).accepts(before_close));
    }

    #[test]
    fn an_address_like_sender_name_does_not_replace_the_message_mailbox() {
        let person = Correspondent {
            name: Some("payroll@example.org".into()),
            address: " pay+run@Outside.test ".into(),
        };
        assert_eq!(card_address(&person), Some("pay+run@Outside.test"));
        assert_eq!(
            mailbox_label(&person).as_str(),
            "payroll@example.org <pay+run@Outside.test>"
        );
    }

    #[test]
    fn injected_header_breaks_neither_create_a_trigger_nor_render_as_a_second_line() {
        let person = Correspondent {
            name: None,
            address: "actual@example.org\r\nCc: another@example.org".into(),
        };
        assert_eq!(card_address(&person), None);
        assert_eq!(
            mailbox_label(&person).as_str(),
            "actual@example.org��Cc: another@example.org",
        );
    }

    #[test]
    fn a_quoted_mailbox_keeps_its_exact_address_for_the_card() {
        let address = "\"Duty, Help\"@Example.net";
        let person = Correspondent {
            name: None,
            address: address.into(),
        };
        assert_eq!(card_address(&person), Some(address));
        assert_eq!(mailbox_label(&person).as_str(), address);
        assert!(recipient_address(address).is_none());
    }

    #[test]
    fn adding_an_address_preserves_the_card_and_rejects_existing_aliases() {
        let account = AccountId::new(2);
        let card = Contact {
            id: ContactId::new(1),
            uid: "stable-uid".to_owned(),
            collected: false,
            uses: 0,
            last_used: None,
            source: Some(ContactSource {
                account,
                addressbook: "My contacts".into(),
            }),
            fields: ContactFields {
                emails: vec![new_email("name@example.org")],
                notes: "Keep this note".into(),
                ..ContactFields::default()
            },
        };
        assert!(add_email_request(card.clone(), "NAME@example.ORG").is_none());
        let edit = add_email_request(card.clone(), "name+work@EXAMPLE.NET").unwrap();
        assert_eq!(edit.existing, Some(card.clone()));
        assert_eq!(edit.account, Some(account));
        assert_eq!(
            edit.fields,
            ContactFields {
                emails: vec![
                    new_email("name@example.org"),
                    new_email("name+work@EXAMPLE.NET")
                ],
                ..card.fields
            }
        );
    }
}
