//! The reading pane: its toolbar of round buttons in capsule groups, the
//! message's envelope, and its plain text in a centered reading column.

use std::rc::Rc;

use nsh_base::{ButtonElement, PopoverEvent, button, input, theme};
use nsh_core::{
    LineHeight,
    element::{Style, StyleRefinement, web_view_html},
    prelude::*,
    web_resource::WebResourceRequest,
};

use super::{
    avatar::sender_avatar,
    button::{
        ButtonSize, CopyDone, CopyFeedback, Variant, copy_button, sized_button,
        sized_icon_label_button,
    },
    dialog::{ModalPlacement, dialog_footer, dialog_header, modal},
    icon::{Icon, IconSize, icon},
    menu::{check_menu_item, popover, trailing_menu},
    motion::{
        FAST_MS, PRESS_SCALE, PRESS_SCALE_ICON, RISE_SM, SOFT_SETTLE, fade_in, rise_in,
        spinner_animation, swap_in,
    },
    state::loading_state,
    tabs::{TabsVariant, tab_item, tab_list},
    tokens::{
        DIALOG_WIDTH, DISABLED_OPACITY, GROUP_BUTTON, GROUP_INSET, GUTTER, HAIRLINE,
        READING_MAX_WIDTH, RING_WIDTH, control_height, small_radius, strip_button, touch_slop,
        touch_slop_across,
    },
    tooltip::tip,
};
use crate::{
    i18n::tr,
    mail_security::{
        AttachmentKind, BlockedResource, BlockedResourceKind, CID_SCHEME, LinkWarning,
        READER_BRIDGE_JS, ReaderTheme, RemoteResourcePolicy, format_file_size,
    },
};
/// Keep each capsule intact as the reading column narrows.
pub(crate) fn toolbar() -> View {
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_2()
        .px(GUTTER)
        .py_2p5()
        .border_b(HAIRLINE)
        .border_color(move || theme().border)
}

/// A capsule holding related round buttons, with a crisp hairline border
/// and subtle elevation.
pub(crate) fn toolbar_group() -> View {
    view()
        .flex_row()
        .items_center()
        .gap_0p5()
        .p(GROUP_INSET)
        .rounded_full()
        .bg(move || theme().card)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .shadow_xs()
}

/// A round button of a toolbar group showing `glyph` (tracked: a toggle's
/// glyph follows its state, the new one growing in), named `name` for
/// screen readers and its tooltip.
pub(crate) fn toolbar_button(
    glyph: impl Fn() -> (Icon, Option<AdaptiveColor>) + 'static,
    name: impl Fn() -> String + Copy + 'static,
) -> ButtonElement {
    let [x1, y1, x2, y2] = SOFT_SETTLE;
    let reduced = reduce_motion();
    button()
        .items_center()
        .justify_center()
        .size(strip_button(GROUP_BUTTON))
        .hit_slop(touch_slop_across(strip_button(GROUP_BUTTON)))
        .rounded_full()
        .accessibility_label(move || Some(SharedString::from(name())))
        .hover(|s| s.bg(move || theme().foreground.opacity(0.08)))
        .active(|s| s.bg(move || theme().foreground.opacity(0.12)))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .disabled_style(|s| s.opacity(DISABLED_OPACITY))
        .when(!reduced, |button| {
            button
                .transition()
                .duration(FAST_MS)
                .ease_bezier(x1, y1, x2, y2)
                .active(|s| s.scale(PRESS_SCALE_ICON))
        })
        .when(is_desktop(), |button| {
            button.tooltip(tip(name, Placement::Bottom))
        })
        .child(dynamic(move || {
            let (glyph, tint) = glyph();
            let entrance = motion().entering(swap_in());
            view().bind_motion(&entrance).child(
                icon(glyph, IconSize::Md)
                    .text_color(move || tint.unwrap_or_else(|| theme().foreground))
                    .when(!reduced && glyph == Icon::Loader, |glyph| {
                        glyph.animation(spinner_animation())
                    }),
            )
        }))
}

pub(crate) fn read_button(seen: impl Fn() -> bool + Copy + 'static) -> ButtonElement {
    toolbar_button(
        move || (if seen() { Icon::Mail } else { Icon::MailOpen }, None),
        move || {
            nsh_core::t!(if seen() {
                "mail.reader.mark_unread"
            } else {
                "mail.reader.mark_read"
            })
        },
    )
}

pub(crate) fn star_button(starred: impl Fn() -> bool + Copy + 'static) -> ButtonElement {
    toolbar_button(
        move || {
            if starred() {
                (Icon::StarFilled, Some(super::star_color()))
            } else {
                (Icon::Star, None)
            }
        },
        move || {
            nsh_core::t!(if starred() {
                "mail.reader.unstar"
            } else {
                "mail.reader.star"
            })
        },
    )
}

pub(crate) fn delete_button(name: impl Fn() -> String + Copy + 'static) -> ButtonElement {
    toolbar_button(|| (Icon::Trash, Some(theme().destructive)), name)
}

/// One scroll owner holds the envelope, header-level security notices, hairline
/// trust boundary, body and conversation, centered at a comfortable width.
/// A new message starts at the top without translating its scroll contents.
pub(crate) fn message(
    hovered: Signal<Option<SharedString>>,
    envelope: impl IntoElement,
    notices: impl IntoElement,
    body: impl IntoElement,
    conversation: impl IntoElement,
) -> View {
    let reading = scroll().test_id("reader-scroll").flex_1().child(
        view()
            .w_full()
            .flex_grow(1.0)
            .max_w(READING_MAX_WIDTH)
            .self_center()
            .gap_4()
            .px_8()
            .pt_6()
            .pb_safe_area_plus(px(32.0))
            .when(!reduce_motion(), |column| {
                column.bind_motion(&motion().entering(fade_in(FAST_MS)))
            })
            .child(view().gap_3().child(envelope).child(notices))
            .child(view().h(HAIRLINE).bg(move || theme().border))
            .child(
                view()
                    .flex_grow(1.0)
                    .gap_4()
                    .child(body)
                    .child(conversation),
            ),
    );
    view()
        .relative()
        .flex_1()
        .min_h(px(0.0))
        .child(reading)
        .child(link_hover_bar(hovered))
}

/// Keep the indicator in view even when a cached document spans many screens.
pub(crate) fn body_slot(
    loading: impl Fn() -> bool + Copy + 'static,
    content: impl IntoElement,
) -> impl IntoElement {
    view()
        .relative()
        .style_when(loading, |s| s.flex_grow(1.0))
        .w_full()
        .child(content)
        .child(when(loading, || {
            view()
                .absolute()
                .inset_0()
                .max_h(px(320.0))
                .items_center()
                .justify_center()
                .child(loading_state("mail.reader.loading"))
        }))
}

