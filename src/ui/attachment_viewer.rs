//! Multi-format sandboxed attachment preview modal with security report banner,
//! archive recursive browsing, image zoom/rotate, virtualized tables/code/diff,
//! native video/audio playback, and pluggable extension viewer slots.

use std::{cell::RefCell, collections::BTreeMap, rc::Rc, sync::Arc};

use base64::Engine as _;
use fluxmail_proto::{
    AttachmentAction, AttachmentLocation, AttachmentRiskLevel, AttachmentSecurityReport,
    AttachmentThreatKind,
};
use nsh_base::{
    DataTableColumn, DataTableRows, DiffInline, DiffLayout, TreeEntry, TreeItem, button,
    data_table, diff_view, editor, text_view, theme, tree,
};
use nsh_core::{
    LineHeight,
    audio::PlayerSettings,
    element::{AudioPlayer, ImageSrc, audio_player, image, svg, video, web_view_html},
    prelude::*,
    web_resource::{WebResource, WebResourceRequest},
};

use super::{
    button::{ButtonSize, Variant, sized_button, sized_icon_button, sized_icon_label_button},
    dialog::{ModalPlacement, dialog_footer, dialog_header_with_detail, modal},
    icon::{Icon, IconSize, icon},
    state::{loading_state, retry_state},
    tokens::{GUTTER, HAIRLINE, small_radius},
    tooltip::tip,
};
use crate::{
    attachment_preview::{
        ArchiveEntry, CalendarEventPreview, ContactCardPreview, OfdPagePreview, ParsedPreview,
        PdfSummary, SheetData, TreeNodeData,
    },
    attachment_security::{PolicyDecision, evaluate_action},
    extensions::{SlotId, ensure_extensions},
    i18n::tr,
    mail_security::format_file_size,
};

/// The preview stage's height where the window has the room; a shorter
/// window shrinks the stage and the viewer in it ([`shrinks`]).
const PREVIEW_STAGE_HEIGHT: f32 = 520.0;
const PDF_PREVIEW_SCHEME: &str = "fluxmail-att";

/// Rendered stage payload inside [`attachment_preview_modal`].
#[derive(Clone)]
pub(crate) enum PreviewStage {
    Loading,
    Failed,
    Blocked { reason: SharedString },
    Custom(Rc<dyn Fn() -> AnyElement>),
    Parsed(Box<ParsedPreview>),
}

impl PartialEq for PreviewStage {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Loading, Self::Loading) | (Self::Failed, Self::Failed) => true,
            (Self::Blocked { reason: a }, Self::Blocked { reason: b }) => a == b,
            (Self::Custom(a), Self::Custom(b)) => Rc::ptr_eq(a, b),
            (Self::Parsed(a), Self::Parsed(b)) => a == b,
            _ => false,
        }
    }
}

/// Snapshot of metadata + security report displayed around the active preview stage.
#[derive(Clone)]
pub(crate) struct AttachmentPreviewSnapshot {
    pub name: SharedString,
    pub size_text: SharedString,
    pub location: AttachmentLocation,
    pub index: usize,
    pub total: usize,
    pub archive_entry: Option<SharedString>,
    /// The archive itself passed inspection and the entry has bytes.
    pub entry_ready: bool,
    pub can_load_full: bool,
    pub security: AttachmentSecurityReport,
    pub stage: Rc<PreviewStage>,
}

/// Lets `area` give way in a window too short for its full height, so the
/// dialog's header and footer stay in reach.
fn shrinks<S: Styled>(area: S) -> S {
    area.flex_shrink(1.0).min_h(px(0.0))
}

