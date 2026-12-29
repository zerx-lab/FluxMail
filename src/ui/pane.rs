//! A column of the mail or the settings: one page of the column's
//! navigation stack off the desktops, with its surface and its header.
//!
//! On the desktops the window's title bar belongs to the workbench, so a
//! column's header is a plain band under it: a content column shows its
//! title there; a sidebar uses its section headings instead. iOS and
//! Android show the system's header instead, titled the same.

use std::{rc::Rc, sync::Arc};

use nsh_base::{ButtonElement, button, nav_page, nav_stack, theme};
use nsh_core::{
    AccessibilityValue, EllipsizeMode,
    element::{NavPage, StyleRefinement, os},
    platform::Os,
    prelude::*,
};

use super::{
    appearance::{content_surface, on_shell, sidebar_surface},
    button::{ButtonSize, icon_button},
    columns::{clear_column_sides, desktop_shell},
    glass,
    glide::Glide,
    icon::{Icon, IconSize, icon},
    layout::clear_sides,
    menu::{context_menu, menu_trigger, trailing_menu},
    motion::settle,
    phone::{bar_button, bar_title, foot_room, in_phone_shell, native_bars, place_title, top_bar},
    tokens::{
        GUTTER, HAIRLINE, PANE_HEADER_HEIGHT, RING_WIDTH, SHELL_INSET, sidebar_row_height,
        surface_radius,
    },
    tooltip::tip,
};
use crate::store::ColumnLayout;
/// What a column holds, which decides its surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PaneSurface {
    /// Places to go, on a neutral wash over the window's glass.
    Sidebar,
    /// The message list: the desktop dock's paper, a large title without a
    /// divider under it.
    Mailbox,
    /// The stable paper surface for a message, independent of the desktop behind it.
    Reader,
}

/// The way back to the column before: its button's name (a key), and what
/// a press does.
type Back = (&'static str, Rc<dyn Fn()>);

/// A column being described; [`Pane::content`] makes it.
pub(crate) struct Pane<T> {
    surface: PaneSurface,
    title: T,
    subtitle: Option<Rc<dyn Fn() -> String>>,
    badge: Option<AnyElement>,
    actions: Option<AnyElement>,
    back: Option<Back>,
    footer: Option<AnyElement>,
    titled: bool,
    over: Option<AnyElement>,
    phone_bar: Option<AnyElement>,
}

/// A column titled `title` (a translated text, tracked).
pub(crate) fn pane<T: Fn() -> String + Copy + 'static>(surface: PaneSurface, title: T) -> Pane<T> {
    Pane {
        surface,
        title,
        subtitle: None,
        badge: None,
        actions: None,
        back: None,
        footer: None,
        titled: true,
        over: None,
        phone_bar: None,
    }
}

/// Whether one column shows at a time and the app shows the way back: a
/// compact window off the desktops (whose columns all stay, however
/// narrow the window) and outside iOS, whose split view goes back itself.
fn shows_back() -> bool {
    super::is_compact() && os() != Os::Ios
}

