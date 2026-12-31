//! Dialogs: a panel over the window for a short task or a quick choice,
//! and the platform's alert confirming a consequential action.

use std::rc::Rc;

use nsh_base::{alert_dialog, dialog, theme};
use nsh_core::{EllipsizeMode, platform::Os, prelude::*};

use super::{
    button::{ButtonSize, Variant, sized_button, sized_icon_button},
    glass::{Edge, Host, Material, Weight, material},
    icon::Icon,
    motion::{BASE_MS, RISE_MD, fade_in, pop_in},
    tokens::{GUTTER, HAIRLINE, TITLE_BAR_HEIGHT, surface_radius},
    window_controls::caption_layer,
};
use crate::{
    i18n::tr,
    store::{Message, use_store},
};

/// Where a dialog's panel sits in the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModalPlacement {
    /// Centered: a short form.
    Center,
    /// Centered and solid under any glass: a file, whose own colors nothing
    /// may tint.
    Viewer,
    /// Near the top, under the title bar: the command palette, which grows
    /// downward as its list does.
    Top,
    /// Filling the window, inside its safe area and above the keyboard: a
    /// task that takes a phone's whole screen (writing a message). The
    /// panel's `width` does not apply.
    Fill,
    /// Fill compact windows and center elsewhere, keeping the form mounted.
    Adaptive,
}

fn fill_panel<S: Styled>(panel: S) -> S {
    panel
        .flex_1()
        .min_h(px(0.0))
        .pt(move || safe_area().top)
        .pl(move || safe_area().left)
        .pr(move || safe_area().right)
        .pb(move || px(safe_area().bottom.0.max(keyboard_height().0)))
}

fn framed_panel<S: Styled>(panel: S, width: Points) -> S {
    panel
        .max_w(width)
        .rounded(surface_radius)
        .border_curve(BorderCurve::Continuous)
}

fn glass_panel<S: Styled>(panel: S, width: Points, material: Material) -> S {
    material.raise(framed_panel(panel, width), Weight::Sheet, Edge::All, || {
        theme().popover
    })
}

/// What dims the window behind a dialog or a sheet.
pub(super) fn scrim() -> AdaptiveColor {
    theme()
        .color("scrim")
        .unwrap_or_else(|| theme().foreground.opacity(0.4))
}

/// UIKit may route a hardware Escape through the window keymap instead of
/// the presented dialog's native cancel callback. Never bind a hidden page.
pub(super) fn ios_escape(id: u64, dismiss: impl Fn() + 'static) {
    if os() == nsh_core::platform::Os::Ios {
        let notices = use_store().notifications();
        let dismiss = Rc::new(dismiss);
        effect(move || {
            if notices.top_dialog() == Some(id) {
                let dismiss = Rc::clone(&dismiss);
                on_key("escape", move |_| dismiss());
            }
        });
    }
}

/// Reserve a compact form's footer for its own actions and errors.
/// Background mail notices return when the form is closed.
pub(crate) fn defer_form_sync() {
    if untracked(super::is_compact) {
        use_store().notifications().defer_sync();
    }
}

