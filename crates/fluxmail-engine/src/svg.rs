//! Copies a stranger's SVG down to a picture any thread can draw.
//!
//! usvg, which draws icons here and logos in the app, recurses once per
//! nested element and per element drawn by reference, follows some
//! references without looking out for circles, and takes numbers of any size.
//! A file of a few hundred bytes can overflow the stack, which ends the
//! process, or keep a thread busy for good. All that usvg makes of a file is
//! hard to foresee, so it gets none of a stranger's: what logos are made of is
//! written to a new one, whose references lead only to what was written
//! before. What drawing that takes is then measured on what usvg makes of it,
//! first without its strokes, as usvg outlines those while it reads the file.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::{mem, panic};

use resvg::usvg::roxmltree::{Document, Node, NodeId, ParsingOptions};
use resvg::usvg::{Options, Tree};
use simplecss::{AttributeOperator, DeclarationTokenizer, Element, PseudoClass, StyleSheet};
use svgtypes::{FuncIRI, Paint};

mod cost;

/// The largest file read, in bytes. Icons take a few kilobytes; the larger
/// ones mostly wrap a raster image, which is not drawn.
const MAX_FILE: usize = 128 * 1024;
/// The largest copy, in bytes: a shape is written each time it is used.
const MAX_COPY: usize = 2 * MAX_FILE;
/// How deep elements nest, a referenced one in the one that refers to it.
/// The app draws on threads of 512 KiB, which 128 levels overflow.
const MAX_DEPTH: usize = 32;
/// How many elements the picture has, those of a definition counted each
/// time it is used. Few logos have more than a hundred.
const MAX_ELEMENTS: usize = 10_000;
/// How many bytes of a value, and of the style sheets, count as an element.
const VALUE: usize = 64;
const SHEET: usize = 512;
/// How many attributes and declarations of an element count as another one.
const DECLARED: usize = 8;
/// How many stops all shapes have together, if each is painted with the
/// gradient of the most: usvg gives each shape its own.
const MAX_STOPS: usize = 500_000;
/// How many style sheets there are, how long they are together, in bytes, and
/// how many rules they have: each is tried on every element.
const MAX_SHEETS: usize = 8;
const MAX_SHEET: usize = 8 * 1024;
const MAX_RULES: usize = 256;
/// How many attributes an element has, and how long its classes and its
/// style are, in bytes: rules look through them.
const MAX_ATTRIBUTES: usize = 64;
const MAX_CLASS: usize = 256;
const MAX_STYLE: usize = 4 * 1024;
/// How many namespaces a file declares: reading it goes through all of them
/// for each element.
const MAX_NAMESPACES: usize = 32;
/// How many digits a number has before its point. An arc is drawn in pieces,
/// more of them the larger it is, until they fill the memory: this large, it
/// has less than a hundred. Lines that are nearly straight are drawn as such.
const MAX_DIGITS: u32 = 12;

const SVG: &str = "http://www.w3.org/2000/svg";
const XLINK: &str = "http://www.w3.org/1999/xlink";

const SHAPES: &[&str] = &[
    "path", "rect", "circle", "ellipse", "line", "polyline", "polygon",
];
const GRADIENTS: &[&str] = &["linearGradient", "radialGradient"];

/// What the value of a property is.
#[derive(Clone, Copy)]
enum Kind {
    /// Numbers or words.
    Plain,
    /// The points of an outline, which counts up to its first mistake.
    Outline,
    /// How wide a stroke is.
    Width,
    Paint,
    Clip,
    Mask,
}

