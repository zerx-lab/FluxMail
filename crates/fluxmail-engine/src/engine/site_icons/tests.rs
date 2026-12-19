use async_channel::Receiver;
use fluxmail_proto::{
    AccountSync, Bytes, Command, DomainIcon, Event, MailboxRole, Query, Response, SiteIcon,
    SyncState,
};

use super::{Engine, absolute, hosts, icon_of, page_icons};
use crate::testing::{Fixture, manual_sync, unseen};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nicon";

fn icons(engine: &Engine) -> Vec<DomainIcon> {
    match engine.query(Query::SiteIcons).unwrap() {
        Response::SiteIcons(icons) => icons,
        response => panic!("unexpected response: {response:?}"),
    }
}

/// Fetches the domain's icon in place of the queue.
fn fetch(engine: &Engine, domain: &str) {
    super::fetch(&engine.shared, domain).unwrap();
}

/// The next icon change, skipping other events.
fn next_change(events: &Receiver<Event>) -> (String, Option<SiteIcon>) {
    loop {
        if let Event::SiteIconChanged { domain, icon } = events.recv_blocking().unwrap() {
            return (domain, icon);
        }
    }
}

fn changes(events: &Receiver<Event>) -> Vec<(String, Option<SiteIcon>)> {
    std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            Event::SiteIconChanged { domain, icon } => Some((domain, icon)),
            _ => None,
        })
        .collect()
}

fn png(data: &[u8]) -> SiteIcon {
    SiteIcon {
        media_type: "image/png".to_owned(),
        data: Bytes(data.to_vec()),
    }
}

/// An ICO file of `images`, each `(width, bytes)`.
fn ico(images: &[(u8, &[u8])]) -> Vec<u8> {
    let count = u16::try_from(images.len()).unwrap();
    let mut file = vec![0, 0, 1, 0];
    file.extend(count.to_le_bytes());
    let mut offset = 6 + 16 * images.len();
    for (width, image) in images {
        file.extend([*width, *width, 0, 0, 1, 0, 32, 0]);
        file.extend(u32::try_from(image.len()).unwrap().to_le_bytes());
        file.extend(u32::try_from(offset).unwrap().to_le_bytes());
        offset += image.len();
    }
    for (_, image) in images {
        file.extend(*image);
    }
    file
}

#[test]
fn the_home_page_touch_icon_is_kept_and_told_once() {
    let fixture = Fixture::new();
    fixture.certificates.serve(
        "https://github.com/",
        br#"<html><head>
            <link rel="icon" type="image/svg+xml" href="/favicon.svg">
            <link rel="icon" href="/favicon-32.png">
            <link rel="apple-touch-icon" href="/touch.png" sizes="180x180">
        </head></html>"#,
    );
    fixture.certificates.serve(
        "https://github.com/favicon-32.png",
        b"\x89PNG\r\n\x1a\nsmall",
    );
    fixture
        .certificates
        .serve("https://github.com/touch.png", PNG);
    let engine = Engine::new(fixture.services(), manual_sync(50));
    let events = engine.subscribe();

    fetch(&engine, "github.com");
    assert_eq!(
        icons(&engine),
        [DomainIcon {
            domain: "github.com".to_owned(),
            icon: png(PNG),
        }]
    );
    assert_eq!(
        changes(&events),
        [("github.com".to_owned(), Some(png(PNG)))]
    );

    // Within a week the site is not asked again.
    let asked = fixture.certificates.requests().len();
    fixture.clock.set(1_764_547_200 + 6 * 24 * 60 * 60);
    fetch(&engine, "github.com");
    assert_eq!(fixture.certificates.requests().len(), asked);

    // After it, an unchanged icon tells nothing.
    fixture.clock.set(1_764_547_200 + 8 * 24 * 60 * 60);
    fetch(&engine, "github.com");
    assert!(fixture.certificates.requests().len() > asked);
    assert!(changes(&events).is_empty());
}

#[test]
fn a_subdomain_falls_back_to_its_parent_and_an_ico_gives_its_largest_image() {
    let fixture = Fixture::new();
    let small = encoded(&solid(16, 16, BLUE), image::ImageFormat::Png);
    let large = encoded(&solid(48, 48, RED), image::ImageFormat::Png);
    fixture.certificates.serve(
        "https://anthropic.com/favicon.ico",
        &ico(&[(16, &small), (48, &large)]),
    );
    let engine = Engine::new(fixture.services(), manual_sync(50));

    fetch(&engine, "mail.anthropic.com");
    let icons = icons(&engine);
    let [DomainIcon { domain, icon }] = icons.as_slice() else {
        panic!("one icon expected: {icons:?}");
    };
    assert_eq!(domain, "mail.anthropic.com");
    assert_eq!(pixels(icon), (48, 48, RED));
    assert_eq!(
        fixture.certificates.requests(),
        [
            "GET https://mail.anthropic.com/",
            "GET https://mail.anthropic.com/apple-touch-icon.png",
            "GET https://mail.anthropic.com/favicon.ico",
            "GET https://anthropic.com/",
            "GET https://anthropic.com/apple-touch-icon.png",
            "GET https://anthropic.com/favicon.ico",
        ]
    );
}

