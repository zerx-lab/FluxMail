//! The settings' network section: how connections are routed, for the app
//! and per account, and which certificates are trusted beyond the usual.

mod accounts;
mod form;
mod proxy;
mod review;
mod system;
mod trust;

use nsh_core::prelude::*;

use crate::{
    extensions::{SurfaceId, ensure_extensions},
    i18n::tr,
    nav::ensure_nav,
    store::{Message, Store, use_store},
    ui::{self, Variant},
};

pub(crate) use review::certificate_review;

/// Standalone hot-swappable network settings surface.
pub(super) fn network_settings_surface() -> impl IntoElement {
    ensure_extensions().render_surface(SurfaceId::SETTINGS_NETWORK, network_settings_view)
}

fn network_settings_view() -> impl IntoElement {
    let store = use_store();
    let nav = ensure_nav();
    let loading = Task::new(store);
    let load = move || loading.run(store.load_network(), |()| {});
    let ready = computed(move || store.network().is_some());
    effect(move || {
        if !ready.get() {
            untracked(load);
        }
    });
    when(
        move || ready.get(),
        move || {
            ui::cross_fade(
                view()
                    .gap_6()
                    .child(proxy::section(store, nav))
                    .child(accounts::section(store))
                    .child(trust::section(store)),
            )
        },
    )
    .otherwise(move || {
        when(
            move || loading.error.with(Option::is_some),
            move || {
                ui::error_state(
                    "network.load_failed",
                    move || loading.error_text(),
                    "common.retry",
                    load,
                )
            },
        )
        .otherwise(|| ui::loading_state("network.loading"))
    })
}

/// One piece of work at a time, with its progress and its failure shown
/// where it was started.
#[derive(Clone, Copy)]
struct Task {
    store: Store,
    busy: Signal<bool>,
    error: Signal<Option<Message>>,
}

impl Task {
    fn new(store: Store) -> Self {
        Self {
            store,
            busy: signal(false),
            error: signal(None),
        }
    }

    /// Runs `work` even if the control that started it goes away; `done`
    /// only while the page is still there. A failure nobody can see on the
    /// page any more becomes a notification.
    fn run<T: 'static>(
        self,
        work: impl Future<Output = Result<T, Message>> + 'static,
        done: impl FnOnce(T) + 'static,
    ) {
        if self.busy.get_untracked() {
            return;
        }
        batch(|| {
            self.busy.set(true);
            self.error.set(None);
        });
        self.store.run_operation(async move {
            let result = work.await;
            let shown = self.busy.try_get().is_some();
            if shown {
                self.busy.set(false);
            }
            match result {
                Ok(value) if shown => done(value),
                Ok(_) => {}
                Err(error) if shown => self.error.set(Some(error)),
                Err(error) => self.store.report("settings.network", error),
            }
        });
    }

    fn busy(self) -> bool {
        self.busy.get()
    }

    fn error_text(self) -> SharedString {
        self.error.with(|error| {
            error
                .as_ref()
                .map(|message| message.text().into())
                .unwrap_or_default()
        })
    }

    fn error_line(self) -> impl IntoElement {
        when(
            move || self.error.with(Option::is_some),
            move || ui::inline_error(move || self.error_text()),
        )
    }
}

/// Asks before edits are lost.
async fn discard_edits() -> Result<bool, Message> {
    ui::confirm_destructive(
        nsh_core::t!("rules.discard.title"),
        "rules.discard.detail",
        "rules.discard.action",
    )
    .await
}

/// A dialog's cancel and commit, at its end.
fn dialog_actions(
    cancel: impl Fn() + 'static,
    busy: impl Fn() -> bool + Copy + 'static,
    commit: impl IntoElement,
) -> impl IntoElement {
    ui::dialog_footer(
        view()
            .flex_1()
            .flex_row()
            .justify_end()
            .gap_2()
            .child(
                ui::button(Variant::Outline, tr("common.cancel"))
                    .disabled(busy)
                    .on_press(cancel),
            )
            .child(commit),
    )
}
