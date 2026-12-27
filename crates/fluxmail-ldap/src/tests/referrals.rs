//! Referrals and continuation references: the ones the connector follows,
//! the ones it leaves, and where it stops.

use fluxmail_engine::{DirectoryAuth, DirectoryConnector, DirectoryQuery, DirectoryRecord};
use fluxmail_net::Network;
use fluxmail_proto::Security;

use super::paging::page_done;
use super::{
    BASE, READER, address_search, bind_done, connector, directory, entry, message, search_done,
};
use crate::ber::{ENUMERATED, constructed, integer, octet_string};
use crate::fake::{FakeServer, Silent, Transport, expect, self_signed};
use crate::filter::Filter;
use crate::message::{Page, Scope, Search, bind_request, search_request, unbind_request};
use crate::record::requested;

fn filter() -> Filter {
    Filter::Equals("mail".to_owned(), b"ada@example.com".to_vec())
}

/// A continuation reference (RFC 4511 section 4.5.3) to `urls`.
fn reference(id: u32, urls: &[&str]) -> Vec<u8> {
    let urls: Vec<Vec<u8>> = urls
        .iter()
        .map(|url| octet_string(url.as_bytes()))
        .collect();
    message(id, constructed(0x73, &urls))
}

/// A `referral` result (RFC 4511 section 4.1.10) that ends a search.
fn referral(id: u32, urls: &[&str]) -> Vec<u8> {
    let urls: Vec<Vec<u8>> = urls
        .iter()
        .map(|url| octet_string(url.as_bytes()))
        .collect();
    message(
        id,
        constructed(
            0x65,
            &[
                integer(ENUMERATED, 10),
                octet_string(b""),
                octet_string(b""),
                constructed(0xa3, &urls),
            ],
        ),
    )
}

/// The request for the default address search at `base`, as the first page
/// of `scope`, with `size_limit` entries still to find.
fn search_at(id: u32, base: &str, scope: Scope, size_limit: u32) -> Vec<u8> {
    search_for(id, base, scope, size_limit, size_limit, b"")
}

/// The same for a later page: `page` entries after `cookie`.
fn search_paged(id: u32, base: &str, size_limit: u32, page: u32, cookie: &[u8]) -> Vec<u8> {
    search_for(id, base, Scope::Sub, size_limit, page, cookie)
}

fn search_for(
    id: u32,
    base: &str,
    scope: Scope,
    size_limit: u32,
    page: u32,
    cookie: &[u8],
) -> Vec<u8> {
    search_request(
        id,
        &Search {
            base,
            scope,
            filter: &filter(),
            attributes: &requested(&[]),
            size_limit,
            time_limit: 15,
            page: Some(Page { size: page, cookie }),
        },
    )
}

fn person(id: u32, address: &str) -> Vec<u8> {
    entry(id, "uid=x", &[("mail", vec![address.as_bytes().to_vec()])])
}

fn ask(
    network: Network,
    directory: &fluxmail_proto::Directory,
    auth: DirectoryAuth<'_>,
) -> Vec<DirectoryRecord> {
    connector(network)
        .search(directory, auth, &DirectoryQuery::Address("ada@example.com"))
        .unwrap()
}

fn addresses(records: &[DirectoryRecord]) -> Vec<&str> {
    records
        .iter()
        .flat_map(|record| record.addresses.iter().map(String::as_str))
        .collect()
}

/// A directory of many partitions, each with several replicas, refers a
/// search to more places than are kept: what it found is still the answer.
#[test]
fn a_search_referred_to_more_places_than_the_limit_still_gives_what_it_found() {
    // Not LDAP URLs, so that nothing is connected to for them.
    let long = format!("http://other.example.com/{}", "a".repeat(40 * 1024));
    let many = [
        vec![reference(2, &["http://other.example.com/"]); 101],
        vec![reference(2, &[long.as_str()]); 2],
    ];
    for references in many {
        let mut replies = vec![person(2, "ada@example.com")];
        replies.extend(references);
        replies.push(search_done(2, 0));
        let server = FakeServer::start(
            Transport::Plain,
            vec![
                expect(bind_request(1, "", ""), vec![bind_done(1, 0)]),
                expect(address_search(2, "ada@example.com"), replies),
                expect(unbind_request(3), vec![]),
            ],
        );
        let records = ask(
            Network::new(),
            &directory(server.port(), Security::Plain, None),
            DirectoryAuth::Anonymous,
        );
        assert_eq!(addresses(&records), ["ada@example.com"]);
        server.finish();
    }
}

