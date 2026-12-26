//! What frames the app where one column fits (a phone): the bar over a
//! screen, the bars at its foot (the app's places, a message's commands),
//! the button that writes mail and the drawer of mailboxes.
//!
//! Every bar keeps its controls clear of the system's edges itself: the
//! screens under it hide the system's own header.
//!
//! On iOS the bars are the system's: a screen says what its navigation bar
//! holds through its [`BarSlot`], the places are a `UITabBar`, and what else
//! floats is on the system's glass ([`super::glass`]). Content scrolls under
//! them all, as far as [`Bars`] says.

use std::rc::Rc;

use nsh_base::{ButtonElement, SheetEvent, button, sheet, tab, tabs, theme};
use nsh_core::{
    ScrollEdge,
    element::{NavPage, StyleRefinement, header::HeaderItem},
    geometry::Axis,
    mobile::{TabBarItem, tab_bar as system_tab_bar},
    prelude::*,
};

use super::{
    dialog::scrim,
    glass,
    icon::{Icon, IconSize, icon},
    layout::clear_sides,
    menu::menu_trigger_sized,
    motion::{BASE_MS, PRESS_SCALE_ICON, fade_in, settle, swap_in},
    pane::unread_value,
    theme::primary_pressed,
    tokens::{
        DISABLED_OPACITY, GUTTER, HAIRLINE, RING_WIDTH, control_height, surface_radius,
        touch_target,
    },
};
use crate::i18n::tr;

/// The bar over a phone's screen, short of the status bar over it.
const TOP_BAR_HEIGHT: Points = px(52.0);
/// A bar at a phone's foot, short of the home indicator under it.
const BOTTOM_BAR_HEIGHT: Points = px(56.0);
/// The round button that writes mail.
const COMPOSE_BUTTON: Points = px(56.0);
/// How wide the drawer grows, and the share of the screen it leaves.
const DRAWER_WIDTH: Points = px(320.0);
const DRAWER_SHARE: f32 = 0.86;

/// Provided around the screens of the phone's shell: their columns draw
/// their own bars and bring no navigation stack of their own.
#[derive(Debug, Clone, Copy)]
struct PhoneShell;

/// Marks what the current scope makes as screens of the phone's shell.
pub(crate) fn provide_phone_shell() {
    provide_context(PhoneShell);
}

/// Whether the current scope makes a screen of the phone's shell. Read it
/// where the screen is made: the shell is remade when the window's width
/// class changes.
pub(crate) fn in_phone_shell() -> bool {
    use_context::<PhoneShell>().is_some()
}

/// Whether the shell's bars are the system's own, floating over content.
pub(crate) fn native_bars() -> bool {
    glass::native_glass()
}

type Items = Rc<dyn Fn() -> Vec<HeaderItem>>;

/// What a screen puts in the system's navigation bar (each tracked). No
/// line shows for an empty subtitle.
#[derive(Clone)]
pub(crate) struct NativeBar {
    pub(crate) title: Rc<dyn Fn() -> String>,
    pub(crate) subtitle: Option<Rc<dyn Fn() -> String>>,
    pub(crate) leading: Items,
    /// From the screen's edge inwards, as UIKit takes them.
    pub(crate) trailing: Items,
}

/// A bar is the screen's that made it: what it shows is read, not compared.
impl PartialEq for NativeBar {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.title, &other.title)
    }
}

/// Where a screen leaves its [`NativeBar`] for the navigation page around
/// it, which is made before the screen knows what it holds.
#[derive(Clone, Copy)]
pub(crate) struct BarSlot(Signal<Option<NativeBar>>);

impl BarSlot {
    pub(crate) fn provide() -> Self {
        let slot = Self(signal(None));
        provide_context(slot);
        slot
    }

    /// The slot of the page around the current scope: none off iOS, and
    /// outside the shell's stack.
    pub(crate) fn current() -> Option<Self> {
        use_context()
    }

