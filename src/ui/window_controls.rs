//! The app's own Windows caption buttons (minimize, maximize or restore, and
//! close) for its hidden title bar. NSH draws the system's caption buttons
//! for a hidden bar, but a transparent window is frameless on Windows and
//! gets none; the app sets `TitleBarControls::App` there and draws them as
//! `windowControl` views, which NSH hit-tests as the window's caption
//! buttons (Windows 11's snap layouts over maximize) and runs itself.

use nsh_base::theme;
use nsh_core::{
    desktop::{WindowControl, WindowMode},
    element::{desktop::current_window, os},
    platform::Os,
    prelude::*,
};

use super::{
    icon::{Icon, caption_icon},
    tokens::TITLE_BAR_HEIGHT,
};
use crate::i18n::tr;

/// Windows' caption button width in points.
const CAPTION_WIDTH: Points = px(46.0);

/// The caption buttons over a dialog, whose layer covers the title bar's
/// own: the window can still be minimized, maximized and closed.
pub(super) fn caption_layer() -> impl IntoElement {
    when(
        move || os() == Os::Windows,
        || {
            view()
                .absolute()
                .top(px(0.0))
                .right(px(0.0))
                .child(controls())
        },
    )
}

/// The caption buttons on Windows; nothing on the other desktops, whose
/// system controls are drawn for them (macOS's traffic lights, GTK's
/// buttons).
pub(crate) fn caption_controls() -> impl IntoElement {
    when(move || os() == Os::Windows, controls)
}

fn controls() -> impl IntoElement {
    let win = current_window();
    let maximized = computed(move || {
        win.state()
            .is_some_and(|state| state.mode == WindowMode::Maximized)
    });
    view()
        .flex_row()
        .items_center()
        .flex_shrink(0.0)
        .child(caption(
            WindowControl::Minimize,
            || "window.minimize",
            false,
            glyph(Icon::WindowMinimize, false),
        ))
        .child(caption(
            WindowControl::Maximize,
            move || {
                if maximized.get() {
                    "window.restore"
                } else {
                    "window.maximize"
                }
            },
            false,
            view()
                .flex_row()
                .items_center()
                .justify_center()
                .child(when(
                    move || maximized.get(),
                    move || glyph(Icon::WindowRestore, false),
                ))
                .child(when(
                    move || !maximized.get(),
                    move || glyph(Icon::WindowMaximize, false),
                )),
        ))
        .child(caption(
            WindowControl::Close,
            || "window.close",
            true,
            glyph(Icon::WindowClose, true),
        ))
}

/// One caption button: a square, edge-to-edge hit area marked as the
/// window's control. NSH runs presses and UI Automation's Invoke itself, so
/// it carries no `on_press` (which would take it out of the frame's hit-test
/// region) and no pressed look (the views never hear of the press). Like the
/// system's own caption buttons it is no Tab stop: the keyboard has Alt+F4
/// and the Windows key with the arrows.
fn caption(
    control: WindowControl,
    label: impl Fn() -> &'static str + Copy + 'static,
    close: bool,
    glyph: impl IntoElement,
) -> impl IntoElement {
    view()
        .group()
        .window_control(control)
        .role(AccessibilityRole::Button)
        .label(move || SharedString::from(tr(label())()))
        .w(CAPTION_WIDTH)
        .h(TITLE_BAR_HEIGHT)
        .flex_shrink(0.0)
        .flex_row()
        .items_center()
        .justify_center()
        .hover(move |s| {
            s.bg(move || {
                if close {
                    theme().destructive
                } else {
                    theme().foreground.opacity(0.07)
                }
            })
        })
        .child(glyph)
}

fn glyph(icon: Icon, close: bool) -> Svg {
    caption_icon(icon)
        .text_color(move || theme().foreground)
        .when(close, |glyph| {
            glyph.group_hover(|s| s.text_color(move || theme().primary_foreground))
        })
}