/// The envelope: the subject large on top, then the sender's avatar and
/// identity with the date at the line's end, and the other envelope fields
/// below them.
pub(crate) fn envelope(
    subject: impl IntoReactive<SharedString>,
    initials: SharedString,
    sender: impl IntoElement,
    date: Option<SharedString>,
    fields: impl IntoElement,
) -> impl IntoElement {
    view()
        .gap_4()
        .child(
            text(subject)
                .text_2xl()
                .font_weight(FontWeight::BOLD)
                .role(AccessibilityRole::Header)
                .selectable(true)
                .text_color(move || theme().card_foreground),
        )
        .child(
            view()
                .flex_row()
                .items_start()
                .gap_3()
                .child(sender_avatar(move || initials.to_string()))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap_1()
                        .child(
                            // One line while it fits: who it is from grows, so
                            // the date ends the line. Else the date goes under
                            // them, and the address under the name when those
                            // two do not fit either; each is cut before it runs
                            // past the column.
                            view()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap_x_2()
                                .child(
                                    view()
                                        .flex_grow(1.0)
                                        .flex_shrink(1.0)
                                        .min_w(px(0.0))
                                        .items_start()
                                        .child(sender),
                                )
                                .child(date.map(|date| {
                                    text(date)
                                        .flex_shrink(1.0)
                                        .truncate()
                                        .text_xs()
                                        .tabular_nums()
                                        .text_color(move || theme().muted_foreground)
                                })),
                        )
                        .child(fields),
                ),
        )
}

/// The sender's name and address wrap independently when space is tight.
pub(crate) fn envelope_sender(
    sender: SharedString,
    address: Option<SharedString>,
    selectable: bool,
) -> View {
    view()
        .flex_row()
        .flex_wrap()
        .min_w(px(0.0))
        .items_center()
        .gap_x_2()
        .child(
            text(sender)
                .flex_shrink(1.0)
                .truncate()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .selectable(selectable)
                .text_color(move || theme().card_foreground),
        )
        .child(address.map(|address| {
            text(address)
                .flex_shrink(1.0)
                .truncate()
                .text_xs()
                .selectable(selectable)
                .text_color(move || theme().muted_foreground)
        }))
}

/// One recipient's envelope text, also used by compact address controls.
pub(crate) fn envelope_address(value: SharedString, selectable: bool) -> Text {
    text(value)
        .flex_shrink(1.0)
        .text_xs()
        .selectable(selectable)
        .text_color(move || theme().card_foreground)
}

/// The lines of the envelope under the sender, each what it is (a key) and
/// who. The names share one column, as wide as the longest of them, so the
/// values start on one edge in every language.
pub(crate) fn envelope_fields(
    fields: impl IntoIterator<Item = (&'static str, AnyElement)>,
) -> impl IntoElement {
    view()
        .pt_1()
        .grid()
        .grid_template_columns(SharedString::from("auto minmax(0px, 1fr)"))
        .gap_x_1p5()
        .gap_y_0p5()
        .children(fields.into_iter().flat_map(|(name, value)| {
            [
                view()
                    .min_h(person_trigger_height())
                    .justify_center()
                    .child(
                        text(tr(name))
                            .text_xs()
                            .text_color(move || theme().muted_foreground),
                    )
                    .into_element(),
                value,
            ]
        }))
}

fn person_trigger_height() -> Points {
    if is_desktop() {
        px(20.0)
    } else {
        control_height()
    }
}

/// The focusable semantic trigger of a person popover. The popover installs
/// its own press handler and expanded state on this native element.
pub(crate) fn person_trigger(label: SharedString, content: impl IntoElement) -> View {
    let [x1, y1, x2, y2] = SOFT_SETTLE;
    view()
        .role(AccessibilityRole::Button)
        .label(label)
        .focusable(true)
        .cursor_pointer()
        .min_h(person_trigger_height())
        .min_w(px(0.0))
        .justify_center()
        .rounded(small_radius)
        .hover(|s| s.bg(move || theme().foreground.opacity(0.08)))
        .active(|s| s.bg(move || theme().foreground.opacity(0.12)))
        .expanded_style(Style::from(
            StyleRefinement::default().bg(move || theme().foreground.opacity(0.12)),
        ))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .when(!reduce_motion(), |trigger| {
            trigger
                .transition()
                .duration(FAST_MS)
                .ease_bezier(x1, y1, x2, y2)
                .active(|s| s.scale(PRESS_SCALE))
        })
        .child(content)
}

/// An anchored card that moves keyboard focus into its actions and lets the
/// popover restore it to the corresponding address on dismissal.
pub(crate) fn person_popover(
    trigger: impl IntoElement,
    open: Signal<bool>,
    first_action: ElementRef,
    content: impl IntoElement + 'static,
) -> impl IntoElement {
    popover(trigger, Align::Start, px(344.0), content)
        .margin(px(8.0))
        .min_w(px(0.0))
        .max_w(percentage(1.0))
        .flex_shrink(1.0)
        .open(move || Some(open.get()))
        .on_open_change(move |event: &PopoverEvent| {
            if let PopoverEvent::OpenChange(next, _) = event {
                open.set(*next);
            }
        })
        .on_open(move || first_action.focus())
}

/// Identity at the top of a contextual person card. Keep the message's
/// actual mailbox legible and selectable, including when cards match it.
pub(crate) fn person_identity(name: SharedString, address: SharedString) -> View {
    let initials = if name.is_empty() {
        address.clone()
    } else {
        name.clone()
    };
    view()
        .flex_row()
        .items_start()
        .gap_3()
        .child(sender_avatar(move || initials.to_string()))
        .child(
            view()
                .min_w(px(0.0))
                .flex_1()
                .gap_0p5()
                .child((!name.is_empty()).then(|| {
                    text(name)
                        .role(AccessibilityRole::Header)
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .selectable(true)
                        .text_color(move || theme().popover_foreground)
                }))
                .child(
                    text(address)
                        .selectable(true)
                        .text_sm()
                        .text_color(move || theme().popover_foreground),
                ),
        )
}

/// The name and identifying details of a matching card or an add-address
/// destination, with storage source kept visible for duplicate names.
pub(crate) fn person_match(
    name: SharedString,
    detail: SharedString,
    source: impl IntoReactive<SharedString>,
) -> View {
    view()
        .flex_1()
        .min_w(px(0.0))
        .gap_0p5()
        .child(text(name).text_sm().font_weight(FontWeight::MEDIUM))
        .child((!detail.is_empty()).then(|| {
            text(detail)
                .text_xs()
                .text_color(move || theme().muted_foreground)
        }))
        .child(
            text(source)
                .text_xs()
                .text_color(move || theme().muted_foreground),
        )
}

/// A full-width saved-card choice in the add-to-existing picker.
pub(crate) fn person_picker_row(label: SharedString, content: impl IntoElement) -> ButtonElement {
    button()
        .accessibility_label(label)
        .min_h(control_height())
        .justify_center()
        .px_2()
        .py_1()
        .rounded(small_radius)
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().foreground.opacity(0.12)))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .disabled_style(|s| s.opacity(DISABLED_OPACITY))
        .child(content)
}

