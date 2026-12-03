//! Paged searches (RFC 2696), the settings that shape a search, and the
//! escaping of what a person types.

use fluxmail_engine::{DirectoryAuth, DirectoryConnector, DirectoryQuery, RemoteErrorKind};
use fluxmail_net::Network;
use fluxmail_proto::{DirectorySearch, Security};

use super::{BASE, bind_done, connector, directory, entry, search_done};
use crate::ber::{INTEGER, OCTET_STRING, SEQUENCE, constructed, element, integer, octet_string};
use crate::fake::{FakeServer, Transport, expect};
use crate::filter::Filter;
use crate::message::{Page, Scope, Search, bind_request, search_request, unbind_request};
use crate::record::requested;

/// A search result that ends a page: `cookie` is where the next one starts
/// (empty at the end), in the control RFC 2696 section 3 describes.
pub(super) fn page_done(id: u32, code: u32, cookie: &[u8]) -> Vec<u8> {
    let value = constructed(
        SEQUENCE,
        &[integer(INTEGER, 0), element(OCTET_STRING, cookie)],
    );
    let control = constructed(
        SEQUENCE,
        &[
            octet_string(b"1.2.840.113556.1.4.319"),
            octet_string(&value),
        ],
    );
    let done = search_done(id, code);
    // The message is a SEQUENCE; the control goes inside it, after the
    // result: rebuild it around the result's content.
    let mut reader = crate::ber::Reader::new(&done);
    let content = reader.expect(SEQUENCE).unwrap().to_vec();
    let mut with_control = content;
    with_control.extend_from_slice(&element(0xa0, &control));
    element(SEQUENCE, &with_control)
}

/// `count` entries, `from` on: each has its own address.
fn people(id: u32, from: usize, count: usize) -> Vec<Vec<u8>> {
    (from..from + count)
        .map(|n| {
            entry(
                id,
                &format!("uid=p{n}"),
                &[("mail", vec![format!("p{n}@example.com").into_bytes()])],
            )
        })
        .collect()
}

/// The request for `filter` at `base`'s whole subtree: `page` entries a
/// page after `cookie`, `size_limit` entries in all.
pub(super) fn paged_search(
    id: u32,
    filter: &Filter,
    attributes: &[String],
    size_limit: u32,
    page: u32,
    cookie: &[u8],
) -> Vec<u8> {
    search_request(
        id,
        &Search {
            base: BASE,
            scope: Scope::Sub,
            filter,
            attributes,
            size_limit,
            time_limit: 15,
            page: Some(Page { size: page, cookie }),
        },
    )
}

fn person_filter() -> Filter {
    Filter::Equals("mail".to_owned(), b"ada@example.com".to_vec())
}

fn with_limit(limit: u32) -> DirectorySearch {
    DirectorySearch {
        result_limit: Some(limit),
        ..DirectorySearch::default()
    }
}

fn ask(server: &FakeServer, search: DirectorySearch) -> Vec<fluxmail_engine::DirectoryRecord> {
    let mut directory = directory(server.port(), Security::Plain, None);
    directory.search = search;
    connector(Network::new())
        .search(
            &directory,
            DirectoryAuth::Anonymous,
            &DirectoryQuery::Address("ada@example.com"),
        )
        .unwrap()
}

#[test]
fn pages_are_asked_for_until_the_cookie_runs_out() {
    let filter = person_filter();
    let attributes = requested(&[]);
    let mut first = people(2, 0, 250);
    first.push(page_done(2, 0, b"one"));
    let mut second = people(3, 250, 250);
    second.push(page_done(3, 0, b"two"));
    let mut last = people(4, 500, 80);
    last.push(page_done(4, 0, b""));
    let server = FakeServer::start(
        Transport::Plain,
        vec![
            expect(bind_request(1, "", ""), vec![bind_done(1, 0)]),
            // The size limit is the same in every page; the page is the
            // smaller of 250 and what the limit still allows.
            expect(paged_search(2, &filter, &attributes, 600, 250, b""), first),
            expect(
                paged_search(3, &filter, &attributes, 600, 250, b"one"),
                second,
            ),
            expect(
                paged_search(4, &filter, &attributes, 600, 100, b"two"),
                last,
            ),
            expect(unbind_request(5), vec![]),
        ],
    );
    let records = ask(&server, with_limit(600));
    assert_eq!(records.len(), 580);
    assert_eq!(records[579].addresses, ["p579@example.com"]);
    server.finish();
}

#[test]
fn paging_stops_at_the_limit_even_when_the_server_has_more() {
    let filter = person_filter();
    let mut page = people(2, 0, 3);
    page.push(page_done(2, 4, b"more"));
    let server = FakeServer::start(
        Transport::Plain,
        vec![
            expect(bind_request(1, "", ""), vec![bind_done(1, 0)]),
            expect(paged_search(2, &filter, &requested(&[]), 3, 3, b""), page),
            // No second page: the next message is the unbind.
            expect(unbind_request(3), vec![]),
        ],
    );
    assert_eq!(ask(&server, with_limit(3)).len(), 3);
    server.finish();

    // The same when the server does not say it hit its size limit.
    let mut page = people(2, 0, 3);
    page.push(page_done(2, 0, b"more"));
    let server = FakeServer::start(
        Transport::Plain,
        vec![
            expect(bind_request(1, "", ""), vec![bind_done(1, 0)]),
            expect(paged_search(2, &filter, &requested(&[]), 3, 3, b""), page),
            expect(unbind_request(3), vec![]),
        ],
    );
    assert_eq!(ask(&server, with_limit(3)).len(), 3);
    server.finish();
}