/// All that is written of an element.
const PROPERTIES: &[(&str, Kind)] = &[
    ("background-color", Kind::Paint),
    ("clip-path", Kind::Clip),
    ("clip-rule", Kind::Plain),
    ("clipPathUnits", Kind::Plain),
    ("color", Kind::Paint),
    ("cx", Kind::Plain),
    ("cy", Kind::Plain),
    ("d", Kind::Outline),
    ("fill", Kind::Paint),
    ("fill-opacity", Kind::Plain),
    ("fill-rule", Kind::Plain),
    ("fr", Kind::Plain),
    ("fx", Kind::Plain),
    ("fy", Kind::Plain),
    ("gradientTransform", Kind::Plain),
    ("gradientUnits", Kind::Plain),
    ("height", Kind::Plain),
    ("isolation", Kind::Plain),
    ("mask", Kind::Mask),
    ("mask-type", Kind::Plain),
    ("maskContentUnits", Kind::Plain),
    ("maskUnits", Kind::Plain),
    ("mix-blend-mode", Kind::Plain),
    ("offset", Kind::Plain),
    ("opacity", Kind::Plain),
    ("overflow", Kind::Plain),
    ("paint-order", Kind::Plain),
    ("points", Kind::Outline),
    ("preserveAspectRatio", Kind::Plain),
    ("r", Kind::Plain),
    ("rx", Kind::Plain),
    ("ry", Kind::Plain),
    ("shape-rendering", Kind::Plain),
    ("spreadMethod", Kind::Plain),
    ("stop-color", Kind::Paint),
    ("stop-opacity", Kind::Plain),
    ("stroke", Kind::Paint),
    ("stroke-linecap", Kind::Plain),
    ("stroke-linejoin", Kind::Plain),
    ("stroke-miterlimit", Kind::Plain),
    ("stroke-opacity", Kind::Plain),
    ("stroke-width", Kind::Width),
    ("transform", Kind::Plain),
    ("transform-origin", Kind::Plain),
    ("viewBox", Kind::Plain),
    ("visibility", Kind::Plain),
    ("width", Kind::Plain),
    ("x", Kind::Plain),
    ("x1", Kind::Plain),
    ("x2", Kind::Plain),
    ("y", Kind::Plain),
    ("y1", Kind::Plain),
    ("y2", Kind::Plain),
];
/// Those that count in a style only.
const STYLED: &[&str] = &["background-color", "isolation", "mix-blend-mode"];
/// Those without which the picture is another one.
const UNWRITTEN: &[&str] = &[
    "marker",
    "marker-end",
    "marker-mid",
    "marker-start",
    "stroke-dasharray",
];
/// Those an element takes from the ones it is in.
const INHERITED: &[&str] = &[
    "clip-rule",
    "color",
    "fill",
    "fill-opacity",
    "fill-rule",
    "paint-order",
    "shape-rendering",
    "stroke",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-opacity",
    "stroke-width",
    "visibility",
];

/// A copy of an icon or a logo that any thread draws in a moment and that
/// loads nothing; `None` when the file has more in its picture than logos are
/// made of, or takes too much.
pub fn drawable_svg(svg: &str) -> Option<String> {
    drawable(svg).map(|(copy, _)| copy)
}

