//! The desktop reading pane as a grid of panes, as an editor splits its
//! groups: a tree of splits, each laying its children side by side or
//! stacked, the person dragging the seams between them. A pane opens at an
//! edge of another while both keep their least size there; one pane can
//! fill the grid for a while, the others kept as they were behind it.

use nsh_base::{resize_handle, theme};
use nsh_core::{
    AccessibilityActionDef, AccessibilityValue,
    element::{LayoutCurve, LayoutTransition, StyleRefinement},
    geometry::Axis,
    prelude::*,
};

use super::{
    columns::{HANDLE_THUMB_CLASS, RESIZE_STEP, nudge_by_keys},
    layout::while_laid_out,
    motion::{BASE_MS, fade_in, settle},
    tokens::RING_WIDTH,
};

/// What tells one pane of the grid from the others.
pub(crate) type PaneKey = u32;

/// The least width a pane keeps where the grid has the room: the reader's
/// toolbar on two lines and a readable column of text.
const PANE_MIN_WIDTH: Points = px(240.0);
/// The least height a pane keeps where the grid has the room: the
/// toolbar and the envelope's first lines.
const PANE_MIN_HEIGHT: Points = px(200.0);

/// The grip of a seam between stacked panes, lying across it.
const HANDLE_THUMB_CLASS_STACKED: &str = "w-8 h-1 rounded-full bg-muted-foreground opacity-0 group-hover:opacity-60 group-active:opacity-100";

/// An edge of a pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

impl Edge {
    /// Whether a pane at this edge stacks above or below the other.
    fn stacked(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }

    /// Whether a pane at this edge comes first: the left or the top one.
    fn leads(self) -> bool {
        matches!(self, Self::Left | Self::Top)
    }
}

/// A part of the grid, in points from its top left corner.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct PaneRect {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
}

impl PaneRect {
    /// The whole of a grid `size` large.
    pub(crate) fn of(size: Size<Points>) -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            width: size.width.0,
            height: size.height.0,
        }
    }

    /// How long it is across its stacked panes (`stacked`), else across
    /// its side by side ones.
    fn extent(self, stacked: bool) -> f32 {
        if stacked { self.height } else { self.width }
    }

    fn contains(self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height
    }

    /// The half of it at `edge`.
    pub(crate) fn half(self, edge: Edge) -> Self {
        let (width, height) = (self.width / 2.0, self.height / 2.0);
        match edge {
            Edge::Left => Self { width, ..self },
            Edge::Right => Self {
                x: self.x + width,
                width,
                ..self
            },
            Edge::Top => Self { height, ..self },
            Edge::Bottom => Self {
                y: self.y + height,
                height,
                ..self
            },
        }
    }
}

/// Where in a pane a drop goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Zone {
    /// In place of the pane's content.
    Center,
    /// Into a new pane at that edge of it.
    Edge(Edge),
}

/// How far into a pane from an edge, as a share of its width or height, a
/// drop opens a pane at that edge rather than in place.
const EDGE_BAND: f32 = 0.25;

/// Where a drop at `x`, `y` (points) in the pane at `rect` goes: the
/// nearest edge within [`EDGE_BAND`] of it, else in place.
pub(crate) fn zone_at(rect: PaneRect, x: f32, y: f32) -> Zone {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return Zone::Center;
    }
    let (u, v) = ((x - rect.x) / rect.width, (y - rect.y) / rect.height);
    let edges = [
        (u, Edge::Left),
        (1.0 - u, Edge::Right),
        (v, Edge::Top),
        (1.0 - v, Edge::Bottom),
    ];
    match edges.into_iter().min_by(|a, b| a.0.total_cmp(&b.0)) {
        Some((distance, edge)) if distance < EDGE_BAND => Zone::Edge(edge),
        _ => Zone::Center,
    }
}

/// A seam between two neighbouring children of the split at `path`
/// (child indices from the root): after child `index`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Seam {
    path: Vec<usize>,
    index: usize,
    stacked: bool,
}

/// The layout of the grid: a pane, or a split of children each taking
/// its weight's share of it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Node {
    Pane(PaneKey),
    Split {
        stacked: bool,
        children: Vec<(Node, f32)>,
    },
}

/// How a split shares its room out among its children.
#[derive(Clone, Copy)]
enum Shares {
    /// Points per weight, and no child under its least length.
    Weighted(f32),
    /// Too little room for that: this share of its least length each.
    Squeezed(f32),
}

