//! Menus: a trigger that opens a list of commands at it, and the rows it
//! holds. Every menu shares one popup surface and one motion: it grows out
//! of the side its trigger is on, and leaves the same way.

use std::{rc::Rc, time::Duration};

use nsh_base::{
    ContextMenuElement, MenuElement, MenuEvent, MenuItemElement, MenuSeparatorElement,
    OpenChangeReason, PopoverElement, SubmenuElement, context_menu as base_context_menu,
    menu as base_menu, menu_item as base_menu_item, menu_separator as base_menu_separator,
    popover as base_popover, submenu as base_submenu, theme,
};
use nsh_core::{
    element::{IntoChild, Style, StyleRefinement},
    platform::{Idiom, Os},
    prelude::*,
};

use super::{
    button::ButtonSize,
    dialog::scrim,
    glass::{Edge, Host, Material, Weight, material, native_glass},
    icon::{Icon, IconSize, icon},
    motion::{INSTANT_MS, popup_away, popup_motion},
    tokens::{
        DISABLED_OPACITY, HAIRLINE, RING_WIDTH, control_height, row_height, small_radius,
        surface_radius,
    },
};

/// The narrowest a menu's popup is: room for an icon, a label and a gap.
const MENU_MIN_WIDTH: Points = px(192.0);

/// Whether a menu is a sheet docked to the screen's bottom edge rather than
/// a popup at its trigger, as `nsh_base` presents it: on phones, and on a
/// tablet while its window is compact in width. An iPhone regular in both
/// width and height (a foldable's inner screen) has a tablet's room, and Mac
/// Catalyst always docks.
pub(super) fn docked() -> bool {
    if is_desktop() {
        return false;
    }
    let roomy = match os() {
        Os::Ios => {
            !is_catalyst() && (idiom() == Idiom::Pad || vertical_size_class() == SizeClass::Regular)
        }
        Os::Android | Os::Web => idiom() == Idiom::Pad,
        _ => false,
    };
    !(roomy && horizontal_size_class() == SizeClass::Regular)
}

/// The surface every menu shares: the floating `material` in the popover's
/// color. A popup takes the theme's corners; a sheet rounds its top only
/// and keeps its rows clear of the home indicator and of what covers the
/// screen's sides.
pub(super) fn surface(style: StyleRefinement, material: Material) -> StyleRefinement {
    let docked = docked();
    let edge = if docked { Edge::Top } else { Edge::All };
    let style = material
        .raise(style, Weight::Panel, edge, || theme().popover)
        .border_curve(BorderCurve::Continuous)
        .gap(HAIRLINE);
    if docked {
        style
            .pl(move || safe_area().left + px(8.0))
            .pr(move || safe_area().right + px(8.0))
            .pt_2()
            .pb_safe_area_plus(px(8.0))
            .rounded_t(move || px(theme().radius.0 * if native_glass() { 3.2 } else { 2.0 }))
    } else {
        style.min_w(MENU_MIN_WIDTH).p_1().rounded(surface_radius)
    }
}

/// A menu opening at `trigger` (see [`menu_trigger`]): below it, or above
/// it where `opens_up` (a trigger at the window's foot), its leading edge
/// on the trigger's. The caller adds the rows ([`menu_item`],
/// [`check_menu_item`], [`menu_separator`]).
pub(crate) fn menu(trigger: impl IntoElement, opens_up: bool) -> MenuElement {
    anchored(trigger, opens_up, Align::Start)
}

/// A menu opening below `trigger` with its trailing edge on the trigger's:
/// the menu of a trigger at a column's trailing edge, which stays over the
/// column instead of running past it.
pub(crate) fn trailing_menu(trigger: impl IntoElement) -> MenuElement {
    anchored(trigger, false, Align::End)
}

/// How long the pointer rests on a [`hover_menu`]'s trigger before it opens:
/// passing over it opens nothing.
const HOVER_OPEN_DELAY: Duration = Duration::from_millis(120);

/// How long a [`hover_menu`] waits for the pointer to come back, or to cross
/// the gap between the trigger and the rows.
const HOVER_CLOSE_DELAY: Duration = Duration::from_millis(250);

