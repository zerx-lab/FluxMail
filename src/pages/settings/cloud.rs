//! The FluxMail account and the settings it carries between devices.

use fluxmail_proto::EmailAddress;
use nsh_core::prelude::*;

use crate::{
    extensions::{SurfaceId, ensure_extensions},
    i18n::tr,
    pages::accounts::guard::{Guard, error_line},
    store::{Cloud, CloudFailure, CloudStanding, Credentials, Entry, Message, Store},
    ui::{self, ModalPlacement, Variant},
};

/// Standalone hot-swappable FluxMail account settings surface.
pub(crate) fn cloud_settings_surface() -> impl IntoElement {
    ensure_extensions().render_surface(SurfaceId::SETTINGS_CLOUD, cloud_settings_view)
}

/// Which body the page has. A new email address leaves it as it is, with
/// what is open on it.
#[derive(Clone, PartialEq)]
enum Phase {
    Unknown,
    SignedOut,
    /// The account's id.
    SignedIn(String),
    Failed(CloudFailure),
}

fn cloud_settings_view() -> impl IntoElement {
    view().child(use_context::<Cloud>().map(|cloud| {
        cloud.look();
        let phase = computed(move || match cloud.standing() {
            CloudStanding::Unknown => Phase::Unknown,
            CloudStanding::SignedOut => Phase::SignedOut,
            CloudStanding::SignedIn(account) => Phase::SignedIn(account.id),
            CloudStanding::Failed(failure) => Phase::Failed(failure),
        });
        dynamic(move || {
            let phase = phase.get();
            let under_head = |body: AnyElement| view().gap_5().child(head(cloud)).child(body);
            untracked(|| {
                ui::cross_fade(match phase {
                    Phase::Unknown => under_head(ui::note(tr("cloud.checking")).into_element()),
                    Phase::SignedOut => signed_out(cloud),
                    Phase::SignedIn(_) => under_head(signed_in(cloud).into_element()),
                    Phase::Failed(failure) => under_head(failed(cloud, failure).into_element()),
                })
            })
        })
    }))
}

/// Whose account it is and the way out of it, or what an account is for.
fn head(cloud: Cloud) -> impl IntoElement {
    let email = computed(move || match cloud.standing() {
        CloudStanding::SignedIn(account) => Some(account.email),
        _ => None,
    });
    let signed_in = move || email.with(Option::is_some);
    let failure = signal(None::<CloudFailure>);
    let sign_out = when(signed_in, move || {
        ui::sized_button(Variant::Outline, ui::ButtonSize::Sm, tr("cloud.sign_out"))
            .busy(move || cloud.busy())
            .on_press(move || {
                failure.set(None);
                cloud.sign_out(move |result| {
                    failure.try_set(result.err());
                });
            })
    });
    view()
        .gap_3()
        .child(ui::accounts::service_identity(
            move || {
                email
                    .get()
                    .unwrap_or_else(|| nsh_core::t!("settings.cloud"))
            },
            move || {
                if signed_in() {
                    nsh_core::t!("settings.cloud")
                } else {
                    nsh_core::t!("cloud.about")
                }
            },
            sign_out,
        ))
        .child(refusal(move || failure.get()))
}

fn failed(cloud: Cloud, failure: CloudFailure) -> impl IntoElement {
    view()
        .gap_3()
        .items_start()
        .child(ui::inline_error(tr(failure.label())))
        .child(
            ui::button(Variant::Outline, tr("cloud.retry"))
                .busy(move || cloud.busy())
                .on_press(move || cloud.look()),
        )
}

/// Why the last request was refused, under what it was made with.
fn refusal(failure: impl Fn() -> Option<CloudFailure> + 'static) -> impl IntoElement {
    dynamic(move || {
        failure().map(|failure| view().px_1().child(ui::inline_error(tr(failure.label()))))
    })
}