/// Full-featured multi-format attachment preview dialog. Without `on_save`
/// it offers no "Save as…", and Open is its main action; without `on_open`
/// it offers no Open, and says so of a file it cannot show.
#[expect(
    clippy::too_many_arguments,
    reason = "modal coordinates snapshot signal, navigation, archive recursion, retry, full-load, open, save, and close"
)]
pub(crate) fn attachment_preview_modal(
    snapshot: impl Fn() -> AttachmentPreviewSnapshot + Copy + 'static,
    on_prev: impl Fn() + 'static,
    on_next: impl Fn() + 'static,
    on_load_full: impl Fn() + 'static,
    on_open_archive_entry: impl Fn(String) + 'static,
    on_back_to_archive: impl Fn() + 'static,
    on_retry: impl Fn() + 'static,
    on_open: Option<impl Fn() + 'static>,
    on_save: Option<impl Fn() + 'static>,
    names: Vec<SharedString>,
    on_select: impl Fn(usize) + Copy + 'static,
    on_original: Option<impl Fn() + Copy + 'static>,
    on_save_all: Option<impl Fn() + Copy + 'static>,
    busy: impl Fn() -> bool + Copy + 'static,
    saving_all: impl Fn() -> bool + Copy + 'static,
    on_close: impl Fn() + 'static,
) -> impl IntoElement {
    let extensions = ensure_extensions();
    let on_close: Rc<dyn Fn()> = Rc::new(on_close);
    let on_retry: Rc<dyn Fn()> = Rc::new(on_retry);
    let on_prev: Rc<dyn Fn()> = Rc::new(on_prev);
    let on_next: Rc<dyn Fn()> = Rc::new(on_next);
    let on_load_full: Rc<dyn Fn()> = Rc::new(on_load_full);
    let on_open_archive_entry: Rc<dyn Fn(String)> = Rc::new(on_open_archive_entry);
    let on_back_to_archive: Rc<dyn Fn()> = Rc::new(on_back_to_archive);
    let on_open = on_open.map(|on_open| Rc::new(on_open) as Rc<dyn Fn()>);
    let opens = on_open.is_some();
    let on_save = on_save.map(|on_save| Rc::new(on_save) as Rc<dyn Fn()>);

    let header_close = Rc::clone(&on_close);
    let modal_close = Rc::clone(&on_close);
    let show_sec_details = signal(false);

    let header_name = move || {
        let snap = snapshot();
        match snap.archive_entry {
            Some(entry) => format!("{} / {}", snap.name, entry),
            None => snap.name.to_string(),
        }
    };
    let header_detail = move || {
        let snap = snapshot();
        // The size is the entry's own, which is known once it is read.
        if snap.archive_entry.is_some()
            && matches!(
                snap.stage.as_ref(),
                PreviewStage::Loading | PreviewStage::Failed
            )
        {
            return String::new();
        }
        let location = if snap.location.is_local() {
            nsh_core::t!("mail.reader.attachment_local")
        } else {
            nsh_core::t!("mail.reader.attachment_remote")
        };
        format!("{} · {location}", snap.size_text)
    };

    let selected = computed(move || snapshot().index);
    let siblings = (!names.is_empty()).then(|| {
        scroll().horizontal().w_full().child(
            view()
                .flex_row()
                .items_center()
                .gap_1p5()
                .px_5()
                .py_1p5()
                .children(names.into_iter().enumerate().map(move |(index, name)| {
                    let active = move || selected.get() == index;
                    let full_name = name.clone();
                    sized_button(Variant::Ghost, ButtonSize::Xs, name)
                        .max_w(px(200.0))
                        .when(is_desktop(), |button| {
                            button.tooltip(tip(move || full_name.to_string(), Placement::Bottom))
                        })
                        .selected(active)
                        .bg(move || {
                            if active() {
                                theme().primary.opacity(0.12)
                            } else {
                                theme().background.opacity(0.0)
                            }
                        })
                        .on_press(move || on_select(index))
                })),
        )
    });
    let nav_prev = Rc::clone(&on_prev);
    let nav_next = Rc::clone(&on_next);
    let nav_back = Rc::clone(&on_back_to_archive);
    let has_nav_bar = computed(move || {
        let snap = snapshot();
        snap.total > 1 || snap.archive_entry.is_some() || on_original.is_some()
    });
    let has_archive_back = computed(move || snapshot().archive_entry.is_some());
    let has_multi_attachments = computed(move || snapshot().total > 1);
    let nav_bar = when(has_nav_bar, move || {
        let prev = Rc::clone(&nav_prev);
        let next = Rc::clone(&nav_next);
        let back = Rc::clone(&nav_back);
        view()
            .flex_row()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap_2()
            .px_5()
            .py_1p5()
            .border_b(HAIRLINE)
            .border_color(move || theme().border)
            .child(on_original.map(|original| {
                sized_icon_label_button(
                    Variant::Ghost,
                    ButtonSize::Xs,
                    Icon::MailOpen,
                    tr("mail.reader.attachment_original"),
                )
                .on_press(original)
            }))
            .child(when(has_archive_back, move || {
                let back = Rc::clone(&back);
                sized_icon_label_button(
                    Variant::Ghost,
                    ButtonSize::Xs,
                    Icon::Back,
                    tr("mail.reader.attachment_back_archive"),
                )
                .on_press(move || back())
            }))
            .child(when(has_multi_attachments, move || {
                let prev = Rc::clone(&prev);
                let next = Rc::clone(&next);
                view()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .child(
                        sized_icon_button(ButtonSize::Xs, Icon::ChevronLeft, || {
                            nsh_core::t!("mail.reader.attachment_prev")
                        })
                        .disabled(move || selected.get() == 0)
                        .on_press(move || prev()),
                    )
                    .child(
                        text(move || {
                            let snap = snapshot();
                            SharedString::from(format!("{} / {}", snap.index + 1, snap.total))
                        })
                        .text_xs()
                        .tabular_nums()
                        .text_color(move || theme().muted_foreground),
                    )
                    .child(
                        sized_icon_button(ButtonSize::Xs, Icon::ChevronRight, || {
                            nsh_core::t!("mail.reader.attachment_next")
                        })
                        .disabled(move || {
                            let snap = snapshot();
                            snap.index + 1 >= snap.total
                        })
                        .on_press(move || next()),
                    )
            }))
            .child(on_save_all.map(move |save_all| {
                when(has_multi_attachments, move || {
                    sized_icon_label_button(
                        Variant::Ghost,
                        ButtonSize::Xs,
                        Icon::Download,
                        tr("mail.reader.attachment_save_all"),
                    )
                    .disabled(saving_all)
                    .on_press(save_all)
                })
            }))
    });

    let security_section = dynamic(move || {
        let snap = snapshot();
        render_security_banner(&snap.security, show_sec_details)
    });

    let on_load_full_stage = Rc::clone(&on_load_full);
    let stage_memo = computed(move || snapshot().stage);
    let stage_view = shrinks(view())
        .w_full()
        .h(px(PREVIEW_STAGE_HEIGHT))
        .justify_center()
        .child(dynamic(move || {
            let stage = Rc::unwrap_or_clone(stage_memo.get());
            let retry = Rc::clone(&on_retry);
            let load_full = Rc::clone(&on_load_full_stage);
            let open_entry = Rc::clone(&on_open_archive_entry);
            match stage {
                PreviewStage::Loading => view()
                    .flex_1()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .child(loading_state("mail.reader.attachment_downloading"))
                    .into_element(),
                PreviewStage::Failed => view()
                    .flex_1()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .child(retry_state("mail.reader.attachment_failed", move || {
                        retry()
                    }))
                    .into_element(),
                PreviewStage::Blocked { reason } => render_blocked_stage(reason),
                PreviewStage::Custom(render_fn) => (render_fn)(),
                PreviewStage::Parsed(parsed) => {
                    render_parsed_stage(*parsed, opens, load_full, open_entry)
                }
            }
        }));

    let footer_view = dynamic(move || {
        let snap = snapshot();
        let open_policy = evaluate_action(&snap.security, AttachmentAction::OpenExternal);
        let open_denied = open_policy == PolicyDecision::Deny;
        let entry_unavailable = snap.archive_entry.is_some()
            && (!snap.entry_ready
                || matches!(
                    snap.stage.as_ref(),
                    PreviewStage::Loading | PreviewStage::Failed
                ));
        let can_load_full = snap.can_load_full;
        let load_full = Rc::clone(&on_load_full);
        let open_cb = on_open.clone();
        let saves = on_save.is_some();
        let save_cb = on_save.clone();
        if !opens && !saves && !can_load_full {
            // No action of ours: no band, only what extensions add.
            return view()
                .flex_row()
                .px_5()
                .child(extensions.render_slot(SlotId::AttachmentPreviewActions))
                .into_element();
        }

        dialog_footer(
            view()
                .flex_1()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(extensions.render_slot(SlotId::AttachmentPreviewActions))
                        .child(can_load_full.then(move || {
                            sized_icon_label_button(
                                Variant::Outline,
                                ButtonSize::Sm,
                                Icon::Download,
                                tr("mail.reader.attachment_load_full"),
                            )
                            .on_press(move || load_full())
                        })),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(open_cb.map(|open_cb| {
                            sized_icon_label_button(
                                if open_policy == PolicyDecision::Confirm {
                                    Variant::Danger
                                } else if saves {
                                    Variant::Outline
                                } else {
                                    Variant::Primary
                                },
                                ButtonSize::Sm,
                                if open_denied {
                                    Icon::ShieldOff
                                } else {
                                    Icon::ExternalLink
                                },
                                tr("mail.reader.attachment_open"),
                            )
                            .disabled(move || open_denied || entry_unavailable || busy())
                            .on_press(move || open_cb())
                        }))
                        .child(save_cb.map(|save_cb| {
                            sized_icon_label_button(
                                Variant::Primary,
                                ButtonSize::Sm,
                                Icon::Download,
                                tr("mail.reader.attachment_save_as"),
                            )
                            .disabled(move || entry_unavailable || busy())
                            .on_press(move || save_cb())
                        })),
                ),
        )
        .into_element()
    });

    let panel = view()
        // The room `ModalPlacement::Center` leaves inside its gutters.
        .max_h(move || px((window().height - GUTTER - GUTTER).0.max(0.0)))
        .child(dialog_header_with_detail(
            header_name,
            header_detail,
            move || header_close(),
        ))
        .child(nav_bar)
        .child(siblings)
        .child(
            shrinks(view())
                .overflow_hidden()
                .px_5()
                .py_4()
                .gap_3()
                // Expanded findings scroll rather than push the preview and
                // the actions out of the window.
                .child(
                    scroll()
                        .w_full()
                        .max_h(move || px(window().height.0 / 4.0))
                        .child(security_section),
                )
                .child(extensions.render_slot(SlotId::AttachmentSecurityBanner))
                .child(stage_view),
        )
        .child(footer_view);

    modal(
        move || snapshot().name.to_string(),
        px(900.0),
        ModalPlacement::Center,
        move || modal_close(),
        panel,
    )
}

