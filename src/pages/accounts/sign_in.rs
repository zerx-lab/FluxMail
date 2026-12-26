//! What a sign-in under way asks of the person: to finish it in the browser,
//! or to enter a code on another device.

use std::{rc::Rc, time::Duration};

use fluxmail_proto::AccountId;
use nsh_core::prelude::*;

use super::guard::error_line;
use crate::{
    i18n::tr,
    store::{Message, SignInMethod, SignInStep, Store},
    ui::{self, Icon, Variant},
};

fn unix_now() -> i64 {
    jiff::SignedDuration::try_from_secs_f64(nsh_core::time::unix_ms() / 1000.0)
        .map(|since| since.as_secs())
        .unwrap_or_default()
}

/// `seconds` as minutes and seconds, the way a clock counts down.
fn clock(seconds: i64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// The step `step` stands at, while there is one. `cancel` ends the sign-in;
/// leave it out where a cancel button is in reach already.
pub(in crate::pages) fn sign_in_panel(
    store: Store,
    step: impl Fn() -> Option<(AccountId, SignInStep)> + 'static,
    cancel: Option<Rc<dyn Fn()>>,
) -> impl IntoElement {
    // The steps of every account share one signal: only this one's change
    // may replace the panel, with what was typed in it.
    let step = computed(step);
    dynamic(move || {
        let (id, step) = step.get()?;
        let content = match step {
            SignInStep::Browser { offers_code } => browser(store, id, offers_code).into_element(),
            SignInStep::Unopened => unopened(store, id).into_element(),
            SignInStep::DeviceCode {
                code,
                uri,
                expires_at,
            } => device(store, id, code, uri, expires_at).into_element(),
            SignInStep::CodeExpired => expired_code(store, id).into_element(),
        };
        let cancel = cancel.clone().map(|cancel| {
            ui::sized_icon_label_button(
                Variant::Ghost,
                ui::ButtonSize::Sm,
                Icon::Close,
                tr("accounts.device.cancel"),
            )
            .self_start()
            .on_press(move || cancel())
        });
        Some(
            ui::cross_fade(
                view()
                    .test_id("sign-in-step")
                    .w_full()
                    .gap_3()
                    .child(content)
                    .child(cancel),
            )
            .into_element(),
        )
    })
}

fn use_code_button(store: Store, id: AccountId) -> impl IntoElement {
    ui::sized_icon_label_button(
        Variant::Outline,
        ui::ButtonSize::Sm,
        Icon::Code,
        tr("accounts.device.use_code"),
    )
    .self_start()
    .on_press(move || {
        store.switch_sign_in(id, SignInMethod::DeviceCode);
    })
}

/// No browser opened the page: a code needs none, or it is tried again.
fn unopened(store: Store, id: AccountId) -> impl IntoElement {
    view()
        .gap_3()
        .child(ui::inline_error(tr("accounts.auth.browser")))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(use_code_button(store, id))
                .child(
                    ui::sized_icon_label_button(
                        Variant::Ghost,
                        ui::ButtonSize::Sm,
                        Icon::SignIn,
                        tr("accounts.device.use_browser"),
                    )
                    .on_press(move || {
                        store.switch_sign_in(id, SignInMethod::Browser);
                    }),
                ),
        )
}

