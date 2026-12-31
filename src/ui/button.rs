//! The app's button: `nsh_base`'s behavior with one look per variant and
//! one frame per size, with a label, an icon and a label, or an icon alone.

use std::time::Duration;

use nsh_base::{ButtonElement, button as base_button, theme};
use nsh_core::prelude::*;

use super::{
    icon::{Icon, IconSize, icon},
    kbd::kbd,
    motion::{FAST_MS, PRESS_SCALE, PRESS_SCALE_ICON, SOFT_SETTLE, spinner_animation},
    provider::{EmailProvider, provider_mark},
    theme::{primary_hover, primary_pressed},
    tokens::{
        DISABLED_OPACITY, HAIRLINE, OPTION_MARK, OPTION_TILE, RING_WIDTH, SEARCH_WIDTH,
        TITLE_CONTROL_HEIGHT, control_height, small_radius, surface_radius, touch_slop,
    },
    tooltip::tip,
};
use crate::i18n::tr;

/// What a button means, which decides how it looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Variant {
    /// The one default commit of a decision area.
    Primary,
    /// An ordinary action with a visible boundary.
    Outline,
    /// An action that destroys something: destructive text over a tint that
    /// strengthens from rest to hover to press.
    Danger,
    /// A quiet action in a header, a toolbar or a sidebar: no boundary
    /// until hovered.
    Ghost,
    /// Something good that waits for the person: accent text over a tint of
    /// the accent.
    Tint,
}

/// How large a button draws: its height, padding, text, icon and corners
/// change together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ButtonSize {
    /// 20pt with a pointer: inside a tab or a compact row.
    Xs,
    /// 26pt with a pointer: the window's chrome, a sidebar section's header.
    Sm,
    /// The control height: 28pt with a pointer, the touch target where
    /// fingers press.
    Md,
    /// 20pt on every platform: inside a chip, which a taller button would
    /// stretch. Where fingers press, its presses reach the touch target.
    Inset,
}

impl ButtonSize {
    /// The size that draws. The compact sizes are a pointer's: where
    /// fingers press, a button is the control height.
    pub(super) fn drawn(self) -> Self {
        match self {
            ButtonSize::Xs | ButtonSize::Sm if !is_desktop() => ButtonSize::Md,
            size => size,
        }
    }

    pub(super) fn height(self) -> Points {
        match self.drawn() {
            ButtonSize::Xs | ButtonSize::Inset => px(20.0),
            ButtonSize::Sm => px(26.0),
            ButtonSize::Md => control_height(),
        }
    }

    pub(super) fn icon(self) -> IconSize {
        match self.drawn() {
            ButtonSize::Xs | ButtonSize::Sm | ButtonSize::Inset => IconSize::Sm,
            ButtonSize::Md => IconSize::Md,
        }
    }
}

/// The color of a variant's label and icon.
fn content_color(variant: Variant) -> AdaptiveColor {
    match variant {
        Variant::Primary => theme().primary_foreground,
        Variant::Outline | Variant::Ghost => theme().secondary_foreground,
        Variant::Danger => theme().destructive,
        Variant::Tint => primary_hover(),
    }
}

fn label(variant: Variant, size: ButtonSize, label: impl IntoReactive<SharedString>) -> Text {
    // Text keeps its full width by default: it must give way for a button
    // narrower than its label to end it in an ellipsis.
    let label = text(label)
        .truncate()
        .min_w(px(0.0))
        .flex_shrink(1.0)
        .font_weight(FontWeight::MEDIUM)
        .text_color(move || content_color(variant));
    match size.drawn() {
        ButtonSize::Xs | ButtonSize::Sm | ButtonSize::Inset => label.text_xs(),
        ButtonSize::Md => label.text_sm(),
    }
}

/// A quiet button for a column title: as light as the titles that do not
/// sort, and as dark as a label while its column orders the rows.
pub(super) fn column_button(
    title: impl IntoReactive<SharedString>,
    active: impl Fn() -> bool + 'static,
) -> ButtonElement {
    styled(Variant::Ghost, ButtonSize::Sm).px_1().child(
        text(title).truncate().text_xs().text_color(move || {
            if active() {
                theme().foreground
            } else {
                theme().muted_foreground
            }
        }),
    )
}

