//! Attachment browsing controls. The page supplies a flattened view of the
//! matching messages; scrolling never owns disclosure or selection state.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    rc::Rc,
};

use fluxmail_proto::{Attachment, AttachmentKind, MessageId, PartId, attachment_kind};
pub(crate) use fluxmail_proto::{AttachmentCategory as Kind, AttachmentOrder as Sort};
use nsh_base::{ButtonElement, button, checkbox, input, theme};
use nsh_core::prelude::*;

use super::{
    ButtonSize, GUTTER, HAIRLINE, Icon, IconSize, Variant,
    button::sized_icon_button,
    check_menu_item, disclosure_chevron, icon,
    kbd::kbd,
    list_date, menu_button, sized_button, sized_icon_label_button,
    tokens::{RING_WIDTH, control_height},
    tooltip::tip,
    trailing_menu,
};
use crate::{
    i18n::tr,
    mail_security::{format_file_size, is_dangerous_attachment, sanitize_filename},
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Filters {
    pub query: String,
    pub kind: Kind,
    pub direction: Direction,
    pub period: Period,
    pub sort: Sort,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Line {
    Header,
    File {
        files: Rc<[Attachment]>,
        index: usize,
        nested: bool,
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
    pub selected: bool,
    pub partial: bool,
    pub collapsed: bool,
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
                ),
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

fn selection(
    id: &'static str,
    busy: Memo<bool>,
    name: impl Fn() -> String + 'static,
    selected: impl Fn() -> bool + Copy + 'static,
    partial: impl Fn() -> bool + Copy + 'static,
    toggle: impl Fn() + 'static,
) -> impl IntoElement {
    checkbox()
        .test_id(id)
        .disabled(busy)
        .checked(selected)
        .indeterminate(partial)
        .accessibility_label(move || Some(SharedString::from(name())))
        .on_change(move |_: &bool| toggle())
        .w(COMMAND)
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
    sized_button(Variant::Ghost, ButtonSize::Sm, tr(key))
        .test_id(if by_size {
            "attachment-sort-size"
        } else {
            "attachment-sort-date"
        })
        .w(width)
        .justify_end()
        .px_1()
        .accessibility_label(move || Some(SharedString::from(name())))
        .tooltip(tip(name, Placement::Bottom))
        .on_press(move || {
            let order = next();
            filters.update(|f| f.sort = order);
        })
        .child(when(
            move || filters.with(|f| f.sort == high || f.sort == low),
            move || {
                dynamic(move || {
                    let glyph = if filters.with(|f| f.sort == high) {
                        Icon::ChevronDown
                    } else {
                        Icon::ChevronUp
                    };
                    icon(glyph, IconSize::Sm).text_color(move || theme().primary)
                })
            },
        ))
}

fn columns(
    selected: Memo<usize>,
    all: Memo<bool>,
    busy: Memo<bool>,
    filters: Signal<Filters>,
    act: impl Fn(Action) + Copy + 'static,
) -> View {
    let label = |key| {
        text(tr(key))
            .text_xs()
            .text_color(move || theme().muted_foreground)
    };
    let head = view()
        .flex_row()
        .flex_shrink_0()
        .items_center()
        .px(GUTTER)
        .bg(move || theme().foreground.opacity(0.035))
        .border_b_1()
        .border_color(move || theme().border);
    if !is_desktop() {
        return head
            .justify_between()
            .child(label("attachments.filename"))
            .child(choices(
                "attachments.sort",
                &[
                    (Sort::Newest, "attachments.newest"),
                    (Sort::Oldest, "attachments.oldest"),
                    (Sort::Largest, "attachments.largest"),
                    (Sort::Smallest, "attachments.smallest"),
                ],
                move || filters.with(|f| f.sort),
                move |v| filters.update(|f| f.sort = v),
            ));
    }
    head.py_1()
        .child(selection(
            "attachment-select-all",
            busy,
            tr("attachments.select_all"),
            move || all.get(),
            move || selected.get() > 0 && !all.get(),
            move || act(Action::SelectAll),
        ))
        .child(when(
            move || selected.get() == 0,
            move || {
                view()
                    .flex_row()
                    .flex_1()
                    .items_center()
                    .child(label("attachments.filename").flex_1().ps_2())
                    .child(label("attachments.person").w(percentage(0.19)))
                    .child(label("attachments.subject").w(percentage(0.34)))
            },
        ))
        .child(when(
            move || selected.get() > 0,
            move || {
                view()
                    .flex_1()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .ps_2()
                    .child(
                        text(move || nsh_core::t!("attachments.selected", count = selected.get()))
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(move || theme().primary),
                    )
                    .child(
                        sized_icon_label_button(
                            Variant::Primary,
                            ButtonSize::Sm,
                            Icon::Download,
                            tr("attachments.save_selected"),
                        )
                        .test_id("attachment-save-selected")
                        .disabled(busy)
                        .on_press(move || act(Action::SaveSelected)),
                    )
                    .child(
                        sized_button(
                            Variant::Ghost,
                            ButtonSize::Sm,
                            tr("attachments.clear_selection"),
                        )
                        .test_id("attachment-clear-selection")
                        .on_press(move || act(Action::ClearSelection)),
                    )
            },
        ))
        .child(sort_column(filters, true))
        .child(sort_column(filters, false))
        .child(view().w(COMMAND))
}

impl Row {
    fn file(&self) -> Option<&Attachment> {
        match &self.line {
            Line::File { files, index, .. } => files.get(*index),
            _ => None,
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

fn file_icon(file: &Attachment) -> Svg {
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
    let dangerous = is_dangerous_attachment(file);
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

fn row_button() -> ButtonElement {
    button()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap_2()
        .ps_2()
        .min_h(control_height())
        .rounded(move || theme().radius)
        .hover(|s| s.bg(move || theme().foreground.opacity(0.045)))
        .active(|s| s.bg(move || theme().primary.opacity(0.12)))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
}

fn more(id: MessageId, count: usize, related: bool, act: impl Fn(Action) + 'static) -> View {
    let label = move || match (related, count) {
        (false, 1) => nsh_core::t!("attachments.more_one"),
        (true, 1) => nsh_core::t!("attachments.related_one"),
        (false, _) => nsh_core::t!("attachments.more", count = count),
        (true, _) => nsh_core::t!("attachments.related", count = count),
    };
    view()
        .flex_row()
        .ps(if is_desktop() { px(80.0) } else { GUTTER })
        .pe_4()
        .min_h(if is_desktop() {
            px(34.0)
        } else {
            control_height()
        })
        .child(
            row_button()
                .test_id("attachment-more")
                .accessibility_label(move || Some(SharedString::from(label())))
                .expanded(|| Some(false))
                .on_press(move || act(Action::ToggleMore(id)))
                .child(icon(Icon::ChevronRight, IconSize::Sm).text_color(move || theme().primary))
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
    let control = if group && is_desktop() {
        sized_button(Variant::Ghost, ButtonSize::Sm, tr("attachments.original"))
            .accessibility_label(move || Some(SharedString::from(name())))
    } else {
        sized_icon_button(ButtonSize::Sm, Icon::MailOpen, name).when(is_desktop(), |b| {
            b.tooltip(tip(tr("attachments.original"), Placement::Top))
        })
    };
    control
        .test_id(if group {
            "attachment-original"
        } else {
            "attachment-original-file"
        })
        .on_press(move || act(Action::Original(id)))
}

fn save(
    row: &Row,
    name: SharedString,
    busy: Memo<bool>,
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
    let control = if group {
        sized_button(
            Variant::Ghost,
            ButtonSize::Sm,
            tr("mail.reader.attachment_save_all"),
        )
        .test_id("attachment-save-group")
        .accessibility_label(move || Some(SharedString::from(label())))
    } else {
        sized_icon_button(ButtonSize::Sm, Icon::Download, label.clone())
            .test_id("attachment-save-file")
            .tooltip(tip(label, Placement::Top))
    };
    control
        .disabled(busy)
        .on_press(move || act(Action::Save(id, part.clone())))
}

fn item(
    row: &Row,
    selected: impl Fn() -> bool + Copy + 'static,
    partial: impl Fn() -> bool + Copy + 'static,
    open: impl Fn() -> bool + Copy + 'static,
    busy: Memo<bool>,
    act: impl Fn(Action) + Copy + 'static,
) -> View {
    let id = row.id;
    if let Line::More { count, related } = row.line {
        return more(id, count, related, act);
    }
    let desktop = is_desktop();
    let nested = matches!(row.line, Line::File { nested: true, .. });
    let group = matches!(row.line, Line::Header);
    let count = row.count;
    let size = format_file_size(row.bytes);
    let name = match row.file() {
        Some(file) => SharedString::from(
            sanitize_filename(
                file.name.as_deref(),
                &nsh_core::t!("mail.reader.attachment_unnamed"),
            )
            .name,
        ),
        None => row.subject.clone(),
    };
    let title = text(name.clone())
        .min_w(px(0.0))
        .truncate()
        .text_sm()
        .font_weight(if group {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .text_color(move || theme().foreground);
    let label = name.clone();
    let main = if let Some(file) = row.file() {
        let part = file.part.clone();
        row_button()
            .test_id("attachment-preview")
            .accessibility_label(move || {
                Some(SharedString::from(nsh_core::t!(
                    "mail.reader.attachment_preview",
                    name = label.as_ref()
                )))
            })
            .on_press(move || act(Action::Preview(id, part.clone())))
            .child(file_icon(file))
    } else {
        let bytes = size.clone();
        row_button()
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
            .on_press(move || act(Action::ToggleGroup(id)))
            .child(disclosure_chevron(open))
    };
    let main = if desktop {
        main.pe_2()
            .child(title.flex_1())
            .child(group.then(|| muted(move || count_label(count)).flex_shrink_0()))
    } else {
        let detail = if group {
            nsh_core::t!(
                "mail.reader.attachments_many",
                count = count,
                size = size.as_str()
            )
        } else {
            size.clone()
        };
        main.child(
            view().flex_1().min_w(px(0.0)).gap_1().child(title).child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child((!nested).then(|| muted(row.person()).flex_1()))
                    .child(muted(detail).tabular_nums()),
            ),
        )
    };
    let mut line = view()
        .flex_row()
        .items_stretch()
        .px(GUTTER)
        .min_h(if desktop { px(50.0) } else { px(64.0) })
        .border_t_1()
        .border_color(move || theme().border)
        .when(group || nested, |v| {
            v.bg(move || theme().foreground.opacity(0.022))
        })
        .style_when(selected, |s| s.bg(move || theme().primary.opacity(0.085)))
        .when(nested, |v| {
            v.child(
                view()
                    .w(if desktop { px(44.0) } else { px(12.0) })
                    .items_center()
                    .child(view().w(HAIRLINE).flex_1().bg(move || theme().border)),
            )
        });
    if desktop {
        let choice = name.clone();
        let part = row.file().map(|f| f.part.clone());
        line = line.child(selection(
            if group {
                "attachment-select-group"
            } else {
                "attachment-select-file"
            },
            busy,
            move || {
                if group {
                    nsh_core::t!("attachments.select_group", subject = choice.as_ref())
                } else {
                    nsh_core::t!("attachments.select_file", name = choice.as_ref())
                }
            },
            selected,
            partial,
            move || act(Action::Select(id, part.clone())),
        ));
    }
    let date = row.date;
    let context = view()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .items_stretch()
        .child(main)
        .child((desktop && !nested).then(|| {
            view()
                .w(percentage(0.19))
                .justify_center()
                .pe_2()
                .child(muted(row.person()))
        }))
        .child((desktop && !nested).then(|| {
            view()
                .w(percentage(0.34))
                .flex_row()
                .items_center()
                .child((!group).then(|| muted(row.subject.clone()).flex_1()))
                .child(original(row, group, act))
                .child(group.then(|| save(row, name.clone(), busy, act)))
        }));
    line.child(context)
        .child(desktop.then(|| {
            view()
                .w(SIZE)
                .justify_center()
                .pe_1()
                .child(muted(size).tabular_nums().text_right())
        }))
        .child((desktop || !nested).then(|| {
            view()
                .when(desktop, |v| v.w(DATE).pe_1())
                .justify_center()
                .child(
                    (!nested).then(|| muted(move || list_date(date)).tabular_nums().text_right()),
                )
        }))
        .child((!desktop && !nested).then(|| original(row, group, act)))
        .child(desktop.then(|| {
            view()
                .w(COMMAND)
                .items_center()
                .justify_center()
                .child((!group).then(|| save(row, name, busy, act)))
        }))
}

/// Virtual indices into cached runs of rows; disclosure need not flatten the list.
pub(crate) trait Rows {
    fn len(&self) -> usize;
    fn get(&self, index: usize) -> Option<&Row>;
}

pub(crate) fn results(
    rows: Signal<impl Rows + 'static>,
    selected: Memo<usize>,
    all: Memo<bool>,
    busy: Memo<bool>,
    filters: Signal<Filters>,
    act: impl Fn(Action) + Copy + 'static,
) -> impl IntoElement {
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
            let checked =
                move || rows.with(|items| items.get(at.index()).is_some_and(|r| r.selected));
            let mixed = move || rows.with(|items| items.get(at.index()).is_some_and(|r| r.partial));
            let open =
                move || rows.with(|items| items.get(at.index()).is_some_and(|r| !r.collapsed));
            dynamic(move || {
                content.with(|row| match row {
                    Some(row) => item(row, checked, mixed, open, busy, act),
                    None => view(),
                })
            })
        },
    )
    .key_at(move |index| rows.with(|items| items.get(index).map(Row::key)))
    .on_load_more(move || act(Action::LoadMore))
    .keyboard_taps(KeyboardTaps::Handled)
    .estimated_item_size(if is_desktop() { px(50.0) } else { px(64.0) })
    .flex_1();
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(columns(selected, all, busy, filters, act))
        .child(list)
}
