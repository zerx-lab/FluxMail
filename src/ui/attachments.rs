//! Attachment browsing controls. The page supplies a flattened view of the
//! matching messages; scrolling never owns disclosure or selection state.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    rc::Rc,
    sync::Arc,
};

use fluxmail_proto::{
    Attachment, AttachmentKind, AttachmentLocation, MessageId, PartId, attachment_kind,
};
pub(crate) use fluxmail_proto::{AttachmentCategory as Kind, AttachmentOrder as Sort};
use nsh_base::{ButtonElement, CheckboxElement, button, checkbox, input, theme};
use nsh_core::{
    AccessibilityValue, EllipsizeMode,
    element::{KeyOptions, after_answer, on_key_with},
    keymap::When,
    prelude::*,
};

use super::{
    ButtonSize, GUTTER, HAIRLINE, Icon, IconSize, ModalPlacement, Variant,
    appearance::content_surface,
    button::{column_button, sized_icon_button},
    check_menu_item, cross_fade, dialog_body, dialog_header, disclosure_chevron, icon,
    kbd::kbd,
    list_date, menu_button, modal, progress_bar, settle, sized_button, sized_icon_label_button,
    tokens::{DISABLED_OPACITY, RING_WIDTH, control_height},
    tooltip::tip,
    trailing_menu,
};
use crate::{
    attachment_security::inspect_attachment_metadata,
    i18n::tr,
    mail_security::{format_file_size, is_dangerous_attachment, sanitize_filename},
    store::{AttachmentBatch, use_preferences},
};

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

mod filters;
pub(crate) use filters::{Filters, advanced, resolve};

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
#[derive(Clone, Debug, PartialEq, Eq)]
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

/// What changes about a row without making it another one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Marks {
    first: bool,
    selected: bool,
    partial: bool,
    open: bool,
}

/// What the whole list goes by.
#[derive(Clone, Copy)]
pub(crate) struct Status {
    pub controls: Controls,
    pub selected: Memo<usize>,
    pub all: Memo<bool>,
    /// What a batch would save is not settled yet.
    pub unready: Memo<bool>,
    /// No batch can start now.
    pub busy: Memo<bool>,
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
    Incomplete(u32),
    Failed(&'static str),
}

/// The keyboard's place in the list. Rows are recycled and rebuilt, so it
/// names what a row stands for, never its index or its element.
#[derive(Clone, Copy)]
pub(crate) struct Cursor {
    list: ElementRef,
    inside: Signal<bool>,
    searching: Signal<bool>,
    /// The row the focus is in, or was in last.
    current: Stored<Option<Place>>,
    /// The row whose main control has the focus.
    main: Signal<Option<Place>>,
    /// The row that takes the focus once it is built.
    target: Signal<Option<Place>>,
}

impl Cursor {
    pub fn new(search: ElementRef) -> Self {
        let cursor = Self {
            list: element_ref(),
            inside: signal(false),
            searching: signal(false),
            current: stored(None),
            main: signal(None),
            target: signal(None),
        };
        if is_desktop() {
            let Self {
                list,
                inside,
                searching,
                ..
            } = cursor;
            list.on_focus_in(move || inside.set(true));
            list.on_focus_out(move || {
                inside.set(false);
                cursor.main.set(None);
            });
            search.on_focus_in(move || searching.set(true));
            search.on_focus_out(move || searching.set(false));
        }
        cursor
    }

    /// The row the focus is in, if it is in the list at all.
    pub fn held(self) -> Option<Place> {
        self.inside
            .get_untracked()
            .then(|| self.current.get())
            .flatten()
    }

    /// Focuses the row for `place`, at once or as soon as it is built.
    pub fn focus(self, place: Place) {
        if is_desktop() {
            self.target.set(Some(place));
        }
    }

    /// Forgets a row that was asked to take the focus and is not built yet,
    /// unless `keep` says it still may. It must not take the focus later,
    /// from whatever the person went on to.
    pub fn release(self, keep: impl FnOnce(&Place) -> bool) {
        let drop = self
            .target
            .with_untracked(|target| target.as_ref().is_some_and(|place| !keep(place)));
        if drop {
            self.target.set(None);
        }
    }

    /// For what stands beside the list: the focus coming into it ends the
    /// wait for a row.
    fn beside(self) -> ElementRef {
        let element = element_ref();
        if is_desktop() {
            element.on_focus_in(move || self.release(|_| false));
        }
        element
    }

    pub fn to_top(self) {
        self.list
            .scroll_to_index(0, percentage(0.0), px(0.0), false);
    }

    fn step(self, rows: &impl Rows, delta: isize) {
        let index = self
            .current
            .get()
            .and_then(|place| rows.position(&place))
            .map_or(0, |index| {
                if self.inside.get_untracked() {
                    index.saturating_add_signed(delta)
                } else {
                    index
                }
            });
        if let Some(row) = rows.get(index) {
            self.target.set(Some(row.place()));
            if let Ok(index) = u32::try_from(index) {
                self.list
                    .scroll_to_index(index, percentage(0.5), px(0.0), false);
            }
        }
    }