    /// Shows `bar` for as long as the current scope lives.
    pub(crate) fn fill(self, bar: NativeBar) {
        self.0.set(Some(bar.clone()));
        cleanup(move || {
            let mine = self.0.try_get().flatten().is_some_and(|shown| shown == bar);
            if mine {
                self.0.try_set(None);
            }
        });
    }

    /// `page` under the system's bar, clear so that content shows through.
    pub(crate) fn dress(self, page: NavPage) -> NavPage {
        let bar = move || self.0.get();
        let subtitle = move || {
            bar()
                .and_then(|bar| bar.subtitle.as_ref().map(|subtitle| subtitle()))
                .unwrap_or_default()
        };
        page.header_transparent(true)
            .header_shadow_visible(false)
            .header_style_with(|style| style.tint_color(theme().foreground))
            .title(move || bar().map_or_else(String::new, |bar| (bar.title)()))
            .header_left_items(move || bar().map_or_else(Vec::new, |bar| (bar.leading)()))
            .header_right_items(move || bar().map_or_else(Vec::new, |bar| (bar.trailing)()))
            .header_title(
                view()
                    .items_center()
                    .child(
                        text(move || bar().map_or_else(String::new, |bar| (bar.title)()))
                            .truncate()
                            .role(AccessibilityRole::Header)
                            .text_size(px(17.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(move || theme().foreground),
                    )
                    .child(when(
                        move || !subtitle().is_empty(),
                        move || {
                            text(subtitle)
                                .truncate()
                                .text_size(px(11.0))
                                .text_color(move || theme().muted_foreground)
                        },
                    )),
            )
    }
}

/// How much of a screen the floating bars cover at its top and bottom, from
/// the screen's edges, and the scroll views that go under them, the one on
/// show last: a place stays mounted under the one opened over it.
#[derive(Clone, Copy)]
pub(crate) struct Bars {
    pub(crate) top: Signal<f32>,
    pub(crate) bottom: Signal<f32>,
    scrollers: Signal<Vec<ElementRef>>,
}

#[derive(Clone, Copy)]
struct BarsContext(Option<Bars>);

impl Bars {
    pub(crate) fn provide() -> Self {
        let bars = Self {
            top: signal(0.0),
            bottom: signal(0.0),
            scrollers: signal(Vec::new()),
        };
        provide_context(BarsContext(Some(bars)));
        bars
    }

    /// The current scope's screens have no floating bars: a page pushed
    /// over one that has.
    pub(crate) fn provide_none() {
        provide_context(BarsContext(None));
    }

    /// The bars floating over the current scope's screen, if any do.
    pub(crate) fn current() -> Option<Self> {
        use_context::<BarsContext>().and_then(|bars| bars.0)
    }

    /// `scroller` is what passes under the bars for as long as the current
    /// scope lives; then the one before it is again.
    pub(crate) fn hold(self, scroller: ElementRef) {
        self.scrollers.update(|held| held.push(scroller));
        cleanup(move || {
            let Some(mut held) = self.scrollers.try_get() else {
                return;
            };
            // One entry only: a scope remade around the same scroller holds
            // it again before the old scope ends.
            if let Some(at) = held.iter().position(|held| *held == scroller) {
                held.remove(at);
                self.scrollers.try_set(held);
            }
        });
    }

    fn scroller(self) -> Option<ElementRef> {
        self.scrollers.with(|held| held.last().copied())
    }

    /// A bar over the screen's content at `edge`: the system fades what
    /// scrolls under it.
    pub(crate) fn over_edge(self, bar: View, edge: ScrollEdge) -> View {
        bar.scroll_edge_element(move || self.scroller(), edge)
    }
}

/// `scroller` passing under the floating bars, its first and last content
/// clear of them at rest; as it is where none float.
pub(crate) fn under_bars<S: Scrollable>(scroller: S, handle: ElementRef) -> S {
    let Some(bars) = Bars::current() else {
        return scroller;
    };
    bars.hold(handle);
    let insets = move || EdgeInsets {
        top: px(bars.top.get()),
        bottom: px(bars.bottom.get()),
        ..EdgeInsets::default()
    };
    scroller.content_inset(insets).scrollbar_inset(insets)
}

/// [`under_bars`] for a list with [`compose_button`] over its end while
/// `writing` holds: its last row also rests clear of the button.
pub(crate) fn under_compose<S: Scrollable>(
    scroller: S,
    handle: ElementRef,
    writing: impl Fn() -> bool + 'static,
) -> S {
    let bars = Bars::current();
    if let Some(bars) = bars {
        bars.hold(handle);
    }
    let insets = move |clearance: f32| EdgeInsets {
        top: px(bars.map_or(0.0, |bars| bars.top.get())),
        bottom: px(bars.map_or(0.0, |bars| bars.bottom.get()) + clearance),
        ..EdgeInsets::default()
    };
    scroller
        .content_inset(move || insets(if writing() { COMPOSE_CLEARANCE } else { 0.0 }))
        .scrollbar_inset(move || insets(0.0))
}

/// The room a floating bar takes at the foot of the current scope's screen
/// (tracked), for what ends there without scrolling: none where none float.
pub(crate) fn foot_room() -> impl Fn() -> Points + Copy + 'static {
    let bars = Bars::current();
    move || px(bars.map_or(0.0, |bars| bars.bottom.get()))
}

/// The bar over a screen: `leading` (the way back, the drawer), `title` and
/// `trailing` commands.
pub(crate) fn top_bar(
    leading: impl IntoElement,
    title: impl IntoElement,
    trailing: impl IntoElement,
) -> View {
    view().pt_safe_area().child(
        view()
            .flex_row()
            .items_center()
            .gap_1()
            .px_1()
            .min_h(TOP_BAR_HEIGHT)
            .child(leading)
            .child(view().flex_1().min_w(px(0.0)).child(title))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .flex_shrink(0.0)
                    .child(trailing),
            ),
    )
}

