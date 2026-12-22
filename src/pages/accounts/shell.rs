//! What the account tools' dialogs share: the panel, and what shows while a
//! server is asked.

use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    store::ServerData,
    ui::{self, ModalPlacement},
};

/// A tool's dialog: the whole window on a phone, a panel elsewhere. `body`
/// scrolls between the header and `footer`.
pub(super) fn tool_dialog(
    title: impl Fn() -> String + Copy + 'static,
    width: Points,
    dismiss: impl Fn() + Clone + 'static,
    body: impl IntoElement,
    footer: impl IntoElement,
) -> impl IntoElement {
    ui::modal(
        title,
        width,
        ModalPlacement::Adaptive,
        dismiss.clone(),
        view()
            .min_h(px(0.0))
            .style_when(ui::is_compact, |s| s.flex_1())
            .style_when(
                || !ui::is_compact(),
                |s| s.max_h(move || px((window().height.0 - 48.0).clamp(0.0, 680.0))),
            )
            .child(ui::dialog_header(title, dismiss))
            .child(
                scroll()
                    .flex_shrink(1.0)
                    .min_h(px(0.0))
                    .style_when(ui::is_compact, |s| s.flex_1())
                    .keyboard_taps(KeyboardTaps::Handled)
                    .child(body),
            )
            .child(footer),
    )
}

/// What a server answered: `ready` once it did, otherwise that it is being
/// asked, cannot do this, or failed and can be asked again.
pub(super) fn server_view<T: 'static, E: IntoElement>(
    data: impl Fn() -> ServerData<T> + 'static,
    loading: &'static str,
    failed: &'static str,
    retry: impl Fn() + Copy + 'static,
    ready: impl Fn(T) -> E + 'static,
) -> impl IntoElement {
    dynamic(move || match data() {
        ServerData::Loading => ui::loading_state(loading).into_element(),
        ServerData::Unsupported => ui::note(tr("accounts.tools.unsupported")).into_element(),
        ServerData::Failed(message) => {
            ui::error_state(failed, move || message.text(), "common.retry", retry).into_element()
        }
        ServerData::Ready(value) => ui::cross_fade(ready(value)).into_element(),
    })
}