    /// The list's own keys, while `active` and the focus is in the list or
    /// its search: the arrows walk the rows, Space selects.
    pub fn bind(
        self,
        rows: Signal<impl Rows + 'static>,
        active: impl Fn() -> bool + 'static,
        act: impl Fn(Action) + Copy + 'static,
    ) {
        if !is_desktop() {
            return;
        }
        let on_row = computed(move || self.inside.get() && self.main.with(Option::is_some));
        effect(move || {
            if !active() {
                return;
            }
            let options = KeyOptions {
                when: When::Always,
                repeat: true,
                for_focus: true,
                ..Default::default()
            };
            if self.inside.get() || self.searching.get() {
                on_key_with("down", options, move |_| {
                    rows.with_untracked(|rows| self.step(rows, 1));
                });
                on_key_with("up", options, move |_| {
                    rows.with_untracked(|rows| self.step(rows, -1));
                });
            }
            if on_row.get() {
                let options = KeyOptions {
                    repeat: false,
                    ..options
                };
                on_key_with("space", options, move |_| {
                    match self.main.with_untracked(Clone::clone) {
                        Some(Place::Group(id)) => act(Action::Select(id, None)),
                        Some(Place::File(id, part)) => act(Action::Select(id, Some(part))),
                        Some(Place::More(id)) => act(Action::ToggleMore(id)),
                        None => {}
                    }
                });
            }
        });
    }

    /// Follows the focus through the row for `place`, whose main control is
    /// `main`, and brings it there when it is asked to.
    fn track(self, line: ElementRef, main: ElementRef, place: Place) {
        if !is_desktop() {
            return;
        }
        // A row built anew while the focus was in it takes the focus back.
        let rebuilt = stored(self.held().as_ref() == Some(&place));
        let here = place.clone();
        line.on_focus_in(move || {
            self.release(|target| *target == here);
            self.current.replace(Some(here.clone()));
        });
        let here = place.clone();
        main.on_focus_in(move || self.main.set(Some(here.clone())));
        let here = place.clone();
        main.on_focus_out(move || {
            if self
                .main
                .with_untracked(|main| main.as_ref() == Some(&here))
            {
                self.main.set(None);
            }
        });
        // Nobody hears the focus leave a row that goes away with it, and
        // Space must not go on selecting a file that is out of sight.
        let here = place.clone();
        cleanup(move || {
            if untracked(|| self.main.try_get()).flatten().as_ref() == Some(&here) {
                self.main.try_set(None);
            }
        });
        effect(move || {
            let wanted = self.target.with(|target| match target {
                Some(target) => {
                    // Asked to go elsewhere: a rebuilt row lets go.
                    rebuilt.replace(false);
                    *target == place
                }
                None => rebuilt.get(),
            });
            if !wanted {
                return;
            }
            let place = place.clone();
            // The list builds a new row before its element is there to take
            // the focus, so the request stands until this update is done.
            after_answer(move || {
                main.focus();
                rebuilt.replace(false);
                if self
                    .target
                    .with_untracked(|target| target.as_ref() == Some(&place))
                {
                    self.target.set(None);
                }
            });
        });
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Action {
    ToggleGroup(MessageId),
    ToggleMore(MessageId),
    Select(MessageId, Option<PartId>),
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
    Reset,
}

fn count_label(count: usize) -> String {
    if count == 1 {
        nsh_core::t!("attachments.one")
    } else {
        nsh_core::t!("attachments.count", count = count)
    }
}

fn search_box(filters: Signal<Filters>, search: ElementRef) -> View {
    let label = tr("attachments.search");
    view()
        .flex_1()
        .min_w(px(0.0))
        .when(is_desktop(), |v| v.max_w(px(420.0)))
        .flex_row()
        .items_center()
        .gap_2()
        .min_h(control_height())
        .ps_2p5()
        .pe_1()
        .rounded(move || theme().radius)
        .bg(move || theme().card)
        .border(HAIRLINE)
        .border_color(move || theme().input)
        .focus_within(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .child(icon(Icon::Search, IconSize::Md).text_color(move || theme().muted_foreground))
        .child(
            input()
                .test_id("attachment-search")
                .element_ref(&search)
                .label(label)
                .placeholder(label)
                .flex_1()
                .min_w(px(0.0))
                .self_stretch()
                .value(move || filters.with(|f| f.query.clone()))
                .on_change(move |s: &str| filters.update(|f| s.clone_into(&mut f.query)))
                .auto_correct(false)
                .text_sm()
                .text_color(move || theme().foreground)
                .placeholder_color(move || color(theme().muted_foreground)),
        )
        .child(when(
            move || filters.with(|f| !f.query.is_empty()),
            move || {
                sized_icon_button(ButtonSize::Xs, Icon::Close, tr("mail.clear_search")).on_press(
                    move || {
                        filters.update(|f| f.query.clear());
                        search.focus();
                    },
                )
            },
        ))
        .child(is_desktop().then(|| kbd(key_label("mod+f"))))
}

fn choices<T: Copy + Eq + 'static>(
    name: &'static str,
    options: &'static [(T, &'static str)],
    current: impl Fn() -> T + Copy + 'static,
    change: impl Fn(T) + Copy + 'static,
) -> impl IntoElement {
    let value = move || {
        let selected = current();
        options
            .iter()
            .find(|(v, _)| *v == selected)
            .map(|(_, key)| tr(key)())
            .unwrap_or_default()
    };
    let trigger = menu_button(ButtonSize::Sm, value, move || {
        nsh_core::t!(name, value = value())
    });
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

pub(crate) fn toolbar(
    filters: Signal<Filters>,
    count: Memo<usize>,
    act: impl Fn(Action) + Copy + 'static,
    search: ElementRef,
    cursor: Cursor,
    controls: Controls,
) -> impl IntoElement {
    let desktop = is_desktop();
    let kinds = view().flex_row().items_center().gap_1().children(
        [
            (Kind::All, "attachments.all"),
            (Kind::Document, "attachments.documents"),
            (Kind::Image, "attachments.images"),
            (Kind::Archive, "attachments.archives"),
            (Kind::Other, "attachments.other"),
        ]
        .into_iter()
        .map(move |(kind, key)| {
            let active = move || filters.with(|f| f.kind == kind);
            sized_button(Variant::Ghost, ButtonSize::Sm, tr(key))
                .px_2()
                .selected(active)
                .style_when(active, |s| s.bg(move || theme().sidebar_accent))
                .on_press(move || filters.update(|f| f.kind = kind))
        }),
    );
    let kinds = if desktop {
        kinds.into_element()
    } else {
        scroll()
            .horizontal()
            .w_full()
            .h(control_height())
            .child(kinds)
            .into_element()
    };
    let count_text = move || {
        text(move || count_label(count.get()))
            .text_xs()
            .tabular_nums()
            .text_color(move || theme().muted_foreground)
    };
    let refresh = tr("attachments.refresh");
    view()
        .element_ref(&cursor.beside())
        .flex_shrink_0()
        .px(GUTTER)
        .py_2()
        .gap_1p5()
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(desktop.then(|| {
                    view()
                        .flex_row()
                        .flex_1()
                        .items_center()
                        .gap_3()
                        .child(
                            text(tr("attachments.title"))
                                .role(AccessibilityRole::Header)
                                .text_lg()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().foreground),
                        )
                        .child(count_text())
                }))
                .child(search_box(filters, search))
                .child(
                    sized_icon_button(ButtonSize::Md, Icon::Refresh, refresh)
                        .test_id("attachment-refresh")
                        .when(desktop, |b| b.tooltip(tip(refresh, Placement::Bottom)))
                        .on_press(move || act(Action::Refresh)),
                )
                .child((!desktop && !controls.picker).then(|| {
                    dynamic(move || {
                        let selecting = controls.selecting.get();
                        let (id, key) = if selecting {
                            ("attachment-cancel-selection", "attachment_list.cancel")
                        } else {
                            ("attachment-select-mode", "attachment_list.select")
                        };
                        sized_button(Variant::Ghost, ButtonSize::Sm, tr(key))
                            .test_id(id)
                            .on_press(move || controls.selecting.set(!selecting))
                    })
                })),
        )
        .child(
            view()
                .when(desktop, |v| {
                    v.flex_row().items_center().justify_between().gap_2()
                })
                .child(kinds)
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap_2()
                        .child(choices(
                            "attachments.direction",
                            &[
                                (Direction::All, "attachments.both"),
                                (Direction::Received, "attachments.received"),
                                (Direction::Sent, "attachments.sent"),
                            ],
                            move || filters.with(|f| f.direction),
                            move |v| filters.update(|f| f.direction = v),
                        ))
                        .child(choices(
                            "attachments.period",
                            &[
                                (Period::All, "attachments.any_time"),
                                (Period::Today, "attachments.today"),
                                (Period::Week, "attachments.week"),
                                (Period::Month, "attachments.month"),
                            ],
                            move || filters.with(|f| f.period),
                            move |v| filters.update(|f| f.period = v),
                        ))
                        .child((!desktop).then(count_text)),
                ),
        )
}

