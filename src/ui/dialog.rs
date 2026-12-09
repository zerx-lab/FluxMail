//! Dialogs: a panel over the window for a short task or a quick choice,
//! and the platform's alert confirming a consequential action.

use std::rc::Rc;

use nsh_base::{alert_dialog, dialog, theme};
use nsh_core::prelude::*;

use super::{
    button::{ButtonSize, sized_icon_button},
    icon::Icon,
    motion::{BASE_MS, RISE_MD, fade_in, pop_in},
    tokens::{GUTTER, HAIRLINE},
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
    /// Near the top, under the title bar: the command palette, which grows
    /// downward as its list does.
    Top,
}

/// A panel `width` wide at most over the window, holding `content`, named
/// `name` (tracked) for screen readers. The window dims behind it; Escape
/// and a press on the dimmed window run `on_close`, which takes the dialog
/// out of the view. The scrim fades in while the panel rises and grows
/// into place (at once with reduced motion); it leaves at once, as the
/// task it held is done.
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
    let layer = view()
        .absolute()
        .inset_0()
        .items_center()
        .p(GUTTER)
        .child(
            view()
                .absolute()
                .inset_0()
                .bind_motion(&scrim_in)
                .accessibility_elements_hidden(true)
                .bg(move || {
                    theme()
                        .color("scrim")
                        .unwrap_or_else(|| theme().foreground.opacity(0.4))
                })
                .on_press(move || on_close()),
        )
        .child(
            view()
                .bind_motion(&panel_in)
                .w_full()
                .max_w(width)
                .rounded_lg()
                .border(HAIRLINE)
                .border_color(move || theme().border)
                .bg(move || theme().popover)
                .text_color(move || theme().popover_foreground)
                .shadow_lg()
                .overflow_hidden()
                .child(content),
        );
    let layer = match placement {
        ModalPlacement::Center => layer.justify_center(),
        ModalPlacement::Top => layer.justify_start().pt_16(),
    };
    dialog()
        .label(move || SharedString::from(name()))
        .animation(ModalAnimation::None)
        .on_cancel(move || cancel())
        .child(layer)
        .child(super::notification_layer(
            notifications,
            Some(notice_dialog),
        ))
}

/// A dialog's header: its title (tracked; the dialog's heading for screen
/// readers) and the button that closes it.
pub(crate) fn dialog_header(
    title: impl Fn() -> String + 'static,
    on_close: impl Fn() + 'static,
) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .ps_5()
        .pe_3()
        .py_3()
        .border_b(HAIRLINE)
        .border_color(move || theme().border)
        .child(
            text(title)
                .flex_1()
                .truncate()
                .role(AccessibilityRole::Header)
                .text_base()
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(
            sized_icon_button(ButtonSize::Sm, Icon::Close, tr("common.close")).on_press(on_close),
        )
}

/// Standard action footer bar at the bottom of a dialog: hairline top border,
/// subtle surface separation, and aligned horizontal padding.
pub(super) fn dialog_footer(content: impl IntoElement) -> View {
    view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_2()
        .px_5()
        .py_3()
        .bg(move || theme().muted.opacity(0.32))
        .border_t(HAIRLINE)
        .border_color(move || theme().border)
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
    let result = alert_dialog()
        .title(title)
        .description(nsh_core::t!(consequence))
        .cancel("cancel", nsh_core::t!("common.cancel"))
        .destructive("confirm", nsh_core::t!(action))
        .show()
        .await
        .map_err(|error| Message::Internal(error.to_string()))?;
    Ok(result.action.as_deref() == Some("confirm"))
}
