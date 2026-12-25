//! Measures what drawing a picture takes, by going through it as resvg does.

use resvg::tiny_skia::{self, PathSegment, Point, Rect, Transform};
use resvg::usvg::{BlendMode, ClipPath, Group, Mask, Node, Opacity, Paint, Path, Stop, Tree};

/// How large the picture is drawn, in pixels on its shorter side: it covers
/// the square it stands in. The app draws logos smaller.
const SIDE: f32 = 256.0;
/// How many times as long the longer side may be: all of it is drawn, though
/// only the middle shows.
const MAX_ASPECT: f32 = 12.0;
/// How long drawing may take, in nanoseconds on the machine the costs below
/// were measured on. Of 338 logos all but one take less than a fifth of it.
const MAX_TIME: f32 = 5e8;
/// How many pixels there may be at once in layers, 4 bytes each.
const MAX_HELD: f32 = 16e6;
/// How far an outline may reach, in pixels and in the file's own units.
/// Farther out, tiny-skia's numbers no longer tell the pieces of a curve
/// apart, of which it then makes millions, and where they run over it panics
/// twice at once, which ends the process. Logos stay within 13,000.
const MAX_REACH: f32 = 1e5;
/// How many points the outlines of the strokes may have.
const MAX_POINTS: f32 = 5e5;
/// The most points in the outline of a stroked line with its joins, and in
/// that of a curve: some, and more for each unit it spans or is wide.
const LINE_POINTS: f32 = 20.0;
const CURVE_POINTS: f32 = 150.0;
const POINTS_PER_UNIT: f32 = 1.2;

/// The time a pixel takes, in nanoseconds: in a layer, by a clip path or a
/// mask, and in each paint.
const LAYER: f32 = 0.5;
const BLEND: f32 = 6.0;
const CLIP: f32 = 3.5;
const MASK: f32 = 4.5;
const SOLID: f32 = 0.1;
const TRANSLUCENT: f32 = 1.6;
const LINEAR: f32 = 2.2;
const RADIAL: f32 = 9.5;
/// What each stop of a gradient adds: a pixel goes through all of them.
const STOP: f32 = 0.04;
/// The time each row of pixels takes for a point of an outline that is
/// filled, and of one that is stroked, with round joins at worst.
const FILLED: f32 = 85.0;
const STROKED: f32 = 400.0;
/// The time it takes to sort two edges that cross, and how many edges the
/// outline of a stroke has for each point of the path.
const CROSSING: f32 = 0.7;
const STROKE_EDGES: f32 = 5.0;
/// The time it takes to make a point of a stroke's outline.
const POINT: f32 = 50.0;

/// Whether usvg can take in the strokes of a file, none of them wider than
/// `width`: it outlines each, only to learn its bounds. `plain` is the file
/// without them.
pub(super) fn can_outline(plain: &Tree, width: f32) -> bool {
    fn add(points: &mut f32, parent: &Group, width: f32) -> Option<()> {
        for node in parent.children() {
            match node {
                Node::Group(group) => add(points, group, width)?,
                Node::Path(path) => {
                    *points += outline_points(path.data(), Transform::identity(), width)?;
                    // Once more as it is turned.
                    let at = path.abs_transform();
                    if at.has_skew() {
                        *points += outline_points(path.data(), at, width)?;
                    }
                    if *points > MAX_POINTS {
                        return None;
                    }
                }
                Node::Image(_) | Node::Text(_) => return None,
            }
            let mut fits = Some(());
            node.subroots(|root| fits = fits.and_then(|()| add(points, root, width)));
            fits?;
        }
        Some(())
    }
    add(&mut 0.0, plain.root(), width).is_some()
}

/// Whether `tree` is drawn in a moment, without filling the memory.
pub(super) fn is_quick(tree: &Tree) -> bool {
    let size = tree.size();
    let (width, height) = (size.width(), size.height());
    if width.max(height) > width.min(height) * MAX_ASPECT {
        return false;
    }
    let scale = SIDE / width.min(height);
    let canvas = Area {
        width: width * scale,
        height: height * scale,
    };
    let mut cost = Cost {
        canvas,
        time: 0.0,
        held: 0.0,
        points: 0.0,
    };
    cost.nodes(tree.root(), Transform::from_scale(scale, scale), canvas)
        .is_some()
}