/// Signing in, or creating an account: one form, which keeps what was typed
/// as it turns from one to the other.
fn signed_out(cloud: Cloud) -> View {
    let entry = signal(Entry::SignIn);
    let email = signal(String::new());
    let password = signal(String::new());
    let failure = signal(None::<CloudFailure>);
    let secret = element_ref();
    let registers = move || entry.get() == Entry::Register;
    let ready = move || filled([email, password]);
    let submit = move || {
        if !untracked(ready) {
            return;
        }
        failure.set(None);
        let credentials = Credentials {
            email: email.with_untracked(|email| email.trim().to_owned()),
            password: password.get_untracked(),
        };
        cloud.enter(entry.get_untracked(), credentials, move |result| {
            // Signed in, this form is gone.
            failure.try_set(result.err());
        });
    };
    let turn = move || {
        batch(|| {
            failure.set(None);
            entry.update(|entry| {
                *entry = match entry {
                    Entry::SignIn => Entry::Register,
                    Entry::Register => Entry::SignIn,
                };
            });
        });
    };
    ui::task_column()
        .py_8()
        .gap_6()
        .child(ui::hero("settings.cloud", "cloud.about", false))
        .child(
            view()
                .gap_3()
                .child(
                    ui::text_field("cloud.email", email)
                        .email()
                        .disabled(move || cloud.busy())
                        .on_edit(move || failure.set(None))
                        .on_submit(move || secret.focus()),
                )
                .child(
                    ui::text_field("cloud.password", password)
                        .masked()
                        .handle(secret)
                        .disabled(move || cloud.busy())
                        .on_edit(move || failure.set(None))
                        .on_submit(submit),
                )
                .child(ui::hint_text(move || {
                    if registers() {
                        nsh_core::t!("cloud.register.about")
                    } else {
                        nsh_core::t!("cloud.sign_in.about")
                    }
                }))
                .child(refusal(move || failure.get())),
        )
        .child(
            view()
                .gap_2()
                .child(
                    ui::button(Variant::Primary, move || {
                        if registers() {
                            nsh_core::t!("cloud.register")
                        } else {
                            nsh_core::t!("cloud.sign_in")
                        }
                    })
                    .w_full()
                    .busy(move || cloud.busy())
                    .disabled(move || !ready())
                    .on_press(submit),
                )
                .child(
                    ui::button(Variant::Ghost, move || {
                        if registers() {
                            nsh_core::t!("cloud.to_sign_in")
                        } else {
                            nsh_core::t!("cloud.to_register")
                        }
                    })
                    .self_center()
                    .disabled(move || cloud.busy())
                    .on_press(turn),
                ),
        )
}

/// What the person changes about the account in a dialog.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Change {
    Email,
    Password,
}

fn signed_in(cloud: Cloud) -> impl IntoElement {
    let change = signal(None::<Change>);
    let password_changed = signal(false);
    let close = move || {
        change.try_set(None);
    };
    view()
        .gap_6()
        .child(
            use_context::<Store>()
                .filter(|_| cloud.can_share())
                .map(|store| sharing(cloud, store)),
        )
        .child(ui::form_section(
            tr("cloud.credentials"),
            ui::form()
                .row(
                    ui::setting(tr("cloud.email")).control(
                        ui::button(Variant::Outline, tr("cloud.change"))
                            .accessibility_label(tr_label("cloud.email.change"))
                            .on_press(move || change.set(Some(Change::Email))),
                    ),
                )
                .row(
                    ui::setting(tr("cloud.password"))
                        .hint(move || {
                            if password_changed.get() {
                                nsh_core::t!("cloud.password.changed")
                            } else {
                                String::new()
                            }
                        })
                        .control(
                            ui::button(Variant::Outline, tr("cloud.change"))
                                .accessibility_label(tr_label("cloud.password.change"))
                                .on_press(move || {
                                    batch(|| {
                                        password_changed.set(false);
                                        change.set(Some(Change::Password));
                                    });
                                }),
                        ),
                )
                .overlay(when(
                    move || change.get() == Some(Change::Email),
                    move || email_dialog(cloud, close),
                ))
                .overlay(when(
                    move || change.get() == Some(Change::Password),
                    move || {
                        let changed = move || {
                            password_changed.try_set(true);
                        };
                        password_dialog(cloud, changed, close)
                    },
                )),
        ))
}

