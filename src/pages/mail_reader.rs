//! The selected message, its body request and the actions that act on it.

mod actions;

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
};

use fluxmail_proto::{
    AccountId, Attachment, AttachmentAction, AttachmentLocation, AttachmentSecurityReport,
    Correspondent, FlagChange, JunkState, Mailbox, MailboxId, MailboxRole, MessageBody, MessageId,
    MessageSummary, PartId, RemoteContentRule, TranslationProvider, TranslationRequest,
};
use nsh_core::{
    cache_dir,
    element::{blocking, open_path, open_url, pick_paths, pick_save_path, set_clipboard_text},
    file_dialog::{OpenDialog, SaveDialog},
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
    attachment_preview::{
        ArchiveFormat, AttachmentFormat, FetchStrategy, classify_format, extract_archive_entry,
        parse_attachment_preview, parse_zip_central_directory_from_tail, plan_fetch_strategy,
    },
    attachment_security::{
        PolicyDecision, evaluate_action, inspect_attachment_bytes, inspect_attachment_metadata,
    },
    commands::{MailTargets, MessageAction, MessageTarget},
    extensions::{
        AttachmentInspectionInput, AttachmentViewerContext, Extensions, MessageContext, SlotId,
        SurfaceId, TranslationPayload, ensure_extensions,
    },
    i18n::tr,
    mail_html_translate::{HtmlTranslationPlan, needs_translation},
    mail_security::{
        BridgeMessage, LinkDecision, LinkWarning, PreparedHtml, attachment_kind,
        build_safe_html_document, clean_invisible_text, count_raw_tracking_pixels,
        decode_cid_request_part, format_file_size, inspect_blocked_content, inspect_link,
        is_dangerous_attachment, parse_bridge_message, sanitize_filename, truncate_source_preview,
        visible_attachments,
    },
    nav::{ComposeRequest, Nav, ensure_nav},
    store::{
        Message, MoveKind, MoveReceipt, Moved, Store, TranslationTarget,
        folders::{ArchiveTarget, archive_target},
        use_preferences, use_store,
    },
    ui::{
        self, CopyDone, CopyState, Icon, PaneSurface,
        reader::{self as styled, AttachmentCardData, PreviewSnapshot, PreviewStage},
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
    let once_remote_html = signal(None::<String>);
    let loading_remote = signal(false);
    let hovered_link = signal(None::<SharedString>);
    let pending_link = signal(None::<(SharedString, Vec<LinkWarning>)>);
    let downloading = signal(HashSet::<String>::new());
    let saving_all = signal(false);
    let preview = signal(None::<AttachmentPreviewState>);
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
    let needs_translate = computed(move || {
        if !prefs.show_translation_button() || !can_translate.get() {
            return false;
        }
        let target_code = prefs.translation().target.resolved_code();
        let body_text = body.with(|b| b.and_then(extract_translatable_text));
        let Some(body_text) = body_text else {
            return false;
        };
        let subject = selected
            .with(|msg| msg.as_ref().map(|m| m.subject.clone()))
            .unwrap_or_default();
        if subject.trim().is_empty() {
            needs_translation(&body_text, &target_code)
        } else {
            let sample = format!("{subject}\n{body_text}");
            needs_translation(&sample, &target_code)
        }
    });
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
                    data.remote_allowed,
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
    let part_cache: Stored<HashMap<String, Vec<u8>>> = stored(HashMap::new());

    let (cid_tx, cid_rx) = async_channel::unbounded::<WebResourceRequest>();
    cid_route.connect(cid_tx);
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
            let cached = part_cache.with(|cache| cache.get(&part_key).cloned());
            let bytes = match cached {
                Some(bytes) => Ok(bytes),
                None => store
                    .attachment(id, PartId(part_key.clone()))
                    .await
                    .inspect(|b| {
                        part_cache.with(|cache| {
                            cache.insert(part_key, b.clone());
                        });
                    }),
            };
            if request.is_cancelled() {
                continue;
            }
            match bytes {
                Ok(bytes) => request.respond(WebResource::new(mime, bytes)),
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
    let moving = signal(false);
    let choosing_archive = signal(None);
    let creating_archive = signal(false);
    let pending = signal(None::<Action>);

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
            match apply(store, id, folders, action, owner).await {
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
            pending.try_set(None);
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
        let subject = selected
            .with_untracked(|msg| msg.as_ref().map(|m| m.subject.clone()))
            .unwrap_or_default();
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

        let seq = translation_seq.get_untracked().wrapping_add(1);
        translation_seq.set(seq);
        translating.set(true);
        let dynamic_provider = untracked(|| extensions.translator(&provider_id));
        // Spawn on the store's root owner so re-rendering `message_notices`
        // (which disposes the banner's dropdown menu owner when `translating`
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
                // Fall back to the built-in free Google Translate provider when no
                // extension overrides the selected provider ID.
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
        });
    });
    let archive = move || folders.with(|f| f.archive);
    let deletion = move || folders.with(FolderActions::deletion);
    let split = ensure_mail_workspace().split;
    let quick_draft = signal(split.quick_draft(id));
    effect(move || {
        let text = quick_draft.get();
        split.set_quick_draft(id, text);
    });
    let answer = move |everyone: bool| {
        let mut draft = String::new();
        quick_draft.update(|value| draft = std::mem::take(value));
        split.set_quick_draft(id, String::new());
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
    // More than one recipient: there is someone else to answer.
    let has_others = computed(move || {
        selected.with(|message| {
            message
                .as_ref()
                .is_some_and(|message| message.to.len() + message.cc.len() > 1)
        })
    });
    if let Some(targets) = use_context::<MailTargets>() {
        targets.add_reader(MessageTarget {
            in_front: Rc::new(in_front),
            label: Rc::new(move |action| match action {
                MessageAction::Reply => Some("mail.reader.reply"),
                MessageAction::ReplyAll => Some("mail.reader.reply_all"),
                MessageAction::Forward => Some("mail.reader.forward"),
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
                MessageAction::Archive => file_away(),
                MessageAction::Move => moving.set(true),
                MessageAction::Delete => delete(),
                MessageAction::ToggleRead => start(Action::Seen(!seen.get_untracked())),
                MessageAction::ToggleStar => start(Action::Star(!starred.get_untracked())),
            }),
        });
    }
    let respond = styled::toolbar_group()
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
    let (unsubscribe, notices) = actions::notices(store, id, body);
    let action_targets: message_actions::Targets = Rc::new(move || {
        selected.with(|message| message.iter().map(|message| (**message).clone()).collect())
    });
    let reading_options = split_options(ui::trailing_menu(styled::reading_options_trigger()), id)
        .child(message_actions::menu(store, action_targets))
        .child(ui::menu_separator())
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
    let inspect = styled::toolbar_group()
        .max_w(percentage(1.0))
        .flex_wrap()
        .child(dynamic(move || {
            folders.with(|f| f.junk_action).map(|junk| {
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
        .child(when(
            move || !is_phishing.get() && folders.with(|f| f.phishing),
            move || {
                styled::toolbar_button(
                    || (Icon::ShieldAlert, None),
                    tr("mail.reader.report_phishing"),
                )
                .disabled(busy)
                .on_press(move || start(Action::ReportPhishing))
            },
        ))
        .child(
            styled::toolbar_button(|| (Icon::Code, None), tr("mail.reader.view_source"))
                .on_press(move || viewing_source.set(true)),
        )
        .child(when(
            move || needs_translate.get() && !translating.get() && !has_translation(),
            move || {
                styled::toolbar_button(|| (Icon::Languages, None), tr("mail.reader.translate"))
                    .on_press(translate_now)
            },
        ))
        .child(reading_options);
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

    view()
        .flex_1()
        .min_h(px(0.0))
        .child(reader_handle(
            styled::toolbar()
                .child(respond)
                .child(file)
                .child(mark)
                .child(inspect)
                .child(extensions.render_slot_with(SlotId::ReaderActions, message_ctx)),
            selected,
            id,
        ))
        .child(when(busy, || ui::loading_banner("mail.reader.moving")))
        // Unkeyed, the next message reuses these native nodes: its HTML loads
        // into the warm WebView instead of a new one (process, data store and
        // a few frames). `styled::message` resets the scroll offset.
        .child(styled::message(
            hovered_link,
            extensions.render_surface_with(SurfaceId::ReaderEnvelope, message_ctx, move || {
                dynamic(move || {
                    envelope.with(|envelope| {
                        envelope
                            .as_ref()
                            .map_or_else(|| view().into_element(), |envelope| envelope.view(store))
                    })
                })
            }),
            view()
                .child(extensions.render_slot_with(SlotId::ReaderHeader, message_ctx))
                .child(notices)
                .child(dynamic(move || {
                    message_notices(
                        store,
                        message_owner,
                        id,
                        body,
                        prepared_html,
                        is_phishing,
                        sender_address,
                        web_unavailable,
                        once_remote_html,
                        loading_remote,
                        inspecting_blocked,
                        translated,
                        show_translated,
                        translating,
                        prefs.translation().target.resolved_code(),
                        trigger_translate,
                        dismiss_translation,
                    )
                })),
            styled::body_slot(
                move || show_loading.get(),
                view()
                    .gap_4()
                    .child(dynamic(move || {
                        message_content(ReaderContentCtx {
                            store,
                            id,
                            body,
                            prepared_html,
                            shows_html,
                            translated,
                            show_translated,
                            web_unavailable,
                            downloading,
                            saving_all,
                            preview,
                            part_cache,
                            message_owner,
                        })
                    }))
                    // Outside the region above: the pane's next message
                    // reconciles onto this web view and only loads its HTML.
                    .child(message_web(MessageWeb {
                        store,
                        nav,
                        id,
                        prepared_html,
                        shows_html,
                        is_phishing,
                        web_unavailable,
                        web_height,
                        web_ready,
                        hovered_link,
                        pending_link,
                        cid_route,
                    })),
            ),
            // Fetch history in parallel, but don't let it flash in the empty
            // body slot and jump down when the first HTML height arrives.
            view()
                .style_when(move || body_loading.get(), |style| style.hidden())
                .child(super::mail_list::conversation(store, nav, id, selected)),
        ))
        .child(extensions.render_slot_with(SlotId::ReaderFooter, message_ctx))
        // The reply field sits on the pane's bottom edge, where notices
        // appear: they keep above it.
        .child(
            view()
                .on_layout(move |bounds: &Bounds<Points>| {
                    keep_notices_clear(bounds.size.height.0);
                })
                .child(extensions.render_surface_with(
                    SurfaceId::ReaderQuickReply,
                    message_ctx,
                    move || styled::quick_reply_bar(quick_draft, open_reply),
                )),
        )
        .child(when(viewing_source, move || {
            message_source_dialog(store, id, move || viewing_source.set(false))
        }))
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
            pending_link.get().map(|(url, warnings)| {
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
        .child(when(
            move || preview.with(Option::is_some),
            move || {
                let actions = AttachmentActions {
                    store,
                    extensions,
                    message: id,
                    downloading,
                    cache: part_cache,
                    owner: message_owner,
                };
                let navigate = move |command| {
                    let next = preview.with_untracked(|cur| {
                        let state = cur.as_ref()?;
                        let (index, request) = state.navigate(command)?;
                        Some((state.attachments.clone(), index, request))
                    });
                    if let Some((list, index, request)) = next {
                        open_preview(
                            store,
                            extensions,
                            id,
                            list,
                            index,
                            request,
                            preview,
                            part_cache,
                            message_owner,
                        );
                    }
                };
                let active_file = move || preview.with_untracked(|cur| cur.as_ref()?.active_file());
                styled::attachment_preview_modal(
                    move || {
                        preview
                            .with(|current| {
                                current.as_ref().and_then(|state| {
                                    let att = state.active_attachment()?;
                                    let safe = sanitize_filename(
                                        att.name.as_deref(),
                                        &nsh_core::t!("mail.reader.attachment_unnamed"),
                                    );
                                    let displayed = state
                                        .extracted
                                        .as_ref()
                                        .map_or(att, |file| &file.attachment);
                                    Some(PreviewSnapshot {
                                        name: SharedString::from(safe.name),
                                        size_text: format_file_size(displayed.size).into(),
                                        location: displayed.location,
                                        index: state.index,
                                        total: state.attachments.len(),
                                        archive_entry: match &state.request {
                                            PreviewRequest::Entry(path) => {
                                                Some(path.clone().into())
                                            }
                                            _ => None,
                                        },
                                        can_load_full: state.can_load_full,
                                        security: state.security.clone(),
                                        stage: state.stage.clone(),
                                    })
                                })
                            })
                            .unwrap_or_else(|| PreviewSnapshot {
                                name: SharedString::default(),
                                size_text: SharedString::default(),
                                location: AttachmentLocation::Remote,
                                index: 0,
                                total: 1,
                                archive_entry: None,
                                can_load_full: false,
                                security: AttachmentSecurityReport::default(),
                                stage: PreviewStage::Loading,
                            })
                    },
                    move || navigate(PreviewCommand::Previous),
                    move || navigate(PreviewCommand::Next),
                    move || navigate(PreviewCommand::Full),
                    move |path| navigate(PreviewCommand::Entry(path)),
                    move || navigate(PreviewCommand::BackToArchive),
                    move || navigate(PreviewCommand::Retry),
                    styled::can_open_files().then_some(move || {
                        if let Some(file) = active_file() {
                            actions.open_external(file);
                        }
                    }),
                    styled::can_save_files().then_some(move || {
                        if let Some(file) = active_file() {
                            actions.save_single(file);
                        }
                    }),
                    move || preview.set(None),
                )
            },
        ))
        .child(dynamic(move || {
            if !inspecting_blocked.get() {
                return None;
            }
            let (raw_html, remote_allowed) = body.with(|body| {
                body.and_then(|b| {
                    let html = b.html.clone().or_else(|| b.safe_html.clone())?;
                    Some((html, b.remote_allowed))
                })
            })?;
            let allow_remote_https = remote_allowed || once_remote_html.with(Option::is_some);
            let items = inspect_blocked_content(&raw_html);
            let (preview_source, truncated) = truncate_source_preview(&raw_html);
            let full_source_for_copy = raw_html;
            Some(
                styled::blocked_content_dialog(
                    items,
                    allow_remote_https,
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
    if let Some(path) = pick_save_path(SaveDialog::new().file_name(&name)).await? {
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

#[derive(Clone, Debug, PartialEq, Eq)]
enum PreviewRequest {
    Automatic,
    Full,
    Entry(String),
}

enum PreviewCommand {
    Previous,
    Next,
    Full,
    Entry(String),
    BackToArchive,
    Retry,
}

#[derive(Clone, PartialEq)]
struct AttachmentPreviewState {
    attachments: Vec<Attachment>,
    index: usize,
    request: PreviewRequest,
    extracted: Option<AttachmentData>,
    can_load_full: bool,
    security: AttachmentSecurityReport,
    stage: PreviewStage,
    stage_seq: u64,
    request_seq: u64,
}

impl AttachmentPreviewState {
    fn active_attachment(&self) -> Option<&Attachment> {
        self.attachments.get(self.index)
    }

    fn active_file(&self) -> Option<AttachmentSource> {
        match self.request {
            PreviewRequest::Entry(_) => self.extracted.clone().map(AttachmentSource::Entry),
            _ => Some(AttachmentSource::Part(self.active_attachment()?.clone())),
        }
    }

    fn navigate(&self, command: PreviewCommand) -> Option<(usize, PreviewRequest)> {
        let next = match command {
            PreviewCommand::Previous => (self.index.checked_sub(1)?, PreviewRequest::Automatic),
            PreviewCommand::Next => (self.index + 1, PreviewRequest::Automatic),
            PreviewCommand::Full => (self.index, PreviewRequest::Full),
            PreviewCommand::Entry(path) => (self.index, PreviewRequest::Entry(path)),
            PreviewCommand::BackToArchive => (self.index, PreviewRequest::Automatic),
            PreviewCommand::Retry => (self.index, self.request.clone()),
        };
        (next.0 < self.attachments.len()).then_some(next)
    }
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
    store: Store,
    id: MessageId,
    body: BodyHandle,
    prepared_html: Memo<Option<Rc<PreparedHtml>>>,
    shows_html: Memo<bool>,
    translated: Signal<Option<Rc<TranslatedMessage>>>,
    show_translated: Signal<bool>,
    web_unavailable: Signal<bool>,
    downloading: Signal<HashSet<String>>,
    saving_all: Signal<bool>,
    preview: Signal<Option<AttachmentPreviewState>>,
    part_cache: Stored<HashMap<String, Vec<u8>>>,
    message_owner: Owner,
}

/// What the message's web view reads and reports to.
struct MessageWeb {
    store: Store,
    nav: Nav,
    id: MessageId,
    prepared_html: Memo<Option<Rc<PreparedHtml>>>,
    shows_html: Memo<bool>,
    is_phishing: Memo<bool>,
    web_unavailable: Signal<bool>,
    web_height: Signal<f32>,
    web_ready: Signal<bool>,
    hovered_link: Signal<Option<SharedString>>,
    pending_link: Signal<Option<(SharedString, Vec<LinkWarning>)>>,
    cid_route: CidRoute,
}

/// The message's HTML, hidden while a fallback or nothing shows. It stays in
/// the tree then too, so the web view outlives plain and loading messages.
/// Without HTML it loads an empty page: a reused web view never shows the
/// previous message under this one's envelope while its body loads.
fn message_web(web: MessageWeb) -> impl IntoElement {
    let MessageWeb {
        store,
        nav,
        id,
        prepared_html,
        shows_html,
        is_phishing,
        web_unavailable,
        web_height,
        web_ready,
        hovered_link,
        pending_link,
        cid_route,
    } = web;
    let extent = signal(0.0_f32);
    let document = move || {
        prepared_html.with(|prepared| {
            prepared
                .as_ref()
                .map_or_else(String::new, |prepared| prepared.document.clone())
        })
    };
    view()
        .style_when(move || !shows_html.get(), |style| style.hidden())
        .child(styled::html_body(
            document,
            extent,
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
                    } => {
                        // A page whose images are still loading only grows.
                        // Until it completes, keep the taller height shown
                        // (a reopened message's last one, a reload's
                        // previous page): shrinking first would pull a
                        // reader already scrolled into it back.
                        let height = if complete {
                            height
                        } else {
                            height.max(web_height.get_untracked())
                        };
                        batch(|| {
                            extent.set(width);
                            web_height.set(height);
                            web_ready.set(true);
                        });
                        if complete {
                            store.remember_body_height(id, height);
                        }
                    }
                    BridgeMessage::Hover(href) => hovered_link.set(href.map(SharedString::from)),
                    BridgeMessage::Link { href, text } => {
                        handle_link_click(
                            &href,
                            &text,
                            is_phishing.get_untracked(),
                            store,
                            nav,
                            pending_link,
                        );
                    }
                }
            },
            move |_: &str| web_unavailable.set(true),
            move |request| cid_route.send(request),
        ))
}

#[expect(
    clippy::too_many_arguments,
    reason = "header notices combine body/security memos with privacy banner interaction signals"
)]
fn message_notices(
    store: Store,
    message_owner: Owner,
    id: MessageId,
    body: BodyHandle,
    prepared_html: Memo<Option<Rc<PreparedHtml>>>,
    is_phishing: Memo<bool>,
    sender_address: Memo<Option<String>>,
    web_unavailable: Signal<bool>,
    once_remote_html: Signal<Option<String>>,
    loading_remote: Signal<bool>,
    inspecting_blocked: Signal<bool>,
    translated: Signal<Option<Rc<TranslatedMessage>>>,
    show_translated: Signal<bool>,
    translating: Signal<bool>,
    default_target_code: String,
    on_retranslate: impl Fn(String) + Copy + 'static,
    on_dismiss_translation: impl Fn() + Copy + 'static,
) -> Option<AnyElement> {
    let mut notices = Vec::<AnyElement>::new();

    if is_phishing.get() {
        notices.push(styled::phishing_banner().into_element());
    }
    let verification = body.with(|body| {
        body.filter(|data| data.id == id && !is_phishing.get())
            .and_then(|data| data.verification_code.as_deref().cloned())
    });
    let mut privacy = None;

    let body_meta = body.with(|b| {
        b.map(|data| {
            (
                data.safe_html.is_some(),
                data.html.is_some() || data.safe_html.is_some(),
                data.remote_allowed,
                data.blocked_remote,
                data.html
                    .as_deref()
                    .map(count_raw_tracking_pixels)
                    .unwrap_or(0),
            )
        })
    });
    if let Some((has_safe_html, can_inspect, remote_allowed, blocked_remote, raw_trackers)) =
        body_meta
    {
        let show_plain = web_unavailable.get() || !has_safe_html;
        let allow_remote_https = remote_allowed || once_remote_html.with(Option::is_some);
        let (stripped_trackers, hidden_images) = prepared_html.with(|p| {
            p.as_ref()
                .map_or((0, 0), |p| (p.trackers_blocked, p.hidden_images_blocked))
        });
        let (effective_blocked, trackers_shown, hidden_shown) = if allow_remote_https {
            (0, stripped_trackers, hidden_images)
        } else {
            (blocked_remote, raw_trackers, 0)
        };

        if !show_plain && (effective_blocked > 0 || trackers_shown > 0 || hidden_shown > 0) {
            let sender = sender_address.get();
            let can_allow = sender.is_some();
            let sender_for_allow = sender;
            privacy = Some(
                styled::remote_content_banner(
                    effective_blocked,
                    trackers_shown,
                    hidden_shown,
                    move || loading_remote.get(),
                    can_allow,
                    can_inspect,
                    move || inspecting_blocked.set(true),
                    move || {
                        if loading_remote.get_untracked() {
                            return;
                        }
                        loading_remote.set(true);
                        // Rebuilding the translation banner must not cancel
                        // this request. Leaving the message still cancels it.
                        message_owner.run(|| {
                            spawn(async move {
                                match store.remote_html(id).await {
                                    Ok(Some(html)) => once_remote_html.set(Some(html)),
                                    Ok(None) => store.report(
                                        "notifications.message_action",
                                        Message::MailOperation,
                                    ),
                                    Err(error) => {
                                        store.report("notifications.message_action", error)
                                    }
                                }
                                loading_remote.set(false);
                            });
                        });
                    },
                    move || {
                        let Some(address) = sender_for_allow.clone() else {
                            return;
                        };
                        if loading_remote.get_untracked() {
                            return;
                        }
                        loading_remote.set(true);
                        store.run_operation(async move {
                            if let Err(error) = store
                                .allow_remote_content(RemoteContentRule::Sender(address))
                                .await
                            {
                                store.report("notifications.message_action", error);
                            }
                            loading_remote.try_set(false);
                        });
                    },
                )
                .into_element(),
            );
        }
    }

    if privacy.is_some() || verification.is_some() {
        notices.push(styled::notice_row(privacy, verification).into_element());
    }

    let is_translating = translating.get();
    let current_translation = translated.get();
    if is_translating || current_translation.is_some() {
        let showing = show_translated.get();
        let target_code = current_translation
            .as_ref()
            .map_or(default_target_code, |t| t.target_code.clone());
        let summary = if is_translating {
            SharedString::from(nsh_core::t!("mail.reader.translating"))
        } else if let Some(item) = &current_translation {
            let target_name = TranslationTarget::display_name(&item.target_code);
            if showing {
                let provider_name = item.provider_label.as_ref();
                match item.detected_source.as_deref() {
                    Some(src) => SharedString::from(nsh_core::t!(
                        "mail.reader.translated_from_to",
                        source = TranslationTarget::display_name(src),
                        target = target_name,
                        provider = provider_name
                    )),
                    None => SharedString::from(nsh_core::t!(
                        "mail.reader.translated_to",
                        target = target_name,
                        provider = provider_name
                    )),
                }
            } else {
                SharedString::from(nsh_core::t!(
                    "mail.reader.original_shown",
                    target = target_name
                ))
            }
        } else {
            SharedString::default()
        };
        notices.push(
            styled::translation_banner(
                is_translating,
                showing,
                summary,
                target_code,
                move || show_translated.update(|s| *s = !*s),
                move |target| on_retranslate(target.resolved_code()),
                on_dismiss_translation,
            )
            .into_element(),
        );
    }

    if notices.is_empty() {
        return None;
    }
    Some(view().gap_2p5().children(notices).into_element())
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

    let visible: Vec<Attachment> =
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
        let all_attachments = visible.clone();
        let store = ctx.store;
        let id = ctx.id;
        let saving_all = ctx.saving_all;
        let part_cache = ctx.part_cache;
        let downloading = ctx.downloading;
        let preview = ctx.preview;
        let message_owner = ctx.message_owner;
        let extensions = ensure_extensions();
        let actions = AttachmentActions {
            store,
            extensions,
            message: id,
            downloading,
            cache: part_cache,
            owner: message_owner,
        };
        let all_for_cards = all_attachments.clone();
        let cards = visible.into_iter().enumerate().map(move |(idx, att)| {
            let unnamed = nsh_core::t!("mail.reader.attachment_unnamed");
            let safe = sanitize_filename(att.name.as_deref(), &unnamed);
            let meta_report = inspect_attachment_metadata(&att);
            let card_data = AttachmentCardData {
                name: SharedString::from(safe.name),
                size_text: SharedString::from(format_file_size(att.size)),
                kind: attachment_kind(&att),
                location: att.location,
                dangerous: is_dangerous_attachment(&att) || meta_report.has_warnings(),
            };
            let part_key = att.part.0.clone();
            let list_for_preview = all_for_cards.clone();
            let download_att = att;
            styled::attachment_card(
                card_data,
                move || downloading.with(|set| set.contains(&part_key)),
                move || {
                    open_preview(
                        store,
                        extensions,
                        id,
                        list_for_preview.clone(),
                        idx,
                        PreviewRequest::Automatic,
                        preview,
                        part_cache,
                        message_owner,
                    );
                },
                styled::can_save_files().then_some(move || {
                    actions.save_single(AttachmentSource::Part(download_att.clone()));
                }),
            )
        });
        column = column.child(styled::attachments_section(
            all_attachments.len(),
            total_bytes,
            move || saving_all.get(),
            styled::can_save_files().then_some(move || {
                actions.save_all_attachments(all_attachments.clone(), saving_all);
            }),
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
    is_phishing: bool,
    store: Store,
    nav: Nav,
    pending_link: Signal<Option<(SharedString, Vec<LinkWarning>)>>,
) {
    match inspect_link(href, display_text, is_phishing) {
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
        LinkDecision::Blocked => {
            store.report(
                "notifications.open_link",
                Message::Label("mail.reader.link_blocked"),
            );
        }
    }
}

async fn fetch_part_cached(
    store: Store,
    message: MessageId,
    part: PartId,
    cache: Stored<HashMap<String, Vec<u8>>>,
) -> Result<Vec<u8>, Message> {
    if let Some(bytes) = cache.with(|map| map.get(&part.0).cloned()) {
        return Ok(bytes);
    }
    let key = part.0.clone();
    let bytes = store.attachment(message, part).await?;
    cache.with(|map| {
        map.insert(key, bytes.clone());
    });
    Ok(bytes)
}

// Closing the modal clears its state but not the message owner's in-flight
// tasks. Reopening must never let an older result supply the active bytes.
fn next_preview_request() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[expect(
    clippy::too_many_arguments,
    reason = "preview loader coordinates store, extensions, message, attachment list, fetch mode, and UI signals"
)]
fn open_preview(
    store: Store,
    extensions: Extensions,
    message: MessageId,
    attachments: Vec<Attachment>,
    index: usize,
    request: PreviewRequest,
    preview: Signal<Option<AttachmentPreviewState>>,
    cache: Stored<HashMap<String, Vec<u8>>>,
    owner: Owner,
) {
    if let PreviewRequest::Entry(path) = request {
        open_archive_entry_preview(
            store,
            extensions,
            message,
            attachments,
            index,
            path,
            preview,
            cache,
            owner,
        );
        return;
    }
    let Some(attachment) = attachments.get(index).cloned() else {
        return;
    };
    let seq = next_preview_request();
    let meta_report = inspect_attachment_metadata(&attachment);
    let strategy = plan_fetch_strategy(&attachment, request == PreviewRequest::Full);

    if strategy == FetchStrategy::MetadataOnly {
        let mime = attachment.mime_type.clone();
        preview.set(Some(AttachmentPreviewState {
            attachments,
            index,
            request,
            extracted: None,
            can_load_full: false,
            security: meta_report,
            stage: PreviewStage::Parsed(Box::new(
                crate::attachment_preview::ParsedPreview::Unsupported { mime },
            )),
            stage_seq: seq,
            request_seq: seq,
        }));
        return;
    }

    let was_open = preview.with_untracked(Option::is_some);
    if !was_open {
        preview.set(Some(AttachmentPreviewState {
            attachments: attachments.clone(),
            index,
            request,
            extracted: None,
            can_load_full: false,
            security: meta_report,
            stage: PreviewStage::Loading,
            request_seq: seq,
            stage_seq: seq,
        }));
    } else {
        // Keep the current stage mounted briefly when switching attachments so
        // fast local/cached loads never flash a Loading spinner; if still pending
        // after 120ms, promote to Loading.
        preview.update(|current| {
            if let Some(state) = current {
                state.attachments = attachments.clone();
                state.index = index;
                state.request = request;
                state.extracted = None;
                state.can_load_full = false;
                state.security = meta_report;
                state.request_seq = seq;
            }
        });
        let loading_preview = preview;
        owner.run(|| {
            spawn(async move {
                timer(std::time::Duration::from_millis(120)).await;
                if !owner.is_live() {
                    return;
                }
                update_preview_if_current(loading_preview, seq, |state| {
                    if state.stage_seq != seq {
                        state.stage = PreviewStage::Loading;
                        state.stage_seq = seq;
                    }
                });
            });
        });
    }

    let is_protected = attachment.part.0.starts_with("secure:");
    let cache_root = (!is_protected).then(cache_dir).flatten();

    owner.run(|| {
        spawn(async move {
            let (fetched, is_partial, zip_tail_only) = match strategy {
                FetchStrategy::PrefixRange(limit) => {
                    let cached_full = cache.with(|map| map.get(&attachment.part.0).cloned());
                    match cached_full {
                        Some(bytes) => (Ok(bytes), false, false),
                        None => {
                            let res = store
                                .attachment_range(message, attachment.part.clone(), 0, limit)
                                .await;
                            let partial = res.as_ref().is_ok_and(|b| {
                                u64::try_from(b.len()).unwrap_or(0) < attachment.size
                            });
                            (res, partial, false)
                        }
                    }
                }
                FetchStrategy::ZipTailRange(window) => {
                    let cached_full = cache.with(|map| map.get(&attachment.part.0).cloned());
                    match cached_full {
                        Some(bytes) => (Ok(bytes), false, false),
                        None => {
                            let offset = attachment.size.saturating_sub(window);
                            let tail_res = store
                                .attachment_range(message, attachment.part.clone(), offset, window)
                                .await;
                            match tail_res {
                                Ok(tail) => (Ok(tail), true, true),
                                Err(_) => (
                                    fetch_part_cached(
                                        store,
                                        message,
                                        attachment.part.clone(),
                                        cache,
                                    )
                                    .await,
                                    false,
                                    false,
                                ),
                            }
                        }
                    }
                }
                FetchStrategy::Full | FetchStrategy::MetadataOnly => (
                    fetch_part_cached(store, message, attachment.part.clone(), cache).await,
                    false,
                    false,
                ),
            };

            if !owner.is_live() {
                return;
            }

            let bytes = match fetched {
                Ok(bytes) => bytes,
                Err(error) => {
                    store.report("notifications.attachment", error);
                    update_preview_if_current(preview, seq, |state| {
                        state.stage = PreviewStage::Failed;
                        state.stage_seq = seq;
                    });
                    return;
                }
            };

            if zip_tail_only {
                if let Some(parsed) = parse_zip_central_directory_from_tail(&bytes, attachment.size)
                {
                    update_preview_if_current(preview, seq, |state| {
                        state.can_load_full = true;
                        state.stage = PreviewStage::Parsed(Box::new(parsed));
                        state.stage_seq = seq;
                    });
                    return;
                }
                match fetch_part_cached(store, message, attachment.part.clone(), cache).await {
                    Ok(full_bytes) => {
                        finish_attachment_preview(
                            extensions, message, attachment, full_bytes, false, cache_root,
                            preview, seq, owner,
                        )
                        .await;
                    }
                    Err(error) => {
                        store.report("notifications.attachment", error);
                        update_preview_if_current(preview, seq, |state| {
                            state.stage = PreviewStage::Failed;
                            state.stage_seq = seq;
                        });
                    }
                }
                return;
            }

            finish_attachment_preview(
                extensions, message, attachment, bytes, is_partial, cache_root, preview, seq, owner,
            )
            .await;
        });
    });
}

#[expect(
    clippy::too_many_arguments,
    reason = "archive entry recursion threads store, extensions, message, attachment list, entry path, and UI signals"
)]
fn open_archive_entry_preview(
    store: Store,
    extensions: Extensions,
    message: MessageId,
    attachments: Vec<Attachment>,
    index: usize,
    entry_path: String,
    preview: Signal<Option<AttachmentPreviewState>>,
    cache: Stored<HashMap<String, Vec<u8>>>,
    owner: Owner,
) {
    let Some(parent) = attachments.get(index).cloned() else {
        return;
    };
    let seq = next_preview_request();
    let archive_kind = match classify_format(&parent, None) {
        AttachmentFormat::Archive { kind } => kind,
        _ => ArchiveFormat::Zip,
    };
    let is_protected = parent.part.0.starts_with("secure:");
    let cache_root = (!is_protected).then(cache_dir).flatten();

    preview.set(Some(AttachmentPreviewState {
        attachments,
        index,
        request: PreviewRequest::Entry(entry_path.clone()),
        extracted: None,
        can_load_full: false,
        security: AttachmentSecurityReport::default(),
        stage: PreviewStage::Loading,
        stage_seq: seq,
        request_seq: seq,
    }));

    owner.run(|| {
        spawn(async move {
            let archive_bytes =
                match fetch_part_cached(store, message, parent.part.clone(), cache).await {
                    Ok(b) => b,
                    Err(error) => {
                        store.report("notifications.attachment", error);
                        update_preview_if_current(preview, seq, |state| {
                            state.stage = PreviewStage::Failed;
                            state.stage_seq = seq;
                        });
                        return;
                    }
                };
            let entry_name = entry_path
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or_default()
                .to_owned();
            let part = PartId(format!("{}!{entry_path}", parent.part.0));
            let extracted =
                blocking(move || extract_archive_entry(&archive_bytes, archive_kind, &entry_path))
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r);
            if !owner.is_live() {
                return;
            }
            let entry_bytes = match extracted {
                Ok(b) => b,
                Err(err) => {
                    store.report("notifications.attachment", Message::Unavailable(err));
                    update_preview_if_current(preview, seq, |state| {
                        state.stage = PreviewStage::Failed;
                        state.stage_seq = seq;
                    });
                    return;
                }
            };
            let virtual_att = Attachment {
                part,
                name: Some(entry_name),
                mime_type: "application/octet-stream".to_owned(),
                size: u64::try_from(entry_bytes.len()).unwrap_or(u64::MAX),
                content_id: None,
                inline: false,
                location: AttachmentLocation::Cached,
            };
            finish_attachment_preview(
                extensions,
                message,
                virtual_att,
                entry_bytes,
                false,
                cache_root,
                preview,
                seq,
                owner,
            )
            .await;
        });
    });
}

#[expect(
    clippy::too_many_arguments,
    reason = "finalizes static + plugin security inspection and renders either plugin viewer or built-in parser"
)]
async fn finish_attachment_preview(
    extensions: Extensions,
    message: MessageId,
    attachment: Attachment,
    bytes: Vec<u8>,
    is_partial: bool,
    cache_root: Option<PathBuf>,
    preview: Signal<Option<AttachmentPreviewState>>,
    seq: u64,
    owner: Owner,
) {
    let data = AttachmentData {
        attachment,
        bytes: Arc::new(bytes),
    };
    let report = match data
        .inspect(extensions, message, AttachmentAction::Preview, is_partial)
        .await
    {
        Ok(report) => report,
        Err(error) => {
            log::warn!("attachment preview inspection failed: {error:?}");
            update_preview_if_current(preview, seq, |state| {
                state.stage = PreviewStage::Failed;
                state.stage_seq = seq;
            });
            return;
        }
    };
    let attachment = &data.attachment;

    if !owner.is_live() {
        return;
    }

    // Keep extracted bytes only for this entry and this preview request. An
    // entry's synthetic part id must never reach the message-part backend.
    if preview.with_untracked(|cur| {
        cur.as_ref().is_some_and(|state| {
            state.request_seq == seq && matches!(state.request, PreviewRequest::Entry(_))
        })
    }) {
        update_preview_if_current(preview, seq, |state| state.extracted = Some(data.clone()));
    }

    if evaluate_action(&report, AttachmentAction::Preview) == PolicyDecision::Deny {
        let reason = report
            .findings
            .first()
            .map(|f| SharedString::from(f.summary.clone()))
            .unwrap_or_else(|| {
                SharedString::from(nsh_core::t!(
                    "mail.reader.attachment_security_blocked_preview"
                ))
            });
        update_preview_if_current(preview, seq, |state| {
            state.security = report;
            state.can_load_full = false;
            state.stage = PreviewStage::Blocked { reason };
            state.stage_seq = seq;
        });
        return;
    }

    let viewers = extensions.attachment_viewers();
    if !viewers.is_empty() {
        let safe_name = sanitize_filename(
            attachment.name.as_deref(),
            &nsh_core::t!("mail.reader.attachment_unnamed"),
        );
        let ctx_for_render = AttachmentViewerContext {
            message_id: message.get(),
            part: SharedString::from(attachment.part.0.clone()),
            name: SharedString::from(safe_name.name),
            mime_type: SharedString::from(attachment.mime_type.clone()),
            detected_mime: report.detected_mime.clone().map(SharedString::from),
            size: attachment.size,
            bytes: Rc::from(data.bytes.as_slice()),
        };
        if viewers.iter().any(|v| (v.matcher)(&ctx_for_render)) {
            update_preview_if_current(preview, seq, |state| {
                state.security = report;
                state.can_load_full = is_partial;
                state.stage = PreviewStage::Custom(Rc::new(move || {
                    extensions
                        .render_attachment_viewer(&ctx_for_render)
                        .unwrap_or_else(|| view().into_element())
                }));
                state.stage_seq = seq;
            });
            return;
        }
    }

    let att_for_parse = attachment.clone();
    let bytes = data.bytes;
    let parsed = blocking(move || {
        parse_attachment_preview(&att_for_parse, &bytes, is_partial, cache_root.as_deref())
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r);

    if !owner.is_live() {
        return;
    }

    match parsed {
        Ok(parsed) => {
            update_preview_if_current(preview, seq, |state| {
                state.security = report;
                state.can_load_full = is_partial;
                state.stage = PreviewStage::Parsed(Box::new(parsed));
                state.stage_seq = seq;
            });
        }
        Err(err) => {
            log::warn!("attachment preview parse failed: {err}");
            update_preview_if_current(preview, seq, |state| {
                state.security = report;
                state.can_load_full = is_partial;
                state.stage = PreviewStage::Parsed(Box::new(
                    crate::attachment_preview::ParsedPreview::Unsupported {
                        mime: attachment.mime_type.clone(),
                    },
                ));
                state.stage_seq = seq;
            });
        }
    }
}

fn update_preview_if_current(
    preview: Signal<Option<AttachmentPreviewState>>,
    seq: u64,
    f: impl FnOnce(&mut AttachmentPreviewState),
) {
    preview.update(|current| {
        if let Some(state) = current
            && state.request_seq == seq
        {
            f(state);
        }
    });
}

/// A real MIME part can be fetched on demand. An extracted entry is already
/// complete; its synthetic part id is only for viewers and inspectors.
enum AttachmentSource {
    Part(Attachment),
    Entry(AttachmentData),
}

impl AttachmentSource {
    fn attachment(&self) -> &Attachment {
        match self {
            Self::Part(attachment) => attachment,
            Self::Entry(data) => &data.attachment,
        }
    }
}

#[derive(Clone, PartialEq)]
struct AttachmentData {
    attachment: Attachment,
    bytes: Arc<Vec<u8>>,
}

impl AttachmentData {
    async fn inspect(
        &self,
        extensions: Extensions,
        message: MessageId,
        action: AttachmentAction,
        is_partial: bool,
    ) -> Result<AttachmentSecurityReport, Message> {
        let attachment = self.attachment.clone();
        let bytes = Arc::clone(&self.bytes);
        let base = blocking(move || inspect_attachment_bytes(&attachment, &bytes, is_partial))
            .await
            .map_err(|error| Message::Internal(error.to_string()))?;
        if extensions.security_inspectors().is_empty() {
            return Ok(base);
        }
        let input = AttachmentInspectionInput {
            message_id: message.get(),
            part: self.attachment.part.0.clone().into(),
            name: self.attachment.name.clone().map(SharedString::from),
            declared_mime: self.attachment.mime_type.clone().into(),
            detected_mime: base.detected_mime.clone().map(SharedString::from),
            sha256: base.sha256.clone().map(SharedString::from),
            size: self.attachment.size,
            is_partial,
            bytes: Rc::from(self.bytes.as_slice()),
            action,
        };
        Ok(extensions.run_security_inspectors(input, base).await)
    }
}

#[derive(Clone, Copy)]
struct AttachmentActions {
    store: Store,
    extensions: Extensions,
    message: MessageId,
    downloading: Signal<HashSet<String>>,
    cache: Stored<HashMap<String, Vec<u8>>>,
    owner: Owner,
}

impl AttachmentActions {
    fn run(self, part: String, action: impl Future<Output = Result<(), Message>> + 'static) {
        if self.downloading.with_untracked(|set| set.contains(&part)) {
            return;
        }
        self.downloading.update(|set| {
            set.insert(part.clone());
        });
        self.owner.run(|| {
            spawn(async move {
                if let Err(error) = action.await {
                    self.store.report("notifications.attachment", error);
                }
                if self.owner.is_live() {
                    self.downloading.update(|set| {
                        set.remove(&part);
                    });
                }
            });
        });
    }

    async fn load(self, source: AttachmentSource) -> Result<AttachmentData, Message> {
        match source {
            AttachmentSource::Entry(data) => Ok(data),
            AttachmentSource::Part(attachment) => {
                let bytes = fetch_part_cached(
                    self.store,
                    self.message,
                    attachment.part.clone(),
                    self.cache,
                )
                .await?;
                Ok(AttachmentData {
                    attachment,
                    bytes: Arc::new(bytes),
                })
            }
        }
    }

    async fn policy(
        self,
        data: &AttachmentData,
        action: AttachmentAction,
    ) -> Result<PolicyDecision, Message> {
        let report = data
            .inspect(self.extensions, self.message, action, false)
            .await?;
        Ok(evaluate_action(&report, action))
    }

    fn save_single(self, source: AttachmentSource) {
        self.run(source.attachment().part.0.clone(), async move {
            let name = attachment_filename(source.attachment());
            let Some(dest) = pick_save_path(SaveDialog::new().file_name(&name))
                .await
                .map_err(Message::Unavailable)?
            else {
                return Ok(());
            };
            let data = self.load(source).await?;
            match self.policy(&data, AttachmentAction::Save).await? {
                PolicyDecision::Deny => {
                    return Err(Message::Label(
                        "mail.reader.attachment_security_blocked_save",
                    ));
                }
                PolicyDecision::Confirm if !confirm_save(&name, 1).await? => return Ok(()),
                _ => {}
            }
            let saved_name = dest
                .file_name()
                .and_then(|name| name.to_str())
                .map_or(name, str::to_owned);
            blocking(move || std::fs::write(dest, data.bytes.as_slice()))
                .await
                .map_err(|e| Message::Internal(e.to_string()))?
                .map_err(|e| Message::Unavailable(e.to_string()))?;
            self.store.notifications().done(nsh_core::t!(
                "mail.reader.attachment_saved",
                name = saved_name
            ));
            Ok(())
        });
    }

    fn open_external(self, source: AttachmentSource) {
        self.run(source.attachment().part.0.clone(), async move {
            let data = self.load(source).await?;
            match self.policy(&data, AttachmentAction::OpenExternal).await? {
                PolicyDecision::Deny => {
                    return Err(Message::Label(
                        "mail.reader.attachment_security_blocked_open",
                    ));
                }
                PolicyDecision::Confirm => {
                    if !ui::confirm_destructive(
                        nsh_core::t!("mail.reader.attachment_security_confirm_title"),
                        "mail.reader.attachment_security_confirm_body",
                        "mail.reader.attachment_security_confirm_action",
                    )
                    .await?
                    {
                        return Ok(());
                    }
                }
                PolicyDecision::Allow | PolicyDecision::Warn => {}
            }
            let file_name = attachment_filename(&data.attachment);
            let message = self.message;
            let path = blocking(move || {
                let dir = std::env::temp_dir()
                    .join("fluxmail-attachments")
                    .join(format!("msg-{}", message.get()));
                std::fs::create_dir_all(&dir)?;
                write_unique(&dir, &file_name, &data.bytes)
            })
            .await
            .map_err(|e| Message::Internal(e.to_string()))?
            .map_err(|e| Message::Unavailable(e.to_string()))?;
            open_path(path).await.map_err(Message::Unavailable)
        });
    }

    fn save_all_attachments(self, attachments: Vec<Attachment>, saving_all: Signal<bool>) {
        if saving_all.get_untracked() || attachments.is_empty() {
            return;
        }
        saving_all.set(true);
        self.owner.run(|| {
            spawn(async move {
                match pick_paths(OpenDialog::folders()).await {
                    Ok(Some(dirs)) => {
                        if let Some(dir) = dirs.into_iter().next() {
                            self.save_to_folder(dir, attachments).await;
                        }
                    }
                    Ok(None) => {}
                    Err(error) => self
                        .store
                        .report("notifications.attachment", Message::Unavailable(error)),
                }
                saving_all.try_set(false);
            });
        });
    }

    async fn save_to_folder(self, dir: PathBuf, attachments: Vec<Attachment>) {
        let total = attachments.len();
        let mut saved = 0;
        let mut pending = Vec::new();
        for attachment in attachments {
            // Do not retain every file in the preview cache for a bulk export.
            let bytes = match self.cache.with(|map| map.get(&attachment.part.0).cloned()) {
                Some(bytes) => bytes,
                None => match self
                    .store
                    .attachment(self.message, attachment.part.clone())
                    .await
                {
                    Ok(bytes) => bytes,
                    Err(_) => continue,
                },
            };
            let data = AttachmentData {
                attachment,
                bytes: Arc::new(bytes),
            };
            match self.policy(&data, AttachmentAction::Save).await {
                Ok(PolicyDecision::Deny) | Err(_) => continue,
                Ok(PolicyDecision::Confirm) => pending.push(data),
                Ok(PolicyDecision::Allow | PolicyDecision::Warn) => {
                    saved += usize::from(save_in_folder(&dir, data).await);
                }
            }
        }
        if let Some(first) = pending.first() {
            match confirm_save(&attachment_filename(&first.attachment), pending.len()).await {
                Ok(true) => {
                    for data in pending {
                        saved += usize::from(save_in_folder(&dir, data).await);
                    }
                }
                Ok(false) => {}
                Err(error) => self.store.report("notifications.attachment", error),
            }
        }
        if saved == total {
            let text = if total == 1 {
                nsh_core::t!("mail.reader.attachment_saved_one")
            } else {
                nsh_core::t!("mail.reader.attachment_saved_all", count = saved)
            };
            self.store.notifications().done(text);
        } else {
            self.store.report(
                "notifications.attachment",
                Message::Invalid(nsh_core::t!(
                    "mail.reader.attachment_saved_partial",
                    saved = saved,
                    total = total
                )),
            );
        }
    }
}

fn attachment_filename(attachment: &Attachment) -> String {
    sanitize_filename(
        attachment.name.as_deref(),
        &nsh_core::t!("mail.reader.attachment_unnamed"),
    )
    .name
}

async fn confirm_save(name: &str, count: usize) -> Result<bool, Message> {
    let title = if count == 1 {
        nsh_core::t!("mail.reader.attachment_security_save_title", name = name)
    } else {
        nsh_core::t!("mail.reader.attachment_security_save_many", count = count)
    };
    ui::confirm_destructive(
        title,
        "mail.reader.attachment_security_save_body",
        "mail.reader.attachment_security_save_action",
    )
    .await
}

async fn save_in_folder(dir: &Path, data: AttachmentData) -> bool {
    let dir = dir.to_owned();
    let name = attachment_filename(&data.attachment);
    blocking(move || write_unique(&dir, &name, &data.bytes))
        .await
        .is_ok_and(|result| result.is_ok())
}

/// Reserve the name atomically. A collision must never replace another file
/// (including one already counted as saved).
fn write_unique(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::Write;

    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() => (s, Some(e)),
        _ => (name, None),
    };
    let mut path = dir.join(name);
    for index in 1_u32..=u32::MAX {
        match std::fs::File::create_new(&path) {
            Ok(mut file) => {
                file.write_all(bytes)?;
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                path.set_file_name(match ext {
                    Some(ext) => format!("{stem} ({index}).{ext}"),
                    None => format!("{stem} ({index})"),
                });
            }
            Err(error) => return Err(error),
        }
    }
    Err(std::io::ErrorKind::AlreadyExists.into())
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
}

#[derive(PartialEq)]
struct Envelope {
    subject: Option<SharedString>,
    sender: Option<Correspondent>,
    /// The folder of the message, whose being junk hides the logo.
    mailbox: MailboxId,
    /// The sender may show their domain's logo: they are the message's own
    /// `From` (not a claim inside it) and the message is not marked junk.
    logo: bool,
    to: Vec<Correspondent>,
    cc: Vec<Correspondent>,
    bcc: Option<SharedString>,
    reply_to: Option<SharedString>,
    date: Option<SharedString>,
}

impl Envelope {
    fn new(message: &MessageSummary, body: Option<&Body>) -> Self {
        let protected = body.and_then(|body| body.protected_headers.as_deref());
        let subject = protected
            .and_then(|headers| headers.subject.as_deref())
            .unwrap_or(&message.subject);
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
            logo: from.is_some_and(|from| {
                message
                    .from
                    .as_ref()
                    .is_some_and(|own| own.address.eq_ignore_ascii_case(&from.address))
            }) && message.junk_state() != JunkState::Junk,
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

    fn view(&self, store: Store) -> AnyElement {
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
        let picture = {
            let address = self.sender.as_ref().map(|from| from.address.clone());
            let (mailbox, logo) = (self.mailbox, self.logo);
            let prefs = use_preferences();
            move || {
                let address = address.as_deref()?;
                store.avatar(
                    address,
                    logo && !store.is_junk_folder(mailbox),
                    prefs.site_icons(),
                )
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

/// True if the command moved or removed the message.
async fn apply(
    store: Store,
    id: MessageId,
    folders: Memo<FolderActions>,
    action: Action,
    owner: Owner,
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
            store.delete_message(id, true).await?;
            Ok(true)
        }
        Action::Junk(junk) => {
            store.mark_junk(id, junk).await?;
            Ok(true)
        }
        Action::ReportPhishing => {
            let moves = folders.with_untracked(|f| f.source_role != Some(MailboxRole::Junk));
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

    #[test]
    fn retry_repeats_full_download_or_entry_without_exposing_the_archive() {
        let mut state = AttachmentPreviewState {
            attachments: vec![Attachment {
                part: PartId("2".into()),
                name: Some("bundle.zip".into()),
                mime_type: "application/zip".into(),
                size: 2_000_000,
                content_id: None,
                inline: false,
                location: AttachmentLocation::Remote,
            }],
            index: 0,
            request: PreviewRequest::Full,
            extracted: None,
            can_load_full: false,
            security: AttachmentSecurityReport::default(),
            stage: PreviewStage::Failed,
            stage_seq: 1,
            request_seq: 1,
        };
        assert_eq!(
            state.navigate(PreviewCommand::Retry),
            Some((0, PreviewRequest::Full))
        );
        state.request = PreviewRequest::Entry("reports/march.txt".into());
        assert_eq!(
            state.navigate(PreviewCommand::Retry),
            Some((0, PreviewRequest::Entry("reports/march.txt".into())))
        );
        assert!(state.active_file().is_none());
        assert_eq!(
            state.navigate(PreviewCommand::BackToArchive),
            Some((0, PreviewRequest::Automatic))
        );
    }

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
