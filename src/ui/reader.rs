//! The reading pane: its toolbar of grouped icon buttons, the
//! message's envelope, and its plain text in a centered reading column.

pub(crate) mod security;

use std::rc::Rc;

use nsh_base::{ButtonElement, PopoverEvent, button, input, theme};
use nsh_core::{
    LineHeight,
    element::{Style, StyleRefinement, dark, web_view_html},
    platform::Os,
    prelude::*,
    web_resource::WebResourceRequest,
};

use super::{
    appearance::content_surface,
    avatar::sender_avatar,
    button::{
        ButtonSize, CopyDone, CopyFeedback, Variant, copy_button, sized_button,
        sized_icon_label_button,
    },
    dialog::{ModalPlacement, dialog_footer, dialog_header, dialog_title, modal},
    glass::floating_mark,
    icon::{Icon, IconSize, icon},
    layout::while_laid_out,
    menu::{check_menu_item, hover_menu, menu_item, menu_trigger, popover, trailing_menu},
    motion::{
        BASE_MS, FAST_MS, PRESS_SCALE, PRESS_SCALE_ICON, RISE_SM, fade_in, rise_in, settle,
        spinner_animation, swap_in,
    },
    phone::{Bars, foot_room},
    state::{loading_banner, loading_state},
    tabs::{TabsVariant, tab_item, tab_list},
    theme::{mark_hover, primary_hover, primary_pressed},
    tokens::{
        DIALOG_WIDTH, DISABLED_OPACITY, ENVELOPE_AVATAR_SIZE, GROUP_BUTTON, GROUP_INSET, GUTTER,
        HAIRLINE, PANE_HEADER_HEIGHT, READING_MAX_WIDTH, RING_WIDTH, control_height, small_radius,
        strip_button, surface_radius, touch_slop, touch_slop_across,
    },
    tooltip::tip,
};
use crate::{
    i18n::tr,
    mail_colors::Look,
    mail_security::{
        BlockedResource, BlockedResourceKind, CID_SCHEME, LinkWarning, RemoteResourcePolicy,
        ZoomReport, ZoomStep, format_file_size, reader_bridge,
    },
    store::MailShade,
};
use fluxmail_proto::AttachmentKind;

/// Keep each action group intact as the reading column narrows.
pub(crate) fn toolbar() -> View {
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .content_center()
        .gap_2()
        .px(GUTTER)
        .py_2()
        .when(is_desktop(), |bar| bar.min_h(PANE_HEADER_HEIGHT))
        .border_b(HAIRLINE)
        .border_color(move || theme().border)
}

/// Space separates action groups; only the active control gets a surface.
pub(crate) fn toolbar_group() -> View {
    view().flex_row().items_center().gap_0p5().p(GROUP_INSET)
}

/// An icon button of a toolbar group showing `glyph` (tracked: a toggle's
/// glyph follows its state, the new one growing in), named `name` for
/// screen readers and its tooltip.
pub(crate) fn toolbar_button(
    glyph: impl Fn() -> (Icon, Option<AdaptiveColor>) + 'static,
    name: impl Fn() -> String + Copy + 'static,
) -> ButtonElement {
    keyed_toolbar_button(glyph, name, None)
}

/// A [`toolbar_button`] whose tooltip also names `chord`, its shortcut in
/// `keymap` notation.
pub(crate) fn keyed_toolbar_button(
    glyph: impl Fn() -> (Icon, Option<AdaptiveColor>) + 'static,
    name: impl Fn() -> String + Copy + 'static,
    chord: Option<&'static str>,
) -> ButtonElement {
    let reduced = reduce_motion();
    let explained = move || match chord {
        Some(chord) => format!("{}  {}", name(), key_label(chord)),
        None => name(),
    };
    settle(button(), reduced)
        .items_center()
        .justify_center()
        .size(strip_button(GROUP_BUTTON))
        .hit_slop(touch_slop_across(strip_button(GROUP_BUTTON)))
        .rounded(small_radius)
        .accessibility_label(move || Some(SharedString::from(name())))
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .disabled_style(|s| s.opacity(DISABLED_OPACITY))
        .when(!reduced, |button| {
            button.active(|s| s.scale(PRESS_SCALE_ICON))
        })
        .when(is_desktop(), |button| {
            button.tooltip(tip(explained, Placement::Bottom))
        })
        .child(dynamic(move || {
            let (glyph, tint) = glyph();
            view()
                .when(!reduced, |v| v.bind_motion(&motion().entering(swap_in())))
                .child(
                    icon(glyph, IconSize::Md)
                        .text_color(move || {
                            tint.or_else(|| match glyph {
                                Icon::Archive => theme().color("success"),
                                Icon::Junk | Icon::ShieldAlert => theme().color("folder-orange"),
                                _ => None,
                            })
                            .unwrap_or_else(|| theme().secondary_foreground)
                        })
                        .when(!reduced && glyph == Icon::Loader, |glyph| {
                            glyph.animation(spinner_animation())
                        }),
                )
        }))
}

pub(crate) fn read_button(
    seen: impl Fn() -> bool + Copy + 'static,
    chord: Option<&'static str>,
) -> ButtonElement {
    keyed_toolbar_button(
        move || (if seen() { Icon::Mail } else { Icon::MailOpen }, None),
        move || {
            nsh_core::t!(if seen() {
                "mail.reader.mark_unread"
            } else {
                "mail.reader.mark_read"
            })
        },
        chord,
    )
}

pub(crate) fn star_button(
    starred: impl Fn() -> bool + Copy + 'static,
    chord: Option<&'static str>,
) -> ButtonElement {
    keyed_toolbar_button(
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
        chord,
    )
}

pub(crate) fn delete_button(
    name: impl Fn() -> String + Copy + 'static,
    chord: Option<&'static str>,
) -> ButtonElement {
    keyed_toolbar_button(|| (Icon::Trash, Some(theme().destructive)), name, chord)
}