fn tr_label(key: &'static str) -> impl Fn() -> Option<SharedString> + 'static {
    move || Some(nsh_core::t!(key).into())
}

/// Sharing the settings between devices, and which accounts take part.
fn sharing(cloud: Cloud, store: Store) -> impl IntoElement {
    let accounts = computed(move || {
        cloud.shares().then(|| {
            let here: Vec<EmailAddress> = store
                .accounts()
                .into_iter()
                .map(|account| account.address)
                .collect();
            (here, cloud.offered())
        })
    });
    let status = move || match cloud.synced() {
        _ if cloud.syncing() => nsh_core::t!("cloud.sync.running"),
        Some(at) => nsh_core::t!("cloud.sync.at", time = ui::list_date(at)),
        None => nsh_core::t!("cloud.sync.never"),
    };
    let delete = move || {
        store.run_operation(async move {
            let agreed = ui::confirm_destructive(
                nsh_core::t!("cloud.sync.delete_title"),
                "cloud.sync.delete_consequence",
                "cloud.sync.delete",
            )
            .await;
            match agreed {
                Ok(true) => cloud.delete_copy(),
                Ok(false) => {}
                Err(message) => store.report("cloud.sync.delete_title", message),
            }
        });
    };
    let settings = view()
        .gap_3()
        .child(ui::form_section(
            tr("cloud.sync.title"),
            ui::form()
                .row(ui::switch_row(
                    "cloud.sync.switch",
                    Some("cloud.sync.about"),
                    move || cloud.shares(),
                    move |on| cloud.set_shares(on),
                ))
                .row_when(
                    move || cloud.shares(),
                    move || {
                        ui::setting(status).control(
                            ui::button(Variant::Outline, tr("cloud.sync.now"))
                                .busy(move || cloud.syncing())
                                .on_press(move || cloud.sync_now()),
                        )
                    },
                )
                .row_when(
                    move || cloud.shares(),
                    move || {
                        ui::setting(tr("cloud.sync.copy")).control(
                            ui::button(Variant::Outline, tr("cloud.sync.delete"))
                                .disabled(move || cloud.syncing())
                                .on_press(delete),
                        )
                    },
                ),
        ))
        .child(refusal(move || cloud.sharing_failure()));
    view().gap_6().child(settings).child(dynamic(move || {
        accounts
            .get()
            .filter(|(here, offered)| !here.is_empty() || !offered.is_empty())
            .map(|(here, offered)| untracked(|| shared_accounts(cloud, here, offered)))
    }))
}

fn shared_accounts(
    cloud: Cloud,
    here: Vec<EmailAddress>,
    offered: Vec<EmailAddress>,
) -> impl IntoElement {
    let mut form = ui::form();
    for address in here {
        let address = stored(address);
        form = form.row(ui::named_switch_row(
            move || address.with(|address| address.to_string()),
            String::new,
            move || address.with(|address| cloud.shares_account(address)),
            move |on| address.with(|address| cloud.set_shares_account(address, on)),
        ));
    }
    for address in offered {
        let address = stored(address);
        let name = move || address.with(|address| address.to_string());
        form = form.row(
            ui::setting(name).hint(tr("cloud.sync.elsewhere")).control(
                view()
                    .flex_row()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        ui::button(Variant::Outline, tr("cloud.sync.add"))
                            .accessibility_label(move || {
                                Some(nsh_core::t!("cloud.sync.add_named", address = name()).into())
                            })
                            .disabled(move || cloud.syncing())
                            .on_press(move || address.with(|address| cloud.take_offered(address))),
                    )
                    .child(
                        ui::button(Variant::Outline, tr("cloud.sync.remove"))
                            .accessibility_label(move || {
                                Some(
                                    nsh_core::t!("cloud.sync.remove_named", address = name())
                                        .into(),
                                )
                            })
                            .disabled(move || cloud.syncing())
                            .on_press(move || address.with(|address| cloud.drop_offered(address))),
                    ),
            ),
        );
    }
    ui::form_section(tr("cloud.sync.accounts"), form)
}

/// Whether every field has something in it (tracked).
fn filled(fields: [Signal<String>; 2]) -> bool {
    fields
        .iter()
        .all(|field| field.with(|text| !text.trim().is_empty()))
}

/// Closes the dialog that asked for a change, or says there why it was
/// refused.
fn settled(result: Result<(), CloudFailure>, error: Signal<Option<Message>>, close: impl Fn()) {
    match result {
        Ok(()) => close(),
        Err(failure) => {
            error.try_set(Some(Message::Label(failure.label())));
        }
    }
}

