//! The settings' triage section: how the inbox is laid out, which senders
//! reach it, the local junk filter, swipes and category colors.

mod colors;
mod senders;

use fluxmail_proto::{Account, AccountId, JunkFilter};
use nsh_base::theme;
use nsh_core::prelude::*;

use crate::{
    extensions::{SurfaceId, ensure_extensions},
    i18n::tr,
    pages::mail_list::{INBOX_LAYOUTS, swipe_label},
    store::{Preferences, Store, SwipeAction, Swipes, use_preferences, use_store},
    ui::{self, ButtonSize},
};

/// Standalone hot-swappable triage settings surface.
pub(super) fn triage_settings_surface() -> impl IntoElement {
    ensure_extensions().render_surface(SurfaceId::SETTINGS_TRIAGE, triage_settings_view)
}

fn triage_settings_view() -> impl IntoElement {
    let store = use_store();
    let prefs = use_preferences();
    view()
        .gap_6()
        .child(ui::section(tr("triage.layout.title"), layout(prefs)))
        .child(ui::section(
            tr("triage.senders.title"),
            senders::senders(store),
        ))
        .child(when(
            move || !accounts(store).is_empty(),
            move || ui::section(tr("triage.junk.title"), junk(store)),
        ))
        // Rows take swipes only where fingers press.
        .child((!is_desktop()).then(|| ui::section(tr("triage.swipe.title"), swipes(prefs))))
        .child(colors::section(store))
}

/// The accounts whose mail FluxMail fetches (tracked).
fn accounts(store: Store) -> Vec<Account> {
    store
        .accounts()
        .into_iter()
        .filter(|account| account.settings.is_some())
        .collect()
}

fn layout(prefs: Preferences) -> impl IntoElement {
    view()
        .gap_3()
        .child(
            ui::choice(
                "triage.layout.title",
                INBOX_LAYOUTS
                    .into_iter()
                    .map(|(layout, label)| ui::option(layout, label))
                    .collect(),
                move || prefs.inbox_layout(),
                move |layout| prefs.set_inbox_layout(layout),
            )
            .stacked(),
        )
        .child(ui::note(tr("triage.layout.hint")))
}

fn junk(store: Store) -> impl IntoElement {
    let ids = computed(move || {
        accounts(store)
            .into_iter()
            .map(|account| account.id)
            .collect::<Vec<_>>()
    });
    view()
        .gap_4()
        .child(ui::note(tr("triage.junk.hint")))
        .child(dynamic(move || {
            let ids = ids.get();
            Some(untracked(|| {
                view()
                    .gap_4()
                    .children(ids.into_iter().map(|id| junk_account(store, id)))
                    .into_element()
            }))
        }))
}

fn junk_account(store: Store, account: AccountId) -> impl IntoElement {
    let address = move || store.folder_account_address(account);
    let filter = signal(None::<JunkFilter>);
    let failed = signal(false);
    let busy = signal(false);
    let read = move || {
        failed.set(false);
        spawn(async move {
            match store.junk_filter(account).await {
                Ok(read) => filter.set(Some(read)),
                Err(_) => failed.set(true),
            }
        });
    };
    read();
    store.on_junk_filter(move |changed| {
        if changed.account == account {
            filter.set(Some(changed.clone()));
        }
    });
    let progress = move || {
        filter.with(|filter| {
            let Some(filter) = filter else {
                return nsh_core::t!("mail.loading");
            };
            if filter.ready() {
                nsh_core::t!(
                    "triage.junk.ready",
                    junk = filter.junk_trained,
                    ham = filter.ham_trained
                )
            } else {
                nsh_core::t!(
                    "triage.junk.learning",
                    junk = filter.junk_trained,
                    ham = filter.ham_trained,
                    required = filter.required
                )
            }
        })
    };
    view()
        .gap_1()
        .child(
            text(address)
                .truncate()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground),
        )
        .child(
            when(failed, move || ui::retry_state("triage.junk.failed", read)).otherwise(
                move || {
                    view()
                        .gap_1()
                        .child(
                            ui::switch_row(
                                "triage.junk.switch",
                                None,
                                move || {
                                    filter.with(|filter| {
                                        filter.as_ref().is_some_and(|filter| filter.enabled)
                                    })
                                },
                                move |enabled| {
                                    busy.set(true);
                                    store.run_operation(async move {
                                        if let Err(error) =
                                            store.set_junk_filter(account, enabled).await
                                        {
                                            store.report("triage.junk.failed", error);
                                        }
                                        busy.try_set(false);
                                    });
                                },
                            )
                            .accessibility_label(move || {
                                Some(
                                    nsh_core::t!("triage.junk.switch_name", address = address())
                                        .into(),
                                )
                            })
                            .disabled(move || busy.get() || filter.with(Option::is_none)),
                        )
                        .child(ui::note(progress))
                },
            ),
        )
}

type Slot = (
    &'static str,
    fn(&Swipes) -> SwipeAction,
    fn(&mut Swipes, SwipeAction),
);

const SLOTS: [Slot; 4] = [
    (
        "triage.swipe.right_short",
        |swipes| swipes.right_short,
        |swipes, action| swipes.right_short = action,
    ),
    (
        "triage.swipe.right_long",
        |swipes| swipes.right_long,
        |swipes, action| swipes.right_long = action,
    ),
    (
        "triage.swipe.left_short",
        |swipes| swipes.left_short,
        |swipes, action| swipes.left_short = action,
    ),
    (
        "triage.swipe.left_long",
        |swipes| swipes.left_long,
        |swipes, action| swipes.left_long = action,
    ),
];

fn swipes(prefs: Preferences) -> impl IntoElement {
    view()
        .gap_2()
        .child(ui::note(tr("triage.swipe.hint")))
        .children(SLOTS.map(|(label, get, set)| {
            let value = move || nsh_core::t!(swipe_label(get(&prefs.swipes())));
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    text(tr(label))
                        .flex_1()
                        .min_w(px(0.0))
                        .text_sm()
                        .text_color(move || theme().foreground),
                )
                .child(
                    ui::trailing_menu(ui::menu_button(ButtonSize::Md, value, move || {
                        format!("{}: {}", nsh_core::t!(label), value())
                    }))
                    .children(SwipeAction::ALL.map(|action| {
                        ui::check_menu_item(
                            tr(swipe_label(action)),
                            move || get(&prefs.swipes()) == action,
                            move || {
                                let mut swipes = untracked(|| prefs.swipes());
                                set(&mut swipes, action);
                                prefs.set_swipes(swipes);
                            },
                        )
                    })),
                )
        }))
}
