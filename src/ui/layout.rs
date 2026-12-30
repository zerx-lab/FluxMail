//! How much room the app has. Pages ask [`is_compact`] instead of reading
//! size classes or window widths themselves, so every surface switches at
//! the same width.

use nsh_core::prelude::*;

/// Whether one column fits at a time: a phone, or a phone or tablet window
/// as narrow as one (iPad split screen, Android multi-window). The desktops
/// never are: the workbench keeps its own columns at every window size.
/// Tracked: it follows the window as it resizes or turns.
pub(crate) fn is_compact() -> bool {
    !is_desktop() && horizontal_size_class() == SizeClass::Compact
}

/// Whether a page has too little room to keep anything fixed around its
/// content: [`is_compact`], or a phone on its side, which is wide but short.
/// Tracked like [`is_compact`].
pub(crate) fn is_cramped() -> bool {
    is_compact() || !is_desktop() && vertical_size_class() == SizeClass::Compact
}

/// Whether the app runs on a phone or tablet with room for more than one
/// column. Tracked like [`is_compact`].
pub(crate) fn is_regular_mobile() -> bool {
    !is_desktop() && horizontal_size_class() == SizeClass::Regular
}

/// `heard` without the layouts of a view that is not shown: a tab kept
/// mounted behind another is laid out at no size, and a width taken from
/// that would draw it wrong for a moment as it comes back.
pub(super) fn while_laid_out(
    heard: impl Fn(&Bounds<Points>) + 'static,
) -> impl Fn(&Bounds<Points>) + 'static {
    move |bounds: &Bounds<Points>| {
        if bounds.size.width > Points::ZERO {
            heard(bounds);
        }
    }
}

/// Keeps what `surface` holds clear of what covers its screen's sides (a
/// notch, a side navigation bar), while its own background reaches them.
/// For a surface as wide as its screen, once: a view inside it is clear
/// already.
pub(super) fn clear_sides<S: Styled>(surface: S) -> S {
    surface.pl_safe_area().pr_safe_area()
}