pub(crate) fn person_card_section() -> View {
    view()
        .gap_2()
        .pt_3()
        .border_t(HAIRLINE)
        .border_color(move || theme().border)
}

pub(crate) fn person_copy_button(on_copy: impl Fn(CopyDone) + 'static) -> ButtonElement {
    let feedback = CopyFeedback::new();
    copy_button(ButtonSize::Sm, tr("contacts.person.copy"), move || {
        feedback.state(())
    })
    .on_press(move || on_copy(feedback.begin(())))
}

/// MIME text is passed straight to the native text element, with no markup or
/// automatic links. Make the whole body selectable and leave line breaks intact.
pub(crate) fn plain_text(value: SharedString) -> impl IntoElement {
    text(value)
        .text_base()
        .line_height(LineHeight::Multiple(1.6))
        .selectable(true)
        .text_color(move || theme().card_foreground)
}

/// The reply bar's send button, with a pointer.
const QUICK_REPLY_BUTTON: Points = px(26.0);

/// The download button at the end of an attachment's card.
const ATTACHMENT_ACTION: Points = px(30.0);

/// An attachment's card: every card of a message is this wide, so they
/// line up as a grid however long their names run.
const ATTACHMENT_CARD_WIDTH: Points = px(248.0);

/// Compact native reply input pinned to the bottom of the reading pane.
pub(crate) fn quick_reply_bar(
    draft: Signal<String>,
    on_submit: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let reduced = reduce_motion();
    let [x1, y1, x2, y2] = SOFT_SETTLE;
    let submit_btn = button()
        .size(strip_button(QUICK_REPLY_BUTTON))
        .hit_slop(touch_slop(strip_button(QUICK_REPLY_BUTTON)))
        .flex_shrink(0.0)
        .items_center()
        .justify_center()
        .rounded(small_radius)
        .bg(move || theme().primary)
        .hover(|s| s.bg(move || theme().primary.opacity(0.9)))
        .active(|s| s.bg(move || theme().primary.opacity(0.8)))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .accessibility_label(move || {
            Some(SharedString::from(nsh_core::t!("mail.reader.send_reply")))
        })
        .when(!reduced, |btn| {
            btn.transition()
                .duration(FAST_MS)
                .ease_bezier(x1, y1, x2, y2)
                .active(|s| s.scale(PRESS_SCALE_ICON))
        })
        .on_press(on_submit)
        .child(icon(Icon::ArrowRight, IconSize::Sm).text_color(move || theme().primary_foreground));
    view().px(GUTTER).pb_3().pt_2().child(
        view()
            .w_full()
            .max_w(READING_MAX_WIDTH)
            .self_center()
            .flex_row()
            .items_center()
            .gap_2()
            .ps_3()
            .pe_1p5()
            .py_1p5()
            .rounded(move || theme().radius)
            .bg(move || theme().muted.opacity(0.45))
            .border(HAIRLINE)
            .border_color(move || theme().border)
            .focus_within(|s| {
                s.bg(move || theme().card)
                    .ring(RING_WIDTH)
                    .ring_color(move || theme().ring)
            })
            .child(icon(Icon::Reply, IconSize::Sm).text_color(move || theme().muted_foreground))
            .child(
                input()
                    .label(tr("mail.reader.quick_reply"))
                    .flex_1()
                    .min_w(px(0.0))
                    .self_stretch()
                    .value(move || draft.get())
                    .placeholder(tr("mail.reader.quick_reply"))
                    .on_change(move |next: &str| draft.set(next.to_owned()))
                    .on_submit(move |_: &str| on_submit())
                    .text_sm()
                    .text_color(move || theme().foreground)
                    .placeholder_color(move || color(theme().muted_foreground)),
            )
            .child(submit_btn),
    )
}

/// Resolves the current theme colors for the sandboxed HTML email shell.
pub(crate) fn reader_theme() -> ReaderTheme {
    let current = theme();
    let background = color(current.card);
    ReaderTheme {
        background,
        foreground: color(current.card_foreground),
        muted_foreground: color(current.muted_foreground),
        border: color(current.border),
        link: color(current.primary),
        quote_bg: color(current.muted),
        dark: background.l < 0.5,
    }
}

/// High-visibility warning bar shown when a message is flagged `$Phishing`.
pub(crate) fn phishing_banner() -> impl IntoElement {
    view()
        .flex_row()
        .items_start()
        .gap_2p5()
        .ps_3()
        .pe_3p5()
        .py_2p5()
        .rounded(small_radius)
        .bg(move || theme().destructive.opacity(0.06))
        .border_l(px(3.0))
        .border_color(move || theme().destructive)
        .child(
            icon(Icon::ShieldAlert, IconSize::Sm)
                .mt_0p5()
                .text_color(move || theme().destructive),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    text(tr("mail.reader.phishing_title"))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().destructive),
                )
                .child(
                    text(tr("mail.reader.phishing_hint"))
                        .text_xs()
                        .line_height(LineHeight::Multiple(1.45))
                        .text_color(move || theme().card_foreground),
                ),
        )
}