#[test]
fn a_page_without_entries_does_not_start_another() {
    let filter = person_filter();
    let server = FakeServer::start(
        Transport::Plain,
        vec![
            expect(bind_request(1, "", ""), vec![bind_done(1, 0)]),
            expect(
                paged_search(2, &filter, &requested(&[]), 20, 20, b""),
                vec![page_done(2, 0, b"forever")],
            ),
            expect(unbind_request(3), vec![]),
        ],
    );
    assert!(ask(&server, DirectorySearch::default()).is_empty());
    server.finish();
}

#[test]
fn a_server_that_ignores_the_control_answers_in_one_go() {
    let filter = person_filter();
    let mut everything = people(2, 0, 12);
    everything.push(search_done(2, 0));
    let server = FakeServer::start(
        Transport::Plain,
        vec![
            expect(bind_request(1, "", ""), vec![bind_done(1, 0)]),
            expect(
                paged_search(2, &filter, &requested(&[]), 20, 20, b""),
                everything,
            ),
            expect(unbind_request(3), vec![]),
        ],
    );
    assert_eq!(ask(&server, DirectorySearch::default()).len(), 12);
    server.finish();
}

#[test]
fn the_directorys_filter_attributes_and_limit_replace_the_defaults() {
    // `*`, parentheses and a backslash in the address are values, not
    // filter syntax: the server sees one comparison per attribute.
    let hostile = "a*)(uid=*))(|(x=\\";
    let filter = Filter::Or(vec![
        Filter::Equals("mail".to_owned(), hostile.as_bytes().to_vec()),
        Filter::Equals("uid".to_owned(), hostile.as_bytes().to_vec()),
    ]);
    let asked = requested(&["proxyAddresses".to_owned()]);
    let server = FakeServer::start(
        Transport::Plain,
        vec![
            expect(bind_request(1, "", ""), vec![bind_done(1, 0)]),
            expect(
                paged_search(2, &filter, &asked, 7, 7, b""),
                vec![
                    entry(
                        2,
                        "uid=ada",
                        &[
                            ("cn", vec![b"Ada".to_vec()]),
                            ("proxyAddresses", vec![b"SMTP:Ada@Corp.example".to_vec()]),
                        ],
                    ),
                    search_done(2, 0),
                ],
            ),
            expect(unbind_request(3), vec![]),
        ],
    );
    let mut directory = directory(server.port(), Security::Plain, None);
    directory.search = DirectorySearch {
        result_limit: Some(7),
        filter: Some("(|(mail=%s)(uid=%s))".to_owned()),
        attributes: vec!["proxyAddresses".to_owned()],
    };
    let records = connector(Network::new())
        .search(
            &directory,
            DirectoryAuth::Anonymous,
            &DirectoryQuery::Address(hostile),
        )
        .unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].addresses, ["ada@corp.example"]);
    server.finish();
}

#[test]
fn a_search_text_is_escaped_in_the_directorys_own_filter_too() {
    let hostile = "x)(cn=*";
    let filter = Filter::And(vec![
        Filter::Equals("objectClass".to_owned(), b"person".to_vec()),
        Filter::Substrings {
            attribute: "cn".to_owned(),
            initial: None,
            any: vec![hostile.as_bytes().to_vec()],
            last: None,
        },
    ]);
    let server = FakeServer::start(
        Transport::Plain,
        vec![
            expect(bind_request(1, "", ""), vec![bind_done(1, 0)]),
            expect(
                paged_search(2, &filter, &requested(&[]), 50, 50, b""),
                vec![search_done(2, 0)],
            ),
            expect(unbind_request(3), vec![]),
        ],
    );
    let mut directory = directory(server.port(), Security::Plain, None);
    directory.search.filter = Some("(&(objectClass=person)(cn=*%s*))".to_owned());
    let records = connector(Network::new())
        .search(
            &directory,
            DirectoryAuth::Anonymous,
            &DirectoryQuery::Text(&format!("  {hostile} ")),
        )
        .unwrap();
    assert!(records.is_empty());
    server.finish();
}

#[test]
fn a_filter_that_is_not_one_is_refused_before_connecting() {
    let mut directory = directory(1, Security::Tls, None);
    for template in ["(mail=%s", "mail=%s", "(mail=%s)(cn=%s)", "(mail:dn:=%s)"] {
        directory.search.filter = Some(template.to_owned());
        let error = connector(Network::new())
            .search(
                &directory,
                DirectoryAuth::Anonymous,
                &DirectoryQuery::Address("ada@example.com"),
            )
            .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::InvalidInput, "{template}");
    }
}