impl Shares {
    fn of(stacked: bool, children: &[(Node, f32)], extent: f32) -> Self {
        let least: f32 = children
            .iter()
            .map(|(child, _)| child.least_extent(stacked))
            .sum();
        if least > extent {
            return Self::Squeezed(extent / least);
        }
        // Raising a child to its least length takes room from the others,
        // which can bring another one under its own.
        let mut scale = f32::INFINITY;
        for _ in 0..=children.len() {
            let (mut room, mut weights) = (extent, 0.0);
            for (child, weight) in children {
                let least = child.least_extent(stacked);
                if weight * scale < least {
                    room -= least;
                } else {
                    weights += weight;
                }
            }
            let next = if weights > 0.0 { room / weights } else { 0.0 };
            if next >= scale {
                break;
            }
            scale = next;
        }
        Self::Weighted(scale)
    }

    fn length(self, stacked: bool, child: &Node, weight: f32) -> f32 {
        let least = child.least_extent(stacked);
        match self {
            Self::Weighted(scale) => (weight * scale).max(least),
            Self::Squeezed(share) => least * share,
        }
    }
}

/// The rects of `children` of a split along `stacked` within `area`: by
/// weight, each at least its least length where the area has the room.
fn parts(
    stacked: bool,
    children: &[(Node, f32)],
    area: PaneRect,
) -> impl Iterator<Item = (&Node, PaneRect)> {
    let shares = Shares::of(stacked, children, area.extent(stacked));
    let mut offset = 0.0;
    children.iter().map(move |(child, weight)| {
        let length = shares.length(stacked, child, *weight);
        let rect = if stacked {
            PaneRect {
                y: area.y + offset,
                height: length,
                ..area
            }
        } else {
            PaneRect {
                x: area.x + offset,
                width: length,
                ..area
            }
        };
        offset += length;
        (child, rect)
    })
}

/// The least width and height of a pane in a grid.
fn least(stacked: bool) -> f32 {
    if stacked {
        PANE_MIN_HEIGHT.0
    } else {
        PANE_MIN_WIDTH.0
    }
}

impl Node {
    fn is_pane(&self, key: PaneKey) -> bool {
        matches!(self, Self::Pane(own) if *own == key)
    }

    /// Where pane `key` lies within `area`.
    pub(crate) fn rect_of(&self, key: PaneKey, area: PaneRect) -> Option<PaneRect> {
        match self {
            Self::Pane(own) => (*own == key).then_some(area),
            Self::Split { stacked, children } => {
                parts(*stacked, children, area).find_map(|(child, rect)| child.rect_of(key, rect))
            }
        }
    }

    /// The pane under `x`, `y` within `area`, and where it lies.
    pub(crate) fn pane_at(&self, area: PaneRect, x: f32, y: f32) -> Option<(PaneKey, PaneRect)> {
        match self {
            Self::Pane(key) => area.contains(x, y).then_some((*key, area)),
            Self::Split { stacked, children } => {
                parts(*stacked, children, area).find_map(|(child, rect)| child.pane_at(rect, x, y))
            }
        }
    }

    /// Whether a pane opening at `edge` of pane `target` leaves both at
    /// least their least size within `area`.
    pub(crate) fn fits(&self, target: PaneKey, edge: Edge, area: PaneRect) -> bool {
        let stacked = edge.stacked();
        self.rect_of(target, area)
            .is_some_and(|rect| rect.extent(stacked) >= least(stacked) * 2.0)
    }

    /// The least length along `stacked` this node keeps.
    fn least_extent(&self, stacked: bool) -> f32 {
        match self {
            Self::Pane(_) => least(stacked),
            Self::Split {
                stacked: own,
                children,
            } => {
                let lengths = children
                    .iter()
                    .map(|(child, _)| child.least_extent(stacked));
                if *own == stacked {
                    lengths.sum()
                } else {
                    lengths.fold(0.0, f32::max)
                }
            }
        }
    }

    /// The same layout with every weight even: what tells a move from a
    /// resize.
    pub(crate) fn outline(&self) -> Self {
        match self {
            Self::Pane(key) => Self::Pane(*key),
            Self::Split { stacked, children } => Self::Split {
                stacked: *stacked,
                children: children
                    .iter()
                    .map(|(child, _)| (child.outline(), 1.0))
                    .collect(),
            },
        }
    }