impl<T: Fn() -> String + Copy + 'static> Pane<T> {
    /// A badge beside the title (a count of what the column lists).
    pub(crate) fn badge(mut self, badge: impl IntoElement) -> Self {
        self.badge = Some(badge.into_element());
        self
    }

    /// A line under the title (what the column covers).
    pub(crate) fn subtitle(mut self, subtitle: impl Fn() -> String + 'static) -> Self {
        self.subtitle = Some(Rc::new(subtitle));
        self
    }

    /// Commands at the header's end, on the title's line.
    pub(crate) fn actions(mut self, actions: impl IntoElement) -> Self {
        self.actions = Some(actions.into_element());
        self
    }

    /// The way back to the column before, where one column shows at a
    /// time: a back button named by the translation of `name`.
    pub(crate) fn back(mut self, name: &'static str, on_back: impl Fn() + 'static) -> Self {
        self.back = Some((name, Rc::new(on_back)));
        self
    }

    /// What stays at the column's foot under its scrolling content.
    pub(crate) fn footer(mut self, footer: impl IntoElement) -> Self {
        self.footer = Some(footer.into_element());
        self
    }

    /// No header band on the desktops (the system's header still shows
    /// the title): a column whose content says what it is.
    pub(crate) fn untitled(mut self) -> Self {
        self.titled = false;
        self
    }

    /// Pages pushed over the column off the desktops, where the column is
    /// a navigation stack: the sidebar and the welcome hold the settings,
    /// contacts and extension pages here, as does a standalone module with
    /// no app root. The desktops push none.
    pub(crate) fn over(mut self, pages: impl IntoElement) -> Self {
        self.over = Some(pages.into_element());
        self
    }

    /// The bar over the column as a screen of the phone's shell, in place
    /// of the title, the way back and the actions.
    pub(crate) fn phone_bar(mut self, bar: impl IntoElement) -> Self {
        self.phone_bar = Some(bar.into_element());
        self
    }

    /// The column with `content` filling it under the header.
    pub(crate) fn content(self, content: impl IntoElement) -> AnyElement {
        let Self {
            surface,
            title,
            subtitle,
            badge,
            actions,
            back,
            footer,
            titled,
            over,
            phone_bar,
        } = self;
        if in_phone_shell() {
            let bar = phone_bar.or_else(|| {
                titled.then(|| match surface {
                    PaneSurface::Sidebar => place_title(title).into_element(),
                    PaneSurface::Mailbox | PaneSurface::Reader => {
                        let back = back.map(|(name, on_back)| {
                            bar_button(|| (Icon::Back, None), move || nsh_core::t!(name))
                                .on_press(move || on_back())
                        });
                        top_bar(
                            view().child(back),
                            bar_title(title, subtitle),
                            view().child(actions),
                        )
                        .into_element()
                    }
                })
            });
            let column = view().flex_1().min_h(px(0.0)).test_id(surface.test_id());
            let column = match surface {
                // The drawer reaches only the screen's left side.
                PaneSurface::Sidebar => column.pl_safe_area(),
                PaneSurface::Mailbox | PaneSurface::Reader => clear_sides(column),
            };
            return column
                // iOS's drawer is glass, which a fill would hide.
                .when(
                    surface != PaneSurface::Sidebar || !native_bars(),
                    |column| {
                        column.bg(move || match surface {
                            PaneSurface::Sidebar => theme().sidebar,
                            PaneSurface::Mailbox | PaneSurface::Reader => theme().card,
                        })
                    },
                )
                .child(bar)
                .child(view().flex_1().min_h(px(0.0)).child(content))
                .into_element();
        }
        let back_button = |(name, on_back): Back| {
            when(shows_back, move || {
                let on_back = Rc::clone(&on_back);
                icon_button(Icon::Back, name).on_press(move || on_back())
            })
        };
        // Off the desktops the page's own header shows the title and the
        // way back: the column's band keeps only what that header lacks,
        // and is left out with nothing to hold.
        let desktop = is_desktop();
        let header = (titled
            && surface != PaneSurface::Sidebar
            && (desktop || subtitle.is_some() || actions.is_some()))
        .then(|| {
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .min_h(PANE_HEADER_HEIGHT)
                .px(GUTTER)
                .py_2()
                .when(surface == PaneSurface::Reader, |header| {
                    header
                        .border_b(HAIRLINE)
                        .border_color(move || theme().border)
                })
                .child(header_titles(desktop.then_some(title), subtitle, badge))
                .child(actions)
        });
        // The footer sits at the window's bottom edge: keep it above the
        // phone's home indicator or navigation bar so it stays pressable.
        let footer = footer.map(|footer| view().pb_safe_area_plus(px(0.0)).child(footer));
        let body = view()
            .flex_1()
            .min_h(px(0.0))
            .child(view().flex_1().min_h(px(0.0)).child(content))
            .child(footer);
        let column = clear_column_sides(surface, view().flex_1().min_h(px(0.0)));
        let column = paint(surface, column)
            .child(header)
            .child(body)
            .into_element();
        let color = surface_color(surface);
        window_page(column, over, move |page| {
            let page = system_header(page.title(title), color);
            match back {
                // iOS's split view shows the way back itself.
                Some(back) if os() != Os::Ios => page.header_left(back_button(back)),
                _ => page,
            }
        })
    }
}

