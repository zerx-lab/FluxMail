//! Accounts that connect their own way instead of the app's.

use fluxmail_proto::{AccountId, NewProxyRoute, ProxyMode, ProxyRoute};
use nsh_base::theme;
use nsh_core::prelude::*;

use super::{Task, dialog_actions, discard_edits, form::ProxyDraft, system};
use crate::{
    i18n::tr,
    pages::accounts::guard::hold_settings,
    store::Store,
    ui::{self, ModalPlacement, Variant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    App,
    System,
    Direct,
    Custom,
}

impl Way {
    const ALL: [Self; 4] = [Self::App, Self::System, Self::Direct, Self::Custom];

    fn of(route: Option<&ProxyRoute>) -> Self {
        match route {
            None => Self::App,
            Some(ProxyRoute::System) => Self::System,
            Some(ProxyRoute::Direct) => Self::Direct,
            Some(ProxyRoute::Proxy(_)) => Self::Custom,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::App => "network.accounts.app",
            Self::System => "network.proxy.system",
            Self::Direct => "network.proxy.direct",
            Self::Custom => "network.proxy.custom",
        }
    }
}

#[derive(Clone, PartialEq)]
struct Row {
    id: AccountId,
    address: SharedString,
    route: Option<ProxyRoute>,
}

pub(super) fn section(store: Store) -> impl IntoElement {
    let rows = computed(move || {
        let routes = store
            .network()
            .map(|settings| settings.accounts)
            .unwrap_or_default();
        store
            .accounts()
            .into_iter()
            .map(|account| Row {
                id: account.id,
                address: account.address.as_str().to_owned().into(),
                route: routes
                    .iter()
                    .find(|own| own.account == account.id)
                    .map(|own| own.route.clone()),
            })
            .collect::<Vec<_>>()
    });
    // The first account that follows the system while the app, whose own
    // section says what that is, does not.
    let follower = computed(move || {
        if store
            .network()
            .is_some_and(|settings| settings.mode == ProxyMode::System)
        {
            return None;
        }
        rows.with(|rows| {
            rows.iter()
                .find(|row| Way::of(row.route.as_ref()) == Way::System)
                .cloned()
        })
    });
    let task = Task::new(store);
    let editing = signal(None::<Row>);
    when(
        move || rows.with(|rows| !rows.is_empty()),
        move || {
            view()
                .child(
                    view()
                        .gap_3()
                        .child(ui::form_section(
                            tr("network.accounts.title"),
                            // The accounts are one keyed list in the card:
                            // each brings its own row padding and hairline.
                            ui::form().row(view().my(px(-8.0)).child(each(
                                move || rows.get(),
                                |row: &Row| row.id,
                                move |row, index| account_row(row, index, task, editing),
                            ))),
                        ))
                        .child(when(
                            move || follower.with(Option::is_some),
                            move || {
                                system::status(store, move || {
                                    editing.set(follower.get_untracked());
                                })
                            },
                        ))
                        .child(task.error_line()),
                )
                .child(dynamic(move || {
                    editing
                        .get()
                        .map(|row| untracked(|| editor(store, row, editing).into_element()))
                }))
        },
    )
}

fn account_row(
    row: ReadSignal<Row>,
    index: ReadSignal<usize>,
    task: Task,
    editing: Signal<Option<Row>>,
) -> impl IntoElement {
    let way = move || row.with(|row| Way::of(row.route.as_ref()));
    let shown = move || {
        SharedString::from(row.with(|row| match &row.route {
            Some(ProxyRoute::Proxy(proxy)) => format!("{}:{}", proxy.host, proxy.port),
            route => nsh_core::t!(Way::of(route.as_ref()).key()),
        }))
    };
    let choose = move |next: Way| {
        let route = match next {
            Way::Custom => return editing.set(Some(row.get_untracked())),
            Way::App => None,
            Way::System => Some(NewProxyRoute::System),
            Way::Direct => Some(NewProxyRoute::Direct),
        };
        if next == untracked(way) {
            return;
        }
        let id = row.with_untracked(|row| row.id);
        let forgets = untracked(way) == Way::Custom;
        let store = task.store;
        task.run(
            async move {
                if forgets
                    && !ui::confirm_destructive(
                        nsh_core::t!("network.accounts.forget_title"),
                        "network.accounts.forget_detail",
                        "network.accounts.forget_action",
                    )
                    .await?
                {
                    return Ok(());
                }
                store.set_account_proxy(id, route).await
            },
            |()| {},
        );
    };
    let trigger = ui::dropdown_field_trigger(
        shown,
        move || {
            row.with(|row| nsh_core::t!("network.accounts.route", address = row.address.as_str()))
        },
        move || !task.busy(),
    );
    view()
        .py_2()
        .style_when(
            move || index.get() > 0,
            |style| {
                style
                    .border_t(ui::HAIRLINE)
                    .border_color(move || theme().border)
            },
        )
        .child(
            ui::setting(move || row.with(|row| row.address.to_string())).field(
                ui::menu(trigger, false).children(
                    Way::ALL
                        .into_iter()
                        .map(|option| {
                            ui::check_menu_item(
                                tr(option.key()),
                                move || way() == option,
                                move || choose(option),
                            )
                        })
                        .collect::<Vec<_>>(),
                ),
            ),
        )
}

fn editor(store: Store, row: Row, editing: Signal<Option<Row>>) -> impl IntoElement {
    let id = row.id;
    let task = Task::new(store);
    let draft = ProxyDraft::new(match row.route {
        Some(ProxyRoute::Proxy(proxy)) => Some(proxy),
        _ => None,
    });
    let ask = move |leave: Box<dyn FnOnce()>| {
        task.run(discard_edits(), move |discard| {
            if discard {
                leave();
            }
        });
    };
    hold_settings(move || draft.changed(), ask);
    let close = move || {
        if task.busy.get_untracked() {
            return;
        }
        if untracked(|| draft.changed()) {
            ask(Box::new(move || editing.set(None)));
        } else {
            editing.set(None);
        }
    };
    let save = move || match draft.read() {
        Err(message) => task.error.set(Some(message)),
        Ok(None) => editing.set(None),
        Ok(Some(proxy)) => task.run(
            store.set_account_proxy(id, Some(NewProxyRoute::Proxy(proxy))),
            move |()| editing.set(None),
        ),
    };
    let address = row.address;
    let title = {
        let address = address.clone();
        move || nsh_core::t!("network.accounts.editor_title", address = address.as_str())
    };
    ui::modal(
        title.clone(),
        ui::FORM_DIALOG_WIDTH,
        ModalPlacement::Adaptive,
        close,
        view()
            .style_when(ui::is_compact, |style| style.flex_1())
            .child(ui::dialog_title(title, close))
            .child(
                scroll().flex_shrink(1.0).child(
                    ui::dialog_body()
                        .gap_4()
                        .child(draft.form(move || task.busy(), save))
                        .child(task.error_line()),
                ),
            )
            .child(dialog_actions(
                close,
                move || task.busy(),
                ui::button(Variant::Primary, tr("network.proxy.save"))
                    .busy(move || task.busy())
                    .disabled(move || task.busy())
                    .on_press(save),
            )),
    )
}