#[test]
fn a_site_without_an_icon_is_left_alone_for_a_day_and_no_answer_keeps_nothing() {
    let fixture = Fixture::new();
    let engine = Engine::new(fixture.services(), manual_sync(50));

    // Nothing answered (offline): nothing is kept, the next request asks.
    fetch(&engine, "example.org");
    let asked = fixture.certificates.requests().len();
    fetch(&engine, "example.org");
    assert_eq!(fixture.certificates.requests().len(), asked * 2);

    // A site that answers without an icon is left alone for a day.
    fixture
        .certificates
        .serve("https://example.org/", b"<html></html>");
    fixture
        .certificates
        .serve("https://example.org/favicon.ico", b"<html>not found</html>");
    fetch(&engine, "example.org");
    let asked = fixture.certificates.requests().len();
    fetch(&engine, "example.org");
    assert_eq!(fixture.certificates.requests().len(), asked);
    assert!(icons(&engine).is_empty());

    fixture.clock.set(1_764_547_200 + 25 * 60 * 60);
    fixture
        .certificates
        .serve("https://example.org/apple-touch-icon.png", PNG);
    fetch(&engine, "example.org");
    assert_eq!(icons(&engine).len(), 1);
}

#[test]
fn a_requested_icon_is_fetched_in_the_background() {
    let fixture = Fixture::new();
    fixture
        .certificates
        .serve("https://github.com/apple-touch-icon.png", PNG);
    let engine = Engine::new(fixture.services(), manual_sync(50));
    let events = engine.subscribe();
    engine
        .execute(Command::FetchSiteIcon {
            domain: "GitHub.com.".to_owned(),
        })
        .unwrap();
    assert_eq!(
        next_change(&events),
        ("github.com".to_owned(), Some(png(PNG)))
    );
}

fn wait_idle(events: &Receiver<Event>) {
    loop {
        if matches!(
            events.recv_blocking().unwrap(),
            Event::SyncStateChanged(AccountSync {
                state: SyncState::Idle,
                ..
            })
        ) {
            return;
        }
    }
}

/// Delivers mail from `from` and syncs.
fn arrive(fixture: &Fixture, engine: &Engine, from: &str) {
    let message = format!("From: {from}\r\nSubject: Hi\r\n\r\nBody");
    fixture
        .server
        .deliver_raw("INBOX", message.as_bytes(), unseen());
    engine.execute(Command::Sync { account: None }).unwrap();
}

#[test]
fn arriving_mail_queues_its_domain_only_while_site_icons_are_on() {
    let fixture = Fixture::new();
    fixture
        .server
        .add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fixture.configured_account("ada@example.com");
    for site in ["example.org", "example.com"] {
        fixture
            .certificates
            .serve(&format!("https://{site}/apple-touch-icon.png"), PNG);
    }
    let first_connect = fixture.server.hold_next_connect();
    let engine = Engine::new(fixture.services(), manual_sync(50));
    let events = engine.subscribe();
    first_connect.send(()).unwrap();
    wait_idle(&events);

    engine
        .execute(Command::SetSiteIcons { enabled: true })
        .unwrap();
    arrive(&fixture, &engine, "news@mail.example.org");
    assert_eq!(
        next_change(&events),
        ("mail.example.org".to_owned(), Some(png(PNG)))
    );

    // Off, a new domain's mail asks nothing.
    engine
        .execute(Command::SetSiteIcons { enabled: false })
        .unwrap();
    arrive(&fixture, &engine, "bob@example.net");
    wait_idle(&events);
    // A round's arrival hooks run after it reports idle: one more round
    // makes sure that one has ended.
    engine.execute(Command::Sync { account: None }).unwrap();
    wait_idle(&events);

    // On again, the next domain's icon comes; the one that arrived while
    // off was never asked for.
    engine
        .execute(Command::SetSiteIcons { enabled: true })
        .unwrap();
    arrive(&fixture, &engine, "carol@example.com");
    assert_eq!(
        next_change(&events),
        ("example.com".to_owned(), Some(png(PNG)))
    );
    assert!(
        !fixture
            .certificates
            .requests()
            .iter()
            .any(|request| request.contains("example.net")),
        "{:?}",
        fixture.certificates.requests()
    );
}