const SIZE: Points = px(80.0);
const DATE: Points = px(90.0);
const COMMAND: Points = px(32.0);
/// What a row can do, at its end: open the letter, then save.
const ACTIONS: Points = px(64.0);
/// The column of the line that ties the files of a letter together.
const GUIDE: Points = px(44.0);

/// The page under the list, as see-through as the other columns of mail.
pub(crate) fn page() -> View {
    let prefs = use_preferences();
    view()
        .flex_1()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .bg(move || content_surface(prefs))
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
    checkbox()
        .test_id(id)
        .checked(selected)
        .indeterminate(partial)
        .accessibility_label(move || Some(SharedString::from(name())))
        .on_change(move |_: &bool| toggle())
        .w(if is_desktop() {
            COMMAND
        } else {
            control_height()
        })
        .min_h(ButtonSize::Sm.height())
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

fn sort_column(filters: Signal<Filters>, by_size: bool) -> ButtonElement {
    let (key, high, low, width) = if by_size {
        ("attachments.size", Sort::Largest, Sort::Smallest, SIZE)
    } else {
        ("attachments.time", Sort::Newest, Sort::Oldest, DATE)
    };
    let next = move || {
        if filters.with(|f| f.sort == high) {
            low
        } else {
            high
        }
    };
    let name = move || {
        tr(match next() {
            Sort::Largest => "attachments.largest",
            Sort::Smallest => "attachments.smallest",
            Sort::Newest => "attachments.newest",
            Sort::Oldest => "attachments.oldest",
        })()
    };
    let active = move || filters.with(|f| !f.recent && (f.sort == high || f.sort == low));
    column_button(tr(key), active)
        .disabled(move || filters.with(|f| f.recent))
        .test_id(if by_size {
            "attachment-sort-size"
        } else {
            "attachment-sort-date"
        })
        .w(width)
        // The label ends where the figures below it end; the arrow goes
        // before it.
        .flex_row_reverse()
        .justify_start()
        .accessibility_label(move || Some(SharedString::from(name())))
        .tooltip(tip(name, Placement::Bottom))
        .on_press(move || {
            let order = next();
            filters.update(|f| f.sort = order);
        })
        .child(when(active, move || {
            dynamic(move || {
                let glyph = if filters.with(|f| f.sort == high) {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronUp
                };
                icon(glyph, IconSize::Sm).text_color(move || theme().primary)
            })
        }))
}

/// What the header shows between the select-all box and the sort columns.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Head {
    Titles,
    Selection,
    Saving,
}

fn title(key: &'static str) -> Text {
    text(tr(key))
        .text_xs()
        .text_color(move || theme().muted_foreground)
}

fn titles() -> View {
    view()
        .flex_row()
        .items_center()
        .child(title("attachments.filename").flex_1().ps_2())
        .child(title("attachments.person").w(percentage(0.19)))
        .child(title("attachments.subject").w(percentage(0.34)))
}