/// What keeps a [`hover_menu`] open.
#[derive(Clone, Copy, Default)]
struct Held {
    trigger: bool,
    rows: bool,
    /// Opened or pressed on purpose: the pointer leaving does not close it.
    pinned: bool,
}

/// A [`trailing_menu`] that also opens while the pointer rests on `trigger`
/// and closes once it left both the trigger and the rows. A press or the
/// keyboard opens it as any menu, and a press while it is open by hover
/// keeps it open. Without a mouse only a press opens it. `rows` are made
/// afresh on each opening.
pub(crate) fn hover_menu(
    trigger: View,
    rows: impl Fn() -> Vec<AnyElement> + 'static,
) -> MenuElement {
    let open = signal(false);
    let held = stored(Held::default());
    let pending = stored(None::<Spawned<()>>);
    let stop = move || {
        if let Some(task) = pending.replace(None) {
            task.cancel();
        }
    };
    let entered = move || {
        stop();
        if !open.get_untracked() {
            pending.replace(Some(set_timeout(HOVER_OPEN_DELAY, move || {
                pending.replace(None);
                held.with(|held| held.pinned = false);
                open.set(true);
            })));
        }
    };
    let left = move || {
        stop();
        let holds = held.with(|held| held.trigger || held.rows || held.pinned);
        if open.get_untracked() && !holds {
            pending.replace(Some(set_timeout(HOVER_CLOSE_DELAY, move || {
                pending.replace(None);
                open.set(false);
            })));
        }
    };
    let trigger = trigger.when(is_desktop(), |trigger| {
        trigger
            .on_mouse_enter(move |_: &MouseEvent| {
                held.with(|held| held.trigger = true);
                entered();
            })
            .on_mouse_leave(move |_: &MouseEvent| {
                held.with(|held| held.trigger = false);
                left();
            })
    });
    trailing_menu(trigger)
        .open(move || Some(open.get()))
        .on_open_change(move |event: &MenuEvent| {
            let MenuEvent::OpenChange(next, reason) = event else {
                return;
            };
            stop();
            let pressed = *reason == OpenChangeReason::TriggerPress;
            let was_pinned = held.with(|held| std::mem::replace(&mut held.pinned, pressed));
            // Pressing what the hover just opened must not close it.
            if !*next && pressed && !was_pinned {
                return;
            }
            open.set(*next);
        })
        .child(dynamic(move || {
            // Rows that go with the pointer on them hear no leave.
            cleanup(move || held.with(|held| held.rows = false));
            Some(
                view()
                    .gap(HAIRLINE)
                    .on_mouse_enter(move |_: &MouseEvent| {
                        held.with(|held| held.rows = true);
                        stop();
                    })
                    .on_mouse_leave(move |_: &MouseEvent| {
                        held.with(|held| held.rows = false);
                        left();
                    })
                    .children(rows())
                    .into_element(),
            )
        }))
}

fn anchored(trigger: impl IntoElement, opens_up: bool, align: Align) -> MenuElement {
    let reduced = reduce_motion();
    let material = material(Host::Popup);
    base_menu()
        .placement(if opens_up {
            Placement::Top
        } else {
            Placement::Bottom
        })
        .align(align)
        .offset(px(4.0))
        .popup_macos(move || material.popup_macos())
        .popup_windows(move || material.popup_windows())
        .popup_style(move |s: StyleRefinement| popup_motion(surface(s, material), reduced))
        .backdrop_style(|s: StyleRefinement| s.bg(scrim))
        .popup_starting_style(move |s: StyleRefinement| popup_away(s, !opens_up, align))
        .popup_ending_style(move |s: StyleRefinement| popup_away(s, !opens_up, align))
        .trigger(trigger)
}

/// A menu at the pointer that preserves the trigger's primary action.
pub(crate) fn context_menu(trigger: impl IntoElement) -> ContextMenuElement {
    let reduced = reduce_motion();
    let material = material(Host::Popup);
    base_context_menu()
        .offset(px(4.0))
        .popup_macos(move || material.popup_macos())
        .popup_windows(move || material.popup_windows())
        .popup_style(move |s: StyleRefinement| popup_motion(surface(s, material), reduced))
        .backdrop_style(|s: StyleRefinement| s.bg(scrim))
        .popup_starting_style(|s: StyleRefinement| popup_away(s, true, Align::Start))
        .popup_ending_style(|s: StyleRefinement| popup_away(s, true, Align::Start))
        .trigger(trigger)
}

