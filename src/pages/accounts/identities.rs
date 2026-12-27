//! An account's sending identities and the form for one identity.

use std::rc::Rc;

use fluxmail_proto::{
    Account, AccountId, EmailAddress, Identity, IdentityFields, IdentityId, SignaturePosition,
};
use nsh_core::prelude::*;

use super::guard::{Guard, error_line};
use crate::{
    i18n::tr,
    store::{
        Message, Store,
        identities::{IdentityList, IdentityLoad},
    },
    ui::{self, ModalPlacement, Variant},
};

#[derive(Clone, PartialEq)]
enum EditIdentity {
    Add,
    Edit(Rc<Identity>),
}

impl EditIdentity {
    fn id(&self) -> Option<IdentityId> {
        match self {
            Self::Add => None,
            Self::Edit(identity) => Some(identity.id),
        }
    }

    fn original(&self) -> Option<&Identity> {
        match self {
            Self::Add => None,
            Self::Edit(identity) => Some(identity),
        }
    }
}

/// The identity being written, shared by the form and the dialog around it.
#[derive(Clone, Copy)]
struct Draft {
    editing: Signal<Option<EditIdentity>>,
    /// An identity is being saved or removed.
    busy: Signal<bool>,
    dirty: Signal<bool>,
    error: Signal<Option<Message>>,
    guard: Guard,
}

impl Draft {
    fn new() -> Self {
        let error = signal(None);
        let draft = Self {
            editing: signal(None),
            busy: signal(false),
            dirty: signal(false),
            error,
            guard: Guard::new(error),
        };
        draft
            .guard
            .hold(move || draft.dirty.get(), move || draft.busy.get());
        draft
    }

    fn edited(self) {
        batch(|| {
            self.dirty.set(true);
            self.error.set(None);
        });
    }

    fn close(self) {
        batch(|| {
            self.dirty.set(false);
            self.error.set(None);
            self.editing.set(None);
        });
    }

    /// Closes the form once nothing typed is lost, or the person agrees.
    fn leave(self) {
        if !self.busy.get_untracked() {
            self.guard
                .leave(self.dirty.get_untracked(), move || self.close());
        }
    }
}

/// On desktop the list stays in the selected mailbox's Signatures tab.
/// Only a draft needs a modal and a separate focus scope.
pub(super) fn signature_panel(store: Store, account: ReadSignal<Account>) -> impl IntoElement {
    let id = account.with_untracked(|a| a.id);
    let identities = IdentityList::watch(store, id);
    let draft = Draft::new();
    let Draft { editing, busy, .. } = draft;
    let dismiss = move || draft.leave();
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(identity_list(store, account, identities, editing, busy))
        .child(each(
            move || editing.get().into_iter().collect::<Vec<_>>(),
            EditIdentity::id,
            move |target, _| {
                let target = target.get_untracked();
                let title = tr(if target.id().is_some() {
                    "accounts.identities.edit_title"
                } else {
                    "accounts.identities.add_title"
                });
                ui::modal(
                    title,
                    px(820.0),
                    ModalPlacement::Center,
                    dismiss,
                    view()
                        .h(move || px((window().height.0 - 48.0).clamp(0.0, 574.0)))
                        .child(ui::dialog_title(title, dismiss))
                        .child(identity_form(store, id, target, draft)),
                )
            },
        ))
}

pub(super) fn identities_dialog(
    store: Store,
    account: ReadSignal<Account>,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let account_id = account.with_untracked(|account| account.id);
    let identities = IdentityList::watch(store, account_id);
    let draft = Draft::new();
    let Draft { editing, busy, .. } = draft;
    let dismiss = move || {
        if editing.with_untracked(Option::is_some) {
            draft.leave();
        } else if !busy.get_untracked() {
            close();
        }
    };
    let title = move || {
        editing.with(|current| match current {
            None => nsh_core::t!("accounts.identities.title"),
            Some(EditIdentity::Add) => nsh_core::t!("accounts.identities.add_title"),
            Some(EditIdentity::Edit(_)) => nsh_core::t!("accounts.identities.edit_title"),
        })
    };
    ui::modal(
        title,
        ui::DIALOG_WIDTH,
        ModalPlacement::Adaptive,
        dismiss,
        view()
            .min_h(px(0.0))
            .style_when(ui::is_compact, |s| s.flex_1())
            .style_when(
                || !ui::is_compact(),
                |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 680.0))),
            )
            // Only the list has no footer button that dismisses.
            .child(ui::dialog_title_when(
                title,
                move || editing.with(Option::is_some),
                dismiss,
            ))
            .child(when(
                move || editing.with(Option::is_none),
                move || identity_list(store, account, identities, editing, busy),
            ))
            .child(each(
                move || editing.get().into_iter().collect::<Vec<_>>(),
                EditIdentity::id,
                move |target, _| identity_form(store, account_id, target.get_untracked(), draft),
            )),
    )
}