    /// Opens pane `new` at `edge` of pane `target`, the two sharing what
    /// `target` took. False where no pane is `target`.
    pub(crate) fn insert(&mut self, target: PaneKey, edge: Edge, new: PaneKey) -> bool {
        let stacked = edge.stacked();
        let pair = |weight: f32| {
            let (first, second) = if edge.leads() {
                (new, target)
            } else {
                (target, new)
            };
            [(Self::Pane(first), weight), (Self::Pane(second), weight)]
        };
        match self {
            Self::Pane(own) if *own == target => {
                *self = Self::Split {
                    stacked,
                    children: pair(1.0).into(),
                };
                true
            }
            Self::Pane(_) => false,
            Self::Split {
                stacked: own,
                children,
            } => {
                if *own == stacked
                    && let Some(index) =
                        children.iter().position(|(child, _)| child.is_pane(target))
                {
                    let weight = children.get(index).map_or(1.0, |(_, weight)| *weight / 2.0);
                    children.splice(index..=index, pair(weight));
                    return true;
                }
                children
                    .iter_mut()
                    .any(|(child, _)| child.insert(target, edge, new))
            }
        }
    }

    /// Takes pane `key` out, its neighbours sharing its room. The last
    /// pane stays. False where no pane is `key`.
    pub(crate) fn remove(&mut self, key: PaneKey) -> bool {
        let Self::Split { children, .. } = self else {
            return false;
        };
        if let Some(index) = children.iter().position(|(child, _)| child.is_pane(key)) {
            children.remove(index);
            self.normalize();
            return true;
        }
        let removed = children.iter_mut().any(|(child, _)| child.remove(key));
        if removed {
            self.normalize();
        }
        removed
    }

    /// Moves pane `key` to `edge` of pane `target`.
    pub(crate) fn move_pane(&mut self, key: PaneKey, target: PaneKey, edge: Edge) -> bool {
        if key == target || self.rect_of(target, PaneRect::default()).is_none() {
            return false;
        }
        if !self.remove(key) {
            return false;
        }
        let moved = self.insert(target, edge, key);
        self.normalize();
        moved
    }

    /// Panes `a` and `b` trade places.
    pub(crate) fn swap(&mut self, a: PaneKey, b: PaneKey) {
        match self {
            Self::Pane(key) if *key == a => *key = b,
            Self::Pane(key) if *key == b => *key = a,
            Self::Pane(_) => {}
            Self::Split { children, .. } => {
                for (child, _) in children {
                    child.swap(a, b);
                }
            }
        }
    }

    /// Whether the split holding pane `key` stacks its children; none for
    /// the only pane.
    pub(crate) fn stacked_around(&self, key: PaneKey) -> Option<bool> {
        let Self::Split { stacked, children } = self else {
            return None;
        };
        if children.iter().any(|(child, _)| child.is_pane(key)) {
            return Some(*stacked);
        }
        children
            .iter()
            .find_map(|(child, _)| child.stacked_around(key))
    }

    /// The split holding pane `key` turns a quarter: side by side becomes
    /// stacked and back.
    pub(crate) fn turn(&mut self, key: PaneKey) {
        fn flip(node: &mut Node, key: PaneKey) -> bool {
            let Node::Split { stacked, children } = node else {
                return false;
            };
            if children.iter().any(|(child, _)| child.is_pane(key)) {
                *stacked = !*stacked;
                return true;
            }
            children.iter_mut().any(|(child, _)| flip(child, key))
        }
        if flip(self, key) {
            self.normalize();
        }
    }

    /// A split of one child becomes that child, and a split inside one
    /// along the same axis gives its children to it, keeping their room.
    fn normalize(&mut self) {
        let Self::Split { stacked, children } = self else {
            return;
        };
        let stacked = *stacked;
        let children = std::mem::take(children);
        let mut flat = Vec::with_capacity(children.len());
        for (mut child, weight) in children {
            child.normalize();
            match child {
                Self::Split {
                    stacked: inner,
                    children: grandchildren,
                } if inner == stacked => {
                    let total: f32 = grandchildren.iter().map(|(_, weight)| weight).sum();
                    flat.extend(grandchildren.into_iter().map(|(grandchild, share)| {
                        (
                            grandchild,
                            if total > 0.0 {
                                weight * share / total
                            } else {
                                weight
                            },
                        )
                    }));
                }
                child => flat.push((child, weight)),
            }
        }
        *self = if flat.len() == 1
            && let Some((only, _)) = flat.pop()
        {
            only
        } else {
            Self::Split {
                stacked,
                children: flat,
            }
        };
    }

