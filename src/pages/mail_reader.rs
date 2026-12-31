//! The selected message, its body request and the actions that act on it.

mod abuse;
mod actions;
mod notices;
mod outcome;
mod print;
mod protection;
mod receipt;
mod stack;
mod trust;

use std::{
    collections::HashSet,
    rc::Rc,
    sync::{Arc, Mutex},
};

use fluxmail_proto::{
    AbuseKind, AccountId, Attachment, Correspondent, FlagChange, JunkState, Mailbox, MailboxId,
    MailboxRole, MessageBody, MessageId, MessageSummary, PartId, TranslationProvider,
    TranslationRequest, attachment_kind,
};
use nsh_core::{
    TouchEvent, TouchPhase,
    element::{blocking, dark, desktop::perform_menu_role, open_url, set_clipboard_text},
    prelude::*,
    web_resource::{WebResource, WebResourceRequest},
};

use super::{
    mail_list::{ensure_mail_workspace, reader_handle, split_options},
    message_actions,
    people::{
        card_address, display_header, display_mailbox_address, mailbox_label, person_card,
        person_card_with_trigger,
    },
};
use crate::{
    attachment_actions::AttachmentActions,
    attachment_security::inspect_attachment_metadata,
    commands::{MailTargets, MessageAction, MessageTarget, TriageAction, TriageTarget},
    extensions::{
        BUILTIN_GOOGLE_FREE_PROVIDER, MessageContext, SlotId, SurfaceId, TranslationPayload,
        ensure_extensions,
    },
    i18n::tr,
    mail_colors::{Look, pixels_message},
    mail_html_translate::{HtmlTranslationPlan, needs_translation},
    mail_security::{
        BridgeMessage, LinkDecision, LinkWarning, PreparedHtml, ZoomStep, build_safe_html_document,
        clean_invisible_text, decode_cid_request_part, format_file_size, inspect_blocked_content,
        inspect_link, is_dangerous_attachment, parse_bridge_message, sanitize_filename,
        truncate_source_preview, visible_attachments,
    },
    nav::{ComposeRequest, Nav, Tab, ensure_nav},
    store::{
        MailShade, Message, MoveKind, MoveReceipt, Moved, Store,
        folders::{ArchiveTarget, archive_target},
        use_preferences, use_store,
    },
    ui::{
        self, CopyDone, CopyState, Icon, PaneSurface,
        reader::{self as styled, AttachmentCardData},
    },
};

/// Standalone hot-swappable message reader column surface.
pub(crate) fn mail_reader_surface() -> AnyElement {
    let store = use_store();
    let nav = ensure_nav();
    let ws = ensure_mail_workspace();
    ensure_extensions()
        .render_surface(SurfaceId::MAIL_READER, move || {
            reader(store, nav, ws.selected, ws.auto_selected)
        })
        .into_element()
}

fn reader(
    store: Store,
    nav: Nav,
    selected: Memo<Option<Rc<MessageSummary>>>,
    auto_selected: Signal<bool>,
) -> AnyElement {
    // Flag updates and list refreshes can replace the summary for the same ID.
    // Only a different ID may dispose the body request and reset its scroll.
    let id = computed(move || selected.with(|message| message.as_ref().map(|message| message.id)));
    let cid_route = CidRoute::default();
    ui::pane(PaneSurface::Reader, tr("mail.message"))
        .untitled()
        .back("nav.back", move || nav.show_message_list())
        .content(dynamic(move || match id.get() {
            Some(id) => untracked(|| {
                selected_message(
                    store,
                    nav,
                    selected,
                    auto_selected,
                    id,
                    cid_route.clone(),
                    super::mail_list::mail_shown(nav),
                    super::mail_list::reader_in_front(nav),
                    move || nav.show_message_list(),
                )
            }),
            None => ui::pane_placeholder(
                Icon::MailOpen,
                tr("mail.no_selection"),
                tr("mail.no_selection_hint"),
            )
            .into_element(),
        }))
}

/// The bar over a message in the phone's shell: the way back (`on_back`),
/// and the message's `commands`.
pub(super) fn phone_back_bar(
    on_back: impl Fn() + 'static,
    commands: impl IntoElement,
) -> impl IntoElement {
    ui::phone::top_bar(
        ui::phone::bar_button(|| (Icon::Back, None), tr("nav.back")).on_press(on_back),
        view(),
        commands,
    )
}

/// A reader opened by stable ID, independent of the mailbox's split selection.
pub(super) fn standalone_message_reader(
    store: Store,
    nav: Nav,
    selected: Memo<Option<Rc<MessageSummary>>>,
    id: MessageId,
    shown: impl Fn() -> bool + Copy + 'static,
    in_front: impl Fn() -> bool + Copy + 'static,
    on_departure: impl Fn() + Copy + 'static,
) -> AnyElement {
    let auto_selected = signal(false);
    ensure_extensions()
        .render_surface(SurfaceId::MAIL_READER, move || {
            selected_message(
                store,
                nav,
                selected,
                auto_selected,
                id,
                CidRoute::default(),
                shown,
                in_front,
                on_departure,
            )
        })
        .into_element()
}

/// Where a reader's web view sends its `cid:` requests. A web view keeps the
/// URL scheme handler it was made with, and the pane's next message reuses
/// that web view: the route leads it to the current message's parts.
#[derive(Clone, Default)]
struct CidRoute(Arc<Mutex<Option<async_channel::Sender<WebResourceRequest>>>>);

impl CidRoute {
    fn connect(&self, tx: async_channel::Sender<WebResourceRequest>) {
        if let Ok(mut slot) = self.0.lock() {
            *slot = Some(tx);
        }
    }