fn selection_bar(status: Status, act: impl Fn(Action) + Copy + 'static) -> View {
    let Status {
        selected,
        controls,
        busy,
        unready,
        ..
    } = status;
    let (id, key) = if controls.picker {
        ("attachment-add-selected", "attachment_list.add")
    } else {
        ("attachment-send-selected", "attachment_list.compose")
    };
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_2()
        .ps_2()
        .child(
            text(move || nsh_core::t!("attachments.selected", count = selected.get()))
                .text_sm()
                .tabular_nums()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().primary),
        )
        .child(muted(move || format_file_size(controls.selected_bytes.get())).tabular_nums())
        .child(
            sized_button(Variant::Primary, ButtonSize::Sm, tr(key))
                .test_id(id)
                .disabled(move || selected.get() == 0 || busy.get())
                .on_press(move || act(Action::SendSelected)),
        )
        .child((!controls.picker).then(|| {
            dynamic(move || {
                let release = controls.retained.get();
                let (id, key) = if release {
                    ("attachment-release-selected", "attachment_list.release")
                } else {
                    ("attachment-retain-selected", "attachment_list.retain")
                };
                sized_button(Variant::Outline, ButtonSize::Sm, tr(key))
                    .test_id(id)
                    .disabled(move || selected.get() == 0 || busy.get())
                    .on_press(move || {
                        act(if release {
                            Action::ReleaseSelected
                        } else {
                            Action::RetainSelected
                        })
                    })
            })
        }))
        .child((is_desktop() && !controls.picker).then(|| {
            sized_icon_label_button(
                Variant::Outline,
                ButtonSize::Sm,
                Icon::Download,
                tr("attachments.save_selected"),
            )
            .test_id("attachment-save-selected")
            // A disabled control would lose focus if the folder dialog is cancelled.
            .disabled(unready)
            .on_press(move || act(Action::SaveSelected))
        }))
        .child(is_desktop().then(|| {
            sized_button(
                Variant::Ghost,
                ButtonSize::Sm,
                tr("attachments.clear_selection"),
            )
            .test_id("attachment-clear-selection")
            .on_press(move || act(Action::ClearSelection))
        }))
}

fn batch_bar(
    batch: Memo<Option<AttachmentBatch>>,
    cancel: ElementRef,
    act: impl Fn(Action) + Copy + 'static,
) -> View {
    let label = move || {
        batch.with(|batch| match batch {
            Some(batch) if batch.stopping => nsh_core::t!("attachments.stopping"),
            Some(batch) => nsh_core::t!(
                "attachments.saving",
                saved = batch.saved,
                total = batch.total
            ),
            None => String::new(),
        })
    };
    let percent = move || {
        batch.with(|batch| {
            let percent = batch.and_then(|b| b.finished.saturating_mul(100).checked_div(b.total));
            percent.map_or(0.0, |p| u8::try_from(p).map_or(100.0, f32::from))
        })
    };
    view()
        .flex_row()
        .items_center()
        .gap_3()
        .ps_2()
        .child(
            text(label)
                .test_id("attachment-save-progress")
                .text_sm()
                .tabular_nums()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground),
        )
        .child(
            view()
                .flex_1()
                .max_w(px(240.0))
                .child(progress_bar(label, percent)),
        )
        .child(
            sized_button(Variant::Ghost, ButtonSize::Sm, tr("common.cancel"))
                .element_ref(&cancel)
                .test_id("attachment-save-cancel")
                // It stays enabled, and so keeps the focus, once it is
                // pressed. The label says that the batch is stopping.
                .on_press(move || act(Action::CancelSave)),
        )
}

/// The line over the rows. It also stands alone, for as long as a batch
/// runs: its progress and Cancel do not depend on what the search finds.
pub(crate) fn columns(
    status: Status,
    filters: Signal<Filters>,
    cursor: Cursor,
    act: impl Fn(Action) + Copy + 'static,
) -> View {
    let Status {
        selected,
        all,
        batch,
        present,
        ..
    } = status;
    let head = view()
        .element_ref(&cursor.beside())
        .flex_row()
        .flex_shrink_0()
        .items_center()
        .px(GUTTER)
        .bg(move || theme().foreground.opacity(0.035))
        .border_b_1()
        .border_color(move || theme().border);
    let select = move || {
        selection(
            "attachment-select-all",
            tr("attachments.select_all"),
            move || all.get(),
            move || selected.get() > 0 && !all.get(),
            move || act(Action::SelectAll),
        )
        .disabled(move || !present.get())
    };
    if !is_desktop() {
        return head
            .min_h(control_height())
            .justify_between()
            .child(
                when(
                    move || status.controls.selecting.get(),
                    move || {
                        view()
                            .flex_1()
                            .flex_row()
                            .items_center()
                            .child(select())
                            .child(selection_bar(status, act).flex_1())
                    },
                )
                .otherwise(move || title("attachments.filename")),
            )
            .child(when(
                move || !filters.with(|f| f.recent),
                move || {
                    choices(
                        "attachments.sort",
                        &[
                            (Sort::Newest, "attachments.newest"),
                            (Sort::Oldest, "attachments.oldest"),
                            (Sort::Largest, "attachments.largest"),
                            (Sort::Smallest, "attachments.smallest"),
                        ],
                        move || filters.with(|f| f.sort),
                        move |v| filters.update(|f| f.sort = v),
                    )
                },
            ));
    }
    let head_kind = computed(move || {
        if batch.with(Option::is_some) {
            Head::Saving
        } else if status.controls.picker || selected.get() > 0 {
            Head::Selection
        } else {
            Head::Titles
        }
    });
    let (bar, select_all, cancel) = (element_ref(), element_ref(), element_ref());
    let within = stored(false);
    bar.on_focus_in(move || {
        within.replace(true);
    });
    bar.on_focus_out(move || {
        within.replace(false);
    });
    head.py_1()
        .child(select().element_ref(&select_all))
        .child(
            view()
                .element_ref(&bar)
                .flex_row()
                .items_center()
                .flex_1()
                .min_w(px(0.0))
                .child(dynamic(move || {
                    let head = head_kind.get();
                    // The control that had the focus goes with its bar. What
                    // the person needs next takes over, once it is built.
                    if within.get() {
                        let next = if head == Head::Saving {
                            cancel
                        } else {
                            select_all
                        };
                        after_answer(move || next.focus());
                    }
                    let content = match head {
                        Head::Titles => titles(),
                        Head::Selection => selection_bar(status, act),
                        Head::Saving => batch_bar(batch, cancel, act),
                    };
                    cross_fade(content).flex_1().min_w(px(0.0))
                })),
        )
        .child(sort_column(filters, true))
        .child(sort_column(filters, false))
        .child((!status.controls.picker).then(|| view().w(ACTIONS).flex_shrink_0()))
}