impl PaneSurface {
    fn test_id(self) -> &'static str {
        match self {
            PaneSurface::Sidebar => "pane-sidebar",
            PaneSurface::Mailbox => "pane-mailbox",
            PaneSurface::Reader => "pane-reader",
        }
    }
}

/// The reader is solid paper everywhere.
fn surface_color(surface: PaneSurface) -> impl Fn() -> AdaptiveColor + Copy + 'static {
    let sidebar = sidebar_surface();
    let content = content_surface();
    move || match surface {
        PaneSurface::Sidebar => sidebar(),
        PaneSurface::Mailbox => content(),
        PaneSurface::Reader => theme().card,
    }
}

/// The two outer panes own the seams of a split view. On the shell the
/// sheet's own edge ends the sidebar, and the desktops' dock draws the line
/// between the list and the reader.
fn paint(surface: PaneSurface, column: View) -> View {
    let column = column.test_id(surface.test_id()).bg(surface_color(surface));
    match surface {
        PaneSurface::Sidebar if !on_shell() => column
            .border_r(HAIRLINE)
            .border_color(move || theme().sidebar_border),
        PaneSurface::Reader if !is_desktop() => column
            .border_l(HAIRLINE)
            .border_color(move || theme().border),
        _ => column,
    }
}

/// What the sheet keeps of the width it is given: the shell past its end
/// and its two edges.
pub(super) const SHEET_MARGIN: Points = px(SHELL_INSET.0 + 2.0 * HAIRLINE.0);

/// The one sheet of paper the workbench's content lies on, over the glass
/// of the shell. Its shadow is on the outer view: the inner one clips the
/// columns to its corners. Outside the workbench it only holds `content`.
pub(crate) fn sheet(content: impl IntoElement) -> View {
    let page = view().flex_1().min_w(px(0.0)).min_h(px(0.0));
    if !on_shell() {
        return page.child(content);
    }
    page.test_id("content-sheet")
        .mr(SHELL_INSET)
        .mb(SHELL_INSET)
        .rounded(surface_radius)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .bg(move || theme().card)
        .shadow_sm()
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .rounded(|| px(surface_radius().0 - HAIRLINE.0))
                .overflow_hidden()
                .child(content),
        )
}

/// The system's header of `page` (iOS and Android) in the app's colors:
/// `surface` (tracked), what the page under it sits on, so the two read as
/// one sheet, with the theme's foreground for its title and buttons.
pub(super) fn system_header(
    page: NavPage,
    surface: impl Fn() -> AdaptiveColor + 'static,
) -> NavPage {
    page.header_style_with(move |style| {
        style
            .bg(surface())
            .text_color(theme().foreground)
            .tint_color(theme().foreground)
    })
}

/// A surface of the main window: `column`, its header included. On the
/// desktops a plain column: NSH puts an opaque backdrop in the window's
/// color under every navigation page there (macOS and Windows), which
/// would hide the window's glass. Elsewhere one page of a navigation
/// stack, `page` giving the system's header its options, with `over`
/// pushed above it.
pub(super) fn window_page(
    column: impl IntoElement,
    over: Option<AnyElement>,
    page: impl FnOnce(NavPage) -> NavPage,
) -> AnyElement {
    if is_desktop() {
        return view().flex_1().min_h(px(0.0)).child(column).into_element();
    }
    nav_stack()
        .flex_1()
        .child(page(nav_page().child(column)))
        .child(over)
        .into_element()
}