fn glyph(variant: Variant, size: ButtonSize, glyph: Icon) -> Svg {
    icon(glyph, size.icon()).text_color(move || content_color(variant))
}

/// A button labelled `label`. The caller adds what it does (`on_press`),
/// its states (`disabled`, `busy`), an `accessibility_label` that names the
/// object when the label alone does not, and its place in the layout.
pub(crate) fn button(variant: Variant, text: impl IntoReactive<SharedString>) -> ButtonElement {
    let button = styled(variant, ButtonSize::Md);
    let button = if variant == Variant::Ghost {
        button.px_3()
    } else {
        button.px_4()
    };
    button.child(label(variant, ButtonSize::Md, text))
}

/// A button of `size` labelled `text`.
pub(crate) fn sized_button(
    variant: Variant,
    size: ButtonSize,
    text: impl IntoReactive<SharedString>,
) -> ButtonElement {
    let button = styled(variant, size);
    let button = match (variant, size.drawn()) {
        (Variant::Ghost, ButtonSize::Xs | ButtonSize::Inset) => button.px_1p5(),
        (_, ButtonSize::Xs | ButtonSize::Inset) => button.px_2(),
        (Variant::Ghost, ButtonSize::Sm) => button.px_2(),
        (_, ButtonSize::Sm) => button.px_2p5(),
        (Variant::Ghost, ButtonSize::Md) => button.px_3(),
        (_, ButtonSize::Md) => button.px_4(),
    };
    button.child(label(variant, size, text))
}

/// A button with `glyph` before its label.
pub(crate) fn icon_label_button(
    variant: Variant,
    glyph_icon: Icon,
    text: impl IntoReactive<SharedString>,
) -> ButtonElement {
    sized_icon_label_button(variant, ButtonSize::Md, glyph_icon, text)
}

/// A button of `size` with `glyph` before its label.
pub(crate) fn sized_icon_label_button(
    variant: Variant,
    size: ButtonSize,
    glyph_icon: Icon,
    text: impl IntoReactive<SharedString>,
) -> ButtonElement {
    let button = styled(variant, size);
    let button = match size.drawn() {
        ButtonSize::Xs | ButtonSize::Inset => button.gap_1().px_2(),
        ButtonSize::Sm | ButtonSize::Md => button.gap_2().px_3(),
    };
    button
        .child(glyph(variant, size, glyph_icon))
        .child(label(variant, size, text))
}

/// The quiet command that brings more of a list, named by the translation
/// of `label`. While `loading` holds it says so beside a turning arc (still
/// with reduced motion) and stays enabled, as a disabled control would lose
/// the focus: `on_press` ignores another press.
pub(crate) fn more_button(
    text: &'static str,
    loading: impl Fn() -> bool + Copy + 'static,
) -> ButtonElement {
    let (variant, size) = (Variant::Ghost, ButtonSize::Sm);
    let reduced = reduce_motion();
    styled(variant, size)
        .gap_1p5()
        .px_2()
        .busy(loading)
        .child(when(loading, move || {
            icon(Icon::Loader, size.icon())
                .text_color(move || theme().primary)
                .when(!reduced, |glyph| glyph.animation(spinner_animation()))
        }))
        .child(label(variant, size, move || {
            nsh_core::t!(if loading() { "mail.loading_more" } else { text })
        }))
}

/// How long a pressed [`load_more_button`] turns before it asks for the rows:
/// cached ones come within a frame and push the button away, which would
/// leave the press without an answer.
const LOAD_MORE_FEEDBACK: Duration = Duration::from_millis(300);

/// The [`more_button`] that calls `load` for the next rows of a list. It
/// turns from the press on, and for as long as `loading` holds.
pub(crate) fn load_more_button(
    loading: impl Fn() -> bool + Copy + 'static,
    disabled: impl Fn() -> bool + 'static,
    load: impl Fn() + Copy + 'static,
) -> ButtonElement {
    let asked = signal(false);
    let busy = move || asked.get() || loading();
    more_button("mail.load_more", busy)
        .disabled(move || !busy() && disabled())
        .on_press(move || {
            if untracked(busy) {
                return;
            }
            asked.set(true);
            spawn(async move {
                timer(LOAD_MORE_FEEDBACK).await;
                batch(|| {
                    // Gone with its list, there is nothing to load for.
                    if asked.try_set(false) {
                        load();
                    }
                });
            });
        })
}