/// The page is open in the browser: other ways when it does not work here.
fn browser(store: Store, id: AccountId, offers_code: bool) -> impl IntoElement {
    let pasting = signal(false);
    let address = signal(String::new());
    let busy = signal(false);
    let error = signal(None::<Message>);
    let finish = move || {
        let address = address.with_untracked(|address| address.trim().to_owned());
        if busy.get_untracked() {
            return;
        }
        if address.is_empty() {
            error.set(Some(Message::Label("accounts.device.address_missing")));
            return;
        }
        batch(|| {
            busy.set(true);
            error.set(None);
        });
        store.run_operation(async move {
            let result = store.complete_sign_in(id, address).await;
            // Signed in: the panel is gone with the step it showed.
            if busy.try_set(false)
                && let Err(message) = result
            {
                error.set(Some(message));
            }
        });
    };
    view()
        .gap_3()
        .child(ui::note(tr("accounts.device.browser_hint")))
        .child(offers_code.then(|| use_code_button(store, id)))
        .child(
            ui::disclosure_button(
                tr("accounts.device.stuck"),
                || nsh_core::t!("accounts.device.stuck_detail"),
                move || pasting.get(),
            )
            .on_press(move || pasting.update(|open| *open = !*open)),
        )
        .child(when(
            move || pasting.get(),
            move || {
                ui::cross_fade(
                    view()
                        .gap_2()
                        .child(ui::note(tr("accounts.device.address_hint")))
                        .child(
                            ui::text_field("accounts.device.address", address)
                                .code()
                                .disabled(move || busy.get())
                                .on_edit(move || error.set(None))
                                .on_submit(finish),
                        )
                        .child(error_line(error))
                        .child(
                            ui::button(Variant::Outline, tr("accounts.device.finish"))
                                .self_start()
                                .busy(move || busy.get())
                                .disabled(move || busy.get())
                                .on_press(finish),
                        ),
                )
            },
        ))
}

fn new_code_button(store: Store, id: AccountId) -> impl IntoElement {
    ui::icon_label_button(
        Variant::Primary,
        Icon::Refresh,
        tr("accounts.device.new_code"),
    )
    .on_press(move || {
        store.switch_sign_in(id, SignInMethod::DeviceCode);
    })
}

/// The code is over, and the sign-in waits for what the person does next.
fn expired_code(store: Store, id: AccountId) -> impl IntoElement {
    view()
        .gap_3()
        .child(ui::note(tr("accounts.device.expired_hint")))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(new_code_button(store, id))
                .child(
                    ui::icon_label_button(
                        Variant::Outline,
                        Icon::SignIn,
                        tr("accounts.device.use_browser"),
                    )
                    .on_press(move || {
                        store.switch_sign_in(id, SignInMethod::Browser);
                    }),
                ),
        )
}

/// The code to enter at `uri`, and how long it is good for.
fn device(
    store: Store,
    id: AccountId,
    code: SharedString,
    uri: SharedString,
    expires_at: i64,
) -> impl IntoElement {
    let left = signal(expires_at.saturating_sub(unix_now()).max(0));
    set_interval(Duration::from_secs(1), move || {
        left.set(expires_at.saturating_sub(unix_now()).max(0));
    });
    let expired = computed(move || left.get() == 0);
    let feedback = ui::CopyFeedback::<()>::new();
    let failed = signal(None::<Message>);
    let page = uri.to_string();
    let open = move || {
        let page = page.clone();
        store.run_operation(async move {
            if !open_url(page).await {
                failed.try_set(Some(Message::Label("accounts.auth.browser")));
            }
        });
    };
    view()
        .gap_3()
        .child(ui::note(move || {
            nsh_core::t!("accounts.device.code_hint", uri = uri.as_ref())
        }))
        .child(ui::device_code(code.clone()))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(when(
                    move || expired.get(),
                    move || new_code_button(store, id),
                ))
                .child(
                    ui::icon_label_button(
                        Variant::Outline,
                        Icon::Globe,
                        tr("accounts.device.open_page"),
                    )
                    .on_press(open),
                )
                .child(ui::copy_value(
                    ui::ButtonSize::Md,
                    "accounts.device.copy",
                    code,
                    feedback,
                    (),
                )),
        )
        .child(ui::note(move || {
            if expired.get() {
                nsh_core::t!("accounts.device.expired")
            } else {
                nsh_core::t!("accounts.device.expires", time = clock(left.get()))
            }
        }))
        .child(error_line(failed))
        .child(
            ui::sized_icon_label_button(
                Variant::Ghost,
                ui::ButtonSize::Sm,
                Icon::SignIn,
                tr("accounts.device.use_browser"),
            )
            .self_start()
            .on_press(move || {
                store.switch_sign_in(id, SignInMethod::Browser);
            }),
        )
}

#[cfg(test)]
mod tests {
    use super::clock;

    #[test]
    fn a_countdown_reads_as_minutes_and_seconds() {
        for (seconds, shown) in [(900, "15:00"), (61, "1:01"), (9, "0:09"), (0, "0:00")] {
            assert_eq!(clock(seconds), shown);
        }
    }
}