/// The pane's full width inside its gutters: the envelope, notices,
/// attachments and quick reply follow the pane edge to edge, so they move
/// with it when a column opens or closes instead of snapping to a centered
/// cap.
fn reading_column() -> View {
    view().w_full()
}

/// One vertical scroll owner for the whole message. The sender's HTML and
/// the history below it use the extra width outside the centered text column.
/// A new message starts at the top without translating its scroll contents,
/// also when it reuses the previous message's scroll view. `corner` floats
/// at the pane's top, over the message scrolling by. `zoom` moves the
/// message along as its body grows around a focal point.
pub(crate) fn message(
    zoom: BodyZoom,
    hovered: Signal<Option<SharedString>>,
    envelope: impl IntoElement,
    notices: impl IntoElement,
    body: impl IntoElement,
    conversation: impl IntoElement,
    corner: impl IntoElement,
) -> View {
    let scroller = zoom.reader;
    nsh_core::element::after_render(move || {
        scroller.scroll_to(point(Points::ZERO, Points::ZERO), false);
    });
    // Under a phone's floating bars the message keeps its own padding: a
    // new one starts at offset zero with its subject in view.
    let floats = Bars::current();
    if let Some(bars) = floats {
        bars.hold(scroller);
    }
    let room = foot_room();
    let reading = scroll()
        .test_id("reader-scroll")
        .element_ref(&scroller)
        .flex_1()
        .on_scroll(move |event: &ScrollEvent| {
            zoom.read_to.replace(event.offset.y.0);
        })
        .child(
            view()
                .w_full()
                .flex_grow(1.0)
                .gap_4()
                .px(GUTTER)
                .when(floats.is_none(), |column| {
                    column.pt_4().pb_safe_area_plus(GUTTER)
                })
                .when(floats.is_some(), |column| {
                    column
                        .pt_safe_area_plus(px(12.0))
                        .pb(move || room() + GUTTER)
                })
                .when(!reduce_motion(), |column| {
                    column.bind_motion(&motion().entering(fade_in(FAST_MS)))
                })
                .child(reading_column().gap_3().child(envelope).child(notices))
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
        .child(
            view()
                .absolute()
                .inset_0()
                .bottom(room)
                .pointer_events(PointerEvents::BoxNone)
                .child(corner),
        )
}

/// Says above the message that it is being moved or deleted. Under a phone's
/// floating bars it floats just below them: in the flow it would start
/// behind them.
pub(crate) fn moving_strip() -> impl IntoElement {
    view()
        .when(Bars::current().is_some(), |strip| {
            strip
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .right(px(0.0))
                .z_index(1)
                .pt_safe_area()
                .bg(move || theme().background)
        })
        .child(loading_banner("mail.reader.moving"))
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

/// The envelope: the subject large on top, then the sender's avatar
/// (`picture`, else the initials of `initials`, or nothing while
/// `picture_only`) and identity with the date at the line's end, and the
/// other envelope fields below them.
pub(crate) fn envelope(
    subject: impl IntoReactive<SharedString>,
    initials: SharedString,
    picture: impl Fn() -> Option<nsh_core::element::ImageSrc> + 'static,
    picture_only: impl Fn() -> bool + 'static,
    sender: impl IntoElement,
    date: Option<SharedString>,
    fields: impl IntoElement,
) -> impl IntoElement {
    let picture = Rc::new(picture);
    let shown = Rc::clone(&picture);
    view()
        .gap_3()
        .child(
            text(subject)
                .pr(corner_mark_room())
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD)
                .role(AccessibilityRole::Header)
                .selectable(true)
                .text_color(move || theme().card_foreground),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_3()
                .child(when(
                    move || !picture_only() || shown().is_some(),
                    move || {
                        let (initials, picture) = (initials.clone(), Rc::clone(&picture));
                        sender_avatar(move || initials.to_string(), move || picture())
                            .test_id("envelope-avatar")
                    },
                ))
                .child(
                    // Give the sender spare space; wrap the date below the
                    // identity before truncating either line.
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap_x_2()
                        .gap_y_0p5()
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
                ),
        )
        .child(fields)
}

/// Keep the mailbox on its own line below the sender's display name.
pub(crate) fn envelope_sender(
    sender: SharedString,
    address: Option<SharedString>,
    selectable: bool,
) -> View {
    view()
        .min_w(px(0.0))
        .max_w(percentage(1.0))
        .child(
            text(sender)
                .truncate()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .selectable(selectable)
                .text_color(move || theme().card_foreground),
        )
        .child(address.map(|address| {
            text(address)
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
        .text_sm()
        .selectable(selectable)
        .text_color(move || theme().card_foreground)
}

/// The lines of the envelope under the sender, each what it is (a key) and
/// who. Start values on the sender's leading edge, widening the avatar
/// column only when a translated field name needs the extra space.
pub(crate) fn envelope_fields(
    fields: impl IntoIterator<Item = (&'static str, AnyElement)>,
) -> impl IntoElement {
    view()
        .grid()
        .grid_template_columns(SharedString::from("auto minmax(0px, 1fr)"))
        .gap_x_3()
        .gap_y_0p5()
        .children(fields.into_iter().flat_map(|(name, value)| {
            [
                view()
                    .self_start()
                    .min_w(ENVELOPE_AVATAR_SIZE)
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

/// A person is one line of the envelope; where fingers press, presses reach
/// past the line to the touch target.
fn person_trigger_height() -> Points {
    if is_desktop() { px(20.0) } else { px(28.0) }
}

/// The focusable semantic trigger of a person popover. The popover installs
/// its own press handler and expanded state on this native element.
pub(crate) fn person_trigger(label: SharedString, content: impl IntoElement) -> View {
    let reduced = reduce_motion();
    settle(view(), reduced)
        .hit_slop(touch_slop_across(person_trigger_height()))
        .role(AccessibilityRole::Button)
        .label(label)
        .focusable(true)
        .min_h(person_trigger_height())
        .min_w(px(0.0))
        .justify_center()
        .rounded(small_radius)
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
        .expanded_style(Style::from(
            StyleRefinement::default().bg(move || theme().secondary),
        ))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .when(!reduced, |trigger| trigger.active(|s| s.scale(PRESS_SCALE)))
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
    let has_name = !name.is_empty();
    let initials = if has_name {
        name.clone()
    } else {
        address.clone()
    };
    view()
        .flex_row()
        .items_center()
        .gap_3()
        .child(sender_avatar(move || initials.to_string(), || None))
        .child(
            view()
                .min_w(px(0.0))
                .flex_1()
                .child(has_name.then(|| {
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
                        .text_color(move || theme().popover_foreground)
                        .when(has_name, |address| {
                            address
                                .text_xs()
                                .text_color(move || theme().muted_foreground)
                        }),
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
    settle(button(), reduce_motion())
        .accessibility_label(label)
        .min_h(control_height())
        .justify_center()
        .px_2()
        .py_2()
        .rounded(move || theme().radius)
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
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
    reading_column().child(
        text(value)
            .max_w(READING_MAX_WIDTH)
            .text_sm()
            .when(!is_desktop(), |body| body.text_base())
            .line_height(LineHeight::Multiple(1.6))
            .selectable(true)
            .text_color(move || theme().card_foreground),
    )
}

/// The reply bar's open-composer button, with a pointer.
const QUICK_REPLY_BUTTON: Points = px(24.0);

/// The download button at the end of an attachment's card.
const ATTACHMENT_ACTION: Points = px(30.0);

/// An attachment's card: every card of a message is this wide, so they
/// line up as a grid however long their names run.
const ATTACHMENT_CARD_WIDTH: Points = px(248.0);

/// Compact native reply input pinned to the bottom of the reading pane.
pub(crate) fn quick_reply_bar(
    draft: Memo<String>,
    on_change: impl Fn(&str) + 'static,
    on_submit: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let reduced = reduce_motion();
    let submit_btn = settle(button(), reduced)
        .size(strip_button(QUICK_REPLY_BUTTON))
        .hit_slop(touch_slop(strip_button(QUICK_REPLY_BUTTON)))
        .flex_shrink(0.0)
        .items_center()
        .justify_center()
        .rounded(small_radius)
        .bg(move || theme().primary)
        .hover(|s| s.bg(primary_hover))
        .active(|s| s.bg(primary_pressed))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .accessibility_label(move || {
            Some(SharedString::from(nsh_core::t!("mail.reader.send_reply")))
        })
        .when(!reduced, |btn| btn.active(|s| s.scale(PRESS_SCALE_ICON)))
        .when(is_desktop(), |btn| {
            btn.tooltip(tip(tr("mail.reader.send_reply"), Placement::Top))
        })
        .on_press(on_submit)
        .child(icon(Icon::ArrowRight, IconSize::Sm).text_color(move || theme().primary_foreground));
    view().px(GUTTER).pb_safe_area_plus(GUTTER).pt_2().child(
        settle(reading_column(), reduced)
            .flex_row()
            .items_center()
            .gap_2()
            .ps_3()
            .pe_1()
            .py_1()
            .rounded(surface_radius)
            .bg(move || theme().card)
            .border(HAIRLINE)
            .border_color(move || theme().input)
            .focus_within(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
            .child(icon(Icon::Reply, IconSize::Sm).text_color(move || theme().muted_foreground))
            .child(
                input()
                    .label(tr("mail.reader.quick_reply"))
                    .flex_1()
                    .min_w(px(0.0))
                    .self_stretch()
                    .value(move || draft.get())
                    .placeholder(tr("mail.reader.quick_reply"))
                    .on_change(on_change)
                    .on_submit(move |_: &str| on_submit())
                    .text_sm()
                    .when(!is_desktop(), |input| input.text_base())
                    .text_color(move || theme().card_foreground)
                    .placeholder_color(move || color(theme().muted_foreground)),
            )
            .child(submit_btn),
    )
}

/// High-visibility warning bar shown when a message is flagged `$Phishing`.
pub(crate) fn phishing_banner() -> impl IntoElement {
    security::warning(view())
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

/// What the subject and the pager leave free at the column's trailing edge,
/// where [`remote_content_mark`] floats. Always kept, so that the subject
/// does not wrap anew when the mark appears.
fn corner_mark_room() -> Points {
    control_height() + px(8.0)
}

/// The sign-in code the message carries, at the end of its own line.
pub(crate) fn verification_row(code: fluxmail_proto::VerificationCode) -> impl IntoElement {
    let narrow = signal(true);
    view()
        .flex_row()
        .justify_end()
        .gap_2()
        .on_layout(while_laid_out(move |bounds| {
            narrow.set(bounds.size.width < px(400.0));
        }))
        .child(super::verification::card(code, narrow))
}

/// The mark floating in the message's top trailing corner while remote
/// content is blocked or tracking pixels were stripped: an icon in the color
/// of the risk, and a menu, open while the pointer is on it, that says what
/// they are, loads them once or always for this sender, and shows the
/// blocked source without loading anything. Without `can_load`, none of the
/// `blocked` items can ever load.
/// Red is a `suspicious` message, orange blocked tracking pixels, gray other
/// blocked content, green nothing left to block.
#[expect(
    clippy::too_many_arguments,
    reason = "the mark combines the risk, blocked counts, loading state, sender capability, and three action callbacks"
)]
pub(crate) fn remote_content_mark(
    suspicious: impl Fn() -> bool + Copy + 'static,
    blocked: u32,
    can_load: bool,
    trackers: u32,
    hidden_images: u32,
    loading: impl Fn() -> bool + Copy + 'static,
    can_allow_sender: impl Fn() -> bool + 'static,
    can_inspect: bool,
    on_inspect: impl Fn() + 'static,
    on_load_once: impl Fn() + 'static,
    on_always_allow: impl Fn() + 'static,
) -> impl IntoElement {
    let reduced = reduce_motion();
    let risk = move || {
        let color = if suspicious() {
            Some(theme().destructive)
        } else if blocked == 0 {
            theme().color("success")
        } else if trackers > 0 {
            theme().color("folder-orange")
        } else {
            None
        };
        color.unwrap_or(theme().muted_foreground)
    };
    let trackers_blocked = move || {
        if trackers == 1 {
            nsh_core::t!("mail.reader.trackers_blocked_one")
        } else {
            nsh_core::t!("mail.reader.trackers_blocked", count = trackers)
        }
    };
    let hidden_blocked = move || {
        if hidden_images == 1 {
            nsh_core::t!("mail.reader.hidden_images_blocked_one")
        } else {
            nsh_core::t!("mail.reader.hidden_images_blocked", count = hidden_images)
        }
    };
    let summary = move || {
        if blocked == 1 && !can_load {
            nsh_core::t!("mail.reader.remote_unloadable_one")
        } else if blocked > 1 && !can_load {
            nsh_core::t!("mail.reader.remote_unloadable_many", count = blocked)
        } else if blocked == 1 {
            nsh_core::t!("mail.reader.remote_blocked_one")
        } else if blocked > 1 {
            nsh_core::t!("mail.reader.remote_blocked_many", count = blocked)
        } else if trackers > 0 {
            trackers_blocked()
        } else {
            hidden_blocked()
        }
    };
    let description = move || {
        let mut label = summary();
        if blocked > 0 && trackers > 0 {
            label.push_str(" · ");
            label.push_str(&if trackers == 1 {
                nsh_core::t!("mail.reader.trackers_detected_one")
            } else {
                nsh_core::t!("mail.reader.trackers_detected", count = trackers)
            });
        } else if blocked == 0 && trackers > 0 && hidden_images > 0 {
            label.push_str(" · ");
            label.push_str(&hidden_blocked());
        }
        // The color alone must not carry the warning.
        if suspicious() {
            label.push_str(" · ");
            label.push_str(&nsh_core::t!("mail.reader.trust.suspicious_label"));
        }
        label
    };
    let once_label = move || {
        if loading() {
            nsh_core::t!("mail.reader.loading_remote")
        } else {
            nsh_core::t!("mail.reader.load_remote_once")
        }
    };
    let trigger = view()
        .test_id("reader-remote-content")
        .role(AccessibilityRole::Button)
        .label(move || SharedString::from(description()))
        .focusable(true)
        .flex_row()
        .items_center()
        .justify_center()
        .size(control_height())
        .rounded_full();
    // Solid under the pointer: a wash alone would bare the message.
    let trigger = floating_mark(trigger, false)
        .hover(|s| s.bg(mark_hover))
        .active(|s| s.bg(move || theme().secondary))
        .expanded_style(Style::from(StyleRefinement::default().bg(mark_hover)))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .child(dynamic(move || {
            let loading = loading();
            let glyph = if loading {
                Icon::Loader
            } else if suspicious() {
                Icon::ShieldAlert
            } else if blocked > 0 {
                Icon::Image
            } else {
                Icon::ShieldCheck
            };
            icon(glyph, IconSize::Md)
                .text_color(risk)
                .when(loading && !reduced, |glyph| {
                    glyph.animation(spinner_animation())
                })
        }));
    let on_load_once: Rc<dyn Fn()> = Rc::new(on_load_once);
    let on_always_allow: Rc<dyn Fn()> = Rc::new(on_always_allow);
    let on_inspect: Rc<dyn Fn()> = Rc::new(on_inspect);
    let menu = hover_menu(trigger, move || {
        let mut rows = vec![
            text(description)
                .px_2()
                .py_1p5()
                .text_xs()
                .text_color(move || theme().muted_foreground)
                .into_element(),
        ];
        if can_load {
            let load = Rc::clone(&on_load_once);
            rows.push(
                menu_item(Some(Icon::Eye), once_label, move || load())
                    .disabled(loading)
                    .into_element(),
            );
        }
        if can_load && can_allow_sender() {
            let allow = Rc::clone(&on_always_allow);
            rows.push(
                menu_item(
                    Some(Icon::ShieldCheck),
                    tr("mail.reader.always_allow_sender"),
                    move || allow(),
                )
                .disabled(loading)
                .into_element(),
            );
        }
        if can_inspect {
            let inspect = Rc::clone(&on_inspect);
            rows.push(
                menu_item(
                    Some(Icon::Code),
                    tr("mail.reader.inspect_blocked"),
                    move || inspect(),
                )
                .into_element(),
            );
        }
        rows
    });
    // Beside the subject's first line, below a phone's floating bars.
    let below_bars = Bars::current().is_some();
    view()
        .absolute()
        .right(GUTTER)
        .top(move || {
            if below_bars {
                safe_area().top + px(12.0)
            } else {
                px(12.0)
            }
        })
        .child(menu)
}

pub(crate) fn reading_options_trigger() -> View {
    let name = tr("mail.reader.reading_options");
    menu_trigger(ButtonSize::Sm, Icon::More, name).when(is_desktop(), |trigger| {
        trigger.tooltip(tip(name, Placement::Bottom))
    })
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
    let lang_trigger = settle(view(), reduced)
        .flex_row()
        .items_center()
        .gap_1()
        .min_h(ButtonSize::Sm.height())
        .px_2()
        .py_1()
        .rounded(small_radius)
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
        .expanded_style(Style::from(
            StyleRefinement::default().bg(move || theme().secondary),
        ))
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
        .rounded(move || theme().radius)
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
                .max_w(percentage(1.0))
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
                    .text_color(move || theme().muted_foreground)
                    .when(!reduced && loading, |glyph| {
                        glyph.animation(spinner_animation())
                    }),
                )
                .child(
                    text(summary)
                        .flex_shrink(1.0)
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
                    toolbar_button(
                        || (Icon::Close, None),
                        tr("mail.reader.dismiss_translation"),
                    )
                    .on_press(on_dismiss),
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

/// Whether the person can choose where a file is saved. NSH 0.11 has no
/// save dialog on iOS and Android, and a folder picked there is the app's
/// own copy, so nothing saved into it reaches the person.
pub(crate) fn can_save_files() -> bool {
    !matches!(os(), Os::Ios | Os::Android)
}

/// Whether another app can open a file from here. NSH 0.11 opens no local
/// paths on iOS, where the app's own preview is the one way in.
pub(crate) fn can_open_files() -> bool {
    os() != Os::Ios
}

/// The attachment strip above the message body: count + total size, a
/// "Save all" button where `on_save_all` is given, and the attachments'
/// `cards` in rows that wrap at the reading column's edge.
pub(crate) fn attachments_section(
    count: usize,
    total_bytes: u64,
    saving_all: impl Fn() -> bool + Copy + 'static,
    on_save_all: Option<impl Fn() + 'static>,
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
    reading_column()
        .gap_2()
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    view()
                        .flex_row()
                        .flex_shrink(1.0)
                        .items_center()
                        .gap_1p5()
                        .child(
                            icon(Icon::Paperclip, IconSize::Sm)
                                .text_color(move || theme().muted_foreground),
                        )
                        .child(
                            text(heading)
                                .flex_shrink(1.0)
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .tabular_nums()
                                .text_color(move || theme().muted_foreground),
                        ),
                )
                .child(on_save_all.filter(|_| count >= 2).map(|on_save_all| {
                    sized_icon_label_button(
                        Variant::Outline,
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
/// trailing download icon, where `on_download` is given, saves it directly
/// via the system save dialog.
pub(crate) fn attachment_card(
    data: AttachmentCardData,
    downloading: impl Fn() -> bool + 'static,
    on_preview: impl Fn() + 'static,
    on_download: Option<impl Fn() + 'static>,
) -> impl IntoElement {
    let reduced = reduce_motion();
    let glyph = match data.kind {
        AttachmentKind::Pdf | AttachmentKind::Document => Icon::FileText,
        AttachmentKind::Image => Icon::Image,
        AttachmentKind::Video => Icon::Film,
        AttachmentKind::Audio => Icon::Music,
        AttachmentKind::Spreadsheet => Icon::Table,
        AttachmentKind::Archive => Icon::FileArchive,
        AttachmentKind::Email => Icon::Mail,
        AttachmentKind::Calendar => Icon::Calendar,
        AttachmentKind::Text => Icon::Code,
        AttachmentKind::Other => Icon::File,
    };
    let preview_name = data.name.clone();
    let download_name = data.name.clone();
    let download_tip_name = data.name.clone();
    let dangerous = data.dangerous;
    let is_remote = !data.location.is_local();
    let saves = on_download.is_some();
    let preview_area = settle(button(), reduced)
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap_2()
        .ps_3()
        .py_2()
        .map(|area| {
            if saves {
                area.pe_1p5().rounded_l(small_radius)
            } else {
                area.pe_3().rounded(small_radius)
            }
        })
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .accessibility_label(move || {
            Some(SharedString::from(nsh_core::t!(
                "mail.reader.attachment_preview",
                name = preview_name.as_ref()
            )))
        })
        .when(!reduced, |btn| btn.active(|s| s.scale(PRESS_SCALE)))
        .on_press(on_preview)
        .child(icon(glyph, IconSize::Nav).text_color(move || {
            if dangerous {
                theme().destructive
            } else {
                theme().secondary_foreground
            }
        }))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    text(data.name)
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().card_foreground),
                )
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap_x_1p5()
                        .child(
                            text(data.size_text)
                                .text_xs()
                                .tabular_nums()
                                .text_color(move || theme().muted_foreground),
                        )
                        .child(is_remote.then(|| {
                            icon(Icon::Cloud, IconSize::Sm)
                                .text_color(move || theme().muted_foreground)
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

    let download_btn = on_download.map(|on_download| {
        settle(button(), reduced)
            .size(ATTACHMENT_ACTION)
            .hit_slop(touch_slop(ATTACHMENT_ACTION))
            .me_1p5()
            .flex_shrink(0.0)
            .items_center()
            .justify_center()
            .rounded(small_radius)
            .hover(|s| s.bg(move || theme().accent))
            .active(|s| s.bg(move || theme().secondary))
            .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
            .disabled(downloading)
            .disabled_style(|s| s.opacity(DISABLED_OPACITY))
            .accessibility_label(move || {
                Some(SharedString::from(nsh_core::t!(
                    "mail.reader.attachment_download",
                    name = download_name.as_ref()
                )))
            })
            .when(!reduced, |btn| btn.active(|s| s.scale(PRESS_SCALE_ICON)))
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
            .child(
                icon(Icon::Download, IconSize::Md).text_color(move || theme().secondary_foreground),
            )
    });

    view()
        .flex_row()
        .items_center()
        .w(ATTACHMENT_CARD_WIDTH)
        .max_w(percentage(1.0))
        // Where one column shows at a time a card is alone on its line,
        // and takes it.
        .flex_grow(move || if super::is_compact() { 1.0_f32 } else { 0.0 })
        .rounded(move || theme().radius)
        .bg(move || theme().card)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .child(preview_area)
        .child(download_btn)
}

/// The message body's size and zoom. The page scales itself
/// ([`reader_bridge`]); this side gives it the room it reports and moves the
/// scroll views so that what it zoomed around stays in place.
#[derive(Clone, Copy)]
pub(crate) struct BodyZoom {
    /// The message's: a menu item's own ends as its menu closes.
    owner: Owner,
    web: ElementRef,
    /// Scrolls the whole message.
    reader: ElementRef,
    /// Pans a body wider than the pane, on the desktops.
    frame: ElementRef,
    /// The width the page takes where it is wider than the pane, else 0.
    extent: Signal<f32>,
    viewport: Signal<f32>,
    offset: Signal<f32>,
    report: Signal<Option<ZoomReport>>,
    /// How far the message is scrolled.
    read_to: Stored<f32>,
    /// What the zoom under way started from.
    base: Stored<ZoomBase>,
    /// The body's height while it follows the pane's width.
    fitted_height: Stored<f32>,
    /// A step is on its way to the page, and the one to take after it.
    stepping: Stored<bool>,
    queued: Stored<Option<ZoomStep>>,
    /// The bars floating over the message's top.
    bars: Option<Bars>,
}

/// Where the message was as a zoom began.
#[derive(Debug, Clone, Copy, Default)]
struct ZoomBase {
    across: f32,
    down: f32,
    /// The paging buttons' row was above the body.
    paged: bool,
}

/// How long a zoom step takes to reach the page and come back as a size and
/// a scroll offset, which the next one builds on.
const ZOOM_STEP_ROUND: std::time::Duration = std::time::Duration::from_millis(50);

impl BodyZoom {
    pub(crate) fn new() -> Self {
        Self {
            owner: Owner::current(),
            web: element_ref(),
            reader: element_ref(),
            frame: element_ref(),
            extent: signal(0.0),
            viewport: signal(0.0),
            offset: signal(0.0),
            report: signal(None),
            read_to: stored(0.0),
            base: stored(ZoomBase::default()),
            fitted_height: stored(0.0),
            stepping: stored(false),
            queued: stored(None),
            bars: Bars::current(),
        }
    }

    /// Sends the page `message`, which its script reads.
    pub(crate) fn tell_page(self, message: String) {
        self.web.post_message(message);
    }

    /// Whether `step` would change the body's size (tracked).
    pub(crate) fn can(self, step: ZoomStep) -> bool {
        let (scale, fitted) = self
            .report
            .get()
            .map_or((1.0, true), |report| (report.scale, report.fitted));
        match step {
            ZoomStep::In => scale < 2.99,
            // A touch screen shows a page no smaller than whole.
            ZoomStep::Out if is_desktop() => scale > 0.51,
            ZoomStep::Out | ZoomStep::Fit => !fitted,
            ZoomStep::Actual => fitted && scale < 0.97,
        }
    }

    /// Zooms around the first line in view, which stays where it is.
    pub(crate) fn zoom(self, step: ZoomStep) {
        if self.stepping.replace(true) {
            self.queued.replace(Some(step));
            return;
        }
        self.owner.run(|| {
            spawn(async move {
                let mut next = Some(step);
                while let Some(step) = next {
                    let Some(above) = self.above().await else {
                        break;
                    };
                    let (word, across) = (step.word(), self.offset.get_untracked());
                    self.web.post_message(format!("{word} {across} {above}"));
                    let gesture = || {
                        self.report
                            .get_untracked()
                            .map_or(0, |report| report.gesture)
                    };
                    let before = gesture();
                    // A long page lays out for longer; a step that changes
                    // nothing never answers.
                    for _ in 0..5 {
                        timer(ZOOM_STEP_ROUND).await;
                        if gesture() != before {
                            break;
                        }
                    }
                    next = self.queued.replace(None);
                }
                self.stepping.replace(false);
            });
        });
    }

    /// Takes a zoom chord the page heard. Except on Windows, where a web view
    /// keeps its keys, the app may have heard it too.
    pub(crate) fn zoom_from_page(self, step: ZoomStep) {
        if os() == Os::Windows || !self.stepping.get() {
            self.zoom(step);
        }
    }

    /// Whether the body is wider than the pane (tracked).
    fn wide(self) -> bool {
        let viewport = self.viewport.get();
        viewport > 0.0 && self.extent.get() > viewport
    }

    /// How much of the body is above the part in view.
    async fn above(self) -> Option<f32> {
        let (web, reader) = (self.web.measure(), self.reader.measure());
        let (web, reader) = (web.await?, reader.await?);
        let covered = self.bars.map_or(0.0, |bars| bars.top.get_untracked());
        let height = web.frame.size.height.0;
        let above = reader.page.y.0 + covered - web.page.y.0;
        Some(above.clamp(0.0, height))
    }

    /// Takes the size the page reports, with the zoom it has there. Batch it
    /// with the page's height, which the offsets below need.
    pub(crate) fn follow(self, extent: f32, height: f32, report: Option<ZoomReport>) {
        let paged = untracked(|| self.wide());
        self.extent.set(extent);
        if report.is_none_or(|report| report.fitted) {
            self.fitted_height.replace(height);
        }
        let last = self.report.get_untracked();
        self.report.set(report);
        let Some(report) = report else { return };
        let shift = (report.shift_x, report.shift_y);
        let started = last.map_or(0, |last| last.gesture) != report.gesture;
        if started {
            self.base.replace(ZoomBase {
                across: self.offset.get_untracked(),
                down: self.read_to.get(),
                paged,
            });
        }
        let moved = last
            .filter(|_| !started)
            .map_or((0.0, 0.0), |last| (last.shift_x, last.shift_y));
        if shift == moved {
            return;
        }
        let base = self.base.get();
        if is_desktop() {
            let x = px((base.across + shift.0).max(0.0));
            self.frame.scroll_to(point(x, Points::ZERO), false);
        }
        // The paging buttons' row pushes the body as it comes and goes.
        let row = match (base.paged, untracked(|| self.wide())) {
            _ if shift.1 == 0.0 => 0.0,
            (false, true) => pager_height().0,
            (true, false) => -pager_height().0,
            _ => 0.0,
        };
        let y = px((base.down + shift.1 + row).max(0.0));
        self.reader.scroll_to(point(Points::ZERO, y), false);
    }

    /// The page loads anew, fitted. After a zoom the body takes its fitted
    /// `height` back at once, and the reader stays at the same part of it:
    /// a page only grows while its images load.
    fn reload(self, height: Signal<f32>) {
        let zoomed = self
            .report
            .get_untracked()
            .is_some_and(|report| !report.fitted);
        batch(|| {
            self.extent.set(0.0);
            self.offset.set(0.0);
            self.report.set(None);
        });
        self.base.replace(ZoomBase::default());
        self.frame
            .scroll_to(point(Points::ZERO, Points::ZERO), false);
        if !zoomed {
            return;
        }
        let shown = height.get_untracked();
        let fitted = self.fitted_height.get();
        self.owner.run(|| {
            spawn(async move {
                let Some(above) = self.above().await else {
                    return;
                };
                // The new page reported its size first.
                if height.get_untracked().to_bits() != shown.to_bits() || shown <= 0.0 {
                    return;
                }
                let down = self.read_to.get() - above * (1.0 - fitted / shown);
                height.set(fitted);
                self.reader
                    .scroll_to(point(Points::ZERO, px(down.max(0.0))), false);
            });
        });
    }
}

/// How far the paging buttons keep from the pane's top.
const PAGER_INSET: Points = px(8.0);

/// The paging buttons' row, with the gap under them.
fn pager_height() -> Points {
    strip_button(GROUP_BUTTON) + GROUP_INSET + GROUP_INSET + px(6.0)
}

/// The sender's HTML. A touch screen pans a wide page inside the web view,
/// which stays as wide as the pane. A desktop's WebKit passes both wheel axes
/// to NSH with scrolling disabled: give just the HTML its own horizontal
/// scroll view, not a second vertical one. The first time the system ends
/// the page's process the page loads again; `on_unavailable` hears the next.
pub(crate) fn html_body(
    page: Page<
        impl Fn() -> String + 'static,
        impl Fn() -> Look + Copy + 'static,
        impl Fn() -> bool + Copy + 'static,
    >,
    zoom: BodyZoom,
    height: Signal<f32>,
    ready: Signal<bool>,
    on_message: impl Fn(&str) + 'static,
    on_unavailable: impl Fn(&str) + Copy + 'static,
    cid_handler: impl Fn(WebResourceRequest) + Send + Sync + 'static,
) -> impl IntoElement {
    let Page {
        html,
        look,
        light_paper,
    } = page;
    let BodyZoom {
        web,
        frame,
        extent,
        viewport,
        offset,
        ..
    } = zoom;
    let limit = computed(move || (extent.get() - viewport.get()).max(0.0));
    let wide = computed(move || zoom.wide());
    let reduced = reduce_motion();
    let page = move |direction: f32| {
        // Keep some context between pages, but don't require a separate
        // press for a last sliver narrower than the reading margin.
        let width = viewport.get_untracked();
        let step = width * 0.9;
        let current = offset.get_untracked();
        let edge = if direction > 0.0 {
            limit.get_untracked()
        } else {
            0.0
        };
        let x = if (edge - current).abs() <= step * 2.0 + GUTTER.0 {
            edge
        } else {
            current + direction * step
        };
        frame.scroll_to(point(px(x), Points::ZERO), !reduced);
    };
    let pinched = move |event: &PinchEvent| {
        if event.delta.0 != 0.0 {
            let (x, y) = (event.position.x.0, event.position.y.0);
            web.post_message(format!("scale {} {x} {y}", 1.0 + event.delta.0));
        }
    };
    // Windows tells a trackpad's pinch as this too. On Linux a trackpad's
    // scroll moves the message also with Control held.
    let wheeled = move |event: &WheelEvent| {
        if !event.modifiers.ctrl || (os() == Os::Linux && event.delta.precise()) {
            return;
        }
        let turn = event.delta.points(px(20.0)).y.0.clamp(-15.0, 15.0);
        if turn != 0.0 {
            let x = event.position.x.0 + offset.get_untracked();
            let factor = (-turn * 0.01).exp();
            web.post_message(format!("scale {factor} {x} {}", event.position.y.0));
        }
    };
    // WebKit gives the page a trackpad's pinch itself. Other engines never
    // hear one over a page that does not scroll.
    let outside = is_desktop() && os() != Os::MacOs;
    // The view shows no page after its process ended. Only a changed source
    // loads one again: WebKit's own reload has no address to return to.
    let revived = signal(false);
    let reviving = stored(false);
    let source = move || {
        // Later looks reach the page as messages, without loading it again.
        let mut page = untracked(look).open(&html());
        if revived.get() {
            page.push_str("\n<!-- again -->");
        }
        page
    };
    let recolor = move |look: Look| web.post_message(format!("colors {}", look.words()));
    effect(move || {
        let look = look();
        if ready.get_untracked() {
            recolor(look);
        }
    });
    let ground = content_surface();
    let document = web_view_html(source, None)
        .test_id("reader-html")
        .element_ref(&web)
        // Where the page paints nothing, what is behind shows through. Only
        // WebKitGTK paints white there unless the view has a solid color.
        .bg(move || {
            if light_paper() {
                AdaptiveColor::from(theme().card.light)
            } else if os() == Os::Linux {
                ground().map(|color| color.alpha(1.0))
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .w(move || px(viewport.get().max(extent.get())))
        .h(move || px(height.get()))
        .incognito(true)
        .scrollable(false)
        .allow_navigation::<&str>([])
        .injected_java_script(reader_bridge(
            !is_desktop(),
            os() == Os::MacOs,
            if reduced { 0.0 } else { BASE_MS },
        ))
        .url_scheme(CID_SCHEME, cid_handler)
        .on_load_start(move |_: &WebNavigation| {
            ready.set(false);
            zoom.reload(height);
        })
        .on_load(move |_: &WebNavigation| {
            ready.set(true);
            recolor(untracked(look));
            web.post_message(viewport.get_untracked().to_string());
        })
        .on_message(on_message)
        .on_process_terminated(move |message: &str| {
            if revived.get_untracked() {
                on_unavailable(message);
            } else {
                reviving.replace(true);
                revived.set(true);
            }
        })
        .on_unavailable(on_unavailable)
        .on_error(move |message: &str| {
            // Runs after the listener above for the same end of the process.
            let handled = reviving.replace(false);
            if !handled && !ready.get_untracked() {
                on_unavailable(message);
            }
        });
    let pager = move || {
        // In a row of its own above the body, whose corner it would cover
        // for good; floating at the pane's top as the body scrolls by.
        view()
            .sticky()
            .top(PAGER_INSET)
            .z_index(1)
            .h(pager_height())
            .flex_row()
            .items_start()
            .justify_end()
            .pointer_events(PointerEvents::BoxNone)
            .child(
                floating_mark(toolbar_group(), false)
                    .test_id("reader-pager")
                    .mr(corner_mark_room())
                    .rounded(small_radius)
                    .when(!reduced, |pager| {
                        pager.bind_motion(&motion().entering(fade_in(FAST_MS)))
                    })
                    .child(
                        toolbar_button(|| (Icon::ChevronLeft, None), tr("mail.reader.scroll_left"))
                            .disabled(move || offset.get() <= 0.0)
                            .on_press(move || page(-1.0)),
                    )
                    .child(
                        toolbar_button(
                            || (Icon::ChevronRight, None),
                            tr("mail.reader.scroll_right"),
                        )
                        .disabled(move || offset.get() >= limit.get())
                        .on_press(move || page(1.0)),
                    ),
            )
    };
    let panned = scroll()
        .test_id("reader-html-viewport")
        .element_ref(&frame)
        .horizontal()
        .w_full()
        .h(move || px(height.get()))
        .scrollable(wide)
        .on_scroll(move |event: &ScrollEvent| offset.set(event.offset.x.0))
        .on_layout(move |bounds: &Bounds<Points>| {
            let width = bounds.size.width.0;
            if width > 0.0 && (width - viewport.get_untracked()).abs() > f32::EPSILON {
                viewport.set(width);
                if ready.get_untracked() {
                    web.post_message(width.to_string());
                }
            }
        })
        .child(
            view()
                .when(outside, |page| {
                    // Listening for a pinch's start takes Control and the
                    // wheel from the scroll views; `wheeled` zooms by it.
                    page.on_pinch(pinched).on_pinch_start(|_: &GestureEvent| {})
                })
                .child(document),
        );
    view().child(when(wide, pager)).child(
        // Around the scroll view it only listens: plain wheels still scroll.
        view()
            .test_id("reader-paper")
            .style_when(light_paper, |sheet| {
                sheet
                    .p_3()
                    .rounded(surface_radius())
                    .bg(AdaptiveColor::from(theme().card.light))
            })
            .child(
                view()
                    .when(outside, |body| body.on_wheel(wheeled))
                    .child(panned),
            ),
    )
}

/// What [`html_body`] shows (each tracked).
pub(crate) struct Page<H, L, P> {
    pub(crate) html: H,
    /// What the page's colors follow.
    pub(crate) look: L,
    /// Whether the page lies on a sheet of the light theme's paper.
    pub(crate) light_paper: P,
}

/// The look of a message in `shade` on what the reader lies on now.
pub(crate) fn mail_look(
    shade: impl Fn() -> Option<MailShade> + Copy + 'static,
) -> impl Fn() -> Look + Copy + 'static {
    let ground = content_surface();
    move || {
        if dark() {
            Look::Dark {
                shade: shade(),
                paper: ground().dark,
                ink: theme().card_foreground.dark,
            }
        } else {
            Look::Sent
        }
    }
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
                    view().w_full().flex_row().items_center().child(
                        floating_mark(view(), true)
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

/// Modal confirming whether to open a suspicious or cleartext HTTP link, or
/// to call the number of a `tel:` link.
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
    let number = url
        .strip_prefix("tel:")
        .map(|number| SharedString::from(number.to_owned()));
    let (title, target, open) = if number.is_some() {
        (
            "mail.reader.call_title",
            "mail.reader.call_number",
            "mail.reader.call_confirm",
        )
    } else {
        (
            "mail.reader.link_warning_title",
            "mail.reader.link_destination",
            "mail.reader.link_open_anyway",
        )
    };
    // An ordinary call is no danger.
    let open_variant = if number.is_some() && warnings.is_empty() {
        Variant::Primary
    } else {
        Variant::Danger
    };
    let shown = number.unwrap_or(url);
    let content = view()
        .child(dialog_title(tr(title), move || header_close()))
        .child(
            view()
                .px_5()
                .py_4()
                .gap_3p5()
                .child((!warnings.is_empty()).then(|| {
                    view().gap_2().children(warnings.into_iter().map(|warning| {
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
                    }))
                }))
                .child(
                    view()
                        .gap_1()
                        .child(
                            text(tr(target))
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
                                    text(shown)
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
                            sized_button(open_variant, ButtonSize::Sm, tr(open)).on_press(on_open),
                        ),
                ),
        ));
    modal(
        tr(title),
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
    on_save: Option<impl Fn() + 'static>,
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
                .child(on_save.map(|on_save| {
                    sized_icon_label_button(
                        Variant::Outline,
                        ButtonSize::Sm,
                        Icon::Download,
                        tr("mail.reader.export_eml"),
                    )
                    .disabled(saving)
                    .on_press(on_save)
                })),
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
        .child(dialog_title(tr("mail.reader.inspector_title"), move || {
            header_close()
        }))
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

    use super::{BodyZoom, envelope, message};
    use crate::ui::state::loading_state;

    #[component]
    fn ReaderLoadingFixture() -> impl IntoElement {
        view().flex_1().child(message(
            BodyZoom::new(),
            signal(None),
            envelope(
                SharedString::from("Subject line"),
                SharedString::from("Alice"),
                || None,
                || false,
                super::envelope_sender("Alice".into(), Some("alice@example.org".into()), false),
                Some(SharedString::from("16:48")),
                view(),
            ),
            view(),
            dynamic(|| loading_state("mail.reader.loading").into_element()),
            view(),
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