fn render_security_banner(
    report: &AttachmentSecurityReport,
    show_details: Signal<bool>,
) -> AnyElement {
    if report.findings.is_empty() && report.level == AttachmentRiskLevel::Clean {
        return view().into_element();
    }
    let is_critical = report.level >= AttachmentRiskLevel::HighRisk;
    let headline_key = match report.level {
        AttachmentRiskLevel::Blocked => "mail.reader.attachment_security_blocked",
        AttachmentRiskLevel::HighRisk => "mail.reader.attachment_security_high_risk",
        _ => "mail.reader.attachment_security_suspicious",
    };
    let findings = report.findings.clone();
    let sha256 = report.sha256.clone();

    let accent = move || {
        let t = theme();
        if is_critical {
            t.destructive
        } else {
            t.color("star").unwrap_or(t.primary)
        }
    };

    let summary_line = findings
        .first()
        .map(|f| f.summary.clone())
        .unwrap_or_default();

    view()
        .gap_2()
        .ps_3()
        .pe_3()
        .py_2()
        .rounded(small_radius)
        .bg(move || accent().opacity(0.08))
        .border_l(px(3.0))
        .border_color(accent)
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_start()
                        .gap_2()
                        .child(
                            icon(
                                if report.level >= AttachmentRiskLevel::Blocked {
                                    Icon::ShieldOff
                                } else {
                                    Icon::ShieldAlert
                                },
                                IconSize::Sm,
                            )
                            .mt_0p5()
                            .text_color(accent),
                        )
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .gap_0p5()
                                .child(
                                    text(tr(headline_key))
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(accent),
                                )
                                .child(
                                    text(summary_line)
                                        .text_xs()
                                        .text_color(move || theme().popover_foreground),
                                ),
                        ),
                )
                .child(
                    sized_button(
                        Variant::Ghost,
                        ButtonSize::Xs,
                        tr("mail.reader.attachment_security_details"),
                    )
                    .on_press(move || show_details.update(|v| *v = !*v)),
                ),
        )
        .child(when(show_details, move || {
            let mut list = view()
                .gap_1()
                .pt_1()
                .border_t(HAIRLINE)
                .border_color(move || theme().border);
            for finding in &findings {
                let badge = threat_badge(&finding.kind);
                let line = match &finding.detail {
                    Some(detail) => format!(
                        "[{badge} · {}] {} ({detail})",
                        finding.detector, finding.summary
                    ),
                    None => format!("[{badge} · {}] {}", finding.detector, finding.summary),
                };
                list = list.child(
                    text(line)
                        .text_xs()
                        .selectable(true)
                        .text_color(move || theme().muted_foreground),
                );
            }
            if let Some(hash) = &sha256 {
                let sha_line = format!(
                    "{}: {hash}",
                    nsh_core::t!("mail.reader.attachment_security_sha256")
                );
                list = list.child(
                    text(sha_line)
                        .text_xs()
                        .selectable(true)
                        .text_color(move || theme().muted_foreground),
                );
            }
            list
        }))
        .into_element()
}

fn threat_badge(kind: &AttachmentThreatKind) -> &'static str {
    match kind {
        AttachmentThreatKind::ExecutableOrScript => "EXEC",
        AttachmentThreatKind::SpoofedFilename => "SPOOF",
        AttachmentThreatKind::TypeMismatch => "MISMATCH",
        AttachmentThreatKind::ActiveMacro => "MACRO",
        AttachmentThreatKind::SteganographySuspicion => "STEGO",
        AttachmentThreatKind::ArchiveHazard => "ARCHIVE",
        AttachmentThreatKind::ExternalReference => "EXT-REF",
        AttachmentThreatKind::MalwareDetected => "MALWARE",
        AttachmentThreatKind::Custom(_) => "POLICY",
    }
}

fn render_blocked_stage(reason: SharedString) -> AnyElement {
    view()
        .w_full()
        .py_10()
        .px_4()
        .items_center()
        .justify_center()
        .gap_2p5()
        .rounded(small_radius)
        .bg(move || theme().destructive.opacity(0.06))
        .child(icon(Icon::ShieldOff, IconSize::Lg).text_color(move || theme().destructive))
        .child(
            text(tr("mail.reader.attachment_security_blocked_preview"))
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().popover_foreground),
        )
        .child(
            text(reason)
                .text_xs()
                .text_color(move || theme().muted_foreground),
        )
        .into_element()
}