/// The [`drawable_svg`] of a file, and what usvg makes of it.
pub(crate) fn drawable(svg: &str) -> Option<(String, Tree)> {
    let (copy, widest) = copy(svg)?;
    // Not all that usvg fails on is known.
    let tree = panic::catch_unwind(|| {
        let read = |svg: &str| Tree::from_str(svg, &Options::default()).ok();
        // No value has a quote in it, and usvg makes nothing of a class here.
        let plain = copy
            .replace(r#" stroke="none""#, "")
            .replace(r#" stroke=""#, r#" class=""#);
        let whole = !plain.contains(r#" class=""#) || cost::can_outline(&read(&plain)?, widest);
        whole.then(|| read(&copy))?.filter(cost::is_quick)
    });
    let tree = tree.ok()??;
    Some((copy, tree))
}

/// The copy of a file, not measured yet, and how wide its strokes are at
/// most, in its own units.
fn copy(svg: &str) -> Option<(String, f32)> {
    // Entities can repeat each other into any size.
    if svg.len() > MAX_FILE
        || svg.contains("<!ENTITY")
        || svg.matches("xmlns").count() > MAX_NAMESPACES
    {
        return None;
    }
    let options = ParsingOptions {
        allow_dtd: true,
        ..ParsingOptions::default()
    };
    let document = Document::parse_with_options(svg, options).ok()?;
    let root = document.root_element();
    if tag(root) != Some("svg") {
        return None;
    }
    let mut copy = Copy::new(&document)?;
    let given = copy.read(root)?;
    let attributes = copy.attributes(&given, 1)?;
    let mut picture = String::new();
    copy.children(root, 1, &mut picture)?;
    if copy.stops.saturating_mul(copy.elements) > MAX_STOPS {
        return None;
    }
    let text = format!(
        r#"<svg xmlns="{SVG}"{attributes}><defs>{}</defs>{picture}</svg>"#,
        copy.definitions
    );
    (text.len() <= MAX_COPY).then_some((text, copy.widest))
}

/// What an element is given, by name, the strongest last.
type Given<'a> = Vec<(&'a str, &'a str)>;

/// A clip path, mask or gradient that was written.
#[derive(Clone, Copy)]
struct Definition {
    /// Its id is `i` and this number.
    name: usize,
    /// What it counts for, each time it is used.
    elements: usize,
    /// How many levels it adds below what refers to it.
    levels: usize,
}

struct Copy<'a, 'input> {
    ids: HashMap<&'a str, Node<'a, 'input>>,
    sheet: StyleSheet<'a>,
    /// What an element counts for, as the rules are tried on it.
    each: usize,
    /// The definitions written so far, each after those it refers to.
    definitions: String,
    /// Those referred to so far; `None` for one that is being written.
    known: HashMap<NodeId, Option<Definition>>,
    /// The elements written so far, as [`MAX_ELEMENTS`] counts them.
    elements: usize,
    /// The deepest level written so far.
    deepest: usize,
    /// The widest stroke written so far.
    widest: f32,
    /// The most stops a gradient has that was written so far.
    stops: usize,
}

impl<'a, 'input> Copy<'a, 'input> {
    fn new(document: &'a Document<'input>) -> Option<Self> {
        let mut ids = HashMap::new();
        let mut sheet = StyleSheet::new();
        let (mut sheets, mut length) = (0, 0);
        for element in document.descendants().filter(Node::is_element) {
            let long = |name: &str, most: usize| {
                element
                    .attribute(name)
                    .is_some_and(|value| value.len() > most)
            };
            if element.attributes().len() > MAX_ATTRIBUTES
                || long("class", MAX_CLASS)
                || long("style", MAX_STYLE)
            {
                return None;
            }
            if element.tag_name().name() == "style" {
                let text = element.text().unwrap_or_default();
                sheets += 1;
                length += text.len();
                if sheets > MAX_SHEETS || length > MAX_SHEET {
                    return None;
                }
                sheet.parse_more(text);
            }
            // What a definition takes from the elements it is in is looked up.
            if let Some(id) = element.attribute("id")
                && element.ancestors().nth(2 * MAX_DEPTH).is_none()
            {
                ids.entry(id).or_insert(element);
            }
        }
        // No logo has a selector of more than one step, and `a b c d` takes
        // the cube of an element's depth to try.
        let steps = |rule: &simplecss::Rule<'_>| rule.selector.to_string().contains(' ');
        if sheet.rules.len() > MAX_RULES || sheet.rules.iter().any(steps) {
            return None;
        }
        Some(Self {
            ids,
            sheet,
            each: 1 + length / SHEET,
            definitions: String::new(),
            known: HashMap::new(),
            elements: 0,
            deepest: 0,
            // What a stroke is that says nothing of its width.
            widest: 1.0,
            stops: 0,
        })
    }

    fn count(&mut self, elements: usize) -> Option<()> {
        self.elements += elements;
        (self.elements <= MAX_ELEMENTS).then_some(())
    }

    /// Notes that something is written at `depth`.
    fn reach(&mut self, depth: usize) -> Option<()> {
        self.deepest = self.deepest.max(depth);
        (depth <= MAX_DEPTH).then_some(())
    }

    /// Writes what `element` holds, which is at `depth`.
    fn children(
        &mut self,
        element: Node<'a, 'input>,
        depth: usize,
        out: &mut String,
    ) -> Option<()> {
        for child in element.children().filter(Node::is_element) {
            self.element(child, depth + 1, out)?;
        }
        Some(())
    }

    /// Writes what is drawn where `element` stands, at `depth`. As all here,
    /// `None` when the copy would be another picture or takes too much.
    fn element(&mut self, element: Node<'a, 'input>, depth: usize, out: &mut String) -> Option<()> {
        self.reach(depth)?;
        let Some(tag) = tag(element) else {
            return Some(());
        };
        let Some(name) = drawn_as(tag) else {
            // Definitions are written once something refers to them.
            return Some(());
        };
        // Only one of these shows, by the reader's language, say.
        if tag == "switch"
            && element
                .children()
                .filter(|child| self::tag(*child).and_then(drawn_as).is_some())
                .nth(1)
                .is_some()
        {
            return None;
        }
        let given = self.read(element)?;
        if last(&given, "display") == Some("none") {
            return Some(());
        }
        match name {
            "use" => return self.used(element, &given, depth, out),
            "image" => return None,
            "text" => return is_empty(element).then_some(()),
            _ => {}
        }
        let attributes = self.attributes(&given, depth)?;
        write!(out, "<{name}{attributes}>").ok()?;
        if matches!(name, "g" | "svg") {
            self.children(element, depth, out)?;
        }
        write!(out, "</{name}>").ok()
    }

    /// Writes what `place`, a `use` that is `given` this, refers to.
    fn used(
        &mut self,
        place: Node<'a, 'input>,
        given: &[(&str, &str)],
        depth: usize,
        out: &mut String,
    ) -> Option<()> {
        let Some(target) = self.target(place) else {
            // Nothing is there, unless it is in another file.
            return href(place)
                .is_none_or(|href| href.trim().starts_with('#'))
                .then_some(());
        };
        // A symbol or an image is fitted into a view of its own.
        if !matches!(tag(target)?, "g" | "a" | "use") && shape(target).is_none() {
            return None;
        }
        let attributes = self.attributes(given, depth)?;
        let moved = moved(given)?;
        write!(out, r#"<g{attributes}><g transform="{moved}">"#).ok()?;
        self.element(target, depth + 2, out)?;
        write!(out, "</g></g>").ok()
    }

    /// Writes what `place`, a `use` in a clip path, refers to: a shape, as
    /// groups do not clip.
    fn used_to_clip(
        &mut self,
        place: Node<'a, 'input>,
        depth: usize,
        out: &mut String,
    ) -> Option<()> {
        self.reach(depth)?;
        let target = self.target(place)?;
        let name = shape(target)?;
        let mut given = self.read(place)?;
        let own = self.read(target)?;
        if [&given, &own]
            .map(|given| last(given, "display"))
            .contains(&Some("none"))
        {
            return Some(());
        }
        // One shape has room for one clip path, and for one origin.
        if last(&given, "clip-path").is_some_and(|path| path != "none")
            || [&given, &own]
                .iter()
                .any(|given| last(given, "transform-origin").is_some())
        {
            return None;
        }
        let transform = format!(
            "{} {} {}",
            last(&given, "transform").unwrap_or_default(),
            moved(&given)?,
            last(&own, "transform").unwrap_or_default()
        );
        given.retain(|(name, _)| INHERITED.contains(name));
        given.extend(own);
        given.push(("transform", &transform));
        let attributes = self.attributes(&given, depth)?;
        write!(out, "<{name}{attributes}/>").ok()
    }

    /// The attributes for what is `given` to an element at `depth`: of each
    /// property the last value that says something.
    fn attributes(&mut self, given: &[(&str, &str)], depth: usize) -> Option<String> {
        let said = |name: &&str| last(given, name).filter(|value| !matches!(*value, "none" | "0"));
        if UNWRITTEN.iter().any(|name| said(name).is_some())
            || said(&"filter").is_some_and(|filter| !self.adds_shadow(filter))
        {
            return None;
        }
        let mut out = String::new();
        let mut style = String::new();
        for (name, kind) in PROPERTIES {
            // A color usvg cannot read, though a browser does.
            let mut unread = false;
            for (_, value) in given.iter().rev().filter(|(given, _)| given == name) {
                if let Some(value) = self.value(*kind, value.trim(), depth)? {
                    unread = false;
                    if STYLED.contains(name) {
                        write!(style, "{name}:{value};").ok()?;
                    } else {
                        write!(out, r#" {name}="{value}""#).ok()?;
                    }
                    break;
                }
                unread |= matches!(kind, Kind::Paint)
                    && value.contains('(')
                    && !value.trim().starts_with("url(");
            }
            if unread {
                return None;
            }
        }
        if !style.is_empty() {
            write!(out, r#" style="{style}""#).ok()?;
        }
        Some(out)
    }

    /// `value` as it is written; `Some(None)` when it says nothing.
    fn value<'v>(
        &mut self,
        kind: Kind,
        value: &'v str,
        depth: usize,
    ) -> Option<Option<Cow<'v, str>>> {
        // What a variable stands for is not looked up.
        if value.contains("var(") {
            return None;
        }
        self.count(value.len() / VALUE)?;
        let tag = match kind {
            Kind::Plain => {
                return is_tame(value).then(|| is_plain(value).then_some(value.into()));
            }
            Kind::Outline => {
                let end = value.find(|ch| !is_plain_char(ch)).unwrap_or(value.len());
                let value = value.get(..end)?;
                return is_tame(value).then(|| Some(value.into()));
            }
            Kind::Width => {
                // A share of the view, which may be of any size.
                if value.ends_with('%') {
                    return None;
                }
                let number = value.trim_end_matches(|ch: char| ch.is_ascii_alphabetic());
                let Ok(width) = number.parse::<f32>() else {
                    return Some(None);
                };
                // The largest unit is an inch, 96 of the file's own.
                let own = matches!(value.get(number.len()..), Some("" | "px"));
                self.widest = self.widest.max(if own { width } else { width * 96.0 });
                return Some(Some(value.into()));
            }
            Kind::Paint if value.eq_ignore_ascii_case("currentColor") => {
                return Some(Some("currentColor".into()));
            }
            Kind::Paint => {
                return Some(match Paint::from_str(value) {
                    Ok(Paint::FuncIRI(id, _)) => match self.refer(id, GRADIENTS, depth)? {
                        Some(name) => Some(format!("url(#i{name})").into()),
                        None => {
                            let (_, color) = value.rsplit_once("#")?;
                            let color = color.split_once(')').map(|(_, color)| color.trim());
                            let color = color.filter(|color| !color.is_empty() && is_plain(color));
                            Some(color.unwrap_or("none").into())
                        }
                    },
                    Ok(_) if is_plain(value) => Some(value.into()),
                    _ => None,
                });
            }
            Kind::Clip => "clipPath",
            Kind::Mask => "mask",
        };
        if value == "none" {
            return Some(Some(value.into()));
        }
        // Else it is a shape of CSS, or the parent's.
        let FuncIRI(id) = FuncIRI::from_str(value).ok()?;
        let name = self.refer(id, &[tag], depth)?;
        let link = name.map_or("none".into(), |name| format!("url(#i{name})").into());
        Some(Some(link))
    }

    /// The name under which the element of this `id`, one of `tags`, is
    /// among the definitions, for something at `depth` to refer to; `Some(None)`
    /// when nothing has the id.
    fn refer(&mut self, id: &str, tags: &[&str], depth: usize) -> Option<Option<usize>> {
        let Some(node) = self.ids.get(id).copied() else {
            return Some(None);
        };
        let tag = tag(node).filter(|tag| tags.contains(tag))?;
        let definition = match self.known.get(&node.id()) {
            // One that is being written leads back to itself.
            Some(known) => (*known)?,
            None => self.define(node, tag, depth)?,
        };
        self.reach(depth + definition.levels)?;
        self.count(definition.elements)?;
        Some(Some(definition.name))
    }

    /// Writes `node` to the definitions, for something at `depth`.
    fn define(&mut self, node: Node<'a, 'input>, tag: &str, depth: usize) -> Option<Definition> {
        let name = self.known.len();
        self.known.insert(node.id(), None);

        // It is written elsewhere: what it took from the elements it is in
        // goes along, but for the root's.
        let around: Vec<_> = node
            .ancestors()
            .skip(1)
            .filter(|n| n.is_element())
            .collect();
        let mut given: Given<'_> = Vec::new();
        for element in around.iter().rev().skip(1) {
            let around = self.read(*element)?;
            given.extend(around.iter().filter(|(name, _)| INHERITED.contains(name)));
        }

        let elements = mem::take(&mut self.elements);
        let deepest = mem::replace(&mut self.deepest, depth);
        self.reach(depth + 1)?;
        let mut content = String::new();
        if tag == "clipPath" {
            for child in node.children().filter(Node::is_element) {
                if self::tag(child) == Some("use") {
                    self.used_to_clip(child, depth + 2, &mut content)?;
                } else {
                    self.element(child, depth + 2, &mut content)?;
                }
            }
            given.extend(self.read(node)?);
        } else if tag == "mask" {
            self.children(node, depth + 1, &mut content)?;
            given.extend(self.read(node)?);
        } else {
            // What a gradient does not say, the one it refers to does.
            let gradient = |node: &Node<'a, 'input>| {
                self::tag(*node).is_some_and(|tag| GRADIENTS.contains(&tag))
            };
            let chain: Vec<_> = std::iter::successors(Some(node), |node| {
                self.target(*node).filter(|target| gradient(target))
            })
            .take(MAX_DEPTH)
            .collect();
            for node in chain.iter().rev() {
                given.extend(self.read(*node)?);
            }
            let stops = chain.iter().find_map(|node| {
                let stops = node.children().filter(|n| self::tag(*n) == Some("stop"));
                let stops: Vec<_> = stops.collect();
                (!stops.is_empty()).then_some(stops)
            });
            let stops = stops.unwrap_or_default();
            self.stops = self.stops.max(stops.len());
            for stop in stops {
                let given = self.read(stop)?;
                let attributes = self.attributes(&given, depth + 1)?;
                write!(content, "<stop{attributes}/>").ok()?;
            }
        }
        let attributes = self.attributes(&given, depth + 1)?;
        write!(
            self.definitions,
            r#"<{tag} id="i{name}"{attributes}>{content}</{tag}>"#
        )
        .ok()?;

        let definition = Definition {
            name,
            elements: mem::replace(&mut self.elements, elements),
            levels: self.deepest - depth,
        };
        self.deepest = self.deepest.max(deepest);
        self.known.insert(node.id(), Some(definition));
        Some(definition)
    }

    /// Whether a filter leaves the picture as it is and only lays a shadow
    /// under it, which is not written: its last effect takes the picture in.
    fn adds_shadow(&self, filter: &str) -> bool {
        let takes_picture = |node: Node<'_, '_>| {
            ["in", "in2"]
                .iter()
                .any(|name| node.attribute(*name) == Some("SourceGraphic"))
        };
        let effect = FuncIRI::from_str(filter)
            .ok()
            .and_then(|FuncIRI(id)| self.ids.get(id)?.last_element_child());
        effect.is_some_and(|effect| match tag(effect) {
            Some("feBlend" | "feMerge") => effect.descendants().any(takes_picture),
            Some("feDropShadow") => effect.attribute("in").is_none(),
            _ => false,
        })
    }

    /// The element an `href` leads to.
    fn target(&self, element: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
        self.ids
            .get(href(element)?.trim().strip_prefix('#')?)
            .copied()
    }

    /// What `element` is [`given`](Self::given), counted as an element: a
    /// long style is read each time something is written of it.
    fn read(&mut self, element: Node<'a, 'input>) -> Option<Given<'a>> {
        let given = self.given(element);
        self.count(self.each + given.len() / DECLARED)?;
        Some(given)
    }

    /// What `element` is given: its attributes, the rules, its style, and
    /// what of these is important.
    fn given(&self, element: Node<'a, 'input>) -> Given<'a> {
        let rules = self.sheet.rules.iter();
        let style = element.attribute("style").unwrap_or_default();
        let (important, declared): (Vec<_>, Vec<_>) = rules
            .filter(|rule| rule.selector.matches(&Styled(element)))
            .flat_map(|rule| rule.declarations.iter().copied())
            .chain(DeclarationTokenizer::from(style))
            .partition(|declared| declared.important);
        element
            .attributes()
            .filter(|attribute| attribute.namespace().is_none())
            .map(|attribute| (attribute.name(), attribute.value()))
            .filter(|(name, _)| !STYLED.contains(name))
            .chain(
                declared
                    .into_iter()
                    .chain(important)
                    .map(|declared| (declared.name, declared.value)),
            )
            .collect()
    }
}

/// The name of one of SVG's own elements.
fn tag<'a>(node: Node<'a, '_>) -> Option<&'a str> {
    let name = node.tag_name();
    matches!(name.namespace(), None | Some(SVG)).then_some(name.name())
}

/// The element that one of this `tag` is drawn as, if it is drawn.
fn drawn_as(tag: &str) -> Option<&str> {
    match tag {
        "g" | "a" | "switch" => Some("g"),
        "svg" | "use" | "image" | "text" => Some(tag),
        _ => SHAPES.contains(&tag).then_some(tag),
    }
}

fn href<'a>(element: Node<'a, '_>) -> Option<&'a str> {
    element
        .attribute("href")
        .or_else(|| element.attribute((XLINK, "href")))
}

fn shape<'a>(node: Node<'a, '_>) -> Option<&'a str> {
    tag(node).filter(|tag| SHAPES.contains(tag))
}

/// Whether no text is in `element`.
fn is_empty(element: Node<'_, '_>) -> bool {
    element
        .descendants()
        .filter_map(|node| node.text())
        .all(|text| text.trim().is_empty())
}

fn last<'v>(given: &[(&str, &'v str)], name: &str) -> Option<&'v str> {
    let (_, value) = given.iter().rev().find(|(given, _)| *given == name)?;
    Some(value.trim())
}