/// Compact, low-profile privacy bar sitting in the envelope header zone above
/// the hairline trust boundary. Informs the user about blocked remote content
/// or stripped tracking pixels, lets advanced users inspect the raw blocked
/// source offline without leaking privacy, and offers one-time or persistent
/// allow actions.
#[expect(
    clippy::too_many_arguments,
    reason = "privacy bar combines blocked counts, loading state, sender capability, and three action callbacks"
)]
pub(crate) fn remote_content_banner(
    blocked: u32,
    trackers: u32,
    hidden_images: u32,
    loading: impl Fn() -> bool + Copy + 'static,
    can_allow_sender: bool,
    can_inspect: bool,
    on_inspect: impl Fn() + 'static,
    on_load_once: impl Fn() + 'static,
    on_always_allow: impl Fn() + 'static,
) -> impl IntoElement {
    let summary = move || {
        if blocked == 1 {
            nsh_core::t!("mail.reader.remote_blocked_one")
        } else if blocked > 1 {
            nsh_core::t!("mail.reader.remote_blocked_many", count = blocked)
        } else if trackers > 0 {
            nsh_core::t!("mail.reader.trackers_blocked", count = trackers)
        } else {
            nsh_core::t!("mail.reader.hidden_images_blocked", count = hidden_images)
        }
    };
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_2()
        .px_3()
        .py_1p5()
        .rounded(small_radius)
        .bg(move || theme().muted.opacity(0.5))
        .child(
            view()
                .flex_1()
                .min_w(px(180.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .child(
                    icon(Icon::ShieldCheck, IconSize::Sm)
                        .text_color(move || theme().muted_foreground),
                )
                .child(
                    text(summary)
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().card_foreground),
                )
                .child((blocked > 0 && trackers > 0).then(move || {
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(
                            text("·")
                                .text_xs()
                                .text_color(move || theme().muted_foreground),
                        )
                        .child(
                            text(move || {
                                nsh_core::t!("mail.reader.trackers_detected", count = trackers)
                            })
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(move || theme().destructive),
                        )
                }))
                .child(
                    (blocked == 0 && trackers > 0 && hidden_images > 0).then(move || {
                        view()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .child(
                                text("·")
                                    .text_xs()
                                    .text_color(move || theme().muted_foreground),
                            )
                            .child(
                                text(move || {
                                    nsh_core::t!(
                                        "mail.reader.hidden_images_blocked",
                                        count = hidden_images
                                    )
                                })
                                .text_xs()
                                .text_color(move || theme().muted_foreground),
                            )
                    }),
                ),
        )
        // Each command wraps on its own, so none runs past a narrow pane.
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .flex_shrink(1.0)
                .min_w(px(0.0))
                .items_center()
                .gap_1()
                .child(can_inspect.then(move || {
                    sized_icon_label_button(
                        Variant::Ghost,
                        ButtonSize::Sm,
                        Icon::Code,
                        tr("mail.reader.inspect_blocked"),
                    )
                    .on_press(on_inspect)
                }))
                .child((blocked > 0).then(move || {
                    sized_button(Variant::Outline, ButtonSize::Sm, move || {
                        if loading() {
                            nsh_core::t!("mail.reader.loading_remote")
                        } else {
                            nsh_core::t!("mail.reader.load_remote_once")
                        }
                    })
                    .disabled(loading)
                    .on_press(on_load_once)
                }))
                .child((blocked > 0 && can_allow_sender).then(move || {
                    sized_button(
                        Variant::Ghost,
                        ButtonSize::Sm,
                        tr("mail.reader.always_allow_sender"),
                    )
                    .disabled(loading)
                    .on_press(on_always_allow)
                })),
        )
}

/// Pill-styled action button shown below the message header only when the
/// loaded message's language differs from the user's configured target
/// language.
pub(crate) fn translate_action_bar(on_translate: impl Fn() + 'static) -> impl IntoElement {
    let entrance = motion().entering(rise_in(RISE_SM, FAST_MS, 0.0));
    view()
        .flex_row()
        .items_center()
        .justify_end()
        .bind_motion(&entrance)
        .child(
            button()
                .flex_row()
                .items_center()
                .gap_1p5()
                .h(px(30.0))
                .px_3()
                .rounded_full()
                .bg(move || theme().card)
                .border_1()
                .border_color(move || theme().border)
                .hover(|s| s.bg(move || theme().accent.opacity(0.6)))
                .active(|s| s.bg(move || theme().accent))
                .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
                .on_press(on_translate)
                .child(
                    icon(Icon::Languages, IconSize::Sm).text_color(move || theme().card_foreground),
                )
                .child(
                    text(tr("mail.reader.translate"))
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().card_foreground),
                ),
        )
}

/// Compact bar shown above the message body while translating or displaying a
/// translation. Lets the reader toggle between original and translated text,
/// switch target language on the fly, or dismiss the translation.
pub(crate) fn translation_banner(
    loading: bool,
    showing_translated: bool,
    summary: SharedString,
    current_target_code: String,
    on_toggle: impl Fn() + 'static,
    on_select_target: impl Fn(crate::store::TranslationTarget) + Copy + 'static,
    on_dismiss: impl Fn() + 'static,
) -> impl IntoElement {
    let reduced = reduce_motion();
    let entrance = motion().entering(rise_in(RISE_SM, FAST_MS, 0.0));
    let lang_trigger = view()
        .flex_row()
        .items_center()
        .gap_1()
        .px_2()
        .py_1()
        .rounded(small_radius)
        .hover(|s| s.bg(move || theme().accent.opacity(0.6)))
        .active(|s| s.bg(move || theme().accent))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .role(AccessibilityRole::Button)
        .label(move || SharedString::from(nsh_core::t!("mail.reader.change_language")))
        .focusable(true)
        .child(
            text(crate::store::TranslationTarget::display_name(
                &current_target_code,
            ))
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(move || theme().card_foreground),
        )
        .child(icon(Icon::ChevronDown, IconSize::Sm).text_color(move || theme().muted_foreground));

    let mut lang_menu = trailing_menu(lang_trigger);
    for target in crate::store::TranslationTarget::EXPLICIT {
        let target_code = target.resolved_code();
        let is_current = current_target_code.eq_ignore_ascii_case(&target_code);
        lang_menu = lang_menu.child(check_menu_item(
            tr(target.label_key()),
            move || is_current,
            move || on_select_target(target),
        ));
    }

    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_2()
        .px_3()
        .py_1p5()
        .rounded(small_radius)
        .bg(move || theme().muted.opacity(0.5))
        .bind_motion(&entrance)
        .accessibility_state(move || AccessibilityState {
            busy: loading,
            ..AccessibilityState::default()
        })
        .child(
            view()
                .flex_1()
                .min_w(px(180.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .child(
                    icon(
                        if loading {
                            Icon::Loader
                        } else {
                            Icon::Languages
                        },
                        IconSize::Sm,
                    )
                    .text_color(move || theme().primary)
                    .when(!reduced && loading, |glyph| {
                        glyph.animation(spinner_animation())
                    }),
                )
                .child(
                    text(summary)
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().card_foreground),
                ),
        )
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .flex_shrink(1.0)
                .min_w(px(0.0))
                .items_center()
                .gap_1()
                .child((!loading).then(move || {
                    sized_button(
                        Variant::Outline,
                        ButtonSize::Sm,
                        tr(if showing_translated {
                            "mail.reader.show_original"
                        } else {
                            "mail.reader.show_translation"
                        }),
                    )
                    .on_press(on_toggle)
                }))
                .child((!loading).then_some(lang_menu))
                .child(
                    button()
                        .size(px(24.0))
                        .items_center()
                        .justify_center()
                        .rounded(small_radius)
                        .hover(|s| s.bg(move || theme().accent.opacity(0.6)))
                        .active(|s| s.bg(move || theme().accent))
                        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
                        .accessibility_label(move || {
                            Some(SharedString::from(nsh_core::t!(
                                "mail.reader.dismiss_translation"
                            )))
                        })
                        .on_press(on_dismiss)
                        .child(
                            icon(Icon::Close, IconSize::Sm)
                                .text_color(move || theme().muted_foreground),
                        ),
                ),
        )
}