fn render_parsed_stage(
    parsed: ParsedPreview,
    opens: bool,
    on_load_full: Rc<dyn Fn()>,
    on_open_archive_entry: Rc<dyn Fn(String)>,
) -> AnyElement {
    match parsed {
        ParsedPreview::ImageFile {
            uri, dimensions, ..
        } => render_image_stage(ImageSrc::from(uri), dimensions),
        ParsedPreview::ImageInline {
            bytes,
            mime,
            dimensions,
        } => {
            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
            let src = ImageSrc::from(format!("data:{mime};base64,{encoded}"));
            render_image_stage(src, dimensions)
        }
        ParsedPreview::Svg { sanitized_markup } => shrinks(view())
            .w_full()
            .max_h(px(520.0))
            .p_4()
            .items_center()
            .justify_center()
            .rounded(small_radius)
            .bg(move || theme().muted.opacity(0.45))
            .child(
                shrinks(svg(ImageSrc::svg_markup(&sanitized_markup)))
                    .w_full()
                    .h(px(440.0)),
            )
            .into_element(),
        ParsedPreview::Markdown {
            source,
            charset,
            truncated,
        } => render_markdown_stage(source, Some(charset), truncated, on_load_full),
        ParsedPreview::RichDocument { markdown, note, .. } => {
            render_markdown_stage(markdown, note, None, on_load_full)
        }
        ParsedPreview::Ofd {
            title,
            pages,
            summary_markdown,
        } => render_ofd_stage(title, pages, summary_markdown),
        ParsedPreview::Code {
            source,
            language,
            charset,
            truncated,
        } => render_code_stage(source, language, Some(charset), truncated, on_load_full),
        ParsedPreview::Diff { patch, truncated } => shrinks(view())
            .gap_2()
            .child(
                shrinks(view())
                    .w_full()
                    .h(px(480.0))
                    .rounded(small_radius)
                    .overflow_hidden()
                    .border(HAIRLINE)
                    .border_color(move || theme().border)
                    .child(
                        diff_view()
                            .patch(SharedString::from(patch))
                            .layout(DiffLayout::Unified)
                            .inline(DiffInline::WordAlt)
                            .line_numbers(true)
                            .w_full()
                            .h_full(),
                    ),
            )
            .child(render_truncation_footer(truncated, on_load_full))
            .into_element(),
        ParsedPreview::StructuredTree {
            pretty_source,
            language,
            nodes,
            truncated,
        } => render_structured_tree_stage(pretty_source, language, nodes, truncated, on_load_full),
        ParsedPreview::Table { sheets, truncated } => {
            render_table_stage(sheets, truncated, on_load_full)
        }
        ParsedPreview::Archive {
            entries,
            remote_listing_only,
            truncated,
        } => render_archive_stage(
            entries,
            remote_listing_only,
            truncated,
            on_open_archive_entry,
        ),
        ParsedPreview::Pdf { bytes, summary } => render_pdf_stage(bytes, summary),
        ParsedPreview::Html { sanitized_html } => render_html_stage(sanitized_html),
        ParsedPreview::Video { uri, .. } => shrinks(view())
            .w_full()
            .rounded(small_radius)
            .overflow_hidden()
            .bg(move || theme().muted.opacity(0.45))
            .child(
                shrinks(video(uri).controls(true).paused(true))
                    .w_full()
                    .h(px(460.0)),
            )
            .into_element(),
        ParsedPreview::Audio { uri, mime } => render_audio_stage(uri, mime),
        ParsedPreview::Email {
            subject,
            from,
            to,
            date,
            text_body,
            sanitized_html,
            inner_attachments,
        } => render_email_stage(
            subject,
            from,
            to,
            date,
            text_body,
            sanitized_html,
            inner_attachments,
        ),
        ParsedPreview::Calendar {
            events,
            raw_fallback,
        } => render_calendar_stage(events, raw_fallback),
        ParsedPreview::Contact {
            cards,
            raw_fallback,
        } => render_contact_stage(cards, raw_fallback),
        ParsedPreview::Unsupported { mime } => view()
            .w_full()
            .py_10()
            .px_4()
            .items_center()
            .justify_center()
            .gap_2()
            .rounded(small_radius)
            .bg(move || theme().muted.opacity(0.45))
            .child(icon(Icon::File, IconSize::Lg).text_color(move || theme().muted_foreground))
            .child(
                text(tr(if opens {
                    "mail.reader.attachment_no_preview"
                } else {
                    "mail.reader.attachment_cannot_open"
                }))
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().popover_foreground),
            )
            .child(
                text(mime)
                    .text_xs()
                    .text_color(move || theme().muted_foreground),
            )
            .into_element(),
    }
}

fn render_image_stage(src: ImageSrc, dimensions: Option<(u32, u32)>) -> AnyElement {
    let zoom = signal(1.0_f32);
    let rotation_deg = signal(0.0_f32);
    let dim_label = dimensions.map(|(w, h)| format!("{w} × {h} px"));

    shrinks(view())
        .gap_2()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_2()
                .child(dim_label.map(|label| {
                    text(label)
                        .text_xs()
                        .tabular_nums()
                        .text_color(move || theme().muted_foreground)
                }))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(
                            sized_icon_label_button(
                                Variant::Ghost,
                                ButtonSize::Xs,
                                Icon::ZoomOut,
                                tr("mail.reader.attachment_zoom_out"),
                            )
                            .on_press(move || {
                                zoom.update(|z| *z = (*z - 0.25).clamp(0.5, 2.5));
                            }),
                        )
                        .child(
                            text(move || {
                                #[expect(
                                    clippy::cast_possible_truncation,
                                    clippy::cast_sign_loss,
                                    reason = "zoom percentage is bounded in 50..=250"
                                )]
                                let pct = (zoom.get() * 100.0).round() as u32;
                                format!("{pct}%")
                            })
                            .text_xs()
                            .tabular_nums()
                            .text_color(move || theme().muted_foreground),
                        )
                        .child(
                            sized_icon_label_button(
                                Variant::Ghost,
                                ButtonSize::Xs,
                                Icon::ZoomIn,
                                tr("mail.reader.attachment_zoom_in"),
                            )
                            .on_press(move || {
                                zoom.update(|z| *z = (*z + 0.25).clamp(0.5, 2.5));
                            }),
                        )
                        .child(
                            sized_icon_label_button(
                                Variant::Ghost,
                                ButtonSize::Xs,
                                Icon::RotateCw,
                                tr("mail.reader.attachment_rotate"),
                            )
                            .on_press(move || {
                                rotation_deg.update(|r| *r = (*r + 90.0) % 360.0);
                            }),
                        ),
                ),
        )
        .child(
            shrinks(scroll())
                .w_full()
                .max_h(px(500.0))
                .rounded(small_radius)
                .bg(move || theme().muted.opacity(0.5))
                .child(
                    view()
                        .w_full()
                        .min_h(px(260.0))
                        .p_3()
                        .items_center()
                        .justify_center()
                        .child(
                            image(src)
                                .w_full()
                                .max_h(move || px(460.0 * zoom.get()))
                                .rotate(move || deg(rotation_deg.get()))
                                .object_fit(ResizeMode::Contain),
                        ),
                ),
        )
        .into_element()
}

fn render_markdown_stage(
    markdown: String,
    subtitle: Option<String>,
    truncated: Option<String>,
    on_load_full: Rc<dyn Fn()>,
) -> AnyElement {
    shrinks(view())
        .gap_2()
        .child(subtitle.map(|s| {
            text(s)
                .text_xs()
                .text_color(move || theme().muted_foreground)
        }))
        .child(
            shrinks(scroll())
                .w_full()
                .max_h(px(480.0))
                .rounded(small_radius)
                .bg(move || theme().muted.opacity(0.35))
                .child(
                    view().p_4().child(
                        text_view()
                            .markdown(SharedString::from(markdown))
                            .selectable(true)
                            .w_full(),
                    ),
                ),
        )
        .child(render_truncation_footer(truncated, on_load_full))
        .into_element()
}

