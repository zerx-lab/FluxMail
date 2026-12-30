//! Virtualized attachment rows and their stable identities.

mod details;

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use fluxmail_proto::{Attachment, AttachmentKind, MessageId, PartId, attachment_kind};
use nsh_base::{ButtonElement, ContextMenuEvents, theme};
use nsh_core::prelude::*;
use nsh_core::{AccessibilityValue, EllipsizeMode};

use super::{
    ACTIONS, Action, COMMAND, Cursor, DATE, GUIDE, Line, Place, Row, Rows, SIZE, Status,
    count_label, muted, row_height, selection, subdued,
};
use crate::attachment_security::inspect_attachment_metadata;
use crate::i18n::tr;
use crate::mail_security::{format_file_size, is_dangerous_attachment, sanitize_filename};
use crate::ui::button::sized_icon_button;
use crate::ui::tokens::{DISABLED_OPACITY, RING_WIDTH, control_height};
use crate::ui::tooltip::tip;
use crate::ui::{
    BandRows, ButtonSize, GUTTER, Icon, IconSize, PointerSelection, Variant, context_menu,
    disclosure_chevron, icon, list_date, menu_item, settle, sized_button,
};
use details::{availability, detail_modal};

/// How the way from a letter to the file pointed at crosses a row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Way {
    #[default]
    Elsewhere,
    /// It goes on to a row further down.
    Through,
    /// It ends here.
    Here,
}

/// What changes about a row without making it another one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Marks {
    first: bool,
    /// The last row of its letter.
    last: bool,
    selected: bool,
    partial: bool,
    open: bool,
    way: Way,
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

pub(super) fn file_icon(file: &Attachment, dangerous: bool) -> Svg {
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
                Icon::Table => crate::ui::button::success_color(),
                Icon::FileArchive => theme().color("folder-orange").unwrap_or(theme().primary),
                Icon::File => theme().muted_foreground,
                _ => theme().primary,
            }
        }
    })
}

/// The group a row's main control is, for the wash its press shows.
const PRESS: &str = "attachment-row";

/// The group a whole row is, for what it draws only while it is pointed at.
const LINE: &str = "attachment-line";

/// Where a press folds a letter in a file list: the room before its
/// chevron, the chevron and the gap after it.
const FOLD: Points = px(30.0);