fn identity_list(
    store: Store,
    account: ReadSignal<Account>,
    identities: IdentityList,
    editing: Signal<Option<EditIdentity>>,
    busy: Signal<bool>,
) -> impl IntoElement {
    let ready = move || identities.read(|load| matches!(load, IdentityLoad::Ready(_)));
    let count = move || {
        identities.read(|load| match load {
            IdentityLoad::Ready(identities) => identities.len(),
            _ => 0,
        })
    };
    let failed = move || identities.read(|load| matches!(load, IdentityLoad::Failed(_)));
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(
            ui::dialog_body()
                .flex_1()
                .min_h(px(0.0))
                .gap_3()
                .child(ui::note(move || {
                    account.with(|account| account.address.to_string())
                }))
                .child(when(
                    move || !ready() && !failed(),
                    || ui::loading_state("accounts.identities.loading"),
                ))
                .child(when(failed, move || {
                    ui::error_state(
                        "accounts.identities.failed",
                        move || {
                            identities.read(|load| match load {
                                IdentityLoad::Failed(message) => message.text(),
                                _ => String::new(),
                            })
                        },
                        "common.retry",
                        move || identities.reload(),
                    )
                }))
                .child(when(ready, move || {
                    list(count, move |at| {
                        let identity = computed(move || {
                            identities.read(|load| match load {
                                IdentityLoad::Ready(items) => items.get(at.index()).cloned(),
                                _ => None,
                            })
                        });
                        identity_row(store, identity, count, editing, busy)
                    })
                    .keys(move || {
                        identities.read(|load| match load {
                            IdentityLoad::Ready(items) => items
                                .iter()
                                .map(|identity| identity.id.get())
                                .collect::<Vec<_>>(),
                            _ => Vec::new(),
                        })
                    })
                    .estimated_item_size(px(170.0))
                    .empty(ui::empty_state(
                        "accounts.identities.empty",
                        "accounts.identities.empty_hint",
                    ))
                    .flex_1()
                }))
                .child(when(
                    move || count() == 1,
                    || ui::note(tr("accounts.identities.last")),
                )),
        )
        .child(ui::dialog_footer(
            ui::icon_label_button(
                Variant::Outline,
                ui::Icon::Plus,
                tr("accounts.identities.add"),
            )
            .disabled(move || !ready() || busy.get())
            .on_press(move || editing.set(Some(EditIdentity::Add))),
        ))
}

