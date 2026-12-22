//! A column of the mail or the settings: one page of the column's
//! navigation stack off the desktops, with its surface and its header.
//!
//! On the desktops the window's title bar belongs to the workbench, so a
//! column's header is a plain band under it: a content column shows its
//! title there; a sidebar uses its section headings instead. iOS and
//! Android show the system's header instead, titled the same.

use std::{rc::Rc, sync::Arc};

use nsh_base::{ButtonElement, ColumnVisibility, button, nav_page, nav_stack, theme};
use nsh_core::{
    AccessibilityValue,
    element::{NavPage, os},
    platform::Os,
    prelude::*,
};

use super::{
    appearance::{content_surface, sidebar_surface},
    button::{ButtonSize, icon_button},
    icon::{Icon, IconSize, icon},
    menu::{context_menu, menu_trigger, trailing_menu},
    motion::settle,
    tokens::{
        GUTTER, HAIRLINE, PANE_HEADER_HEIGHT, RING_WIDTH, SETTINGS_NAV_WIDTH, sidebar_row_height,
    },
};
use crate::store::{Preferences, use_preferences};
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
        } = self;
        let shown = use_context::<ShownColumn>();
        let back_button = |(name, on_back): Back| {
            when(
                move || shows_back() && shown.is_none_or(|shown| shown.shows(surface)),
                move || {
                    let on_back = Rc::clone(&on_back);
                    icon_button(Icon::Back, name).on_press(move || on_back())
                },
            )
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
        let column = paint(surface, view().flex_1().min_h(px(0.0)))
            .child(header)
            .child(body)
            .into_element();
        let prefs = use_preferences();
        window_page(column, over, move |page| {
            let page = system_header(page.title(title), move || surface_color(surface, prefs));
            match back {
                // iOS's split view shows the way back itself.
                Some(back) if os() != Os::Ios => page.header_left(back_button(back)),
                _ => page,
            }
        })
    }
}

/// The column a compact split view shows now (tracked), provided to the
/// panes of its columns.
///
/// NSH 0.10 emits no-size frames for the header items of a screen whose
/// column is hidden and, the items being clean layout roots, never emits
/// them again once the column shows: a column's header items stay mounted
/// only while it shows, so each showing lays them out anew.
#[derive(Clone, Copy)]
pub(crate) struct ShownColumn(pub(crate) Memo<ColumnVisibility>);

impl ShownColumn {
    /// Whether the column of a pane on `surface` shows.
    fn shows(self, surface: PaneSurface) -> bool {
        self.0.get()
            == match surface {
                PaneSurface::Sidebar => ColumnVisibility::All,
                PaneSurface::Mailbox => ColumnVisibility::DoubleColumn,
                PaneSurface::Reader => ColumnVisibility::DetailOnly,
            }
    }
}

/// Only the reader needs solid paper over a busy desktop.
fn surface_color(surface: PaneSurface, prefs: Preferences) -> AdaptiveColor {
    match surface {
        PaneSurface::Sidebar => sidebar_surface(prefs),
        PaneSurface::Mailbox => content_surface(prefs),
        PaneSurface::Reader => theme().card,
    }
}

/// The two outer panes own the seams. Closing the sidebar takes its line
/// with it, so the rail and the mailbox never have a double border.
fn paint(surface: PaneSurface, column: View) -> View {
    let prefs = use_preferences();
    let column = column
        .test_id(match surface {
            PaneSurface::Sidebar => "pane-sidebar",
            PaneSurface::Mailbox => "pane-mailbox",
            PaneSurface::Reader => "pane-reader",
        })
        .bg(move || surface_color(surface, prefs));
    match surface {
        PaneSurface::Sidebar => column
            .border_r(HAIRLINE)
            .border_color(move || theme().sidebar_border),
        PaneSurface::Mailbox if is_desktop() => column,
        PaneSurface::Reader if is_desktop() => column
            .border_l(HAIRLINE)
            .border_color(move || theme().border),
        PaneSurface::Reader => column
            .my_2()
            .mr_2()
            .rounded(px(14.0))
            .border(HAIRLINE)
            .border_color(move || theme().border),
        PaneSurface::Mailbox => column
            .my_2()
            .rounded(px(14.0))
            .border(HAIRLINE)
            .border_color(move || theme().border),
    }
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
    view()
        .px(GUTTER)
        .gap_2()
        .pb_2()
        .border_b(HAIRLINE)
        .border_color(move || theme().border)
}

/// A band at a column's foot, a hairline over it, holding one centered
/// command that reaches past what the column shows (loading more of a list).
pub(crate) fn foot_bar(command: impl IntoElement) -> View {
    view()
        .items_center()
        .py_1p5()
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
        .child(
            text(title)
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .role(AccessibilityRole::Header)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().muted_foreground),
        )
        .child(action)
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
    let reduced = reduce_motion();
    let row = sidebar_layout(button())
        .selected(selected)
        .style_when(selected, |s| s.bg(move || theme().sidebar_accent))
        .hover(move |s| {
            s.bg(move || {
                if selected() {
                    theme().foreground.opacity(0.09)
                } else {
                    theme().sidebar_accent.opacity(0.6)
                }
            })
        })
        .active(|s| s.bg(move || theme().foreground.opacity(0.12)))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring));
    settle(row, reduced)
        .child(leading)
        .child(
            text(label)
                .flex_1()
                .truncate()
                .text_sm()
                .text_color(move || {
                    if selected() {
                        theme().sidebar_accent_foreground
                    } else {
                        theme().sidebar_foreground
                    }
                }),
        )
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

/// Two fixed columns for a tab of the workbench (the settings): `side`, a
/// sidebar of sections at a fixed width, and `main` taking the rest.
pub(crate) fn nav_columns(side: impl IntoElement, main: impl IntoElement) -> impl IntoElement {
    view()
        .flex_1()
        .flex_row()
        .min_h(px(0.0))
        .child(
            paint(
                PaneSurface::Sidebar,
                view().w(SETTINGS_NAV_WIDTH).min_h(px(0.0)),
            )
            .child(side),
        )
        .child(
            paint(
                PaneSurface::Mailbox,
                view().flex_1().min_w(px(0.0)).min_h(px(0.0)),
            )
            .child(main),
        )
}

/// A muted disclosure chevron (down when expanded, right when collapsed).
pub(crate) fn disclosure_chevron(open: impl Fn() -> bool + 'static) -> impl IntoElement {
    dynamic(move || {
        let glyph = if open() {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        };
        icon(glyph, IconSize::Sm).text_color(move || theme().muted_foreground)
    })
}