impl Row {
    fn file_name(&self) -> SharedString {
        match self.file() {
            Some(file) => sanitize_filename(
                file.name.as_deref(),
                &nsh_core::t!("mail.reader.attachment_unnamed"),
            )
            .name
            .into(),
            None => self.subject.clone(),
        }
    }

    fn file(&self) -> Option<&Attachment> {
        match &self.line {
            Line::File { files, index, .. } => files.get(*index),
            _ => None,
        }
    }

    pub fn place(&self) -> Place {
        match (&self.line, self.file()) {
            (_, Some(file)) => Place::File(self.id, file.part.clone()),
            (Line::More { .. }, None) => Place::More(self.id),
            (_, None) => Place::Group(self.id),
        }
    }

    // Hash the borrowed part in place; a MIME section can repeat across messages.
    fn key(&self) -> u64 {
        let mut key = DefaultHasher::new();
        self.id.hash(&mut key);
        std::mem::discriminant(&self.line).hash(&mut key);
        if let Some(file) = self.file() {
            file.part.hash(&mut key);
        }
        key.finish()
    }

    fn person(&self) -> SharedString {
        if self.sent {
            nsh_core::t!("attachments.to", person = self.person.as_ref()).into()
        } else {
            self.person.clone()
        }
    }
}

/// Whether the reader would warn about `file` too.
fn needs_caution(file: &Attachment) -> bool {
    is_dangerous_attachment(file) || inspect_attachment_metadata(file).has_warnings()
}

fn file_icon(file: &Attachment, dangerous: bool) -> Svg {
    let glyph = match attachment_kind(file) {
        AttachmentKind::Pdf | AttachmentKind::Document => Icon::FileText,
        AttachmentKind::Image => Icon::Image,
        AttachmentKind::Archive => Icon::FileArchive,
        AttachmentKind::Spreadsheet => Icon::Table,
        AttachmentKind::Email => Icon::Mail,
        AttachmentKind::Video => Icon::Film,
        AttachmentKind::Audio => Icon::Music,
        AttachmentKind::Calendar => Icon::Calendar,
        AttachmentKind::Text => Icon::Code,
        AttachmentKind::Other => Icon::File,
    };
    icon(glyph, IconSize::Nav).text_color(move || {
        if dangerous {
            theme().destructive
        } else {
            match glyph {
                Icon::Table => super::button::success_color(),
                Icon::FileArchive => theme().color("folder-orange").unwrap_or(theme().primary),
                Icon::File => theme().muted_foreground,
                _ => theme().primary,
            }
        }
    })
}

fn muted(label: impl IntoReactive<SharedString>) -> Text {
    text(label)
        .min_w(px(0.0))
        .truncate()
        .text_xs()
        .text_color(move || theme().muted_foreground)
}

/// The group a row's main control is, for the wash its press shows.
const PRESS: &str = "attachment-row";

/// A row's main control. Its press washes the whole row, `before` and
/// `after` being what the row has on either side of it.
fn row_button(before: Points, after: Points) -> ButtonElement {
    button()
        .group_named(PRESS)
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .min_h(control_height())
        .rounded(move || theme().radius)
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .child(
            settle(view(), reduce_motion())
                .absolute()
                .pointer_events(PointerEvents::None)
                .top(px(0.0))
                .bottom(px(0.0))
                .left(-before)
                .right(-after)
                .group_active_named(PRESS, |s| s.bg(move || theme().primary.opacity(0.12))),
        )
}

/// The ground of a whole row: `inner` rows belong to the letter over them.
/// Hovering deepens the ground a row has, so a selected one stays blue.
fn ground(line: View, inner: bool, selected: impl Fn() -> bool + Copy + 'static) -> View {
    line.when(inner, |v| v.bg(move || theme().foreground.opacity(0.022)))
        .style_when(selected, |s| s.bg(move || theme().primary.opacity(0.12)))
        .when(is_desktop(), |v| {
            v.hover(move |s| {
                s.bg(move || {
                    if selected() {
                        theme().primary.opacity(0.18)
                    } else {
                        theme().foreground.opacity(0.045)
                    }
                })
            })
        })
}