/// How long a copy button keeps its success/failure state before resetting.
pub(crate) const COPY_FEEDBACK_DURATION: Duration = Duration::from_secs(2);

/// Transient result of one clipboard write attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CopyState {
    Idle,
    Copied,
    Failed,
}

impl CopyState {
    /// Maps an NSH clipboard write answer into user-facing copy feedback.
    pub(crate) fn from_clipboard_write(result: ClipboardWrite) -> Self {
        match result {
            ClipboardWrite::Written | ClipboardWrite::Requested => Self::Copied,
            ClipboardWrite::Failed => Self::Failed,
        }
    }
}

/// Completion callback invoked once an asynchronous clipboard write finishes.
pub(crate) type CopyDone = Box<dyn FnOnce(CopyState)>;

/// Coordinates transient copied/failed feedback across one or more copy
/// buttons in a surface without per-row signals or stale timer races.
pub(crate) struct CopyFeedback<T: Copy + PartialEq + 'static> {
    active: Signal<Option<(T, CopyState, u64)>>,
    generation: Stored<u64>,
}

impl<T: Copy + PartialEq + 'static> Clone for CopyFeedback<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: Copy + PartialEq + 'static> Copy for CopyFeedback<T> {}

impl<T: Copy + PartialEq + 'static> CopyFeedback<T> {
    pub(crate) fn new() -> Self {
        Self {
            active: signal(None),
            generation: stored(0),
        }
    }

    /// Current feedback state for `target` (`Idle` when another target or
    /// nothing is active).
    pub(crate) fn state(self, target: T) -> CopyState {
        match self.active.get() {
            Some((active_target, state, _)) if active_target == target => state,
            _ => CopyState::Idle,
        }
    }

    /// Reserves a generation for `target` and returns a completion callback
    /// that displays the outcome and clears it after [`COPY_FEEDBACK_DURATION`].
    pub(crate) fn begin(self, target: T) -> CopyDone {
        let active = self.active;
        let generation = self.generation;
        let token = generation
            .try_with(|current| {
                *current = current.wrapping_add(1);
                *current
            })
            .unwrap_or(0);
        Box::new(move |outcome| {
            let is_latest = generation
                .try_with(|current| *current == token)
                .unwrap_or(false);
            if !is_latest {
                return;
            }
            if !active.try_set(Some((target, outcome, token))) {
                return;
            }
            spawn(async move {
                timer(COPY_FEEDBACK_DURATION).await;
                let still_same = active
                    .try_get()
                    .flatten()
                    .is_some_and(|(_, _, current)| current == token);
                if still_same {
                    let _ = active.try_set(None);
                }
            });
        })
    }
}

pub(super) fn success_color() -> AdaptiveColor {
    theme().color("success").unwrap_or(theme().primary)
}

/// A ghost copy button that switches its icon, label and tint for `Copied` /
/// `Failed` feedback while preserving its resting size and layout.
pub(crate) fn copy_button(
    size: ButtonSize,
    idle_label: impl Fn() -> String + Copy + 'static,
    state: impl Fn() -> CopyState + Copy + 'static,
) -> ButtonElement {
    let button = styled(Variant::Ghost, size);
    let button = match size.drawn() {
        ButtonSize::Xs | ButtonSize::Inset => button.gap_1().px_2(),
        ButtonSize::Sm | ButtonSize::Md => button.gap_2().px_3(),
    };
    let text_el = text(move || match state() {
        CopyState::Idle => idle_label(),
        CopyState::Copied => nsh_core::t!("common.copied"),
        CopyState::Failed => nsh_core::t!("common.copy_failed"),
    })
    .truncate()
    .font_weight(FontWeight::MEDIUM)
    .text_color(move || match state() {
        CopyState::Idle => theme().foreground,
        CopyState::Copied => success_color(),
        CopyState::Failed => theme().destructive,
    });
    let text_el = match size.drawn() {
        ButtonSize::Xs | ButtonSize::Sm | ButtonSize::Inset => text_el.text_xs(),
        ButtonSize::Md => text_el.text_sm(),
    };
    button
        .style_when(
            move || state() == CopyState::Copied,
            |s| s.bg(move || success_color().opacity(0.10)),
        )
        .style_when(
            move || state() == CopyState::Failed,
            |s| s.bg(move || theme().destructive.opacity(0.10)),
        )
        .child(dynamic(move || match state() {
            CopyState::Idle => icon(Icon::Copy, size.icon())
                .text_color(move || theme().foreground)
                .into_element(),
            CopyState::Copied => icon(Icon::Check, size.icon())
                .text_color(success_color)
                .into_element(),
            CopyState::Failed => icon(Icon::CircleAlert, size.icon())
                .text_color(move || theme().destructive)
                .into_element(),
        }))
        .child(text_el)
}