/// The size of what is drawn on, in pixels.
#[derive(Clone, Copy)]
struct Area {
    width: f32,
    height: f32,
}

impl Area {
    fn pixels(self) -> f32 {
        self.width * self.height
    }
}

struct Cost {
    /// The whole picture.
    canvas: Area,
    time: f32,
    held: f32,
    /// The points of the strokes' outlines.
    points: f32,
}

/// All here give `None` for what takes too much.
impl Cost {
    fn take(&mut self, time: f32) -> Option<()> {
        self.time += time;
        (self.time <= MAX_TIME).then_some(())
    }

    /// Counts the pixels of `layers` layers as large as `area` while `draw`
    /// goes on, each of which takes this `time`.
    fn hold(
        &mut self,
        area: Area,
        layers: f32,
        time: f32,
        draw: impl FnOnce(&mut Self) -> Option<()>,
    ) -> Option<()> {
        let pixels = area.pixels();
        self.take(pixels * time)?;
        self.held += pixels * layers;
        if self.held > MAX_HELD {
            return None;
        }
        draw(self)?;
        self.held -= pixels * layers;
        Some(())
    }

    fn nodes(&mut self, parent: &Group, at: Transform, area: Area) -> Option<()> {
        for node in parent.children() {
            match node {
                Node::Group(group) => self.group(group, at, area)?,
                Node::Path(path) => self.path(path, at, area)?,
                // A copy has none.
                Node::Image(_) | Node::Text(_) => return None,
            }
        }
        Some(())
    }

    fn group(&mut self, group: &Group, at: Transform, area: Area) -> Option<()> {
        let at = at.pre_concat(group.transform());
        if !group.should_isolate() {
            return self.nodes(group, at, area);
        }
        let Some(bounds) = group.layer_bounding_box().transform(at) else {
            return Some(());
        };
        // It reaches two pixels out, and at most two canvases.
        let layer = Area {
            width: (bounds.width() + 5.0).min(5.0 * self.canvas.width),
            height: (bounds.height() + 5.0).min(5.0 * self.canvas.height),
        };
        let time = match group.blend_mode() {
            BlendMode::Normal => LAYER,
            _ => LAYER + BLEND,
        };
        self.hold(layer, 1.0, time, |cost| {
            cost.nodes(group, at, layer)?;
            if let Some(clip) = group.clip_path() {
                cost.clip(clip, at, layer)?;
            }
            if let Some(mask) = group.mask() {
                cost.mask(mask, at, layer)?;
            }
            Some(())
        })
    }

    fn mask(&mut self, mask: &Mask, at: Transform, area: Area) -> Option<()> {
        self.hold(area, 2.0, MASK, |cost| {
            cost.nodes(mask.root(), at, area)?;
            mask.mask()
                .map_or(Some(()), |mask| cost.mask(mask, at, area))
        })
    }

    fn clip(&mut self, clip: &ClipPath, at: Transform, area: Area) -> Option<()> {
        self.hold(area, 2.0, CLIP, |cost| {
            cost.clip_nodes(clip.root(), at.pre_concat(clip.transform()), area)?;
            clip.clip_path()
                .map_or(Some(()), |clip| cost.clip(clip, at, area))
        })
    }

    fn clip_nodes(&mut self, parent: &Group, at: Transform, area: Area) -> Option<()> {
        for node in parent.children() {
            match node {
                Node::Group(group) => {
                    let at = at.pre_concat(group.transform());
                    if let Some(clip) = group.clip_path() {
                        self.hold(area, 1.0, LAYER, |cost| {
                            cost.clip_nodes(group, at, area)?;
                            cost.clip(clip, at, area)
                        })?;
                    } else {
                        self.clip_nodes(group, at, area)?;
                    }
                }
                Node::Path(path) => {
                    let bounds = within_reach(path, at)?;
                    self.outline(path, bounds, area, TRANSLUCENT, (FILLED, 1.0))?;
                }
                Node::Image(_) | Node::Text(_) => return None,
            }
        }
        Some(())
    }