fn render_code_stage(
    source: String,
    language: String,
    charset: Option<String>,
    truncated: Option<String>,
    on_load_full: Rc<dyn Fn()>,
) -> AnyElement {
    let badge = match charset {
        Some(cs) => format!("{language} · {cs}"),
        None => language.clone(),
    };
    shrinks(view())
        .gap_2()
        .child(
            text(badge)
                .text_xs()
                .text_color(move || theme().muted_foreground),
        )
        .child(
            shrinks(view())
                .w_full()
                .h(px(460.0))
                .rounded(small_radius)
                .overflow_hidden()
                .border(HAIRLINE)
                .border_color(move || theme().border)
                .child(
                    editor()
                        .value(SharedString::from(source))
                        .language(SharedString::from(language))
                        .read_only(true)
                        .line_numbers(true)
                        .folding(true)
                        .w_full()
                        .h_full(),
                ),
        )
        .child(render_truncation_footer(truncated, on_load_full))
        .into_element()
}

fn render_structured_tree_stage(
    pretty_source: String,
    language: String,
    nodes: Vec<TreeNodeData>,
    truncated: Option<String>,
    on_load_full: Rc<dyn Fn()>,
) -> AnyElement {
    let show_tree = signal(true);
    let tree_items: Vec<TreeItem> = nodes.iter().map(build_tree_item).collect();
    let mut default_expanded: Vec<SharedString> = Vec::new();
    collect_initial_expanded(&nodes, 0, 2, &mut default_expanded);

    shrinks(view())
        .gap_2()
        .child(mode_toggle_bar(
            tr("mail.reader.attachment_view_tree"),
            tr("mail.reader.attachment_view_source"),
            move || show_tree.get(),
            move |is_first| show_tree.set(is_first),
        ))
        .child(dynamic(move || {
            if show_tree.get() {
                shrinks(view())
                    .w_full()
                    .h(px(450.0))
                    .rounded(small_radius)
                    .overflow_hidden()
                    .border(HAIRLINE)
                    .border_color(move || theme().border)
                    .bg(move || theme().muted.opacity(0.3))
                    .child(
                        tree()
                            .w_full()
                            .h_full()
                            .items(tree_items.clone())
                            .default_expanded(default_expanded.clone())
                            .list_class("p-2")
                            .item_class(
                                "group flex flex-row items-center rounded px-1.5 py-1 hover:bg-accent selected:bg-accent",
                            )
                            .render_item(render_styled_tree_row),
                    )
                    .into_element()
            } else {
                shrinks(view())
                    .w_full()
                    .h(px(450.0))
                    .rounded(small_radius)
                    .overflow_hidden()
                    .border(HAIRLINE)
                    .border_color(move || theme().border)
                    .child(
                        editor()
                            .value(SharedString::from(pretty_source.clone()))
                            .language(SharedString::from(language.clone()))
                            .read_only(true)
                            .line_numbers(true)
                            .folding(true)
                            .w_full()
                            .h_full(),
                    )
                    .into_element()
            }
        }))
        .child(render_truncation_footer(truncated, on_load_full))
        .into_element()
}

fn collect_initial_expanded(
    nodes: &[TreeNodeData],
    depth: usize,
    max_depth: usize,
    out: &mut Vec<SharedString>,
) {
    if depth >= max_depth || out.len() >= 40 {
        return;
    }
    for node in nodes {
        if !node.children.is_empty() {
            out.push(SharedString::from(node.id.clone()));
            collect_initial_expanded(&node.children, depth + 1, max_depth, out);
        }
    }
}

fn render_styled_tree_row(entry: &TreeEntry) -> View {
    #[expect(
        clippy::cast_precision_loss,
        reason = "tree nesting depth is bounded well below 2^24"
    )]
    let indent = px((entry.depth.min(20) as f32) * 16.0);
    let is_folder = entry.folder;
    let label = entry.label.clone();
    view()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap_1p5()
        .ps(indent)
        .child(if is_folder {
            view()
                .size(px(16.0))
                .flex_shrink(0.0)
                .items_center()
                .justify_center()
                .child(
                    icon(Icon::ChevronRight, IconSize::Sm)
                        .app_class("group-aria-expanded:rotate-90")
                        .text_color(move || theme().muted_foreground),
                )
                .into_element()
        } else {
            view().w(px(16.0)).flex_shrink(0.0).into_element()
        })
        .child(
            text(label)
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_xs()
                .font_family("monospace")
                .text_color(move || {
                    if is_folder {
                        theme().foreground
                    } else {
                        theme().popover_foreground
                    }
                }),
        )
}

fn mode_toggle_bar(
    first_label: impl Fn() -> String + Copy + 'static,
    second_label: impl Fn() -> String + Copy + 'static,
    is_first: impl Fn() -> bool + Copy + 'static,
    on_select: impl Fn(bool) + Copy + 'static,
) -> impl IntoElement {
    let pill = move |active_fn: Rc<dyn Fn() -> bool>,
                     label: Box<dyn Fn() -> String>,
                     select_first: bool| {
        let active_bg = Rc::clone(&active_fn);
        let active_text = Rc::clone(&active_fn);
        button()
            .px_2p5()
            .py_1()
            .rounded(small_radius)
            .bg(move || {
                if active_bg() {
                    theme().background
                } else {
                    theme().background.opacity(0.0)
                }
            })
            .on_press(move || on_select(select_first))
            .child(
                text(label)
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || {
                        if active_text() {
                            theme().foreground
                        } else {
                            theme().muted_foreground
                        }
                    }),
            )
    };

    view()
        .flex_row()
        .self_start()
        .items_center()
        .gap_0p5()
        .p_0p5()
        .rounded(small_radius)
        .bg(move || theme().muted)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .child(pill(Rc::new(is_first), Box::new(first_label), true))
        .child(pill(
            Rc::new(move || !is_first()),
            Box::new(second_label),
            false,
        ))
}

fn build_tree_item(node: &TreeNodeData) -> TreeItem {
    let mut item = TreeItem::new(node.id.clone(), node.label.clone());
    for child in &node.children {
        item = item.child(build_tree_item(child));
    }
    item
}