/// A square ghost button showing `glyph` alone, named by the translation
/// of `name` for screen readers (and tests).
pub(crate) fn icon_button(glyph_icon: Icon, name: &'static str) -> ButtonElement {
    sized_icon_button(ButtonSize::Md, glyph_icon, tr(name))
}

/// A square ghost button of `size` showing `glyph` alone, named `name` (a
/// translated text, tracked) for screen readers and tests, and in a tooltip
/// on the desktops. A caller's own `tooltip` takes its place.
pub(crate) fn sized_icon_button(
    size: ButtonSize,
    glyph_icon: Icon,
    name: impl Fn() -> String + Clone + 'static,
) -> ButtonElement {
    let shown = name.clone();
    styled_with(Variant::Ghost, size, PRESS_SCALE_ICON)
        .accessibility_label(move || Some(SharedString::from(name())))
        .when(is_desktop(), |button| {
            button.tooltip(tip(shown, Placement::Bottom))
        })
        .child(glyph(Variant::Ghost, size, glyph_icon))
}

/// The one default command of a strip that has no room for its label: a
/// square of `size` in the primary color showing `glyph`, named `name`
/// (tracked) for screen readers and in a tooltip on the desktops.
pub(crate) fn sized_primary_icon_button(
    size: ButtonSize,
    glyph_icon: Icon,
    name: impl Fn() -> String + Copy + 'static,
) -> ButtonElement {
    styled_with(Variant::Primary, size, PRESS_SCALE_ICON)
        .accessibility_label(move || Some(SharedString::from(name())))
        .when(is_desktop(), |button| {
            button.tooltip(tip(name, Placement::Bottom))
        })
        .child(glyph(Variant::Primary, size, glyph_icon))
}

/// Keep focus and the hit target stable while an action reports its result.
pub(super) fn feedback_icon_button(
    glyph_icon: impl Fn() -> Icon + 'static,
    name: impl Fn() -> String + Copy + 'static,
) -> ButtonElement {
    let size = ButtonSize::Md;
    styled_with(Variant::Ghost, size, PRESS_SCALE_ICON)
        .accessibility_label(move || Some(SharedString::from(name())))
        .when(is_desktop(), |button| {
            button.tooltip(tip(name, Placement::Bottom))
        })
        .child(dynamic(move || glyph(Variant::Ghost, size, glyph_icon())))
}

/// A command in a column's header (the message list's sync, outbox
/// and compose): a compact ghost button showing `glyph`, named
/// by the translation of `name` for screen readers and in a tooltip on the
/// desktops. Its glyph turns while `spinning` holds (a sync running), and
/// stays still with reduced motion.
pub(crate) fn header_button(
    glyph_icon: Icon,
    name: &'static str,
    spinning: impl Fn() -> bool + Copy + 'static,
) -> ButtonElement {
    let size = ButtonSize::Sm;
    let reduced = reduce_motion();
    styled_with(Variant::Ghost, size, PRESS_SCALE_ICON)
        .accessibility_label(move || Some(SharedString::from(nsh_core::t!(name))))
        .when(is_desktop(), |button| {
            button.tooltip(tip(tr(name), Placement::Bottom))
        })
        .child(
            when(
                move || spinning() && !reduced,
                move || glyph(Variant::Ghost, size, glyph_icon).animate_spin(),
            )
            .otherwise(move || glyph(Variant::Ghost, size, glyph_icon)),
        )
}