/// A screen's title in its bar, over a quieter line saying what it covers.
pub(crate) fn bar_title(
    title: impl IntoReactive<SharedString>,
    subtitle: Option<Rc<dyn Fn() -> String>>,
) -> View {
    view()
        .px_1()
        .child(
            text(title)
                .truncate()
                .role(AccessibilityRole::Header)
                .text_size(px(20.0))
                .font_weight(FontWeight::BOLD)
                .text_color(move || theme().foreground),
        )
        .child(subtitle.map(|subtitle| {
            text(move || subtitle())
                .truncate()
                .text_xs()
                .text_color(move || theme().muted_foreground)
        }))
}

/// The large title of one of the app's places, which has no way back.
pub(crate) fn place_title(title: impl IntoReactive<SharedString>) -> View {
    view().pt_safe_area().child(
        view()
            .min_h(TOP_BAR_HEIGHT)
            .justify_center()
            .px(GUTTER)
            .child(
                text(title)
                    .truncate()
                    .role(AccessibilityRole::Header)
                    .text_size(px(26.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(move || theme().foreground),
            ),
    )
}

/// An icon command of a bar showing `glyph` (tracked: a toggle's new glyph
/// grows in), named `name` for screen readers.
pub(crate) fn bar_button(
    glyph: impl Fn() -> (Icon, Option<AdaptiveColor>) + 'static,
    name: impl Fn() -> String + 'static,
) -> ButtonElement {
    let reduced = reduce_motion();
    settle(button(), reduced)
        .items_center()
        .justify_center()
        .size(touch_target())
        .rounded_full()
        .accessibility_label(move || Some(SharedString::from(name())))
        .active(|s| s.bg(move || theme().secondary))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .disabled_style(|s| s.opacity(DISABLED_OPACITY))
        .when(!reduced, |button| {
            button.active(|s| s.scale(PRESS_SCALE_ICON))
        })
        .child(dynamic(move || {
            let (glyph, tint) = glyph();
            view()
                .when(!reduced, |v| v.bind_motion(&motion().entering(swap_in())))
                .child(
                    icon(glyph, IconSize::Bar)
                        .text_color(move || tint.unwrap_or_else(|| theme().foreground)),
                )
        }))
}

/// What opens a bar's menu of further commands, named `name`.
pub(crate) fn bar_menu_trigger(name: impl Fn() -> String + 'static) -> View {
    menu_trigger_sized(touch_target(), IconSize::Bar, Icon::More, name).rounded_full()
}

/// The gap around a bar that floats at the screen's foot.
const FLOAT_GAP: f32 = 8.0;

/// A bar at the screen's foot. `height` follows how much of the screen it
/// takes over the system's own inset, for the notices that keep above it.
/// Where bars float it is a capsule of glass over the content.
pub(crate) fn bottom_bar(height: Signal<f32>, content: impl IntoElement) -> View {
    if let Some(bars) = Bars::current() {
        let capsule = glass::material(glass::Host::Window)
            .lay(view(), glass::Weight::Mark, || theme().popover)
            .min_h(BOTTOM_BAR_HEIGHT)
            .justify_center()
            .px_2()
            .rounded_full()
            .on_layout(move |bounds: &Bounds<Points>| {
                height.set(bounds.size.height.0 + FLOAT_GAP);
            })
            .child(content);
        let bar = view()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .px(GUTTER)
            .pb_safe_area()
            .pointer_events(PointerEvents::BoxNone)
            .child(capsule);
        return bars.over_edge(bar, ScrollEdge::Bottom);
    }
    view()
        .bg(move || theme().card)
        .border_t(HAIRLINE)
        .border_color(move || theme().border)
        .pb_safe_area()
        .child(
            view()
                .min_h(BOTTOM_BAR_HEIGHT)
                .justify_center()
                .on_layout(move |bounds: &Bounds<Points>| height.set(bounds.size.height.0))
                .child(content),
        )
}

/// One of the app's places in [`tab_bar`].
#[derive(Clone)]
pub(crate) struct Place<T> {
    pub(crate) value: T,
    pub(crate) glyph: Icon,
    /// The SF Symbols iOS's own bar shows, at rest and selected.
    pub(crate) symbols: (&'static str, &'static str),
    pub(crate) label: &'static str,
    pub(crate) count: Option<Rc<dyn Fn() -> u32>>,
}

/// The app's places in the system's tab bar, floating over the screen.
pub(crate) fn native_tab_bar<T: Copy + PartialEq + 'static>(
    bars: Bars,
    height: Signal<f32>,
    places: Vec<Place<T>>,
    selected: impl Fn() -> T + 'static,
    on_select: impl Fn(T) + 'static,
) -> impl IntoElement {
    let values: Vec<T> = places.iter().map(|place| place.value).collect();
    let order = values.clone();
    let bar = system_tab_bar()
        .items(move || {
            places
                .iter()
                .map(|place| {
                    let item = TabBarItem::new(nsh_core::t!(place.label))
                        .icon(place.symbols.0)
                        .selected_icon(place.symbols.1);
                    match place.count.as_ref().map_or(0, |count| count()) {
                        0 => item,
                        count => item.badge(short_count(count)),
                    }
                })
                .collect::<Vec<_>>()
        })
        .selected_index(move || {
            let current = selected();
            order
                .iter()
                .position(|value| *value == current)
                .and_then(|index| u32::try_from(index).ok())
                .unwrap_or_default()
        })
        .on_change(move |index: &u32| {
            if let Some(value) = usize::try_from(*index).ok().and_then(|i| values.get(i)) {
                on_select(*value);
            }
        });
    let bar = view()
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .pointer_events(PointerEvents::BoxNone)
        .on_layout(move |bounds: &Bounds<Points>| height.set(bounds.size.height.0))
        .child(bar);
    bars.over_edge(bar, ScrollEdge::Bottom)
}

fn short_count(count: u32) -> SharedString {
    SharedString::from(if count > 99 {
        "99+".to_owned()
    } else {
        count.to_string()
    })
}

/// The glyph over its label shared by the bars at a screen's foot.
fn stacked<S: Styled>(item: S) -> S {
    item.flex_1()
        .min_w(px(0.0))
        .min_h(BOTTOM_BAR_HEIGHT)
        .items_center()
        .justify_center()
        .gap_1()
}

fn stacked_label(label: impl IntoReactive<SharedString>) -> Text {
    text(label)
        .max_w(percentage(1.0))
        .truncate()
        .text_size(px(11.0))
        .font_weight(FontWeight::MEDIUM)
}

/// The app's places along the screen's foot, exactly one current.
pub(crate) fn tab_bar<T: Copy + PartialEq + 'static>(
    label: &'static str,
    places: Vec<Place<T>>,
    selected: impl Fn() -> T + Copy + 'static,
    on_select: impl Fn(T) + Copy + 'static,
) -> impl IntoElement {
    let reduced = reduce_motion();
    let items = places.into_iter().map(
        move |Place {
                  value,
                  glyph,
                  label,
                  count,
                  ..
              }| {
            let current = move || selected() == value;
            let tint = move || {
                if current() {
                    theme().primary
                } else {
                    theme().muted_foreground
                }
            };
            let heard = count.clone();
            settle(stacked(tab()), reduced)
                .selected(current)
                .on_press(move |_: &()| on_select(value))
                .accessibility_value(move || heard.as_ref().and_then(|count| unread_value(count())))
                .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
                .when(!reduced, |item| item.active(|s| s.scale(PRESS_SCALE_ICON)))
                .child(
                    view()
                        .relative()
                        .child(icon(glyph, IconSize::Bar).text_color(tint))
                        .child(count.map(corner_count)),
                )
                .child(stacked_label(tr(label)).text_color(tint))
        },
    );
    clear_sides(tabs())
        .accessibility_label(move || Some(SharedString::from(nsh_core::t!(label))))
        .orientation(Axis::Horizontal)
        .flex_row()
        .children(items)
}