/// The title (where the band shows one) and subtitle of a content
/// column's header band.
fn header_titles<T: Fn() -> String + Copy + 'static>(
    title: Option<T>,
    subtitle: Option<Rc<dyn Fn() -> String>>,
    badge: Option<AnyElement>,
) -> impl IntoElement {
    let desktop = title.is_some();
    view()
        .flex_1()
        .min_w(px(0.0))
        .gap_0p5()
        .child(title.map(|title| {
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    text(title)
                        .min_w(px(0.0))
                        .flex_shrink(1.0)
                        .truncate()
                        .role(AccessibilityRole::Header)
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground),
                )
                .child(badge)
        }))
        .child(subtitle.map(|subtitle| {
            let line = text(move || subtitle())
                .truncate()
                .text_color(move || theme().muted_foreground);
            if desktop {
                line.text_xs()
            } else {
                line.text_sm()
            }
        }))
}

/// Search and optional filters stay above scrolling rows, on the pane's surface.
pub(crate) fn list_tools() -> View {
    let tools = view().px(GUTTER).gap_2().pb_2();
    if in_phone_shell() {
        return tools.gap_2p5();
    }
    tools
        .border_b(HAIRLINE)
        .border_color(move || theme().border)
}

/// The centered command after a list's last row, scrolling with the rows: it
/// shows once the end is reached.
pub(crate) fn list_end(command: impl IntoElement) -> View {
    view().items_center().py_1p5().child(command)
}

/// A band at a column's foot, a hairline over it, holding centered commands
/// that stay in view (turning the pages of a list).
pub(crate) fn foot_bar(command: impl IntoElement) -> View {
    let room = foot_room();
    view()
        .items_center()
        .pt_1p5()
        .pb(move || room() + px(6.0))
        .border_t(HAIRLINE)
        .border_color(move || theme().border)
        .child(command)
}

/// The title of a group of a sidebar's places (`title`, tracked): small and
/// quiet, on the places' leading edge, a header for screen readers. An
/// `action` (a small button or menu that acts on the group) sits at its end.
pub(crate) fn sidebar_heading(
    title: impl Fn() -> String + 'static,
    action: Option<AnyElement>,
) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap_1()
        .ps_2()
        .pe_1()
        .pt_4()
        .pb_1p5()
        .child(heading_text(title).flex_1().role(AccessibilityRole::Header))
        .child(action)
}

fn heading_text(title: impl Fn() -> String + 'static) -> Text {
    text(title)
        .min_w(px(0.0))
        .truncate()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(move || theme().muted_foreground)
}

/// A group of a sidebar's places the person can fold away: a
/// [`sidebar_heading`] that is a button, a chevron after its title, over
/// `rows`, which exist while `open` holds. Screen readers hear `name`.
pub(crate) fn sidebar_group<E: IntoElement + 'static>(
    title: impl Fn() -> String + 'static,
    name: impl Fn() -> String + 'static,
    action: Option<AnyElement>,
    open: impl Fn() -> bool + Copy + 'static,
    on_toggle: impl Fn() + 'static,
    rows: impl Fn() -> E + 'static,
) -> View {
    let heading = settle(button(), reduce_motion())
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .justify_start()
        .gap_1()
        .min_h(ButtonSize::Sm.height())
        .px_2()
        .rounded(move || theme().radius)
        .hover(|s| s.bg(move || theme().sidebar_accent.opacity(0.6)))
        .active(|s| s.bg(move || theme().foreground.opacity(0.12)))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .accessibility_label(move || Some(SharedString::from(name())))
        .expanded(move || Some(open()))
        .on_press(on_toggle)
        .child(heading_text(title).flex_shrink(1.0))
        .child(disclosure_chevron(open));
    view()
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_1()
                // A finger's target is taller, and brings its own space.
                .when(is_desktop(), |line| line.pt_2p5())
                .child(heading)
                .child(action),
        )
        .child(when(open, rows))
}

