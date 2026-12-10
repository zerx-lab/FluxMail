//! The window's dismissible error notification, also shown inside native dialogs.

use nsh_base::{SwipeDirection, theme, toast};
use nsh_core::prelude::*;

use super::{
    button::{ButtonSize, sized_icon_button},
    icon::Icon,
    motion::{FAST_MS, RISE_SM, rise_in},
    tokens::{GUTTER, HAIRLINE},
};
use crate::{i18n::tr, store::Notifications};

const MAX_WIDTH: Points = px(400.0);

pub(crate) fn notification_layer(
    notifications: Notifications,
    dialog: Option<u64>,
) -> impl IntoElement {
    let visible = computed(move || notifications.visible(dialog));
    dynamic(move || {
        let notice = visible.get()?;
        let id = notice.id;
        let dismiss = move || notifications.dismiss(id);
        let desktop = is_desktop();
        let entrance = motion().entering(rise_in(RISE_SM, FAST_MS, 0.0));
        let spoken = notice.clone();
        let title = tr(notice.title);
        let detail = notice.clone();
        Some(
            overlay()
                .bottom(move || {
                    let inset = safe_area().bottom.0.max(keyboard_height().0);
                    // Over a bar pinned to the window's bottom edge, whose
                    // own padding is the gap; a dialog's notice is over the
                    // dialog, not the window's bars.
                    let bar = if dialog.is_none() {
                        notifications.bottom_bar_height()
                    } else {
                        0.0
                    };
                    px(inset) + if bar > 0.0 { px(bar) } else { GUTTER }
                })
                .right(move || {
                    let safe = safe_area();
                    if desktop {
                        safe.right + GUTTER
                    } else {
                        let centered =
                            (window().width.0 - safe.left.0 - safe.right.0 - MAX_WIDTH.0) / 2.0;
                        safe.right + px(centered.max(GUTTER.0))
                    }
                })
                .w(move || {
                    let safe = safe_area();
                    px(
                        (window().width.0 - safe.left.0 - safe.right.0 - 2.0 * GUTTER.0)
                            .clamp(0.0, MAX_WIDTH.0),
                    )
                })
                // No `on_cancel`: an overlay that hears Escape takes it
                // ahead of everything under it, and the notice never has
                // the focus. Escape stays with what the person is in (the
                // palette, a dialog, a search field).
                .child(
                    view().bind_motion(&entrance).child(
                        toast()
                            .accessibility_label(move || {
                                let title = nsh_core::t!(spoken.title);
                                let detail = spoken.message.text();
                                Some(match &spoken.subject {
                                    Some(subject) => format!("{title}\n{subject}\n{detail}").into(),
                                    None => format!("{title}\n{detail}").into(),
                                })
                            })
                            .swipe_direction(Some(if desktop {
                                SwipeDirection::Right
                            } else {
                                SwipeDirection::Down
                            }))
                            .on_dismiss_request(dismiss)
                            .flex_row()
                            .items_start()
                            .gap_3()
                            .p_3()
                            .rounded(move || theme().radius)
                            .border(HAIRLINE)
                            .border_color(move || theme().border)
                            .bg(move || theme().popover)
                            .text_color(move || theme().popover_foreground)
                            .shadow_lg()
                            .child(
                                scroll()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .max_h(move || px(window().height.0 / 3.0))
                                    .child(
                                        view()
                                            .gap_1()
                                            .child(
                                                text(title)
                                                    .text_sm()
                                                    .font_weight(FontWeight::SEMIBOLD),
                                            )
                                            .child(
                                                notice
                                                    .subject
                                                    .clone()
                                                    .map(|subject| text(subject).text_sm()),
                                            )
                                            .child(
                                                text(move || detail.message.text())
                                                    .text_sm()
                                                    .text_color(move || theme().muted_foreground),
                                            ),
                                    ),
                            )
                            .child(
                                sized_icon_button(
                                    ButtonSize::Sm,
                                    Icon::Close,
                                    tr("notifications.dismiss"),
                                )
                                .on_press(dismiss),
                            ),
                    ),
                ),
        )
    })
}