/// Data needed to render one attachment card.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct AttachmentCardData {
    pub name: SharedString,
    pub size_text: SharedString,
    pub kind: AttachmentKind,
    pub location: fluxmail_proto::AttachmentLocation,
    pub dangerous: bool,
}

/// The attachment strip above the message body: count + total size, optional
/// "Save all" button, and the attachments' `cards` in rows that wrap at the
/// reading column's edge.
pub(crate) fn attachments_section(
    count: usize,
    total_bytes: u64,
    saving_all: impl Fn() -> bool + Copy + 'static,
    on_save_all: impl Fn() + 'static,
    cards: impl IntoIterator<Item = impl IntoElement>,
) -> impl IntoElement {
    let size_label = format_file_size(total_bytes);
    let heading = move || {
        if count == 1 {
            nsh_core::t!("mail.reader.attachments_one", size = size_label.as_str())
        } else {
            nsh_core::t!(
                "mail.reader.attachments_many",
                count = count,
                size = size_label.as_str()
            )
        }
    };
    view()
        .gap_2p5()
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
                        .gap_1p5()
                        .child(
                            icon(Icon::Paperclip, IconSize::Sm)
                                .text_color(move || theme().muted_foreground),
                        )
                        .child(
                            text(heading)
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .tabular_nums()
                                .text_color(move || theme().muted_foreground),
                        ),
                )
                .child((count >= 2).then(move || {
                    sized_icon_label_button(
                        Variant::Ghost,
                        ButtonSize::Sm,
                        Icon::Download,
                        tr("mail.reader.attachment_save_all"),
                    )
                    .disabled(saving_all)
                    .on_press(on_save_all)
                })),
        )
        .child(view().flex_row().flex_wrap().gap_2().children(cards))
}

/// One tactile attachment card: clicking the card previews the file; the
/// trailing download icon saves it directly via the system save dialog.
pub(crate) fn attachment_card(
    data: AttachmentCardData,
    downloading: impl Fn() -> bool + 'static,
    on_preview: impl Fn() + 'static,
    on_download: impl Fn() + 'static,
) -> impl IntoElement {
    let reduced = reduce_motion();
    let [x1, y1, x2, y2] = SOFT_SETTLE;
    let (glyph, tint_kind) = match data.kind {
        AttachmentKind::Pdf => (Icon::FileText, 0u8),
        AttachmentKind::Image => (Icon::Image, 1u8),
        AttachmentKind::Video => (Icon::Film, 1u8),
        AttachmentKind::Audio => (Icon::Music, 3u8),
        AttachmentKind::Spreadsheet => (Icon::Table, 5u8),
        AttachmentKind::Document => (Icon::FileText, 1u8),
        AttachmentKind::Archive => (Icon::FileArchive, 2u8),
        AttachmentKind::Email => (Icon::Mail, 1u8),
        AttachmentKind::Calendar => (Icon::Calendar, 5u8),
        AttachmentKind::Text => (Icon::Code, 3u8),
        AttachmentKind::Other => (Icon::File, 4u8),
    };
    let tint = move || {
        let t = theme();
        match tint_kind {
            0 => t.destructive,
            1 => t.primary,
            2 => t.color("star").unwrap_or(t.primary),
            3 => t.color("avatar-3").unwrap_or(t.primary),
            5 => t.color("avatar-2").unwrap_or(t.primary),
            _ => t.muted_foreground,
        }
    };
    let preview_name = data.name.clone();
    let download_name = data.name.clone();
    let download_tip_name = data.name.clone();
    let dangerous = data.dangerous;
    let is_remote = !data.location.is_local();
    let preview_area = button()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap_2p5()
        .ps_2p5()
        .pe_1p5()
        .py_2()
        .rounded_l(small_radius)
        .hover(|s| s.bg(move || theme().accent.opacity(0.6)))
        .active(|s| s.bg(move || theme().accent))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .accessibility_label(move || {
            Some(SharedString::from(nsh_core::t!(
                "mail.reader.attachment_preview",
                name = preview_name.as_ref()
            )))
        })
        .when(!reduced, |btn| {
            btn.transition()
                .duration(FAST_MS)
                .ease_bezier(x1, y1, x2, y2)
                .active(|s| s.scale(PRESS_SCALE))
        })
        .on_press(on_preview)
        .child(
            view()
                .size(px(32.0))
                .flex_shrink(0.0)
                .items_center()
                .justify_center()
                .rounded(small_radius)
                .bg(move || tint().opacity(0.12))
                .child(icon(glyph, IconSize::Md).text_color(tint)),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    text(data.name)
                        .truncate()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().card_foreground),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1p5()
                        .child(
                            text(data.size_text)
                                .text_xs()
                                .tabular_nums()
                                .text_color(move || theme().muted_foreground),
                        )
                        .child(is_remote.then(|| {
                            view().flex_row().items_center().gap_1().child(
                                icon(Icon::Cloud, IconSize::Sm)
                                    .text_color(move || theme().muted_foreground),
                            )
                        }))
                        .child(dangerous.then(|| {
                            view()
                                .flex_row()
                                .items_center()
                                .gap_1()
                                .child(
                                    text("·")
                                        .text_xs()
                                        .text_color(move || theme().muted_foreground),
                                )
                                .child(
                                    text(tr("mail.reader.attachment_caution"))
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(move || theme().destructive),
                                )
                        })),
                ),
        );

    let download_btn = button()
        .size(ATTACHMENT_ACTION)
        .hit_slop(touch_slop(ATTACHMENT_ACTION))
        .me_1p5()
        .flex_shrink(0.0)
        .items_center()
        .justify_center()
        .rounded(small_radius)
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().accent.opacity(0.85)))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .disabled(downloading)
        .disabled_style(|s| s.opacity(DISABLED_OPACITY))
        .accessibility_label(move || {
            Some(SharedString::from(nsh_core::t!(
                "mail.reader.attachment_download",
                name = download_name.as_ref()
            )))
        })
        .when(!reduced, |btn| {
            btn.transition()
                .duration(FAST_MS)
                .ease_bezier(x1, y1, x2, y2)
                .active(|s| s.scale(PRESS_SCALE_ICON))
        })
        .when(is_desktop(), |btn| {
            btn.tooltip(tip(
                move || {
                    nsh_core::t!(
                        "mail.reader.attachment_download",
                        name = download_tip_name.as_ref()
                    )
                },
                Placement::Top,
            ))
        })
        .on_press(on_download)
        .child(icon(Icon::Download, IconSize::Sm).text_color(move || theme().muted_foreground));

    view()
        .flex_row()
        .items_center()
        .w(ATTACHMENT_CARD_WIDTH)
        // Where one column shows at a time a card is alone on its line,
        // and takes it.
        .flex_grow(move || {
            if !is_desktop() && horizontal_size_class() == SizeClass::Compact {
                1.0_f32
            } else {
                0.0
            }
        })
        .rounded(move || theme().radius)
        .bg(move || theme().card)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .shadow_xs()
        .child(preview_area)
        .child(download_btn)
}