    /// The seams between the children of every split.
    pub(crate) fn seams(&self) -> Vec<Seam> {
        fn collect(node: &Node, path: &mut Vec<usize>, out: &mut Vec<Seam>) {
            let Node::Split { stacked, children } = node else {
                return;
            };
            out.extend((1..children.len()).map(|after| Seam {
                path: path.clone(),
                index: after - 1,
                stacked: *stacked,
            }));
            for (index, (child, _)) in children.iter().enumerate() {
                path.push(index);
                collect(child, path, out);
                path.pop();
            }
        }
        let mut out = Vec::new();
        collect(self, &mut Vec::new(), &mut out);
        out
    }

    /// The node at `path` and where it lies within `area`.
    fn at(&self, path: &[usize], area: PaneRect) -> Option<(&Self, PaneRect)> {
        let Some((first, rest)) = path.split_first() else {
            return Some((self, area));
        };
        let Self::Split { stacked, children } = self else {
            return None;
        };
        let (child, rect) = parts(*stacked, children, area).nth(*first)?;
        child.at(rest, rect)
    }

    fn at_mut(&mut self, path: &[usize]) -> Option<&mut Self> {
        let Some((first, rest)) = path.split_first() else {
            return Some(self);
        };
        let Self::Split { children, .. } = self else {
            return None;
        };
        children.get_mut(*first)?.0.at_mut(rest)
    }

    /// The line `seam` runs along and the size of the adjacent pane it
    /// adjusts, not its offset from the outer grid's origin.
    fn seam_line(&self, seam: &Seam, area: PaneRect) -> Option<(PaneRect, f32)> {
        let (node, rect) = self.at(&seam.path, area)?;
        let Self::Split { stacked, children } = node else {
            return None;
        };
        let (_, before) = parts(*stacked, children, rect).nth(seam.index)?;
        let line = if *stacked {
            PaneRect {
                y: before.y + before.height,
                height: 0.0,
                ..rect
            }
        } else {
            PaneRect {
                x: before.x + before.width,
                width: 0.0,
                ..rect
            }
        };
        Some((line, before.extent(*stacked)))
    }

    /// Moves `seam` `delta` points right or down within `area`, the two
    /// children beside it keeping their least length. The lengths shown
    /// become the weights, unless the seam stays where it is.
    pub(crate) fn resize(&mut self, seam: &Seam, delta: f32, area: PaneRect) {
        let Some((Self::Split { stacked, children }, rect)) = self.at(&seam.path, area) else {
            return;
        };
        let stacked = *stacked;
        let mut lengths: Vec<f32> = parts(stacked, children, rect)
            .map(|(_, rect)| rect.extent(stacked))
            .collect();
        let (Some((first, _)), Some((second, _)), Some(&a), Some(&b)) = (
            children.get(seam.index),
            children.get(seam.index + 1),
            lengths.get(seam.index),
            lengths.get(seam.index + 1),
        ) else {
            return;
        };
        let low = first.least_extent(stacked);
        let high = a + b - second.least_extent(stacked);
        if low > high {
            return;
        }
        let length = (a + delta).clamp(low, high);
        if length == a {
            return;
        }
        if let Some(first) = lengths.get_mut(seam.index) {
            *first = length;
        }
        if let Some(second) = lengths.get_mut(seam.index + 1) {
            *second = a + b - length;
        }
        if let Some(Self::Split { children, .. }) = self.at_mut(&seam.path) {
            for ((_, weight), length) in children.iter_mut().zip(lengths) {
                *weight = length;
            }
        }
    }
}