fn identity_row(
    store: Store,
    identity: Memo<Option<Rc<Identity>>>,
    count: impl Fn() -> usize + Copy + 'static,
    editing: Signal<Option<EditIdentity>>,
    busy: Signal<bool>,
) -> impl IntoElement {
    let address = move || {
        identity.with(|item| {
            item.as_ref()
                .map(|identity| identity.address.to_string())
                .unwrap_or_default()
        })
    };
    let is_default =
        move || identity.with(|item| item.as_ref().is_some_and(|identity| identity.is_default));
    view()
        .gap_2()
        .py_2()
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(ui::provider_badge(address, px(22.0)))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(when(
                            move || {
                                identity
                                    .with(|item| item.as_ref().is_some_and(|i| !i.name.is_empty()))
                            },
                            move || {
                                ui::caption(move || {
                                    identity.with(|item| {
                                        item.as_ref().map(|i| i.name.clone()).unwrap_or_default()
                                    })
                                })
                            },
                        ))
                        .child(ui::note(address)),
                )
                .child(when(is_default, || {
                    ui::note(tr("accounts.identities.default"))
                })),
        )
        .child(ui::accounts::signature_preview(move || {
            identity.with(|item| {
                item.as_ref()
                    .map(|i| match &i.signature_html {
                        Some(html) => (html.clone(), true),
                        None => (i.signature.clone(), false),
                    })
                    .unwrap_or_default()
            })
        }))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .gap_2()
                .child(
                    ui::sized_icon_label_button(
                        Variant::Outline,
                        ui::ButtonSize::Sm,
                        ui::Icon::Compose,
                        tr("accounts.identities.edit"),
                    )
                    .accessibility_label(move || {
                        Some(SharedString::from(nsh_core::t!(
                            "accounts.identities.edit_label",
                            address = address()
                        )))
                    })
                    .disabled(move || busy.get())
                    .on_press(move || {
                        if let Some(identity) = identity.get_untracked() {
                            editing.set(Some(EditIdentity::Edit(identity)));
                        }
                    }),
                )
                .child(
                    ui::sized_icon_label_button(
                        Variant::Ghost,
                        ui::ButtonSize::Sm,
                        ui::Icon::Trash,
                        tr("accounts.identities.remove"),
                    )
                    .accessibility_label(move || {
                        Some(SharedString::from(nsh_core::t!(
                            "accounts.identities.remove_label",
                            address = address()
                        )))
                    })
                    .disabled(move || busy.get() || count() <= 1)
                    .on_press(move || {
                        if let Some(identity) = identity.get_untracked() {
                            remove_identity(store, identity, busy);
                        }
                    }),
                ),
        )
}