/// A panel `width` wide at most over the window, holding `content`, named
/// `name` (tracked) for screen readers. The window dims behind it; Escape
/// runs `on_close`, which can go back a step or confirm a discard before
/// removing the dialog. So does a press on the dimmed window, except on a
/// desktop for a `Center` or `Adaptive` panel, where a stray click would
/// throw a draft away. The scrim fades in while the panel rises and grows
/// into place (at once with reduced motion). Both leave at once when the
/// task is done.
pub(crate) fn modal(
    name: impl Fn() -> String + 'static,
    width: Points,
    placement: ModalPlacement,
    on_close: impl Fn() + 'static,
    content: impl IntoElement,
) -> impl IntoElement {
    let on_close: Rc<dyn Fn()> = Rc::new(on_close);
    let scrim_in = motion().entering(fade_in(BASE_MS));
    let panel_in = motion().entering(pop_in(RISE_MD));
    let cancel = Rc::clone(&on_close);
    let notifications = use_store().notifications();
    let notice_dialog = notifications.enter_dialog();
    let escape = Rc::clone(&cancel);
    ios_escape(notice_dialog, move || escape());
    let keeps =
        is_desktop() && matches!(placement, ModalPlacement::Center | ModalPlacement::Adaptive);
    let scrim = view()
        .absolute()
        .inset_0()
        .bind_motion(&scrim_in)
        .accessibility_elements_hidden(true)
        .bg(scrim)
        .when(!keeps, |scrim| scrim.on_press(move || on_close()));
    let panel = view()
        .bind_motion(&panel_in)
        .w_full()
        .bg(move || theme().popover)
        .text_color(move || theme().popover_foreground)
        .overflow_hidden()
        .child(content);
    let framed = || !super::is_compact();
    let material = material(Host::Window);
    let panel = match placement {
        ModalPlacement::Fill => fill_panel(panel),
        ModalPlacement::Center | ModalPlacement::Top => glass_panel(panel, width, material),
        ModalPlacement::Viewer => framed_panel(panel, width)
            .border(HAIRLINE)
            .border_color(move || theme().border)
            .shadow_xl(),
        ModalPlacement::Adaptive => panel
            .style_when(super::is_compact, fill_panel)
            .style_when(framed, |s| glass_panel(s, width, material)),
    };
    let layer = view()
        .absolute()
        .inset_0()
        .items_center()
        .child(scrim)
        .child(panel);
    let layer = match placement {
        // Clear of the caption buttons Windows keeps over the dialog.
        ModalPlacement::Center | ModalPlacement::Viewer => layer
            .p(GUTTER)
            .when(os() == Os::Windows, |layer| layer.pt(TITLE_BAR_HEIGHT))
            .justify_center(),
        ModalPlacement::Top => layer.p(GUTTER).justify_start().pt_16(),
        ModalPlacement::Fill => layer,
        ModalPlacement::Adaptive => layer.style_when(framed, |s| s.p(GUTTER).justify_center()),
    };
    dialog()
        .label(move || SharedString::from(name()))
        .animation(ModalAnimation::None)
        // Escape and Android Back still send on_cancel. Only the owner
        // knows whether that request actually closes the dialog.
        .close_on_escape(false)
        .on_cancel(move || cancel())
        .child(layer)
        .child(caption_layer())
        .child(super::notification_layer(
            notifications,
            Some(notice_dialog),
        ))
}

/// A dialog's header: its title (tracked; the dialog's heading for screen
/// readers) and the button that closes it. For a dialog with no other such
/// button (a viewer, a list); one whose footer has Cancel, Close or Done
/// takes [`dialog_title`].
pub(crate) fn dialog_header(
    title: impl Fn() -> String + 'static,
    on_close: impl Fn() + 'static,
) -> impl IntoElement {
    dialog_header_with_disabled_close(title, || false, on_close)
}

/// A header for tasks that cannot be dismissed during an operation.
pub(crate) fn dialog_header_with_disabled_close(
    title: impl Fn() -> String + 'static,
    disabled: impl Fn() -> bool + 'static,
    on_close: impl Fn() + 'static,
) -> impl IntoElement {
    header(heading(title), Some(close_button(disabled, on_close)))
}

/// The header of a dialog whose footer dismisses it: on a desktop the title
/// alone, which leaves one way out on screen. Touch keeps the button in the
/// corner.
pub(crate) fn dialog_title(
    title: impl Fn() -> String + 'static,
    on_close: impl Fn() + 'static,
) -> impl IntoElement {
    dialog_title_with_disabled_close(title, || false, on_close)
}

/// [`dialog_title`] for tasks that cannot be dismissed during an operation.
pub(crate) fn dialog_title_with_disabled_close(
    title: impl Fn() -> String + 'static,
    disabled: impl Fn() -> bool + 'static,
    on_close: impl Fn() + 'static,
) -> impl IntoElement {
    header(
        heading(title),
        (!is_desktop()).then(|| close_button(disabled, on_close)),
    )
}