#[test]
fn a_reference_to_the_same_server_is_searched_on_the_open_connection() {
    let reserved = FakeServer::reserve();
    let port = reserved.port();
    let url = format!("ldap://localhost:{port}/ou=people,dc=example,dc=com??one");
    let server = reserved.serve(
        Transport::Plain,
        vec![
            expect(bind_request(1, "", ""), vec![bind_done(1, 0)]),
            expect(
                search_at(2, BASE, Scope::Sub, 20),
                vec![
                    person(2, "a@example.com"),
                    reference(2, &[&url]),
                    search_done(2, 0),
                ],
            ),
            // The reference's base and scope, the same filter, and the
            // entries still wanted.
            expect(
                search_at(3, "ou=people,dc=example,dc=com", Scope::One, 19),
                vec![person(3, "b@example.com"), search_done(3, 0)],
            ),
            expect(unbind_request(4), vec![]),
        ],
    );
    let records = ask(
        Network::new(),
        &directory(port, Security::Plain, None),
        DirectoryAuth::Anonymous,
    );
    assert_eq!(addresses(&records), ["a@example.com", "b@example.com"]);
    server.finish();
}

#[test]
fn a_referral_to_ldaps_on_the_same_host_is_followed_with_the_same_login() {
    let (network, config) = self_signed("localhost");
    let other = FakeServer::reserve();
    let other_port = other.port();
    let url = format!("ldaps://localhost:{other_port}/ou=remote,dc=example,dc=com");
    let first = FakeServer::start(
        Transport::ImplicitTls(config.clone()),
        vec![
            expect(bind_request(1, READER, "hunter2"), vec![bind_done(1, 0)]),
            expect(
                search_at(2, BASE, Scope::Sub, 20),
                vec![referral(2, &[&url])],
            ),
            expect(unbind_request(3), vec![]),
        ],
    );
    let second = other.serve(
        Transport::ImplicitTls(config),
        vec![
            expect(bind_request(1, READER, "hunter2"), vec![bind_done(1, 0)]),
            expect(
                search_at(2, "ou=remote,dc=example,dc=com", Scope::Sub, 20),
                vec![person(2, "ada@example.com"), search_done(2, 0)],
            ),
            expect(unbind_request(3), vec![]),
        ],
    );
    let records = ask(
        network,
        &directory(first.port(), Security::Tls, Some(READER)),
        DirectoryAuth::Password("hunter2"),
    );
    assert_eq!(addresses(&records), ["ada@example.com"]);
    first.finish();
    second.finish();
}

#[test]
fn a_reference_to_another_host_never_gets_the_login() {
    let (network, config) = self_signed("localhost");
    let elsewhere = Silent::start();
    // 127.0.0.1 is not the directory's host (`localhost`), and a port of
    // the directory's own host that was not configured is not either.
    let away = format!("ldaps://127.0.0.1:{}/dc=away", elsewhere.port());
    let other_port = Silent::start();
    let ours = format!("ldap://localhost:{}/dc=ours", other_port.port());
    let server = FakeServer::start(
        Transport::ImplicitTls(config),
        vec![
            expect(bind_request(1, READER, "hunter2"), vec![bind_done(1, 0)]),
            expect(
                search_at(2, BASE, Scope::Sub, 20),
                vec![
                    person(2, "ada@example.com"),
                    reference(2, &[&away, &ours]),
                    search_done(2, 0),
                ],
            ),
            expect(unbind_request(3), vec![]),
        ],
    );
    let records = ask(
        network,
        &directory(server.port(), Security::Tls, Some(READER)),
        DirectoryAuth::Password("hunter2"),
    );
    assert_eq!(addresses(&records), ["ada@example.com"]);
    server.finish();
    elsewhere.finish();
    other_port.finish();
}

#[test]
fn an_anonymous_directory_follows_a_referral_to_another_host_anonymously() {
    let remote = FakeServer::reserve();
    let url = format!("ldap://127.0.0.1:{}/dc=remote,dc=test??base", remote.port());
    let first = FakeServer::start(
        Transport::Plain,
        vec![
            expect(bind_request(1, "", ""), vec![bind_done(1, 0)]),
            expect(
                search_at(2, BASE, Scope::Sub, 20),
                vec![referral(2, &[&url])],
            ),
            expect(unbind_request(3), vec![]),
        ],
    );
    let second = remote.serve(
        Transport::Plain,
        vec![
            expect(bind_request(1, "", ""), vec![bind_done(1, 0)]),
            expect(
                search_at(2, "dc=remote,dc=test", Scope::Base, 20),
                vec![person(2, "ada@example.com"), search_done(2, 0)],
            ),
            expect(unbind_request(3), vec![]),
        ],
    );
    let records = ask(
        Network::new(),
        &directory(first.port(), Security::Plain, None),
        DirectoryAuth::Anonymous,
    );
    assert_eq!(addresses(&records), ["ada@example.com"]);
    first.finish();
    second.finish();
}

