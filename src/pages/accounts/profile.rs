//! The account's name, which recipients see, and the color that marks it on
//! this device.

use fluxmail_proto::{Account, KeywordHue};
use nsh_core::prelude::*;

use super::guard::{Guard, error_line};
use crate::{
    i18n::tr,
    store::{Message, Store, use_preferences},
    ui::{self, ModalPlacement, Variant},
};

/// Edits both together: nothing changes until the engine took the name.
pub(super) fn profile_dialog(
    store: Store,
    account: ReadSignal<Account>,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let preferences = use_preferences();
    let original = account.get_untracked();
    let id = original.id;
    let address = original.address.to_string();
    let saved_name = original.display_name;
    let saved_color = untracked(|| preferences.account_color(id));
    let name = signal(saved_name.clone());
    let marked = signal(saved_color.is_some());
    let hue = signal(saved_color.unwrap_or(KeywordHue::Blue));
    let saving = signal(false);
    let error = signal(None::<Message>);
    let guard = Guard::new(error);

    let color = move || marked.get().then(|| hue.get());
    let changed = move || name.with(|name| name.trim() != saved_name) || color() != saved_color;
    guard.hold(changed.clone(), move || saving.get());
    let dismiss = move || {
        if !saving.get_untracked() {
            guard.leave(untracked(&changed), close);
        }
    };
    let save = move || {
        if saving.get_untracked() {
            return;
        }
        batch(|| {
            error.set(None);
            saving.set(true);
        });
        let owner = Owner::current();
        let next = name.with_untracked(|name| name.trim().to_owned());
        store.run_operation(async move {
            match store.rename_account(id, next).await {
                Ok(()) => {
                    if owner.is_live() {
                        preferences.set_account_color(id, untracked(color));
                        close();
                    }
                }
                Err(message) => {
                    if owner.is_live() {
                        batch(|| {
                            saving.set(false);
                            error.set(Some(message));
                        });
                    } else {
                        store.report("notifications.account_name", message);
                    }
                }
            }
        });
    };

    let title = tr("accounts.profile.title");
    let form = ui::dialog_body()
        .gap_4()
        .child(ui::note(address))
        .child(
            view()
                .gap_2()
                .child(
                    ui::text_field("accounts.form.name", name)
                        .optional()
                        .auto_focus()
                        .placeholder("accounts.form.name_placeholder")
                        .disabled(move || saving.get())
                        .on_edit(move || error.set(None))
                        .on_submit(save),
                )
                .child(ui::note(tr("accounts.profile.name_hint"))),
        )
        .child(
            view()
                .gap_3()
                .child(
                    ui::switch_row(
                        "accounts.profile.color",
                        Some("accounts.profile.color_hint"),
                        move || marked.get(),
                        move |on| marked.set(on),
                    )
                    .disabled(move || saving.get()),
                )
                .child(when(
                    move || marked.get(),
                    move || {
                        ui::cross_fade(ui::hue_swatches(
                            "accounts.profile.color_pick",
                            move || hue.get(),
                            move || saving.get(),
                            move |picked| hue.set(picked),
                        ))
                    },
                )),
        );
    let footer = ui::dialog_footer(
        view().flex_1().gap_2().child(error_line(error)).child(
            view()
                .flex_row()
                .justify_end()
                .gap_2()
                .child(
                    ui::button(Variant::Outline, tr("common.cancel"))
                        .disabled(move || saving.get())
                        .on_press({
                            let dismiss = dismiss.clone();
                            move || dismiss()
                        }),
                )
                .child(
                    ui::button(Variant::Primary, tr("accounts.profile.save"))
                        .busy(move || saving.get())
                        .disabled(move || saving.get())
                        .on_press(save),
                ),
        ),
    );
    ui::modal(
        title,
        ui::DIALOG_WIDTH,
        ModalPlacement::Adaptive,
        dismiss.clone(),
        view()
            .min_h(px(0.0))
            .style_when(ui::is_compact, |s| s.flex_1())
            .child(ui::dialog_title(title, dismiss))
            .child(
                scroll()
                    .flex_shrink(1.0)
                    .min_h(px(0.0))
                    .keyboard_taps(KeyboardTaps::Handled)
                    .child(form),
            )
            .child(footer),
    )
}