fn more(
    id: MessageId,
    count: usize,
    related: bool,
    grouped: bool,
    selected: impl Fn() -> bool + Copy + 'static,
    cursor: Cursor,
    act: impl Fn(Action) + 'static,
) -> View {
    let (line, main) = (element_ref(), element_ref());
    cursor.track(line, main, Place::More(id));
    let label = move || match (related, count) {
        (false, 1) => nsh_core::t!("attachments.more_one"),
        (true, 1) => nsh_core::t!("attachments.related_one"),
        (false, _) => nsh_core::t!("attachments.more", count = count),
        (true, _) => nsh_core::t!("attachments.related", count = count),
    };
    // Past the checkbox, and the guide line of a group, so that the arrow
    // stands under the file icons and the label under the names.
    let before = match (is_desktop(), grouped) {
        (true, true) => GUTTER + GUIDE + COMMAND,
        (true, false) => GUTTER + COMMAND,
        (false, _) => GUTTER,
    };
    ground(settle(view(), reduce_motion()), grouped, selected)
        .element_ref(&line)
        .flex_row()
        .items_stretch()
        .ps(before)
        .pe(GUTTER)
        .min_h(row_height())
        .child(
            row_button(before, GUTTER)
                .gap_2()
                .ps_2()
                .element_ref(&main)
                .test_id("attachment-more")
                .accessibility_label(move || Some(SharedString::from(label())))
                .expanded(|| Some(false))
                .on_press(move || act(Action::ToggleMore(id)))
                .child(view().w(px(18.0)).items_center().child(
                    icon(Icon::ChevronRight, IconSize::Sm).text_color(move || theme().primary),
                ))
                .child(
                    text(label)
                        .flex_1()
                        .text_sm()
                        .text_color(move || theme().primary),
                ),
        )
}

fn original(row: &Row, group: bool, act: impl Fn(Action) + 'static) -> ButtonElement {
    let subject = row.subject.clone();
    let id = row.id;
    let name = move || nsh_core::t!("attachments.original_label", subject = subject.as_ref());
    sized_icon_button(ButtonSize::Sm, Icon::MailOpen, name)
        .when(is_desktop(), |b| {
            b.tooltip(tip(tr("attachments.original"), Placement::Top))
        })
        .test_id(if group {
            "attachment-original"
        } else {
            "attachment-original-file"
        })
        .on_press(move || act(Action::Original(id)))
}

/// Saves a row's file or files. While it is `busy` the button looks disabled
/// but is not: a disabled control would lose the focus, and the arrow keys
/// with it. The action ignores another press.
fn save(
    row: &Row,
    name: SharedString,
    busy: impl Fn() -> bool + Clone + 'static,
    act: impl Fn(Action) + 'static,
) -> ButtonElement {
    let id = row.id;
    let count = row.count;
    let part = row.file().map(|f| f.part.clone());
    let group = part.is_none();
    let label = move || {
        if group {
            nsh_core::t!(
                "attachments.save_group",
                count = count,
                subject = name.as_ref()
            )
        } else {
            nsh_core::t!("mail.reader.attachment_download", name = name.as_ref())
        }
    };
    let control = sized_icon_button(ButtonSize::Sm, Icon::Download, label.clone());
    let control = if group {
        control
            .test_id("attachment-save-group")
            .tooltip(tip(tr("mail.reader.attachment_save_all"), Placement::Top))
    } else {
        control
            .test_id("attachment-save-file")
            .tooltip(tip(label, Placement::Top))
    };
    control
        .busy(busy.clone())
        .opacity(move || if busy() { DISABLED_OPACITY } else { 1.0 })
        .on_press(move || act(Action::Save(id, part.clone())))
}

