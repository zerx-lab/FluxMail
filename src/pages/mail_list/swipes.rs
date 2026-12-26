//! What the swipes across a mailbox's rows do, as the person set them. Each
//! is a command of the row's menu too.

use std::rc::Rc;

use fluxmail_proto::{MessageId, MessageSummary};
use nsh_core::prelude::*;

use super::{
    MailList, Source,
    batch::{self, Action},
};
use crate::{
    commands::TriageAction,
    pages::message_actions::{run_triage, triage_label},
    store::{Preferences, Store, SwipeAction, Swipes},
    ui::{Icon, SwipeLook, SwipePlace, SwipeState, SwipeTone},
};

fn action_at(swipes: Swipes, place: SwipePlace) -> SwipeAction {
    match (place.right, place.long) {
        (true, false) => swipes.right_short,
        (true, true) => swipes.right_long,
        (false, false) => swipes.left_short,
        (false, true) => swipes.left_long,
    }
}

/// `action` as the list's own command; the others are triage commands.
fn command(
    store: Store,
    prefs: Preferences,
    action: SwipeAction,
    message: &Rc<MessageSummary>,
) -> Option<Action> {
    match action {
        SwipeAction::Read => Some(Action::Seen(!message.flags.seen)),
        SwipeAction::Star => Some(Action::Star(!message.flags.flagged)),
        SwipeAction::Archive => Some(Action::Archive),
        SwipeAction::Trash => Some(Action::Delete),
        SwipeAction::Junk => Some(Action::Junk(
            batch::junk_label(store, prefs, vec![Rc::clone(message)])
                != Some("mail.reader.not_junk"),
        )),
        SwipeAction::None | SwipeAction::Pin | SwipeAction::Aside | SwipeAction::Mute => None,
    }
}

fn triage(action: SwipeAction) -> Option<TriageAction> {
    match action {
        SwipeAction::Pin => Some(TriageAction::Pin),
        SwipeAction::Aside => Some(TriageAction::Aside),
        SwipeAction::Mute => Some(TriageAction::Mute),
        _ => None,
    }
}

/// How `action` shows under the row of `message`; `None` where it does not
/// apply (tracked).
fn look(
    store: Store,
    prefs: Preferences,
    action: SwipeAction,
    message: &Rc<MessageSummary>,
) -> Option<SwipeLook> {
    let label = if let Some(action) = triage(action) {
        triage_label(store, action, std::slice::from_ref(&**message))?
    } else {
        batch::label(
            store,
            prefs,
            std::slice::from_ref(message),
            command(store, prefs, action, message)?,
        )?
    };
    let (icon, tone) = match action {
        SwipeAction::Read if message.flags.seen => (Icon::Mail, SwipeTone::Plain),
        SwipeAction::Read => (Icon::MailCheck, SwipeTone::Plain),
        SwipeAction::Star => (Icon::Star, SwipeTone::Plain),
        SwipeAction::Pin => (Icon::Pin, SwipeTone::Plain),
        SwipeAction::Aside => (Icon::Layers, SwipeTone::Plain),
        SwipeAction::Archive => (Icon::Archive, SwipeTone::Done),
        SwipeAction::Trash => (Icon::Trash, SwipeTone::Danger),
        SwipeAction::Junk => (Icon::Junk, SwipeTone::Danger),
        SwipeAction::Mute | SwipeAction::None => (Icon::BellOff, SwipeTone::Plain),
    };
    Some(SwipeLook {
        icon,
        label: nsh_core::t!(label).into(),
        tone,
    })
}

/// `content`, the row of `message`, with its swipes where fingers press.
pub(super) fn row(
    state: SwipeState<MessageId>,
    store: Store,
    list: MailList,
    prefs: Preferences,
    pane: Owner,
    message: Memo<Option<Rc<MessageSummary>>>,
    content: impl IntoElement,
) -> AnyElement {
    if is_desktop() {
        return content.into_element();
    }
    state
        .row(
            content,
            move || message.with(|message| message.as_ref().map(|message| message.id)),
            move || !list.batch.active.get() && !list.batch.busy.get(),
            move |place| {
                let action = action_at(prefs.swipes(), place);
                message.with(|message| look(store, prefs, action, message.as_ref()?))
            },
            move |id, place| {
                let Some(message) = message.get_untracked().filter(|message| message.id == id)
                else {
                    return false;
                };
                untracked(|| {
                    let action = action_at(prefs.swipes(), place);
                    if let Some(action) = triage(action) {
                        run_triage(store, action, std::slice::from_ref(&*message));
                        return false;
                    }
                    let Some(action) = command(store, prefs, action, &message) else {
                        return false;
                    };
                    // A view across folders can keep what was filed away.
                    let leaves =
                        matches!(action, Action::Archive | Action::Delete | Action::Junk(_))
                            && list.source.with(Source::drops_filed);
                    let sent = batch::act_then(
                        store,
                        list,
                        prefs,
                        pane,
                        vec![message],
                        action,
                        move |all| {
                            if !all {
                                state.bring_back(id);
                            }
                        },
                    );
                    leaves && sent
                })
            },
        )
        .into_element()
}

/// The locale key naming `action` in the settings.
pub(in crate::pages) fn action_label(action: SwipeAction) -> &'static str {
    match action {
        SwipeAction::None => "triage.swipe.none",
        SwipeAction::Read => "triage.swipe.read",
        SwipeAction::Star => "triage.swipe.star",
        SwipeAction::Pin => "triage.pin",
        SwipeAction::Aside => "triage.aside",
        SwipeAction::Archive => "mail.reader.archive",
        SwipeAction::Trash => "mail.reader.trash",
        SwipeAction::Junk => "mail.reader.mark_junk",
        SwipeAction::Mute => "triage.mute",
    }
}