/// Sandboxed HTML email view: strict CSP, ephemeral incognito session, zero
/// remote navigation, custom `fluxmail-cid://` scheme for inline parts, and
/// auto-sizing height synchronized with the parent scroll container.
pub(crate) fn html_body(
    html_doc: String,
    height: Signal<f32>,
    ready: Signal<bool>,
    on_message: impl Fn(&str) + 'static,
    on_unavailable: impl Fn(&str) + 'static,
    cid_handler: impl Fn(WebResourceRequest) + Send + Sync + 'static,
) -> impl IntoElement {
    web_view_html(html_doc, None)
        .test_id("reader-html")
        .w_full()
        .h(move || px(height.get()))
        .incognito(true)
        .scrollable(false)
        .allow_navigation::<&str>([])
        .injected_java_script(READER_BRIDGE_JS)
        .url_scheme(CID_SCHEME, cid_handler)
        .on_load_start(move |_: &WebNavigation| ready.set(false))
        .on_load(move |_: &WebNavigation| ready.set(true))
        .on_message(on_message)
        .on_error(move |message: &str| {
            if !ready.get_untracked() {
                on_unavailable(message);
            }
        })
}

/// Subtle floating URL preview pill shown while hovering a link in the reader.
fn link_hover_bar(hovered: Signal<Option<SharedString>>) -> impl IntoElement {
    dynamic(move || {
        hovered.get().map(|url| {
            view()
                .absolute()
                .pointer_events(PointerEvents::None)
                .left(GUTTER)
                .right(GUTTER)
                .bottom(px(4.0))
                .child(
                    view()
                        .w_full()
                        .max_w(READING_MAX_WIDTH)
                        .self_center()
                        .flex_row()
                        .items_center()
                        .child(
                            view()
                                .test_id("link-destination")
                                .max_w(px(420.0))
                                .min_w(px(0.0))
                                .flex_shrink(1.0)
                                .overflow_hidden()
                                .flex_row()
                                .items_center()
                                .gap_1p5()
                                .px_2p5()
                                .py_1()
                                .rounded(small_radius)
                                .bg(move || theme().popover)
                                .border(HAIRLINE)
                                .border_color(move || theme().border)
                                .shadow_sm()
                                .child(
                                    icon(Icon::ExternalLink, IconSize::Sm)
                                        .text_color(move || theme().muted_foreground),
                                )
                                .child(
                                    text(url)
                                        .min_w(px(0.0))
                                        .flex_shrink(1.0)
                                        .truncate()
                                        .text_xs()
                                        .text_color(move || theme().muted_foreground),
                                ),
                        ),
                )
                .into_element()
        })
    })
}

/// Modal confirming whether to open a suspicious or cleartext HTTP link.
pub(crate) fn link_confirm_dialog(
    url: SharedString,
    warnings: Vec<LinkWarning>,
    on_copy: impl Fn(CopyDone) + 'static,
    on_open: impl Fn() + 'static,
    on_close: impl Fn() + 'static,
) -> impl IntoElement {
    let feedback = CopyFeedback::<()>::new();
    let on_close: Rc<dyn Fn()> = Rc::new(on_close);
    let header_close = Rc::clone(&on_close);
    let cancel_close = Rc::clone(&on_close);
    let modal_close = Rc::clone(&on_close);
    let content = view()
        .child(dialog_header(
            tr("mail.reader.link_warning_title"),
            move || header_close(),
        ))
        .child(
            view()
                .px_5()
                .py_4()
                .gap_3p5()
                .child(view().gap_2().children(warnings.into_iter().map(|warning| {
                    view()
                        .flex_row()
                        .items_start()
                        .gap_2()
                        .child(
                            icon(Icon::ShieldAlert, IconSize::Sm)
                                .mt_0p5()
                                .text_color(move || theme().destructive),
                        )
                        .child(
                            text(tr(warning.key()))
                                .flex_1()
                                .min_w(px(0.0))
                                .text_sm()
                                .text_color(move || theme().popover_foreground),
                        )
                })))
                .child(
                    view()
                        .gap_1()
                        .child(
                            text(tr("mail.reader.link_destination"))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(move || theme().muted_foreground),
                        )
                        .child(
                            view()
                                .px_3()
                                .py_2()
                                .rounded(small_radius)
                                .bg(move || theme().muted.opacity(0.5))
                                .child(
                                    text(url)
                                        .text_xs()
                                        .selectable(true)
                                        .text_color(move || theme().popover_foreground),
                                ),
                        ),
                ),
        )
        .child(dialog_footer(
            view()
                .flex_1()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    copy_button(ButtonSize::Sm, tr("mail.reader.link_copy"), move || {
                        feedback.state(())
                    })
                    .on_press(move || on_copy(feedback.begin(()))),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            sized_button(Variant::Outline, ButtonSize::Sm, tr("common.cancel"))
                                .on_press(move || cancel_close()),
                        )
                        .child(
                            sized_button(
                                Variant::Danger,
                                ButtonSize::Sm,
                                tr("mail.reader.link_open_anyway"),
                            )
                            .on_press(on_open),
                        ),
                ),
        ));
    modal(
        tr("mail.reader.link_warning_title"),
        DIALOG_WIDTH,
        ModalPlacement::Center,
        move || modal_close(),
        content,
    )
}

pub(crate) use super::attachment_viewer::{
    AttachmentPreviewSnapshot as PreviewSnapshot, PreviewStage, attachment_preview_modal,
};

pub(crate) fn source_dialog(
    content: impl IntoElement,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let title = tr("mail.reader.source_title");
    modal(
        title,
        px(720.0),
        ModalPlacement::Center,
        close,
        view()
            .h(move || px((window().height.0 - 48.0).clamp(0.0, 640.0)))
            .child(dialog_header(title, close))
            .child(content),
    )
}