    fn path(&mut self, path: &Path, at: Transform, area: Area) -> Option<()> {
        if !path.is_visible() {
            return Some(());
        }
        let bounds = within_reach(path, at)?;
        if let Some(fill) = path.fill() {
            let paint = paint_time(fill.paint(), fill.opacity());
            self.outline(path, bounds, area, paint, (FILLED, 1.0))?;
        }
        if let Some(stroke) = path.stroke() {
            let points = outline_points(path.data(), at, stroke.width().get() * growth(at))?;
            self.points += points;
            if self.points > MAX_POINTS {
                return None;
            }
            self.take(points * POINT)?;
            let paint = paint_time(stroke.paint(), stroke.opacity());
            self.outline(path, bounds, area, paint, (STROKED, STROKE_EDGES))?;
        }
        Some(())
    }

    /// Paints what is within the outline of `path`, which takes `bounds`.
    /// Each point of the path takes `row` for each row of pixels, and makes
    /// this many `edges`.
    fn outline(
        &mut self,
        path: &Path,
        bounds: Rect,
        area: Area,
        paint: f32,
        (row, edges): (f32, f32),
    ) -> Option<()> {
        let height = bounds.height().min(area.height) + 1.0;
        let width = bounds.width().min(area.width) + 1.0;
        let points = f32::from(u16::try_from(path.data().points().len()).ok()?);
        self.take(height * (width * paint + points * row))?;
        // Each two edges cross once at most, in whichever row that is.
        self.take((points * edges).powi(2) * CROSSING)
    }
}

/// The bounds of `path` with its stroke, in pixels; `None` when they are
/// farther than [`MAX_REACH`].
fn within_reach(path: &Path, at: Transform) -> Option<Rect> {
    let bounds = path.stroke_bounding_box().transform(at)?;
    is_near(bounds).then_some(bounds)
}

fn is_near(bounds: Rect) -> bool {
    [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()]
        .iter()
        .all(|edge| edge.abs() <= MAX_REACH)
}

/// How many times as long a line is at most once it is transformed.
fn growth(at: Transform) -> f32 {
    (at.sx.abs() + at.kx.abs()).max(at.ky.abs() + at.sy.abs())
}

/// The most points that `path`, transformed and then stroked this `width`,
/// has in its outline; `None` when it is farther than [`MAX_REACH`].
fn outline_points(path: &tiny_skia::Path, at: Transform, width: f32) -> Option<f32> {
    if !is_near(path.bounds().transform(at)?) || width > MAX_REACH {
        return None;
    }
    let growth = growth(at);
    let mut from = Point::zero();
    let mut points = 0.0;
    for segment in path.segments() {
        let span = |to: Point| (to.x - from.x).abs().max((to.y - from.y).abs()) * growth;
        let (span, to) = match segment {
            PathSegment::Close => continue,
            PathSegment::MoveTo(to) => {
                from = to;
                continue;
            }
            PathSegment::LineTo(to) => {
                points += LINE_POINTS;
                from = to;
                continue;
            }
            PathSegment::QuadTo(a, to) => (span(a).max(span(to)), to),
            PathSegment::CubicTo(a, b, to) => (span(a).max(span(b)).max(span(to)), to),
        };
        points += CURVE_POINTS + (span + width) * POINTS_PER_UNIT;
        from = to;
    }
    Some(points)
}

fn paint_time(paint: &Paint, opacity: Opacity) -> f32 {
    let all = |stops: &[Stop]| f32::from(u16::try_from(stops.len()).unwrap_or(u16::MAX)) * STOP;
    match paint {
        Paint::Color(_) if opacity == Opacity::ONE => SOLID,
        Paint::Color(_) => TRANSLUCENT,
        Paint::LinearGradient(gradient) => LINEAR + all(gradient.stops()),
        Paint::RadialGradient(gradient) => RADIAL + all(gradient.stops()),
        // A copy has none.
        Paint::Pattern(_) => f32::INFINITY,
    }
}