/// A row that shows or hides the section under it: `title`, a muted
/// `detail` (what the hidden section holds) and a chevron. As wide as its
/// column; it reports `open` as its expanded state.
pub(crate) fn disclosure_button(
    title: impl Fn() -> String + Copy + 'static,
    detail: impl Fn() -> String + 'static,
    open: impl Fn() -> bool + Copy + 'static,
) -> ButtonElement {
    // It looks like the cards around it, which have an edge only where
    // fingers press.
    let card = if is_desktop() {
        styled(Variant::Ghost, ButtonSize::Md).bg(super::page::card_wash)
    } else {
        styled(Variant::Outline, ButtonSize::Md)
    };
    card.accessibility_label(move || Some(SharedString::from(title())))
        .expanded(move || Some(open()))
        .self_stretch()
        .justify_start()
        .gap_3()
        .px_4()
        .py_2()
        .rounded(surface_radius)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    text(title)
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                )
                .child(
                    text(detail)
                        .truncate()
                        .text_xs()
                        .text_color(move || theme().muted_foreground),
                ),
        )
        .child(super::disclosure_chevron(open))
}

/// [`disclosure_button`] on one quiet line, for a row among compact bars.
pub(crate) fn compact_disclosure_button(
    title: impl Fn() -> String + Copy + 'static,
    detail: impl Fn() -> String + 'static,
    open: impl Fn() -> bool + Copy + 'static,
) -> ButtonElement {
    styled(Variant::Ghost, ButtonSize::Sm)
        .accessibility_label(move || Some(SharedString::from(title())))
        .expanded(move || Some(open()))
        .self_stretch()
        .justify_start()
        .gap_2()
        .px_3()
        .child(
            text(title)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground),
        )
        .child(
            text(detail)
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_xs()
                .text_color(move || theme().muted_foreground),
        )
        .child(super::disclosure_chevron(open))
}

/// What opens the command palette from the title bar: a quiet compact
/// button with a search glyph, `label` (tracked) and the shortcut `keys`
/// (`keymap` notation) at its end. It keeps its width beside its
/// neighbours, and narrows before it pushes one out of the bar.
pub(crate) fn search_button(
    label_text: impl Fn() -> String + Copy + 'static,
    keys: &'static str,
) -> ButtonElement {
    styled(Variant::Ghost, ButtonSize::Sm)
        .accessibility_label(move || Some(SharedString::from(label_text())))
        .w(SEARCH_WIDTH)
        .min_w(px(0.0))
        .h(TITLE_CONTROL_HEIGHT)
        .flex_shrink(1.0)
        .gap_2()
        .ps_2p5()
        .pe_1()
        .bg(move || theme().card)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .child(icon(Icon::Search, IconSize::Sm).text_color(move || theme().muted_foreground))
        .child(
            text(label_text)
                .flex_1()
                .truncate()
                .text_sm()
                .text_color(move || theme().muted_foreground),
        )
        .child(kbd(key_label(keys)))
}

/// What an option's tile shows: one of the app's glyphs, or a mail
/// provider's own mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OptionMark {
    Glyph(Icon),
    Provider(EmailProvider),
}

/// One way of a choice that leads to the next step: `mark` on a tile,
/// `title` (named by it for screen readers) and `detail` under it, and an
/// arrow at the end saying it goes on. As wide as its column.
pub(crate) fn option_button(
    mark: OptionMark,
    title: impl Fn() -> String + Copy + 'static,
    detail: impl Fn() -> String + 'static,
) -> ButtonElement {
    let glyph = |glyph_icon| {
        icon(glyph_icon, IconSize::Md)
            .text_color(move || theme().foreground)
            .into_element()
    };
    let mark = match mark {
        OptionMark::Glyph(glyph_icon) => glyph(glyph_icon),
        OptionMark::Provider(provider) => {
            provider_mark(provider, OPTION_MARK).unwrap_or_else(|| glyph(Icon::AtSign))
        }
    };
    styled(Variant::Outline, ButtonSize::Md)
        .accessibility_label(move || Some(SharedString::from(title())))
        .self_stretch()
        .justify_start()
        .gap_3()
        .px_3()
        .py_3()
        .child(
            view()
                .size(OPTION_TILE)
                .flex_shrink(0.0)
                .items_center()
                .justify_center()
                .rounded(move || theme().radius)
                .bg(move || theme().muted)
                .child(mark),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    text(title)
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                )
                .child(
                    text(detail)
                        .text_xs()
                        .text_color(move || theme().muted_foreground),
                ),
        )
        .child(icon(Icon::Forward, IconSize::Sm).text_color(move || theme().muted_foreground))
}