/// The room beside a sidebar's rows, and how far a nested group is indented.
const SIDEBAR_GUTTER: Points = px(8.0);
const SIDEBAR_NESTING: Points = px(12.0);

/// The one selection fill of the sidebar the rows are made in; its places
/// are the rows' indents.
#[derive(Clone, Copy)]
struct SidebarSelection(Glide<Points>);

/// How far the rows made here are indented.
#[derive(Clone, Copy)]
struct SidebarIndent(Points);

/// The column of a sidebar's places, inside its scroll view. One selection
/// fill lies behind all rows that `rows` puts in the column, tabs and
/// buttons of every group alike, and slides to the place that shows.
pub(crate) fn sidebar_places(rows: impl Fn(View) -> View + 'static) -> impl IntoElement {
    places(glass::selection(), rows)
}

/// [`sidebar_places`] for a list on the content's paper, whose fill is the
/// selection of the other lists there.
pub(crate) fn paper_places(rows: impl Fn(View) -> View + 'static) -> impl IntoElement {
    places(
        |style| style.bg(move || theme().primary.opacity(0.10)),
        rows,
    )
}

fn places(
    look: impl Fn(StyleRefinement) -> StyleRefinement + Copy + 'static,
    rows: impl Fn(View) -> View + 'static,
) -> impl IntoElement {
    // Its own owner: rows beside the column (in a dialog) are not its places.
    when(
        || true,
        move || {
            let glide = Glide::new();
            provide_context(SidebarSelection(glide));
            let fill = glide
                .mark()
                .test_id("sidebar-selection")
                .left(move || px(SIDEBAR_GUTTER.0 + glide.place().unwrap_or_default().0))
                .right(SIDEBAR_GUTTER)
                .rounded(move || theme().radius)
                .style_when(move || glide.place().is_some(), look);
            rows(view().px(SIDEBAR_GUTTER).child(fill))
        },
    )
}

/// A group of rows indented under the one that opens it. Make its rows
/// after it, under the same owner.
pub(crate) fn sidebar_nested() -> View {
    let around = use_context::<SidebarIndent>().map_or(0.0, |SidebarIndent(indent)| indent.0);
    provide_context(SidebarIndent(px(around + SIDEBAR_NESTING.0)));
    view().ps(SIDEBAR_NESTING)
}

/// Whether the rows made here share one selection fill ([`sidebar_places`]).
pub(super) fn shares_selection() -> bool {
    use_context::<SidebarSelection>().is_some()
}

/// The handle a row carries for the shared fill to come to it while
/// `selected` holds. `None` outside [`sidebar_places`], where a row paints
/// its own.
pub(super) fn selection_stop(selected: impl Fn() -> bool + 'static) -> Option<ElementRef> {
    let SidebarSelection(glide) = use_context()?;
    let indent =
        use_context::<SidebarIndent>().map_or(Points::ZERO, |SidebarIndent(indent)| indent);
    let element = element_ref();
    glide.track(element, indent, selected);
    Some(element)
}

/// Native tabs and standalone folder buttons use the same icon and text columns.
pub(super) fn sidebar_layout<S: Styled>(row: S) -> S {
    row.flex_row()
        .items_center()
        .justify_start()
        .gap_2p5()
        .min_h(sidebar_row_height())
        .px_2()
        .rounded(move || theme().radius)
}

/// A place of a sidebar outside its tab list (an account's folder, adding
/// an account): the tab list's rows' height, padding, glyph slot and
/// corners, on the sidebar's selection while `selected` holds.
pub(crate) fn sidebar_row(
    glyph: Icon,
    label: impl IntoReactive<SharedString>,
    selected: impl Fn() -> bool + Copy + 'static,
) -> ButtonElement {
    sidebar_row_with_leading(
        icon(glyph, IconSize::Md).text_color(move || {
            if selected() {
                theme().sidebar_primary
            } else {
                theme().muted_foreground
            }
        }),
        label,
        selected,
    )
}

