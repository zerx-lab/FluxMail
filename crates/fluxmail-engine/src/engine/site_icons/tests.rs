use async_channel::Receiver;
use fluxmail_proto::{
    AccountSync, Bytes, Command, DomainIcon, Event, MailboxRole, Query, Response, SiteIcon,
    SyncState,
};

use super::{Engine, absolute, hosts, ico_png, page_icons};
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
fn a_subdomain_falls_back_to_its_parent_and_an_ico_gives_its_largest_png() {
    let fixture = Fixture::new();
    fixture.certificates.serve(
        "https://anthropic.com/favicon.ico",
        &ico(&[(16, b"\x89PNG\r\n\x1a\nsmall"), (48, PNG), (32, b"BMP")]),
    );
    let engine = Engine::new(fixture.services(), manual_sync(50));

    fetch(&engine, "mail.anthropic.com");
    assert_eq!(
        icons(&engine),
        [DomainIcon {
            domain: "mail.anthropic.com".to_owned(),
            icon: png(PNG),
        }]
    );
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
fn page_icons_rank_touch_icons_then_raster_icons_and_resolve_urls() {
    let page = br#"
        <LINK REL="shortcut icon" HREF="/favicon.ico">
        <link rel='icon' href='icons/a.png?v=1&amp;x=2'>
        <link rel=icon type=image/png href=//cdn.example.net/b>
        <link rel="apple-touch-icon" href="/small.png" sizes="120x120"/>
        <link rel="apple-touch-icon" href="https://cdn.example.net/big.png" sizes="180x180">
        <link rel="icon" href="javascript:alert(1)">
        <link rel="icon" href="http://example.com/plain.png">
        <link rel="stylesheet" href="/site.css">
    "#;
    let (touch, raster) = page_icons(page, "https://example.com");
    assert_eq!(
        touch,
        [
            "https://cdn.example.net/big.png",
            "https://example.com/small.png",
        ]
    );
    assert_eq!(
        raster,
        [
            "https://example.com/icons/a.png?v=1&x=2",
            "https://cdn.example.net/b",
        ]
    );
}

#[test]
fn only_https_and_relative_links_resolve() {
    assert_eq!(absolute("data:image/png;base64,AA", "https://a.com"), None);
    assert_eq!(absolute("", "https://a.com"), None);
    assert_eq!(
        absolute("x.png", "https://a.com").as_deref(),
        Some("https://a.com/x.png")
    );
}

#[test]
fn an_ico_without_png_images_or_with_bad_offsets_gives_none() {
    assert_eq!(ico_png(&ico(&[(16, b"BMPDATA")])), None);
    let mut broken = ico(&[(16, PNG)]);
    broken.truncate(30);
    assert_eq!(ico_png(&broken), None);
    assert_eq!(ico_png(b"\0\0\x01\0"), None);
}
