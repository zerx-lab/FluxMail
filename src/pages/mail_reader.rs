//! The selected message, its body request and the actions that act on it.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
};

use fluxmail_proto::{
    AccountId, Attachment, Correspondent, FlagChange, Mailbox, MailboxId, MailboxRole, MessageBody,
    MessageId, MessageSummary, PartId, ProtectedHeaders, RemoteContentRule,
};
use nsh_core::{
    element::{blocking, open_path, open_url, pick_paths, pick_save_path, set_clipboard_text},
    file_dialog::{OpenDialog, SaveDialog},
    prelude::*,
    web_resource::{WebResource, WebResourceRequest},
};

use super::mail_list::ensure_mail_workspace;
use crate::{
    extensions::{MessageContext, SlotId, SurfaceId, ensure_extensions},
    i18n::tr,
    mail_security::{
        BridgeMessage, LinkDecision, LinkWarning, MAX_TEXT_PREVIEW_BYTES, PreparedHtml,
        attachment_kind, build_safe_html_document, clean_invisible_text, count_raw_tracking_pixels,
        decode_cid_request_part, format_file_size, inspect_blocked_content, inspect_link,
        is_dangerous_attachment, is_previewable_image, is_previewable_text, parse_bridge_message,
        sanitize_filename, truncate_source_preview, visible_attachments,
    },
    nav::{ComposeRequest, Nav, ensure_nav},
    store::{Message, Store, use_store},
    ui::{
        self, CopyDone, CopyState, Icon, PaneSurface,
        reader::{self as styled, AttachmentCardData, PreviewContent},
    },
};

/// Standalone hot-swappable message reader column surface.
pub(crate) fn mail_reader_surface() -> AnyElement {
    let store = use_store();
    let nav = ensure_nav();
    let ws = ensure_mail_workspace();
    ensure_extensions()
        .render_surface(SurfaceId::MAIL_READER, move || {
            reader(store, nav, ws.selected)
        })
        .into_element()
}

fn reader(store: Store, nav: Nav, selected: Memo<Option<Rc<MessageSummary>>>) -> AnyElement {
    // Flag updates and list refreshes can replace the summary for the same ID.
    // Only a different ID may dispose the body request and reset its scroll.
    let id = computed(move || selected.with(|message| message.as_ref().map(|message| message.id)));
    ui::pane(PaneSurface::Reader, tr("mail.message"))
        .untitled()
        .back("nav.back", move || nav.show_message_list())
        .content(dynamic(move || match id.get() {
            Some(id) => untracked(|| selected_message(store, nav, selected, id)),
            None => ui::pane_placeholder(
                Icon::MailOpen,
                tr("mail.no_selection"),
                tr("mail.no_selection_hint"),
            )
            .into_element(),
        }))
}

