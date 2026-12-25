use resvg::{tiny_skia, usvg};

use super::{MAX_DEPTH, drawable_svg, is_tame};

fn svg(body: &str) -> String {
    format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">{body}</svg>"#)
}

/// The file as usvg draws it, 40 pixels a side.
fn drawn(svg: &str) -> Vec<u8> {
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default()).unwrap();
    let mut pixmap = tiny_skia::Pixmap::new(40, 40).unwrap();
    let scale = 40.0 / tree.size().width().max(tree.size().height());
    let transform = tiny_skia::Transform::from_scale(scale, scale);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    pixmap.take()
}

/// The copy of `svg` draws just as `like` does, which is not blank.
fn assert_draws_like(name: &str, svg: &str, like: &str) {
    let copy = drawable_svg(svg).unwrap_or_else(|| panic!("{name}: refused"));
    let like = drawn(like);
    assert!(like.iter().any(|byte| *byte != 0), "{name}: blank");
    assert!(drawn(&copy) == like, "{name}: {copy}");
}

/// `count` definitions of ten shapes each, every shape drawn through the
/// next definition.
fn chain(tag: &str, property: &str, count: usize) -> String {
    let definitions: String = (0..count)
        .map(|at| {
            let shape = format!(r#"<rect width="9" {property}="url(#d{})"/>"#, at + 1);
            format!(r#"<{tag} id="d{at}">{}</{tag}>"#, shape.repeat(10))
        })
        .collect();
    svg(&format!(
        r#"{definitions}<{tag} id="d{count}"/><rect {property}="url(#d0)"/>"#
    ))
}

#[test]
fn what_logos_are_made_of_draws_as_before() {
    let shapes = r#"<path d="M0 0h9v9z" fill="red"/>"#.repeat(200);
    let cases = [
        ("shapes", svg(&format!("<g>{shapes}</g>"))),
        (
            "every shape",
            svg(r#"<rect x="1" y="1" width="2" height="2" rx="1"/>
                <circle cx="5" cy="2" r="1.5" fill="none" stroke="blue" stroke-width=".5"/>
                <ellipse cx="8" cy="2" rx="1" ry="2" opacity=".5"/>
                <line x1="1" y1="5" x2="9" y2="5" stroke="green" stroke-linecap="round"/>
                <polyline points="1,6 3,8 5,6" fill="none" stroke="red"/>
                <polygon points="6,6 8,8 9,6" transform="rotate(5) scale(.9 1)"/>"#),
        ),
        (
            "a clipped group in a layer",
            svg(
                r#"<g clip-path="url(#clip0)" opacity=".5"><path d="M0 0h9v9z"/></g>
                <defs><clipPath id="clip0"><rect width="7" height="4"/></clipPath></defs>"#,
            ),
        ),
        (
            "a mask of a shape used again, as Sketch writes it",
            svg(r##"<defs><path id="path-1" d="M0 0h9v9z"/></defs>
                <mask id="mask-2" fill="white"><use xlink:href="#path-1"
                xmlns:xlink="http://www.w3.org/1999/xlink"/></mask>
                <use href="#path-1" x="1" y="-1" fill="red"/>
                <g mask="url(#mask-2)"><rect width="5" height="9"/></g>"##),
        ),
        (
            "a clip path of a shape used again, as Illustrator writes it",
            svg(
                r##"<g><defs><rect id="SVGID_1_" x="1" y="1" width="4" height="4"
                transform="scale(1.2)"/></defs><clipPath id="SVGID_2_"><use href="#SVGID_1_"
                x="1" transform="scale(1.5 1)" style="overflow:visible;"/></clipPath>
                <path clip-path="url(#SVGID_2_)" d="M0 0h9v9z"/></g>"##,
            ),
        ),
        (
            "classes that clip and paint",
            svg(
                r#"<defs><style>.cls-1{fill:none;}.cls-2{clip-path:url(#clip-path);}
                .cls-3{fill:url(#linear-gradient);}</style>
                <clipPath id="clip-path"><rect class="cls-1" width="7" height="8"/></clipPath>
                <linearGradient id="linear-gradient"><stop stop-color="red"/>
                <stop offset="1" stop-color="blue" stop-opacity=".5"/></linearGradient></defs>
                <g class="cls-2"><path class="cls-3" d="M0 0h9v9z"/></g>"#,
            ),
        ),
        (
            "gradients, one from another",
            svg(
                r##"<linearGradient id="stops" x2="0" y2="1"><stop stop-color="red"/>
                <stop offset="100%" stop-color="blue"/></linearGradient>
                <linearGradient id="paint" href="#stops" gradientTransform="rotate(9)"/>
                <radialGradient id="round" href="#stops" cx=".4" fx=".3"/>
                <path style="fill:url('#paint')" d="M0 0h9v9z"/>
                <circle cx="3" cy="7" r="2" fill="url(#round) red"/>"##,
            ),
        ),
        (
            "definitions that take from where they stand",
            svg(
                r#"<g fill="white" stroke="white"><mask id="m"><path d="M1 1h5v5z"/></mask>
                <g clip-rule="evenodd"><clipPath id="c"><path d="M0 0h9v9h-9zM2 2h4v4h-4z"/></clipPath></g></g>
                <rect width="9" height="9" mask="url(#m)"/>
                <rect width="9" height="9" fill="red" clip-path="url(#c)"/>"#,
            ),
        ),
        (
            "a view in a view, as favicon generators write it",
            svg(
                r#"<g transform="matrix(.8,0,0,.8,1,1)"><svg x="1" width="6" height="6"
                viewBox="0 0 20 20" preserveAspectRatio="xMinYMin slice">
                <rect width="30" height="10"/></svg></g>"#,
            ),
        ),
        (
            "a mask by alpha and a blend",
            svg(
                r#"<mask id="a" style="mask-type:alpha" maskUnits="userSpaceOnUse" x="0" y="0"
                width="5" height="5"><rect width="9" height="9" fill-opacity=".5"/></mask>
                <rect width="9" height="9" fill="red"/><g style="mix-blend-mode:multiply">
                <rect width="9" height="9" fill="lime" mask="url(#a)"/></g>"#,
            ),
        ),
        (
            "a background",
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 9 9"
            style="background-color:red"><circle r="4"/></svg>"#
                .to_owned(),
        ),
        (
            "a declared type and an editor's own",
            format!(
                r#"<?xml version="1.0"?><!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd">{}"#,
                svg(r#"<title>Logo</title><metadata><any/></metadata>
                    <x:view xmlns:x="z"><x:grid/></x:view>
                    <g id="Layer 1" style="stroke-dasharray:none"><rect width="9" height="4"/></g>
                    <text> </text>"#)
            ),
        ),
    ];
    for (name, file) in cases {
        assert_draws_like(name, &file, &file);
    }
}

#[test]
fn values_count_as_browsers_count_them() {
    let shape = r#"d="M0 0h9v9z""#;
    let red = svg(&format!(r#"<path {shape} fill="red"/>"#));
    let cases = [
        (
            "a color space no one reads after one all do",
            format!(r#"<path {shape} style="fill:red;fill:color(display-p3 1 .4 .1)"/>"#),
        ),
        (
            "what is important",
            format!(
                r#"<style>path{{fill:red!important}}</style><path {shape} style="fill:blue"/>"#
            ),
        ),
        (
            "a rule over an attribute, one for dark windows aside",
            format!(
                "<style>.a{{fill:red}}@media (prefers-color-scheme:dark){{.a{{fill:blue}}}}</style>
                <path class=\"a\" {shape} fill=\"blue\"/>"
            ),
        ),
        (
            "the first of two with one id",
            format!(
                r##"<linearGradient id="g"><stop stop-color="red"/></linearGradient>
                <linearGradient id="g"><stop stop-color="blue"/></linearGradient>
                <path {shape} fill="url(#g)"/>"##
            ),
        ),
        (
            "the color to fall back on",
            format!(r##"<path {shape} fill="url(#none) red"/>"##),
        ),
        (
            "no clip after one",
            format!(
                r##"<clipPath id="c"/><style>path{{clip-path:url(#c)}}</style>
                <path {shape} fill="red" style="clip-path:none"/>"##
            ),
        ),
        (
            "a shadow, which is left out",
            format!(
                r##"<filter id="f"><feGaussianBlur stdDeviation="1"/><feBlend in="SourceGraphic"/>
                </filter><path {shape} fill="red" filter="url(#f)"/>"##
            ),
        ),
        (
            "what is not shown",
            format!(
                r##"<image display="none"/><g style="display:none"><text>a</text></g>
                <path {shape} fill="red"/>"##
            ),
        ),
    ];
    for (name, body) in cases {
        assert_draws_like(name, &svg(&body), &red);
    }
}

#[test]
fn a_picture_the_copy_would_change_is_refused() {
    for (name, body) in [
        ("an image", r#"<image href="/etc/hosts.png"/>"#),
        ("letters", "<text><tspan>a</tspan></text>"),
        (
            "a pattern",
            r##"<pattern id="p"/><rect fill="url(#p)" width="9"/>"##,
        ),
        (
            "a symbol",
            r##"<symbol id="s" viewBox="0 0 9 9"/><use href="#s"/>"##,
        ),
        ("another file", r##"<use href="icons.svg#a"/>"##),
        ("dashes", r#"<path stroke-dasharray="1 2"/>"#),
        ("markers", r##"<path style="marker-end:url(#m)"/>"##),
        ("a shape of CSS", r#"<g clip-path="circle(4px)"/>"#),
        ("a variable", r#"<path fill="var(--brand)"/>"#),
        (
            "a blur",
            r##"<filter id="f"><feBlend/><feGaussianBlur stdDeviation="1"/></filter>
            <g filter="url(#f)"/>"##,
        ),
        ("a function", r#"<g filter="blur(3px)"/>"#),
        (
            "a shadow alone",
            r##"<filter id="f"><feGaussianBlur stdDeviation="1" result="a"/>
            <feMerge><feMergeNode in="a"/></feMerge></filter><g filter="url(#f)"/>"##,
        ),
        (
            "a group that would have to clip",
            r##"<g id="g"/><clipPath id="c"><use href="#g"/></clipPath><g clip-path="url(#c)"/>"##,
        ),
    ] {
        assert_eq!(drawable_svg(&svg(body)), None, "{name}");
    }
    assert_eq!(drawable_svg("<svg"), None);
    assert_eq!(drawable_svg("<html/>"), None);
}

#[test]
fn nothing_else_of_the_file_is_in_the_copy() {
    let copy = drawable_svg(&svg(
        r##"<script>evil</script><style>a{fill:red;evil:evil}</style>
        <evil xmlns="evil"><image href="evil"/></evil>
        <foreignObject><g id="evil"/></foreignObject><animate attributeName="evil"/>
        <image display="none"><use href="#evil"/></image>
        <a href="https://evil.example" onclick="evil" class="evil" data-evil="evil">
        <rect id="evil" width="9&quot;evil" fill="&lt;evil>" height="9" rx="1e-9"/></a>
        <path fill="url(#x&quot;)evil) red" stroke="url(&quot;#evil)&quot;) red"/>"##,
    ))
    .unwrap();
    assert!(!copy.contains("evil"), "{copy}");
    assert!(
        copy.contains(r#"<rect height="9" rx="1e-9"></rect>"#),
        "{copy}"
    );
}

#[test]
fn circles_are_refused_however_they_are_written() {
    let cases = [
        (
            "masks",
            r#"<mask id="ma"><rect mask="url(#mb)"/></mask><mask id="mb"><rect mask="url(#mc)"/></mask>
            <mask id="mc"><rect mask="url(#ma)"/></mask><rect mask="url(#ma)"/>"#,
        ),
        (
            "two properties",
            r#"<clipPath id="ca"><rect mask="url(#ma)"/></clipPath>
            <mask id="ma"><rect clip-path="url(#ca)"/></mask><rect mask="url(#ma)"/>"#,
        ),
        (
            "uses",
            r##"<g id="ga"><use href="#gb"/></g><g id="gb"><use href="#ga"/></g>"##,
        ),
        (
            "a use of what it is in",
            r##"<g id="ga"><use href="#ga"/><use href="#ga"/></g>"##,
        ),
        (
            "a definition's own property",
            r#"<mask id="ma" mask="url(#mb)"/><mask id="mb" mask="url(#ma)"/><rect mask="url(#ma)"/>"#,
        ),
        (
            "a class",
            r#"<style>rect.m{mask:url(#ma)}</style><mask id="ma"><rect class="l m"/></mask>
            <rect class="m"/>"#,
        ),
    ];
    for (name, body) in cases {
        assert_eq!(drawable_svg(&svg(body)), None, "{name}");
    }
    // Where a gradient leads only tells its stops: a circle ends the search.
    let body = r##"<linearGradient id="ga" href="#gb"/><linearGradient id="gb" href="#ga"/>
        <path fill="url(#ga)" d="M0 0h9v9z"/>"##;
    assert!(drawable_svg(&svg(body)).is_some());
}

#[test]
fn work_that_multiplies_is_refused() {
    let nested = |depth: usize| svg(&format!("{}{}", "<g>".repeat(depth), "</g>".repeat(depth)));
    // The root is a level too.
    assert!(drawable_svg(&nested(MAX_DEPTH - 1)).is_some());
    assert_eq!(drawable_svg(&nested(MAX_DEPTH)), None);

    let doubled: String = (1..12)
        .map(|at| {
            format!(
                r##"<g id="u{at}"><use href="#u{0}"/><use href="#u{0}"/></g>"##,
                at - 1
            )
        })
        .collect();
    let deep = format!(
        r#"<mask id="deep">{}<rect/>{}</mask>"#,
        "<g>".repeat(20),
        "</g>".repeat(20)
    );
    let cases = [
        ("a chain of masks", chain("mask", "mask", 6)),
        ("a chain of clip paths", chain("clipPath", "clip-path", 6)),
        ("a long chain", chain("mask", "mask", 500).replace("9", "1")),
        (
            "uses that double",
            svg(&format!(r#"<g id="u0"/>{doubled}"#)),
        ),
        (
            "a deep mask, first used where there is room",
            svg(&format!(
                r#"{deep}<rect mask="url(#deep)"/>{}<rect mask="url(#deep)"/>{}"#,
                "<g>".repeat(20),
                "</g>".repeat(20)
            )),
        ),
        (
            "a large shape used often",
            svg(&format!(
                r##"<path id="big" d="{}"/>{}"##,
                "M0 0L9 9".repeat(4000),
                r##"<use href="#big"/>"##.repeat(100)
            )),
        ),
        (
            "a style of many sizes",
            svg(&format!(
                "<style>g{{{}}}</style>{}",
                "a:b;".repeat(2_000),
                "<g/>".repeat(2_000)
            )),
        ),
        (
            "a selector of many steps",
            svg(&format!("<style>x{}{{a:b}}</style>", " g".repeat(24))),
        ),
        (
            "a list of rules",
            svg(&format!(
                "<style>{}a{{{}}}</style>",
                "a,".repeat(9_000),
                "a:b;".repeat(9_000)
            )),
        ),
        (
            "namespaces",
            svg(&format!(
                "<g {}/>",
                (0..100)
                    .map(|at| format!(r#"xmlns:a{at}="{at}" "#))
                    .collect::<String>()
            )),
        ),
        (
            "attributes",
            svg(&format!(
                "<g {}/>",
                (0..100)
                    .map(|at| format!(r#"a{at}="" "#))
                    .collect::<String>()
            )),
        ),
        (
            "many rules",
            svg(&format!("<style>{}</style>", "a{b:c}".repeat(300))),
        ),
        (
            "sheets in sheets",
            svg(&format!(
                "{}{}",
                "<style>a".repeat(8_000),
                "</style>".repeat(8_000)
            )),
        ),
        (
            "entities",
            format!(
                r#"<!DOCTYPE svg [<!ENTITY a "b">]>{}"#,
                svg("<title>&a;</title>")
            ),
        ),
        ("a large file", svg(&" ".repeat(200_000))),
    ];
    for (name, file) in cases {
        assert_eq!(drawable_svg(&file), None, "{name}");
    }
}

#[test]
fn pictures_that_take_long_to_draw_are_refused() {
    let gradient = |shape: &str, count: usize| {
        svg(&format!(
            r#"<radialGradient id="g"><stop stop-color="red"/><stop offset="1"/></radialGradient>
            <g opacity=".5">{}</g>"#,
            shape.repeat(count)
        ))
    };
    let within = r#"<path d="M0 0h9v9z" fill="url(#g)"/>"#;
    // The layer these are in is as large as five views by five.
    let beyond = r#"<path d="M-99 -99h300v300z" fill="url(#g)"/>"#;
    assert!(drawable_svg(&gradient(within, 500)).is_some());
    assert!(drawable_svg(&gradient(beyond, 20)).is_some());
    let masked = r#"<mask id="m"><rect width="9" height="9"/></mask>"#;
    let nested = |depth: usize| {
        svg(&format!(
            r#"{masked}{}<path d="M-99 -99h300v300z"/>{}"#,
            r#"<g mask="url(#m)">"#.repeat(depth),
            "</g>".repeat(depth)
        ))
    };
    assert!(drawable_svg(&nested(3)).is_some());
    let star: String = (0..9_000)
        .map(|at| format!("L{} {}", at % 7, (at * 5) % 9))
        .collect();
    for (name, file) in [
        ("paint", gradient(beyond, 60)),
        ("layers held at once", nested(12)),
        (
            "outlines",
            svg(&format!(
                r##"<path id="s" stroke="red" stroke-linejoin="round" d="M0 0{star}"/>
                <use href="#s"/><use href="#s"/>"##
            )),
        ),
        (
            "a view so small that all is far away",
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1e-6 1e-6">
            <path stroke="red" d="M0 0C9 1 1 9 3 3"/></svg>"#
                .to_owned(),
        ),
        (
            "a scale that does the same",
            svg(r#"<g transform="scale(9e5)"><rect width="9" height="9"/></g>"#),
        ),
        // usvg outlines these before it says how large they are: the first
        // takes it seconds and gigabytes.
        ("a curve far too large to outline", {
            let curve = "C-9999999 -9999999 .1 9999999 9999999 .1";
            let path = format!(r#"<path stroke="red" d="M0 0{}"/>"#, curve.repeat(300));
            svg(&path).replace("0 0 9 9", "0 0 9999999 9999999")
        }),
        (
            "a turned one",
            svg(
                r#"<g transform="rotate(9)scale(99999)"><path stroke="red" d="M0 0C9 1 1 9 3 3"/></g>"#,
            )
            .replace("0 0 9 9", "0 0 9999999 9999999"),
        ),
        (
            "a stroke as wide",
            svg(r#"<path stroke="red" stroke-width="2000in" d="M0 0C9 1 1 9 3 3"/>"#),
        ),
        ("curves with a cusp each", {
            let curve = "c-9000 -9000 0 .1 .1 0";
            let path = format!(r#"<path stroke="red" d="M0 0{}"/>"#, curve.repeat(2_000));
            svg(&path).replace("0 0 9 9", "0 0 9000 9000")
        }),
    ] {
        assert_eq!(drawable_svg(&file), None, "{name}");
    }
}

#[test]
fn what_a_copy_once_changed_draws_as_before() {
    for (name, file) in [
        (
            "an alpha after a slash",
            svg(r#"<path d="M0 0h9v9H0" fill="rgb(255 0 0 / 1)"/>"#),
        ),
        (
            "an origin",
            svg(
                r#"<rect x="3" y="3" width="4" height="4" transform="rotate(45)" transform-origin="5 5"/>"#,
            ),
        ),
        (
            "an arc that is nearly a line",
            svg(r#"<path d="M0 0h9v9a292798606 292798606 0 0 1-9 0H0"/>"#),
        ),
        (
            "crisp edges",
            svg(
                r#"<g shape-rendering="crispEdges"><path d="M0 0h1.3v7H0"/><path d="M1.3 0h1v7h-1"/></g>"#,
            ),
        ),
        (
            "a use that does not show in a clip path",
            svg(
                r##"<defs><rect id="r" width="9" height="9"/><clipPath id="a">
                <use href="#r" display="none"/><rect width="3" height="3"/></clipPath></defs>
                <rect width="10" height="10" clip-path="url(#a)"/>"##,
            ),
        ),
        (
            "a use of nothing",
            svg(r##"<use/><use href="#gone"/><rect width="9" height="9"/>"##),
        ),
        (
            "an outline with a mistake",
            svg(r#"<path d="M0 0h9v9H0z;"/>"#),
        ),
    ] {
        assert_draws_like(name, &file, &file);
    }
    assert_draws_like(
        "a word in lower case",
        &svg(r#"<g fill="none"><path d="M0 0h9v9H0" fill="currentcolor"/></g>"#),
        &svg(r#"<path d="M0 0h9v9H0"/>"#),
    );
    for (name, body) in [
        (
            "a color usvg cannot read",
            r#"<g fill="none"><path d="M0 0h9v9H0" fill="oklch(60% .2 20)"/></g>"#,
        ),
        (
            "a choice",
            r#"<switch><rect width="5" height="5"/><rect width="9" height="9"/></switch>"#,
        ),
        (
            "a clip path in a clip path",
            r##"<rect id="r" width="9" height="9"/><clipPath id="b"><rect width="3" height="3"/></clipPath>
            <clipPath id="a"><use href="#r" clip-path="url(#b)"/></clipPath><g clip-path="url(#a)"/>"##,
        ),
    ] {
        assert_eq!(drawable_svg(&svg(body)), None, "{name}");
    }
}

#[test]
fn a_picture_is_measured_as_large_as_the_app_draws_it() {
    let wide = |width: u32, body: &str| svg(body).replace("0 0 10 10", &format!("0 0 {width} 10"));
    let bar = r#"<path d="M0 0h380v10H0"/>"#;
    assert!(drawable_svg(&wide(120, bar)).is_some());
    assert_eq!(drawable_svg(&wide(121, bar)), None);

    let painted = |stops: usize, shapes: usize, shape: &str| {
        let stops = r#"<stop stop-color="red"/>"#.repeat(stops);
        svg(&format!(
            r#"<radialGradient id="g">{stops}</radialGradient><g fill="url(#g)" opacity=".5">{}</g>"#,
            shape.repeat(shapes)
        ))
    };
    let beyond = r#"<path d="M-99-99h300v300H0"/>"#;
    assert!(drawable_svg(&painted(101, 10, beyond)).is_some());
    assert_eq!(drawable_svg(&painted(1_250, 110, beyond)), None);
    // Each shape has a copy of the stops, however small it is.
    let tiny = r#"<path d="M0 0h1v1"/>"#;
    assert!(drawable_svg(&painted(101, 1_000, tiny)).is_some());
    assert_eq!(drawable_svg(&painted(2_000, 2_400, tiny)), None);

    // Unstroked curves need no outline, however large they are.
    let curve = "c9000 0 0 9000 9000 9000c-9000 0 0-9000-9000-9000";
    let traced = format!(
        r#"<g stroke="none"><path d="M0 0{}"/></g>"#,
        curve.repeat(40)
    );
    assert!(drawable_svg(&svg(&traced).replace("0 0 10 10", "0 0 9000 9000")).is_some());

    let long = format!(
        r#"{}{}{}"#,
        format!(r#"<g style="{}">"#, "fill:b;".repeat(580)).repeat(14),
        (0..900)
            .map(|at| format!(r##"<mask id="m{at}"/><g mask="url(#m{at})"/>"##))
            .collect::<String>(),
        "</g>".repeat(14)
    );
    assert_eq!(drawable_svg(&svg(&long)), None);
    let crossing: String = (0..30_000)
        .map(|at| format!("L{} {}", at % 9, at % 2))
        .collect();
    assert_eq!(
        drawable_svg(&svg(&format!(r#"<path d="M0 0{crossing}"/>"#))),
        None
    );
}

#[test]
fn numbers_too_large_to_draw_are_refused() {
    for tame in [
        "0",
        "999999999999",
        "00000000000000009",
        "-1.23456789012",
        "1e6",
        "12e-30",
        "1E+3 1e3",
        ".5.50000000001",
        "M1.5.5a1 1 0 011-1",
        "translate(1e3,-2)",
        "evenodd",
        "100%",
    ] {
        assert!(is_tame(tame), "{tame}");
    }
    for wild in [
        "1000000000000",
        "1 -1234567890123.5",
        "1e12",
        "12345e8",
        "1e99999999999",
        ".1e13",
        "M0 0a1e24 1",
    ] {
        assert!(!is_tame(wild), "{wild}");
    }
    let arc = svg(r#"<path d="M0 0A1e24 1e24 0 1 1 9 9"/>"#);
    assert_eq!(drawable_svg(&arc), None);
}