fn availability(row: &Row, file: &Attachment) -> &'static str {
    if matches!(row.line, Line::File { retained: true, .. }) {
        return "attachment_list.kept";
    }
    match file.location {
        AttachmentLocation::Remote => "attachment_list.online",
        AttachmentLocation::LocalMessage => "attachment_list.local_message",
        AttachmentLocation::Cached => "attachment_list.cached",
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Details {
    name: SharedString,
    person: SharedString,
    subject: SharedString,
    date: i64,
    size: String,
    status: &'static str,
}

fn detail_modal(
    rows: Signal<impl Rows + 'static>,
    details: Signal<Option<Place>>,
    selecting: Signal<bool>,
) -> impl IntoElement {
    let current = computed(move || {
        let place = details.get()?;
        rows.with(|rows| {
            let row = rows.get(rows.position(&place)?)?;
            let file = row.file()?;
            Some(Details {
                name: row.file_name(),
                person: row.person(),
                subject: row.subject.clone(),
                date: row.date,
                size: format_file_size(row.bytes),
                status: availability(row, file),
            })
        })
    });
    effect(move || {
        if details.with(Option::is_some) && (!selecting.get() || current.with(Option::is_none)) {
            details.set(None);
        }
    });
    dynamic(move || {
        let Some(file) = current.get() else {
            return view().into_element();
        };
        let title = tr("attachment_list.details");
        let close = move || details.set(None);
        let content = dialog_body()
            .gap_3()
            .child(
                text(file.name)
                    .text_base()
                    .font_weight(FontWeight::MEDIUM)
                    .selectable(true),
            )
            .child(text(file.subject).text_sm().selectable(true))
            .child(text(file.person).text_sm().selectable(true))
            .child(text(list_date(file.date)).text_sm())
            .child(text(file.size).text_sm().tabular_nums())
            .child(text(tr(file.status)).text_sm());
        modal(
            title,
            px(440.0),
            ModalPlacement::Center,
            close,
            view()
                .min_h(px(0.0))
                .child(dialog_header(title, close))
                .child(
                    scroll()
                        .flex_shrink(1.0)
                        .max_h(move || px((window().height.0 * 0.65).min(560.0)))
                        .child(content),
                ),
        )
        .into_element()
    })
}

fn item(
    row: &Row,
    marks: Memo<Marks>,
    status: Status,
    cursor: Cursor,
    saving: impl Fn(MessageId, &PartId) -> bool + Copy + 'static,
    act: impl Fn(Action) + Copy + 'static,
    details: Signal<Option<Place>>,
) -> View {
    let id = row.id;
    let selected = move || marks.with(|m| m.selected);
    if let Line::More { count, related } = row.line {
        // One file alone has no header to be grouped under.
        return more(id, count, related, row.count > 1, selected, cursor, act);
    }
    let partial = move || marks.with(|m| m.partial);
    let open = move || marks.with(|m| m.open);
    let (line_ref, main_ref) = (element_ref(), element_ref());
    cursor.track(line_ref, main_ref, row.place());
    let caution = row.file().is_some_and(needs_caution);
    let desktop = is_desktop();
    let nested = matches!(row.line, Line::File { nested: true, .. });
    let group = matches!(row.line, Line::Header);
    let count = row.count;
    let filtered = row.filtered;
    let size = format_file_size(row.bytes);
    let location = row.file().map(|file| availability(row, file));
    let picker = status.controls.picker;
    let choosing = status.controls.selecting.get();
    let name = row.file_name();
    let title = text(name.clone())
        .min_w(px(0.0))
        .truncate()
        // A shortened name still says what kind of file it is.
        .text_overflow(if group {
            EllipsizeMode::Tail
        } else {
            EllipsizeMode::Middle
        })
        .text_sm()
        .font_weight(if group {
            FontWeight::NORMAL
        } else {
            FontWeight::MEDIUM
        })
        .text_color(move || {
            if group {
                theme().secondary_foreground
            } else {
                theme().foreground
            }
        });
    let warning = caution.then(|| {
        text(tr("mail.reader.attachment_caution"))
            .flex_shrink_0()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(move || theme().destructive)
    });
    let date = row.date;
    let guide = match (nested, desktop) {
        (false, _) => px(0.0),
        (true, true) => GUIDE,
        (true, false) => px(12.0),
    };
    let before = GUTTER
        + guide
        + if desktop {
            COMMAND
        } else if choosing {
            control_height()
        } else {
            px(0.0)
        };
    let after = GUTTER
        + if desktop && !picker {
            ACTIONS
        } else if !desktop && !nested && !choosing {
            ButtonSize::Sm.height()
        } else {
            px(0.0)
        };
    let main = row_button(before, after);
    let label = name.clone();
    let (main, mark) = if let Some(file) = row.file() {
        let part = file.part.clone();
        let main = main
            .test_id(if choosing {
                "attachment-choose"
            } else {
                "attachment-preview"
            })
            .accessibility_label(move || {
                Some(SharedString::from(if choosing {
                    nsh_core::t!("attachments.select_file", name = label.as_ref())
                } else if caution {
                    nsh_core::t!("attachments.preview_caution", name = label.as_ref())
                } else {
                    nsh_core::t!("mail.reader.attachment_preview", name = label.as_ref())
                }))
            })
            .when(desktop, |b| {
                let full_name = name.clone();
                b.tooltip(tip(move || full_name.to_string(), Placement::Top))
            })
            .on_press(move || {
                act(if choosing {
                    Action::Select(id, Some(part.clone()))
                } else {
                    Action::Preview(id, part.clone())
                })
            });
        (main, file_icon(file, caution).into_element())
    } else {
        let bytes = size.clone();
        let main = main
            .test_id("attachment-collapse")
            .accessibility_label(move || {
                Some(SharedString::from(nsh_core::t!(
                    "attachments.group",
                    subject = label.as_ref(),
                    count = count,
                    size = bytes.as_str()
                )))
            })
            .expanded(move || Some(open()))
            .on_press(move || act(Action::ToggleGroup(id)));
        (main, disclosure_chevron(open).into_element())
    };
    let group_count = move || {
        if filtered {
            nsh_core::t!("attachment_list.matches", count = count)
        } else {
            count_label(count)
        }
    };
    // The label names the file or the letter alone; the columns follow.
    let columns: Vec<SharedString> = (!nested)
        .then(|| row.person())
        .into_iter()
        .chain((!nested && !group).then(|| row.subject.clone()))
        .chain((!group).then(|| size.clone().into()))
        .chain(location.map(|key| SharedString::from(tr(key)())))
        .chain(
            (choosing && caution)
                .then(|| SharedString::from(tr("mail.reader.attachment_caution")())),
        )
        .collect();
    let main = main.element_ref(&main_ref).accessibility_value(move || {
        let mut columns = columns.clone();
        if !nested {
            columns.push(list_date(date));
        }
        Some(AccessibilityValue {
            text: Some(Arc::from(columns.join(", "))),
            ..AccessibilityValue::default()
        })
    });
    let what = view()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap_2()
        .ps_2()
        .child(mark);
    let what = if desktop {
        // Tags follow the name rather than the column's far edge, where they
        // would read as part of the next column. The name gives way for
        // them, and for a gap that sets them apart from the person.
        what.pe_4()
            .child(
                view()
                    .min_w(px(0.0))
                    .flex_shrink(1.0)
                    .child(title)
                    .child(location.map(|key| muted(tr(key)))),
            )
            .child(warning)
            .child(group.then(|| muted(group_count).flex_shrink_0()))
    } else {
        let detail = if group && filtered {
            group_count()
        } else if group {
            nsh_core::t!(
                "mail.reader.attachments_many",
                count = count,
                size = size.as_str()
            )
        } else {
            size.clone()
        };
        what.child(
            view().flex_1().min_w(px(0.0)).gap_1().child(title).child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child((!nested).then(|| muted(row.person()).flex_1()))
                    .child(warning)
                    .child(muted(detail).tabular_nums().flex_shrink(1.0))
                    .child(location.map(|key| muted(tr(key)).flex_shrink(1.0))),
            ),
        )
    };
    let mut line = ground(settle(view(), reduce_motion()), group || nested, selected)
        .element_ref(&line_ref)
        .flex_row()
        .items_stretch()
        .px(GUTTER)
        .min_h(row_height())
        // Only letters are divided; the header has its own line.
        .when(!nested, |v| {
            v.border_t_1().border_color(move || {
                let marks = marks.get();
                if marks.first {
                    theme().border.opacity(0.0)
                } else if marks.selected {
                    // The neutral line drowns in the wash.
                    theme().primary.opacity(0.24)
                } else {
                    theme().border.opacity(0.7)
                }
            })
        })
        .when(nested, |v| {
            v.child(
                view()
                    .w(guide)
                    .items_center()
                    .child(view().w(HAIRLINE).flex_1().bg(move || theme().border)),
            )
        });
    if desktop || choosing {
        let choice = name.clone();
        let part = row.file().map(|f| f.part.clone());
        line = line.child(selection(
            if group {
                "attachment-select-group"
            } else {
                "attachment-select-file"
            },
            move || {
                if group {
                    let key = if filtered {
                        "attachment_list.select_matches"
                    } else {
                        "attachment_list.select_group"
                    };
                    nsh_core::t!(key, count = count, subject = choice.as_ref())
                } else {
                    nsh_core::t!("attachments.select_file", name = choice.as_ref())
                }
            },
            selected,
            partial,
            move || act(Action::Select(id, part.clone())),
        ));
    }
    let context = view()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .child(what)
        .child(
            (desktop && !nested)
                .then(|| view().w(percentage(0.19)).pe_2().child(muted(row.person()))),
        )
        .child((desktop && !nested).then(|| {
            view()
                .w(percentage(0.34))
                .pe_2()
                .child((!group).then(|| muted(row.subject.clone())))
        }));
    let detail_button = location.filter(|_| !desktop && choosing).map(|_| {
        let place = row.place();
        let label = name.clone();
        sized_button(
            Variant::Ghost,
            ButtonSize::Sm,
            tr("attachment_list.details"),
        )
        .test_id("attachment-details")
        .accessibility_label(move || {
            Some(SharedString::from(nsh_core::t!(
                "attachment_list.details_label",
                name = label.as_ref()
            )))
        })
        .on_press(move || details.set(Some(place.clone())))
    });
    let main = main
        .child(context)
        .child(desktop.then(|| {
            view()
                .w(SIZE)
                .pe_1()
                .child(muted(size).tabular_nums().text_right())
        }))
        .child((desktop || (!nested && !choosing)).then(|| {
            view().when(desktop, |v| v.w(DATE).pe_1()).child(
                (!nested).then(|| muted(move || list_date(date)).tabular_nums().text_right()),
            )
        }));
    let line = line.child(main);
    if choosing {
        return line.child(detail_button);
    }
    line.child(if desktop {
        let part = row.file().map(|f| f.part.clone());
        let busy = move || match &part {
            Some(part) => saving(id, part),
            None => status.busy.get(),
        };
        view()
            .w(ACTIONS)
            .flex_shrink_0()
            .flex_row()
            .items_center()
            .justify_around()
            .child(original(row, group, act))
            .child(save(row, name, busy, act))
    } else {
        view()
            .justify_center()
            .child((!nested).then(|| original(row, group, act)))
    })
}