/// Whether `value` holds only what numbers, words and colors are written
/// with.
fn is_plain(value: &str) -> bool {
    value.chars().all(is_plain_char)
}

fn is_plain_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric()
        || ch.is_ascii_whitespace()
        || matches!(ch, '+' | '-' | '.' | ',' | '(' | ')' | '%' | '#' | '/')
}

/// Where a `use` that is `given` this puts what it refers to.
fn moved(given: &[(&str, &str)]) -> Option<String> {
    let at = |name| {
        let at = last(given, name).unwrap_or("0");
        at.trim_end_matches("px").parse::<f64>().ok()
    };
    Some(format!("translate({} {})", at("x")?, at("y")?)).filter(|moved| is_tame(moved))
}

/// Whether all numbers in `value` have at most [`MAX_DIGITS`] before the
/// point.
fn is_tame(value: &str) -> bool {
    let mut digits = 0_u32;
    let mut after_point = false;
    let mut bytes = value.bytes().peekable();
    while let Some(byte) = bytes.next() {
        match byte {
            b'0'..=b'9' if after_point || byte == b'0' && digits == 0 => {}
            b'0'..=b'9' => digits += 1,
            // `.5.5` is two numbers.
            b'.' if after_point => digits = 0,
            b'.' => after_point = true,
            b'e' | b'E' => {
                let sign = bytes.next_if(|sign| matches!(sign, b'+' | b'-'));
                let mut exponent = 0_u32;
                while let Some(digit) = bytes.next_if(u8::is_ascii_digit) {
                    exponent = exponent
                        .saturating_mul(10)
                        .saturating_add(u32::from(digit - b'0'));
                }
                if sign != Some(b'-') && digits.saturating_add(exponent) > MAX_DIGITS {
                    return false;
                }
                (digits, after_point) = (0, false);
            }
            _ => (digits, after_point) = (0, false),
        }
        if digits > MAX_DIGITS {
            return false;
        }
    }
    true
}

/// An element as the selectors of a style sheet see it.
struct Styled<'a, 'input>(Node<'a, 'input>);

impl Element for Styled<'_, '_> {
    fn parent_element(&self) -> Option<Self> {
        self.0.parent_element().map(Self)
    }

    fn prev_sibling_element(&self) -> Option<Self> {
        self.0.prev_sibling_element().map(Self)
    }

    fn has_local_name(&self, name: &str) -> bool {
        self.0.tag_name().name() == name
    }

    fn attribute_matches(&self, name: &str, operator: AttributeOperator<'_>) -> bool {
        self.0
            .attribute(name)
            .is_some_and(|value| operator.matches(value))
    }

    fn pseudo_class_matches(&self, class: PseudoClass<'_>) -> bool {
        matches!(class, PseudoClass::FirstChild) && self.0.prev_sibling_element().is_none()
    }
}

#[cfg(test)]
mod tests;
