//! A column of the mail or the settings: one page of the column's
//! navigation stack off the desktops, with its surface and its header.
//!
//! On the desktops the window's title bar belongs to the workbench, so a
//! column's header is a plain band under it: a content column shows its
//! title there; a sidebar shows none (its sections say what it holds).
//! iOS and Android show the system's header instead, titled the same.

use std::rc::Rc;

use nsh_base::{nav_page, nav_stack, theme};
use nsh_core::{
    element::{NavPage, os},
    platform::Os,
    prelude::*,
};

use super::{
    appearance::{content_surface, sidebar_surface},
    button::icon_button,
    icon::Icon,
    tokens::{HAIRLINE, SETTINGS_NAV_WIDTH, row_height},
};
use crate::store::use_preferences;

/// What a column holds, which decides its surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PaneSurface {
    /// Places to go: the sidebar's color over the window's glass.
    Sidebar,
    /// What the person reads: the background's color over the window's
    /// glass, a hairline at its leading edge.
    Content,
    /// The message list shares its desktop dock's material.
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
        back: None,
        footer: None,
        titled: true,
        over: None,
    }
}

/// Whether one column shows at a time and the app shows the way back: a
/// compact window outside iOS, whose split view goes back itself.
fn shows_back() -> bool {
    horizontal_size_class() == SizeClass::Compact && os() != Os::Ios
}

impl<T: Fn() -> String + Copy + 'static> Pane<T> {
    /// A line under the title (what the column covers).
    pub(crate) fn subtitle(mut self, subtitle: impl Fn() -> String + 'static) -> Self {
        self.subtitle = Some(Rc::new(subtitle));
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
    /// a navigation stack. The desktops push none.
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
            back,
            footer,
            titled,
            over,
        } = self;
        let back_button = |(name, on_back): Back| {
            when(shows_back, move || {
                let on_back = Rc::clone(&on_back);
                icon_button(Icon::Back, name).on_press(move || on_back())
            })
        };
        let header = (titled && surface != PaneSurface::Sidebar).then(|| {
            view()
                .flex_row()
                .items_center()
                .gap_1()
                .min_h(row_height())
                .px_2()
                .py_2()
                .border_b(HAIRLINE)
                .border_color(move || theme().border)
                .child(back.clone().map(back_button))
                .child(header_titles(title, subtitle))
        });
        let body = view()
            .flex_1()
            .min_h(px(0.0))
            .child(view().flex_1().min_h(px(0.0)).child(content))
            .child(footer);
        let column = paint(surface, view().flex_1().min_h(px(0.0)));
        window_page(column.child(header).child(body), over, move |page| {
            let page = page.title(title);
            match back {
                // iOS's split view shows the way back itself.
                Some(back) if os() != Os::Ios => page.header_left(back_button(back)),
                _ => page,
            }
        })
    }
}

/// Paint the pane surface. Desktop mail dividers belong to the dock handles
/// so each hairline shares its horizontal center with its grip.
fn paint(surface: PaneSurface, column: View) -> View {
    let prefs = use_preferences();
    match surface {
        PaneSurface::Sidebar if is_desktop() => return column,
        PaneSurface::Sidebar => return column.bg(move || sidebar_surface(prefs)),
        PaneSurface::Mailbox if is_desktop() => return column,
        PaneSurface::Reader if is_desktop() => return column.bg(move || theme().card),
        PaneSurface::Mailbox | PaneSurface::Content => column.bg(move || content_surface(prefs)),
        PaneSurface::Reader => column.bg(move || theme().card),
    }
    .border_l(HAIRLINE)
    .border_color(move || theme().border)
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

/// The title and subtitle of a content column's header band.
fn header_titles<T: Fn() -> String + Copy + 'static>(
    title: T,
    subtitle: Option<Rc<dyn Fn() -> String>>,
) -> impl IntoElement {
    view()
        .flex_1()
        .min_w(px(0.0))
        .px_2()
        .child(
            text(title)
                .truncate()
                .role(AccessibilityRole::Header)
                .text_base()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().foreground),
        )
        .child(subtitle.map(|subtitle| {
            text(move || subtitle())
                .truncate()
                .text_xs()
                .text_color(move || theme().muted_foreground)
        }))
}

/// The title of a group of a sidebar's places (`title`, a key): small and
/// quiet, on the places' leading edge, a header for screen readers. An
/// `action` (a small button or menu that acts on the group, as adding to
/// it) sits at its end.
pub(crate) fn sidebar_heading(title: &'static str, action: Option<AnyElement>) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap_1()
        .ps_2()
        .pe_1()
        .pt_3()
        .pb_1()
        .child(
            text(crate::i18n::tr(title))
                .flex_1()
                .truncate()
                .role(AccessibilityRole::Header)
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().muted_foreground),
        )
        .child(action)
}

/// An item of a sidebar that is not a place to go (an account): `leading`
/// (an avatar), `title` and `detail` (tracked), and `trailing` (its menu).
/// It draws no hover, as it takes no press of its own.
pub(crate) fn sidebar_item(
    leading: impl IntoElement,
    title: impl Fn() -> String + 'static,
    detail: impl Fn() -> Option<String> + 'static,
    trailing: impl IntoElement,
) -> View {
    let detail = Rc::new(detail);
    let has_detail = {
        let detail = Rc::clone(&detail);
        move || detail().is_some()
    };
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .min_h(row_height())
        .ps_2()
        .pe_1()
        .py_1()
        .child(leading)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .child(
                    text(title)
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().sidebar_foreground),
                )
                .child(when(has_detail, move || {
                    let detail = Rc::clone(&detail);
                    text(move || detail().unwrap_or_default())
                        .truncate()
                        .text_xs()
                        .text_color(move || theme().muted_foreground)
                })),
        )
        .child(trailing)
}

/// Two fixed columns for a tab of the workbench (the settings): `side`, a
/// sidebar of sections at a fixed width, and `main` taking the rest.
pub(crate) fn nav_columns(side: impl IntoElement, main: impl IntoElement) -> impl IntoElement {
    view()
        .flex_1()
        .flex_row()
        .min_h(px(0.0))
        .bg(move || theme().card)
        .child(view().w(SETTINGS_NAV_WIDTH).min_h(px(0.0)).child(side))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .border_l(HAIRLINE)
                .border_color(move || theme().border)
                .child(main),
        )
}