/// [`dialog_title`] for a dialog of several steps: while `in_footer`
/// (tracked) is false, its footer does not dismiss it and the corner has the
/// button on a desktop too.
pub(crate) fn dialog_title_when(
    title: impl Fn() -> String + 'static,
    in_footer: impl Fn() -> bool + 'static,
    on_close: impl Fn() + 'static,
) -> impl IntoElement {
    dialog_title_when_with_disabled_close(title, in_footer, || false, on_close)
}

/// [`dialog_title_when`] for a dialog that cannot be dismissed during an
/// operation.
pub(crate) fn dialog_title_when_with_disabled_close(
    title: impl Fn() -> String + 'static,
    in_footer: impl Fn() -> bool + 'static,
    disabled: impl Fn() -> bool + 'static,
    on_close: impl Fn() + 'static,
) -> impl IntoElement {
    let close = if is_desktop() {
        let actions = Rc::new((disabled, on_close));
        when(
            move || !in_footer(),
            move || {
                let (state, press) = (Rc::clone(&actions), Rc::clone(&actions));
                close_button(move || state.0(), move || press.1())
            },
        )
        .into_element()
    } else {
        close_button(disabled, on_close).into_element()
    };
    header(heading(title), Some(close))
}

/// A header for a file: its `name`, and quieter after it a `detail` (tracked;
/// may be empty). Screen readers hear both as the dialog's heading. A long
/// name gives way in the middle, so its extension stays.
pub(crate) fn dialog_header_with_detail(
    name: impl Fn() -> String + Copy + 'static,
    detail: impl Fn() -> String + Copy + 'static,
    on_close: impl Fn() + 'static,
) -> impl IntoElement {
    let heading = move || {
        let detail = detail();
        if detail.is_empty() {
            name()
        } else {
            format!("{} · {detail}", name())
        }
    };
    let title = view()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .items_baseline()
        .gap_2()
        .accessible(true)
        .role(AccessibilityRole::Header)
        .label(move || SharedString::from(heading()))
        .child(
            header_title(name)
                .min_w(px(0.0))
                .flex_shrink(1.0)
                .text_overflow(EllipsizeMode::Middle),
        )
        .child(
            text(detail)
                .flex_shrink_0()
                .text_xs()
                .tabular_nums()
                .text_color(move || theme().muted_foreground),
        );
    header(title, Some(close_button(|| false, on_close)))
}

fn header_title(title: impl Fn() -> String + 'static) -> Text {
    text(title)
        .truncate()
        .text_base()
        .font_weight(FontWeight::SEMIBOLD)
}

fn heading(title: impl Fn() -> String + 'static) -> Text {
    header_title(title).flex_1().role(AccessibilityRole::Header)
}

fn close_button(
    disabled: impl Fn() -> bool + 'static,
    on_close: impl Fn() + 'static,
) -> impl IntoElement {
    sized_icon_button(ButtonSize::Sm, Icon::Close, tr("common.close"))
        .disabled(disabled)
        .on_press(on_close)
}

/// Touch rules the header off from the body; a desktop leaves the room to
/// say it.
fn header(title: impl IntoElement, close: Option<impl IntoElement>) -> impl IntoElement {
    let bare = close.is_none();
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .ps_5()
        .pe_3()
        .when(bare, |header| header.pe_5())
        .py_3()
        .when(!is_desktop(), |header| {
            header
                .border_b(HAIRLINE)
                .border_color(move || theme().border)
        })
        .child(title)
        .child(close)
}

/// A band under a dialog's header saying what else waits (tracked) and
/// the one command that turns to it, on the header's edges.
pub(crate) fn dialog_notice(
    message: impl Fn() -> String + 'static,
    action: impl Fn() -> String + 'static,
    disabled: impl Fn() -> bool + 'static,
    on_action: impl Fn() + 'static,
) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .ps_5()
        .pe_3()
        .py_1p5()
        .border_b(HAIRLINE)
        .border_color(move || theme().border)
        .bg(move || theme().muted.opacity(0.5))
        .child(
            text(message)
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_sm()
                .text_color(move || theme().muted_foreground),
        )
        .child(
            sized_button(Variant::Ghost, ButtonSize::Sm, action)
                .disabled(disabled)
                .on_press(on_action),
        )
}