    fn send(&self, request: WebResourceRequest) {
        let Ok(slot) = self.0.lock() else {
            request.fail();
            return;
        };
        let Some(tx) = slot.as_ref() else {
            request.fail();
            return;
        };
        if let Err(err) = tx.try_send(request) {
            err.into_inner().fail();
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "the reader's hosts each decide its selection, front state and departure"
)]
fn selected_message(
    store: Store,
    nav: Nav,
    selected: Memo<Option<Rc<MessageSummary>>>,
    auto_selected: Signal<bool>,
    id: MessageId,
    cid_route: CidRoute,
    shown: impl Fn() -> bool + Copy + 'static,
    in_front: impl Fn() -> bool + Copy + 'static,
    on_departure: impl Fn() + Copy + 'static,
) -> AnyElement {
    let body = BodyHandle::new(store, id);
    let viewing_source = signal(false);
    let web_unavailable = signal(false);
    let web_height = signal(store.cached_body_height(id).unwrap_or(260.0_f32));
    let zoom = styled::BodyZoom::new();
    let once_remote_html = signal(None::<String>);
    let loading_remote = signal(false);
    let hovered_link = signal(None::<SharedString>);
    let pending_link = signal(None::<(SharedString, Vec<LinkWarning>)>);
    let actions = AttachmentActions::for_reader(store, id);
    let inspecting_blocked = signal(false);
    let prefs = use_preferences();
    let message_owner = Owner::current();
    let extensions = ensure_extensions();
    let translated = signal(None::<Rc<TranslatedMessage>>);
    let show_translated = signal(false);
    let translating = signal(false);
    let translation_seq = signal(0u64);
    let can_translate = computed(move || {
        !body.loading()
            && body.with(|b| {
                b.is_some_and(|b| b.id == id && (b.text.is_some() || b.safe_html.is_some()))
            })
    });
    let subject_shown = move || {
        body.with(|body| {
            selected.with(|message| {
                message
                    .as_ref()
                    .map(|message| shown_subject(message, body).to_owned())
            })
        })
        .unwrap_or_default()
    };
    let needs_translate = computed(move || {
        if !prefs.show_translation_button() || !can_translate.get() {
            return false;
        }
        let target_code = prefs.translation().target.resolved_code();
        let body_text = body.with(|b| b.and_then(extract_translatable_text));
        let Some(body_text) = body_text else {
            return false;
        };
        let subject = subject_shown();
        if subject.trim().is_empty() {
            needs_translation(&body_text, &target_code)
        } else {
            let sample = format!("{subject}\n{body_text}");
            needs_translation(&sample, &target_code)
        }
    });
    let is_phishing = computed(move || {
        selected.with(|message| message.as_ref().is_some_and(|message| message.phishing()))
    });
    let sender_address = computed(move || {
        body.with(|body| {
            let protected_from = body
                .and_then(|b| b.protected_headers.as_deref())
                .and_then(|h| h.from.as_ref())
                .map(|c| c.address.clone());
            protected_from.or_else(|| {
                selected.with(|message| {
                    message
                        .as_ref()
                        .and_then(|m| m.from.as_ref())
                        .map(|c| c.address.clone())
                })
            })
        })
    });
    let location = computed(move || {
        selected.with(|message| {
            message
                .as_ref()
                .map(|message| (message.account, message.mailbox))
        })
    });
    let folders = computed(move || {
        location
            .get()
            .map_or_else(FolderActions::default, |(account, source)| {
                FolderActions::new(
                    store.mailboxes(),
                    account,
                    source,
                    store.mail_configured(account),
                    prefs.archive_folder(account),
                )
            })
    });
    let role = move || folders.with(|folders| folders.source_role);
    let received = move || !matches!(role(), Some(MailboxRole::Sent | MailboxRole::Drafts));
    let is_draft = computed(move || role() == Some(MailboxRole::Drafts));
    let edit_draft = move || super::edit_draft(store, nav, id);
    let reporting = signal(false);
    let trust = trust::Trust::new(
        store,
        id,
        body,
        sender_address,
        move || location.get().map(|(account, _)| account),
        received,
        reporting,
    );
    // Why every link of the message asks first, if it does.
    let link_risk = computed(move || {
        if is_phishing.get() {
            Some(LinkWarning::PhishingMessage)
        } else if trust.suspicious() {
            Some(LinkWarning::SuspiciousSender)
        } else {
            trust.checking().then_some(LinkWarning::UncheckedSender)
        }
    });
    let suspicious = computed(move || {
        link_risk
            .get()
            .is_some_and(|risk| risk != LinkWarning::UncheckedSender)
    });
    // The verdict may arrive while the question about a link is open.
    let asked_link = computed(move || {
        let (url, mut warnings) = pending_link.get()?;
        if let Some(risk) = link_risk.get() {
            for warning in &mut warnings {
                if *warning == LinkWarning::UncheckedSender {
                    *warning = risk;
                }
            }
        }
        Some((url, warnings))
    });
    // The address a message names for complaints may be its forger's.
    let doubtful_contact = computed(move || is_phishing.get() || !trust.cleared());
    // A sender's standing permission holds only for mail that is theirs. The
    // body may be older than the mark that it is junk or phishing.
    let is_junk = computed(move || {
        role() == Some(MailboxRole::Junk)
            || selected.with(|message| {
                message
                    .as_ref()
                    .is_some_and(|message| message.junk_state() == JunkState::Junk)
            })
    });
    let remote_allowed =
        computed(move || body.with(|body| body.is_some_and(|body| body.remote_allowed)));
    let permitted = move || remote_allowed.get() && !is_phishing.get() && !is_junk.get();
    let shows_remote = computed(move || {
        once_remote_html.with(Option::is_some) || (permitted() && trust.honors_permission())
    });
    let awaits_sender = computed(move || !shows_remote.get() && permitted() && trust.checking());
    let prepared_html = computed(move || {
        body.with(|body| {
            let data = body?;
            once_remote_html.with(|once| {
                let html = once.as_deref().or(data.safe_html.as_deref())?;
                // Permissions can change while the translator is running.
                // Rehydrate only the prose, never a stale set of image URLs.
                let rendered = if show_translated.get() {
                    translated.with(|item| {
                        let segments = item.as_ref()?.html_segments.as_ref()?;
                        Some(HtmlTranslationPlan::parse(html).apply(segments))
                    })
                } else {
                    None
                };
                let mut prepared = build_safe_html_document(
                    rendered.as_deref().unwrap_or(html),
                    &data.attachments,
                    shows_remote.get(),
                    once.is_some(),
                );
                // A reused web view loads only a changed source: two
                // messages with the same HTML must still differ.
                prepared
                    .document
                    .push_str(&format!("\n<!-- {} -->", id.get()));
                Some(Rc::new(prepared))
            })
        })
    });
    // Use one delay across fetching and first layout, including cache hits.
    // Readiness controls only the indicator, never the WebView's visibility.
    let web_ready = signal(false);
    let body_loading = computed(move || {
        body.loading()
            || (!web_unavailable.get()
                && !web_ready.get()
                && body.with_error(|error| error.is_none())
                && prepared_html.with(Option::is_some))
    });
    // The single source of truth for whether the HTML, not a fallback, shows.
    let shows_html = computed(move || {
        !body.loading()
            && body.with_error(|error| error.is_none())
            && !web_unavailable.get()
            && body.with(|body| body.is_some_and(|body| body.safe_html.is_some()))
            && prepared_html.with(Option::is_some)
            && !(show_translated.get()
                && translated.with(|t| t.as_ref().is_some_and(|t| t.plain.is_some())))
    });
    let show_loading = signal(false);
    let loading_seq = signal(0u64);
    effect(move || {
        let seq = loading_seq.get_untracked().wrapping_add(1);
        loading_seq.set(seq);
        if !body_loading.get() {
            show_loading.set(false);
            return;
        }
        spawn(async move {
            timer(std::time::Duration::from_millis(150)).await;
            if loading_seq.get_untracked() == seq && body_loading.get_untracked() {
                show_loading.set(true);
            }
        });
    });
    let (cid_tx, cid_rx) = async_channel::unbounded::<WebResourceRequest>();
    cid_route.connect(cid_tx);
    // The shade picked for this message, until another opens.
    let picked_shade = signal(None::<MailShade>);
    let kept_shade = computed(move || {
        sender_address.with(|address| {
            address
                .as_deref()
                .and_then(|address| prefs.sender_shade(address))
        })
    });
    let look = styled::mail_look(move || {
        picked_shade
            .get()
            .or_else(|| kept_shade.get())
            .or_else(|| (!prefs.adapts_mail()).then_some(MailShade::Light))
    });
    let page_light = signal(false);
    let light_paper = computed(move || dark() && page_light.get());
    let shown_shade = move || {
        if light_paper.get() {
            MailShade::Light
        } else {
            MailShade::Dark
        }
    };
    spawn(async move {
        while let Ok(request) = cid_rx.recv().await {
            if request.is_cancelled() {
                continue;
            }
            let Some(part_key) = decode_cid_request_part(request.url()) else {
                request.fail();
                continue;
            };
            let mime = untracked(|| {
                body.with(|body| {
                    body.and_then(|body| {
                        body.attachments
                            .iter()
                            .find(|att| att.part.0 == part_key)
                            .map(|att| att.mime_type.clone())
                    })
                })
            })
            .unwrap_or_else(|| "application/octet-stream".to_owned());
            let bytes = actions.fetch(id, PartId(part_key)).await;
            if request.is_cancelled() {
                continue;
            }
            match bytes {
                Ok(bytes) => {
                    if untracked(dark) {
                        let (url, image) = (request.url().to_owned(), Arc::clone(&bytes));
                        let pixels = blocking(move || pixels_message(&url, &image)).await;
                        if let Ok(Some(pixels)) = pixels {
                            zoom.tell_page(pixels);
                        }
                    }
                    request.respond(WebResource::new(mime, Arc::unwrap_or_clone(bytes)));
                }
                Err(_) => request.fail(),
            }
        }
    });
    // Once the body is here its source is too: learn the sender's logo from
    // it without a second download.
    let logo_checked = stored(false);
    effect(move || {
        if !body.loading()
            && body.with(|b| b.is_some_and(|b| b.id == id))
            && !logo_checked.with(|checked| std::mem::replace(checked, true))
        {
            store.check_sender_logo(id);
        }
    });
    let envelope = computed(move || {
        let translated_subject = if show_translated.get() {
            translated.with(|t| t.as_ref().and_then(|t| t.subject.clone()))
        } else {
            None
        };
        body.with(|body| {
            selected.with(|message| {
                message.as_ref().map(|message| {
                    let mut env = Envelope::new(message, body);
                    if let Some(subject) = translated_subject {
                        env.subject = Some(subject);
                    }
                    env
                })
            })
        })
    });
    let seen = computed(move || {
        selected.with(|message| message.as_ref().is_some_and(|message| message.flags.seen))
    });
    let starred = computed(move || {
        selected.with(|message| {
            message
                .as_ref()
                .is_some_and(|message| message.flags.flagged)
        })
    });
    let printing = print::Printing {
        store,
        id,
        body,
        envelope,
        prepared_html,
        shows_html,
        shows_remote,
        translated,
        show_translated,
        actions,
        working: signal(false),
    };
    let moving = signal(false);
    let choosing_archive = signal(None);
    let creating_archive = signal(false);
    let pending = signal(None::<Action>);
    // The message is on its way out: neither a flag that changes nor a
    // question still open says so.
    let leaving = signal(false);

    // Wait for the picker to close before dispatch. Once started,
    // the operation reports its failure even if this message is left.
    effect(move || {
        let Some(action) = pending.get() else {
            return;
        };
        if !folders.with_untracked(|folders| action.available(folders)) {
            store.report("notifications.message_action", Message::MailOperation);
            pending.set(None);
            return;
        }
        // Capture before sending: the engine can publish a new summary and
        // dispose this reader before the command's future completes.
        let receipt = selected.with_untracked(|message| {
            message.as_deref().and_then(|message| {
                folders.with_untracked(|folders| action.receipt(message, folders))
            })
        });
        let owner = Owner::current();
        store.run_operation(async move {
            match apply(store, id, folders, action, owner, leaving).await {
                Ok(departed) => {
                    if let Some(receipt) = receipt {
                        store.notifications().moved(receipt);
                    } else if departed && action == Action::Delete {
                        store.notifications().forget_move(id);
                    }
                    if departed && owner.is_live() {
                        on_departure();
                    }
                }
                Err(error) => store.report("notifications.message_action", error),
            }
            batch(|| {
                leaving.try_set(false);
                pending.try_set(None);
            });
        });
    });
    let busy = move || creating_archive.get() || pending.with(Option::is_some);
    let flag_disabled = move || busy() || !folders.with(|folders| folders.flags);
    let start = move |action| {
        if pending.with_untracked(Option::is_none) {
            pending.set(Some(action));
        }
    };
    let trigger_translate = move |target_code: String| {
        let provider_id = prefs.translation().provider;
        let subject = untracked(subject_shown);
        let plan = untracked(|| {
            if web_unavailable.get() {
                return None;
            }
            once_remote_html.with(|once| {
                body.with(|data| {
                    let html = once.as_deref().or_else(|| data?.safe_html.as_deref())?;
                    Some(HtmlTranslationPlan::parse(html))
                })
            })
        });
        let has_subject = !subject.trim().is_empty();
        let is_html = plan.is_some();
        let mut texts = if let Some(plan) = plan {
            plan.into_segments()
        } else {
            untracked(|| body.with(|b| b.and_then(extract_translatable_text)))
                .filter(|text| !text.trim().is_empty())
                .into_iter()
                .collect()
        };
        if has_subject {
            texts.insert(0, subject);
        }
        if texts.is_empty() {
            store
                .notifications()
                .done(nsh_core::t!("mail.reader.nothing_to_translate"));
            return;
        }
        let dynamic_provider = untracked(|| extensions.translator(&provider_id));
        // The text goes to nobody the person did not choose.
        if dynamic_provider.is_none() && provider_id != BUILTIN_GOOGLE_FREE_PROVIDER {
            store.report(
                "notifications.translate",
                Message::Label("translation.provider.missing"),
            );
            return;
        }

        let seq = translation_seq.get_untracked().wrapping_add(1);
        translation_seq.set(seq);
        translating.set(true);
        // Spawn on the store's root owner so re-rendering the translation
        // notice (which disposes its dropdown menu's owner when `translating`
        // flips to `true`) does not cancel the in-flight translation task.
        store.run_operation(async move {
            let outcome = if let Some(ext) = dynamic_provider {
                let label = ext.label.resolve();
                ext.translate(TranslationPayload {
                    source: None,
                    target: target_code.clone(),
                    texts,
                })
                .await
                .map(|res| (label, res.detected_source, res.translations))
                .map_err(Message::Unavailable)
            } else {
                let request = TranslationRequest {
                    provider: TranslationProvider::GoogleFree,
                    source: None,
                    target: target_code.clone(),
                    texts,
                };
                store.translate(request).await.map(|res| {
                    (
                        SharedString::from(provider_label(res.provider)),
                        res.detected_source,
                        res.translations,
                    )
                })
            };

            match outcome {
                Ok((provider_name, detected_source, translations)) => {
                    if !message_owner.is_live() || translation_seq.get_untracked() != seq {
                        return;
                    }
                    let mut iter = translations.into_iter();
                    let translated_subject = if has_subject {
                        iter.next()
                            .filter(|s| !s.trim().is_empty())
                            .map(SharedString::from)
                    } else {
                        None
                    };
                    let (html_segments, plain) = if is_html {
                        (Some(iter.collect()), None)
                    } else {
                        (None, iter.next())
                    };
                    translated.try_set(Some(Rc::new(TranslatedMessage {
                        provider_label: provider_name,
                        detected_source,
                        target_code,
                        subject: translated_subject,
                        html_segments,
                        plain,
                    })));
                    show_translated.try_set(true);
                }
                Err(error) => {
                    if message_owner.is_live() && translation_seq.get_untracked() == seq {
                        store.report("notifications.translate", error);
                    }
                }
            }
            if message_owner.is_live() && translation_seq.get_untracked() == seq {
                translating.try_set(false);
            }
        });
    };
    let dismiss_translation = move || {
        translation_seq.update(|seq| *seq = seq.wrapping_add(1));
        translating.set(false);
        show_translated.set(false);
        translated.set(None);
    };
    // Opening an unread message explicitly reads it, as Mail does; auto-selected
    // first messages stay unread until the user actively selects them.
    let marked_read = stored(false);
    // Marking it read is what makes the engine answer a receipt request by
    // itself: the request shows only once that is done.
    let opened = signal(seen.get_untracked());
    effect(move || {
        if auto_selected.get()
            || marked_read.with(|done| *done)
            || seen.get_untracked()
            || !folders.with_untracked(|folders| folders.flags)
            || !shown()
        {
            return;
        }
        marked_read.replace(true);
        store.run_operation(async move {
            let read = FlagChange {
                seen: Some(true),
                ..FlagChange::default()
            };
            if let Err(error) = store.set_flags(id, read).await {
                store.report("notifications.message_action", error);
            }
            opened.try_set(true);
        });
    });
    let archive = move || folders.with(|f| f.archive);
    let deletion = move || folders.with(FolderActions::deletion);
    let quick_reply = computed(move || store.quick_reply(id));
    let answer = move |everyone: bool| {
        let draft = store.take_quick_reply(id);
        let text = (!draft.trim().is_empty()).then(|| SharedString::from(draft));
        nav.open_compose(if everyone {
            ComposeRequest::ReplyAll(id, text)
        } else {
            ComposeRequest::Reply(id, text)
        });
    };
    let open_reply = move || answer(false);
    let forward = move || nav.open_compose(ComposeRequest::Forward(id));
    let file_away = move || match untracked(archive) {
        ArchiveTarget::Move(to) => start(Action::Archive(to)),
        ArchiveTarget::Choose(account) => choosing_archive.set(Some(account)),
        _ => {}
    };
    let can_archive =
        move || matches!(archive(), ArchiveTarget::Move(_) | ArchiveTarget::Choose(_));
    let can_move = move || !busy() && folders.with(|folders| !folders.destinations.is_empty());
    let delete = move || {
        if let Some(action) = untracked(deletion) {
            start(action);
        }
    };
    let delete_label = move || {
        if folders.with(|f| f.source_role == Some(MailboxRole::Trash)) {
            "mail.reader.delete"
        } else {
            "mail.reader.trash"
        }
    };
    // The account's other addresses are looked up only for a message that
    // names someone besides its own address. Until they are here, only a
    // second recipient counts, so an alias does not flash the button.
    let account = computed(move || location.get().map(|(account, _)| account));
    let own_address = computed(move || {
        account
            .get()
            .map(|account| store.folder_account_address(account))
            .unwrap_or_default()
    });
    let names_others = computed(move || {
        selected.with(|message| {
            message.as_ref().is_some_and(|message| {
                own_address.with(|own| {
                    reaches_others(message, |address| own.eq_ignore_ascii_case(address))
                })
            })
        })
    });
    let aliases = resource(
        move || names_others.get().then(|| account.get()).flatten(),
        move |account, _| async move {
            store.identities().await.map(|identities| {
                identities
                    .into_iter()
                    .filter(|identity| identity.account == account)
                    .map(|identity| identity.address.as_str().to_owned())
                    .collect::<Vec<_>>()
            })
        },
    );
    let has_others = computed(move || {
        if !names_others.get() {
            return false;
        }
        let unknown = aliases.with_error(|error| error.is_some());
        selected.with(|message| {
            message.as_ref().is_some_and(|message| {
                aliases.with(|aliases| {
                    let Some(aliases) = aliases else {
                        return unknown || message.to.len() + message.cc.len() > 1;
                    };
                    own_address.with(|own| {
                        reaches_others(message, |address| {
                            own.eq_ignore_ascii_case(address)
                                || aliases
                                    .iter()
                                    .any(|alias| alias.eq_ignore_ascii_case(address))
                        })
                    })
                })
            })
        })
    });
    if let Some(targets) = use_context::<MailTargets>() {
        targets.add_reader(MessageTarget {
            in_front: Rc::new(in_front),
            label: Rc::new(move |action| match action {
                MessageAction::Reply => Some("mail.reader.reply"),
                MessageAction::ReplyAll => Some("mail.reader.reply_all"),
                MessageAction::Forward => Some("mail.reader.forward"),
                MessageAction::Print => printing.ready().then_some("mail.reader.print.action"),
                MessageAction::ZoomIn => {
                    (shows_html.get() && zoom.can(ZoomStep::In)).then_some("mail.reader.zoom_in")
                }
                MessageAction::ZoomOut => {
                    (shows_html.get() && zoom.can(ZoomStep::Out)).then_some("mail.reader.zoom_out")
                }
                MessageAction::ZoomFit => {
                    (shows_html.get() && zoom.can(ZoomStep::Fit)).then_some("mail.reader.zoom_fit")
                }
                MessageAction::Archive => {
                    (!busy() && can_archive()).then_some("mail.reader.archive")
                }
                MessageAction::Move => can_move().then_some("mail.reader.move"),
                MessageAction::Delete => (!busy() && deletion().is_some()).then(delete_label),
                MessageAction::ToggleRead => (!flag_disabled()).then(|| {
                    if seen.get() {
                        "mail.reader.mark_unread"
                    } else {
                        "mail.reader.mark_read"
                    }
                }),
                MessageAction::ToggleStar => (!flag_disabled()).then(|| {
                    if starred.get() {
                        "mail.reader.unstar"
                    } else {
                        "mail.reader.star"
                    }
                }),
            }),
            run: Rc::new(move |action| match action {
                MessageAction::Reply => answer(false),
                MessageAction::ReplyAll => answer(true),
                MessageAction::Forward => forward(),
                MessageAction::Print => printing.start(),
                MessageAction::ZoomIn => zoom.zoom(ZoomStep::In),
                MessageAction::ZoomOut => zoom.zoom(ZoomStep::Out),
                MessageAction::ZoomFit => zoom.zoom(ZoomStep::Fit),
                MessageAction::Archive => file_away(),
                MessageAction::Move => moving.set(true),
                MessageAction::Delete => delete(),
                MessageAction::ToggleRead => start(Action::Seen(!seen.get_untracked())),
                MessageAction::ToggleStar => start(Action::Star(!starred.get_untracked())),
            }),
            triage: TriageTarget {
                label: Rc::new(move |action| match action {
                    TriageAction::Junk if busy() => None,
                    TriageAction::Junk => folders.with(|folders| folders.junk_action).map(|junk| {
                        if junk {
                            "mail.reader.mark_junk"
                        } else {
                            "mail.reader.not_junk"
                        }
                    }),
                    action => selected.with(|message| {
                        let message = message.as_deref()?;
                        message_actions::triage_label(store, action, std::slice::from_ref(message))
                    }),
                }),
                run: Rc::new(move |action| match action {
                    TriageAction::Junk => {
                        if let Some(junk) = folders.with_untracked(|folders| folders.junk_action) {
                            start(Action::Junk(junk));
                        }
                    }
                    action => {
                        if let Some(message) = selected.get_untracked() {
                            message_actions::run_triage(
                                store,
                                action,
                                std::slice::from_ref(&*message),
                            );
                        }
                    }
                }),
            },
        });
    }
    let phone = ui::phone::in_phone_shell();
    let respond = styled::toolbar_group()
        .child(when(is_draft, move || {
            styled::toolbar_button(|| (Icon::Pencil, None), tr("mail.reader.edit_draft"))
                .on_press(edit_draft)
        }))
        .child(
            styled::keyed_toolbar_button(
                || (Icon::Reply, None),
                tr("mail.reader.reply"),
                MessageAction::Reply.shortcut(),
            )
            .on_press(open_reply),
        )
        .child(when(has_others, move || {
            styled::keyed_toolbar_button(
                || (Icon::ReplyAll, None),
                tr("mail.reader.reply_all"),
                MessageAction::ReplyAll.shortcut(),
            )
            .on_press(move || answer(true))
        }))
        .child(
            styled::keyed_toolbar_button(
                || (Icon::ForwardMail, None),
                tr("mail.reader.forward"),
                MessageAction::Forward.shortcut(),
            )
            .on_press(forward),
        );
    let file = styled::toolbar_group()
        .child(when(can_archive, move || {
            styled::keyed_toolbar_button(
                || (Icon::Archive, None),
                tr("mail.reader.archive"),
                MessageAction::Archive.shortcut(),
            )
            .disabled(busy)
            .on_press(file_away)
        }))
        .child(
            styled::toolbar_button(|| (Icon::MoveTo, None), tr("mail.reader.move"))
                .disabled(move || !can_move())
                .on_press(move || moving.set(true)),
        )
        .child(
            styled::delete_button(
                move || nsh_core::t!(delete_label()),
                MessageAction::Delete.shortcut(),
            )
            .disabled(move || busy() || deletion().is_none())
            .on_press(delete),
        );
    let mark = styled::toolbar_group()
        .child(
            styled::read_button(move || seen.get(), MessageAction::ToggleRead.shortcut())
                .disabled(flag_disabled)
                .on_press(move || start(Action::Seen(!seen.get_untracked()))),
        )
        .child(
            styled::star_button(move || starred.get(), MessageAction::ToggleStar.shortcut())
                .disabled(flag_disabled)
                .on_press(move || start(Action::Star(!starred.get_untracked()))),
        );
    let translate_now = move || trigger_translate(prefs.translation().target.resolved_code());
    let has_translation = move || translated.with(Option::is_some);
    let focus = stack::Focus::new();
    let (unsubscribe, unsubscribing, unsubscribe_dialog) =
        actions::unsubscribing(store, id, body, focus);
    let (protection, unlock_dialog) = protection::protection(store, nav, id, body, selected, focus);
    let verification = move || {
        if is_phishing.get() {
            return None;
        }
        body.with(|body| {
            body.filter(|body| body.id == id)
                .and_then(|body| body.verification_code.as_deref().cloned())
        })
    };
    let remote_content = notices::RemoteContent {
        store,
        owner: message_owner,
        id,
        body,
        prepared_html,
        sender_address,
        suspicious,
        can_allow_sender: computed(move || {
            !remote_allowed.get()
                && !suspicious.get()
                && !trust.failed()
                && !is_junk.get()
                && !body.with(|body| {
                    body.and_then(|body| body.security.as_ref())
                        .is_some_and(|security| security.encrypted)
                })
                && sender_address.with(Option::is_some)
        }),
        web_unavailable,
        shows_remote,
        awaits_sender,
        once_remote_html,
        loading: loading_remote,
        inspecting: inspecting_blocked,
    }
    .mark(focus);
    let notices = stack::stack(
        focus,
        vec![
            notices::phishing(is_phishing),
            protection,
            unsubscribing,
            actions::invitation(store, id, body, selected, focus),
            receipt::receipt_bar(store, id, body, selected, role, opened, focus),
            outcome::outcomes(store, id, body, selected, move || {
                role() == Some(MailboxRole::Sent)
            }),
            notices::translation(
                focus,
                translated,
                show_translated,
                translating,
                move || prefs.translation().target.resolved_code(),
                trigger_translate,
                dismiss_translation,
            ),
        ],
        verification,
    );
    let action_targets: message_actions::Targets = Rc::new(move || {
        selected.with(|message| message.iter().map(|message| (**message).clone()).collect())
    });
    let block = message_actions::block_item(store, &action_targets);
    let junk_action = move || folders.with(|f| f.junk_action);
    let can_report = move || !is_phishing.get() && folders.with(|f| f.phishing);
    // The system's own bar opens the menu from its button (`more_open`).
    let native = ui::phone::BarSlot::current();
    let more_open = signal(false);
    let trigger = if native.is_some() {
        view()
    } else if phone {
        ui::phone::bar_menu_trigger(tr("mail.reader.reading_options"))
    } else {
        styled::reading_options_trigger()
    };
    let menu = ui::trailing_menu(trigger);
    let menu = if native.is_some() {
        menu.open(move || Some(more_open.get())).on_open_change(
            move |event: &nsh_base::MenuEvent| {
                if let nsh_base::MenuEvent::OpenChange(open, _) = event {
                    more_open.set(*open);
                }
            },
        )
    } else {
        menu
    };
    let reading_options = split_options(menu, id)
        // A phone's bars hold the few commands of every day; the toolbar's
        // others are here.
        .child(phone.then(|| {
            when(has_others, move || {
                ui::menu_item(Some(Icon::ForwardMail), tr("mail.reader.forward"), forward)
            })
        }))
        .child(phone.then(|| {
            when(
                move || junk_action().is_some(),
                move || {
                    let junk = move || junk_action() == Some(true);
                    ui::menu_item(
                        Some(if untracked(junk) {
                            Icon::Junk
                        } else {
                            Icon::Inbox
                        }),
                        move || {
                            nsh_core::t!(if junk() {
                                "mail.reader.mark_junk"
                            } else {
                                "mail.reader.not_junk"
                            })
                        },
                        move || start(Action::Junk(untracked(junk))),
                    )
                    .disabled(busy)
                },
            )
        }))
        .child(phone.then(|| {
            when(can_report, move || {
                ui::menu_item(
                    Some(Icon::ShieldAlert),
                    tr("mail.reader.report_phishing"),
                    move || start(Action::ReportPhishing),
                )
                .disabled(busy)
            })
        }))
        .child(phone.then(|| {
            ui::menu_item(Some(Icon::Code), tr("mail.reader.view_source"), move || {
                viewing_source.set(true)
            })
        }))
        .child(phone.then(ui::menu_separator))
        .child(message_actions::menu(store, action_targets))
        .child(ui::menu_separator())
        .child(when(
            move || dark() && shows_html.get() && !light_paper.get(),
            move || {
                ui::menu_item(Some(Icon::Sun), tr("mail.reader.show_light"), move || {
                    picked_shade.set(Some(MailShade::Light));
                })
            },
        ))
        .child(when(
            move || shows_html.get() && light_paper.get(),
            move || {
                ui::menu_item(Some(Icon::Moon), tr("mail.reader.show_dark"), move || {
                    picked_shade.set(Some(MailShade::Dark));
                })
            },
        ))
        .child(when(
            move || {
                dark()
                    && shows_html.get()
                    && sender_address.with(Option::is_some)
                    && (picked_shade.with(Option::is_some) || kept_shade.with(Option::is_some))
            },
            move || {
                let kept = move || kept_shade.get() == Some(shown_shade());
                ui::toggle_menu_item(
                    move || {
                        nsh_core::t!(match shown_shade() {
                            MailShade::Light => "mail.reader.sender_light",
                            MailShade::Dark => "mail.reader.sender_dark",
                        })
                    },
                    kept,
                    move || {
                        untracked(|| {
                            let shade = (!kept()).then(shown_shade);
                            // Forgetting it changes later messages, not this.
                            picked_shade.set(Some(shown_shade()));
                            if let Some(address) = sender_address.get() {
                                prefs.set_sender_shade(&address, shade);
                            }
                        });
                    },
                )
            },
        ))
        .child(when(
            move || shows_html.get() && zoom.can(ZoomStep::Actual),
            move || {
                ui::menu_item(
                    Some(Icon::ZoomIn),
                    tr("mail.reader.zoom_actual"),
                    move || zoom.zoom(ZoomStep::Actual),
                )
            },
        ))
        .child(when(
            move || shows_html.get() && zoom.can(ZoomStep::Fit),
            move || {
                ui::menu_item(Some(Icon::ZoomOut), tr("mail.reader.zoom_fit"), move || {
                    zoom.zoom(ZoomStep::Fit)
                })
            },
        ))
        .child(print::can_print().then(|| {
            ui::menu_item(
                Some(Icon::Printer),
                tr("mail.reader.print.action"),
                move || printing.start(),
            )
            .disabled(move || !printing.ready())
        }))
        .child(when(received, move || {
            ui::menu_item(
                Some(Icon::ShieldAlert),
                tr("mail.reader.abuse.action"),
                move || reporting.set(true),
            )
        }))
        .child(block)
        .child(unsubscribe)
        .child(
            ui::menu_item(
                Some(Icon::Languages),
                move || {
                    nsh_core::t!(if translating.get() {
                        "mail.reader.translating"
                    } else if !has_translation() {
                        "mail.reader.translate_message"
                    } else if show_translated.get() {
                        "mail.reader.show_original"
                    } else {
                        "mail.reader.show_translation"
                    })
                },
                move || {
                    if has_translation() {
                        show_translated.update(|show| *show = !*show);
                    } else {
                        translate_now();
                    }
                },
            )
            .disabled(move || translating.get() || !can_translate.get()),
        )
        .child(ui::menu_item(
            None,
            move || {
                nsh_core::t!(if prefs.show_translation_button() {
                    "translation.hide_button"
                } else {
                    "translation.show_button"
                })
            },
            move || prefs.set_show_translation_button(!prefs.show_translation_button()),
        ));
    let translate_button = move || {
        when(
            move || needs_translate.get() && !translating.get() && !has_translation(),
            move || {
                if phone {
                    ui::phone::bar_button(|| (Icon::Languages, None), tr("mail.reader.translate"))
                        .on_press(translate_now)
                } else {
                    styled::toolbar_button(|| (Icon::Languages, None), tr("mail.reader.translate"))
                        .on_press(translate_now)
                }
            },
        )
    };
    let inspect = |reading_options: AnyElement| {
        styled::toolbar_group()
            .max_w(percentage(1.0))
            .flex_wrap()
            .child(dynamic(move || {
                junk_action().map(|junk| {
                    let (icon, label) = if junk {
                        (Icon::Junk, "mail.reader.mark_junk")
                    } else {
                        (Icon::Inbox, "mail.reader.not_junk")
                    };
                    styled::toolbar_button(move || (icon, None), tr(label))
                        .disabled(busy)
                        .on_press(move || start(Action::Junk(junk)))
                        .into_element()
                })
            }))
            .child(when(can_report, move || {
                styled::toolbar_button(
                    || (Icon::ShieldAlert, None),
                    tr("mail.reader.report_phishing"),
                )
                .disabled(busy)
                .on_press(move || start(Action::ReportPhishing))
            }))
            .child(
                styled::toolbar_button(|| (Icon::Code, None), tr("mail.reader.view_source"))
                    .on_press(move || viewing_source.set(true)),
            )
            .child(translate_button())
            .child(reading_options)
    };
    let message_ctx = move || {
        selected.with(|msg| match msg {
            Some(m) => MessageContext {
                id: m.id.get(),
                account_id: m.account.get(),
                mailbox_id: m.mailbox.get(),
                subject: SharedString::from(m.subject.clone()),
                from: m
                    .from
                    .as_ref()
                    .map(|c| SharedString::from(c.address.clone())),
                seen: m.flags.seen,
                flagged: m.flags.flagged,
            },
            None => MessageContext {
                id: id.get(),
                account_id: 0,
                mailbox_id: 0,
                subject: SharedString::default(),
                from: None,
                seen: true,
                flagged: false,
            },
        })
    };
    let keep_notices_clear = store.notifications().pin_bottom_bar();
    let reply_height = signal(0.0);
    effect(move || keep_notices_clear(reply_height.get()));
    let extension_actions = extensions.render_slot_with(SlotId::ReaderActions, message_ctx);
    let reading_options = reading_options.into_element();
    if let Some(bars) = ui::phone::Bars::current() {
        effect(move || {
            bars.bottom.set(reply_height.get() + safe_area().bottom.0);
        });
    }
    let header = if let Some(slot) = native {
        slot.fill(ui::phone::NativeBar {
            title: Rc::new(String::new),
            subtitle: None,
            leading: Rc::new(Vec::new),
            trailing: Rc::new(move || {
                use nsh_core::element::header::HeaderItem;
                let mut items = Vec::with_capacity(4);
                items.push(
                    HeaderItem::symbol("ellipsis")
                        .key("message-more")
                        .label(nsh_core::t!("mail.reader.reading_options"))
                        .on_press(move || more_open.set(true)),
                );
                items.push(
                    HeaderItem::symbol(if starred.get() { "star.fill" } else { "star" })
                        .key("message-star")
                        .label(nsh_core::t!(if starred.get() {
                            "mail.reader.unstar"
                        } else {
                            "mail.reader.star"
                        }))
                        .disabled(flag_disabled())
                        .on_press(move || start(Action::Star(!starred.get_untracked()))),
                );
                items.push(
                    HeaderItem::symbol(if seen.get() {
                        "envelope.badge"
                    } else {
                        "envelope.open"
                    })
                    .key("message-seen")
                    .label(nsh_core::t!(if seen.get() {
                        "mail.reader.mark_unread"
                    } else {
                        "mail.reader.mark_read"
                    }))
                    .disabled(flag_disabled())
                    .on_press(move || start(Action::Seen(!seen.get_untracked()))),
                );
                if needs_translate.get() && !translating.get() && !has_translation() {
                    items.push(
                        HeaderItem::symbol("character.bubble")
                            .key("message-translate")
                            .label(nsh_core::t!("mail.reader.translate"))
                            .on_press(translate_now),
                    );
                }
                items
            }),
        });
        // The menu needs no room of its own: it docks to the screen's foot.
        view()
            .absolute()
            .pt_safe_area()
            .child(extension_actions)
            .child(reading_options)
            .into_element()
    } else if phone {
        phone_back_bar(
            on_departure,
            view()
                .flex_row()
                .items_center()
                .child(extension_actions)
                .child(translate_button())
                .child(
                    ui::phone::bar_button(
                        move || {
                            let glyph = if seen.get() {
                                Icon::Mail
                            } else {
                                Icon::MailOpen
                            };
                            (glyph, None)
                        },
                        move || {
                            nsh_core::t!(if seen.get() {
                                "mail.reader.mark_unread"
                            } else {
                                "mail.reader.mark_read"
                            })
                        },
                    )
                    .disabled(flag_disabled)
                    .on_press(move || start(Action::Seen(!seen.get_untracked()))),
                )
                .child(
                    ui::phone::bar_button(
                        move || {
                            if starred.get() {
                                (Icon::StarFilled, Some(ui::star_color()))
                            } else {
                                (Icon::Star, None)
                            }
                        },
                        move || {
                            nsh_core::t!(if starred.get() {
                                "mail.reader.unstar"
                            } else {
                                "mail.reader.star"
                            })
                        },
                    )
                    .disabled(flag_disabled)
                    .on_press(move || start(Action::Star(!starred.get_untracked()))),
                )
                .child(reading_options),
        )
        .into_element()
    } else {
        reader_handle(
            styled::toolbar()
                .child(respond)
                .child(file)
                .child(mark)
                .child(inspect(reading_options))
                .child(extension_actions),
            selected,
            id,
        )
        .into_element()
    };
    // In the thumb's reach on a phone: answering, and where the message goes.
    let phone_commands = move || {
        use ui::phone::{action_item, action_row, bottom_bar};
        let answer_all = when(has_others, move || {
            action_item(
                Icon::ReplyAll,
                "compose.reply_all",
                false,
                tr("mail.reader.reply_all"),
            )
            .on_press(move || answer(true))
        })
        .otherwise(move || {
            action_item(
                Icon::ForwardMail,
                "compose.forward",
                false,
                tr("mail.reader.forward"),
            )
            .on_press(forward)
        });
        bottom_bar(
            reply_height,
            action_row()
                .child(
                    when(is_draft, move || {
                        action_item(
                            Icon::Pencil,
                            "compose.outbox.edit",
                            false,
                            tr("mail.reader.edit_draft"),
                        )
                        .on_press(edit_draft)
                    })
                    .otherwise(move || {
                        action_item(Icon::Reply, "compose.reply", false, tr("mail.reader.reply"))
                            .on_press(open_reply)
                    }),
                )
                .child(answer_all)
                .child(when(can_archive, move || {
                    action_item(
                        Icon::Archive,
                        "mail.reader.archive",
                        false,
                        tr("mail.reader.archive"),
                    )
                    .disabled(busy)
                    .on_press(file_away)
                }))
                .child(
                    action_item(Icon::MoveTo, "phone.move", false, tr("mail.reader.move"))
                        .disabled(move || !can_move())
                        .on_press(move || moving.set(true)),
                )
                .child(
                    action_item(Icon::Trash, "calendar.delete", true, move || {
                        nsh_core::t!(delete_label())
                    })
                    .disabled(move || busy() || deletion().is_none())
                    .on_press(delete),
                ),
        )
    };

    // The next message's text has not been pressed.
    cleanup(move || nav.set_pressed_in_reader(false));
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(header)
        .child(when(
            move || creating_archive.get() || leaving.get(),
            styled::moving_strip,
        ))
        // Unkeyed, the next message reuses these native nodes: its HTML loads
        // into the warm WebView instead of a new one (process, data store and
        // a few frames). `styled::message` resets the scroll offset.
        .child(
            styled::message(
                zoom,
                hovered_link,
                extensions.render_surface_with(SurfaceId::ReaderEnvelope, message_ctx, move || {
                    dynamic(move || {
                        envelope.with(|envelope| {
                            envelope.as_ref().map_or_else(
                                || view().into_element(),
                                |envelope| envelope.view(store, trust),
                            )
                        })
                    })
                }),
                view()
                    .child(extensions.render_slot_with(SlotId::ReaderHeader, message_ctx))
                    .child(notices),
                focus.body(
                    move || show_loading.get(),
                    styled::body_slot(
                        move || show_loading.get(),
                        view()
                            .gap_4()
                            .child(dynamic(move || {
                                message_content(ReaderContentCtx {
                                    id,
                                    body,
                                    prepared_html,
                                    shows_html,
                                    translated,
                                    show_translated,
                                    web_unavailable,
                                    actions,
                                })
                            }))
                            // Outside the region above: the pane's next message
                            // reconciles onto this web view and only loads its HTML.
                            .child(message_web(MessageWeb {
                                look,
                                page_light,
                                light_paper,
                                store,
                                nav,
                                id,
                                prepared_html,
                                shows_html,
                                link_risk,
                                web_unavailable,
                                web_height,
                                zoom,
                                web_ready,
                                hovered_link,
                                pending_link,
                                cid_route,
                            })),
                    ),
                ),
                // Fetch history in parallel, but don't let it flash in the empty
                // body slot and jump down when the first HTML height arrives.
                view()
                    .style_when(move || body_loading.get(), |style| style.hidden())
                    .child(super::mail_list::conversation(store, nav, id, selected)),
                remote_content,
            )
            // A tab's reader hides the list: nothing there contends for the key.
            .on_touch(move |event: &TouchEvent| {
                if is_desktop() && event.phase == TouchPhase::Start && nav.active() == Tab::Mail {
                    nav.set_pressed_in_reader(true);
                }
            }),
        )
        .child(extensions.render_slot_with(SlotId::ReaderFooter, message_ctx))
        // The reply field sits on the pane's bottom edge, where notices
        // appear: they keep above it.
        .child(if phone {
            phone_commands().into_element()
        } else {
            view()
                .on_layout(move |bounds: &Bounds<Points>| {
                    reply_height.set(bounds.size.height.0);
                })
                .child(extensions.render_surface_with(
                    SurfaceId::ReaderQuickReply,
                    message_ctx,
                    move || {
                        styled::quick_reply_bar(
                            quick_reply,
                            move |text| store.set_quick_reply(id, text),
                            open_reply,
                        )
                    },
                ))
                .into_element()
        })
        .child(when(viewing_source, move || {
            message_source_dialog(store, id, move || viewing_source.set(false))
        }))
        .child(when(reporting, move || {
            let kind = if suspicious.get_untracked() {
                AbuseKind::Fraud
            } else {
                AbuseKind::Abuse
            };
            abuse::abuse_dialog(store, id, kind, doubtful_contact, move || {
                reporting.try_set(false);
            })
        }))
        .child(unlock_dialog)
        .child(unsubscribe_dialog)
        .child(super::archive::picker(
            store,
            choosing_archive,
            creating_archive,
            move || {
                location
                    .get()
                    .map_or_else(Vec::new, |(_, source)| vec![(id, source)])
            },
            move |to| start(Action::Archive(to)),
        ))
        .child(when(moving, move || {
            folder_picker(
                folders,
                move |to| start(Action::Move(to)),
                move || moving.set(false),
            )
        }))
        .child(dynamic(move || {
            asked_link.get().map(|(url, warnings)| {
                let copy_url = url.clone();
                let open_target = url.clone();
                styled::link_confirm_dialog(
                    url,
                    warnings,
                    move |done| copy_to_clipboard(copy_url.to_string(), done),
                    move || {
                        let target = open_target.to_string();
                        pending_link.set(None);
                        message_owner.run(|| {
                            spawn(async move {
                                if !open_url(target).await {
                                    store.report("notifications.open_link", Message::MailOperation);
                                }
                            });
                        });
                    },
                    move || pending_link.set(None),
                )
                .into_element()
            })
        }))
        .child(actions.modal(|_, _| true))
        .child(dynamic(move || {
            if !inspecting_blocked.get() {
                return None;
            }
            let raw_html = body
                .with(|body| body.and_then(|b| b.html.clone().or_else(|| b.safe_html.clone())))?;
            let items = inspect_blocked_content(&raw_html);
            let (preview_source, truncated) = truncate_source_preview(&raw_html);
            let full_source_for_copy = raw_html;
            Some(
                styled::blocked_content_dialog(
                    items,
                    shows_remote.get(),
                    SharedString::from(preview_source),
                    truncated,
                    copy_to_clipboard,
                    move |done| copy_to_clipboard(full_source_for_copy.clone(), done),
                    move || inspecting_blocked.set(false),
                )
                .into_element(),
            )
        }))
        .into_element()
}

/// The dialog owns the request and releases the source when dismissed. Only
/// the preview is bounded; export never round-trips through a text codec.
fn message_source_dialog(
    store: Store,
    id: MessageId,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let source = resource(
        move || Some(id),
        move |id, _| async move { store.message_source(id).await.map(Arc::new) },
    );
    let content = dynamic(move || {
        if source.with_error(|error| error.is_some()) {
            return ui::retry_state("mail.reader.source_failed", move || source.refetch())
                .into_element();
        }
        let Some(raw) = source.with(|value| value.cloned()) else {
            return ui::loading_state("mail.reader.loading").into_element();
        };
        let limit = crate::mail_security::MAX_TEXT_PREVIEW_BYTES;
        let preview = String::from_utf8_lossy(raw.get(..limit).unwrap_or(&raw)).into_owned();
        let truncated = raw.len() > limit;
        let copy = Arc::clone(&raw);
        let saving = signal(false);
        styled::message_source(
            preview.into(),
            truncated,
            move |done| copy_to_clipboard(String::from_utf8_lossy(&copy).into_owned(), done),
            saving,
            styled::can_save_files().then_some(move || {
                if saving.get_untracked() {
                    return;
                }
                saving.set(true);
                let bytes = Arc::clone(&raw);
                store.run_operation(async move {
                    if let Err(error) = save_eml(id, bytes).await {
                        store.report("mail.reader.export_eml", Message::Unavailable(error));
                    }
                    saving.try_set(false);
                });
            }),
        )
        .into_element()
    });
    styled::source_dialog(content, close)
}

async fn save_eml(id: MessageId, bytes: Arc<Vec<u8>>) -> Result<(), String> {
    let name = format!("message-{}.eml", id.get());
    if let Some(path) = file_dialog().file_name(&name).save_file().await? {
        blocking(move || std::fs::write(path, bytes.as_slice()))
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn copy_to_clipboard(text: String, done: CopyDone) {
    spawn(async move {
        let result = set_clipboard_text(text).await;
        done(CopyState::from_clipboard_write(result));
    });
}

#[derive(Clone, PartialEq, Eq)]
struct TranslatedMessage {
    provider_label: SharedString,
    detected_source: Option<String>,
    target_code: String,
    subject: Option<SharedString>,
    html_segments: Option<Vec<String>>,
    plain: Option<String>,
}

struct ReaderContentCtx {
    id: MessageId,
    body: BodyHandle,
    prepared_html: Memo<Option<Rc<PreparedHtml>>>,
    shows_html: Memo<bool>,
    translated: Signal<Option<Rc<TranslatedMessage>>>,
    show_translated: Signal<bool>,
    web_unavailable: Signal<bool>,
    actions: AttachmentActions,
}

/// What the message's web view reads and reports to.
struct MessageWeb<L> {
    store: Store,
    nav: Nav,
    id: MessageId,
    prepared_html: Memo<Option<Rc<PreparedHtml>>>,
    shows_html: Memo<bool>,
    link_risk: Memo<Option<LinkWarning>>,
    web_unavailable: Signal<bool>,
    web_height: Signal<f32>,
    zoom: styled::BodyZoom,
    web_ready: Signal<bool>,
    hovered_link: Signal<Option<SharedString>>,
    pending_link: Signal<Option<(SharedString, Vec<LinkWarning>)>>,
    cid_route: CidRoute,
    look: L,
    page_light: Signal<bool>,
    light_paper: Memo<bool>,
}

/// How long a clicked link waits for the check of the sender before it asks.
const SENDER_CHECK_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);

/// The message's HTML, hidden while a fallback or nothing shows. It stays in
/// the tree then too, so the web view outlives plain and loading messages.
/// Without HTML it loads an empty page: a reused web view never shows the
/// previous message under this one's envelope while its body loads.
fn message_web(web: MessageWeb<impl Fn() -> Look + Copy + 'static>) -> impl IntoElement {
    let MessageWeb {
        store,
        nav,
        id,
        prepared_html,
        shows_html,
        link_risk,
        web_unavailable,
        web_height,
        zoom,
        web_ready,
        hovered_link,
        pending_link,
        cid_route,
        look,
        page_light,
        light_paper,
    } = web;
    let document = move || {
        prepared_html.with(|prepared| {
            prepared
                .as_ref()
                .map_or_else(String::new, |prepared| prepared.document.clone())
        })
    };
    // The link clicked last, while nothing but the check of the sender
    // stands between it and the browser.
    let waiting = stored(None::<(String, String)>);
    let owner = Owner::current();
    let follow = move |risk: Option<LinkWarning>| {
        if let Some((href, text)) = waiting.replace(None) {
            owner.run(|| handle_link_click(&href, &text, risk, store, nav, pending_link));
        }
    };
    effect(move || {
        let risk = link_risk.get();
        if risk != Some(LinkWarning::UncheckedSender) {
            follow(risk);
        }
    });
    view()
        .style_when(move || !shows_html.get(), |style| style.hidden())
        .child(styled::html_body(
            styled::Page {
                html: document,
                look,
                light_paper: move || light_paper.get(),
            },
            zoom,
            web_height,
            web_ready,
            move |raw: &str| {
                let Some(message) = parse_bridge_message(raw) else {
                    return;
                };
                match message {
                    BridgeMessage::Layout {
                        width,
                        height,
                        complete,
                        zoom: report,
                    } => {
                        // A page whose images are still loading only grows.
                        // Until it completes, keep the taller height shown
                        // (a reopened message's last one, a reload's
                        // previous page): shrinking first would pull a
                        // reader already scrolled into it back.
                        // A zoom changes the height on purpose.
                        let zoomed = report.is_some_and(|report| report.gesture > 0);
                        let height = if complete || zoomed {
                            height
                        } else {
                            height.max(web_height.get_untracked())
                        };
                        batch(|| {
                            web_height.set(height);
                            zoom.follow(width, height, report);
                            web_ready.set(true);
                        });
                        // It opens fitted again, whatever the zoom now.
                        if complete && report.is_none_or(|report| report.fitted) {
                            store.remember_body_height(id, height);
                        }
                    }
                    BridgeMessage::Zoom(step) => zoom.zoom_from_page(step),
                    BridgeMessage::Menu(role) => perform_menu_role(role),
                    BridgeMessage::Paper { light } => page_light.set(light),
                    BridgeMessage::Hover(href) => hovered_link.set(href.map(SharedString::from)),
                    BridgeMessage::Link { href, text } => {
                        let risk = link_risk.get_untracked();
                        let waits = matches!(
                            inspect_link(&href, &text, risk),
                            LinkDecision::Confirm { warnings, .. }
                                if warnings == [LinkWarning::UncheckedSender]
                        );
                        if !waits {
                            waiting.replace(None);
                            handle_link_click(&href, &text, risk, store, nav, pending_link);
                        } else if waiting.replace(Some((href, text))).is_none() {
                            owner.run(|| {
                                spawn(async move {
                                    timer(SENDER_CHECK_WAIT).await;
                                    follow(link_risk.get_untracked());
                                });
                            });
                        }
                    }
                }
            },
            move |_: &str| web_unavailable.set(true),
            move |request| cid_route.send(request),
        ))
}

/// Everything of the body but its HTML ([`message_web`]): nothing while it
/// loads or when only the HTML shows.
fn message_content(ctx: ReaderContentCtx) -> Option<AnyElement> {
    if ctx.body.loading() {
        return None;
    }
    if ctx.body.with_error(|error| error.is_some()) {
        let body = ctx.body;
        return Some(ui::retry_state("mail.reader.failed", move || body.refetch()).into_element());
    }
    let Some(body_data) = ctx.body.with(|body| body.cloned()) else {
        return Some(ui::note(tr("mail.reader.empty_body")).into_element());
    };

    let show_plain = ctx.web_unavailable.get() || body_data.safe_html.is_none();
    let prepared = ctx.prepared_html.get();
    let no_parts = HashSet::new();
    let referenced_parts = prepared.as_ref().map_or(&no_parts, |p| &p.referenced_parts);

    let visible: Rc<[Attachment]> =
        visible_attachments(&body_data.attachments, referenced_parts, show_plain)
            .into_iter()
            .cloned()
            .collect();

    let mut column = view().gap_4();
    let mut empty = true;

    if !visible.is_empty() {
        empty = false;
        let total_bytes: u64 = visible
            .iter()
            .map(|att| att.size)
            .fold(0u64, u64::saturating_add);
        let id = ctx.id;
        let actions = ctx.actions;
        let for_cards = Rc::clone(&visible);
        let cards = visible.iter().enumerate().map(move |(idx, att)| {
            let unnamed = nsh_core::t!("mail.reader.attachment_unnamed");
            let safe = sanitize_filename(att.name.as_deref(), &unnamed);
            let meta_report = inspect_attachment_metadata(att);
            let card_data = AttachmentCardData {
                name: SharedString::from(safe.name),
                size_text: SharedString::from(format_file_size(att.size)),
                kind: attachment_kind(att),
                location: att.location,
                dangerous: is_dangerous_attachment(att) || meta_report.has_warnings(),
            };
            let list = Rc::clone(&for_cards);
            let download = Rc::clone(&for_cards);
            let part = att.part.clone();
            styled::attachment_card(
                card_data,
                move || actions.busy(id, &part),
                move || actions.preview(id, Rc::clone(&list), idx),
                styled::can_save_files().then_some(move || {
                    if let Some(file) = download.get(idx) {
                        actions.save(id, file.clone());
                    }
                }),
            )
        });
        let all = Rc::clone(&visible);
        column = column.child(styled::attachments_section(
            visible.len(),
            total_bytes,
            move || actions.saving_batch(),
            styled::can_save_files().then_some(move || actions.save_group(id, &all)),
            cards,
        ));
    }

    let translated_plain = if ctx.show_translated.get() {
        ctx.translated
            .with(|t| t.as_ref().and_then(|t| t.plain.clone()))
    } else {
        None
    };

    if ctx.shows_html.get() {
        return (!empty).then(|| column.into_element());
    }
    if let Some(translated_text) = translated_plain {
        if translated_text.trim().is_empty() {
            column = column.child(ui::note(tr("mail.reader.empty_body")));
        } else {
            column = column.child(styled::plain_text(translated_text.into()));
        }
    } else if let Some(text) = body_data.text {
        column = column.child(styled::plain_text(text));
    } else {
        column = column.child(ui::note(tr("mail.reader.empty_body")));
    }

    Some(column.into_element())
}

fn handle_link_click(
    href: &str,
    display_text: &str,
    sender: Option<LinkWarning>,
    store: Store,
    nav: Nav,
    pending_link: Signal<Option<(SharedString, Vec<LinkWarning>)>>,
) {
    match inspect_link(href, display_text, sender) {
        LinkDecision::Mailto(addr) => nav.open_compose(ComposeRequest::NewTo(addr)),
        LinkDecision::Open(url) => {
            spawn(async move {
                if !open_url(url).await {
                    store.report("notifications.open_link", Message::MailOperation);
                }
            });
        }
        LinkDecision::Confirm { url, warnings } => {
            pending_link.set(Some((SharedString::from(url), warnings)));
        }
        LinkDecision::Phone { number, warnings } => {
            let url = SharedString::from(format!("tel:{number}"));
            pending_link.set(Some((url, warnings)));
        }
        LinkDecision::Blocked => {
            store.report(
                "notifications.open_link",
                Message::Label("mail.reader.link_blocked"),
            );
        }
    }
}

#[derive(Clone)]
struct Body {
    text: Option<SharedString>,
    message: Rc<MessageBody>,
}

impl std::ops::Deref for Body {
    type Target = MessageBody;

    fn deref(&self) -> &Self::Target {
        &self.message
    }
}

impl Body {
    fn new(message: Rc<MessageBody>) -> Self {
        Self {
            text: message
                .text
                .as_deref()
                .map(clean_invisible_text)
                .filter(|text| !text.trim().is_empty())
                .map(SharedString::from),
            message,
        }
    }
}

#[derive(Clone, Copy)]
struct BodyHandle {
    id: MessageId,
    store: Store,
    initial_revision: u64,
    initial: Stored<Option<Body>>,
    force_fetch: Signal<bool>,
    remote: Resource<Body, Message>,
}

impl BodyHandle {
    fn new(store: Store, id: MessageId) -> Self {
        let initial_revision = store.remote_rules_revision();
        let initial_body = store.cached_body(id).map(Body::new);
        let has_initial = initial_body.is_some();
        let initial = stored(initial_body);
        let force_fetch = signal(false);
        let remote = resource(
            move || {
                let rev = store.remote_rules_revision();
                let needs_fetch = !has_initial || rev != initial_revision || force_fetch.get();
                needs_fetch.then_some((id, rev))
            },
            move |(id, _), _| async move {
                let result = store.body(id).await.map(Body::new);
                if let Err(error) = &result {
                    store.report("mail.reader.failed", error.clone());
                }
                result
            },
        );
        Self {
            id,
            store,
            initial_revision,
            initial,
            force_fetch,
            remote,
        }
    }

    fn using_initial(self) -> bool {
        !self.force_fetch.get()
            && self.store.remote_rules_revision() == self.initial_revision
            && self.initial.with(|body| body.is_some())
    }

    fn loading(self) -> bool {
        if self.using_initial() {
            return false;
        }
        self.remote.loading()
    }

    fn with<R>(self, f: impl FnOnce(Option<&Body>) -> R) -> R {
        if self.using_initial() {
            return self.initial.with(|body| f(body.as_ref()));
        }
        self.remote.with(f)
    }

    fn with_error<R>(self, f: impl FnOnce(Option<&Message>) -> R) -> R {
        if self.using_initial() {
            return f(None);
        }
        self.remote.with_error(f)
    }

    fn refetch(self) {
        self.store.invalidate_body(self.id);
        if self.using_initial() {
            self.force_fetch.set(true);
        } else {
            self.remote.refetch();
        }
    }

    /// Reads the body again for `owner`, and shows it only if it changed.
    /// The present one stays meanwhile, and when it cannot be read again.
    fn refresh(self, owner: Owner) {
        owner.run(|| {
            if self.using_initial() || self.remote.loading() {
                // Forgetting the body fails a load under way: start it over.
                self.refetch();
                return;
            }
            self.store.invalidate_body(self.id);
            spawn(async move {
                let Ok(body) = self.store.body(self.id).await else {
                    return;
                };
                untracked(|| {
                    let same = self.remote.with_error(|error| error.is_none())
                        && self
                            .remote
                            .with(|shown| shown.is_some_and(|shown| shown.message == body));
                    // A load started since then shows what it finds.
                    if !same && !self.remote.loading() {
                        self.remote.mutate(Body::new(body));
                    }
                });
            });
        });
    }
}

#[derive(PartialEq)]
struct Envelope {
    subject: Option<SharedString>,
    sender: Option<Correspondent>,
    /// The folder of the message; one of junk makes it junk too.
    mailbox: MailboxId,
    /// The message is marked junk. Junk shows no logo, and no avatar at all
    /// unless the sender's contact has a photo.
    junk: bool,
    /// The sender may show their domain's logo: they are the message's own
    /// `From`, not a claim inside it.
    logo: bool,
    to: Vec<Correspondent>,
    cc: Vec<Correspondent>,
    bcc: Option<SharedString>,
    reply_to: Option<SharedString>,
    date: Option<SharedString>,
}

/// The subject the reader shows: a protected one stands in for the outer one,
/// which can have changed on the way.
fn shown_subject<'a>(message: &'a MessageSummary, body: Option<&'a Body>) -> &'a str {
    body.and_then(|body| body.protected_headers.as_deref())
        .and_then(|headers| headers.subject.as_deref())
        .unwrap_or(&message.subject)
}

impl Envelope {
    fn new(message: &MessageSummary, body: Option<&Body>) -> Self {
        let protected = body.and_then(|body| body.protected_headers.as_deref());
        let subject = shown_subject(message, body);
        let from = protected
            .and_then(|headers| headers.from.as_ref())
            .or(message.from.as_ref());
        let to = protected
            .map(|headers| headers.to.as_slice())
            .filter(|to| !to.is_empty())
            .unwrap_or(&message.to);
        let cc = protected
            .map(|headers| headers.cc.as_slice())
            .filter(|cc| !cc.is_empty())
            .or_else(|| {
                body.map(|body| body.cc.as_slice())
                    .filter(|cc| !cc.is_empty())
            })
            .unwrap_or(&message.cc);
        let reply_to = protected
            .map(|headers| headers.reply_to.as_slice())
            .filter(|reply_to| !reply_to.is_empty())
            .or_else(|| body.map(|body| body.reply_to.as_slice()))
            .unwrap_or_default();
        Self {
            subject: (!subject.trim().is_empty()).then(|| SharedString::from(subject.to_owned())),
            sender: from.cloned(),
            mailbox: message.mailbox,
            junk: message.junk_state() == JunkState::Junk,
            logo: from.is_some_and(|from| {
                message
                    .from
                    .as_ref()
                    .is_some_and(|own| own.address.eq_ignore_ascii_case(&from.address))
            }),
            to: to.to_vec(),
            cc: cc.to_vec(),
            bcc: body.and_then(|body| addresses(body.bcc.iter())),
            reply_to: addresses(reply_to.iter()),
            date: ui::message_date(
                protected
                    .and_then(|headers| headers.date)
                    .unwrap_or(message.date),
            ),
        }
    }

    fn view(&self, store: Store, trust: trust::Trust) -> AnyElement {
        let fields = styled::envelope_fields(
            [
                ("mail.reader.to", recipient_cards(&self.to)),
                ("mail.reader.cc", recipient_cards(&self.cc)),
                (
                    "mail.reader.bcc",
                    self.bcc
                        .clone()
                        .map(|value| styled::envelope_address(value, true).into_element()),
                ),
                (
                    "mail.reader.reply_to",
                    self.reply_to
                        .clone()
                        .map(|value| styled::envelope_address(value, true).into_element()),
                ),
            ]
            .into_iter()
            .filter_map(|(key, value)| value.map(|value| (key, value))),
        );
        let subject = self.subject.clone();
        let (name, address) = self.sender.as_ref().map_or((None, None), sender);
        let name = name.unwrap_or_else(|| nsh_core::t!("mail.reader.unknown_sender").into());
        let content = self
            .sender
            .as_ref()
            .filter(|from| card_address(from).is_some())
            .map_or_else(
                || styled::envelope_sender(name.clone(), address.clone(), true).into_element(),
                |from| {
                    let trigger = styled::person_trigger(
                        mailbox_label(from),
                        styled::envelope_sender(name.clone(), address.clone(), false),
                    );
                    person_card_with_trigger(from.clone(), trigger).into_element()
                },
            );
        let content = view()
            .min_w(px(0.0))
            .max_w(percentage(1.0))
            .flex_row()
            .items_center()
            .gap_1p5()
            .child(content)
            .child(trust.mark());
        let (mailbox, marked) = (self.mailbox, self.junk);
        let junk = move || marked || store.is_junk_folder(mailbox);
        let picture = {
            let address = self.sender.as_ref().map(|from| from.address.clone());
            let logo = self.logo;
            let prefs = use_preferences();
            move || {
                let address = address.as_deref()?;
                store.avatar(address, logo && !junk(), prefs.site_icons())
            }
        };
        styled::envelope(
            move || {
                subject
                    .clone()
                    .unwrap_or_else(|| nsh_core::t!("mail.no_subject").into())
            },
            name,
            picture,
            junk,
            content,
            self.date.clone(),
            fields,
        )
        .into_element()
    }
}

/// How the envelope names its sender: their name with their address under
/// it, or their address alone where they gave no other name.
fn sender(from: &Correspondent) -> (Option<SharedString>, Option<SharedString>) {
    let name = display_header(from.name.as_deref().unwrap_or_default());
    let address = display_mailbox_address(&from.address);
    let address = (!address.is_empty()).then(|| SharedString::from(address));
    if name.is_empty()
        || address
            .as_deref()
            .is_some_and(|a| name.eq_ignore_ascii_case(a))
    {
        (address, None)
    } else {
        (Some(SharedString::from(name)), address)
    }
}

fn recipient_cards(recipients: &[Correspondent]) -> Option<AnyElement> {
    let mut recipients = recipients
        .iter()
        .filter(|person| {
            !person.address.trim().is_empty()
                || person
                    .name
                    .as_deref()
                    .is_some_and(|name| !name.trim().is_empty())
        })
        .peekable();
    recipients.peek()?;
    Some(
        view()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_x_1()
            .children(std::iter::from_fn(|| {
                let person = recipients.next()?;
                let has_next = recipients.peek().is_some();
                Some(
                    view()
                        .min_w(px(0.0))
                        .max_w(percentage(1.0))
                        .flex_row()
                        .items_center()
                        .child(person_card(person.clone()))
                        .child(has_next.then(|| styled::envelope_address(",".into(), false))),
                )
            }))
            .into_element(),
    )
}

fn addresses<'a>(
    correspondents: impl IntoIterator<Item = &'a Correspondent>,
) -> Option<SharedString> {
    let mut value = String::new();
    for correspondent in correspondents {
        let name = correspondent.name.as_deref().unwrap_or_default().trim();
        let address = correspondent.address.trim();
        if name.is_empty() && address.is_empty() {
            continue;
        }
        if !value.is_empty() {
            value.push_str(", ");
        }
        if name.is_empty() || name.eq_ignore_ascii_case(address) {
            value.push_str(address);
        } else {
            value.push_str(name);
            if !address.is_empty() {
                value.push_str(" <");
                value.push_str(address);
                value.push('>');
            }
        }
    }
    (!value.is_empty()).then(|| value.into())
}

#[derive(Default, PartialEq)]
struct FolderActions {
    archive: ArchiveTarget,
    flags: bool,
    delete: bool,
    source_role: Option<MailboxRole>,
    junk_action: Option<bool>,
    junk_target: Option<MailboxId>,
    phishing: bool,
    destinations: Vec<Mailbox>,
}

impl FolderActions {
    fn new(
        mut mailboxes: Vec<Mailbox>,
        account: AccountId,
        source: MailboxId,
        configured: bool,
        preferred: Option<MailboxId>,
    ) -> Self {
        let current = mailboxes
            .iter()
            .find(|folder| folder.account == account && folder.id == source);
        let archive = current
            .filter(|_| configured)
            .map_or(ArchiveTarget::Unavailable, |folder| {
                archive_target(&mailboxes, folder, preferred)
            });
        let rights = current.and_then(|folder| folder.rights);
        let flags = rights.is_none_or(|rights| rights.write);
        let delete = rights.is_none_or(|rights| rights.delete);
        let source_role = current.map(|folder| folder.role);
        let can_move = current.is_some_and(|folder| folder.selectable)
            && delete
            && rights.is_none_or(|rights| rights.read);
        // The engine picks the first selectable mailbox of the requested
        // role, before testing its ACL. Never substitute another account's
        // folder or a later writable duplicate.
        let in_junk = source_role == Some(MailboxRole::Junk);
        let target_role = if in_junk {
            MailboxRole::Inbox
        } else {
            MailboxRole::Junk
        };
        let junk_target = mailboxes
            .iter()
            .find(|f| f.account == account && f.role == target_role && f.selectable)
            .filter(|f| configured && can_move && f.rights.is_none_or(|r| r.insert))
            .map(|f| f.id);
        let junk_action = junk_target.map(|_| !in_junk);
        // Within Junk, phishing changes keywords without moving the message.
        let phishing = if in_junk {
            configured && flags && current.is_some_and(|f| f.selectable)
        } else {
            junk_action == Some(true)
        };
        if can_move {
            mailboxes.retain(|folder| {
                folder.id != source
                    && folder.account == account
                    && folder.selectable
                    && folder.rights.is_none_or(|rights| rights.insert)
            });
            // The sidebar's order: the well-known folders, then the others by name.
            mailboxes.sort_unstable_by(|a, b| {
                crate::nav::folder_sort_rank(a)
                    .cmp(&crate::nav::folder_sort_rank(b))
                    .then_with(|| a.path.cmp(&b.path))
                    .then_with(|| a.id.cmp(&b.id))
            });
        } else {
            mailboxes.clear();
        }
        Self {
            archive,
            flags,
            delete,
            source_role,
            junk_action,
            junk_target,
            phishing,
            destinations: mailboxes,
        }
    }

