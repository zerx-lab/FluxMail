//! Attachment browsing controls. The page supplies a flattened view of the
//! matching messages; scrolling never owns disclosure or selection state.

mod columns;
mod cursor;
mod filters;
mod rows;
mod toolbar;

use std::rc::Rc;

use fluxmail_proto::{Attachment, MessageId, PartId};
pub(crate) use fluxmail_proto::{AttachmentCategory as Kind, AttachmentOrder as Sort};
use nsh_base::{CheckboxElement, MenuElement, checkbox, theme};
use nsh_core::prelude::*;

use crate::i18n::tr;
use crate::store::AttachmentBatch;
use crate::ui::appearance::content_surface;
use crate::ui::menu::toolbar_menu_button;
use crate::ui::tokens::{DISABLED_OPACITY, RING_WIDTH, control_height};
use crate::ui::{
    ButtonSize, GUTTER, HAIRLINE, Icon, IconSize, Variant, check_menu_item, icon, menu_button,
    more_button, settle, sized_button, trailing_menu,
};
pub(crate) use columns::columns;
pub(crate) use cursor::Cursor;
pub(crate) use filters::{Filters, advanced, resolve};
pub(crate) use rows::results;
pub(crate) use toolbar::toolbar;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Direction {
    #[default]
    All,
    Received,
    Sent,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Period {
    #[default]
    All,
    Today,
    Week,
    Month,
}

#[derive(Clone, Copy)]
pub(crate) struct Controls {
    pub picker: bool,
    pub selecting: Signal<bool>,
    pub selected_bytes: Memo<u64>,
    pub retained: Memo<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Line {
    Header,
    File {
        files: Rc<[Attachment]>,
        index: usize,
        nested: bool,
        retained: bool,
    },
    More {
        count: usize,
        related: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Row {
    pub id: MessageId,
    pub line: Line,
    pub subject: SharedString,
    pub person: SharedString,
    pub sent: bool,
    pub date: i64,
    pub bytes: u64,
    pub count: usize,
    pub filtered: bool,
    pub selected: bool,
    pub partial: bool,
    pub collapsed: bool,
}

/// A row by what it stands for, wherever it is in the list.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Place {
    Group(MessageId),
    File(MessageId, PartId),
    More(MessageId),
}

impl Place {
    pub fn message(&self) -> MessageId {
        match self {
            Place::Group(id) | Place::File(id, _) | Place::More(id) => *id,
        }
    }
}

/// What the whole list goes by.
#[derive(Clone, Copy)]
pub(crate) struct Status {
    pub controls: Controls,
    pub selected: Memo<usize>,
    pub all: Memo<bool>,
    /// The one message every selected file comes from.
    pub letter: Memo<Option<MessageId>>,
    /// What a batch would save is not settled yet.
    pub unready: Memo<bool>,
    /// No batch can start now.
    pub busy: Memo<bool>,
    /// Files are being kept offline or released, which holds saves.
    pub holding: Memo<bool>,
    /// The rows answer the previous search; the next ones are on their way.
    pub stale: Memo<bool>,
    /// There are rows.
    pub present: Memo<bool>,
    pub batch: Memo<Option<AttachmentBatch>>,
}

/// What the line under the list says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Note {
    Quiet,
    Scope,
    Scanning,
    /// Messages are being downloaded for their files; so many are left.
    Fetching(u32),
    /// The files of `count` messages are not known; `fetch` if downloading
    /// may tell.
    Incomplete {
        count: u32,
        fetch: bool,
    },
    /// So many messages a download could not get.
    Missed(u32),
    Failed(&'static str),
}

#[derive(Clone, Debug)]
pub(crate) enum Action {
    ToggleGroup(MessageId),
    ToggleMore(MessageId),
    /// Adds a row's files to the selection, or takes them out.
    Select(MessageId, Option<PartId>),
    /// Selects a row's files alone.
    SelectOnly(Place),
    /// Selects the rows from the anchor to `to`; `from` starts the range
    /// where there is no anchor, and `additive` keeps the rest selected.
    Extend {
        from: Option<Place>,
        to: Place,
        additive: bool,
    },
    Preview(MessageId, PartId),
    Original(MessageId),
    Save(MessageId, Option<PartId>),
    SelectAll,
    SaveSelected,
    CancelSave,
    SendSelected,
    RetainSelected,
    ReleaseSelected,
    ClearHistory,
    LoadMore,
    ClearSelection,
    Refresh,
    /// Downloads the messages whose files are not known.
    FetchMissing,
    StopFetching,
    /// What the footer offers for mail that is only on the servers.
    Look(LookStep),
    Reset,
}

/// What can be done about a look through mail that is only on the servers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LookStep {
    Start,
    Resume,
    Stop,
    /// Forgets what looks found.
    Clear,
}

/// Where such a look stands.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Look {
    pub note: String,
    pub step: Option<LookStep>,
    /// It runs or has just failed: that comes before what else there is to
    /// say of the list.
    pub urgent: bool,
}

fn count_label(count: usize) -> String {
    if count == 1 {
        nsh_core::t!("attachments.one")
    } else {
        nsh_core::t!("attachments.count", count = count)
    }
}

/// Virtual indices into cached runs of rows; disclosure need not flatten the list.
pub(crate) trait Rows {
    fn len(&self) -> usize;
    fn get(&self, index: usize) -> Option<&Row>;
    fn position(&self, place: &Place) -> Option<usize>;
}

fn choices<T: Copy + Eq + 'static>(
    name: &'static str,
    options: &'static [(T, &'static str)],
    current: impl Fn() -> T + Copy + 'static,
    change: impl Fn(T) + Copy + 'static,
) -> MenuElement {
    let value = move || {
        let selected = current();
        options
            .iter()
            .find(|(v, _)| *v == selected)
            .map(|(_, key)| tr(key)())
            .unwrap_or_default()
    };
    let spoken = move || nsh_core::t!(name, value = value());
    let trigger = if is_desktop() {
        toolbar_menu_button(value, spoken)
    } else {
        menu_button(ButtonSize::Sm, value, spoken)
    };
    options
        .iter()
        .fold(trailing_menu(trigger), |menu, &(v, key)| {
            menu.child(check_menu_item(
                tr(key),
                move || current() == v,
                move || change(v),
            ))
        })
}