/// A sidebar row with a custom leading element (such as an email provider badge).
pub(crate) fn sidebar_row_with_leading(
    leading: impl IntoElement,
    label: impl IntoReactive<SharedString>,
    selected: impl Fn() -> bool + Copy + 'static,
) -> ButtonElement {
    labeled_row(leading, text(label).truncate(), selected)
}

/// A sidebar row named by a folder's `path` (tracked). A path too long for
/// the row loses its middle, as its end tells sibling folders apart; the
/// tooltip has it whole.
pub(crate) fn sidebar_path_row(
    leading: impl IntoElement,
    path: impl Fn() -> String + Copy + 'static,
    selected: impl Fn() -> bool + Copy + 'static,
) -> ButtonElement {
    let label = text(path).truncate().text_overflow(EllipsizeMode::Middle);
    labeled_row(leading, label, selected).tooltip(tip(path, Placement::Right))
}

fn labeled_row(
    leading: impl IntoElement,
    label: Text,
    selected: impl Fn() -> bool + Copy + 'static,
) -> ButtonElement {
    let reduced = reduce_motion();
    let hovered = glass::selection_hovered();
    let stop = selection_stop(selected);
    let shared = stop.is_some();
    let row = sidebar_layout(button()).selected(selected);
    let row = match stop {
        Some(element) => row.element_ref(&element),
        None => row.style_when(selected, glass::selection()),
    };
    let row = row
        .hover(move |s| {
            s.bg(move || {
                if selected() {
                    // The shared fill is behind the row: a wash dims it.
                    if shared {
                        AdaptiveColor::TRANSPARENT
                    } else {
                        hovered()
                    }
                } else {
                    theme().sidebar_accent.opacity(0.6)
                }
            })
        })
        .active(|s| s.bg(move || theme().foreground.opacity(0.12)))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring));
    settle(row, reduced)
        .child(leading)
        .child(label.flex_1().text_sm().text_color(move || {
            if selected() {
                theme().sidebar_accent_foreground
            } else {
                theme().sidebar_foreground
            }
        }))
}

/// The free width at a row's end that [`sidebar_row_with_menu`] needs where
/// the row shows nothing there itself.
pub(crate) fn row_menu_space() -> Option<View> {
    is_desktop().then(|| view().w(ButtonSize::Xs.height()))
}

/// A sidebar row whose `actions` open from a button at its end, named
/// `name`, and from its context menu. On the desktops the button shows while
/// the row is hovered or the button has the focus, over the row's last
/// [`ButtonSize::Xs`] of width, which the row keeps free or fades.
pub(crate) fn sidebar_row_with_menu<A: IntoIterator<Item = AnyElement>>(
    row: ButtonElement,
    name: impl Fn() -> String + 'static,
    actions: impl Fn() -> A,
) -> AnyElement {
    let menu = trailing_menu(menu_trigger(ButtonSize::Xs, Icon::More, name)).children(actions());
    if !is_desktop() {
        return view()
            .flex_row()
            .items_center()
            .child(context_menu(row).flex_1().children(actions()))
            .child(menu)
            .into_element();
    }
    let slot = settle(
        view()
            .absolute()
            .top(px(0.0))
            .bottom(px(0.0))
            .right(px(4.0))
            .justify_center()
            .opacity(0.0)
            .group_hover(|s| s.opacity(1.0))
            .group_focus_within(|s| s.opacity(1.0))
            .focus_within(|s| s.opacity(1.0)),
        reduce_motion(),
    )
    .child(menu);
    view()
        .relative()
        .group()
        .child(context_menu(row).children(actions()))
        .child(slot)
        .into_element()
}