    fn destination(&self, role: MailboxRole) -> Option<MailboxId> {
        if self.source_role == Some(role) {
            return None;
        }
        self.destinations
            .iter()
            .find(|folder| folder.role == role)
            .map(|folder| folder.id)
    }

    fn deletion(&self) -> Option<Action> {
        if self.permanent_delete() {
            Some(Action::Delete)
        } else {
            self.destination(MailboxRole::Trash).map(Action::Move)
        }
    }

    fn permanent_delete(&self) -> bool {
        self.delete && self.source_role == Some(MailboxRole::Trash)
    }
}

fn folder_picker(
    folders: Memo<FolderActions>,
    on_select: impl Fn(MailboxId) + 'static,
    on_close: impl Fn() + 'static,
) -> impl IntoElement {
    ui::palette(
        tr("mail.reader.move_title"),
        tr("mail.reader.find_folder"),
        tr("mail.reader.no_folders"),
        move || {
            folders.with(|folders| {
                folders
                    .destinations
                    .iter()
                    .map(|folder| ui::PaletteItem {
                        id: folder.id.get().to_string(),
                        label: crate::nav::folder_display_name(folder),
                        group: String::new(),
                        shortcut: None,
                        checked: false,
                    })
                    .collect()
            })
        },
        move |id| {
            if let Ok(id) = id.parse() {
                on_select(MailboxId::new(id));
            }
        },
        on_close,
    )
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Seen(bool),
    Star(bool),
    Archive(MailboxId),
    Move(MailboxId),
    Delete,
    Junk(bool),
    ReportPhishing,
}

impl Action {
    fn receipt(self, message: &MessageSummary, folders: &FolderActions) -> Option<MoveReceipt> {
        let (to, kind) = match self {
            Self::Archive(to) => (to, MoveKind::Archived),
            Self::Move(to) => {
                let folder = folders.destinations.iter().find(|f| f.id == to)?;
                (to, MoveKind::into(folder))
            }
            Self::Junk(true) => (folders.junk_target?, MoveKind::Spam),
            Self::Junk(false) => (folders.junk_target?, MoveKind::Restored),
            Self::ReportPhishing if folders.source_role == Some(MailboxRole::Junk) => {
                (message.mailbox, MoveKind::Flagged)
            }
            Self::ReportPhishing => (folders.junk_target?, MoveKind::Phishing),
            Self::Seen(_) | Self::Star(_) | Self::Delete => return None,
        };
        let marks_junk = matches!(self, Self::Junk(_) | Self::ReportPhishing);
        Some(MoveReceipt {
            moves: vec![Moved::new(message, to, marks_junk)],
            kind,
        })
    }