#[test]
fn names_that_are_not_public_domains_are_refused_without_a_request() {
    let fixture = Fixture::new();
    let engine = Engine::new(fixture.services(), manual_sync(50));
    for name in ["localhost", "a..b", "x/y.com", "-a.com", "a b.com", ""] {
        let refused = engine.execute(Command::FetchSiteIcon {
            domain: name.to_owned(),
        });
        assert!(refused.is_err(), "{name:?}");
    }
    assert!(fixture.certificates.requests().is_empty());
}

#[test]
fn hosts_stop_at_two_labels() {
    assert_eq!(
        hosts("a.b.c.example.com"),
        ["a.b.c.example.com", "b.c.example.com", "c.example.com"]
    );
    assert_eq!(
        hosts("mail.example.com"),
        ["mail.example.com", "example.com"]
    );
    assert_eq!(hosts("example.com"), ["example.com"]);
}

#[test]
fn page_icons_rank_touch_icons_then_other_icons_and_resolve_urls() {
    let page = br#"
        <LINK REL="shortcut icon" HREF="/favicon.ico">
        <link rel='icon' href='icons/a.png?v=1&amp;x=2'>
        <link rel=icon type=image/png href=//cdn.example.net/b sizes=32x32>
        <link rel="icon" href="/logo.svg">
        <link rel="mask-icon" href="/pinned.svg">
        <link rel="apple-touch-icon" href="/small.png" sizes="120x120"/>
        <link rel="apple-touch-icon" href="https://cdn.example.net/big.png" sizes="180x180">
        <link rel="icon" href="javascript:alert(1)">
        <link rel="icon" href="http://example.com/plain.png">
        <link rel="stylesheet" href="/site.css">
    "#;
    let (touch, icons) = page_icons(page, "https://example.com");
    assert_eq!(
        touch,
        [
            "https://cdn.example.net/big.png",
            "https://example.com/small.png",
        ]
    );
    assert_eq!(
        icons,
        [
            "https://example.com/logo.svg",
            "https://cdn.example.net/b",
            "https://example.com/favicon.ico",
            "https://example.com/icons/a.png?v=1&x=2",
        ]
    );
}

#[test]
fn only_https_relative_and_image_data_links_resolve() {
    assert_eq!(
        absolute("data:image/png;base64,AA", "https://a.com").as_deref(),
        Some("data:image/png;base64,AA")
    );
    assert_eq!(absolute("data:text/html,x", "https://a.com"), None);
    assert_eq!(absolute("", "https://a.com"), None);
    assert_eq!(
        absolute("x.png", "https://a.com").as_deref(),
        Some("https://a.com/x.png")
    );
}

const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];

/// A `width` × `height` image of one color.
fn solid(width: u32, height: u32, color: [u8; 4]) -> image::RgbaImage {
    image::RgbaImage::from_pixel(width, height, image::Rgba(color))
}

fn encoded(image: &image::RgbaImage, format: image::ImageFormat) -> Vec<u8> {
    let mut file = Vec::new();
    image
        .write_to(&mut std::io::Cursor::new(&mut file), format)
        .unwrap();
    file
}

/// The size of a PNG icon and its top-left pixel.
fn pixels(icon: &SiteIcon) -> (u32, u32, [u8; 4]) {
    assert_eq!(icon.media_type, "image/png");
    let image = image::load_from_memory(&icon.data.0).unwrap().into_rgba8();
    (image.width(), image.height(), image.get_pixel(0, 0).0)
}

/// A bitmap of an ICO file: `width` × `height`, `bits` per pixel, then
/// `palette` (BGRA), `pixels` (bottom-up rows, padded) and `mask`.
fn bitmap(
    width: u32,
    height: u32,
    bits: u16,
    palette: &[u8],
    pixels: &[u8],
    mask: &[u8],
) -> Vec<u8> {
    let mut dib = Vec::new();
    dib.extend(40u32.to_le_bytes());
    dib.extend(width.to_le_bytes());
    dib.extend((height * 2).to_le_bytes());
    dib.extend(1u16.to_le_bytes());
    dib.extend(bits.to_le_bytes());
    dib.extend([0; 16]);
    dib.extend(u32::try_from(palette.len() / 4).unwrap().to_le_bytes());
    dib.extend([0; 4]);
    dib.extend(palette);
    dib.extend(pixels);
    dib.extend(mask);
    dib
}

/// The size and RGBA pixels of an icon re-encoded as PNG, top row first.
fn decode(file: Vec<u8>) -> (u32, u32, Vec<u8>) {
    let icon = icon_of(file).unwrap();
    assert_eq!(icon.media_type, "image/png");
    let image = image::load_from_memory_with_format(&icon.data.0, image::ImageFormat::Png)
        .unwrap()
        .into_rgba8();
    (image.width(), image.height(), image.into_raw())
}