/// The grid: one of `panes` (tracked) per pane of `layout` (tracked), its
/// key `key`, made by `pane` and lying where the layout puts it within the
/// grid's `size` (set as it lays out). While `maximized` (tracked) names
/// one it fills the grid, the others hidden behind it as they were. The
/// panes animate to their places as the layout changes, but for a seam
/// the person drags.
pub(crate) fn pane_grid<T: Clone + PartialEq + 'static>(
    layout: Signal<Node>,
    maximized: Signal<Option<PaneKey>>,
    size: Signal<Size<Points>>,
    panes: impl Fn() -> Vec<T> + 'static,
    key: impl Fn(&T) -> PaneKey + Copy + 'static,
    pane: impl Fn(ReadSignal<T>) -> AnyElement + 'static,
) -> View {
    let reduced = reduce_motion();
    let grid_ref = element_ref();
    let outline = computed(move || (layout.with(Node::outline), maximized.get()));
    let shown = stored(outline.get_untracked());
    effect(move || {
        let now = outline.get();
        if shown.replace(now.clone()) != now && !reduced {
            grid_ref.animate_layout(LayoutTransition::new(LayoutCurve::EaseInEaseOut, BASE_MS));
        }
    });
    let area = move || PaneRect::of(size.get());
    let panes = each(
        panes,
        move |item: &T| key(item),
        move |item, _| {
            let own = key(&item.get_untracked());
            let hidden = move || maximized.get().is_some_and(|top| top != own);
            let rect = computed(move || match maximized.get() {
                Some(top) if top == own => area(),
                _ => layout
                    .with(|layout| layout.rect_of(own, area()))
                    .unwrap_or_default(),
            });
            view()
                .absolute()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .left(move || px(rect.get().x))
                .top(move || px(rect.get().y))
                .w(move || px(rect.get().width))
                .h(move || px(rect.get().height))
                // Visibility, not opacity: the entrance motion animates
                // opacity too, and a hidden pane stays hidden whatever it
                // does. The pane filling the grid lies over the others.
                .style_with(move |s| if hidden() { s.invisible() } else { s })
                .z_index(move || i32::from(maximized.get() == Some(own)))
                .accessibility_elements_hidden(hidden)
                .when(!reduced, |view| {
                    view.bind_motion(&motion().entering(fade_in(BASE_MS)))
                })
                .child(pane(item))
        },
    );
    let seams = each(
        move || {
            if maximized.get().is_some() {
                Vec::new()
            } else {
                layout.with(Node::seams)
            }
        },
        Seam::clone,
        move |seam, _| seam_handle(layout, size, seam.get_untracked(), reduced),
    );
    view()
        .test_id("reader-split")
        .element_ref(&grid_ref)
        .relative()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .on_layout(while_laid_out(move |bounds| size.set(bounds.size)))
        .child(panes)
        .child(seams)
}