    fn available(self, folders: &FolderActions) -> bool {
        match self {
            Self::Seen(_) | Self::Star(_) => folders.flags,
            Self::Archive(to) => folders.archive == ArchiveTarget::Move(to),
            Self::Move(to) => folders.destinations.iter().any(|folder| folder.id == to),
            Self::Delete => folders.permanent_delete(),
            Self::Junk(junk) => folders.junk_action == Some(junk),
            Self::ReportPhishing => folders.phishing,
        }
    }
}

/// Whether an answer to everyone goes to someone an answer to the sender
/// leaves out; `is_own` knows the account's addresses. An answer to a
/// message the account sent goes to its recipients either way.
fn reaches_others(message: &MessageSummary, is_own: impl Fn(&str) -> bool) -> bool {
    let from = message.from.as_ref().map(|from| from.address.trim());
    if from.is_some_and(&is_own) {
        return message.to.len() + message.cc.len() > 1;
    }
    message.to.iter().chain(&message.cc).any(|person| {
        let address = person.address.trim();
        !address.is_empty()
            && !is_own(address)
            && from.is_none_or(|from| !from.eq_ignore_ascii_case(address))
    })
}

/// True if the command moved or removed the message. `leaving` turns true
/// once it starts to, after any question.
async fn apply(
    store: Store,
    id: MessageId,
    folders: Memo<FolderActions>,
    action: Action,
    owner: Owner,
    leaving: Signal<bool>,
) -> Result<bool, Message> {
    match action {
        Action::Seen(seen) => {
            store
                .set_flags(
                    id,
                    FlagChange {
                        seen: Some(seen),
                        ..FlagChange::default()
                    },
                )
                .await?;
            Ok(false)
        }
        Action::Star(flagged) => {
            store
                .set_flags(
                    id,
                    FlagChange {
                        flagged: Some(flagged),
                        ..FlagChange::default()
                    },
                )
                .await?;
            Ok(false)
        }
        Action::Move(to) | Action::Archive(to) => {
            leaving.try_set(true);
            // Delete-to-Trash can expunge mail when Trash is unavailable. A move cannot.
            store.move_message(id, to).await?;
            Ok(true)
        }
        Action::Delete => {
            let confirmed = ui::confirm_destructive(
                nsh_core::t!("mail.reader.delete_prompt"),
                "mail.reader.delete_consequence",
                "mail.reader.delete",
            )
            .await?;
            if !confirmed || !owner.is_live() {
                return Ok(false);
            }
            if !folders.with_untracked(FolderActions::permanent_delete) {
                return Err(Message::MailOperation);
            }
            leaving.try_set(true);
            store.delete_message(id, true).await?;
            Ok(true)
        }
        Action::Junk(junk) => {
            leaving.try_set(true);
            store.mark_junk(id, junk).await?;
            Ok(true)
        }
        Action::ReportPhishing => {
            let moves = folders.with_untracked(|f| f.source_role != Some(MailboxRole::Junk));
            leaving.try_set(moves);
            store.report_phishing(id).await?;
            Ok(moves)
        }
    }
}

fn provider_label(provider: TranslationProvider) -> String {
    match provider {
        TranslationProvider::GoogleFree => nsh_core::t!("translation.provider.google_free"),
    }
}

fn extract_translatable_text(body: &Body) -> Option<String> {
    if let Some(text) = body.text.as_deref()
        && !text.trim().is_empty()
    {
        return Some(text.to_owned());
    }
    body.safe_html
        .as_deref()
        .map(html_to_plain_text)
        .filter(|text| !text.trim().is_empty())
}

/// Extracts readable plain text from sanitized HTML for translation when a
/// message has no `text/plain` part.
fn html_to_plain_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let mut chars = html.chars().peekable();
    let mut in_skip_block = false;