fn render_ofd_stage(
    title: Option<String>,
    pages: Vec<OfdPagePreview>,
    summary_markdown: String,
) -> AnyElement {
    let show_layout = signal(true);
    let page_index = signal(0usize);
    let pages_rc = Rc::new(pages);
    let total_pages = pages_rc.len();
    let header_title = title.unwrap_or_default();

    shrinks(view())
        .gap_2()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            text(header_title)
                                .text_xs()
                                .text_color(move || theme().muted_foreground),
                        )
                        .child((total_pages > 1).then(move || {
                            view()
                                .flex_row()
                                .items_center()
                                .gap_1()
                                .child(
                                    sized_button(
                                        Variant::Ghost,
                                        ButtonSize::Xs,
                                        tr("mail.reader.attachment_page_prev"),
                                    )
                                    .disabled(move || page_index.get() == 0)
                                    .on_press(move || {
                                        page_index.update(|i| *i = i.saturating_sub(1));
                                    }),
                                )
                                .child(
                                    text(move || format!("{} / {total_pages}", page_index.get() + 1))
                                        .text_xs()
                                        .tabular_nums()
                                        .text_color(move || theme().muted_foreground),
                                )
                                .child(
                                    sized_button(
                                        Variant::Ghost,
                                        ButtonSize::Xs,
                                        tr("mail.reader.attachment_page_next"),
                                    )
                                    .disabled(move || page_index.get() + 1 >= total_pages)
                                    .on_press(move || {
                                        page_index.update(|i| {
                                            if *i + 1 < total_pages {
                                                *i += 1;
                                            }
                                        });
                                    }),
                                )
                        })),
                )
                .child(mode_toggle_bar(
                    tr("mail.reader.attachment_view_ofd_layout"),
                    tr("mail.reader.attachment_view_ofd_text"),
                    move || show_layout.get(),
                    move |layout| show_layout.set(layout),
                )),
        )
        .child(dynamic(move || {
            if show_layout.get() {
                let idx = page_index.get();
                let Some(page) = pages_rc.get(idx).or_else(|| pages_rc.first()) else {
                    return view().into_element();
                };
                // Render OFD SVG inside a zero-JS sandboxed WebView so OS CJK
                // system fonts render all `<text>` elements cleanly (resvg has
                // no system font database).
                let html_doc = format!(
                    r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline';">
<style>
html, body {{ margin: 0; padding: 12px; background: transparent; display: flex; justify-content: center; align-items: flex-start; box-sizing: border-box; }}
svg {{ width: 100%; height: auto; max-width: 820px; background: white; box-shadow: 0 1px 4px rgba(0,0,0,0.08); border-radius: 4px; display: block; }}
</style>
</head>
<body>{}</body>
</html>"#,
                    page.svg_markup
                );
                shrinks(view())
                    .w_full()
                    .h(px(480.0))
                    .rounded(small_radius)
                    .overflow_hidden()
                    .border(HAIRLINE)
                    .border_color(move || theme().border)
                    .bg(move || theme().muted.opacity(0.45))
                    .child(
                        web_view_html(html_doc, None)
                            .incognito(true)
                            .java_script_enabled(false)
                            .scrollable(true)
                            .allow_navigation::<&str>([])
                            .on_unavailable(move |_: &str| show_layout.set(false))
                            .w_full()
                            .h_full(),
                    )
                    .into_element()
            } else {
                shrinks(scroll())
                    .w_full()
                    .h(px(480.0))
                    .rounded(small_radius)
                    .bg(move || theme().muted.opacity(0.35))
                    .child(
                        view().p_4().child(
                            text_view()
                                .markdown(SharedString::from(summary_markdown.clone()))
                                .selectable(true)
                                .w_full(),
                        ),
                    )
                    .into_element()
            }
        }))
        .into_element()
}

fn render_table_stage(
    sheets: Vec<SheetData>,
    truncated: Option<String>,
    on_load_full: Rc<dyn Fn()>,
) -> AnyElement {
    let active_sheet = signal(0usize);
    let sheets_rc = Rc::new(sheets);
    let tab_sheets = Rc::clone(&sheets_rc);
    let body_sheets = Rc::clone(&sheets_rc);

    shrinks(view())
        .gap_2()
        .child((tab_sheets.len() > 1).then(move || {
            dynamic(move || {
                let current = active_sheet.get();
                let mut row = view().flex_row().flex_wrap().items_center().gap_1p5();
                for (idx, sheet) in tab_sheets.iter().enumerate() {
                    let name = SharedString::from(sheet.name.clone());
                    let variant = if idx == current {
                        Variant::Primary
                    } else {
                        Variant::Outline
                    };
                    row = row.child(
                        sized_button(variant, ButtonSize::Xs, name)
                            .on_press(move || active_sheet.set(idx)),
                    );
                }
                row.into_element()
            })
        }))
        .child(dynamic(move || {
            let idx = active_sheet.get();
            let Some(sheet) = body_sheets.get(idx).or_else(|| body_sheets.first()) else {
                return view().into_element();
            };
            let columns: Vec<DataTableColumn> = sheet
                .headers
                .iter()
                .enumerate()
                .map(|(col_idx, title)| {
                    let mut col = DataTableColumn::default();
                    col.key = SharedString::from(format!("c{col_idx}"));
                    col.title = Some(SharedString::from(title.clone()));
                    col.sortable = true;
                    col.width = Some(px(140.0));
                    col
                })
                .collect();
            let mut data = DataTableRows::new(sheet.rows.len());
            for col_idx in 0..sheet.headers.len() {
                let col_key = format!("c{col_idx}");
                let values: Vec<SharedString> = sheet
                    .rows
                    .iter()
                    .map(|row| SharedString::from(row.get(col_idx).cloned().unwrap_or_default()))
                    .collect();
                data = data.texts(&col_key, values);
            }
            shrinks(view())
                .w_full()
                .h(px(440.0))
                .rounded(small_radius)
                .overflow_hidden()
                .border(HAIRLINE)
                .border_color(move || theme().border)
                .child(
                    data_table()
                        .columns(columns)
                        .data(data)
                        .stripe(true)
                        .cell_selectable(true)
                        .row_height(px(28.0))
                        .w_full()
                        .h_full(),
                )
                .into_element()
        }))
        .child(render_truncation_footer(truncated, on_load_full))
        .into_element()
}

fn render_archive_stage(
    entries: Vec<ArchiveEntry>,
    remote_listing_only: bool,
    truncated: bool,
    on_open_entry: Rc<dyn Fn(String)>,
) -> AnyElement {
    if entries.is_empty() {
        return view()
            .w_full()
            .py_8()
            .items_center()
            .justify_center()
            .rounded(small_radius)
            .bg(move || theme().muted.opacity(0.45))
            .child(
                text(tr("mail.reader.attachment_archive_empty"))
                    .text_xs()
                    .text_color(move || theme().muted_foreground),
            )
            .into_element();
    }

    let items = build_archive_tree(&entries);
    let file_paths: Rc<std::collections::HashSet<String>> = Rc::new(
        entries
            .iter()
            .filter(|e| !e.is_dir && !e.encrypted)
            .map(|e| e.path.clone())
            .collect(),
    );
    let paths_for_select = Rc::clone(&file_paths);
    let open_for_select = Rc::clone(&on_open_entry);

    shrinks(view())
        .gap_2()
        .child(remote_listing_only.then(|| {
            text(tr("mail.reader.attachment_remote_listing_hint"))
                .text_xs()
                .text_color(move || theme().muted_foreground)
        }))
        .child(
            shrinks(view())
                .w_full()
                .h(px(450.0))
                .rounded(small_radius)
                .overflow_hidden()
                .border(HAIRLINE)
                .border_color(move || theme().border)
                .bg(move || theme().muted.opacity(0.3))
                .child(
                    tree()
                        .w_full()
                        .h_full()
                        .items(items)
                        .list_class("p-2")
                        .item_class(
                            "group flex flex-row items-center rounded px-1.5 py-1 hover:bg-accent selected:bg-accent",
                        )
                        .render_item(render_styled_tree_row)
                        .on_action(move |id: &SharedString| {
                            if paths_for_select.contains(id.as_ref()) {
                                open_for_select(id.to_string());
                            }
                        })
                        .on_selected_change(move |id: &SharedString| {
                            if file_paths.contains(id.as_ref()) {
                                on_open_entry(id.to_string());
                            }
                        }),
                ),
        )
        .child(truncated.then(|| {
            text(tr("mail.reader.attachment_archive_truncated"))
                .text_xs()
                .text_color(move || theme().muted_foreground)
        }))
        .into_element()
}