/// A row's main control. Its press washes the whole row, `before` and
/// `after` being what the row has on either side of it. It is a view rather
/// than a `Button`, whose press says nothing of clicks or modifier keys.
pub(super) fn row_button(before: Points, after: Points) -> View {
    view()
        .role(AccessibilityRole::Button)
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

/// What a press on a row does in a file list: a click selects, with Command
/// or Control it toggles and with Shift it extends from the anchor (or from
/// `held`); a double click, Return or a screen reader opens.
fn pick(press: &PressEvent, place: Place, held: Option<Place>) -> Action {
    let keys = press.modifiers;
    if keys.shift {
        Action::Extend {
            from: held,
            to: place,
            additive: keys.ctrl || keys.cmd,
        }
    } else if keys.ctrl || keys.cmd {
        match place {
            Place::File(id, part) => Action::Select(id, Some(part)),
            Place::Group(id) => Action::Select(id, None),
            Place::More(id) => Action::ToggleMore(id),
        }
    } else if press.clicks == 0 || press.clicks == 2 {
        match place {
            Place::File(id, part) => Action::Preview(id, part),
            Place::Group(id) => Action::ToggleGroup(id),
            Place::More(id) => Action::ToggleMore(id),
        }
    } else {
        Action::SelectOnly(place)
    }
}

/// Drawn only while the row is hovered or holds the focus, or `shown` holds.
/// It keeps its place, its press and its focus while it is not.
fn quiet<E: Styled>(element: E, shown: impl Fn() -> bool + 'static) -> E {
    settle(element, reduce_motion())
        .opacity(move || if shown() { 1.0_f32 } else { 0.0 })
        .group_hover_named(LINE, |s| s.opacity(1.0))
        .group_focus_within_named(LINE, |s| s.opacity(1.0))
}

/// The commands of a row's menu. `file` is the row's own, if it is one;
/// the others are about the whole selection.
fn menu_items(
    file: Option<(MessageId, PartId)>,
    status: Status,
    act: impl Fn(Action) + Copy + 'static,
) -> View {
    let Status {
        controls,
        selected,
        unready,
        busy,
        holding,
        letter,
        ..
    } = status;
    let retained = controls.retained;
    let unavailable = move || selected.get() == 0 || busy.get();
    view()
        .child(file.map(|(id, part)| {
            when(
                move || selected.get() == 1,
                move || {
                    let part = part.clone();
                    menu_item(Some(Icon::Eye), tr("attachments.preview"), move || {
                        act(Action::Preview(id, part.clone()));
                    })
                },
            )
        }))
        .child(
            menu_item(
                Some(Icon::Download),
                tr("attachments.save_selected"),
                move || act(Action::SaveSelected),
            )
            .disabled(move || unready.get() || holding.get()),
        )
        .child(when(
            move || letter.get().is_some(),
            move || {
                menu_item(
                    Some(Icon::MailOpen),
                    tr("attachments.original"),
                    move || {
                        if let Some(id) = letter.get_untracked() {
                            act(Action::Original(id));
                        }
                    },
                )
            },
        ))
        .child(
            menu_item(
                Some(Icon::Pencil),
                tr("attachment_list.compose"),
                move || act(Action::SendSelected),
            )
            .disabled(unavailable),
        )
        .child(
            menu_item(
                Some(Icon::Pin),
                move || {
                    tr(if retained.get() {
                        "attachment_list.release"
                    } else {
                        "attachment_list.retain"
                    })()
                },
                move || {
                    act(if retained.get_untracked() {
                        Action::ReleaseSelected
                    } else {
                        Action::RetainSelected
                    });
                },
            )
            .disabled(unavailable),
        )
}

/// `line` with what the right button offers on it. On a row outside the
/// selection it selects that row first.
fn with_menu(
    line: View,
    place: Place,
    marks: Memo<Marks>,
    status: Status,
    cursor: Cursor,
    act: impl Fn(Action) + Copy + 'static,
) -> View {
    let follow = cursor.follow_menu(place.clone());
    let file = match &place {
        Place::File(id, part) => Some((*id, part.clone())),
        _ => None,
    };
    view().child(
        context_menu(view().child(line))
            .on_open_change(move |event: &ContextMenuEvents| {
                let ContextMenuEvents::OpenChange(open, reason) = event else {
                    return;
                };
                if *open && !marks.get_untracked().selected {
                    act(Action::SelectOnly(place.clone()));
                }
                follow(*open, *reason);
            })
            .child(dynamic(move || menu_items(file.clone(), status, act))),
    )
}

/// Where the trunk runs in the column of the branch: under the middle of the
/// chevron of the letter, which starts at that column's edge.
const TRUNK: Points = px(14.0);
const LIMB: Points = px(1.5);
const BEND: Points = px(8.0);

fn limb_color() -> AdaptiveColor {
    theme().color("branch").unwrap_or(theme().border)
}

// A border like the bough's, so both round to the same pixels.
fn trunk(color: impl Fn() -> AdaptiveColor + 'static) -> View {
    view()
        .absolute()
        .pointer_events(PointerEvents::None)
        .bottom(px(0.0))
        .w(LIMB)
        .border_l(LIMB)
        .border_color(color)
}

fn bough(color: impl Fn() -> AdaptiveColor + 'static) -> View {
    view()
        .absolute()
        .top(px(0.0))
        .left(TRUNK)
        .right(px(0.0))
        .h(percentage(0.5))
        .border_l(LIMB)
        .border_b(LIMB)
        .rounded_bl(BEND)
        .border_color(color)
}

/// `line` shown while `shown` holds.
fn lit(line: View, shown: impl Fn() -> bool + 'static) -> View {
    settle(line, reduce_motion()).opacity(move || if shown() { 1.0_f32 } else { 0.0 })
}

/// The column that ties a row to the letter over it: a rounded bough to this
/// row, and the trunk going on to the next. The way to the row pointed at
/// is drawn over them in the primary color.
fn branch(marks: Memo<Marks>) -> View {
    let way = move |here| move || marks.with(|m| m.way == here);
    view()
        .w(GUIDE)
        .flex_shrink_0()
        .pointer_events(PointerEvents::None)
        .child(bough(limb_color))
        .child(
            trunk(limb_color)
                .top(px(0.0))
                .left(TRUNK)
                .style_when(move || marks.with(|m| m.last), |s| s.hidden()),
        )
        .child(lit(
            trunk(move || theme().primary).top(px(0.0)).left(TRUNK),
            way(Way::Through),
        ))
        .child(lit(bough(move || theme().primary), way(Way::Here)))
}

/// The trunk's start in the row of the letter itself, from under its
/// chevron, `lead` being what the row has before the chevron's column.
fn stem(marks: Memo<Marks>, lead: Points) -> [View; 2] {
    let below = move |line: View| line.top(percentage(0.5)).mt(px(11.0)).left(lead + TRUNK);
    [
        lit(below(trunk(limb_color)), move || marks.with(|m| m.open)),
        lit(below(trunk(move || theme().primary)), move || {
            marks.with(|m| m.open && m.way == Way::Through)
        }),
    ]
}

/// The ground of a whole row. Hovering deepens the ground a row has, so a
/// selected one stays blue.
fn ground(line: View, selected: impl Fn() -> bool + Copy + 'static) -> View {
    line.style_when(selected, |s| s.bg(move || theme().primary.opacity(0.12)))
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

/// `lead` is what the rows of files have before their branch.
fn more(
    row: &Row,
    count: usize,
    related: bool,
    lead: Points,
    marks: Memo<Marks>,
    cursor: Cursor,
    act: impl Fn(Action) + 'static,
) -> View {
    let id = row.id;
    // One file alone has no header to be grouped under.
    let grouped = row.count > 1;
    let (line, main) = (element_ref(), element_ref());
    cursor.track(line, main, row.place());
    let label = move || match (related, count) {
        (false, 1) => nsh_core::t!("attachments.more_one"),
        (true, 1) => nsh_core::t!("attachments.related_one"),
        (false, _) => nsh_core::t!("attachments.more", count = count),
        (true, _) => nsh_core::t!("attachments.related", count = count),
    };
    // The arrow stands under the file icons and the label under the names.
    let before = GUTTER + lead + if grouped { GUIDE } else { px(0.0) };
    let ground = ground(settle(view(), reduce_motion()), move || {
        marks.with(|m| m.selected)
    });
    cursor
        .follow(ground, row.place())
        .element_ref(&line)
        .flex_row()
        .items_stretch()
        .ps(GUTTER + lead)
        .pe(GUTTER)
        .min_h(row_height())
        .child(grouped.then(|| branch(marks)))
        .child(
            row_button(before, GUTTER)
                .gap_2()
                .ps_2()
                .element_ref(&main)
                .test_id("attachment-more")
                .label(move || SharedString::from(label()))
                .accessibility_state(move || AccessibilityState {
                    selected: marks.with(|m| m.selected),
                    expanded: Some(false),
                    ..AccessibilityState::default()
                })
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
    let desktop = is_desktop();
    let choosing = status.controls.selecting.get();
    // The column of the checkboxes, the same for a letter and its files.
    let lead = if desktop {
        COMMAND
    } else if choosing {
        control_height()
    } else {
        px(0.0)
    };
    if let Line::More { count, related } = row.line {
        return more(row, count, related, lead, marks, cursor, act);
    }
    let partial = move || marks.with(|m| m.partial);
    let open = move || marks.with(|m| m.open);
    let (line_ref, main_ref) = (element_ref(), element_ref());
    cursor.track(line_ref, main_ref, row.place());
    let caution = row.file().is_some_and(needs_caution);
    let nested = matches!(row.line, Line::File { nested: true, .. });
    let group = matches!(row.line, Line::Header);
    let count = row.count;
    let filtered = row.filtered;
    let size = format_file_size(row.bytes);
    let location = row.file().map(|file| availability(row, file));
    let picker = status.controls.picker;
    // The center on a desktop takes clicks and keys as a file list does.
    let file_list = desktop && !picker;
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
    let before = GUTTER + lead + if nested { GUIDE } else { px(0.0) };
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
    // `tap` is what a press does outside a file list.
    let (main, mark, tap) = if let Some(file) = row.file() {
        let part = file.part.clone();
        let main = main
            .test_id(if choosing {
                "attachment-choose"
            } else {
                "attachment-preview"
            })
            .label(move || {
                SharedString::from(if choosing {
                    nsh_core::t!("attachments.select_file", name = label.as_ref())
                } else if caution {
                    nsh_core::t!("attachments.preview_caution", name = label.as_ref())
                } else {
                    nsh_core::t!("mail.reader.attachment_preview", name = label.as_ref())
                })
            })
            .accessibility_state(move || AccessibilityState {
                selected: selected(),
                ..AccessibilityState::default()
            });
        let tap = if choosing {
            Action::Select(id, Some(part))
        } else {
            Action::Preview(id, part)
        };
        (main, file_icon(file, caution).into_element(), tap)
    } else {
        let bytes = size.clone();
        let main = main
            // In a file list the chevron over this row has the other id.
            .test_id(if file_list {
                "attachment-group"
            } else {
                "attachment-collapse"
            })
            .label(move || {
                SharedString::from(nsh_core::t!(
                    "attachments.group",
                    subject = label.as_ref(),
                    count = count,
                    size = bytes.as_str()
                ))
            })
            .accessibility_state(move || AccessibilityState {
                selected: selected(),
                expanded: Some(open()),
                ..AccessibilityState::default()
            });
        (
            main,
            disclosure_chevron(open).into_element(),
            Action::ToggleGroup(id),
        )
    };
    let place = row.place();
    let main = main.on_press(move |press: &PressEvent| {
        if !file_list {
            act(tap.clone());
            return;
        }
        let action = pick(press, place.clone(), cursor.held());
        // A click leaves the keyboard on the row, for the arrows to go on
        // from. It goes there first: a preview takes it from the row.
        if press.clicks > 0 {
            main_ref.focus();
        }
        act(action);
    });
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
        let named = view()
            .flex_row()
            .items_center()
            .gap_2()
            .child(title.flex_1().min_w(px(0.0)))
            .child((!nested && !choosing).then(|| muted(move || list_date(date)).tabular_nums()));
        what.child(
            view().flex_1().min_w(px(0.0)).gap_1().child(named).child(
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
    let ground = ground(settle(view(), reduce_motion()), selected);
    let mut line = cursor
        .follow(ground, row.place())
        .element_ref(&line_ref)
        .flex_row()
        .items_stretch()
        .group_named(LINE)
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
        .when(group, |v| v.children(stem(marks, GUTTER + lead)));
    if desktop || choosing {
        let choice = name.clone();
        let part = row.file().map(|f| f.part.clone());
        let place = row.place();
        let checkbox = selection(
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
            move || {
                // A click on macOS leaves the focus on another row; the
                // cursor goes with the range's start. A box the keyboard is
                // on keeps it.
                if file_list && cursor.held().as_ref() != Some(&place) {
                    main_ref.focus();
                }
                act(Action::Select(id, part.clone()));
            },
        );
        line = line.child(if file_list {
            let several = status.selected;
            quiet(checkbox, move || {
                marks.with(|m| m.selected || m.partial) || several.get() > 1
            })
        } else {
            checkbox
        });
    }
    line = line.child(nested.then(|| branch(marks)));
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
        .child(desktop.then(|| {
            view().w(DATE).pe_1().child(
                (!nested).then(|| muted(move || list_date(date)).tabular_nums().text_right()),
            )
        }));
    let line = line.child(main);
    if choosing {
        return line.child(detail_button);
    }
    if !desktop {
        return line.child(
            view()
                .justify_center()
                .child((!nested).then(|| original(row, group, act))),
        );
    }
    // Over the start of a letter's row, which selects: the chevron folds.
    // The keyboard does it with Left and Right.
    let fold = group.then(|| {
        let subject = name.clone();
        view()
            .absolute()
            .top(px(0.0))
            .bottom(px(0.0))
            .left(GUTTER + lead)
            .w(FOLD)
            .role(AccessibilityRole::Button)
            .focusable(false)
            .test_id("attachment-collapse")
            .label(move || {
                SharedString::from(nsh_core::t!("attachments.fold", subject = subject.as_ref()))
            })
            .accessibility_state(move || AccessibilityState {
                expanded: Some(open()),
                ..AccessibilityState::default()
            })
            .on_press(move || act(Action::ToggleGroup(id)))
    });
    let part = row.file().map(|f| f.part.clone());
    let busy = move || match &part {
        Some(part) => status.holding.get() || saving(id, part),
        None => status.busy.get(),
    };
    let actions = view()
        .w(ACTIONS)
        .flex_shrink_0()
        .flex_row()
        .items_center()
        .justify_around()
        .child(original(row, group, act))
        .child(save(row, name, busy, act));
    let line = line.child(quiet(actions, selected)).child(fold);
    with_menu(line, row.place(), marks, status, cursor, act)
}

/// `pointer` selects with a band drawn across the rows. While one is drawn,
/// `preview` says whether the row at an index would be selected, or else
/// partly.
pub(crate) fn results(
    rows: Signal<impl Rows + 'static>,
    status: Status,
    cursor: Cursor,
    pointer: Option<PointerSelection<impl BandRows>>,
    preview: impl Fn(usize) -> Option<(bool, bool)> + Copy + 'static,
    saving: impl Fn(MessageId, &PartId) -> bool + Copy + 'static,
    act: impl Fn(Action) + Copy + 'static,
) -> impl IntoElement {
    let details = signal(None);
    let pointed = computed(move || {
        let place = cursor.pointed()?;
        let index = rows.with(|items| items.position(&place))?;
        Some((place.message(), index))
    });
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
                let preview = preview(index);
                rows.with(|items| {
                    items.get(index).map_or_else(Marks::default, |row| {
                        let (selected, partial) = preview.unwrap_or((row.selected, row.partial));
                        Marks {
                            first: index == 0,
                            last: items.get(index + 1).is_none_or(|next| next.id != row.id),
                            selected,
                            partial,
                            open: !row.collapsed,
                            way: match pointed.get() {
                                Some((id, at)) if id == row.id && index < at => Way::Through,
                                Some((id, at)) if id == row.id && index == at => Way::Here,
                                _ => Way::Elsewhere,
                            },
                        }
                    })
                })
            });
            let row = dynamic(move || {
                content.with(|row| match row {
                    Some(row) => item(row, marks, status, cursor, saving, act, details),
                    None => view(),
                })
            });
            match pointer {
                Some(pointer) => pointer.cell(view().child(row), at).into_element(),
                None => row.into_element(),
            }
        },
    )
    .key_at(move |index| rows.with(|items| items.get(index).map(Row::key)))
    .on_load_more(move || act(Action::LoadMore))
    .keyboard_taps(KeyboardTaps::Handled)
    .estimated_item_size(row_height())
    .element_ref(&cursor.list)
    .flex_1();
    subdued(status.stale)
        .child(match pointer {
            Some(pointer) => pointer.wrap(list).into_element(),
            None => list.into_element(),
        })
        .child((!is_desktop()).then(|| detail_modal(rows, details, status.controls.selecting)))
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use fluxmail_proto::AttachmentLocation;

    use super::*;

    #[test]
    fn keyboard_target_follows_the_part_across_regrouping_but_not_messages() {
        let file = |id: &str| Attachment {
            part: PartId(id.into()),
            name: None,
            mime_type: "text/plain".into(),
            size: 1,
            content_id: None,
            inline: false,
            location: AttachmentLocation::Remote,
        };
        let mut row = Row {
            id: MessageId::new(1),
            line: Line::File {
                files: Rc::from([file("2")]),
                index: 0,
                nested: false,
                retained: false,
            },
            subject: "subject".into(),
            person: "sender".into(),
            sent: false,
            date: 0,
            bytes: 1,
            count: 1,
            filtered: true,
            selected: false,
            partial: false,
            collapsed: false,
        };
        let target = row.place();
        assert_eq!(target, Place::File(row.id, PartId("2".into())));
        row.line = Line::File {
            files: Rc::from([file("1"), file("2")]),
            index: 1,
            nested: true,
            retained: false,
        };
        row.count = 2;
        row.filtered = false;
        assert_eq!(row.place(), target);
        row.id = MessageId::new(2);
        assert_ne!(row.place(), target);
    }
}