/// An unread count on a glyph's trailing corner while there is any.
fn corner_count(count: Rc<dyn Fn() -> u32>) -> impl IntoElement {
    let any = Rc::clone(&count);
    when(
        move || any() > 0,
        move || {
            let count = Rc::clone(&count);
            view()
                .absolute()
                .top(px(-5.0))
                .left(px(12.0))
                .min_w(px(17.0))
                .h(px(17.0))
                .px_1()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(move || theme().primary)
                .border(px(1.5))
                .border_color(move || theme().card)
                .accessibility_elements_hidden(true)
                .child(
                    text(move || short_count(count()))
                        .text_size(px(10.0))
                        .tabular_nums()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().primary_foreground),
                )
        },
    )
}

/// What a [`bottom_bar`] says while it has no command to offer.
pub(crate) fn bar_hint(hint: impl IntoReactive<SharedString>) -> Text {
    text(hint)
        .text_sm()
        .text_color(move || theme().muted_foreground)
}

/// A row of commands sharing the width of a [`bottom_bar`].
pub(crate) fn action_row() -> View {
    view().flex_row().items_center().px_1()
}

/// A command of an [`action_row`]: `glyph` over its short `label`, named
/// `name` for screen readers.
pub(crate) fn action_item(
    glyph: Icon,
    label: &'static str,
    danger: bool,
    name: impl Fn() -> String + 'static,
) -> ButtonElement {
    let reduced = reduce_motion();
    let ink = move || {
        if danger {
            theme().destructive
        } else {
            theme().secondary_foreground
        }
    };
    settle(stacked(button()), reduced)
        .rounded(surface_radius)
        .accessibility_label(move || Some(SharedString::from(name())))
        .active(|s| s.bg(move || theme().secondary))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .disabled_style(|s| s.opacity(DISABLED_OPACITY))
        .when(!reduced, |item| item.active(|s| s.scale(PRESS_SCALE_ICON)))
        .child(icon(glyph, IconSize::Bar).text_color(ink))
        .child(stacked_label(tr(label)).text_color(ink))
}