/// The unread count at a sidebar row's end while there are any, in
/// tabular figures so neighbouring counts align. Hidden from screen
/// readers, which hear [`unread_value`] on the row instead.
pub(crate) fn count_badge(count: Rc<dyn Fn() -> u32>) -> impl IntoElement {
    let shown = Rc::clone(&count);
    when(
        move || shown() > 0,
        move || {
            let count = Rc::clone(&count);
            view()
                .flex_shrink(0.0)
                .min_w(px(18.0))
                .min_h(px(18.0))
                .px_1p5()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(move || theme().foreground.opacity(0.065))
                .accessibility_elements_hidden(true)
                .child(
                    text(move || SharedString::from(count().to_string()))
                        .text_xs()
                        .tabular_nums()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().secondary_foreground),
                )
        },
    )
}

/// A place's unread count as screen readers hear it: none while zero.
pub(crate) fn unread_value(count: u32) -> Option<AccessibilityValue> {
    (count > 0).then(|| AccessibilityValue {
        text: Some(Arc::from(nsh_core::t!("mail.unread_count", count = count))),
        ..AccessibilityValue::default()
    })
}

/// Two columns for a tab of the workbench (the settings, the calendar):
/// `side`, a sidebar the person resizes and hides as the mail's, and `main`
/// taking the rest.
pub(crate) fn nav_columns(
    layout: ColumnLayout,
    sidebar_open: impl Fn() -> bool + Copy + 'static,
    side: impl Fn() -> AnyElement + 'static,
    main: impl IntoElement,
) -> AnyElement {
    desktop_shell(
        layout,
        sidebar_open,
        move || {
            paint(PaneSurface::Sidebar, view().flex_1().min_h(px(0.0)))
                .child(side())
                .into_element()
        },
        || true,
        paint(
            PaneSurface::Mailbox,
            view().flex_1().min_w(px(0.0)).min_h(px(0.0)),
        )
        .child(main),
    )
}

/// A muted disclosure chevron that turns from right (collapsed) to down
/// (expanded).
pub(crate) fn disclosure_chevron(open: impl Fn() -> bool + 'static) -> impl IntoElement {
    settle(icon(Icon::ChevronRight, IconSize::Sm), reduce_motion())
        .rotate(move || deg(if open() { 90.0 } else { 0.0 }))
        .text_color(move || theme().muted_foreground)
}

#[cfg(test)]
mod tests {
    use nsh_core::{Size, element::desktop::window as app_window, platform::Idiom};
    use nsh_engine::{EngineConfig, Root};
    use nsh_testing::Headless;

    use super::*;

    #[component]
    fn HeaderFixture() -> impl IntoElement {
        app_window().id("main").content(|| {
            let badge = view()
                .test_id("badge")
                .child(count_badge(Rc::new(|| 12)))
                .into_element();
            view()
                .w(px(320.0))
                .flex_row()
                .items_center()
                .gap_2()
                .child(header_titles(Some(|| "m".repeat(60)), None, Some(badge)))
                .child(view().test_id("actions").flex_shrink(0.0).size(px(120.0)))
        })
    }

    #[test]
    fn a_long_title_leaves_its_badge_clear_of_the_actions() {
        let mut config = EngineConfig {
            viewport: Size::new(px(800.0), px(600.0)),
            ..EngineConfig::new(Root::of::<HeaderFixture>())
        };
        config.environment.os = Os::MacOs;
        config.environment.idiom = Idiom::Desktop;
        let mut app = Headless::start(config).unwrap();
        app.wait_for("id:badge").unwrap();

        let edges = |selector: &str| {
            let bounds = app.screen().layout(selector).unwrap().unwrap().bounds;
            (bounds.origin.x.0, bounds.origin.x.0 + bounds.size.width.0)
        };
        let (_, title_end) = edges("role:header");
        let (badge_start, badge_end) = edges("id:badge");
        let (actions_start, actions_end) = edges("id:actions");
        assert!(title_end <= badge_start, "{title_end} {badge_start}");
        assert!(badge_end - badge_start >= 18.0);
        assert!(badge_end <= actions_start, "{badge_end} {actions_start}");
        assert!(actions_end <= 320.5, "{actions_end}");
    }
}