/// A floating popover anchored to `trigger`, sharing the menu popup surface
/// and grow-from-trigger motion.
pub(crate) fn popover(
    trigger: impl IntoElement,
    align: Align,
    width: Points,
    content: impl IntoElement + 'static,
) -> PopoverElement {
    let reduced = reduce_motion();
    let material = material(Host::Popup);
    base_popover()
        .placement(Placement::Bottom)
        .align(align)
        // Clear of the bar its trigger sits in: flush with the bar's
        // hairline, the panel would read as a part of the bar.
        .offset(px(10.0))
        .popup_macos(move || material.popup_macos())
        .popup_windows(move || material.popup_windows())
        .popup_style(move |s: StyleRefinement| {
            let s = s
                .w(width)
                .rounded(surface_radius)
                .border_curve(BorderCurve::Continuous);
            popup_motion(
                material.raise(s, Weight::Panel, Edge::All, || theme().popover),
                reduced,
            )
        })
        .popup_starting_style(move |s: StyleRefinement| popup_away(s, true, align))
        .popup_ending_style(move |s: StyleRefinement| popup_away(s, true, align))
        .trigger(trigger)
        .child(content)
}

/// A select: the field-shaped button that shows what is chosen and opens the
/// choices, full width in its column. It has a field's frame at rest, and the
/// double chevron tells it from one that is typed in. While `interactive`
/// (tracked) does not hold it is dimmed and opens nothing.
pub(crate) fn dropdown_field_trigger(
    label: impl Fn() -> SharedString + 'static,
    name: impl Fn() -> String + 'static,
    interactive: impl Fn() -> bool + Copy + 'static,
) -> View {
    field_trigger(label, name, interactive, Icon::ChevronsUpDown)
        .px_3()
        .rounded(move || theme().radius)
        .bg(move || theme().card)
        .border(HAIRLINE)
        .border_color(move || theme().input)
        .shadow_xs()
        .hover(|s| s.bg(move || theme().secondary.opacity(0.7)))
        .active(|s| s.bg(move || theme().secondary))
        .expanded_style(Style::from(
            StyleRefinement::default().border_color(move || theme().ring),
        ))
}

/// How far a field trigger's hover wash reaches past its text on each side.
const FIELD_TRIGGER_INSET: Points = px(8.0);

/// A [`dropdown_field_trigger`] without a frame, for a message's header,
/// whose fields have none. Its text starts where the fields around it start:
/// the wash it takes under the pointer reaches [`FIELD_TRIGGER_INSET`] past
/// it.
pub(crate) fn header_field_trigger(
    label: impl Fn() -> SharedString + 'static,
    name: impl Fn() -> String + 'static,
    interactive: impl Fn() -> bool + Copy + 'static,
) -> View {
    field_trigger(label, name, interactive, Icon::ChevronDown)
        .px(FIELD_TRIGGER_INSET)
        .mx(px(-FIELD_TRIGGER_INSET.0))
        .rounded(small_radius)
        .bg(move || theme().background.opacity(0.0))
        .hover(|s| s.bg(move || theme().secondary.opacity(0.7)))
        .active(|s| s.bg(move || theme().secondary))
        .expanded_style(Style::from(
            StyleRefinement::default().bg(move || theme().secondary),
        ))
}

/// What the field triggers share: the value, the glyph and the states.
fn field_trigger(
    label: impl Fn() -> SharedString + 'static,
    name: impl Fn() -> String + 'static,
    interactive: impl Fn() -> bool + Copy + 'static,
    glyph: Icon,
) -> View {
    view()
        .role(AccessibilityRole::Button)
        .label(move || SharedString::from(name()))
        .focusable(true)
        .flex_row()
        .items_center()
        .justify_between()
        .gap_2()
        .min_h(control_height())
        .text_color(move || theme().foreground)
        .disabled(move || !interactive())
        .disabled_style(|s| s.opacity(DISABLED_OPACITY))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .transition_colors()
        .duration(INSTANT_MS)
        .child(
            text(label)
                .min_w(px(0.0))
                .flex_shrink(1.0)
                .truncate()
                .text_sm()
                .text_color(move || theme().foreground),
        )
        .child(icon(glyph, IconSize::Sm).text_color(move || theme().muted_foreground))
}