/// How far over the screen's bottom bar a notice stays clear of
/// [`compose_button`].
pub(crate) const COMPOSE_CLEARANCE: f32 = COMPOSE_BUTTON.0 + GUTTER.0;

/// The round button floating over the end of a list that writes new mail,
/// named by the translation of `name`.
pub(crate) fn compose_button(name: &'static str) -> ButtonElement {
    let reduced = reduce_motion();
    let room = foot_room();
    let floats = Bars::current().is_some();
    let button = glass::control(
        settle(button(), reduced),
        || theme().primary,
        || Some(theme().primary),
    );
    button
        .absolute()
        .right(GUTTER)
        .bottom(move || {
            // Over a floating bar the gap is the bar's own.
            room() + if floats { px(FLOAT_GAP) } else { GUTTER }
        })
        .size(COMPOSE_BUTTON)
        .items_center()
        .justify_center()
        .rounded_full()
        .when(!floats, |button| {
            button.shadow_lg().active(|s| s.bg(primary_pressed))
        })
        .accessibility_label(move || Some(SharedString::from(nsh_core::t!(name))))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .when(!reduced, |button| {
            button
                .active(|s| s.scale(PRESS_SCALE_ICON))
                .bind_motion(&motion().entering(swap_in()))
        })
        .child(icon(Icon::Compose, IconSize::Bar).text_color(move || theme().primary_foreground))
}

