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
use nsh_base::input;
use nsh_core::{
    cache_dir,
    element::{blocking, open_path, open_url, pick_paths, pick_save_path, set_clipboard_text},
    file_dialog::{OpenDialog, SaveDialog},
    prelude::*,
    web_resource::{WebResource, WebResourceRequest},
};

use super::{
    mail_list::{ensure_mail_workspace, reader_handle, split_options},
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
        Message, MoveReceipt, Store, TranslationTarget,
        folders::{ArchiveTarget, archive_target},
        use_preferences, use_store,
    },
    ui::{
        self, CopyDone, CopyState, Icon, PaneSurface, Variant,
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
                    move || nav.show_message_list(),
                )
            }),
            None => assistant(store, nav),
        }))
}

/// The reading pane before a message is chosen: the assistant's greeting,
/// its prompt box and a few starting questions.
fn assistant(_store: Store, nav: Nav) -> AnyElement {
    let prompt = signal(String::new());
    let submitting = move || !prompt.with(|value| value.trim().is_empty());
    let chip = move |key: &'static str| {
        let label = tr(key);
        ui::button(Variant::Outline, label)
            .rounded_full()
            .on_press(move || prompt.set(label()))
    };
    let composer = view()
        .w(percentage(0.92))
        .max_w(px(560.0))
        .rounded(px(18.0))
        .border(ui::HAIRLINE)
        .border_color(move || nsh_base::theme().border)
        .bg(move || nsh_base::theme().card)
        .shadow_sm()
        .p_3()
        .gap_3()
        .child(
            input()
                .multiline(true)
                .value(move || prompt.get())
                .placeholder(move || nsh_core::t!("assistant.input"))
                .on_change(move |next: &str| prompt.set(next.to_owned()))
                .min_h(px(64.0))
                .text_base()
                .text_color(move || nsh_base::theme().foreground)
                .placeholder_color(move || color(nsh_base::theme().muted_foreground)),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(ui::sized_icon_button(
                    ui::ButtonSize::Md,
                    Icon::Paperclip,
                    tr("assistant.attach"),
                ))
                .child(view().flex_1())
                .child(
                    ui::button(Variant::Outline, tr("assistant.title"))
                        .rounded_full()
                        .child(ui::icon(Icon::Sparkles, ui::IconSize::Sm)),
                )
                .child(
                    ui::sized_icon_button(ui::ButtonSize::Md, Icon::ArrowUp, tr("assistant.send"))
                        .rounded_full()
                        .bg(move || {
                            if submitting() {
                                nsh_base::theme().primary
                            } else {
                                nsh_base::theme().muted
                            }
                        })
                        .text_color(move || {
                            if submitting() {
                                nsh_base::theme().primary_foreground
                            } else {
                                nsh_base::theme().muted_foreground
                            }
                        })
                        .disabled(move || !submitting())
                        .on_press(move || {
                            if submitting() {
                                nav.open_compose(ComposeRequest::New);
                            }
                        }),
                ),
        );
    view()
        .flex_1()
        .items_center()
        .justify_center()
        .px_6()
        .child(
            view()
                .items_center()
                .gap_5()
                .max_w(px(620.0))
                .child(
                    view()
                        .size(px(56.0))
                        .items_center()
                        .justify_center()
                        .rounded(px(16.0))
                        .border(ui::HAIRLINE)
                        .border_color(move || nsh_base::theme().border)
                        .child(
                            ui::icon(Icon::Sparkles, ui::IconSize::Lg)
                                .text_color(move || nsh_base::theme().muted_foreground),
                        ),
                )
                .child(
                    text(tr("assistant.placeholder"))
                        .text_size(px(26.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_center()
                        .text_color(move || nsh_base::theme().foreground),
                )
                .child(
                    text(tr("assistant.lead"))
                        .text_sm()
                        .text_center()
                        .max_w(px(470.0))
                        .text_color(move || nsh_base::theme().muted_foreground),
                )
                .child(composer)
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_center()
                        .flex_wrap()
                        .gap_2()
                        .max_w(px(470.0))
                        .children([
                            chip("assistant.chip_today"),
                            chip("assistant.chip_week"),
                            chip("assistant.chip_write"),
                            chip("assistant.chip_notify"),
                        ]),
                ),
        )
        .into_element()
}