/// The handle on `seam` of `layout` in a grid `size` large: dragging it
/// moves the seam.
fn seam_handle(
    layout: Signal<Node>,
    size: Signal<Size<Points>>,
    seam: Seam,
    reduced: bool,
) -> View {
    let stacked = seam.stacked;
    let seam = stored(seam);
    let geometry = computed(move || {
        let area = PaneRect::of(size.get());
        layout
            .with(|layout| seam.with(|seam| layout.seam_line(seam, area)))
            .unwrap_or_default()
    });
    let nudge = move |delta| {
        let area = PaneRect::of(size.get_untracked());
        layout.update(|layout| seam.with(|seam| layout.resize(seam, delta, area)));
    };
    // The layout a drag started from.
    let start = stored(None::<Node>);
    let follow = move |offset: Points| {
        if let Some(mut next) = start.get() {
            seam.with(|seam| next.resize(seam, offset.0, PaneRect::of(size.get_untracked())));
            layout.set(next);
        }
    };
    let action = |name: &str| AccessibilityActionDef {
        name: name.into(),
        label: None,
    };
    let handle = resize_handle()
        .focusable(true)
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .axis(if stacked {
            Axis::Vertical
        } else {
            Axis::Horizontal
        })
        .thumb_class(Some(SharedString::from(if stacked {
            HANDLE_THUMB_CLASS_STACKED
        } else {
            HANDLE_THUMB_CLASS
        })))
        .thumb_style(move |s: StyleRefinement| settle(s, reduced))
        .accessibility_label(move || Some(SharedString::from(nsh_core::t!("mail.split.width"))))
        .accessibility_value(move || {
            let size = geometry.get().1.round();
            let label = if stacked {
                "mail.split.top_height"
            } else {
                "mail.split.left_width"
            };
            Some(AccessibilityValue {
                now: Some(size),
                text: Some(nsh_core::t!(label, size = size).into()),
                ..AccessibilityValue::default()
            })
        })
        .accessibility_actions(vec![action("increment"), action("decrement")])
        .on_accessibility_action(move |name: &str| match name {
            "increment" => nudge(RESIZE_STEP),
            "decrement" => nudge(-RESIZE_STEP),
            _ => {}
        })
        .on_drag_start(move || {
            start.replace(Some(layout.get_untracked()));
        })
        .on_drag_move(move |offset: &Points| follow(*offset))
        .on_drag_end(move |offset: &Points| {
            follow(*offset);
            start.replace(None);
        })
        .child(if stacked {
            view().h(px(1.0))
        } else {
            view().w(px(1.0))
        });
    let seam_ref = element_ref();
    nudge_by_keys(seam_ref, stacked, nudge);
    view()
        .absolute()
        .pointer_events(PointerEvents::BoxNone)
        .left(move || px(geometry.get().0.x))
        .top(move || px(geometry.get().0.y))
        .w(move || px(geometry.get().0.width))
        .h(move || px(geometry.get().0.height))
        .element_ref(&seam_ref)
        .child(handle)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: PaneRect = PaneRect {
        x: 0.0,
        y: 0.0,
        width: 900.0,
        height: 800.0,
    };

    fn keys(node: &Node, area: PaneRect) -> Vec<(PaneKey, PaneRect)> {
        let mut out = Vec::new();
        for key in 0..8 {
            if let Some(rect) = node.rect_of(key, area) {
                out.push((key, rect));
            }
        }
        out
    }

    #[test]
    fn panes_open_beside_each_other_while_they_fit() {
        let mut grid = Node::Pane(0);
        assert!(grid.fits(0, Edge::Right, AREA));
        assert!(grid.insert(0, Edge::Right, 1));
        // 450 wide each: another column would leave 225, under the least.
        assert!(!grid.fits(0, Edge::Right, AREA));
        assert!(!grid.fits(1, Edge::Left, AREA));
        // Stacking still fits: 800 high, then 400.
        assert!(grid.fits(1, Edge::Bottom, AREA));
        assert!(grid.insert(1, Edge::Bottom, 2));
        assert_eq!(
            grid.rect_of(2, AREA),
            Some(PaneRect {
                x: 450.0,
                y: 400.0,
                width: 450.0,
                height: 400.0,
            })
        );
        assert!(grid.fits(2, Edge::Top, AREA));
        assert!(grid.insert(2, Edge::Top, 3));
        assert_eq!(
            grid.rect_of(3, AREA),
            Some(PaneRect {
                x: 450.0,
                y: 400.0,
                width: 450.0,
                height: 200.0,
            })
        );
        assert!(!grid.fits(3, Edge::Bottom, AREA));
    }

    #[test]
    fn removing_a_pane_gives_its_room_back_and_collapses_splits() {
        let mut grid = Node::Pane(0);
        grid.insert(0, Edge::Right, 1);
        grid.insert(1, Edge::Bottom, 2);
        assert!(grid.remove(2));
        assert_eq!(grid.seams().len(), 1);
        assert_eq!(
            grid.rect_of(1, AREA),
            Some(PaneRect {
                x: 450.0,
                width: 450.0,
                ..AREA
            })
        );
        assert!(grid.remove(1));
        assert_eq!(grid, Node::Pane(0));
        assert!(!grid.remove(0), "the last pane stays");
    }

    #[test]
    fn a_moved_pane_takes_the_edge_it_went_to() {
        let mut grid = Node::Pane(0);
        grid.insert(0, Edge::Right, 1);
        grid.insert(1, Edge::Bottom, 2);
        assert!(grid.move_pane(2, 0, Edge::Top));
        assert_eq!(
            keys(&grid, AREA),
            vec![
                (
                    0,
                    PaneRect {
                        y: 400.0,
                        width: 450.0,
                        height: 400.0,
                        ..AREA
                    }
                ),
                (
                    1,
                    PaneRect {
                        x: 450.0,
                        width: 450.0,
                        ..AREA
                    }
                ),
                (
                    2,
                    PaneRect {
                        width: 450.0,
                        height: 400.0,
                        ..AREA
                    }
                ),
            ]
        );
        assert!(!grid.move_pane(2, 2, Edge::Left), "not onto itself");
        grid.swap(0, 1);
        assert_eq!(grid.rect_of(0, AREA).map(|rect| rect.x), Some(450.0));
    }

    #[test]
    fn turning_a_split_flattens_into_its_parent() {
        let mut grid = Node::Pane(0);
        grid.insert(0, Edge::Right, 1);
        grid.insert(1, Edge::Bottom, 2);
        assert_eq!(grid.stacked_around(2), Some(true));
        grid.turn(2);
        assert_eq!(grid.stacked_around(2), Some(false));
        assert_eq!(grid.seams().len(), 2, "three side by side");
        // Each has half the room of the first, but no less than its least.
        let widths: Vec<f32> = keys(&grid, AREA)
            .into_iter()
            .map(|(_, rect)| rect.width.round())
            .collect();
        assert_eq!(widths, [420.0, PANE_MIN_WIDTH.0, PANE_MIN_WIDTH.0]);
    }

    #[test]
    fn a_seam_moves_as_far_as_both_sides_keep_their_least() {
        let mut grid = Node::Pane(0);
        grid.insert(0, Edge::Right, 1);
        let seam = grid.seams().pop().unwrap();
        assert_eq!(
            grid.seam_line(&seam, AREA),
            Some((
                PaneRect {
                    x: 450.0,
                    width: 0.0,
                    ..AREA
                },
                450.0
            ))
        );
        grid.resize(&seam, 100.0, AREA);
        assert_eq!(grid.rect_of(0, AREA).map(|rect| rect.width), Some(550.0));
        grid.resize(&seam, 1000.0, AREA);
        let width = grid.rect_of(1, AREA).map_or(0.0, |rect| rect.width);
        assert!((width - PANE_MIN_WIDTH.0).abs() < 0.01, "{width}");
    }

    #[test]
    fn panes_keep_their_least_size_as_the_grid_narrows_and_grow_back() {
        let widths = |grid: &Node, area: PaneRect| -> Vec<f32> {
            keys(grid, area)
                .into_iter()
                .map(|(_, rect)| rect.width.round())
                .collect()
        };
        let wide = PaneRect {
            width: 1076.0,
            ..AREA
        };
        let narrow = PaneRect {
            width: 828.0,
            ..AREA
        };
        let mut grid = Node::Pane(0);
        grid.insert(0, Edge::Right, 1);
        let seam = grid.seams().pop().unwrap();
        grid.resize(&seam, 1000.0, wide);
        assert_eq!(widths(&grid, wide), [836.0, 240.0]);
        assert_eq!(widths(&grid, narrow), [588.0, 240.0]);
        // A press that moves nothing keeps the wide proportions.
        grid.resize(&seam, 0.0, narrow);
        assert_eq!(widths(&grid, wide), [836.0, 240.0]);
        // The seam goes on from where it shows.
        grid.resize(&seam, -100.0, narrow);
        assert_eq!(widths(&grid, narrow), [488.0, 340.0]);

        // A split inside keeps room for each of its panes, stacked or not.
        let mut grid = Node::Split {
            stacked: false,
            children: vec![
                (Node::Pane(0), 900.0),
                (
                    Node::Split {
                        stacked: true,
                        children: vec![(Node::Pane(1), 700.0), (Node::Pane(2), 100.0)],
                    },
                    100.0,
                ),
            ],
        };
        assert_eq!(widths(&grid, narrow), [588.0, 240.0, 240.0]);
        assert_eq!(
            grid.rect_of(2, narrow).map(|rect| rect.height.round()),
            Some(200.0)
        );
        grid.turn(1);
        assert_eq!(widths(&grid, narrow), [348.0, 240.0, 240.0]);
    }

    #[test]
    fn a_drop_near_a_pane_edge_opens_there() {
        let rect = PaneRect {
            x: 450.0,
            width: 450.0,
            ..AREA
        };
        assert_eq!(zone_at(rect, 850.0, 400.0), Zone::Edge(Edge::Right));
        assert_eq!(zone_at(rect, 460.0, 300.0), Zone::Edge(Edge::Left));
        // A corner goes to the nearer edge.
        assert_eq!(zone_at(rect, 480.0, 790.0), Zone::Edge(Edge::Bottom));
        assert_eq!(zone_at(rect, 675.0, 400.0), Zone::Center);
    }
}