#[test]
fn a_reference_back_to_a_search_already_made_is_not_followed() {
    let reserved = FakeServer::reserve();
    let port = reserved.port();
    let itself = format!("ldap://localhost:{port}/{BASE}");
    let shouting = format!("LDAP://LOCALHOST:{port}/DC=EXAMPLE,DC=COM??sub");
    let server = reserved.serve(
        Transport::Plain,
        vec![
            expect(bind_request(1, "", ""), vec![bind_done(1, 0)]),
            expect(
                search_at(2, BASE, Scope::Sub, 20),
                vec![
                    reference(2, &[&itself, &shouting]),
                    person(2, "ada@example.com"),
                    search_done(2, 0),
                ],
            ),
            expect(unbind_request(3), vec![]),
        ],
    );
    let records = ask(
        Network::new(),
        &directory(port, Security::Plain, None),
        DirectoryAuth::Anonymous,
    );
    assert_eq!(records.len(), 1);
    server.finish();
}

#[test]
fn referrals_are_followed_three_hops_and_no_further() {
    // directory -> b -> c -> d -> e: e is the fourth hop.
    let b = FakeServer::reserve();
    let c = FakeServer::reserve();
    let d = FakeServer::reserve();
    let e = Silent::start();
    let link = |port: u16, base: &str| format!("ldap://127.0.0.1:{port}/{base}");
    let to_b = link(b.port(), "dc=b");
    let to_c = link(c.port(), "dc=c");
    let to_d = link(d.port(), "dc=d");
    let to_e = link(e.port(), "dc=e");
    let script = |base: &str, next: &str| {
        vec![
            expect(bind_request(1, "", ""), vec![bind_done(1, 0)]),
            expect(
                search_at(2, base, Scope::Sub, 20),
                vec![reference(2, &[next]), search_done(2, 0)],
            ),
            expect(unbind_request(3), vec![]),
        ]
    };
    let a = FakeServer::start(
        Transport::Plain,
        vec![
            expect(bind_request(1, "", ""), vec![bind_done(1, 0)]),
            expect(
                search_at(2, BASE, Scope::Sub, 20),
                vec![reference(2, &[&to_b]), search_done(2, 0)],
            ),
            expect(unbind_request(3), vec![]),
        ],
    );
    let (b, c, d) = (
        b.serve(Transport::Plain, script("dc=b", &to_c)),
        c.serve(Transport::Plain, script("dc=c", &to_d)),
        d.serve(Transport::Plain, script("dc=d", &to_e)),
    );
    let records = ask(
        Network::new(),
        &directory(a.port(), Security::Plain, None),
        DirectoryAuth::Anonymous,
    );
    assert!(records.is_empty());
    for server in [a, b, c, d] {
        server.finish();
    }
    e.finish();
}

#[test]
fn a_referral_that_cannot_be_followed_leaves_what_was_found() {
    // Nothing listens at the port the referral names.
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let url = format!("ldap://127.0.0.1:{closed}/dc=gone");
    let server = FakeServer::start(
        Transport::Plain,
        vec![
            expect(bind_request(1, "", ""), vec![bind_done(1, 0)]),
            expect(
                search_at(2, BASE, Scope::Sub, 20),
                vec![
                    person(2, "ada@example.com"),
                    reference(2, &[&url]),
                    search_done(2, 0),
                ],
            ),
            expect(unbind_request(3), vec![]),
        ],
    );
    let records = ask(
        Network::new(),
        &directory(server.port(), Security::Plain, None),
        DirectoryAuth::Anonymous,
    );
    assert_eq!(addresses(&records), ["ada@example.com"]);
    server.finish();
}

#[test]
fn paging_continues_on_a_followed_connection() {
    // The referral's search is paged on its own: the cookie of the first
    // search is not carried over.
    let reserved = FakeServer::reserve();
    let port = reserved.port();
    let url = format!("ldap://localhost:{port}/dc=more");
    let server = reserved.serve(
        Transport::Plain,
        vec![
            expect(bind_request(1, "", ""), vec![bind_done(1, 0)]),
            expect(
                search_paged(2, BASE, 20, 20, b""),
                vec![
                    reference(2, &[&url]),
                    person(2, "a@example.com"),
                    page_done(2, 0, b"next"),
                ],
            ),
            // The size limit stays; the page is what the limit still allows.
            expect(
                search_paged(3, BASE, 20, 19, b"next"),
                vec![person(3, "b@example.com"), page_done(3, 0, b"")],
            ),
            expect(
                search_paged(4, "dc=more", 18, 18, b""),
                vec![person(4, "c@example.com"), page_done(4, 0, b"")],
            ),
            expect(unbind_request(5), vec![]),
        ],
    );
    let records = ask(
        Network::new(),
        &directory(port, Security::Plain, None),
        DirectoryAuth::Anonymous,
    );
    assert_eq!(
        addresses(&records),
        ["a@example.com", "b@example.com", "c@example.com"]
    );
    server.finish();
}