    while let Some(ch) = chars.next() {
        if ch == '<' {
            let mut tag = String::new();
            for next in chars.by_ref() {
                if next == '>' {
                    break;
                }
                tag.push(next);
            }
            let lower = tag.trim().to_ascii_lowercase();
            let name = lower
                .trim_start_matches('/')
                .split(|c: char| c.is_ascii_whitespace() || c == '/')
                .next()
                .unwrap_or("");
            let is_closing = lower.starts_with('/');
            if matches!(name, "style" | "script") {
                in_skip_block = !is_closing;
            } else if !in_skip_block
                && matches!(
                    name,
                    "br" | "p"
                        | "div"
                        | "li"
                        | "tr"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "h4"
                        | "h5"
                        | "h6"
                        | "blockquote"
                )
                && !out.ends_with('\n')
            {
                out.push('\n');
            }
        } else if !in_skip_block {
            if ch == '&' {
                let mut entity = String::new();
                let mut terminated = false;
                while let Some(&peek) = chars.peek() {
                    if peek == ';' {
                        let _ = chars.next();
                        terminated = true;
                        break;
                    }
                    if entity.len() >= 10 || peek.is_whitespace() || peek == '<' || peek == '&' {
                        break;
                    }
                    let _ = chars.next();
                    entity.push(peek);
                }
                if terminated {
                    out.push_str(decode_html_entity(&entity).as_deref().unwrap_or(""));
                } else {
                    out.push('&');
                    out.push_str(&entity);
                }
            } else {
                out.push(ch);
            }
        }
    }