/// The dialog that changes the account's email address or password: `form`
/// edits `draft`, which is not lost without asking.
fn change_dialog(
    cloud: Cloud,
    title: &'static str,
    form: ui::Form,
    draft: [Signal<String>; 2],
    error: Signal<Option<Message>>,
    save: impl Fn() + Copy + 'static,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let guard = Guard::new(error);
    let dirty = move || draft.iter().any(|field| !field.with(String::is_empty));
    guard.hold(dirty, move || cloud.busy());
    let dismiss = move || {
        if !untracked(|| cloud.busy()) {
            guard.leave(untracked(dirty), close);
        }
    };
    let footer = ui::dialog_footer(
        view().flex_1().gap_2().child(error_line(error)).child(
            view()
                .flex_row()
                .justify_end()
                .gap_2()
                .child(
                    ui::button(Variant::Outline, tr("common.cancel"))
                        .disabled(move || cloud.busy())
                        .on_press(dismiss),
                )
                .child(
                    ui::button(Variant::Primary, tr(title))
                        .busy(move || cloud.busy())
                        .disabled(move || !filled(draft))
                        .on_press(save),
                ),
        ),
    );
    ui::modal(
        tr(title),
        ui::FORM_DIALOG_WIDTH,
        ModalPlacement::Adaptive,
        dismiss,
        view()
            .min_h(px(0.0))
            .style_when(ui::is_compact, |s| s.flex_1())
            .child(ui::dialog_title(tr(title), dismiss))
            .child(
                scroll()
                    .flex_shrink(1.0)
                    .min_h(px(0.0))
                    .keyboard_taps(KeyboardTaps::Handled)
                    .child(ui::dialog_body().child(form)),
            )
            .child(footer),
    )
}

fn email_dialog(cloud: Cloud, close: impl Fn() + Copy + 'static) -> impl IntoElement {
    let email = signal(String::new());
    let password = signal(String::new());
    let error = signal(None::<Message>);
    let secret = element_ref();
    let ready = move || filled([email, password]);
    let save = move || {
        if !untracked(ready) {
            return;
        }
        error.set(None);
        cloud.change_email(
            password.get_untracked(),
            email.with_untracked(|email| email.trim().to_owned()),
            move |result| settled(result, error, close),
        );
    };
    let form = ui::form()
        .row(
            ui::text_field("cloud.email.next", email)
                .email()
                .inline()
                .auto_focus()
                .disabled(move || cloud.busy())
                .on_edit(move || error.set(None))
                .on_submit(move || secret.focus()),
        )
        .row(
            ui::text_field("cloud.password", password)
                .masked()
                .inline()
                .handle(secret)
                .disabled(move || cloud.busy())
                .on_edit(move || error.set(None))
                .on_submit(save),
        );
    let draft = [email, password];
    change_dialog(cloud, "cloud.email.change", form, draft, error, save, close)
}

fn password_dialog(
    cloud: Cloud,
    changed: impl Fn() + Copy + 'static,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let current = signal(String::new());
    let next = signal(String::new());
    let error = signal(None::<Message>);
    let following = element_ref();
    let ready = move || filled([current, next]);
    let save = move || {
        if !untracked(ready) {
            return;
        }
        error.set(None);
        cloud.change_password(
            current.get_untracked(),
            next.get_untracked(),
            move |result| {
                if result.is_ok() {
                    changed();
                }
                settled(result, error, close);
            },
        );
    };
    let form = ui::form()
        .row(
            ui::text_field("cloud.password.current", current)
                .masked()
                .inline()
                .auto_focus()
                .disabled(move || cloud.busy())
                .on_edit(move || error.set(None))
                .on_submit(move || following.focus()),
        )
        .row(
            ui::text_field("cloud.password.next", next)
                .masked()
                .inline()
                .handle(following)
                .disabled(move || cloud.busy())
                .on_edit(move || error.set(None))
                .on_submit(save),
        )
        .footer(tr("cloud.password.about"));
    let draft = [current, next];
    change_dialog(
        cloud,
        "cloud.password.change",
        form,
        draft,
        error,
        save,
        close,
    )
}