/// The panel sliding in from the leading edge over a dimmed screen while
/// `open` holds. Back, Escape and a press beside it run `on_close`. Its
/// `content` is made on each opening.
pub(crate) fn drawer(
    name: &'static str,
    open: impl Fn() -> bool + 'static,
    on_close: impl Fn() + 'static,
    content: impl Fn() -> AnyElement + 'static,
) -> impl IntoElement {
    let material = glass::material(glass::Host::Window);
    sheet()
        .side(Placement::Left)
        .open(move || Some(open()))
        .on_open_change(move |event: &SheetEvent| {
            if let SheetEvent::OpenChange(false, _) = event {
                on_close();
            }
        })
        .accessibility_label(move || Some(SharedString::from(nsh_core::t!(name))))
        .backdrop_style(|s: StyleRefinement| s.bg(scrim))
        .popup_style(move |s: StyleRefinement| {
            let panel = material
                .lay(s, glass::Weight::Panel, || theme().sidebar)
                .w(move || {
                    let widest = DRAWER_WIDTH + safe_area().left;
                    px((window().width.0 * DRAWER_SHARE).min(widest.0))
                });
            if native_bars() {
                panel.rounded_r(px(32.0)).overflow_hidden()
            } else {
                panel.shadow_lg()
            }
        })
        .child(
            glass::veil(view(), || theme().sidebar)
                .flex_1()
                .min_h(px(0.0))
                .child(dynamic(move || Some(untracked(&content)))),
        )
}

/// The tile an account's mark sits on in [`account_strip`], and the width
/// its name runs under it.
const ACCOUNT_TILE: Points = px(46.0);
const ACCOUNT_WIDTH: Points = px(68.0);
/// An account's mark on its tile.
pub(crate) const ACCOUNT_MARK: Points = px(24.0);

/// The accounts across the head of the drawer, scrolling past its edge.
pub(crate) fn account_strip(accounts: impl IntoElement) -> impl IntoElement {
    scroll().horizontal().flex_shrink(0.0).flex_grow(0.0).child(
        view()
            .flex_row()
            .items_start()
            .gap_1()
            .px_2()
            .pb_2()
            .child(accounts),
    )
}