#[derive(Default)]
struct DirBuilder {
    children: BTreeMap<String, DirBuilder>,
    file: Option<ArchiveEntry>,
}

fn build_archive_tree(entries: &[ArchiveEntry]) -> Vec<TreeItem> {
    let mut root = DirBuilder::default();
    for entry in entries {
        let trimmed = entry.path.trim_matches('/');
        if trimmed.is_empty() {
            continue;
        }
        let mut cursor = &mut root;
        let segments: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
        for (idx, seg) in segments.iter().enumerate() {
            cursor = cursor.children.entry((*seg).to_owned()).or_default();
            if idx + 1 == segments.len() && !entry.is_dir {
                cursor.file = Some(entry.clone());
            }
        }
    }
    dir_builder_to_items(&root, "")
}

fn dir_builder_to_items(dir: &DirBuilder, prefix: &str) -> Vec<TreeItem> {
    let mut items = Vec::new();
    for (name, node) in &dir.children {
        let full_id = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        if let Some(file) = &node.file {
            let lock = if file.encrypted { " 🔒" } else { "" };
            let label = format!("{name}  ({}){lock}", format_file_size(file.size));
            items.push(TreeItem::new(file.path.clone(), label));
        } else {
            let mut item = TreeItem::new(full_id.clone(), format!("{name}/"));
            for child in dir_builder_to_items(node, &full_id) {
                item = item.child(child);
            }
            items.push(item);
        }
    }
    items
}

fn render_pdf_stage(bytes: Vec<u8>, summary: PdfSummary) -> AnyElement {
    let text_mode = signal(false);
    let pdf_bytes: Arc<[u8]> = Arc::from(bytes);
    // Serve the PDF to an iframe via `fluxmail-att://` inside an inline HTML
    // shell loaded with `base_url = None` (`about:blank`): NSH's `Access::allows_webview`
    // grants `about:blank` for the main frame while rejecting custom schemes on
    // main-frame navigations, and `navigation_allowed` allows sub-frames (`!main`)
    // directly so WKWebView / WebView2 fetches the PDF through `url_scheme` with zero JS.
    let html_shell = format!(
        r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; frame-src {PDF_PREVIEW_SCHEME}:; object-src {PDF_PREVIEW_SCHEME}:; style-src 'unsafe-inline';">
<style>
html, body {{ margin: 0; padding: 0; width: 100%; height: 100%; overflow: hidden; background: transparent; }}
#frame {{ width: 100%; height: 100%; border: 0; display: block; }}
</style>
</head>
<body>
<iframe id="frame" src="{PDF_PREVIEW_SCHEME}://pdf/document.pdf"></iframe>
</body>
</html>"#
    );

    let meta_parts: Vec<String> = [
        summary.version.as_ref().map(|v| format!("PDF {v}")),
        summary.page_estimate.map(|p| format!("{p} pages")),
        summary.title.clone(),
        summary.author.clone(),
    ]
    .into_iter()
    .flatten()
    .collect();
    let meta_line = meta_parts.join(" · ");
    let extracted_text = summary.extracted_text;

    shrinks(view())
        .gap_2()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    text(meta_line)
                        .text_xs()
                        .text_color(move || theme().muted_foreground),
                )
                .child(mode_toggle_bar(
                    tr("mail.reader.attachment_view_pdf_native"),
                    tr("mail.reader.attachment_view_pdf_text"),
                    move || !text_mode.get(),
                    move |native| text_mode.set(!native),
                )),
        )
        .child(dynamic(move || {
            if text_mode.get() {
                let body = if extracted_text.is_empty() {
                    nsh_core::t!("mail.reader.attachment_pdf_fallback")
                } else {
                    extracted_text.clone()
                };
                shrinks(scroll())
                    .w_full()
                    .h(px(480.0))
                    .rounded(small_radius)
                    .bg(move || theme().muted.opacity(0.4))
                    .child(
                        view().p_4().child(
                            text(body)
                                .text_xs()
                                .line_height(LineHeight::Multiple(1.55))
                                .selectable(true)
                                .text_color(move || theme().popover_foreground),
                        ),
                    )
                    .into_element()
            } else {
                let data = Arc::clone(&pdf_bytes);
                let shell = html_shell.clone();
                shrinks(view())
                    .w_full()
                    .h(px(480.0))
                    .rounded(small_radius)
                    .overflow_hidden()
                    .border(HAIRLINE)
                    .border_color(move || theme().border)
                    .child(
                        web_view_html(shell, None)
                            .incognito(true)
                            .java_script_enabled(false)
                            .scrollable(true)
                            .allow_navigation::<&str>([])
                            .url_scheme(PDF_PREVIEW_SCHEME, move |req: WebResourceRequest| {
                                req.respond(WebResource::new("application/pdf", Arc::clone(&data)));
                            })
                            .on_unavailable(move |_: &str| text_mode.set(true))
                            .on_error(move |_: &str| text_mode.set(true))
                            .w_full()
                            .h_full(),
                    )
                    .into_element()
            }
        }))
        .into_element()
}

fn render_html_stage(sanitized_html: String) -> AnyElement {
    let doc = format!(
        r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src data:; style-src 'unsafe-inline'; script-src 'none';">
<style>body {{ font-family: -apple-system, BlinkMacSystemFont, sans-serif; padding: 16px; line-height: 1.5; }}</style>
</head>
<body>{sanitized_html}</body>
</html>"#
    );
    shrinks(view())
        .w_full()
        .h(px(460.0))
        .rounded(small_radius)
        .overflow_hidden()
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .child(
            web_view_html(doc, None)
                .incognito(true)
                .java_script_enabled(false)
                .scrollable(true)
                .allow_navigation::<&str>([])
                .w_full()
                .h_full(),
        )
        .into_element()
}

