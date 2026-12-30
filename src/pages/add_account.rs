//! The dialog that adds an account, over the window: first how (signing
//! in with Google, or any other address), then the form of that way, which
//! finds the servers and signs in before it closes. Each step slides in
//! from the side it comes from; Back returns to the choice and keeps what
//! was typed for either way. Closing it ends a sign-in still waiting, and
//! asks before losing what was typed.

use std::rc::Rc;

use nsh_core::prelude::*;

use super::account_form::{Draft, account_form};
use crate::{
    extensions::{SurfaceId, ensure_extensions},
    i18n::tr,
    nav::{AddStep, Nav, ensure_nav},
    store::{AddMethod, Store, use_store},
    ui::{self, EmailProvider, Icon, ModalPlacement, OptionMark},
};

/// The server step's rows fit their fields beside the labels.
const WIDTH: Points = px(480.0);

/// The dialog while it is open (`nav.adding_account()`), at the step it
/// opened at.
pub(crate) fn add_account_dialog() -> impl IntoElement {
    let store = use_store();
    let nav = ensure_nav();
    let extensions = ensure_extensions();
    let opened = computed(move || nav.adding_account());
    dynamic(move || {
        opened.get().map(|step| {
            extensions
                .render_surface(SurfaceId::ADD_ACCOUNT, move || dialog(store, nav, step))
                .into_element()
        })
    })
}

fn dialog(store: Store, nav: Nav, opened_at: AddStep) -> impl IntoElement {
    let step = signal(opened_at);
    // Which way the step coming in slides from: forward from the end,
    // back from the start.
    let forward = stored(true);
    let draft = Draft::new(
        store,
        match opened_at {
            AddStep::Choose => AddMethod::Automatic,
            AddStep::Form(method) => method,
        },
    );
    let dismiss = move || nav.close_add_account();
    let close = move || draft.close(dismiss);
    let on_added: Rc<dyn Fn()> = Rc::new(dismiss);
    let title = move || match step.get() {
        AddStep::Choose => nsh_core::t!("accounts.add.title"),
        AddStep::Form(AddMethod::Gmail) => nsh_core::t!("accounts.add.google"),
        AddStep::Form(AddMethod::Automatic) => nsh_core::t!("accounts.add.other"),
    };
    let choose = move |method: AddMethod| {
        forward.replace(true);
        draft.start(method);
        step.set(AddStep::Form(method));
    };
    let back = move || {
        forward.replace(false);
        step.set(AddStep::Choose);
    };
    let reduced = reduce_motion();
    let body = dynamic(move || {
        let content = match step.get() {
            AddStep::Choose => ui::dialog_body().child(choices(choose)).into_element(),
            AddStep::Form(_) => account_form(draft, back, Rc::clone(&on_added)).into_element(),
        };
        let distance = if forward.get() {
            ui::SLIDE_LG
        } else {
            -ui::SLIDE_LG
        };
        if reduced {
            view().child(content).into_element()
        } else {
            ui::slide(content, distance).into_element()
        }
    });
    ui::modal(
        title,
        WIDTH,
        ModalPlacement::Center,
        close,
        view()
            // While a step runs, the footer's Cancel is the way out.
            .child(ui::dialog_title_when(title, move || draft.busy(), close))
            .child(body),
    )
}

/// The ways to add an account, one button each: the one with a sign-in of
/// its own first, then any other address.
pub(crate) fn choices(on_choose: impl Fn(AddMethod) + Copy + 'static) -> impl IntoElement {
    view()
        .gap_2()
        .child(
            ui::option_button(
                OptionMark::Provider(EmailProvider::Gmail),
                tr("accounts.add.google"),
                tr("accounts.add.google_detail"),
            )
            .on_press(move || on_choose(AddMethod::Gmail)),
        )
        .child(
            ui::option_button(
                OptionMark::Glyph(Icon::AtSign),
                tr("accounts.add.other"),
                tr("accounts.add.other_detail"),
            )
            .on_press(move || on_choose(AddMethod::Automatic)),
        )
}