const SIZE: Points = px(80.0);
const DATE: Points = px(90.0);
const COMMAND: Points = px(32.0);
/// What a row can do, at its end: open the letter, then save.
const ACTIONS: Points = px(64.0);
/// The column of the branch from a letter's chevron to each of its files.
const GUIDE: Points = px(28.0);

/// The page under the list, on the surface the other columns of mail have.
pub(crate) fn page() -> View {
    view()
        .flex_1()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .bg(content_surface())
}

/// Every kind of row is this high.
fn row_height() -> Points {
    if is_desktop() { px(44.0) } else { px(64.0) }
}

fn selection(
    id: &'static str,
    name: impl Fn() -> String + 'static,
    selected: impl Fn() -> bool + Copy + 'static,
    partial: impl Fn() -> bool + Copy + 'static,
    toggle: impl Fn() + 'static,
) -> CheckboxElement {
    let control = checkbox();
    // A square like the box in it, no higher than the header's buttons, in a
    // column as wide as theirs; a finger gets the whole height of the row.
    let control = if is_desktop() {
        let side = ButtonSize::Sm.height();
        control.size(side).mx((COMMAND - side) / 2.0).self_center()
    } else {
        control.w(control_height()).min_h(ButtonSize::Sm.height())
    };
    control
        .test_id(id)
        .checked(selected)
        .indeterminate(partial)
        .accessibility_label(move || Some(SharedString::from(name())))
        .on_change(move |_: &bool| toggle())
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .rounded(move || theme().radius)
        .hover(|s| s.bg(move || theme().accent))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .indicator_style(move |s| {
            s.size(px(16.0))
                .items_center()
                .justify_center()
                .rounded_sm()
                .border_1()
                .border_color(move || {
                    if selected() || partial() {
                        theme().primary
                    } else {
                        theme().input
                    }
                })
        })
        .indicator(dynamic(move || {
            if partial() || selected() {
                icon(
                    if partial() { Icon::Minus } else { Icon::Check },
                    IconSize::Sm,
                )
                .text_color(move || theme().primary)
                .into_element()
            } else {
                view().into_element()
            }
        }))
}

fn muted(label: impl IntoReactive<SharedString>) -> Text {
    text(label)
        .min_w(px(0.0))
        .truncate()
        .text_xs()
        .text_color(move || theme().muted_foreground)
}

/// Room for content that dims while it answers the previous search.
pub(crate) fn subdued(stale: Memo<bool>) -> View {
    settle(view(), reduce_motion())
        .flex_1()
        .min_h(px(0.0))
        .opacity(move || if stale.get() { DISABLED_OPACITY } else { 1.0 })
}