pub(crate) fn message_source(
    preview: SharedString,
    truncated: bool,
    on_copy: impl Fn(CopyDone) + 'static,
    saving: Signal<bool>,
    on_save: impl Fn() + 'static,
) -> impl IntoElement {
    let feedback = CopyFeedback::<()>::new();
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(
            scroll().flex_1().child(
                view()
                    .px_5()
                    .py_4()
                    .gap_3()
                    .child(
                        text(preview)
                            .font_family("monospace")
                            .text_xs()
                            .line_height(LineHeight::Multiple(1.5))
                            .selectable(true)
                            .text_color(move || theme().popover_foreground),
                    )
                    .child(truncated.then(|| {
                        text(tr("mail.reader.source_truncated"))
                            .text_xs()
                            .text_color(move || theme().muted_foreground)
                    })),
            ),
        )
        .child(dialog_footer(
            view()
                .flex_1()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    copy_button(ButtonSize::Sm, tr("mail.reader.copy_source"), move || {
                        feedback.state(())
                    })
                    .on_press(move || on_copy(feedback.begin(()))),
                )
                .child(
                    sized_icon_label_button(
                        Variant::Outline,
                        ButtonSize::Sm,
                        Icon::Download,
                        tr("mail.reader.export_eml"),
                    )
                    .disabled(saving)
                    .on_press(on_save),
                ),
        ))
}

/// Active tab inside [`blocked_content_dialog`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum BlockedInspectorTab {
    Items,
    Source,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum InspectorCopyTarget {
    Url(usize),
    Source,
}

/// Offline, zero-leak inspector modal showing every blocked remote resource,
/// stripped tracking pixel, and the raw HTML source as inert plain text.
pub(crate) fn blocked_content_dialog(
    items: Vec<BlockedResource>,
    remote_allowed: bool,
    raw_source: SharedString,
    truncated: Option<String>,
    on_copy_url: impl Fn(String, CopyDone) + 'static,
    on_copy_source: impl Fn(CopyDone) + 'static,
    on_close: impl Fn() + 'static,
) -> impl IntoElement {
    let active_tab = signal(if items.is_empty() {
        BlockedInspectorTab::Source
    } else {
        BlockedInspectorTab::Items
    });
    let feedback = CopyFeedback::<InspectorCopyTarget>::new();
    let item_count = u32::try_from(items.len()).unwrap_or(u32::MAX);
    let items = Rc::new(items);
    let on_copy_url: Rc<dyn Fn(String, CopyDone)> = Rc::new(on_copy_url);
    let on_close: Rc<dyn Fn()> = Rc::new(on_close);
    let header_close = Rc::clone(&on_close);
    let footer_close = Rc::clone(&on_close);
    let modal_close = Rc::clone(&on_close);

    let tabs = tab_list(
        TabsVariant::Segmented,
        "mail.reader.inspector_title",
        move || {
            vec![
                tab_item(
                    BlockedInspectorTab::Items,
                    Icon::ShieldAlert,
                    "mail.reader.inspector_tab_items",
                )
                .badge(move || item_count),
                tab_item(
                    BlockedInspectorTab::Source,
                    Icon::Code,
                    "mail.reader.inspector_tab_source",
                ),
            ]
        },
        move || active_tab.get(),
        move |tab| active_tab.set(tab),
    );

    let body = dynamic(move || match active_tab.get() {
        BlockedInspectorTab::Items => {
            if items.is_empty() {
                return view()
                    .w_full()
                    .py_10()
                    .px_4()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(
                        icon(Icon::ShieldCheck, IconSize::Lg)
                            .text_color(move || theme().muted_foreground.opacity(0.75)),
                    )
                    .child(
                        text(tr("mail.reader.inspector_no_items"))
                            .text_xs()
                            .text_color(move || theme().muted_foreground),
                    )
                    .into_element();
            }
            let rows = items.iter().cloned().enumerate().map(|(idx, item)| {
                let copy_fn = Rc::clone(&on_copy_url);
                let url_for_copy = item.url.clone();
                let kind = item.kind;
                let policy = item.policy;
                let kind_key = kind.label_key();
                let policy_key = match (policy, remote_allowed) {
                    (RemoteResourcePolicy::AlwaysBlocked, _) => {
                        "mail.reader.inspector_policy_never"
                    }
                    (RemoteResourcePolicy::LoadsWhenAllowed, false) => {
                        "mail.reader.inspector_policy_when_allowed"
                    }
                    (RemoteResourcePolicy::LoadsWhenAllowed, true) => {
                        "mail.reader.inspector_policy_allowed"
                    }
                };
                let host = item.host.map(SharedString::from);
                let reason = item.reason.map(SharedString::from);
                let url = SharedString::from(item.url);
                let snippet = SharedString::from(item.snippet);
                let is_tracker = kind == BlockedResourceKind::TrackingPixel;
                view()
                    .px_3p5()
                    .py_3()
                    .gap_1p5()
                    .when(idx > 0, |row| {
                        row.border_t(HAIRLINE).border_color(move || theme().border)
                    })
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
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1p5()
                                    .child(host.map(|host| {
                                        text(host)
                                            .truncate()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .selectable(true)
                                            .text_color(move || theme().popover_foreground)
                                    }))
                                    .child(if is_tracker {
                                        view()
                                            .px_1p5()
                                            .py(px(1.0))
                                            .rounded(px(4.0))
                                            .bg(move || theme().destructive.opacity(0.10))
                                            .child(
                                                text(tr(kind_key))
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(move || theme().destructive),
                                            )
                                            .into_element()
                                    } else {
                                        text(tr(kind_key))
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(move || match kind {
                                                BlockedResourceKind::HiddenRemoteImage
                                                | BlockedResourceKind::RemoteStylesheet => {
                                                    theme().muted_foreground
                                                }
                                                _ => theme().primary,
                                            })
                                            .into_element()
                                    }),
                            )
                            .child(
                                copy_button(
                                    ButtonSize::Xs,
                                    tr("mail.reader.link_copy"),
                                    move || feedback.state(InspectorCopyTarget::Url(idx)),
                                )
                                .on_press(move || {
                                    copy_fn(
                                        url_for_copy.clone(),
                                        feedback.begin(InspectorCopyTarget::Url(idx)),
                                    );
                                }),
                            ),
                    )
                    .child(
                        view()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .child(text(tr(policy_key)).text_xs().text_color(
                                move || match policy {
                                    RemoteResourcePolicy::AlwaysBlocked => theme().muted_foreground,
                                    RemoteResourcePolicy::LoadsWhenAllowed => {
                                        theme().popover_foreground.opacity(0.75)
                                    }
                                },
                            ))
                            .child(reason.map(|reason| {
                                text(format!("· {reason}"))
                                    .text_xs()
                                    .text_color(move || theme().muted_foreground)
                            })),
                    )
                    .child(
                        text(url)
                            .text_xs()
                            .line_height(LineHeight::Multiple(1.4))
                            .selectable(true)
                            .text_color(move || theme().muted_foreground),
                    )
                    .child(
                        view()
                            .mt_0p5()
                            .ps_2p5()
                            .pe_2()
                            .py_1p5()
                            .rounded_r(small_radius)
                            .bg(move || theme().muted.opacity(0.4))
                            .border_l(px(2.0))
                            .border_color(move || theme().border)
                            .child(
                                text(snippet)
                                    .text_xs()
                                    .line_height(LineHeight::Multiple(1.45))
                                    .selectable(true)
                                    .text_color(move || theme().popover_foreground.opacity(0.88)),
                            ),
                    )
            });
            scroll()
                .w_full()
                .max_h(px(420.0))
                .rounded(move || theme().radius)
                .bg(move || theme().card)
                .border(HAIRLINE)
                .border_color(move || theme().border)
                .child(view().children(rows))
                .into_element()
        }
        BlockedInspectorTab::Source => {
            let source = raw_source.clone();
            let truncated = truncated.clone();
            view()
                .gap_2()
                .child(
                    scroll()
                        .w_full()
                        .max_h(px(420.0))
                        .rounded(move || theme().radius)
                        .bg(move || theme().muted.opacity(0.45))
                        .child(
                            view().p_3p5().child(
                                text(source)
                                    .text_xs()
                                    .line_height(LineHeight::Multiple(1.5))
                                    .selectable(true)
                                    .text_color(move || theme().popover_foreground),
                            ),
                        ),
                )
                .child(truncated.map(|limit| {
                    text(move || {
                        nsh_core::t!("mail.reader.inspector_truncated", size = limit.as_str())
                    })
                    .text_xs()
                    .text_color(move || theme().muted_foreground)
                }))
                .into_element()
        }
    });

    let panel = view()
        .child(dialog_header(
            tr("mail.reader.inspector_title"),
            move || header_close(),
        ))
        .child(
            view()
                .px_5()
                .py_4()
                .gap_3()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1p5()
                        .child(
                            icon(Icon::ShieldCheck, IconSize::Sm)
                                .text_color(move || theme().muted_foreground),
                        )
                        .child(
                            text(tr("mail.reader.inspector_privacy_note"))
                                .flex_1()
                                .min_w(px(0.0))
                                .text_xs()
                                .line_height(LineHeight::Multiple(1.4))
                                .text_color(move || theme().muted_foreground),
                        ),
                )
                .child(tabs)
                .child(body),
        )
        .child(dialog_footer(
            view()
                .flex_1()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    copy_button(
                        ButtonSize::Sm,
                        tr("mail.reader.inspector_copy_source"),
                        move || feedback.state(InspectorCopyTarget::Source),
                    )
                    .on_press(move || on_copy_source(feedback.begin(InspectorCopyTarget::Source))),
                )
                .child(
                    sized_button(Variant::Outline, ButtonSize::Sm, tr("common.close"))
                        .on_press(move || footer_close()),
                ),
        ));
    modal(
        tr("mail.reader.inspector_title"),
        px(720.0),
        ModalPlacement::Center,
        move || modal_close(),
        panel,
    )
}