/// An account (or all of them) of an [`account_strip`]: its `mark` over its
/// short `label`, named `name` for screen readers, ringed while `selected`
/// and with its unread count on the corner.
pub(crate) fn account_tile(
    mark: impl IntoElement,
    label: impl IntoReactive<SharedString>,
    name: impl Fn() -> String + 'static,
    selected: impl Fn() -> bool + Copy + 'static,
    unread: impl Fn() -> u32 + Copy + 'static,
) -> ButtonElement {
    let reduced = reduce_motion();
    let tile = settle(view(), reduced)
        .relative()
        .size(ACCOUNT_TILE)
        .items_center()
        .justify_center()
        .rounded(px(ACCOUNT_TILE.0 / 3.5))
        .bg(move || theme().card)
        .border(px(1.5))
        .border_color(move || {
            if selected() {
                theme().primary
            } else {
                theme().border
            }
        })
        .child(mark)
        .child(tile_count(unread));
    settle(button(), reduced)
        .w(ACCOUNT_WIDTH)
        .items_center()
        .gap_1p5()
        .py_1()
        .rounded(surface_radius)
        .selected(selected)
        .accessibility_label(move || Some(SharedString::from(name())))
        .accessibility_value(move || unread_value(unread()))
        .active(|s| s.bg(move || theme().sidebar_accent))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .when(!reduced, |item| item.active(|s| s.scale(PRESS_SCALE_ICON)))
        .child(tile)
        .child(stacked_label(label).text_color(move || {
            if selected() {
                theme().primary
            } else {
                theme().muted_foreground
            }
        }))
}

fn tile_count(unread: impl Fn() -> u32 + Copy + 'static) -> impl IntoElement {
    view()
        .absolute()
        .top(px(-1.0))
        .left(px(ACCOUNT_TILE.0 - 24.0))
        .child(corner_count(Rc::new(unread)))
}

/// One of the app's places taking another's: it fades in where that was.
pub(crate) fn place_body(content: impl IntoElement) -> View {
    let reduced = reduce_motion();
    clear_sides(view())
        .flex_1()
        .min_h(px(0.0))
        .when(!reduced, |body| {
            body.bind_motion(&motion().entering(fade_in(BASE_MS)))
        })
        .child(content)
}

/// The least height of a phone bar's text button.
pub(crate) fn bar_text_button(label: impl IntoReactive<SharedString>) -> ButtonElement {
    settle(button(), reduce_motion())
        .items_center()
        .justify_center()
        .min_h(control_height())
        .px_3()
        .rounded_full()
        .active(|s| s.bg(move || theme().secondary))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .disabled_style(|s| s.opacity(DISABLED_OPACITY))
        .child(
            text(label)
                .text_size(px(15.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().primary),
        )
}

#[cfg(test)]
mod tests {
    use nsh_core::{
        Size,
        platform::{Idiom, Os},
    };
    use nsh_engine::{EngineConfig, Root};
    use nsh_testing::Headless;

    use super::*;

    #[component]
    fn PlacesFixture() -> impl IntoElement {
        let bars = Bars::provide();
        let settings = signal(false);
        let mail = element_ref();
        view()
            .flex_1()
            .child(text(move || {
                if bars.scroller() == Some(mail) {
                    "Mail fades"
                } else {
                    "Settings fades"
                }
            }))
            .child(
                button()
                    .on_press(move || settings.update(|open| *open = !*open))
                    .child(text("Switch place")),
            )
            .child(under_bars(scroll().element_ref(&mail), mail))
            .child(when(settings, || {
                let page = element_ref();
                under_bars(scroll().element_ref(&page), page)
            }))
    }

    #[test]
    fn leaving_a_place_gives_the_bars_their_scroller_back() {
        let mut config = EngineConfig {
            viewport: Size::new(px(390.0), px(844.0)),
            ..EngineConfig::new(Root::of::<PlacesFixture>())
        };
        config.environment.os = Os::Ios;
        config.environment.idiom = Idiom::Phone;
        let mut app = Headless::start(config).unwrap();
        app.wait_for("text:Mail fades").unwrap();

        app.press("text:Switch place").unwrap();
        app.wait_for("text:Settings fades").unwrap();

        app.press("text:Switch place").unwrap();
        app.wait_for("text:Mail fades").unwrap();
    }
}