/// What opens a menu: a quiet square of `size` showing `glyph`, named
/// `name` (tracked) for screen readers. It stays washed while its menu is
/// open.
pub(crate) fn menu_trigger(
    size: ButtonSize,
    glyph: Icon,
    name: impl Fn() -> String + 'static,
) -> View {
    let small = size == ButtonSize::Xs;
    menu_trigger_sized(size.height(), size.icon(), glyph, name).text_color(move || {
        if small {
            theme().muted_foreground
        } else {
            theme().foreground
        }
    })
}

/// A [`menu_trigger`] `side` across with its glyph at `drawn`.
pub(super) fn menu_trigger_sized(
    side: Points,
    drawn: IconSize,
    glyph: Icon,
    name: impl Fn() -> String + 'static,
) -> View {
    view()
        .role(AccessibilityRole::Button)
        .label(move || SharedString::from(name()))
        .focusable(true)
        .flex_row()
        .items_center()
        .justify_center()
        .min_h(side)
        .min_w(side)
        .rounded(small_radius)
        .text_color(move || theme().foreground)
        .hover(|s| {
            s.bg(move || theme().accent)
                .text_color(move || theme().foreground)
        })
        .active(|s| s.bg(move || theme().secondary))
        .expanded_style(Style::from(
            StyleRefinement::default()
                .bg(move || theme().accent)
                .text_color(move || theme().foreground),
        ))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .transition_colors()
        .duration(INSTANT_MS)
        .child(icon(glyph, drawn))
}

/// An outline button trigger for a menu at `size` (the button sizes'
/// height, padding and text), showing a tracked `label` and a trailing
/// chevron, named `name` for screen readers.
pub(crate) fn menu_button(
    size: ButtonSize,
    label: impl Fn() -> String + 'static,
    name: impl Fn() -> String + 'static,
) -> View {
    let md = size.drawn() == ButtonSize::Md;
    view()
        .role(AccessibilityRole::Button)
        .label(move || SharedString::from(name()))
        .focusable(true)
        .flex_row()
        .items_center()
        .gap_1p5()
        .min_w(px(0.0))
        .flex_shrink(1.0)
        .min_h(size.height())
        .when(md, |trigger| trigger.px_3())
        .when(!md, |trigger| trigger.px_2p5())
        .rounded(move || theme().radius)
        .border(HAIRLINE)
        .border_color(move || theme().input)
        .bg(move || theme().card)
        .text_color(move || theme().secondary_foreground)
        .disabled_style(|s| s.opacity(DISABLED_OPACITY))
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
        .expanded_style(Style::from(
            StyleRefinement::default().bg(move || theme().accent),
        ))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .transition_colors()
        .duration(INSTANT_MS)
        .child(
            text(label)
                .min_w(px(0.0))
                .flex_shrink(1.0)
                .truncate()
                .when(md, |label| label.text_sm())
                .when(!md, |label| label.text_xs())
                .font_weight(FontWeight::MEDIUM),
        )
        .child(icon(Icon::ChevronDown, IconSize::Sm))
}