#[cfg(test)]
mod tests {
    use nsh_core::{Size, prelude::*};
    use nsh_engine::{EngineConfig, Root};
    use nsh_testing::Headless;

    use super::{envelope, message};
    use crate::ui::state::loading_state;

    #[component]
    fn ReaderLoadingFixture() -> impl IntoElement {
        view().flex_1().child(message(
            signal(None),
            envelope(
                SharedString::from("Subject line"),
                SharedString::from("Alice"),
                super::envelope_sender("Alice".into(), Some("alice@example.org".into()), false),
                Some(SharedString::from("16:48")),
                view(),
            ),
            view(),
            dynamic(|| loading_state("mail.reader.loading").into_element()),
            view(),
        ))
    }

    #[component]
    fn NarrowLinkPreview() -> impl IntoElement {
        let url = format!("https://{}example.org", "subdomain.".repeat(20));
        view()
            .relative()
            .flex_1()
            .child(super::link_hover_bar(signal(Some(url.into()))))
    }

    #[test]
    fn long_link_destination_stays_on_one_line_inside_a_narrow_reader() {
        let mut app = Headless::start(EngineConfig {
            viewport: Size::new(px(260.0), px(400.0)),
            ..EngineConfig::new(Root::of::<NarrowLinkPreview>())
        })
        .unwrap();
        app.wait_for("id:link-destination").unwrap();
        let screen = app.screen();
        let pill = screen
            .layout("id:link-destination")
            .unwrap()
            .unwrap()
            .bounds;
        let label = screen.layout("text:/subdomain/").unwrap().unwrap().bounds;
        assert!(pill.origin.x.0 > 0.0 && pill.origin.x.0 + pill.size.width.0 < 260.0);
        assert!(label.origin.x + label.size.width <= pill.origin.x + pill.size.width);
        assert!(label.size.height.0 > 0.0 && label.size.height.0 < 24.0);
    }

    #[test]
    fn loading_state_centers_horizontally_and_vertically_in_reader_body() {
        let config = EngineConfig {
            viewport: Size::new(px(800.0), px(800.0)),
            ..EngineConfig::new(
                Root::of::<ReaderLoadingFixture>().translations(crate::i18n::translations()),
            )
        };
        let mut app = Headless::start(config).unwrap();
        app.wait_for("Loading message…").unwrap();
        let screen = app.screen();
        let header = screen.layout("text:Subject line").unwrap().unwrap().bounds;
        let loading = screen
            .layout("text:Loading message…")
            .unwrap()
            .unwrap()
            .bounds;

        let loading_center_x = loading.origin.x.0 + loading.size.width.0 / 2.0;
        assert!(
            (loading_center_x - 400.0).abs() < 4.0,
            "expected loading text horizontally centered near 400pt, got {loading_center_x} ({loading:?})"
        );

        let loading_center_y = loading.origin.y.0 + loading.size.height.0 / 2.0;
        let body_mid_y = (header.origin.y.0 + header.size.height.0 + 800.0) / 2.0;
        assert!(
            (loading_center_y - body_mid_y).abs() < 80.0,
            "expected loading text vertically centered near {body_mid_y}pt, got {loading_center_y} ({loading:?})"
        );
    }
}