#[test]
fn an_ico_of_bitmaps_gives_its_largest_as_png() {
    // 32-bit, 2×2, its own alpha: bottom row first.
    let rows = [
        [0, 0, 255, 255, 0, 255, 0, 128], // bottom: red, half-green
        [255, 0, 0, 255, 0, 0, 0, 0],     // top: blue, clear
    ];
    let pixels: Vec<u8> = rows.concat();
    let large = bitmap(2, 2, 32, &[], &pixels, &[0; 8]);
    let small = bitmap(1, 1, 32, &[], &[1, 2, 3, 255], &[0, 0, 0, 0]);
    assert_eq!(
        decode(ico(&[(1, &small), (2, &large)])),
        (
            2,
            2,
            vec![
                0, 0, 255, 255, 0, 0, 0, 0, //
                255, 0, 0, 255, 0, 255, 0, 128,
            ]
        )
    );

    // 4-bit, 2×2 with a palette (black, white), bottom row first; the mask
    // clears the bottom row's black pixel.
    let palette = [0, 0, 0, 0, 255, 255, 255, 0];
    let pixels = [0x10, 0, 0, 0, 0x01, 0, 0, 0];
    let mask = [0b0100_0000, 0, 0, 0, 0, 0, 0, 0];
    assert_eq!(
        decode(ico(&[(2, &bitmap(2, 2, 4, &palette, &pixels, &mask))])),
        (
            2,
            2,
            vec![
                0, 0, 0, 255, 255, 255, 255, 255, //
                255, 255, 255, 255, 0, 0, 0, 0,
            ]
        )
    );
}

#[test]
fn an_ico_without_images_or_with_bad_offsets_gives_none() {
    assert_eq!(icon_of(ico(&[(16, b"BMPDATA")])), None);
    let mut broken = ico(&[(16, PNG)]);
    broken.truncate(30);
    assert_eq!(icon_of(broken), None);
    assert_eq!(icon_of(b"\0\0\x01\0".to_vec()), None);
}

#[test]
fn bmp_gif_and_webp_icons_are_re_encoded_as_png() {
    for format in [
        image::ImageFormat::Bmp,
        image::ImageFormat::Gif,
        image::ImageFormat::WebP,
        image::ImageFormat::Ico,
    ] {
        let file = encoded(&solid(5, 3, RED), format);
        let (width, height, pixels) = decode(file);
        assert_eq!((width, height), (5, 3), "{format:?}");
        assert_eq!(pixels.get(..4), Some(RED.as_slice()), "{format:?}");
    }
}

#[test]
fn a_large_icon_is_scaled_down_keeping_its_shape() {
    let file = encoded(&solid(1024, 512, BLUE), image::ImageFormat::Bmp);
    let (width, height, _) = decode(file);
    assert_eq!((width, height), (256, 128));
}

#[test]
fn an_svg_is_drawn_square_and_centered_without_reading_local_files() {
    let svg = br#"<?xml version="1.0"?>
        <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 10">
          <rect width="20" height="10" fill="lime"/>
          <image href="/etc/hosts.png" width="20" height="10"/>
        </svg>"#;
    let (width, height, pixels) = decode(svg.to_vec());
    assert_eq!((width, height), (256, 256));
    let at = |x: usize, y: usize| pixels.get((y * 256 + x) * 4..(y * 256 + x) * 4 + 4);
    // 20×10 drawn 256×128, centered: blank above and below.
    assert_eq!(at(128, 10), Some([0, 0, 0, 0].as_slice()));
    assert_eq!(at(128, 128), Some([0, 255, 0, 255].as_slice()));
}

#[test]
fn blank_or_unknown_files_give_no_icon() {
    let blank = encoded(&solid(4, 4, [0, 0, 0, 0]), image::ImageFormat::Gif);
    assert_eq!(icon_of(blank), None);
    assert_eq!(icon_of(b"<html>not found</html>".to_vec()), None);
    assert_eq!(icon_of(b"<svg".to_vec()), None);
}

#[test]
fn a_page_s_svg_data_url_icon_is_used() {
    let fixture = Fixture::new();
    fixture.certificates.serve(
        "https://example.org/",
        br#"<link rel="icon" href="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 1 1'%3E%3Crect width='1' height='1' fill='red'/%3E%3C/svg%3E">
            <link rel="icon" type="image/png" href="/small.png" sizes="16x16">"#,
    );
    let engine = Engine::new(fixture.services(), manual_sync(50));

    fetch(&engine, "example.org");
    let icons = icons(&engine);
    let [DomainIcon { icon, .. }] = icons.as_slice() else {
        panic!("one icon expected: {icons:?}");
    };
    assert_eq!(pixels(icon), (256, 256, RED));
    // The inline SVG outranks the small PNG; only the well-known touch
    // icon goes before it.
    assert_eq!(
        fixture.certificates.requests(),
        [
            "GET https://example.org/",
            "GET https://example.org/apple-touch-icon.png",
        ]
    );
}
