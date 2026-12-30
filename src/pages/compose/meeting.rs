//! A new, independent meeting in the normal composer. The roster is rebuilt
//! from the final envelope every time. Never publish a blind copy or a
//! discarded calendar attendee, even when editing a reopened draft.

mod conflicts;
mod editor;
#[cfg(test)]
mod tests;
mod time;

use std::collections::HashSet;

use fluxmail_proto::{
    Draft, InvitationMethod, NewInvitation, Participant, ParticipantRole, ParticipationStatus,
};
use nsh_core::prelude::*;

use super::{Action, ButtonSize, Icon, Issue, Store, Variant, tr, ui};
use crate::recipient::mailbox_key;

pub(super) const BLIND: &str = "office.meeting.blind";
pub(super) const SELF: &str = "office.meeting.self";
pub(super) const DUPLICATE: &str = "office.meeting.duplicate";

fn supported(invite: &NewInvitation) -> bool {
    invite.method == InvitationMethod::Request
        && invite.uid.is_none()
        && invite.sequence == 0
        && invite.recurrence.is_none()
        && invite.summary.is_none()
        && time::picks(invite, ui::local_zone()).is_some()
}

pub(super) fn check_time(invite: &NewInvitation, action: Action) -> Result<(), Issue> {
    let at = match action {
        Action::Save => return Ok(()),
        Action::Schedule { at, .. } => at,
        Action::Send => ui::now_seconds().ok_or(Issue::Meeting("office.meeting.invalid"))?,
    };
    if !time::in_time(invite, at, ui::local_zone()) {
        return Err(Issue::Meeting(if action == Action::Send {
            "office.meeting.past"
        } else {
            "office.meeting.late"
        }));
    }
    Ok(())
}

pub(super) fn prepare(
    mut invite: NewInvitation,
    draft: &Draft,
    sender: &str,
    action: Action,
) -> Result<NewInvitation, Issue> {
    if !supported(&invite) || draft.reply_of.is_some() || draft.forward_of.is_some() {
        return Err(Issue::Meeting("office.meeting.unsupported"));
    }
    if !draft.bcc.is_empty() {
        return Err(Issue::Meeting(BLIND));
    }
    if draft.to.is_empty() && draft.cc.is_empty() {
        return Err(Issue::NoRecipient);
    }
    if draft.subject.trim().is_empty() || draft.subject.chars().any(char::is_control) {
        return Err(Issue::Meeting("office.meeting.subject"));
    }
    check_time(&invite, action)?;
    let organizer = mailbox_key(sender).ok_or(Issue::SenderMissing)?;
    let mut seen = HashSet::new();
    invite.attendees.clear();
    for (people, role, label) in [
        (&draft.to, ParticipantRole::Required, "compose.to"),
        (&draft.cc, ParticipantRole::Optional, "compose.cc"),
    ] {
        for who in people {
            let key = mailbox_key(&who.address).ok_or(Issue::InvalidAddress(label))?;
            if key == organizer {
                return Err(Issue::Meeting(SELF));
            }
            if !seen.insert(key) {
                return Err(Issue::Meeting(DUPLICATE));
            }
            invite.attendees.push(Participant {
                role,
                address: who.address.clone(),
                name: who
                    .name
                    .clone()
                    .filter(|name| !name.chars().any(char::is_control)),
                rsvp: true,
                status: ParticipationStatus::NeedsAction,
            });
        }
    }
    Ok(invite)
}

pub(super) fn review(draft: &Draft, invitation: &NewInvitation) -> String {
    let mut lines = vec![draft.subject.trim().to_owned(), time::preview(invitation)];
    if let Some(location) = &invitation.location {
        lines.push(location.clone());
    }
    lines.push(nsh_core::t!(
        "office.meeting.counts",
        required = draft.to.len(),
        optional = draft.cc.len()
    ));
    lines.push(nsh_core::t!("office.meeting.visibility"));
    lines.join("\n")
}

pub(super) type Source = (fluxmail_proto::CalendarEventId, i64);

#[derive(Clone, Copy)]
pub(super) struct Control {
    source: Signal<Option<Source>>,
    invite: Signal<Option<NewInvitation>>,
    open: Signal<bool>,
    busy: Signal<bool>,
    available: bool,
}

impl Control {
    pub(super) fn new(
        invite: Signal<Option<NewInvitation>>,
        busy: Signal<bool>,
        available: bool,
        source: Signal<Option<Source>>,
    ) -> Self {
        Self {
            source,
            invite,
            open: signal(false),
            busy,
            available,
        }
    }

    pub(super) fn active(self) -> bool {
        self.invite.with(Option::is_some)
    }

    pub(super) async fn conflict(self, store: Store, invite: &NewInvitation) -> Option<String> {
        conflicts::warning(store, self.source.try_get().flatten(), invite).await
    }

    pub(super) fn editing(self) -> bool {
        self.open.get_untracked()
    }

    fn show(self) {
        if self.available && !self.busy.get_untracked() {
            self.open.set(true);
        }
    }

    pub(super) fn add_button(self, compact: bool) -> impl IntoElement {
        when(
            move || self.available && !self.active(),
            move || {
                if compact {
                    ui::menu_item(Some(Icon::Calendar), tr("office.meeting.add"), move || {
                        self.show()
                    })
                    .disabled(move || self.busy.get())
                    .into_element()
                } else {
                    ui::sized_icon_label_button(
                        Variant::Ghost,
                        ButtonSize::Sm,
                        Icon::Calendar,
                        tr("office.meeting.add"),
                    )
                    .disabled(move || self.busy.get())
                    .on_press(move || self.show())
                    .into_element()
                }
            },
        )
    }

    pub(super) fn row(self) -> impl IntoElement {
        when(
            move || self.active(),
            move || {
                ui::compose_header_row(
                    tr("office.meeting.label"),
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(view().flex_1().min_w(px(132.0)).child(ui::note(move || {
                            self.invite.with(|invite| {
                                invite.as_ref().map(time::preview).unwrap_or_default()
                            })
                        })))
                        .child(
                            ui::sized_button(
                                Variant::Ghost,
                                ButtonSize::Sm,
                                tr("office.meeting.edit"),
                            )
                            .disabled(move || self.busy.get() || !self.available)
                            .on_press(move || self.show()),
                        ),
                    None,
                )
            },
        )
    }

    pub(super) fn dialog(
        self,
        store: Store,
        dirty: impl Fn() + Copy + 'static,
    ) -> impl IntoElement {
        when(self.open, move || editor::dialog(self, store, dirty))
    }
}
