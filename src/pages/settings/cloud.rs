//! The FluxMail account and the settings it carries between devices.

use fluxmail_proto::{AccountId, EmailAddress};
use nsh_core::prelude::*;

use crate::{
    extensions::{SurfaceId, ensure_extensions},
    i18n::tr,
    pages::accounts::guard::{Guard, error_line},
    store::{Cloud, CloudFailure, CloudStanding, CodeFor, Credentials, Entry, Message, Store},
    ui::{self, ModalPlacement, Variant},
};

mod code;

use code::{Codes, typed};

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
    let leave = move || {
        failure.set(None);
        cloud.sign_out(move |result| {
            failure.try_set(result.err());
        });
    };
    let store = use_context::<Store>();
    let sign_out = when(signed_in, move || {
        ui::sized_button(Variant::Outline, ui::ButtonSize::Sm, tr("cloud.sign_out"))
            .busy(move || cloud.busy())
            .on_press(move || {
                // Mail of accounts that sign in through it stops here.
                let Some(store) = store.filter(|_| untracked(|| cloud.holds_any())) else {
                    return leave();
                };
                store.run_operation(async move {
                    let agreed = ui::confirm_destructive(
                        nsh_core::t!("cloud.sign_out_title"),
                        "cloud.sign_out_consequence",
                        "cloud.sign_out",
                    )
                    .await;
                    match agreed {
                        Ok(true) => leave(),
                        Ok(false) => {}
                        Err(message) => store.report("cloud.sign_out_title", message),
                    }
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
    let registering = signal(false);
    let email = signal(String::new());
    let code = signal(String::new());
    let password = signal(String::new());
    let failure = signal(None::<CloudFailure>);
    let codes = Codes::new(cloud);
    let proof = element_ref();
    let secret = element_ref();
    let registers = move || registering.get();
    let address = move || email.with(|email| email.trim().to_owned());
    let ready = move || filled([email, password]) && (!registers() || filled([code]));
    let send = move || {
        failure.set(None);
        let to = untracked(address);
        codes.send(CodeFor::Register { email: to.clone() }, to, move |result| {
            if result.is_ok() {
                proof.focus();
            }
            failure.try_set(result.err());
        });
    };
    let submit = move || {
        if !untracked(ready) {
            return;
        }
        failure.set(None);
        let credentials = Credentials {
            email: untracked(address),
            password: password.get_untracked(),
        };
        let entry = if untracked(registers) {
            Entry::Register { code: typed(code) }
        } else {
            Entry::SignIn
        };
        cloud.enter(entry, credentials, move |result| {
            // Signed in, this form is gone.
            failure.try_set(result.err());
        });
    };
    let turn = move || {
        batch(|| {
            failure.set(None);
            registering.update(|registering| *registering = !*registering);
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
                        .on_submit(move || {
                            if untracked(registers) {
                                proof.focus();
                            } else {
                                secret.focus();
                            }
                        }),
                )
                .child(when(registers, move || {
                    codes
                        .field("cloud.code", code, address, send)
                        .handle(proof)
                        .disabled(move || cloud.busy())
                        .on_edit(move || failure.set(None))
                        .on_submit(move || secret.focus())
                }))
                .child(
                    ui::text_field("cloud.password", password)
                        .masked()
                        .handle(secret)
                        .disabled(move || cloud.busy())
                        .on_edit(move || failure.set(None))
                        .on_submit(submit),
                )
                .child(ui::hint_text(move || {
                    if !registers() {
                        return nsh_core::t!("cloud.sign_in.about");
                    }
                    let about = nsh_core::t!("cloud.register.about");
                    let address = address();
                    if codes.wait(&address).is_none() {
                        return about;
                    }
                    let sent = nsh_core::t!("cloud.code.sent", address = address);
                    format!("{sent}\n{about}")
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
    let leaving = Codes::new(cloud);
    let arriving = Codes::new(cloud);
    let renewing = Codes::new(cloud);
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
                    move || email_dialog(cloud, leaving, arriving, close),
                ))
                .overlay(when(
                    move || change.get() == Some(Change::Password),
                    move || {
                        let changed = move || {
                            password_changed.try_set(true);
                        };
                        password_dialog(cloud, renewing, changed, close)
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
            let here: Vec<_> = store
                .accounts()
                .into_iter()
                .map(|account| (account.id, account.address))
                .collect();
            // One just added is offered until its round ends. Listed twice,
            // its rows would be made anew then, losing a press under way.
            let mut offered = cloud.offered();
            offered.retain(|address| here.iter().all(|(_, known)| known != address));
            (here, offered)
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
            .map(|(here, offered)| untracked(|| shared_accounts(cloud, store, here, offered)))
    }))
}

fn shared_accounts(
    cloud: Cloud,
    store: Store,
    here: Vec<(AccountId, EmailAddress)>,
    offered: Vec<EmailAddress>,
) -> impl IntoElement {
    let mut form = ui::form().footer(move || {
        if cloud.holds_any() {
            nsh_core::t!("cloud.sync.accounts.about")
        } else {
            String::new()
        }
    });
    for (id, address) in here {
        let address = stored(address);
        let name = move || address.with(|address| address.to_string());
        let shared = move || address.with(|address| cloud.shares_account(address));
        let held = move || address.with(|address| cloud.holds(address));
        form = form
            .row(ui::named_switch_row(
                name,
                move || {
                    if shared() && held() && store.can_share_sign_in(id) {
                        nsh_core::t!("cloud.sync.sign_in.shared")
                    } else {
                        String::new()
                    }
                },
                shared,
                move |on| address.with(|address| cloud.set_shares_account(address, on)),
            ))
            .row_when(
                move || shared() && !held() && store.can_share_sign_in(id),
                move || {
                    ui::setting(tr("cloud.sync.sign_in.here")).control(
                        ui::button(Variant::Outline, tr("cloud.sync.sign_in.share"))
                            .accessibility_label(move || {
                                Some(
                                    nsh_core::t!(
                                        "cloud.sync.sign_in.share_named",
                                        address = name()
                                    )
                                    .into(),
                                )
                            })
                            .busy(move || store.authorizing(id))
                            .on_press(move || store.reauthorize(id)),
                    )
                },
            );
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
fn filled<const N: usize>(fields: [Signal<String>; N]) -> bool {
    fields
        .iter()
        .all(|field| field.with(|text| !text.trim().is_empty()))
}

/// Goes on in the dialog that asked for something, or says there why it was
/// refused.
fn settled(result: Result<(), CloudFailure>, error: Signal<Option<Message>>, go_on: impl Fn()) {
    match result {
        Ok(()) => go_on(),
        Err(failure) => {
            error.try_set(Some(Message::Label(failure.label())));
        }
    }
}

/// The account's address (tracked).
fn own_address(cloud: Cloud) -> String {
    match cloud.standing() {
        CloudStanding::SignedIn(account) => account.email,
        _ => String::new(),
    }
}

/// Where the code to the account's address went, or that one is needed.
fn code_note(cloud: Cloud, codes: Codes) -> String {
    let address = own_address(cloud);
    if codes.wait(&address).is_some() {
        nsh_core::t!("cloud.code.sent", address = address)
    } else {
        nsh_core::t!("cloud.code.about", address = address)
    }
}

/// What the dialog that changes the email address or the password edits.
struct ChangeDraft<const N: usize> {
    /// What is not lost without asking.
    fields: [Signal<String>; N],
    /// Whether the step on screen is filled in.
    ready: Memo<bool>,
    /// Whether a step follows the one on screen.
    more: Signal<bool>,
    /// Whether what leads to that step is under way.
    moving: Memo<bool>,
    error: Signal<Option<Message>>,
}

/// The dialog that changes the account's email address or password. `save`
/// goes on to the next step while there is one.
fn change_dialog<const N: usize>(
    cloud: Cloud,
    title: &'static str,
    steps: usize,
    body: impl IntoElement,
    draft: ChangeDraft<N>,
    save: impl Fn() + Copy + 'static,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let ChangeDraft {
        fields,
        ready,
        more,
        moving,
        error,
    } = draft;
    let guard = Guard::new(error);
    let dirty = move || fields.iter().any(|field| !field.with(String::is_empty));
    guard.hold(dirty, move || cloud.busy());
    let can_go_back = move || steps > 1 && !more.get();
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
                    ui::button(Variant::Outline, move || {
                        if can_go_back() {
                            nsh_core::t!("cloud.change.back")
                        } else {
                            nsh_core::t!("common.cancel")
                        }
                    })
                    .disabled(move || cloud.busy())
                    .on_press(move || {
                        if untracked(can_go_back) {
                            batch(|| {
                                error.set(None);
                                more.set(true);
                            });
                        } else {
                            dismiss();
                        }
                    }),
                )
                .child(
                    ui::button(Variant::Primary, move || {
                        if more.get() {
                            nsh_core::t!("cloud.change.next")
                        } else {
                            nsh_core::t!(title)
                        }
                    })
                    .busy(move || cloud.busy() || moving.get())
                    .disabled(move || !ready.get())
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
                    .child(ui::dialog_body().child(body)),
            )
            .child(footer),
    )
}

/// Two steps: the code sent to the account's address (`leaving`) lets a new
/// address be entered, and the code sent there (`arriving`) makes it the
/// account's.
fn email_dialog(
    cloud: Cloud,
    leaving: Codes,
    arriving: Codes,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let proof = signal(String::new());
    let email = signal(String::new());
    let code = signal(String::new());
    let error = signal(None::<Message>);
    let entering = signal(true);
    let proof_field = element_ref();
    let email_field = element_ref();
    let code_field = element_ref();
    let address = move || email.with(|email| email.trim().to_owned());
    let ready = computed(move || {
        if entering.get() {
            filled([proof, email])
        } else {
            filled([code])
        }
    });
    let send_leaving = move || {
        error.set(None);
        let to = untracked(|| own_address(cloud));
        leaving.send(CodeFor::LeaveEmail, to, move |result| {
            settled(result, error, || proof_field.focus());
        });
    };
    let send_arriving = move || {
        error.set(None);
        let to = untracked(address);
        let what = CodeFor::NewEmail {
            email: to.clone(),
            code: typed(proof),
        };
        arriving.send(what, to, move |result| {
            settled(result, error, || {
                entering.try_set(false);
                code_field.focus();
            });
        });
    };
    let save = move || {
        if !untracked(|| ready.get()) {
            return;
        }
        if !entering.get_untracked() {
            error.set(None);
            cloud.change_email(untracked(address), typed(code), move |result| {
                settled(result, error, close);
            });
        } else if untracked(|| arriving.wait(&address())).is_some_and(|wait| wait > 0) {
            // Back from a step whose code is on its way.
            entering.set(false);
        } else {
            send_arriving();
        }
    };
    let locked = move || cloud.busy() || arriving.sending();
    let body = dynamic(move || {
        if entering.get() {
            return ui::form()
                .row(
                    leaving
                        .field(
                            "cloud.code.current",
                            proof,
                            move || own_address(cloud),
                            send_leaving,
                        )
                        .inline()
                        .auto_focus()
                        .handle(proof_field)
                        .disabled(locked)
                        .on_edit(move || error.set(None))
                        .on_submit(move || email_field.focus()),
                )
                .row(
                    ui::text_field("cloud.email.next", email)
                        .email()
                        .inline()
                        .handle(email_field)
                        .disabled(locked)
                        .on_edit(move || error.set(None))
                        .on_submit(save),
                )
                .footer(move || code_note(cloud, leaving));
        }
        ui::form()
            .row(
                arriving
                    .field("cloud.code.next", code, address, send_arriving)
                    .inline()
                    .auto_focus()
                    .handle(code_field)
                    .disabled(move || cloud.busy())
                    .on_edit(move || error.set(None))
                    .on_submit(save),
            )
            .footer(move || nsh_core::t!("cloud.code.sent", address = address()))
    });
    let draft = ChangeDraft {
        fields: [proof, email, code],
        ready,
        more: entering,
        moving: computed(move || entering.get() && arriving.sending()),
        error,
    };
    change_dialog(cloud, "cloud.email.change", 2, body, draft, save, close)
}

fn password_dialog(
    cloud: Cloud,
    codes: Codes,
    changed: impl Fn() + Copy + 'static,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let code = signal(String::new());
    let next = signal(String::new());
    let error = signal(None::<Message>);
    let proof = element_ref();
    let following = element_ref();
    let ready = computed(move || filled([code, next]));
    let send = move || {
        error.set(None);
        let to = untracked(|| own_address(cloud));
        codes.send(CodeFor::NewPassword, to, move |result| {
            settled(result, error, || proof.focus());
        });
    };
    let save = move || {
        if !untracked(|| ready.get()) {
            return;
        }
        error.set(None);
        cloud.change_password(typed(code), next.get_untracked(), move |result| {
            if result.is_ok() {
                changed();
            }
            settled(result, error, close);
        });
    };
    let form = ui::form()
        .row(
            codes
                .field("cloud.code.current", code, move || own_address(cloud), send)
                .inline()
                .auto_focus()
                .handle(proof)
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
        .footer(move || {
            let about = nsh_core::t!("cloud.password.about");
            format!("{}\n{about}", code_note(cloud, codes))
        });
    let draft = ChangeDraft {
        fields: [code, next],
        ready,
        more: signal(false),
        moving: computed(|| false),
        error,
    };
    change_dialog(cloud, "cloud.password.change", 1, form, draft, save, close)
}