/// The frame every button shares: its height, corners, focus ring,
/// disabled look, the variant's colors and the press.
fn styled(variant: Variant, size: ButtonSize) -> ButtonElement {
    styled_with(variant, size, PRESS_SCALE)
}

fn styled_with(variant: Variant, size: ButtonSize, press_scale: f32) -> ButtonElement {
    let [x1, y1, x2, y2] = SOFT_SETTLE;
    // Never narrower than tall: a short label (`Cc`) keeps a square's worth
    // of target, and an icon alone is a square.
    let button = base_button()
        .flex_row()
        .items_center()
        .justify_center()
        .min_h(size.height())
        .min_w(size.height())
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .disabled_style(|s| s.opacity(DISABLED_OPACITY));
    let button = if size == ButtonSize::Inset {
        button.hit_slop(touch_slop(size.height()))
    } else {
        button
    };
    let button = match size.drawn() {
        ButtonSize::Md | ButtonSize::Sm => button.rounded(move || theme().radius),
        ButtonSize::Xs | ButtonSize::Inset => button.rounded(small_radius),
    };
    let button = match variant {
        Variant::Primary => button
            .bg(move || theme().primary)
            .hover(|s| s.bg(primary_hover))
            .active(|s| s.bg(primary_pressed)),
        Variant::Outline => button
            .bg(move || theme().card)
            .border(HAIRLINE)
            .border_color(move || theme().input)
            .hover(|s| s.bg(move || theme().accent))
            .active(|s| s.bg(move || theme().secondary)),
        Variant::Danger => button
            .bg(move || theme().destructive.opacity(0.06))
            .hover(|s| s.bg(move || theme().destructive.opacity(0.10)))
            .active(|s| s.bg(move || theme().destructive.opacity(0.14))),
        Variant::Ghost => button
            .hover(|s| s.bg(move || theme().accent))
            .active(|s| s.bg(move || theme().secondary)),
        Variant::Tint => button
            .bg(move || theme().primary.opacity(0.10))
            .hover(|s| s.bg(move || theme().primary.opacity(0.16)))
            .active(|s| s.bg(move || theme().primary.opacity(0.20))),
    };
    let reduced = reduce_motion();
    button.when(!reduced, |button| {
        button
            .transition()
            .duration(FAST_MS)
            .ease_bezier(x1, y1, x2, y2)
            .active(|s| s.scale(press_scale))
    })
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc, time::SystemTime};

    use nsh_core::{
        element::desktop::window as app_window,
        platform::{Idiom, Os},
    };
    use nsh_engine::{Clock, EngineConfig, Root};
    use nsh_testing::Headless;

    use super::*;

    #[test]
    fn maps_clipboard_write_results_to_copy_state() {
        assert_eq!(
            CopyState::from_clipboard_write(ClipboardWrite::Written),
            CopyState::Copied
        );
        assert_eq!(
            CopyState::from_clipboard_write(ClipboardWrite::Requested),
            CopyState::Copied
        );
        assert_eq!(
            CopyState::from_clipboard_write(ClipboardWrite::Failed),
            CopyState::Failed
        );
    }

    #[component]
    fn CopyFixture() -> impl IntoElement {
        app_window().id("main").content(copy_fixture_content)
    }

    fn copy_fixture_content() -> impl IntoElement {
        let feedback = CopyFeedback::<u8>::new();
        let deferred: Rc<RefCell<Option<CopyDone>>> = Rc::new(RefCell::new(None));
        let save_deferred = Rc::clone(&deferred);
        let finish_deferred = Rc::clone(&deferred);

        view()
            .gap_2()
            .p_4()
            .child(
                copy_button(ButtonSize::Xs, tr("mail.reader.link_copy"), move || {
                    feedback.state(0)
                })
                .on_press(move || {
                    feedback.begin(0)(CopyState::Copied);
                }),
            )
            .child(
                copy_button(
                    ButtonSize::Sm,
                    tr("mail.reader.inspector_copy_source"),
                    move || feedback.state(1),
                )
                .on_press(move || {
                    feedback.begin(1)(CopyState::Failed);
                }),
            )
            .child(
                copy_button(
                    ButtonSize::Xs,
                    || "Copy slow".to_owned(),
                    move || feedback.state(2),
                )
                .on_press(move || {
                    *save_deferred.borrow_mut() = Some(feedback.begin(2));
                }),
            )
            .child(button(Variant::Outline, "Finish slow").on_press(move || {
                if let Some(done) = finish_deferred.borrow_mut().take() {
                    done(CopyState::Failed);
                }
            }))
    }

    fn start_fixture() -> Headless {
        let mut config = EngineConfig {
            viewport: Size::new(px(600.0), px(400.0)),
            clock: Clock::manual(SystemTime::UNIX_EPOCH),
            ..EngineConfig::new(Root::of::<CopyFixture>().translations(crate::i18n::translations()))
        };
        config.environment.os = Os::MacOs;
        config.environment.idiom = Idiom::Desktop;
        Headless::start(config).unwrap()
    }

    #[component]
    fn MoreFixture() -> impl IntoElement {
        app_window().id("main").content(|| {
            let (loading, presses) = (signal(false), signal(0));
            view()
                .child(
                    more_button("mail.load_more", move || loading.get()).on_press(move || {
                        loading.set(true);
                        presses.update(|count| *count += 1);
                    }),
                )
                .child(text(move || format!("Presses: {}", presses.get())))
                .child(button(Variant::Outline, "Finish").on_press(move || loading.set(false)))
        })
    }

    #[test]
    fn a_more_button_says_it_loads_and_keeps_the_focus() {
        let mut config =
            EngineConfig::new(Root::of::<MoreFixture>().translations(crate::i18n::translations()));
        config.environment.os = Os::MacOs;
        config.environment.idiom = Idiom::Desktop;
        let mut app = Headless::start(config).unwrap();
        app.wait_for("role:button[Load more]").unwrap();
        app.press_key("tab").unwrap();
        app.press_key("enter").unwrap();
        app.wait_for("Presses: 1").unwrap();
        app.wait_for("role:button[Loading…]").unwrap();
        assert!(app.screen().enabled("role:button[Loading…]").unwrap());
        app.press_key("enter").unwrap();
        app.wait_for("Presses: 2").unwrap();
        app.press("Finish").unwrap();
        app.wait_for("role:button[Load more]").unwrap();
    }

    #[test]
    fn copy_button_shows_success_failure_resets_and_ignores_stale_results() {
        let mut app = start_fixture();
        app.wait_for("Copy link").unwrap();
        app.wait_for("Copy raw HTML").unwrap();

        // Clicking the first button transitions only that button to Copied.
        app.press("role:button[Copy link]").unwrap();
        app.wait_for("Copied").unwrap();
        assert!(app.screen().shows("Copy raw HTML"));

        // Clicking the second button clears the first and shows Copy failed.
        app.press("role:button[Copy raw HTML]").unwrap();
        app.wait_for("Copy failed").unwrap();
        assert!(app.screen().shows("Copy link"));
        assert!(!app.screen().shows("Copied"));

        // Advancing past the feedback window resets back to the idle label.
        app.fast_forward(COPY_FEEDBACK_DURATION + Duration::from_millis(50))
            .unwrap();
        app.wait_for("Copy raw HTML").unwrap();
        assert!(!app.screen().shows("Copy failed"));

        // A stale completion from an earlier copy must not overwrite a newer one.
        app.press("role:button[Copy slow]").unwrap();
        app.press("role:button[Copy link]").unwrap();
        app.wait_for("Copied").unwrap();
        app.press("role:button[Finish slow]").unwrap();
        assert!(app.screen().shows("Copied"));
        assert!(!app.screen().shows("Copy failed"));
    }
}
