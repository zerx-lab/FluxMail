//! A column of the mail window: one page of the column's navigation stack,
//! with its surface and its header.
//!
//! On the desktops the header is the window's title bar over the column:
//! it moves the window, keeps clear of the system's window buttons where
//! the column meets them, and carries the column's title. iOS and Android
//! show the system's header instead, titled the same.

use std::rc::Rc;

use nsh_base::{nav_page, nav_stack, theme, title_bar};
use nsh_core::{
    element::{NavPage, os},
    platform::Os,
    prelude::*,
};

use super::{
    appearance::{content_surface, sidebar_surface},
    button::icon_button,
    icon::Icon,
    tokens::HAIRLINE,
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
    /// A line under the title on the desktops (what the column covers).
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

    /// No title in the desktops' header (the system's header still shows
    /// it): a column whose content says what it is.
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
        let prefs = use_preferences();
        let paint = move |v: View| match surface {
            PaneSurface::Sidebar => v.bg(move || sidebar_surface(prefs)),
            PaneSurface::Content => v
                .bg(move || content_surface(prefs))
                .border_l(HAIRLINE)
                .border_color(move || theme().border),
        };
        let back_button = |(name, on_back): Back| {
            when(shows_back, move || {
                let on_back = Rc::clone(&on_back);
                icon_button(Icon::Back, name).on_press(move || on_back())
            })
        };
        let titles = if titled {
            header_titles(surface, title, subtitle)
        } else {
            view().into_element()
        };
        let header = paint(view().flex_row())
            .border_b(HAIRLINE)
            .border_color(move || theme().border)
            .child(
                title_bar()
                    .flex_1()
                    .gap_1()
                    .px_2()
                    .child(back.clone().map(back_button))
                    .child(titles),
            );
        let body = paint(view().flex_1().min_h(px(0.0)))
            .child(view().flex_1().min_h(px(0.0)).child(content))
            .child(footer);
        window_page(header, body, over, move |page| {
            let page = page.title(title);
            match back {
                // iOS's split view shows the way back itself.
                Some(back) if os() != Os::Ios => page.header_left(back_button(back)),
                _ => page,
            }
        })
    }
}

/// A surface of the main window: `header` over `body`. On the desktops a
/// plain column: NSH puts an opaque backdrop in the window's color under
/// every navigation page there (macOS and Windows), which would hide the
/// window's glass. Elsewhere one page of a navigation stack, `page` giving
/// the system's header its options, with `over` pushed above it.
pub(super) fn window_page(
    header: impl IntoElement,
    body: impl IntoElement,
    over: Option<AnyElement>,
    page: impl FnOnce(NavPage) -> NavPage,
) -> AnyElement {
    if is_desktop() {
        return view()
            .flex_1()
            .min_h(px(0.0))
            .child(header)
            .child(body)
            .into_element();
    }
    nav_stack()
        .flex_1()
        .child(page(nav_page().header(header).child(body)))
        .child(over)
        .into_element()
}

/// The title and subtitle of a column's header on the desktops. A sidebar
/// shows none on macOS, where the window buttons sit in it; elsewhere it
/// shows the app's name, at the start as each desktop's title does.
fn header_titles<T: Fn() -> String + Copy + 'static>(
    surface: PaneSurface,
    title: T,
    subtitle: Option<Rc<dyn Fn() -> String>>,
) -> AnyElement {
    match surface {
        PaneSurface::Sidebar if os() == Os::MacOs => view().into_element(),
        PaneSurface::Sidebar => text(crate::i18n::tr("app.name"))
            .px_2()
            .truncate()
            .text_sm()
            .font_weight(FontWeight::MEDIUM)
            .text_color(move || theme().muted_foreground)
            .into_element(),
        PaneSurface::Content => view()
            .flex_1()
            .min_w(px(0.0))
            .px_2()
            .child(
                text(title)
                    .truncate()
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
            .into_element(),
    }
}

/// The title of a group of a sidebar's places (`title`, a key): small and
/// quiet, on the places' leading edge, a header for screen readers.
pub(crate) fn sidebar_heading(title: &'static str) -> impl IntoElement {
    text(crate::i18n::tr(title))
        .role(AccessibilityRole::Header)
        .px_2()
        .pt_2()
        .pb_1()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(move || theme().muted_foreground)
}