fn selected_message(
    store: Store,
    nav: Nav,
    selected: Memo<Option<Rc<MessageSummary>>>,
    id: MessageId,
) -> AnyElement {
    let body = resource(
        move || Some((id, store.remote_rules_revision())),
        move |(id, _), _| async move {
            let result = store.body(id).await.and_then(|body| {
                if body.id == id {
                    Ok(Body::from(body))
                } else {
                    Err(Message::MailOperation)
                }
            });
            if let Err(error) = &result {
                store.report("mail.reader.failed", error.clone());
            }
            result
        },
    );
    let plain_mode = signal(false);
    let web_unavailable = signal(false);
    let web_height = signal(260.0_f32);
    let web_ready = signal(false);
    let once_remote_html = signal(None::<String>);
    let loading_remote = signal(false);
    let hovered_link = signal(None::<SharedString>);
    let pending_link = signal(None::<(SharedString, Vec<LinkWarning>)>);
    let downloading = signal(HashSet::<String>::new());
    let saving_all = signal(false);
    let preview = signal(None::<AttachmentPreviewState>);
    let inspecting_blocked = signal(false);
    let prepared_html = computed(move || {
        let once_html = once_remote_html.get();
        let colors = styled::reader_theme();
        body.with(|body| {
            let body_data = body?;
            let allow_remote_https = body_data.remote_allowed || once_html.is_some();
            let active_html = once_html.as_deref().or(body_data.safe_html.as_deref())?;
            Some(build_safe_html_document(
                active_html,
                &body_data.attachments,
                allow_remote_https,
                colors,
            ))
        })
    });
    let body_loading = computed(move || {
        if body.loading() {
            return true;
        }
        if body.with_error(|error| error.is_some()) {
            return false;
        }
        let expects_html =
            !plain_mode.get() && !web_unavailable.get() && prepared_html.with(Option::is_some);
        expects_html && !web_ready.get()
    });
    let part_cache: Stored<HashMap<String, Vec<u8>>> = stored(HashMap::new());

    let (cid_tx, cid_rx) = async_channel::unbounded::<WebResourceRequest>();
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
    let envelope = computed(move || {
        body.with(|body| {
            selected.with(|message| message.as_ref().map(|message| Envelope::new(message, body)))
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
                .and_then(|b| b.protected.as_deref())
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
    let has_html =
        computed(move || body.with(|body| body.is_some_and(|body| body.safe_html.is_some())));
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
                FolderActions::new(store.mailboxes(), account, source)
            })
    });
    let moving = signal(false);
    let pending = signal(None::<Action>);

    // Wait for the menu or picker to close before dispatch. Once started,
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
        let owner = Owner::current();
        store.run_operation(async move {
            match apply(store, id, folders, action, owner).await {
                Ok(true) if owner.is_live() => nav.show_message_list(),
                Ok(_) => {}
                Err(error) => store.report("notifications.message_action", error),
            }
            pending.try_set(None);
        });
    });
    let busy = move || pending.with(Option::is_some);
    let flag_disabled = move || busy() || !folders.with(|folders| folders.flags);
    let start = move |action| {
        if pending.with_untracked(Option::is_none) {
            pending.set(Some(action));
        }
    };
    // Opening an unread message reads it, as Mail does; the toolbar's
    // button marks it unread again.
    if !seen.get_untracked() && folders.with_untracked(|folders| folders.flags) {
        store.run_operation(async move {
            let read = FlagChange {
                seen: Some(true),
                ..FlagChange::default()
            };
            if let Err(error) = store.set_flags(id, read).await {
                store.report("notifications.message_action", error);
            }
        });
    }
    let archive = move || folders.with(FolderActions::archive);
    let trash = move || folders.with(|folders| folders.destination(MailboxRole::Trash));
    let menu_open = signal(false);
    let actions = ui::trailing_menu(styled::actions_trigger(move || menu_open.get()))
        .on_open(move || menu_open.set(true))
        .on_close(move || menu_open.set(false))
        .child(when(has_html, move || {
            ui::menu_item(
                Some(Icon::Code),
                move || {
                    if plain_mode.get() {
                        nsh_core::t!("mail.reader.view_html")
                    } else {
                        nsh_core::t!("mail.reader.view_plain")
                    }
                },
                move || plain_mode.update(|mode| *mode = !*mode),
            )
        }))
        .child(
            ui::menu_item(
                Some(Icon::ShieldAlert),
                tr("mail.reader.report_phishing"),
                move || start(Action::ReportPhishing),
            )
            .disabled(move || busy() || is_phishing.get()),
        )
        .child(
            ui::menu_item(Some(Icon::MoveTo), tr("mail.reader.move"), move || {
                moving.set(true)
            })
            .disabled(move || busy() || folders.with(|folders| folders.destinations.is_empty())),
        )
        .child(when(
            move || folders.with(FolderActions::permanent_delete),
            move || {
                ui::danger_menu_item(
                    Some(Icon::Trash),
                    tr("mail.reader.delete_menu"),
                    move || {
                        start(Action::Delete);
                    },
                )
                .disabled(busy)
            },
        ));
    let respond = styled::toolbar_group()
        .child(
            styled::toolbar_button(|| (Icon::Reply, None), tr("mail.reader.reply"))
                .on_press(move || nav.open_compose(ComposeRequest::Reply(id, None))),
        )
        .child(
            styled::toolbar_button(|| (Icon::ForwardMail, None), tr("mail.reader.forward"))
                .on_press(move || nav.open_compose(ComposeRequest::Forward(id))),
        );
    let file = styled::toolbar_group()
        .child(
            styled::toolbar_button(|| (Icon::Archive, None), tr("mail.reader.archive"))
                .disabled(move || busy() || archive().is_none())
                .on_press(move || {
                    if let Some(to) = archive() {
                        start(Action::Move(to));
                    }
                }),
        )
        .child(
            styled::toolbar_button(|| (Icon::Trash, None), tr("mail.reader.trash"))
                .disabled(move || busy() || trash().is_none())
                .on_press(move || {
                    if let Some(to) = trash() {
                        start(Action::Move(to));
                    }
                }),
        );
    let mark = styled::toolbar_group()
        .child(
            styled::toolbar_button(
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
            styled::toolbar_button(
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
        );
    let extensions = ensure_extensions();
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
    let trailing = styled::toolbar_group()
        .child(extensions.render_slot_with(SlotId::ReaderActions, message_ctx))
        .child(actions);
    let quick_draft = signal(String::new());
    let send_quick = move || {
        let text = quick_draft.with_untracked(|value| {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| SharedString::from(trimmed.to_owned()))
        });
        quick_draft.set(String::new());
        nav.open_compose(ComposeRequest::Reply(id, text));
    };
    let keep_notices_clear = store.notifications().pin_bottom_bar();

    view()
        .flex_1()
        .min_h(px(0.0))
        .child(styled::toolbar(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(respond)
                .child(file)
                .child(mark),
            trailing,
        ))
        .child(when(busy, || ui::loading_banner("mail.reader.moving")))
        .child(styled::message(
            dynamic(move || {
                envelope.with(|envelope| {
                    envelope
                        .as_ref()
                        .map_or_else(|| view().into_element(), Envelope::view)
                })
            }),
            view()
                .child(extensions.render_slot_with(SlotId::ReaderHeader, message_ctx))
                .child(dynamic(move || {
                    message_notices(
                        store,
                        id,
                        body,
                        prepared_html,
                        is_phishing,
                        sender_address,
                        plain_mode,
                        web_unavailable,
                        once_remote_html,
                        loading_remote,
                        inspecting_blocked,
                    )
                })),
            styled::body_slot(
                move || body_loading.get(),
                dynamic(move || {
                    message_content(ReaderContentCtx {
                        store,
                        id,
                        body,
                        prepared_html,
                        nav,
                        is_phishing,
                        plain_mode,
                        web_unavailable,
                        web_height,
                        web_ready,
                        hovered_link,
                        pending_link,
                        downloading,
                        saving_all,
                        preview,
                        part_cache,
                        cid_tx: cid_tx.clone(),
                    })
                }),
            ),
        ))
        .child(extensions.render_slot_with(SlotId::ReaderFooter, message_ctx))
        .child(styled::link_hover_bar(hovered_link))
        // The reply field sits on the pane's bottom edge, where notices
        // appear: they keep above it.
        .child(
            view()
                .on_layout(move |bounds: &Bounds<Points>| {
                    keep_notices_clear(bounds.size.height.0);
                })
                .child(styled::quick_reply_bar(quick_draft, send_quick)),
        )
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
                        spawn(async move {
                            if !open_url(target).await {
                                store.report("notifications.open_link", Message::MailOperation);
                            }
                        });
                    },
                    move || pending_link.set(None),
                )
                .into_element()
            })
        }))
        .child(dynamic(move || {
            preview.get().map(|state| {
                let attachment = state.attachment.clone();
                let safe = sanitize_filename(
                    attachment.name.as_deref(),
                    &nsh_core::t!("mail.reader.attachment_unnamed"),
                );
                let save_att = attachment.clone();
                let open_att = attachment.clone();
                let retry_att = attachment.clone();
                let dangerous = is_dangerous_attachment(&attachment);
                let size_text = SharedString::from(format_file_size(attachment.size));
                styled::attachment_preview_dialog(
                    SharedString::from(safe.name),
                    size_text,
                    dangerous,
                    move || {
                        preview
                            .with(|current| current.as_ref().map(|s| s.content.clone()))
                            .unwrap_or(PreviewContent::Loading)
                    },
                    move || open_preview(store, id, retry_att.clone(), preview, part_cache),
                    move || {
                        save_single_attachment(store, id, save_att.clone(), downloading, part_cache)
                    },
                    move || {
                        open_attachment_external(
                            store,
                            id,
                            open_att.clone(),
                            downloading,
                            part_cache,
                        )
                    },
                    move || preview.set(None),
                )
                .into_element()
            })
        }))
        .child(dynamic(move || {
            if !inspecting_blocked.get() {
                return None;
            }
            let (raw_html, remote_allowed) = body.with(|body| {
                body.and_then(|b| {
                    let html = b.raw_html.clone().or_else(|| b.safe_html.clone())?;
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

fn copy_to_clipboard(text: String, done: CopyDone) {
    spawn(async move {
        let result = set_clipboard_text(text).await;
        done(CopyState::from_clipboard_write(result));
    });
}

#[derive(Clone, PartialEq, Eq)]
struct AttachmentPreviewState {
    attachment: Attachment,
    content: PreviewContent,
}

struct ReaderContentCtx {
    store: Store,
    id: MessageId,
    body: Resource<Body, Message>,
    prepared_html: Memo<Option<PreparedHtml>>,
    nav: Nav,
    is_phishing: Memo<bool>,
    plain_mode: Signal<bool>,
    web_unavailable: Signal<bool>,
    web_height: Signal<f32>,
    web_ready: Signal<bool>,
    hovered_link: Signal<Option<SharedString>>,
    pending_link: Signal<Option<(SharedString, Vec<LinkWarning>)>>,
    downloading: Signal<HashSet<String>>,
    saving_all: Signal<bool>,
    preview: Signal<Option<AttachmentPreviewState>>,
    part_cache: Stored<HashMap<String, Vec<u8>>>,
    cid_tx: async_channel::Sender<WebResourceRequest>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "header notices combine body/security memos with privacy banner interaction signals"
)]
fn message_notices(
    store: Store,
    id: MessageId,
    body: Resource<Body, Message>,
    prepared_html: Memo<Option<PreparedHtml>>,
    is_phishing: Memo<bool>,
    sender_address: Memo<Option<String>>,
    plain_mode: Signal<bool>,
    web_unavailable: Signal<bool>,
    once_remote_html: Signal<Option<String>>,
    loading_remote: Signal<bool>,
    inspecting_blocked: Signal<bool>,
) -> Option<AnyElement> {
    let mut notices = Vec::<AnyElement>::new();

    if is_phishing.get() {
        notices.push(styled::phishing_banner().into_element());
    }

    let body_meta = body.with(|b| {
        b.map(|data| {
            (
                data.safe_html.is_some(),
                data.raw_html.is_some() || data.safe_html.is_some(),
                data.remote_allowed,
                data.blocked_remote,
                data.raw_html
                    .as_deref()
                    .map(count_raw_tracking_pixels)
                    .unwrap_or(0),
            )
        })
    });
    if let Some((has_safe_html, can_inspect, remote_allowed, blocked_remote, raw_trackers)) =
        body_meta
    {
        let show_plain = plain_mode.get() || web_unavailable.get() || !has_safe_html;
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
            notices.push(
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
                        let owner = Owner::current();
                        spawn(async move {
                            match store.remote_html(id).await {
                                Ok(Some(html)) => {
                                    if owner.is_live() {
                                        once_remote_html.set(Some(html));
                                    }
                                }
                                Ok(None) => {}
                                Err(error) => store.report("notifications.message_action", error),
                            }
                            loading_remote.try_set(false);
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
                        spawn(async move {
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

    if notices.is_empty() {
        return None;
    }
    Some(view().gap_2p5().children(notices).into_element())
}

fn message_content(ctx: ReaderContentCtx) -> AnyElement {
    if ctx.body.loading() {
        return view().into_element();
    }
    if ctx.body.with_error(|error| error.is_some()) {
        let body = ctx.body;
        return ui::retry_state("mail.reader.failed", move || body.refetch()).into_element();
    }
    let Some(body_data) = ctx.body.with(|body| body.cloned()) else {
        return ui::note(tr("mail.reader.empty_body")).into_element();
    };

    let show_plain =
        ctx.plain_mode.get() || ctx.web_unavailable.get() || body_data.safe_html.is_none();
    let prepared = ctx.prepared_html.get();
    let referenced_parts = prepared
        .as_ref()
        .map(|p| p.referenced_parts.clone())
        .unwrap_or_default();

    let visible: Vec<Attachment> =
        visible_attachments(&body_data.attachments, &referenced_parts, show_plain)
            .into_iter()
            .cloned()
            .collect();

    let mut column = view().gap_4();

    if !visible.is_empty() {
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
        let cards = visible.into_iter().map(move |att| {
            let unnamed = nsh_core::t!("mail.reader.attachment_unnamed");
            let safe = sanitize_filename(att.name.as_deref(), &unnamed);
            let card_data = AttachmentCardData {
                name: SharedString::from(safe.name),
                size_text: SharedString::from(format_file_size(att.size)),
                kind: attachment_kind(&att),
                dangerous: is_dangerous_attachment(&att),
            };
            let part_key = att.part.0.clone();
            let preview_att = att.clone();
            let download_att = att;
            styled::attachment_card(
                card_data,
                move || downloading.with(|set| set.contains(&part_key)),
                move || open_preview(store, id, preview_att.clone(), preview, part_cache),
                move || {
                    save_single_attachment(store, id, download_att.clone(), downloading, part_cache)
                },
            )
        });
        column = column.child(styled::attachments_section(
            all_attachments.len(),
            total_bytes,
            move || saving_all.get(),
            move || {
                save_all_attachments(store, id, all_attachments.clone(), saving_all, part_cache)
            },
            cards,
        ));
    }

    if !show_plain && let Some(prepared) = prepared {
        let document = prepared.document;
        let web_height = ctx.web_height;
        let web_ready = ctx.web_ready;
        let hovered_link = ctx.hovered_link;
        let pending_link = ctx.pending_link;
        let nav = ctx.nav;
        let is_phishing = ctx.is_phishing;
        let store = ctx.store;
        let web_unavailable = ctx.web_unavailable;
        let cid_tx = ctx.cid_tx;
        column = column.child(styled::html_body(
            move || document.clone(),
            web_height,
            web_ready,
            move |raw: &str| {
                let Some(message) = parse_bridge_message(raw) else {
                    return;
                };
                match message {
                    BridgeMessage::Height(height) => {
                        web_height.set(height);
                        web_ready.set(true);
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
            move |request| {
                if let Err(err) = cid_tx.try_send(request) {
                    err.into_inner().fail();
                }
            },
        ));
    } else if let Some(text) = body_data.text {
        column = column.child(styled::plain_text(text));
    } else {
        column = column.child(ui::note(tr("mail.reader.empty_body")));
    }

    column.into_element()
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

fn open_preview(
    store: Store,
    message: MessageId,
    attachment: Attachment,
    preview: Signal<Option<AttachmentPreviewState>>,
    cache: Stored<HashMap<String, Vec<u8>>>,
) {
    let can_image = is_previewable_image(&attachment);
    let can_text = is_previewable_text(&attachment);
    if !can_image && !can_text {
        let mime = SharedString::from(attachment.mime_type.clone());
        preview.set(Some(AttachmentPreviewState {
            attachment,
            content: PreviewContent::Unsupported { mime },
        }));
        return;
    }
    preview.set(Some(AttachmentPreviewState {
        attachment: attachment.clone(),
        content: PreviewContent::Loading,
    }));
    let owner = Owner::current();
    spawn(async move {
        let result = fetch_part_cached(store, message, attachment.part.clone(), cache).await;
        if !owner.is_live() {
            return;
        }
        let content = match result {
            Ok(bytes) if can_image => PreviewContent::Image {
                bytes,
                mime: attachment.mime_type.clone(),
            },
            Ok(bytes) => {
                let truncated = (bytes.len() > MAX_TEXT_PREVIEW_BYTES).then(|| {
                    format_file_size(u64::try_from(MAX_TEXT_PREVIEW_BYTES).unwrap_or(u64::MAX))
                });
                let slice = bytes
                    .get(..MAX_TEXT_PREVIEW_BYTES)
                    .unwrap_or(bytes.as_slice());
                let decoded = clean_invisible_text(&String::from_utf8_lossy(slice));
                PreviewContent::Text {
                    text: SharedString::from(decoded),
                    truncated,
                }
            }
            Err(error) => {
                store.report("notifications.attachment", error);
                PreviewContent::Failed
            }
        };
        preview.update(|current| {
            if let Some(state) = current
                && state.attachment.part == attachment.part
            {
                state.content = content;
            }
        });
    });
}

fn save_single_attachment(
    store: Store,
    message: MessageId,
    attachment: Attachment,
    downloading: Signal<HashSet<String>>,
    cache: Stored<HashMap<String, Vec<u8>>>,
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
    let owner = Owner::current();
    spawn(async move {
        let picked = pick_save_path(SaveDialog::new().file_name(&safe.name)).await;
        match picked {
            Ok(Some(dest)) => match fetch_part_cached(store, message, attachment.part, cache).await
            {
                Ok(bytes) => {
                    let write_res = blocking(move || std::fs::write(&dest, &bytes)).await;
                    if let Err(err) = write_res
                        .map_err(|e| e.to_string())
                        .and_then(|r| r.map_err(|e| e.to_string()))
                    {
                        store.report("notifications.attachment", Message::Unavailable(err));
                    }
                }
                Err(error) => store.report("notifications.attachment", error),
            },
            Ok(None) => {}
            Err(error) => store.report("notifications.attachment", Message::Unavailable(error)),
        }
        if owner.is_live() {
            downloading.update(|set| {
                set.remove(&part_key);
            });
        }
    });
}

fn save_all_attachments(
    store: Store,
    message: MessageId,
    attachments: Vec<Attachment>,
    saving_all: Signal<bool>,
    cache: Stored<HashMap<String, Vec<u8>>>,
) {
    if saving_all.get_untracked() || attachments.is_empty() {
        return;
    }
    saving_all.set(true);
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
}

fn open_attachment_external(
    store: Store,
    message: MessageId,
    attachment: Attachment,
    downloading: Signal<HashSet<String>>,
    cache: Stored<HashMap<String, Vec<u8>>>,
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
    let owner = Owner::current();
    spawn(async move {
        match fetch_part_cached(store, message, attachment.part, cache).await {
            Ok(bytes) => {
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
                            store.report("notifications.attachment", Message::Unavailable(err));
                        }
                    }
                    Err(err) => store.report("notifications.attachment", Message::Unavailable(err)),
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
    raw_html: Option<String>,
    safe_html: Option<String>,
    blocked_remote: u32,
    remote_allowed: bool,
    attachments: Vec<Attachment>,
    cc: Vec<Correspondent>,
    bcc: Vec<Correspondent>,
    reply_to: Vec<Correspondent>,
    protected: Option<Box<ProtectedHeaders>>,
}

impl From<MessageBody> for Body {
    fn from(body: MessageBody) -> Self {
        Self {
            text: body
                .text
                .map(|text| clean_invisible_text(&text))
                .filter(|text| !text.trim().is_empty())
                .map(SharedString::from),
            raw_html: body.html.filter(|html| !html.trim().is_empty()),
            safe_html: body.safe_html.filter(|html| !html.trim().is_empty()),
            blocked_remote: body.blocked_remote,
            remote_allowed: body.remote_allowed,
            attachments: body.attachments,
            cc: body.cc,
            bcc: body.bcc,
            reply_to: body.reply_to,
            protected: body.protected_headers,
        }
    }
}

#[derive(PartialEq)]
struct Envelope {
    subject: Option<SharedString>,
    /// The sender's name, else their address.
    sender: Option<SharedString>,
    /// The sender's address, where their name is shown above it.
    address: Option<SharedString>,
    to: Option<SharedString>,
    cc: Option<SharedString>,
    bcc: Option<SharedString>,
    reply_to: Option<SharedString>,
    date: Option<SharedString>,
}

impl Envelope {
    fn new(message: &MessageSummary, body: Option<&Body>) -> Self {
        let protected = body.and_then(|body| body.protected.as_deref());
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
        let (sender, address) = from.map_or((None, None), sender);
        Self {
            subject: (!subject.trim().is_empty()).then(|| SharedString::from(subject.to_owned())),
            sender,
            address,
            to: addresses(to.iter()),
            cc: addresses(cc.iter()),
            bcc: body.and_then(|body| addresses(body.bcc.iter())),
            reply_to: addresses(reply_to.iter()),
            date: ui::message_date(
                protected
                    .and_then(|headers| headers.date)
                    .unwrap_or(message.date),
            ),
        }
    }

    fn view(&self) -> AnyElement {
        let fields = styled::envelope_fields(
            [
                ("mail.reader.to", &self.to),
                ("mail.reader.cc", &self.cc),
                ("mail.reader.bcc", &self.bcc),
                ("mail.reader.reply_to", &self.reply_to),
            ]
            .into_iter()
            .filter_map(|(key, value)| value.clone().map(|value| (key, value))),
        );
        let subject = self.subject.clone();
        styled::envelope(
            move || {
                subject
                    .clone()
                    .unwrap_or_else(|| nsh_core::t!("mail.no_subject").into())
            },
            self.sender
                .clone()
                .unwrap_or_else(|| nsh_core::t!("mail.reader.unknown_sender").into()),
            self.address.clone(),
            self.date.clone(),
            fields,
        )
        .into_element()
    }
}

/// How the envelope names its sender: their name with their address under
/// it, or their address alone where they gave no other name.
fn sender(from: &Correspondent) -> (Option<SharedString>, Option<SharedString>) {
    let name = from.name.as_deref().unwrap_or_default().trim();
    let address = from.address.trim();
    let address = (!address.is_empty()).then(|| SharedString::from(address.to_owned()));
    if name.is_empty()
        || address
            .as_deref()
            .is_some_and(|a| name.eq_ignore_ascii_case(a))
    {
        (address, None)
    } else {
        (Some(SharedString::from(name.to_owned())), address)
    }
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
    flags: bool,
    delete: bool,
    source_role: Option<MailboxRole>,
    destinations: Vec<Mailbox>,
}

impl FolderActions {
    fn new(mut mailboxes: Vec<Mailbox>, account: AccountId, source: MailboxId) -> Self {
        let current = mailboxes
            .iter()
            .find(|folder| folder.account == account && folder.id == source);
        let rights = current.and_then(|folder| folder.rights);
        let flags = rights.is_none_or(|rights| rights.write);
        let delete = rights.is_none_or(|rights| rights.delete);
        let source_role = current.map(|folder| folder.role);
        if delete {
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
            flags,
            delete,
            source_role,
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

    fn archive(&self) -> Option<MailboxId> {
        if self.source_role == Some(MailboxRole::Archive) {
            return None;
        }
        // Gmail exposes its archive as All Mail, as in the engine's retention rules.
        self.destination(MailboxRole::Archive)
            .or_else(|| self.destination(MailboxRole::All))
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
    Move(MailboxId),
    Delete,
    ReportPhishing,
}

impl Action {
    fn available(self, folders: &FolderActions) -> bool {
        match self {
            Self::Seen(_) | Self::Star(_) => folders.flags,
            Self::Move(to) => folders.destinations.iter().any(|folder| folder.id == to),
            Self::Delete => folders.permanent_delete(),
            Self::ReportPhishing => true,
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
        Action::Move(to) => {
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
        Action::ReportPhishing => {
            store.report_phishing(id).await?;
            Ok(true)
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
        );
        assert_eq!(folders.destination(MailboxRole::Trash), None);
        assert!(!folders.permanent_delete());
    }

    #[test]
    fn archive_can_move_into_all_mail_without_offering_a_move_from_all_mail() {
        let inbox = folder(1, 1, MailboxRole::Inbox, true);
        let all = folder(2, 1, MailboxRole::All, true);
        let folders = vec![inbox.clone(), all.clone()];
        assert_eq!(
            FolderActions::new(folders.clone(), inbox.account, inbox.id).archive(),
            Some(all.id),
        );
        assert_eq!(
            FolderActions::new(folders, all.account, all.id).archive(),
            None
        );
    }
}