/// The line under the list. It keeps its height whatever it says, so
/// neither a notice nor a failure moves the rows.
pub(crate) fn footer(
    note: Memo<Note>,
    more: Memo<bool>,
    loading_more: Memo<bool>,
    more_disabled: impl Fn() -> bool + 'static,
    look: Memo<Option<Look>>,
    cursor: Cursor,
    act: impl Fn(Action) + Copy + 'static,
) -> View {
    let failed = move || matches!(note.get(), Note::Failed(_));
    let fetching = move || matches!(note.get(), Note::Fetching(_));
    let fetchable = move || {
        matches!(
            note.get(),
            Note::Fetching(_) | Note::Missed(_) | Note::Incomplete { fetch: true, .. }
        )
    };
    let more_disabled = Rc::new(more_disabled);
    let step = computed(move || look.with(|look| look.as_ref().and_then(|look| look.step)));
    let looked = move || {
        look.with(|look| {
            let look = look.as_ref()?;
            let shown = match note.get() {
                Note::Quiet | Note::Scope => true,
                Note::Failed(_) | Note::Fetching(_) => false,
                _ => look.urgent,
            };
            shown.then(|| look.note.clone())
        })
    };
    view()
        .element_ref(&cursor.beside())
        .flex_shrink_0()
        .flex_row()
        .items_center()
        .gap_2()
        .px(GUTTER)
        .py_1()
        .min_h(ButtonSize::Sm.height() + px(8.0))
        .border_t(HAIRLINE)
        .border_color(move || theme().border)
        .child(
            text(move || match note.get() {
                _ if let Some(looked) = looked() => looked,
                Note::Quiet => String::new(),
                Note::Scope => nsh_core::t!("attachments.scope"),
                Note::Scanning => nsh_core::t!("attachments.scanning"),
                Note::Fetching(1) => nsh_core::t!("attachments.fetching_one"),
                Note::Fetching(count) => nsh_core::t!("attachments.fetching", count = count),
                Note::Incomplete { count: 1, .. } => nsh_core::t!("attachments.incomplete_one"),
                Note::Incomplete { count, .. } => {
                    nsh_core::t!("attachments.incomplete", count = count)
                }
                Note::Missed(1) => nsh_core::t!("attachments.missed_one"),
                Note::Missed(count) => nsh_core::t!("attachments.missed", count = count),
                Note::Failed(key) => tr(key)(),
            })
            .flex_1()
            .min_w(px(0.0))
            .text_xs()
            .text_color(move || {
                if failed() {
                    theme().destructive
                } else {
                    theme().muted_foreground
                }
            }),
        )
        .child(when(failed, move || {
            sized_button(Variant::Outline, ButtonSize::Sm, tr("common.retry"))
                .test_id("attachment-retry")
                .on_press(move || act(Action::Refresh))
        }))
        // One button for both, which keeps the focus.
        .child(when(fetchable, move || {
            let label = move || {
                if fetching() {
                    nsh_core::t!("attachments.fetch_stop")
                } else {
                    nsh_core::t!("attachments.fetch")
                }
            };
            sized_button(Variant::Outline, ButtonSize::Sm, label)
                .test_id("attachment-fetch")
                .on_press(move || {
                    act(if untracked(fetching) {
                        Action::StopFetching
                    } else {
                        Action::FetchMissing
                    });
                })
        }))
        // Starting and stopping is one button too. What forgets the finds is
        // another, so that a press meant to stop cannot land on it.
        .child(when(
            move || !matches!(step.get(), None | Some(LookStep::Clear)),
            move || {
                let label = move || match step.get() {
                    Some(LookStep::Stop) => nsh_core::t!("attachments.fetch_stop"),
                    Some(LookStep::Resume) => nsh_core::t!("attachments.older.resume"),
                    _ => nsh_core::t!("attachments.older.start"),
                };
                sized_button(Variant::Outline, ButtonSize::Sm, label)
                    .test_id("attachment-older-scan")
                    .on_press(move || {
                        if let Some(step) = step.get_untracked() {
                            act(Action::Look(step));
                        }
                    })
            },
        ))
        .child(when(
            move || step.get() == Some(LookStep::Clear),
            move || {
                sized_button(
                    Variant::Ghost,
                    ButtonSize::Sm,
                    tr("attachments.older.clear"),
                )
                .test_id("attachment-older-clear")
                .on_press(move || act(Action::Look(LookStep::Clear)))
            },
        ))
        .child(when(
            move || more.get(),
            move || {
                let disabled = Rc::clone(&more_disabled);
                more_button("mail.load_more", move || loading_more.get())
                    .test_id("attachment-load-more")
                    .disabled(move || !loading_more.get() && disabled())
                    .on_press(move || act(Action::LoadMore))
            },
        ))
}