/// A reader opened by stable ID, independent of the mailbox's split selection.
pub(super) fn standalone_message_reader(
    store: Store,
    nav: Nav,
    selected: Memo<Option<Rc<MessageSummary>>>,
    id: MessageId,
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

fn selected_message(
    store: Store,
    nav: Nav,
    selected: Memo<Option<Rc<MessageSummary>>>,
    auto_selected: Signal<bool>,
    id: MessageId,
    cid_route: CidRoute,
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
    let open_reply = move || {
        let mut draft = String::new();
        quick_draft.update(|value| draft = std::mem::take(value));
        split.set_quick_draft(id, String::new());
        let text = (!draft.trim().is_empty()).then(|| SharedString::from(draft));
        nav.open_compose(ComposeRequest::Reply(id, text));
    };
    let respond = styled::toolbar_group()
        .child(
            styled::toolbar_button(|| (Icon::Reply, None), tr("mail.reader.reply"))
                .on_press(open_reply),
        )
        .child(
            styled::toolbar_button(|| (Icon::ForwardMail, None), tr("mail.reader.forward"))
                .on_press(move || nav.open_compose(ComposeRequest::Forward(id))),
        );
    let file = styled::toolbar_group()
        .child(when(
            move || matches!(archive(), ArchiveTarget::Move(_) | ArchiveTarget::Choose(_)),
            move || {
                styled::toolbar_button(|| (Icon::Archive, None), tr("mail.reader.archive"))
                    .disabled(busy)
                    .on_press(move || match archive() {
                        ArchiveTarget::Move(to) => start(Action::Archive(to)),
                        ArchiveTarget::Choose(account) => choosing_archive.set(Some(account)),
                        _ => {}
                    })
            },
        ))
        .child(
            styled::toolbar_button(|| (Icon::MoveTo, None), tr("mail.reader.move"))
                .disabled(move || busy() || folders.with(|folders| folders.destinations.is_empty()))
                .on_press(move || moving.set(true)),
        )
        .child(
            styled::delete_button(move || {
                nsh_core::t!(
                    if folders.with(|f| f.source_role == Some(MailboxRole::Trash)) {
                        "mail.reader.delete"
                    } else {
                        "mail.reader.trash"
                    }
                )
            })
            .disabled(move || busy() || deletion().is_none())
            .on_press(move || {
                if let Some(action) = deletion() {
                    start(action);
                }
            }),
        );
    let mark = styled::toolbar_group()
        .child(
            styled::read_button(move || seen.get())
                .disabled(flag_disabled)
                .on_press(move || start(Action::Seen(!seen.get_untracked()))),
        )
        .child(
            styled::star_button(move || starred.get())
                .disabled(flag_disabled)
                .on_press(move || start(Action::Star(!starred.get_untracked()))),
        );
    let translate_now = move || trigger_translate(prefs.translation().target.resolved_code());
    let has_translation = move || translated.with(Option::is_some);
    let (unsubscribe, notices) = actions::notices(store, id, body);
    let reading_options = split_options(ui::trailing_menu(styled::reading_options_trigger()), id)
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
                                    Some(PreviewSnapshot {
                                        name: SharedString::from(safe.name),
                                        size_text: SharedString::from(format_file_size(att.size)),
                                        location: att.location,
                                        index: state.index,
                                        total: state.attachments.len(),
                                        archive_entry: state
                                            .archive_entry
                                            .clone()
                                            .map(SharedString::from),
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
                    move || {
                        if let Some((list, next_idx)) = preview.with_untracked(|cur| {
                            cur.as_ref()
                                .filter(|s| s.index > 0)
                                .map(|s| (s.attachments.clone(), s.index - 1))
                        }) {
                            open_preview(
                                store,
                                extensions,
                                id,
                                list,
                                next_idx,
                                false,
                                preview,
                                part_cache,
                                message_owner,
                            );
                        }
                    },
                    move || {
                        if let Some((list, next_idx)) = preview.with_untracked(|cur| {
                            cur.as_ref()
                                .filter(|s| s.index + 1 < s.attachments.len())
                                .map(|s| (s.attachments.clone(), s.index + 1))
                        }) {
                            open_preview(
                                store,
                                extensions,
                                id,
                                list,
                                next_idx,
                                false,
                                preview,
                                part_cache,
                                message_owner,
                            );
                        }
                    },
                    move || {
                        if let Some((list, idx)) = preview.with_untracked(|cur| {
                            cur.as_ref().map(|s| (s.attachments.clone(), s.index))
                        }) {
                            open_preview(
                                store,
                                extensions,
                                id,
                                list,
                                idx,
                                true,
                                preview,
                                part_cache,
                                message_owner,
                            );
                        }
                    },
                    move |entry_path| {
                        if let Some((list, idx)) = preview.with_untracked(|cur| {
                            cur.as_ref().map(|s| (s.attachments.clone(), s.index))
                        }) {
                            open_archive_entry_preview(
                                store,
                                extensions,
                                id,
                                list,
                                idx,
                                entry_path,
                                preview,
                                part_cache,
                                message_owner,
                            );
                        }
                    },
                    move || {
                        if let Some((list, idx)) = preview.with_untracked(|cur| {
                            cur.as_ref().map(|s| (s.attachments.clone(), s.index))
                        }) {
                            open_preview(
                                store,
                                extensions,
                                id,
                                list,
                                idx,
                                false,
                                preview,
                                part_cache,
                                message_owner,
                            );
                        }
                    },
                    move || {
                        if let Some((list, idx)) = preview.with_untracked(|cur| {
                            cur.as_ref().map(|s| (s.attachments.clone(), s.index))
                        }) {
                            open_preview(
                                store,
                                extensions,
                                id,
                                list,
                                idx,
                                false,
                                preview,
                                part_cache,
                                message_owner,
                            );
                        }
                    },
                    move || {
                        if let Some(att) = preview.with_untracked(|cur| {
                            cur.as_ref().and_then(|s| s.active_attachment().cloned())
                        }) {
                            open_attachment_external(
                                store,
                                extensions,
                                id,
                                att,
                                downloading,
                                part_cache,
                                message_owner,
                            );
                        }
                    },
                    move || {
                        if let Some(att) = preview.with_untracked(|cur| {
                            cur.as_ref().and_then(|s| s.active_attachment().cloned())
                        }) {
                            save_single_attachment(
                                store,
                                extensions,
                                id,
                                att,
                                downloading,
                                part_cache,
                                message_owner,
                            );
                        }
                    },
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
            move || {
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
            },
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

#[derive(Clone, PartialEq)]
struct AttachmentPreviewState {
    attachments: Vec<Attachment>,
    index: usize,
    archive_entry: Option<String>,
    can_load_full: bool,
    security: AttachmentSecurityReport,
    stage: PreviewStage,
    stage_seq: u64,
    request_seq: u64,
}

impl AttachmentPreviewState {
    fn active_attachment(&self) -> Option<&Attachment> {
        self.attachments
            .get(self.index)
            .or_else(|| self.attachments.first())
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
                        false,
                        preview,
                        part_cache,
                        message_owner,
                    );
                },
                move || {
                    save_single_attachment(
                        store,
                        extensions,
                        id,
                        download_att.clone(),
                        downloading,
                        part_cache,
                        message_owner,
                    );
                },
            )
        });
        column = column.child(styled::attachments_section(
            all_attachments.len(),
            total_bytes,
            move || saving_all.get(),
            move || {
                save_all_attachments(
                    store,
                    id,
                    all_attachments.clone(),
                    saving_all,
                    part_cache,
                    message_owner,
                )
            },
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
    force_full: bool,
    preview: Signal<Option<AttachmentPreviewState>>,
    cache: Stored<HashMap<String, Vec<u8>>>,
    owner: Owner,
) {
    let Some(attachment) = attachments.get(index).cloned() else {
        return;
    };
    let seq = preview
        .with_untracked(|cur| cur.as_ref().map_or(0, |s| s.request_seq))
        .wrapping_add(1);
    let meta_report = inspect_attachment_metadata(&attachment);
    let strategy = plan_fetch_strategy(&attachment, force_full);

    if strategy == FetchStrategy::MetadataOnly {
        let mime = attachment.mime_type.clone();
        preview.set(Some(AttachmentPreviewState {
            attachments,
            index,
            archive_entry: None,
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
            archive_entry: None,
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
                state.archive_entry = None;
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
    let seq = preview
        .with_untracked(|cur| cur.as_ref().map_or(0, |s| s.request_seq))
        .wrapping_add(1);
    let archive_kind = match classify_format(&parent, None) {
        AttachmentFormat::Archive { kind } => kind,
        _ => ArchiveFormat::Zip,
    };
    let is_protected = parent.part.0.starts_with("secure:");
    let cache_root = (!is_protected).then(cache_dir).flatten();

    preview.set(Some(AttachmentPreviewState {
        attachments,
        index,
        archive_entry: Some(entry_path.clone()),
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
            let target_path = entry_path.clone();
            let extracted =
                blocking(move || extract_archive_entry(&archive_bytes, archive_kind, &target_path))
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
            let entry_name = entry_path
                .rsplit('/')
                .next()
                .unwrap_or(&entry_path)
                .to_owned();
            let virtual_att = Attachment {
                part: PartId(format!("{}!{entry_path}", parent.part.0)),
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
    let att_for_scan = attachment.clone();
    let bytes_for_scan = bytes.clone();
    let base_report =
        blocking(move || inspect_attachment_bytes(&att_for_scan, &bytes_for_scan, is_partial))
            .await
            .unwrap_or_else(|_| inspect_attachment_metadata(&attachment));

    if !owner.is_live() {
        return;
    }

    let bytes_rc: Rc<[u8]> = Rc::from(bytes.as_slice());
    let inspect_input = AttachmentInspectionInput {
        message_id: message.get(),
        part: SharedString::from(attachment.part.0.clone()),
        name: attachment.name.clone().map(SharedString::from),
        declared_mime: SharedString::from(attachment.mime_type.clone()),
        detected_mime: base_report.detected_mime.clone().map(SharedString::from),
        sha256: base_report.sha256.clone().map(SharedString::from),
        size: attachment.size,
        is_partial,
        bytes: Rc::clone(&bytes_rc),
        action: AttachmentAction::Preview,
    };
    let report = extensions
        .run_security_inspectors(inspect_input, base_report)
        .await;

    if !owner.is_live() {
        return;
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

    let safe_name = sanitize_filename(
        attachment.name.as_deref(),
        &nsh_core::t!("mail.reader.attachment_unnamed"),
    );
    let viewer_ctx = AttachmentViewerContext {
        message_id: message.get(),
        part: SharedString::from(attachment.part.0.clone()),
        name: SharedString::from(safe_name.name),
        mime_type: SharedString::from(attachment.mime_type.clone()),
        detected_mime: report.detected_mime.clone().map(SharedString::from),
        size: attachment.size,
        bytes: bytes_rc,
    };
    let has_custom = extensions
        .attachment_viewers()
        .iter()
        .any(|v| (v.matcher)(&viewer_ctx));
    if has_custom {
        let ctx_for_render = viewer_ctx;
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

    let att_for_parse = attachment.clone();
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

fn save_single_attachment(
    store: Store,
    extensions: Extensions,
    message: MessageId,
    attachment: Attachment,
    downloading: Signal<HashSet<String>>,
    cache: Stored<HashMap<String, Vec<u8>>>,
    owner: Owner,
) {
    let part_key = attachment.part.0.clone();
    if downloading.with_untracked(|set| set.contains(&part_key)) {
        return;
    }
    let unnamed = nsh_core::t!("mail.reader.attachment_unnamed");
    let safe = sanitize_filename(attachment.name.as_deref(), &unnamed);
    downloading.update(|set| {
        set.insert(part_key.clone());
    });
    owner.run(|| {
        spawn(async move {
            let picked = pick_save_path(SaveDialog::new().file_name(&safe.name)).await;
            match picked {
                Ok(Some(dest)) => {
                    match fetch_part_cached(store, message, attachment.part.clone(), cache).await {
                        Ok(bytes) => {
                            let att_scan = attachment.clone();
                            let bytes_scan = bytes.clone();
                            let base = blocking(move || {
                                inspect_attachment_bytes(&att_scan, &bytes_scan, false)
                            })
                            .await
                            .unwrap_or_else(|_| inspect_attachment_metadata(&attachment));
                            let input = AttachmentInspectionInput {
                                message_id: message.get(),
                                part: SharedString::from(attachment.part.0.clone()),
                                name: attachment.name.clone().map(SharedString::from),
                                declared_mime: SharedString::from(attachment.mime_type.clone()),
                                detected_mime: base.detected_mime.clone().map(SharedString::from),
                                sha256: base.sha256.clone().map(SharedString::from),
                                size: attachment.size,
                                is_partial: false,
                                bytes: Rc::from(bytes.as_slice()),
                                action: AttachmentAction::Save,
                            };
                            let report = extensions.run_security_inspectors(input, base).await;
                            let allow_write = match evaluate_action(&report, AttachmentAction::Save)
                            {
                                PolicyDecision::Deny => false,
                                PolicyDecision::Confirm => ui::confirm_destructive(
                                    nsh_core::t!("mail.reader.attachment_security_confirm_title"),
                                    "mail.reader.attachment_security_confirm_body",
                                    "mail.reader.attachment_save_as",
                                )
                                .await
                                .unwrap_or(false),
                                PolicyDecision::Allow | PolicyDecision::Warn => true,
                            };
                            if allow_write {
                                let write_res =
                                    blocking(move || std::fs::write(&dest, &bytes)).await;
                                if let Err(err) = write_res
                                    .map_err(|e| e.to_string())
                                    .and_then(|r| r.map_err(|e| e.to_string()))
                                {
                                    store.report(
                                        "notifications.attachment",
                                        Message::Unavailable(err),
                                    );
                                }
                            }
                        }
                        Err(error) => store.report("notifications.attachment", error),
                    }
                }
                Ok(None) => {}
                Err(error) => store.report("notifications.attachment", Message::Unavailable(error)),
            }
            if owner.is_live() {
                downloading.update(|set| {
                    set.remove(&part_key);
                });
            }
        });
    });
}

fn save_all_attachments(
    store: Store,
    message: MessageId,
    attachments: Vec<Attachment>,
    saving_all: Signal<bool>,
    cache: Stored<HashMap<String, Vec<u8>>>,
    owner: Owner,
) {
    if saving_all.get_untracked() || attachments.is_empty() {
        return;
    }
    saving_all.set(true);
    owner.run(|| {
        spawn(async move {
            let picked = pick_paths(OpenDialog::folders()).await;
            match picked {
                Ok(Some(dirs)) => {
                    if let Some(dir) = dirs.into_iter().next() {
                        let unnamed = nsh_core::t!("mail.reader.attachment_unnamed");
                        for att in attachments {
                            let safe = sanitize_filename(att.name.as_deref(), &unnamed);
                            match fetch_part_cached(store, message, att.part, cache).await {
                                Ok(bytes) => {
                                    let target_dir = dir.clone();
                                    let file_name = safe.name;
                                    let write_res = blocking(move || {
                                        let dest = unique_path(&target_dir, &file_name);
                                        std::fs::write(dest, bytes)
                                    })
                                    .await;
                                    if let Err(err) = write_res
                                        .map_err(|e| e.to_string())
                                        .and_then(|r| r.map_err(|e| e.to_string()))
                                    {
                                        store.report(
                                            "notifications.attachment",
                                            Message::Unavailable(err),
                                        );
                                        break;
                                    }
                                }
                                Err(error) => {
                                    store.report("notifications.attachment", error);
                                    break;
                                }
                            }
                        }
                    }
                }
                Ok(None) => {}
                Err(error) => store.report("notifications.attachment", Message::Unavailable(error)),
            }
            saving_all.try_set(false);
        });
    });
}

fn open_attachment_external(
    store: Store,
    extensions: Extensions,
    message: MessageId,
    attachment: Attachment,
    downloading: Signal<HashSet<String>>,
    cache: Stored<HashMap<String, Vec<u8>>>,
    owner: Owner,
) {
    let part_key = attachment.part.0.clone();
    if downloading.with_untracked(|set| set.contains(&part_key)) {
        return;
    }
    let unnamed = nsh_core::t!("mail.reader.attachment_unnamed");
    let safe = sanitize_filename(attachment.name.as_deref(), &unnamed);
    downloading.update(|set| {
        set.insert(part_key.clone());
    });
    owner.run(|| {
        spawn(async move {
            match fetch_part_cached(store, message, attachment.part.clone(), cache).await {
                Ok(bytes) => {
                    let att_scan = attachment.clone();
                    let bytes_scan = bytes.clone();
                    let base =
                        blocking(move || inspect_attachment_bytes(&att_scan, &bytes_scan, false))
                            .await
                            .unwrap_or_else(|_| inspect_attachment_metadata(&attachment));
                    let input = AttachmentInspectionInput {
                        message_id: message.get(),
                        part: SharedString::from(attachment.part.0.clone()),
                        name: attachment.name.clone().map(SharedString::from),
                        declared_mime: SharedString::from(attachment.mime_type.clone()),
                        detected_mime: base.detected_mime.clone().map(SharedString::from),
                        sha256: base.sha256.clone().map(SharedString::from),
                        size: attachment.size,
                        is_partial: false,
                        bytes: Rc::from(bytes.as_slice()),
                        action: AttachmentAction::OpenExternal,
                    };
                    let report = extensions.run_security_inspectors(input, base).await;
                    let proceed = match evaluate_action(&report, AttachmentAction::OpenExternal) {
                        PolicyDecision::Deny => {
                            store.report(
                                "notifications.attachment",
                                Message::Label("mail.reader.attachment_security_blocked_open"),
                            );
                            false
                        }
                        PolicyDecision::Confirm => ui::confirm_destructive(
                            nsh_core::t!("mail.reader.attachment_security_confirm_title"),
                            "mail.reader.attachment_security_confirm_body",
                            "mail.reader.attachment_security_confirm_action",
                        )
                        .await
                        .unwrap_or(false),
                        PolicyDecision::Allow | PolicyDecision::Warn => true,
                    };
                    if proceed {
                        let file_name = safe.name;
                        let written = blocking(move || -> Result<PathBuf, String> {
                            let dir = std::env::temp_dir()
                                .join("fluxmail-attachments")
                                .join(format!("msg-{}", message.get()));
                            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                            let path = dir.join(file_name);
                            std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
                            Ok(path)
                        })
                        .await
                        .map_err(|e| e.to_string())
                        .and_then(|r| r);
                        match written {
                            Ok(path) => {
                                if let Err(err) = open_path(path).await {
                                    store.report(
                                        "notifications.attachment",
                                        Message::Unavailable(err),
                                    );
                                }
                            }
                            Err(err) => {
                                store.report("notifications.attachment", Message::Unavailable(err));
                            }
                        }
                    }
                }
                Err(error) => store.report("notifications.attachment", error),
            }
            if owner.is_live() {
                downloading.update(|set| {
                    set.remove(&part_key);
                });
            }
        });
    });
}

fn unique_path(dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, ext) = match file_name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() => (s, Some(e)),
        _ => (file_name, None),
    };
    for index in 1u32..=999 {
        let numbered = match ext {
            Some(ext) => format!("{stem} ({index}).{ext}"),
            None => format!("{stem} ({index})"),
        };
        let next = dir.join(numbered);
        if !next.exists() {
            return next;
        }
    }
    candidate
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
        use fluxmail_proto::{KEYWORD_JUNK, KEYWORD_NOT_JUNK, KEYWORD_PHISHING};
        let (to, description) = match self {
            Self::Archive(to) => (to, nsh_core::t!("mail.move.archived")),
            Self::Move(to) => {
                let folder = folders.destinations.iter().find(|f| f.id == to)?;
                let text = match folder.role {
                    MailboxRole::Trash => nsh_core::t!("mail.move.trash"),
                    MailboxRole::Junk => nsh_core::t!("mail.move.spam"),
                    _ => nsh_core::t!(
                        "mail.move.moved",
                        folder = crate::nav::folder_display_name(folder)
                    ),
                };
                (to, text)
            }
            Self::Junk(true) => (folders.junk_target?, nsh_core::t!("mail.move.spam")),
            Self::Junk(false) => (folders.junk_target?, nsh_core::t!("mail.move.restored")),
            Self::ReportPhishing if folders.source_role == Some(MailboxRole::Junk) => {
                (message.mailbox, nsh_core::t!("mail.move.flagged"))
            }
            Self::ReportPhishing => (folders.junk_target?, nsh_core::t!("mail.move.phishing")),
            Self::Seen(_) | Self::Star(_) | Self::Delete => return None,
        };
        let junk_keywords = matches!(self, Self::Junk(_) | Self::ReportPhishing).then(|| {
            [KEYWORD_JUNK, KEYWORD_NOT_JUNK, KEYWORD_PHISHING]
                .into_iter()
                .filter(|key| message.has_keyword(key))
                .map(str::to_owned)
                .collect()
        });
        Some(MoveReceipt {
            message: message.id,
            from: message.mailbox,
            to,
            junk_keywords,
            description,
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