/// A dialog's content under its header: the caller's rows, starting on the
/// header title's edge and ending on the footer's.
pub(crate) fn dialog_body() -> View {
    view().px_5().pt_4().pb_5()
}

/// The band at the bottom of a dialog that holds what stays in reach while
/// its body scrolls (a form's error, its actions), on the header's edges.
/// Touch sets it apart with a hairline and a faint tint.
pub(crate) fn dialog_footer(content: impl IntoElement) -> View {
    view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_2()
        .px_5()
        .py_3()
        .when(!is_desktop(), |footer| {
            footer
                .bg(move || theme().muted.opacity(0.32))
                .border_t(HAIRLINE)
                .border_color(move || theme().border)
        })
        .child(content)
}

/// Asks whether to go on with a destructive action, in the platform's alert.
/// `title` is the translated question that names the object and the decision;
/// `consequence` is the key of the text that says what it changes; `action`
/// is the key of the specific result ("Remove"), never "OK". The texts are
/// read once, as the dialog opens. Resolves to `true` only for that action.
/// Cancel, Escape and a closed dialog return `false`.
/// A presentation failure is reported to the caller.
pub(crate) async fn confirm_destructive(
    title: String,
    consequence: &'static str,
    action: &'static str,
) -> Result<bool, Message> {
    confirm_destructive_text(title, nsh_core::t!(consequence), action).await
}

/// [`confirm_destructive`] whose consequence is translated already, for one
/// that names amounts.
pub(crate) async fn confirm_destructive_text(
    title: String,
    consequence: String,
    action: &'static str,
) -> Result<bool, Message> {
    ask(title, consequence, action, true).await
}

/// [`confirm_destructive_text`] for an action that destroys nothing.
pub(crate) async fn confirm_text(
    title: String,
    consequence: String,
    action: &'static str,
) -> Result<bool, Message> {
    ask(title, consequence, action, false).await
}

/// Asks which of `actions` (their ids and the keys of their labels) to take,
/// in the platform's alert. `None` when the person takes none of them.
pub(crate) async fn choose_text<const N: usize>(
    title: String,
    consequence: String,
    actions: [(&'static str, &'static str); N],
) -> Result<Option<SharedString>, Message> {
    let alert = alert_dialog()
        .title(title)
        .description(consequence)
        .cancel("cancel", nsh_core::t!("common.cancel"));
    let result = actions
        .into_iter()
        .fold(alert, |alert, (id, label)| {
            alert.action(id, nsh_core::t!(label))
        })
        .show()
        .await
        .map_err(|error| Message::Internal(error.to_string()))?;
    Ok(result.action.filter(|action| action.as_ref() != "cancel"))
}

/// Asks which of two versions of something to keep: `mine` and `theirs` are
/// the keys of their actions. `Some(true)` is `mine`; `None` is Cancel.
pub(crate) async fn choose_version(
    title: String,
    consequence: String,
    mine: &'static str,
    theirs: &'static str,
) -> Result<Option<bool>, Message> {
    let result = alert_dialog()
        .title(title)
        .description(consequence)
        .cancel("cancel", nsh_core::t!("common.cancel"))
        .action("theirs", nsh_core::t!(theirs))
        .action("mine", nsh_core::t!(mine))
        .show()
        .await
        .map_err(|error| Message::Internal(error.to_string()))?;
    Ok(match result.action.as_deref() {
        Some("mine") => Some(true),
        Some("theirs") => Some(false),
        _ => None,
    })
}

async fn ask(
    title: String,
    consequence: String,
    action: &'static str,
    destructive: bool,
) -> Result<bool, Message> {
    let alert = alert_dialog()
        .title(title)
        .description(consequence)
        .cancel("cancel", nsh_core::t!("common.cancel"));
    let action = nsh_core::t!(action);
    let alert = if destructive {
        alert.destructive("confirm", action)
    } else {
        alert.action("confirm", action)
    };
    let result = alert
        .show()
        .await
        .map_err(|error| Message::Internal(error.to_string()))?;
    Ok(result.action.as_deref() == Some("confirm"))
}
