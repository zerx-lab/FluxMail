use async_channel::Receiver;
use fluxmail_proto::{
    AccountSync, Bytes, Command, ContactEmail, ContactFields, ContactPhoto, DomainIcon, Event,
    MailboxRole, Query, Response, SiteIcon, SyncState,
};

use super::{
    DOMAINS_PER_ROUND, Engine, Fetched, MAX_FAILED, MAX_ICON, MAX_LINKS, QueueState, Url, enqueue,
    hosts, icon_of, learn_arrivals, page_icons,
};
use crate::testing::{Fixture, manual_sync, unseen};

/// One red pixel.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\0\x01\0\0\0\x01\x08\x02\0\0\0\
    \x90wS\xde\0\0\0\x0cIDATx\xdac\xf8\xcf\xc0\0\0\x03\x01\x01\0\xf7\x03AC\0\0\0\0IEND\xaeB`\x82";
const DAY: i64 = 24 * 60 * 60;
/// When a [`Fixture`]'s clock starts.
const START: i64 = 1_764_547_200;

fn icons(engine: &Engine) -> Vec<DomainIcon> {
    match engine.query(Query::SiteIcons).unwrap() {
        Response::SiteIcons(icons) => icons,
        response => panic!("unexpected response: {response:?}"),
    }
}

/// Fetches the domain's icon in place of the queue.
fn fetch(engine: &Engine, domain: &str) {
    let stops = engine.shared.site_icon_queue.state().stops;
    super::fetch(&engine.shared, domain, stops).unwrap();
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

/// Serves a site at `host` with a touch icon its page does not name.
fn serve_site(fixture: &Fixture, host: &str) {
    let site = &fixture.certificates;
    site.serve(&format!("https://{host}/"), b"<html></html>");
    site.serve(&format!("https://{host}/apple-touch-icon.png"), PNG);
}

/// The domains whose icon is known.
fn known(engine: &Engine) -> Vec<String> {
    icons(engine).into_iter().map(|icon| icon.domain).collect()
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
    fixture.clock.set(START + 6 * DAY);
    fetch(&engine, "github.com");
    assert_eq!(fixture.certificates.requests().len(), asked);

    // After it, an unchanged icon tells nothing.
    fixture.clock.set(START + 8 * DAY);
    fetch(&engine, "github.com");
    assert!(fixture.certificates.requests().len() > asked);
    assert!(changes(&events).is_empty());
}

#[test]
fn a_subdomain_falls_back_to_its_parent_and_an_ico_gives_its_largest_image() {
    let fixture = Fixture::new();
    let small = encoded(&solid(16, 16, BLUE), image::ImageFormat::Png);
    let large = encoded(&solid(48, 48, RED), image::ImageFormat::Png);
    let site = &fixture.certificates;
    site.serve("https://anthropic.com/", b"<html></html>");
    site.serve(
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
            // Nothing listens there: one more request makes sure.
            "GET https://mail.anthropic.com/",
            "GET https://mail.anthropic.com/favicon.ico",
            "GET https://anthropic.com/",
            "GET https://anthropic.com/apple-touch-icon.png",
            "GET https://anthropic.com/favicon.ico",
        ]
    );
}

#[test]
fn a_page_s_links_start_from_where_its_redirects_led() {
    let fixture = Fixture::new();
    let site = &fixture.certificates;
    // Every path of the bare domain leads to the front page elsewhere.
    let page = br#"<link rel="apple-touch-icon" href="/assets/touch.png">"#;
    for path in [
        "",
        "assets/touch.png",
        "apple-touch-icon.png",
        "favicon.ico",
    ] {
        site.redirect(
            &format!("https://example.com.cn/{path}"),
            "https://www.example.com/cn/?from=apex",
            page,
        );
    }
    site.serve("https://www.example.com/assets/touch.png", PNG);
    let engine = Engine::new(fixture.services(), manual_sync(50));

    fetch(&engine, "notice.example.com.cn");
    assert_eq!(known(&engine), ["notice.example.com.cn"]);
    assert_eq!(
        site.requests(),
        [
            "GET https://notice.example.com.cn/",
            "GET https://notice.example.com.cn/favicon.ico",
            "GET https://example.com.cn/",
            "GET https://www.example.com/assets/touch.png",
        ]
    );
}

#[test]
fn a_relative_link_may_climb_past_the_root() {
    let fixture = Fixture::new();
    let site = &fixture.certificates;
    site.serve(
        "https://cloud.example.org/",
        br#"<link rel="icon" type="image/x-icon" href="../static/home/icon.png">"#,
    );
    site.serve("https://cloud.example.org/static/home/icon.png", PNG);
    let engine = Engine::new(fixture.services(), manual_sync(50));

    fetch(&engine, "notice.cloud.example.org");
    assert_eq!(known(&engine), ["notice.cloud.example.org"]);
}

#[test]
fn a_subdomain_that_leads_to_another_s_service_is_passed_over() {
    let fixture = Fixture::new();
    let site = &fixture.certificates;
    let service = br#"<link rel="icon" href="https://webmail.example.net/logo.png">"#;
    site.redirect(
        "https://mail.example.org/",
        "https://webmail.example.net/sign-in",
        service,
    );
    site.serve("https://webmail.example.net/logo.png", b"theirs");
    let engine = Engine::new(fixture.services(), manual_sync(50));

    // The sender's own site has the say.
    serve_site(&fixture, "example.org");
    fetch(&engine, "mail.example.org");
    assert_eq!(known(&engine), ["mail.example.org"]);
    assert!(
        !site
            .requests()
            .iter()
            .any(|request| request.contains("webmail"))
    );

    // So it has when only the icon leads there.
    site.redirect(
        "https://files.example.org/favicon.ico",
        "https://drive.example.net/favicon.ico",
        &encoded(&solid(8, 8, BLUE), image::ImageFormat::Png),
    );
    fetch(&engine, "files.example.org");
    assert_eq!(icons(&engine).len(), 2);
    assert!(icons(&engine).iter().all(|known| known.icon == png(PNG)));
    // An icon its own page keeps elsewhere is its own.
    site.serve(
        "https://shop.example.org/",
        br#"<link rel="icon" href="https://cdn.example.net/shop.png">"#,
    );
    let shop = encoded(&solid(8, 8, RED), image::ImageFormat::Png);
    site.serve("https://cdn.example.net/shop.png", &shop);
    fetch(&engine, "shop.example.org");
    assert!(icons(&engine).contains(&DomainIcon {
        domain: "shop.example.org".to_owned(),
        icon: png(&shop),
    }));

    // Where the registered domain itself leads is its owner's site.
    site.redirect(
        "https://old.example/",
        "https://new.example.net/",
        br#"<link rel="icon" href="/logo.png">"#,
    );
    site.serve("https://new.example.net/logo.png", PNG);
    fetch(&engine, "old.example");
    assert!(known(&engine).contains(&"old.example".to_owned()));
}

#[test]
fn a_subdomain_that_leads_to_the_main_site_shows_what_that_one_would() {
    let fixture = Fixture::new();
    let site = &fixture.certificates;
    // The main site keeps its icons elsewhere, and names the usual port.
    site.redirect(
        "https://secure.example.org/",
        "https://www.example.org:443/",
        b"<html></html>",
    );
    site.redirect(
        "https://www.example.org/apple-touch-icon.png",
        "https://static.example.net/touch.png",
        PNG,
    );
    let engine = Engine::new(fixture.services(), manual_sync(50));
    fetch(&engine, "secure.example.org");
    assert_eq!(known(&engine), ["secure.example.org"]);

    // Read once, it is not read again under its own name.
    site.refuse("https://www.example.org/apple-touch-icon.png", 404);
    fetch(&engine, "example.org");
    let asked = |url: &str| {
        let get = format!("GET {url}");
        site.requests()
            .iter()
            .filter(|asked| **asked == get)
            .count()
    };
    let before = asked("https://www.example.org/");
    site.redirect(
        "https://example.org/",
        "https://www.example.org:443/",
        b"<html></html>",
    );
    fixture.clock.set(START + 2 * DAY);
    fetch(&engine, "example.org");
    assert_eq!(asked("https://www.example.org/"), before);
}

#[test]
fn an_icon_that_leads_to_the_main_site_does_not_hide_it() {
    let fixture = Fixture::new();
    let site = &fixture.certificates;
    site.serve("https://news.example.edu.cn/", b"<html></html>");
    for path in ["apple-touch-icon.png", "favicon.ico"] {
        site.redirect(
            &format!("https://news.example.edu.cn/{path}"),
            "https://www.example.edu.cn/",
            b"<html></html>",
        );
    }
    serve_site(&fixture, "www.example.edu.cn");
    let engine = Engine::new(fixture.services(), manual_sync(50));

    fetch(&engine, "news.example.edu.cn");
    assert_eq!(known(&engine), ["news.example.edu.cn"]);
}

#[test]
fn a_silent_port_does_not_hide_the_rest_of_its_host() {
    let fixture = Fixture::new();
    let site = &fixture.certificates;
    let links: String = (0..MAX_FAILED)
        .map(|at| format!("<link rel=icon sizes=99x99 href=//example.org:8080/{at}>"))
        .collect();
    site.serve("https://example.org/", links.as_bytes());
    site.serve("https://example.org/favicon.ico", PNG);
    let engine = Engine::new(fixture.services(), manual_sync(50));

    fetch(&engine, "example.org");
    assert_eq!(known(&engine), ["example.org"]);
}

#[test]
fn a_domain_whose_site_is_only_under_www_shows_its_icon() {
    let fixture = Fixture::new();
    serve_site(&fixture, "www.example.edu.cn");
    let engine = Engine::new(fixture.services(), manual_sync(50));

    fetch(&engine, "news.example.edu.cn");
    assert_eq!(known(&engine), ["news.example.edu.cn"]);
    // `edu.cn` is nobody's own domain.
    assert_eq!(
        fixture.certificates.requests(),
        [
            "GET https://news.example.edu.cn/",
            "GET https://news.example.edu.cn/favicon.ico",
            "GET https://example.edu.cn/",
            "GET https://example.edu.cn/favicon.ico",
            "GET https://www.example.edu.cn/",
            "GET https://www.example.edu.cn/apple-touch-icon.png",
        ]
    );

    // Nor does a bare domain with a page of its own hide it.
    fixture
        .certificates
        .serve("https://example.org/", b"<html>Moved</html>");
    for path in ["apple-touch-icon.png", "favicon.ico"] {
        fixture
            .certificates
            .refuse(&format!("https://example.org/{path}"), 404);
    }
    serve_site(&fixture, "www.example.org");
    fetch(&engine, "example.org");
    assert_eq!(known(&engine), ["example.org", "news.example.edu.cn"]);
}

#[test]
fn an_icon_stays_while_its_own_site_fails() {
    let fixture = Fixture::new();
    let site = &fixture.certificates;
    serve_site(&fixture, "news.example.org");
    let engine = Engine::new(fixture.services(), manual_sync(50));
    fetch(&engine, "news.example.org");

    // The site above it is fine, and has no icon.
    for path in ["", "apple-touch-icon.png", "favicon.ico"] {
        site.refuse(&format!("https://news.example.org/{path}"), 503);
        site.refuse(&format!("https://example.org/{path}"), 404);
    }
    site.serve("https://example.org/", b"<html></html>");
    fixture.clock.set(START + 8 * DAY);
    fetch(&engine, "news.example.org");
    assert_eq!(known(&engine), ["news.example.org"]);
}

#[test]
fn the_main_site_s_icon_does_not_replace_that_of_a_site_that_is_down() {
    let fixture = Fixture::new();
    let site = &fixture.certificates;
    let main = encoded(&solid(8, 8, BLUE), image::ImageFormat::Png);
    serve_site(&fixture, "news.example.org");
    site.serve("https://example.org/", b"<html></html>");
    site.serve("https://example.org/favicon.ico", &main);
    let engine = Engine::new(fixture.services(), manual_sync(50));
    fetch(&engine, "news.example.org");
    for path in ["", "apple-touch-icon.png", "favicon.ico"] {
        site.refuse(&format!("https://news.example.org/{path}"), 503);
    }
    fixture.clock.set(START + 8 * DAY);
    fetch(&engine, "news.example.org");
    assert_eq!(icons(&engine).first().unwrap().icon, png(PNG));

    // It stands in where none is known, and once the site is gone for good.
    site.refuse("https://shop.example.org/", 503);
    fetch(&engine, "shop.example.org");
    for path in ["", "apple-touch-icon.png", "favicon.ico"] {
        site.refuse(&format!("https://news.example.org/{path}"), 410);
    }
    fixture.clock.set(START + 16 * DAY);
    fetch(&engine, "news.example.org");
    assert_eq!(known(&engine), ["news.example.org", "shop.example.org"]);
    assert!(icons(&engine).iter().all(|known| known.icon == png(&main)));
}

#[test]
fn an_icon_refused_for_a_subdomain_still_serves_the_main_site() {
    let fixture = Fixture::new();
    let site = &fixture.certificates;
    let page = br#"<link rel="icon" href="https://example.org/logo.png">"#;
    site.serve("https://news.example.org/", page);
    site.serve("https://example.org/", page);
    site.redirect(
        "https://example.org/logo.png",
        "https://cdn.example.net/logo.png",
        PNG,
    );
    // Here the subdomain's own icon leads to the one the main site names.
    site.redirect(
        "https://mail.example.com/favicon.ico",
        "https://cdn.example.net/com.png",
        PNG,
    );
    site.serve(
        "https://example.com/",
        br#"<link rel="icon" href="https://cdn.example.net/com.png">"#,
    );
    site.serve("https://cdn.example.net/com.png", PNG);
    let engine = Engine::new(fixture.services(), manual_sync(50));
    fetch(&engine, "news.example.org");
    fetch(&engine, "mail.example.com");
    assert_eq!(known(&engine), ["mail.example.com", "news.example.org"]);
}

#[test]
fn a_subdomain_s_icon_that_leads_away_is_not_the_main_site_s() {
    let fixture = Fixture::new();
    let site = &fixture.certificates;
    site.redirect(
        "https://mail.example.org/",
        "https://www.example.org/",
        b"<html></html>",
    );
    site.redirect(
        "https://mail.example.org/favicon.ico",
        "https://webmail.example.net/favicon.ico",
        PNG,
    );
    let engine = Engine::new(fixture.services(), manual_sync(50));
    fetch(&engine, "mail.example.org");
    assert!(icons(&engine).is_empty());
}

#[test]
fn an_error_is_final_only_when_it_says_so() {
    let fixture = Fixture::new();
    let site = &fixture.certificates;
    let gone = |host: &str| {
        for path in ["", "apple-touch-icon.png", "favicon.ico"] {
            site.refuse(&format!("https://{host}/{path}"), 404);
        }
    };
    for host in ["news.example.org", "example.org", "www.example.org"] {
        gone(host);
    }
    // There is no home page, only an icon.
    site.serve("https://news.example.org/favicon.ico", PNG);
    let engine = Engine::new(fixture.services(), manual_sync(50));
    fetch(&engine, "news.example.org");
    assert_eq!(known(&engine), ["news.example.org"]);

    // Its home page leads to a service that fails.
    gone("news.example.org");
    let page = "https://news.example.org/";
    site.answer(page, "https://service.example.net/", 503, b"");
    fixture.clock.set(START + 8 * DAY);
    fetch(&engine, "news.example.org");
    assert_eq!(known(&engine), ["news.example.org"]);

    gone("news.example.org");
    fixture.clock.set(START + 16 * DAY);
    fetch(&engine, "news.example.org");
    assert!(icons(&engine).is_empty());
}

#[test]
fn a_search_cut_off_midway_is_made_again_soon() {
    let fixture = Fixture::new();
    // The network goes once the home page is read.
    fixture
        .certificates
        .serve("https://example.org/", b"<html></html>");
    let engine = Engine::new(fixture.services(), manual_sync(50));
    let fetched = super::fetch(&engine.shared, "example.org", 0).unwrap();
    assert_eq!(fetched, Fetched::Unanswered);
}

#[test]
fn a_domain_another_round_had_asked_meanwhile_waits() {
    let fixture = Fixture::new();
    let engine = Engine::new(fixture.services(), manual_sync(50));
    engine.set_site_icons(true);
    let postpone = || {
        let mut queue = engine.shared.site_icon_queue.state();
        queue.postpone("example.org".to_owned(), START);
    };
    postpone();
    enqueue(&engine.shared, "example.org".to_owned(), true);
    wait_asked(&engine);
    assert!(fixture.certificates.requests().is_empty());
    fixture.clock.set(START + 61);
    enqueue(&engine.shared, "example.org".to_owned(), true);
    wait_asked(&engine);
    assert!(!fixture.certificates.requests().is_empty());
}

#[test]
fn few_of_a_page_s_links_are_tried() {
    let fixture = Fixture::new();
    let site = &fixture.certificates;
    let links = |count: u32| -> String {
        (0..count)
            .map(|at| format!("<link rel=icon href=https://victim.example/{at}>"))
            .collect()
    };
    // Each is asked for in vain, then each is not even answered.
    site.serve("https://refused.example/", links(1000).as_bytes());
    for at in 0..1000 {
        site.refuse(&format!("https://victim.example/{at}"), 404);
    }
    let engine = Engine::new(fixture.services(), manual_sync(50));
    let victims = || {
        site.requests()
            .iter()
            .filter(|request| request.contains("victim"))
            .count()
    };
    fetch(&engine, "refused.example");
    assert_eq!(victims(), MAX_LINKS);
    for at in 0..1000 {
        site.cut(&format!("https://victim.example/{at}"));
    }
    site.serve("https://silent.example/", links(1000).as_bytes());
    fetch(&engine, "silent.example");
    assert!(victims() <= MAX_LINKS + MAX_FAILED);
}

#[test]
fn the_host_s_own_icon_serves_where_the_site_it_leads_to_has_none() {
    let fixture = Fixture::new();
    let site = &fixture.certificates;
    site.redirect(
        "https://example.org/",
        "https://sign-in.example.org/",
        b"<html></html>",
    );
    site.serve("https://example.org/favicon.ico", PNG);
    // A home page that is refused does not hide the icon beside it.
    site.refuse("https://example.net/", 403);
    site.serve("https://example.net/favicon.ico", PNG);
    let engine = Engine::new(fixture.services(), manual_sync(50));

    fetch(&engine, "example.org");
    fetch(&engine, "example.net");
    assert_eq!(known(&engine), ["example.net", "example.org"]);
}

#[test]
fn an_http_error_is_an_answer_that_holds_for_a_day() {
    let fixture = Fixture::new();
    let site = &fixture.certificates;
    for host in ["example.org", "www.example.org"] {
        for path in ["", "apple-touch-icon.png", "favicon.ico"] {
            site.refuse(&format!("https://{host}/{path}"), 417);
        }
    }
    let engine = Engine::new(fixture.services(), manual_sync(50));

    fetch(&engine, "example.org");
    let asked = site.requests().len();
    assert_eq!(asked, 6);
    fetch(&engine, "example.org");
    assert_eq!(site.requests().len(), asked);

    fixture.clock.set(START + 2 * DAY);
    fetch(&engine, "example.org");
    assert_eq!(site.requests().len(), asked * 2);
}

#[test]
fn a_known_icon_is_kept_in_doubt_and_goes_with_its_removal() {
    const HOSTS: [&str; 3] = ["news.example.org", "example.org", "www.example.org"];
    let fixture = Fixture::new();
    let site = &fixture.certificates;
    let long = " ".repeat(super::MAX_PAGE + 1);
    // Every host has a page, and none an icon.
    let remove = || {
        for host in HOSTS {
            site.serve(&format!("https://{host}/"), b"<html></html>");
            site.serve(&format!("https://{host}/favicon.ico"), b"<html></html>");
            site.refuse(&format!("https://{host}/apple-touch-icon.png"), 404);
        }
    };
    let engine = Engine::new(fixture.services(), manual_sync(50));
    let events = engine.subscribe();
    let mut now = START;
    let mut look = || {
        now += 8 * DAY;
        fixture.clock.set(now);
        fetch(&engine, "news.example.org");
        changes(&events)
    };
    for host in HOSTS {
        let page = &format!("https://{host}/");
        let icon = &format!("https://{host}/apple-touch-icon.png");
        let doubts: [(&str, &dyn Fn()); 9] = [
            ("a silent host", &|| {
                for path in ["", "apple-touch-icon.png", "favicon.ico"] {
                    site.cut(&format!("https://{host}/{path}"));
                }
            }),
            ("a page that fails", &|| site.refuse(page, 503)),
            ("a page that is refused", &|| site.refuse(page, 403)),
            ("a challenge", &|| site.answer(page, page, 202, b"")),
            ("an empty page", &|| site.serve(page, b"")),
            ("a page too long", &|| site.serve(page, long.as_bytes())),
            ("a silent icon", &|| site.cut(icon)),
            ("an icon that fails", &|| site.refuse(icon, 500)),
            ("too many requests", &|| site.refuse(icon, 429)),
        ];
        for (doubt, cause) in doubts {
            remove();
            site.serve(icon, PNG);
            look();
            assert_eq!(known(&engine), ["news.example.org"], "{doubt} at {host}");
            remove();
            cause();
            assert_eq!(look(), [], "{doubt} at {host}");
        }
        remove();
        assert_eq!(look(), [("news.example.org".to_owned(), None)], "{host}");
    }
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

    fixture.clock.set(START + DAY + 1);
    fixture
        .certificates
        .serve("https://example.org/apple-touch-icon.png", PNG);
    fetch(&engine, "example.org");
    assert_eq!(icons(&engine).len(), 1);
}

#[test]
fn a_requested_icon_is_fetched_in_the_background() {
    let fixture = Fixture::new();
    serve_site(&fixture, "github.com");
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

/// Waits until every queued domain was asked.
fn wait_asked(engine: &Engine) {
    while !engine.shared.site_icon_queue.state().known.is_empty() {
        std::thread::yield_now();
    }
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

/// Syncs once more, and makes sure that round has ended: its arrival hooks
/// run after it reports idle, so another one follows. One more makes up for
/// that of an [`arrive`], which nobody waited for. Drops the events.
fn sync_round(engine: &Engine, events: &Receiver<Event>) {
    for _ in 0..3 {
        engine.execute(Command::Sync { account: None }).unwrap();
        wait_idle(events);
    }
}

#[test]
fn a_domain_nothing_answered_for_is_asked_again_after_good_rounds() {
    let fixture = Fixture::new();
    fixture
        .server
        .add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fixture.configured_account("ada@example.com");
    let first_connect = fixture.server.hold_next_connect();
    let engine = Engine::new(fixture.services(), manual_sync(50));
    let events = engine.subscribe();
    first_connect.send(()).unwrap();
    wait_idle(&events);
    let site_icons = |enabled| {
        engine.execute(Command::SetSiteIcons { enabled }).unwrap();
    };
    let asked = || fixture.certificates.requests().len();
    site_icons(true);
    engine
        .execute(Command::FetchSiteIcon {
            domain: "example.org".to_owned(),
        })
        .unwrap();
    wait_asked(&engine);
    let once = asked();

    // Not at once, and later only when icons are on.
    sync_round(&engine, &events);
    assert_eq!(asked(), once);
    // Nor does its new mail have it asked before its time.
    arrive(&fixture, &engine, "bob@example.org");
    sync_round(&engine, &events);
    wait_asked(&engine);
    assert_eq!(asked(), once);
    fixture.clock.set(START + 61);
    site_icons(false);
    sync_round(&engine, &events);
    wait_asked(&engine);
    assert_eq!(asked(), once);
    site_icons(true);
    sync_round(&engine, &events);
    wait_asked(&engine);
    assert_eq!(asked(), once * 2);

    // Still nothing: the next time is much later.
    fixture.clock.set(START + 10 * 60);
    sync_round(&engine, &events);
    wait_asked(&engine);
    assert_eq!(asked(), once * 2);
    serve_site(&fixture, "example.org");
    fixture.clock.set(START + 40 * 60);
    sync_round(&engine, &events);
    wait_asked(&engine);
    assert_eq!(known(&engine), ["example.org"]);
    assert!(engine.shared.site_icon_queue.state().postponed.is_empty());
}

#[test]
fn a_domain_that_never_answers_is_asked_ever_less_often_then_forgotten() {
    let mut queue = QueueState::default();
    let mut now = START;
    for wait in [60, 30 * 60, DAY] {
        queue.postpone("example.org".to_owned(), now);
        assert!(queue.due(now + wait - 1).is_empty(), "{wait}");
        // That its turn did not come changes nothing.
        queue.put_off("example.org".to_owned(), now + wait - 1);
        now += wait;
        assert_eq!(queue.due(now), ["example.org"], "{wait}");
    }
    queue.postpone("example.org".to_owned(), now);
    assert!(queue.postponed.is_empty());

    // However many wait, a round has few of them asked.
    for at in 0..500 {
        queue.postpone(format!("{at}.example"), now);
    }
    assert_eq!(queue.due(now + 60).len(), DOMAINS_PER_ROUND);
}

#[test]
fn postponed_domains_wait_for_a_round_that_reached_its_server() {
    let fixture = Fixture::new();
    let engine = Engine::new(fixture.services(), manual_sync(50));
    engine.set_site_icons(true);
    let account = fluxmail_proto::AccountId::new(1);
    engine
        .shared
        .site_icon_queue
        .state()
        .postpone("example.org".to_owned(), START);
    fixture.clock.set(START + 61);

    learn_arrivals(&engine.shared, account, &[], false).unwrap();
    wait_asked(&engine);
    assert!(fixture.certificates.requests().is_empty());
    learn_arrivals(&engine.shared, account, &[], true).unwrap();
    wait_asked(&engine);
    assert!(!fixture.certificates.requests().is_empty());
}

#[test]
fn nothing_more_is_asked_once_icons_are_turned_off() {
    let fixture = Fixture::new();
    serve_site(&fixture, "example.org");
    let engine = Engine::new(fixture.services(), manual_sync(50));
    engine.set_site_icons(true);
    // One domain is being asked, one waits.
    let (began, release) = fixture.certificates.hold_next_get();
    engine.fetch_site_icon("news.example.org").unwrap();
    began.recv().unwrap();
    {
        let mut queue = engine.shared.site_icon_queue.state();
        queue.pending.push_back("example.net".to_owned());
        queue.known.insert("example.net".to_owned());
    }
    engine
        .execute(Command::SetSiteIcons { enabled: false })
        .unwrap();
    release.send(()).unwrap();
    wait_asked(&engine);
    // Mail that was being looked at meanwhile adds nothing.
    enqueue(&engine.shared, "example.com".to_owned(), true);
    wait_asked(&engine);
    assert_eq!(
        fixture.certificates.requests(),
        ["GET https://news.example.org/"]
    );
    let mut due = engine.shared.site_icon_queue.state().due(START + 61);
    due.sort();
    assert_eq!(due, ["example.net", "news.example.org"]);

    // What the app shows is still asked for, as nothing else stops it.
    engine.fetch_site_icon("news.example.org").unwrap();
    wait_asked(&engine);
    assert_eq!(known(&engine), ["news.example.org"]);
}

#[test]
fn a_search_that_was_stopped_keeps_nothing() {
    let fixture = Fixture::new();
    let engine = Engine::new(fixture.services(), manual_sync(50));
    engine.set_site_icons(false);
    let fetched = super::fetch(&engine.shared, "example.org", 0).unwrap();
    assert_eq!(fetched, Fetched::Stopped);
    assert!(fixture.certificates.requests().is_empty());
}

#[test]
fn a_sender_with_a_photo_has_no_icon_fetched() {
    let fixture = Fixture::new();
    fixture
        .server
        .add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fixture.configured_account("ada@example.com");
    serve_site(&fixture, "example.org");
    serve_site(&fixture, "example.net");
    let first_connect = fixture.server.hold_next_connect();
    let engine = Engine::new(fixture.services(), manual_sync(50));
    let events = engine.subscribe();
    first_connect.send(()).unwrap();
    wait_idle(&events);
    engine
        .execute(Command::SetSiteIcons { enabled: true })
        .unwrap();
    engine
        .execute(Command::AddContact {
            fields: ContactFields {
                name: "Grace".to_owned(),
                emails: vec![ContactEmail {
                    address: "grace@example.org".to_owned(),
                    label: None,
                }],
                photo: Some(ContactPhoto {
                    media_type: "image/png".to_owned(),
                    data: Bytes(PNG.to_vec()),
                }),
                ..ContactFields::default()
            },
            account: None,
            group: None,
        })
        .unwrap();

    arrive(&fixture, &engine, "Grace@Example.org");
    arrive(&fixture, &engine, "bob@example.net");
    assert_eq!(next_change(&events).0, "example.net");
    sync_round(&engine, &events);
    wait_asked(&engine);
    assert_eq!(known(&engine), ["example.net"]);
}

#[test]
fn arriving_mail_queues_its_domain_only_while_site_icons_are_on() {
    let fixture = Fixture::new();
    fixture
        .server
        .add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fixture.configured_account("ada@example.com");
    for host in ["example.org", "example.com"] {
        serve_site(&fixture, host);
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
    for name in [
        "localhost",
        "a..b",
        "x/y.com",
        "-a.com",
        "a b.com",
        "",
        // Addresses to a browser: the last one of this machine.
        "192.0.2.1",
        "pay.1.1",
        "x.0x7f",
    ] {
        let refused = engine.execute(Command::FetchSiteIcon {
            domain: name.to_owned(),
        });
        assert!(refused.is_err(), "{name:?}");
    }
    assert!(fixture.certificates.requests().is_empty());
}

#[test]
fn hosts_end_with_the_registered_domain_and_its_www() {
    for (domain, expected) in [
        (
            "a.b.c.example.com",
            &[
                "a.b.c.example.com",
                "b.c.example.com",
                "example.com",
                "www.example.com",
            ][..],
        ),
        (
            "mail.example.co.uk",
            &["mail.example.co.uk", "example.co.uk", "www.example.co.uk"],
        ),
        ("example.com", &["example.com", "www.example.com"]),
        ("www.example.com", &["www.example.com", "example.com"]),
        // Others register theirs beside and under these, `www` too.
        ("shop.github.io", &["shop.github.io", "www.shop.github.io"]),
        ("co.uk", &["co.uk"]),
    ] {
        assert_eq!(hosts(domain), expected, "{domain}");
    }
}

fn url(text: &str) -> Url {
    Url::parse(text).unwrap()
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
        <link rel="stylesheet" href="/site.css">
    "#;
    let icons = page_icons(page, &url("https://example.com/"));
    assert!(icons.whole);
    assert_eq!(
        icons.touch,
        [
            "https://cdn.example.net/big.png",
            "https://example.com/small.png",
        ]
    );
    assert_eq!(
        icons.others,
        [
            "https://example.com/logo.svg",
            "https://cdn.example.net/b",
            "https://example.com/favicon.ico",
            "https://example.com/icons/a.png?v=1&x=2",
        ]
    );
}

#[test]
fn page_icons_are_asked_over_https_or_held_in_the_page() {
    let page = br#"
        <link rel="icon" href="javascript:alert(1)">
        <link rel="icon" href="data:text/html,x">
        <link rel="icon" href="">
        <link rel="icon">
        <link rel="icon" href="http://example.com/plain.png">
        <link rel="icon" href="DATA:image/png;base64,AA" sizes="16x16">
        <link rel="icon" href="/several.ico" sizes="16x16 48x48 32x32">
    "#;
    assert_eq!(
        page_icons(page, &url("http://example.com/")).others,
        [
            "https://example.com/several.ico",
            "data:image/png;base64,AA",
            "https://example.com/plain.png",
        ]
    );
}

#[test]
fn a_page_is_read_to_its_end_but_only_so_far() {
    let read = |page: &str| page_icons(page.as_bytes(), &url("https://example.com/"));
    let icon = |name: &str| format!("<link rel=\"icon\" href=\"/{name}.png\">");
    let named = |name: &str| vec![format!("https://example.com/{name}.png")];

    // Servers that send a page in pieces name its icon in the body.
    let styles = format!("<style>{}</style>", "a{b:c}".repeat(200_000));
    let page = format!("{styles}<body><p>Hello</p>{}</body>", icon("late"));
    let icons = read(&page);
    assert_eq!((icons.others, icons.whole), (named("late"), true));

    // A long tag of few attributes is read, and a long comment.
    let page = format!(
        "<!--{}--><link rel=icon href=\"data:image/png;base64,{}\">{}",
        "a word ".repeat(8_000),
        "iVBORw0KGgo/".repeat(8_000),
        icon("after")
    );
    let icons = read(&page);
    assert!(icons.whole);
    assert_eq!(icons.others.len(), 2);

    // What is past the end may name one.
    let icons = read(&format!("{}{styles}{styles}", icon("early")));
    assert_eq!((icons.others, icons.whole), (named("early"), false));

    // Comparing every attribute with all before it would take minutes here:
    // the test runner's time limit ends that.
    let mut tag = format!("{}<link ", icon("early"));
    for at in 0..300_000 {
        tag.push_str(&format!("a{at:x} a "));
    }
    let icons = read(&tag);
    assert_eq!((icons.others, icons.whole), (named("early"), false));
}

#[test]
fn page_icons_are_read_as_a_browser_reads_the_page() {
    let links =
        |page: &str| page_icons(page.as_bytes(), &url("https://example.com/en/home")).others;
    let icon = r#"<link rel="icon" href="icon.png">"#;
    for (page, expected) in [
        (icon.to_owned(), "https://example.com/en/icon.png"),
        (
            format!("{icon}<base target=\"_blank\"><base href=\"/static/\"><base href=\"/b/\">"),
            "https://example.com/static/icon.png",
        ),
        // A base that is none leaves the page's own.
        (
            format!("<base href=\"data:,\">{icon}"),
            "https://example.com/en/icon.png",
        ),
        (
            format!(
                "<!-- <link rel=\"icon\" href=\"old.png\"> -->
                <title><link rel=\"icon\" href=\"title.png\"></title>
                <script>write('<link rel=\"icon\" href=\"script.png\">')</script>{icon}"
            ),
            "https://example.com/en/icon.png",
        ),
        (
            "<link rel=\"icon\" title=\"a > b\" href=\"&#47;a&amp;b c.png\">".to_owned(),
            "https://example.com/a&b%20c.png",
        ),
        (
            "<link rel=\"icon\" href=\"data:image/svg+xml,<svg><path d='M0 0'/></svg>\">"
                .to_owned(),
            "data:image/svg+xml,<svg><path d='M0 0'/></svg>",
        ),
    ] {
        assert_eq!(links(&page), [expected], "{page}");
    }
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
    let whole = ico(&[(8, &encoded(&solid(8, 8, RED), image::ImageFormat::Png))]);
    assert!(icon_of(whole.clone()).is_some());
    let mut broken = whole;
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
fn an_svg_is_drawn_square_and_centered() {
    let svg = br#"<?xml version="1.0"?>
        <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 10">
          <rect width="20" height="10" fill="lime"/>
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
    for format in [image::ImageFormat::Gif, image::ImageFormat::Png] {
        let blank = encoded(&solid(4, 4, [0, 0, 0, 0]), format);
        assert_eq!(icon_of(blank), None, "{format:?}");
    }
    // What only starts like an image is none.
    assert_eq!(icon_of(PNG[..40].to_vec()), None);
    assert_eq!(icon_of(vec![0xff, 0xd8, 0xff, 0xe0]), None);
    assert_eq!(icon_of(b"<html>not found</html>".to_vec()), None);
    assert_eq!(icon_of(b"<svg".to_vec()), None);
}

#[test]
fn a_png_is_kept_as_it_is_unless_it_is_too_large_a_file() {
    let small = encoded(&solid(300, 300, RED), image::ImageFormat::Png);
    assert_eq!(icon_of(small.clone()), Some(png(&small)));

    // Noise does not compress.
    let mut seed = 1_u32;
    let noise = image::RgbaImage::from_fn(512, 512, |_, _| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let [a, b, c, _] = seed.to_be_bytes();
        image::Rgba([a, b, c, 255])
    });
    let large = encoded(&noise, image::ImageFormat::Png);
    assert!(large.len() > MAX_ICON);
    let (width, height, _) = decode(large);
    assert_eq!((width, height), (256, 256));
}

#[test]
fn an_svg_that_would_overflow_the_stack_is_not_drawn() {
    let nested = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 9 9">{}<rect width="9" height="9"/>{}</svg>"#,
        r#"<svg viewBox="0 0 9 9">"#.repeat(1000),
        "</svg>".repeat(1000)
    );
    assert_eq!(icon_of(nested.into_bytes()), None);
    let circle = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 9 9">
        <mask id="ma"><rect width="9" height="9" mask="url(#mb)"/></mask>
        <mask id="mb"><rect width="9" height="9" mask="url(#mc)"/></mask>
        <mask id="mc"><rect width="9" height="9" mask="url(#ma)"/></mask>
        <rect width="9" height="9" mask="url(#ma)"/></svg>"#;
    assert_eq!(icon_of(circle.to_vec()), None);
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