    let mut normalized = String::with_capacity(out.len());
    let mut consecutive_blank = 0usize;
    for line in out.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            consecutive_blank += 1;
            if consecutive_blank == 1 && !normalized.is_empty() {
                normalized.push('\n');
            }
        } else {
            consecutive_blank = 0;
            if !normalized.is_empty() {
                normalized.push('\n');
            }
            normalized.push_str(trimmed);
        }
    }
    normalized
}

fn decode_html_entity(entity: &str) -> Option<String> {
    match entity {
        "amp" => Some("&".to_owned()),
        "lt" => Some("<".to_owned()),
        "gt" => Some(">".to_owned()),
        "quot" => Some("\"".to_owned()),
        "apos" | "#39" => Some("'".to_owned()),
        "nbsp" => Some(" ".to_owned()),
        other => {
            let rest = other.strip_prefix('#')?;
            let code = if let Some(hex) = rest.strip_prefix('x').or_else(|| rest.strip_prefix('X'))
            {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                rest.parse::<u32>().ok()?
            };
            char::from_u32(code).map(|c| c.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(id: i64, account: i64, role: MailboxRole, selectable: bool) -> Mailbox {
        Mailbox {
            id: MailboxId::new(id),
            account: AccountId::new(account),
            path: vec![format!("{role:?}")],
            role,
            total: 0,
            unread: 0,
            size: None,
            subscribed: true,
            selectable,
            color: None,
            has_older: false,
            shared: false,
            rights: None,
        }
    }

    #[test]
    fn trash_requires_a_selectable_folder_of_the_message_account() {
        let inbox = folder(1, 1, MailboxRole::Inbox, true);
        let other_trash = folder(2, 2, MailboxRole::Trash, true);
        let unselectable_trash = folder(3, 1, MailboxRole::Trash, false);
        let folders = FolderActions::new(
            vec![inbox.clone(), other_trash, unselectable_trash],
            inbox.account,
            inbox.id,
            true,
            None,
        );
        assert_eq!(folders.destination(MailboxRole::Trash), None);
        assert!(!folders.permanent_delete());
    }

    #[test]
    fn spam_requires_a_configured_account_and_permitted_destination() {
        use fluxmail_proto::MailboxRights;
        let inbox = folder(1, 1, MailboxRole::Inbox, true);
        let junk = folder(2, 1, MailboxRole::Junk, true);
        let mut read_only = inbox.clone();
        read_only.rights = Some(MailboxRights {
            delete: false,
            ..MailboxRights::ALL
        });
        let mut denied = junk.clone();
        denied.rights = Some(MailboxRights {
            insert: false,
            ..MailboxRights::ALL
        });
        for (from, to, configured) in [
            (inbox.clone(), junk.clone(), false),
            (inbox.clone(), folder(3, 2, MailboxRole::Junk, true), true),
            (inbox.clone(), folder(4, 1, MailboxRole::Junk, false), true),
            (read_only, junk.clone(), true),
            (inbox.clone(), denied, true),
        ] {
            let folders =
                FolderActions::new(vec![from, to], inbox.account, inbox.id, configured, None);
            assert!(!Action::Junk(true).available(&folders));
            assert!(!Action::ReportPhishing.available(&folders));
        }
        let folders = FolderActions::new(
            vec![inbox.clone(), junk.clone()],
            inbox.account,
            inbox.id,
            true,
            None,
        );
        assert!(Action::Junk(true).available(&folders));
        assert!(Action::ReportPhishing.available(&folders));
        let folders =
            FolderActions::new(vec![inbox, junk.clone()], junk.account, junk.id, true, None);
        assert!(Action::Junk(false).available(&folders));
        assert!(!Action::Junk(true).available(&folders));
    }

    #[test]
    fn archive_can_move_into_all_mail_without_offering_a_move_from_all_mail() {
        let inbox = folder(1, 1, MailboxRole::Inbox, true);
        let all = folder(2, 1, MailboxRole::All, true);
        let folders = vec![inbox.clone(), all.clone()];
        assert_eq!(
            FolderActions::new(folders.clone(), inbox.account, inbox.id, true, None).archive,
            ArchiveTarget::Move(all.id),
        );
        assert_eq!(
            FolderActions::new(folders, all.account, all.id, true, None).archive,
            ArchiveTarget::Already
        );
    }

    #[test]
    fn archive_preferences_require_a_private_writable_folder_in_this_account() {
        use fluxmail_proto::MailboxRights;
        let inbox = folder(1, 1, MailboxRole::Inbox, true);
        let personal = folder(2, 1, MailboxRole::Other, true);
        let mut shared = personal.clone();
        shared.shared = true;
        let mut denied = personal.clone();
        denied.rights = Some(MailboxRights {
            insert: false,
            ..MailboxRights::ALL
        });
        for target in [
            shared,
            denied,
            folder(2, 2, MailboxRole::Other, true),
            folder(2, 1, MailboxRole::Trash, true),
            folder(2, 1, MailboxRole::Other, false),
        ] {
            assert_eq!(
                archive_target(&[target], &inbox, Some(personal.id)),
                ArchiveTarget::Choose(inbox.account)
            );
        }
        let folders = [inbox.clone(), personal.clone()];
        assert_eq!(
            archive_target(&folders, &inbox, Some(personal.id)),
            ArchiveTarget::Move(personal.id)
        );
        assert_eq!(
            archive_target(&folders, &personal, Some(personal.id)),
            ArchiveTarget::Already
        );
        assert_eq!(
            archive_target(&folders, &inbox, Some(MailboxId::new(99))),
            ArchiveTarget::Choose(inbox.account)
        );
        let mut locked = inbox;
        locked.rights = Some(MailboxRights {
            delete: false,
            ..MailboxRights::ALL
        });
        assert_eq!(
            archive_target(&folders, &locked, Some(personal.id)),
            ArchiveTarget::Unavailable
        );
        let all = folder(3, 1, MailboxRole::All, true);
        assert_eq!(
            archive_target(&[all], &personal, None),
            ArchiveTarget::Unavailable
        );
    }

    #[test]
    fn html_to_plain_text_strips_tags_and_decodes_entities() {
        let html = "<style>p { color: red; }</style><p>Hello &amp; welcome</p><div>Line 2 &lt;3&gt;<br/>Line 3</div>";
        assert_eq!(
            html_to_plain_text(html),
            "Hello & welcome\nLine 2 <3>\nLine 3"
        );
    }
}