/// Virtual indices into cached runs of rows; disclosure need not flatten the list.
pub(crate) trait Rows {
    fn len(&self) -> usize;
    fn get(&self, index: usize) -> Option<&Row>;
    fn position(&self, place: &Place) -> Option<usize>;
}

pub(crate) fn results(
    rows: Signal<impl Rows + 'static>,
    status: Status,
    cursor: Cursor,
    saving: impl Fn(MessageId, &PartId) -> bool + Copy + 'static,
    act: impl Fn(Action) + Copy + 'static,
) -> impl IntoElement {
    let details = signal(None);
    let list = nsh_core::element::list(
        move || rows.with(|items| items.len()),
        move |at| {
            // Keep focus on the existing checkbox/disclosure as it changes.
            // Only the row content (including a recycled slot's new identity)
            // should rebuild its controls.
            let content = computed(move || {
                rows.with(|items| {
                    items.get(at.index()).map(|r| Row {
                        selected: false,
                        partial: false,
                        collapsed: false,
                        ..r.clone()
                    })
                })
            });
            let marks = computed(move || {
                let index = at.index();
                rows.with(|items| {
                    items.get(index).map_or_else(Marks::default, |row| Marks {
                        first: index == 0,
                        selected: row.selected,
                        partial: row.partial,
                        open: !row.collapsed,
                    })
                })
            });
            dynamic(move || {
                content.with(|row| match row {
                    Some(row) => item(row, marks, status, cursor, saving, act, details),
                    None => view(),
                })
            })
        },
    )
    .key_at(move |index| rows.with(|items| items.get(index).map(Row::key)))
    .on_load_more(move || act(Action::LoadMore))
    .keyboard_taps(KeyboardTaps::Handled)
    .estimated_item_size(row_height())
    .element_ref(&cursor.list)
    .flex_1();
    subdued(status.stale)
        .child(list)
        .child((!is_desktop()).then(|| detail_modal(rows, details, status.controls.selecting)))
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
    more_disabled: impl Fn() -> bool + 'static,
    cursor: Cursor,
    act: impl Fn(Action) + Copy + 'static,
) -> View {
    let failed = move || matches!(note.get(), Note::Failed(_));
    let more_disabled = Rc::new(more_disabled);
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
                Note::Quiet => String::new(),
                Note::Scope => nsh_core::t!("attachments.scope"),
                Note::Scanning => nsh_core::t!("attachments.scanning"),
                Note::Incomplete(count) => nsh_core::t!("attachments.incomplete", count = count),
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
        .child(when(
            move || more.get(),
            move || {
                let disabled = Rc::clone(&more_disabled);
                sized_button(Variant::Ghost, ButtonSize::Sm, tr("mail.load_more"))
                    .test_id("attachment-load-more")
                    .disabled(move || disabled())
                    .on_press(move || act(Action::LoadMore))
            },
        ))
}