/// A toolbar's trigger for a menu that narrows what is shown: a tracked
/// `label` and a trailing chevron at the control height, named `name`
/// for screen readers. Nothing frames it at rest; it is washed under the
/// pointer and while its menu is open. Forms take [`menu_button`].
pub(crate) fn toolbar_menu_button(
    label: impl Fn() -> String + 'static,
    name: impl Fn() -> String + 'static,
) -> View {
    view()
        .role(AccessibilityRole::Button)
        .label(move || SharedString::from(name()))
        .focusable(true)
        .flex_row()
        .items_center()
        .gap_1()
        .min_w(px(0.0))
        .flex_shrink(1.0)
        .min_h(control_height())
        .px_2()
        .rounded(small_radius)
        .text_color(move || theme().secondary_foreground)
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
        .expanded_style(Style::from(
            StyleRefinement::default().bg(move || theme().accent),
        ))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .transition_colors()
        .duration(INSTANT_MS)
        .child(
            text(label)
                .min_w(px(0.0))
                .flex_shrink(1.0)
                .truncate()
                .text_xs()
                .font_weight(FontWeight::MEDIUM),
        )
        .child(icon(Icon::ChevronDown, IconSize::Sm).text_color(move || theme().muted_foreground))
}

/// The frame every row shares: the row height, the popup's inner corners,
/// the wash under the pointer and the keyboard's highlight.
fn row(item: MenuItemElement) -> MenuItemElement {
    item.flex_row()
        .items_center()
        .gap_2()
        .min_h(row_height())
        .px_2()
        .rounded(small_radius)
        .hover(|s| s.bg(move || theme().accent))
        .focus(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
}

/// A fixed slot at the row's start, so labels keep one edge whether a row
/// has an icon or not.
fn slot<M>(content: impl IntoChild<M>) -> View {
    view()
        .size(px(16.0))
        .items_center()
        .justify_center()
        .flex_shrink(0.0)
        .child(content)
}

fn row_label(label: impl Fn() -> String + 'static) -> Text {
    text(label).flex_1().truncate().text_sm()
}

/// A command: `glyph` (when given) and `label` (tracked); `on_select` runs
/// as the menu closes.
pub(crate) fn menu_item(
    glyph: Option<Icon>,
    label: impl Fn() -> String + 'static,
    on_select: impl Fn() + 'static,
) -> MenuItemElement {
    row(base_menu_item())
        .on_select(on_select)
        .text_color(move || theme().popover_foreground)
        .child(slot(glyph.map(|glyph| icon(glyph, IconSize::Md))))
        .child(row_label(label))
}

/// A command that destroys something, in the destructive color. Its result
/// is confirmed where the command runs.
pub(crate) fn danger_menu_item(
    glyph: Option<Icon>,
    label: impl Fn() -> String + 'static,
    on_select: impl Fn() + 'static,
) -> MenuItemElement {
    row(base_menu_item())
        .destructive(true)
        .on_select(on_select)
        .text_color(move || theme().destructive)
        .child(slot(glyph.map(|glyph| icon(glyph, IconSize::Md))))
        .child(row_label(label))
}

/// One choice of a set, checked while `checked` (tracked) holds: screen
/// readers hear a radio item, and a check mark fills the row's slot.
pub(crate) fn check_menu_item(
    label: impl Fn() -> String + 'static,
    checked: impl Fn() -> bool + 'static,
    on_select: impl Fn() + 'static,
) -> MenuItemElement {
    let state = Rc::new(checked);
    let marker = Rc::clone(&state);
    row(base_menu_item())
        .role(AccessibilityRole::MenuItemRadio)
        .checked(move || Some(state()))
        .on_select(on_select)
        .text_color(move || theme().popover_foreground)
        .child(slot(dynamic(move || {
            marker().then(|| icon(Icon::Check, IconSize::Md))
        })))
        .child(row_label(label))
}

/// Something the menu turns on and off, checked while `checked` (tracked)
/// holds: the menu stays open, so several can be set in one go.
pub(crate) fn toggle_menu_item(
    label: impl Fn() -> String + 'static,
    checked: impl Fn() -> bool + 'static,
    on_select: impl Fn() + 'static,
) -> MenuItemElement {
    check_menu_item(label, checked, on_select)
        .role(AccessibilityRole::MenuItemCheckbox)
        .close_on_select(false)
}

/// A submenu among a menu's rows: `glyph` and `label` open its `children`,
/// made afresh each time it opens so they see the current tags and state.
pub(crate) fn submenu(
    glyph: Option<Icon>,
    label: impl Fn() -> String + 'static,
    children: impl Fn() -> Vec<AnyElement> + 'static,
) -> SubmenuElement {
    let trigger = row(base_menu_item())
        .text_color(move || theme().popover_foreground)
        .child(slot(glyph.map(|glyph| icon(glyph, IconSize::Md))))
        .child(row_label(label))
        .child(icon(Icon::ChevronRight, IconSize::Sm).text_color(move || theme().muted_foreground));
    let children = Rc::new(children);
    base_submenu().trigger(trigger).child(dynamic(move || {
        let items = children();
        Some(view().children(items).into_element())
    }))
}

/// A hairline between groups of rows.
pub(crate) fn menu_separator() -> MenuSeparatorElement {
    base_menu_separator()
        .h(HAIRLINE)
        .my_1()
        .mx_1()
        .bg(move || theme().border)
}

#[cfg(test)]
mod tests {
    use nsh_base::button;
    use nsh_core::{Size, element::desktop::window as app_window};
    use nsh_engine::{EngineConfig, Root};
    use nsh_testing::Headless;

    use super::*;

    const FIELD: &str = "role:button[From]";
    const IDENTITY: &str = "role:button[Identity]";
    /// The narrow column the triggers sit in.
    const COLUMN: Points = px(240.0);

    #[component]
    fn TriggersFixture() -> impl IntoElement {
        app_window().id("main").content(|| {
            let busy = signal(false);
            view()
                .w(COLUMN)
                .child(
                    menu(
                        dropdown_field_trigger(
                            || SharedString::from("m".repeat(60)),
                            || "From".to_owned(),
                            move || !busy.get(),
                        ),
                        false,
                    )
                    .child(check_menu_item(
                        || "Other sender".to_owned(),
                        || false,
                        || {},
                    )),
                )
                .child(menu(
                    menu_button(ButtonSize::Md, || "n".repeat(60), || "Identity".to_owned()),
                    false,
                ))
                .child(
                    button()
                        .on_press(move || busy.update(|busy| *busy = !*busy))
                        .child(text("Toggle busy")),
                )
        })
    }

    fn triggers() -> Headless {
        triggers_on(Os::MacOs, 0, None)
    }

    /// The triggers on a desktop, with the preferences saved in `data_dir`.
    fn triggers_on(os: Os, version: u16, data_dir: Option<&std::path::Path>) -> Headless {
        let mut config = EngineConfig {
            viewport: Size::new(px(800.0), px(600.0)),
            data_dir: data_dir.map(std::path::Path::to_owned),
            ..EngineConfig::new(Root::of::<TriggersFixture>())
        };
        config.environment.os = os;
        config.environment.os_version = (version, 0);
        config.environment.idiom = Idiom::Desktop;
        let mut app = Headless::start(config).unwrap();
        app.wait_for(FIELD).unwrap();
        app
    }

    /// How opaque the open menu's own fill is, of 255.
    fn menu_fill(mut app: Headless) -> u32 {
        app.press(FIELD).unwrap();
        app.wait_for("text:Other sender").unwrap();
        let style = app.screen().view_style("role:menu").unwrap().unwrap();
        style.background_color.unwrap() & 0xff
    }

    #[test]
    fn a_menu_is_see_through_only_where_its_system_blurs_behind_it() {
        for (os, version, fill) in [
            (Os::MacOs, 27, 204),
            (Os::MacOs, 15, 204),
            (Os::Windows, 10, 245),
            (Os::Linux, 0, 255),
        ] {
            let app = triggers_on(os, version, None);
            assert_eq!(menu_fill(app), fill, "{os:?} {version}");
        }
    }

    #[test]
    fn turning_glass_off_makes_menus_solid() {
        let dir = tempfile::tempdir().unwrap();
        let stored = serde_json::json!({
            "fluxmail.preferences": r#"{"glass":{"enabled":false}}"#,
        });
        std::fs::write(
            dir.path().join("storage.json"),
            serde_json::to_string(&stored).unwrap(),
        )
        .unwrap();
        for version in [15, 27] {
            let app = triggers_on(Os::MacOs, version, Some(dir.path()));
            assert_eq!(menu_fill(app), 255, "macOS {version}");
        }
    }

    #[component]
    fn TouchFixture() -> impl IntoElement {
        view().pt(px(100.0)).pl(px(80.0)).child(
            menu(
                menu_button(
                    ButtonSize::Md,
                    || "Identity".to_owned(),
                    || "Identity".to_owned(),
                ),
                false,
            )
            .child(check_menu_item(
                || "Other sender".to_owned(),
                || false,
                || {},
            )),
        )
    }

    /// An iPhone of `viewport` whose size classes are `width` and `height`,
    /// its sides covered by `side`, with the menu open.
    fn iphone_menu(
        viewport: Size<Points>,
        width: SizeClass,
        height: SizeClass,
        side: Points,
    ) -> Headless {
        let mut config = EngineConfig {
            viewport,
            ..EngineConfig::new(Root::of::<TouchFixture>())
        };
        config.environment.os = Os::Ios;
        config.environment.idiom = Idiom::Phone;
        config.environment.horizontal_size_class = Some(width);
        config.environment.vertical_size_class = Some(height);
        config.environment.safe_area.left = side;
        config.environment.safe_area.right = side;
        let mut app = Headless::start(config).unwrap();
        app.wait_for(IDENTITY).unwrap();
        app.press(IDENTITY).unwrap();
        app.wait_for("text:Other sender").unwrap();
        app
    }

    #[test]
    fn a_foldable_iphones_inner_screen_gives_a_menu_the_popups_surface() {
        let app = iphone_menu(
            Size::new(px(834.0), px(1194.0)),
            SizeClass::Regular,
            SizeClass::Regular,
            px(0.0),
        );
        let popup = app.screen().layout("role:menu").unwrap().unwrap().bounds;
        assert!(popup.size.width >= MENU_MIN_WIDTH, "{popup:?}");
        assert!(popup.size.width < px(834.0), "{popup:?}");
        let style = app.screen().view_style("role:menu").unwrap().unwrap();
        assert!(
            style.border_widths.iter().all(|width| *width > px(0.0)),
            "{:?}",
            style.border_widths
        );
    }

    #[test]
    fn a_menu_docked_on_a_sideways_iphone_clears_the_notch() {
        let notch = px(59.0);
        let app = iphone_menu(
            Size::new(px(844.0), px(390.0)),
            SizeClass::Compact,
            SizeClass::Compact,
            notch,
        );
        let bounds = |selector: &str| app.screen().layout(selector).unwrap().unwrap().bounds;
        let sheet = bounds("role:menu");
        assert_eq!(sheet.origin.x, px(0.0));
        assert_eq!(sheet.size.width, px(844.0));
        let label = bounds("text:Other sender");
        assert!(label.origin.x >= notch, "{label:?}");
        assert!(label.right() <= px(844.0) - notch, "{label:?}");
    }

    #[test]
    fn a_dropdown_field_that_turns_busy_is_disabled_and_opens_nothing() {
        let mut app = triggers();
        assert!(app.screen().enabled(FIELD).unwrap());

        app.press("text:Toggle busy").unwrap();
        assert!(!app.screen().enabled(FIELD).unwrap());
        app.press(FIELD).unwrap_err();
        assert!(!app.screen().matches("text:Other sender").unwrap());

        app.press("text:Toggle busy").unwrap();
        app.press(FIELD).unwrap();
        app.wait_for("text:Other sender").unwrap();
    }

    #[test]
    fn a_long_label_leaves_the_chevron_inside_its_trigger() {
        let app = triggers();
        let edges = |selector: &str| {
            let bounds = app.screen().layout(selector).unwrap().unwrap().bounds;
            (bounds.origin.x.0, bounds.origin.x.0 + bounds.size.width.0)
        };
        for (trigger, letter, widest) in [
            (FIELD, "m", COLUMN.0 + 2.0 * FIELD_TRIGGER_INSET.0),
            (IDENTITY, "n", COLUMN.0),
        ] {
            let (start, end) = edges(trigger);
            assert!(end - start <= widest + 0.5, "{trigger}: {start} to {end}");
            let (_, label_end) = edges(&format!("text:{}", letter.repeat(60)));
            // The chevron and the gap before it.
            assert!(label_end + 16.0 <= end, "{trigger}: {label_end} of {end}");
        }
    }
}