fn remove_identity(store: Store, identity: Rc<Identity>, busy: Signal<bool>) {
    busy.set(true);
    let id = identity.id;
    let address = identity.address.to_string();
    let consequence = if identity.is_default {
        "accounts.identities.remove_default_consequence"
    } else {
        "accounts.identities.remove_consequence"
    };
    store.run_operation(async move {
        let result = match ui::confirm_destructive(
            nsh_core::t!("accounts.identities.remove_title", address = &address),
            consequence,
            "accounts.identities.remove_action",
        )
        .await
        {
            Ok(true) => store.remove_identity(id).await,
            Ok(false) => Ok(()),
            Err(error) => Err(error),
        };
        busy.try_set(false);
        if let Err(message) = result {
            store.report_for("accounts.identities.remove_failed", address.into(), message);
        }
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SignatureFormat {
    Plain,
    Html,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SignatureStyle {
    Custom,
    Simple,
    Business,
}

#[derive(Clone, Copy)]
struct Fields {
    name: Signal<String>,
    address: Signal<String>,
    reply_to: Signal<String>,
    plain: Signal<String>,
    html: Signal<String>,
    format: Signal<SignatureFormat>,
    style: Signal<SignatureStyle>,
    company: Signal<String>,
    job: Signal<String>,
    phone: Signal<String>,
    position: Signal<SignaturePosition>,
    make_default: Signal<bool>,
}

impl Fields {
    fn new(original: Option<&Identity>) -> Self {
        let html = original.and_then(|identity| identity.signature_html.as_ref());
        Self {
            name: signal(
                original
                    .map(|identity| identity.name.clone())
                    .unwrap_or_default(),
            ),
            address: signal(
                original
                    .map(|identity| identity.address.to_string())
                    .unwrap_or_default(),
            ),
            reply_to: signal(
                original
                    .and_then(|identity| identity.reply_to.as_ref())
                    .map(ToString::to_string)
                    .unwrap_or_default(),
            ),
            plain: signal(
                original
                    .map(|identity| identity.signature.clone())
                    .unwrap_or_default(),
            ),
            html: signal(html.cloned().unwrap_or_default()),
            style: signal(SignatureStyle::Custom),
            company: signal(String::new()),
            job: signal(String::new()),
            phone: signal(String::new()),
            format: signal(if html.is_some() {
                SignatureFormat::Html
            } else {
                SignatureFormat::Plain
            }),
            position: signal(
                original
                    .map(|identity| identity.signature_position)
                    .unwrap_or_default(),
            ),
            make_default: signal(false),
        }
    }

    /// Presets produce ordinary editable plain text, including for clients
    /// that know nothing about the signature editor.
    fn signature(self) -> (String, bool) {
        let style = self.style.get();
        if style == SignatureStyle::Custom {
            return match self.format.get() {
                SignatureFormat::Plain => (self.plain.get(), false),
                SignatureFormat::Html => (self.html.get(), true),
            };
        }
        let mut lines = vec![self.name.get()];
        if style == SignatureStyle::Business {
            lines.extend([self.job.get(), self.company.get(), self.phone.get()]);
        }
        lines.push(self.address.get());
        let text = lines
            .iter()
            .map(|line| line.trim())
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        (text, false)
    }

    fn read(&self) -> Result<IdentityFields, Message> {
        let address = self
            .address
            .with_untracked(|value| EmailAddress::parse(value))
            .map_err(Message::Address)?;
        let reply_to = self
            .reply_to
            .with_untracked(|value| {
                (!value.trim().is_empty())
                    .then(|| EmailAddress::parse(value))
                    .transpose()
            })
            .map_err(Message::Address)?;
        let (source, html) = untracked(|| self.signature());
        let (signature, signature_html) = if html {
            (String::new(), Some(source))
        } else {
            (source, None)
        };
        Ok(IdentityFields {
            name: self.name.get_untracked(),
            address,
            reply_to,
            signature,
            signature_html,
            is_default: self.make_default.get_untracked(),
            signature_position: self.position.get_untracked(),
        })
    }
}

fn identity_form(
    store: Store,
    account: AccountId,
    target: EditIdentity,
    draft: Draft,
) -> impl IntoElement {
    store.notifications().defer_sync();
    let Draft { busy, error, .. } = draft;
    let fields = Fields::new(target.original());
    let address_locked = target
        .original()
        .is_some_and(|identity| identity.remote_id.is_some());
    let is_default = target
        .original()
        .is_some_and(|identity| identity.is_default);
    let id = target.id();
    let edited = move || draft.edited();
    let disabled = move || busy.get();
    let format = fields.format;
    let position = fields.position;
    let make_default = fields.make_default;
    let save = move || {
        if busy.get_untracked() {
            return;
        }
        let fields = match fields.read() {
            Ok(fields) => fields,
            Err(message) => {
                error.set(Some(message));
                return;
            }
        };
        batch(|| {
            error.set(None);
            busy.set(true);
        });
        // The command can finish after settings closes.
        let owner = Owner::current();
        store.run_operation(async move {
            let address = fields.address.to_string();
            let result = store.save_identity(account, id, fields).await;
            busy.try_set(false);
            match result {
                Ok(()) if owner.is_live() => draft.close(),
                Ok(()) => {}
                Err(message) => {
                    store.report_for("accounts.identities.save_failed", address.into(), message)
                }
            }
        });
    };
    let desktop = is_desktop();
    let sender = view()
        .gap_3()
        .child(desktop.then(|| ui::caption(tr("accounts.identities.sender"))))
        .child(
            ui::text_field("accounts.identities.name", fields.name)
                .optional()
                .auto_focus()
                .disabled(disabled)
                .on_edit(edited),
        )
        .child(
            ui::text_field("accounts.identities.address", fields.address)
                .email()
                .disabled(move || address_locked || disabled())
                .on_edit(edited),
        )
        .child(address_locked.then(|| ui::note(tr("accounts.identities.managed_address"))))
        .child(
            ui::text_field("accounts.identities.reply_to", fields.reply_to)
                .email()
                .optional()
                .disabled(disabled)
                .on_edit(edited),
        );
    let custom = move || {
        view()
            .gap_3()
            .child(ui::section(
                tr("accounts.identities.format"),
                ui::choice(
                    "accounts.identities.format",
                    vec![
                        ui::option(SignatureFormat::Plain, "accounts.identities.plain"),
                        ui::option(SignatureFormat::Html, "accounts.identities.html"),
                    ],
                    move || format.get(),
                    move |value| {
                        format.set(value);
                        edited();
                    },
                )
                .disabled(disabled),
            ))
            .child(
                when(
                    move || format.get() == SignatureFormat::Html,
                    move || {
                        ui::text_field("accounts.identities.html_source", fields.html)
                            .code()
                            .multiline()
                            .optional()
                            .disabled(disabled)
                            .on_edit(edited)
                    },
                )
                .otherwise(move || {
                    ui::text_field("accounts.identities.signature", fields.plain)
                        .multiline()
                        .optional()
                        .disabled(disabled)
                        .on_edit(edited)
                }),
            )
    };
    let signature = view()
        .gap_3()
        .child(desktop.then(|| {
            ui::section(
                tr("accounts.identities.style"),
                ui::choice(
                    "accounts.identities.style",
                    vec![
                        ui::option(SignatureStyle::Custom, "accounts.identities.custom"),
                        ui::option(SignatureStyle::Simple, "accounts.identities.simple"),
                        ui::option(SignatureStyle::Business, "accounts.identities.business"),
                    ],
                    move || fields.style.get(),
                    move |value| {
                        fields.style.set(value);
                        edited();
                    },
                )
                .disabled(disabled),
            )
        }))
        .child(when(
            move || fields.style.get() == SignatureStyle::Custom,
            custom,
        ))
        .child(when(
            move || fields.style.get() == SignatureStyle::Business,
            move || {
                view()
                    .gap_2()
                    .child(
                        ui::text_field("accounts.identities.job", fields.job)
                            .optional()
                            .disabled(disabled)
                            .on_edit(edited),
                    )
                    .child(
                        ui::text_field("accounts.identities.company", fields.company)
                            .optional()
                            .disabled(disabled)
                            .on_edit(edited),
                    )
                    .child(
                        ui::text_field("accounts.identities.phone", fields.phone)
                            .phone()
                            .optional()
                            .disabled(disabled)
                            .on_edit(edited),
                    )
            },
        ))
        .child(desktop.then(|| {
            ui::section(
                tr("accounts.identities.preview"),
                ui::accounts::signature_preview(move || fields.signature()),
            )
        }));
    let options = view()
        .gap_3()
        .child(ui::section(
            tr("accounts.identities.position"),
            ui::choice(
                "accounts.identities.position",
                vec![
                    ui::option(SignaturePosition::Below, "accounts.identities.below"),
                    ui::option(SignaturePosition::Above, "accounts.identities.above"),
                ],
                move || position.get(),
                move |value| {
                    position.set(value);
                    edited();
                },
            )
            .disabled(disabled),
        ))
        .child(if is_default {
            ui::note(tr("accounts.identities.default")).into_element()
        } else {
            ui::section(
                tr("accounts.identities.default"),
                view()
                    .gap_2()
                    .child(
                        ui::choice(
                            "accounts.identities.default",
                            vec![
                                ui::option(false, "accounts.identities.keep_default"),
                                ui::option(true, "accounts.identities.make_default"),
                            ],
                            move || make_default.get(),
                            move |value| {
                                make_default.set(value);
                                edited();
                            },
                        )
                        .disabled(disabled),
                    )
                    .child(ui::note(tr("accounts.identities.default_hint"))),
            )
            .into_element()
        });
    let form = if desktop {
        ui::dialog_body()
            .flex_row()
            .gap_6()
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.0))
                    .gap_4()
                    .child(sender)
                    .child(options),
            )
            .child(view().flex_1().min_w(px(0.0)).child(signature))
    } else {
        ui::dialog_body()
            .gap_3()
            .child(sender)
            .child(signature)
            .child(options)
    };
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(
            scroll()
                .test_id("identity-form")
                .flex_1()
                .min_h(px(0.0))
                .keyboard_taps(KeyboardTaps::Handled)
                .child(form),
        )
        .child(ui::dialog_footer(
            view().flex_1().gap_2().child(error_line(error)).child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::button(Variant::Outline, tr("common.cancel"))
                            .disabled(disabled)
                            .on_press(move || draft.leave()),
                    )
                    .child(
                        ui::button(Variant::Primary, tr("accounts.identities.save"))
                            .disabled(disabled)
                            .busy(busy)
                            .on_press(save),
                    ),
            ),
        ))
}