fn render_audio_stage(uri: String, mime: String) -> AnyElement {
    let playing = signal(false);
    let player_cell: Rc<RefCell<Option<AudioPlayer>>> = Rc::new(RefCell::new(Some(audio_player(
        &uri,
        PlayerSettings::default(),
    ))));
    let cleanup_cell = Rc::clone(&player_cell);
    cleanup(move || {
        cleanup_cell.borrow_mut().take();
    });

    view()
        .w_full()
        .p_6()
        .items_center()
        .justify_center()
        .gap_3()
        .rounded(small_radius)
        .bg(move || theme().muted.opacity(0.45))
        .child(icon(Icon::Music, IconSize::Lg).text_color(move || theme().primary))
        .child(
            text(mime)
                .text_xs()
                .text_color(move || theme().muted_foreground),
        )
        .child(
            sized_icon_label_button(Variant::Primary, ButtonSize::Sm, Icon::Play, move || {
                if playing.get() {
                    nsh_core::t!("mail.reader.attachment_pause")
                } else {
                    nsh_core::t!("mail.reader.attachment_play")
                }
            })
            .on_press(move || {
                let next = !playing.get_untracked();
                if let Some(player) = player_cell.borrow_mut().as_mut() {
                    if next {
                        player.play();
                    } else {
                        player.pause();
                    }
                }
                playing.set(next);
            }),
        )
        .into_element()
}

fn render_email_stage(
    subject: String,
    from: String,
    to: String,
    date: Option<String>,
    text_body: Option<String>,
    sanitized_html: Option<String>,
    inner_attachments: Vec<String>,
) -> AnyElement {
    let mut header = view()
        .p_3()
        .gap_1()
        .rounded(small_radius)
        .bg(move || theme().muted.opacity(0.45))
        .child(
            text(subject)
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().popover_foreground),
        );
    if !from.is_empty() {
        header = header.child(
            text(format!("From: {from}"))
                .text_xs()
                .text_color(move || theme().muted_foreground),
        );
    }
    if !to.is_empty() {
        header = header.child(
            text(format!("To: {to}"))
                .text_xs()
                .text_color(move || theme().muted_foreground),
        );
    }
    if let Some(date) = date {
        header = header.child(
            text(date)
                .text_xs()
                .text_color(move || theme().muted_foreground),
        );
    }
    if !inner_attachments.is_empty() {
        header = header.child(
            text(format!("Attachments: {}", inner_attachments.join(", ")))
                .text_xs()
                .text_color(move || theme().muted_foreground),
        );
    }

    let body = if let Some(html) = sanitized_html {
        render_html_stage(html)
    } else {
        shrinks(scroll())
            .w_full()
            .max_h(px(360.0))
            .rounded(small_radius)
            .bg(move || theme().muted.opacity(0.3))
            .child(
                view().p_3p5().child(
                    text(text_body.unwrap_or_default())
                        .text_xs()
                        .line_height(LineHeight::Multiple(1.55))
                        .selectable(true)
                        .text_color(move || theme().popover_foreground),
                ),
            )
            .into_element()
    };

    shrinks(view())
        .gap_3()
        .child(header)
        .child(body)
        .into_element()
}

fn render_calendar_stage(events: Vec<CalendarEventPreview>, raw_fallback: String) -> AnyElement {
    if events.is_empty() {
        return shrinks(scroll())
            .w_full()
            .max_h(px(440.0))
            .rounded(small_radius)
            .bg(move || theme().muted.opacity(0.35))
            .child(
                view()
                    .p_3()
                    .child(text(raw_fallback).text_xs().selectable(true)),
            )
            .into_element();
    }
    let mut col = view().gap_2p5();
    for ev in events {
        let mut card = view()
            .p_3p5()
            .gap_1()
            .rounded(small_radius)
            .bg(move || theme().muted.opacity(0.45))
            .child(
                text(ev.summary)
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(move || theme().popover_foreground),
            );
        if let Some(start) = ev.start {
            let line = match ev.end {
                Some(end) => format!("{start} → {end}"),
                None => start,
            };
            card = card.child(
                text(line)
                    .text_xs()
                    .text_color(move || theme().muted_foreground),
            );
        }
        if let Some(loc) = ev.location {
            card = card.child(
                text(loc)
                    .text_xs()
                    .text_color(move || theme().muted_foreground),
            );
        }
        if let Some(org) = ev.organizer {
            card = card.child(
                text(org)
                    .text_xs()
                    .text_color(move || theme().muted_foreground),
            );
        }
        if let Some(desc) = ev.description {
            card = card.child(
                text(desc)
                    .text_xs()
                    .selectable(true)
                    .text_color(move || theme().popover_foreground),
            );
        }
        col = col.child(card);
    }
    shrinks(scroll())
        .w_full()
        .max_h(px(460.0))
        .child(col)
        .into_element()
}

fn render_contact_stage(cards: Vec<ContactCardPreview>, raw_fallback: String) -> AnyElement {
    if cards.is_empty() {
        return shrinks(scroll())
            .w_full()
            .max_h(px(440.0))
            .rounded(small_radius)
            .bg(move || theme().muted.opacity(0.35))
            .child(
                view()
                    .p_3()
                    .child(text(raw_fallback).text_xs().selectable(true)),
            )
            .into_element();
    }
    let mut col = view().gap_2p5();
    for card_data in cards {
        let mut card = view()
            .p_3p5()
            .gap_1()
            .rounded(small_radius)
            .bg(move || theme().muted.opacity(0.45))
            .child(
                text(card_data.full_name)
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(move || theme().popover_foreground),
            );
        if let Some(org) = card_data.org {
            card = card.child(
                text(org)
                    .text_xs()
                    .text_color(move || theme().muted_foreground),
            );
        }
        if let Some(title) = card_data.title {
            card = card.child(
                text(title)
                    .text_xs()
                    .text_color(move || theme().muted_foreground),
            );
        }
        for email in card_data.emails {
            card = card.child(
                text(email)
                    .text_xs()
                    .selectable(true)
                    .text_color(move || theme().popover_foreground),
            );
        }
        for phone in card_data.phones {
            card = card.child(
                text(phone)
                    .text_xs()
                    .selectable(true)
                    .text_color(move || theme().popover_foreground),
            );
        }
        col = col.child(card);
    }
    shrinks(scroll())
        .w_full()
        .max_h(px(460.0))
        .child(col)
        .into_element()
}

fn render_truncation_footer(
    truncated: Option<String>,
    on_load_full: Rc<dyn Fn()>,
) -> Option<AnyElement> {
    truncated.map(|limit| {
        view()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                text(move || {
                    nsh_core::t!("mail.reader.attachment_truncated", size = limit.as_str())
                })
                .text_xs()
                .text_color(move || theme().muted_foreground),
            )
            .child(
                sized_button(
                    Variant::Ghost,
                    ButtonSize::Xs,
                    tr("mail.reader.attachment_load_full"),
                )
                .on_press(move || on_load_full()),
            )
            .into_element()
    })
}
