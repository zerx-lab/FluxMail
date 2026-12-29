//! An explicit change to the draft, never an automatic change during send.
//! Keep Bcc recipients blind even when they also occur in a pasted To list.

use super::{ButtonSize, Field, RecipientLists, RecipientSession, Recipients, ui};
use nsh_core::prelude::*;

#[derive(Clone, PartialEq)]
pub(super) struct Move {
    before: RecipientLists,
    was_open: bool,
}

impl Move {
    fn blind(&self) -> impl Iterator<Item = &fluxmail_proto::Correspondent> {
        self.before
            .bcc
            .iter()
            .chain(&self.before.to)
            .chain(&self.before.cc)
    }

    // A template can replace recipients without going through the field
    // editor. Never let an old Undo bring back recipients on another draft.
    fn current(&self, rows: Recipients) -> bool {
        rows.to.chips.with(Vec::is_empty)
            && rows.cc.chips.with(Vec::is_empty)
            && Field::ALL
                .into_iter()
                .all(|f| rows.row(f).input.with(String::is_empty))
            && rows.bcc.chips.with(|list| self.blind().eq(list))
    }
}

pub(super) fn action(
    rows: Recipients,
    session: RecipientSession<impl Fn() + Copy + 'static>,
    moved: Signal<Option<Move>>,
) -> impl IntoElement {
    let undo =
        computed(move || moved.with(|saved| saved.as_ref().is_some_and(|m| m.current(rows))));
    let visible = computed(move || {
        let mut seen = std::collections::HashSet::new();
        rows.collect(Field::Bcc, true, &mut seen);
        let blind = seen.len();
        for field in [Field::To, Field::Cc] {
            rows.collect(field, true, &mut seen);
        }
        seen.len() - blind
    });
    let change = move || {
        if session.busy.get_untracked() || session.picker.get_untracked().is_some() {
            return;
        }
        if let Some(saved) = moved
            .get_untracked()
            .filter(|m| untracked(|| m.current(rows)))
        {
            batch(|| {
                moved.set(None);
                rows.to.chips.set(saved.before.to);
                rows.cc.chips.set(saved.before.cc);
                rows.bcc.chips.set(saved.before.bcc);
                session.show_bcc.set(saved.was_open);
                (session.edit)();
            });
            return;
        }
        let before = match session
            .quote
            .with_untracked(|draft| rows.for_draft(draft.as_deref()))
        {
            Ok(people) => people,
            Err(issue) => {
                session.issue.set(Some(issue));
                return;
            }
        };
        if before.to.len() + before.cc.len() < 2 {
            return;
        }
        let saved = Move {
            before,
            was_open: session.show_bcc.get_untracked(),
        };
        batch(|| {
            rows.bcc.chips.set(saved.blind().cloned().collect());
            rows.to.chips.set(Vec::new());
            rows.cc.chips.set(Vec::new());
            for field in Field::ALL {
                rows.row(field).input.set(String::new());
            }
            session.show_bcc.set(true);
            moved.set(Some(saved));
            (session.edit)();
        });
    };
    when(
        move || undo.get() || (!session.meeting.active() && visible.get() >= 2),
        move || {
            view().flex_row().justify_end().px_3().child(
                ui::sized_button(ui::Variant::Ghost, ButtonSize::Sm, move || {
                    if undo.get() {
                        nsh_core::t!("compose.blind.undo")
                    } else {
                        nsh_core::t!("compose.blind.move", count = visible.get())
                    }
                })
                .min_h(px(if is_desktop() { 28.0 } else { 48.0 }))
                .test_id("compose-blind")
                .disabled(session.busy)
                .on_press(change),
            )
        },
    )
}
