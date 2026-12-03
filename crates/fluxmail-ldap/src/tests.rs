//! The connector against a scripted server: what it sends, byte for byte,
//! what it makes of the answers, and the refusals and failures it reports.

use std::time::Duration;

use fluxmail_engine::{
    DirectoryAuth, DirectoryConnector, DirectoryQuery, RemoteError, RemoteErrorKind,
};
use fluxmail_net::Network;
use fluxmail_proto::{Directory, DirectoryId, DirectorySearch, Security};

use crate::LdapConnector;
use crate::ber::{ENUMERATED, INTEGER, SEQUENCE, SET, constructed, integer, octet_string};
use crate::fake::{FakeServer, Step, Transport, expect, self_signed};
use crate::filter::Filter;
use crate::message::{
    Page, Scope, Search, bind_request, search_request, start_tls_request, unbind_request,
};
use crate::record::requested;

mod external;
mod paging;
mod referrals;

pub(super) const BASE: &str = "dc=example,dc=com";
pub(super) const READER: &str = "cn=reader,dc=example,dc=com";

pub(super) fn directory(port: u16, security: Security, bind_dn: Option<&str>) -> Directory {
    Directory {
        id: DirectoryId::new(1),
        name: "Corp".to_owned(),
        host: "localhost".to_owned(),
        port,
        security,
        base_dn: BASE.to_owned(),
        bind_dn: bind_dn.map(str::to_owned),
        client_certificate: None,
        search: DirectorySearch::default(),
    }
}

pub(super) fn connector(network: Network) -> LdapConnector {
    LdapConnector::new(network).with_timeouts(Duration::from_secs(5), Duration::from_secs(5))
}

/// What the server answers: an LDAPMessage holding `operation`.
pub(super) fn message(id: u32, operation: Vec<u8>) -> Vec<u8> {
    constructed(SEQUENCE, &[integer(INTEGER, id), operation])
}

pub(super) fn result(tag: u8, id: u32, code: u32, diagnostic: &str) -> Vec<u8> {
    message(
        id,
        constructed(
            tag,
            &[
                integer(ENUMERATED, code),
                octet_string(b""),
                octet_string(diagnostic.as_bytes()),
            ],
        ),
    )
}

pub(super) fn bind_done(id: u32, code: u32) -> Vec<u8> {
    result(0x61, id, code, "")
}

pub(super) fn search_done(id: u32, code: u32) -> Vec<u8> {
    result(0x65, id, code, "")
}

pub(super) fn entry(id: u32, dn: &str, attributes: &[(&str, Vec<Vec<u8>>)]) -> Vec<u8> {
    let attributes: Vec<Vec<u8>> = attributes
        .iter()
        .map(|(name, values)| {
            let values: Vec<Vec<u8>> = values.iter().map(|value| octet_string(value)).collect();
            constructed(
                SEQUENCE,
                &[octet_string(name.as_bytes()), constructed(SET, &values)],
            )
        })
        .collect();
    message(
        id,
        constructed(
            0x64,
            &[
                octet_string(dn.as_bytes()),
                constructed(SEQUENCE, &attributes),
            ],
        ),
    )
}

/// The request for the default search for `address`, as the first page.
pub(super) fn address_search(id: u32, address: &str) -> Vec<u8> {
    search_request(
        id,
        &Search {
            base: BASE,
            scope: Scope::Sub,
            filter: &Filter::Equals("mail".to_owned(), address.as_bytes().to_vec()),
            attributes: &requested(&[]),
            size_limit: 20,
            time_limit: 15,
            page: Some(Page {
                size: 20,
                cookie: &[],
            }),
        },
    )
}

pub(super) fn ask_address(
    connector: &LdapConnector,
    directory: &Directory,
    password: Option<&str>,
) -> Result<Vec<fluxmail_engine::DirectoryRecord>, RemoteError> {
    ask_address_with(
        connector,
        directory,
        password.map_or(DirectoryAuth::Anonymous, DirectoryAuth::Password),
    )
}

pub(super) fn ask_address_with(
    connector: &LdapConnector,
    directory: &Directory,
    auth: DirectoryAuth<'_>,
) -> Result<Vec<fluxmail_engine::DirectoryRecord>, RemoteError> {
    connector.search(directory, auth, &DirectoryQuery::Address("ada@example.com"))
}

/// A certificate-sized value: long enough for a BER length of two octets.
pub(super) fn certificate() -> Vec<u8> {
    let mut der = vec![0x30, 0x82, 0x01, 0x2c];
    der.extend((0..300_u32).map(|byte| u8::try_from(byte % 251).unwrap()));
    der
}

#[test]
fn an_anonymous_search_returns_names_addresses_and_certificates() {
    let cert = certificate();
    let server = FakeServer::start(
        Transport::Plain,
        vec![
            expect(bind_request(1, "", ""), vec![bind_done(1, 0)]),
            expect(
                address_search(2, "ada@example.com"),
                vec![
                    entry(
                        2,
                        "uid=ada,dc=example,dc=com",
                        &[
                            ("cn", vec![b"Ada L".to_vec()]),
                            ("displayName", vec!["Ada Löveläce".as_bytes().to_vec()]),
                            ("mail", vec![b"Ada@Example.com".to_vec()]),
                            ("userCertificate;binary", vec![cert.clone()]),
                        ],
                    ),
                    // A reference that is not an LDAP URL is skipped.
                    message(2, constructed(0x73, &[octet_string(b"nonsense")])),
                    entry(
                        2,
                        "uid=ada2,dc=example,dc=com",
                        &[
                            ("cn", vec![b"Ada Two".to_vec()]),
                            ("mail", vec![b"ada@example.com".to_vec()]),
                            (
                                "userSMIMECertificate",
                                vec![vec![0x30, 0x03, 0x02, 0x01, 0x01]],
                            ),
                        ],
                    ),
                    // The server stopped at the limit: what it sent counts.
                    search_done(2, 4),
                ],
            ),
            expect(unbind_request(3), vec![]),
        ],
    );
    let records = ask_address(
        &connector(Network::new()),
        &directory(server.port(), Security::Plain, None),
        None,
    )
    .unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].name, "Ada Löveläce");
    assert_eq!(records[0].addresses, ["ada@example.com"]);
    assert_eq!(records[0].certificates, [cert]);
    assert_eq!(records[1].name, "Ada Two");
    assert_eq!(
        records[1].certificates,
        [vec![0x30, 0x03, 0x02, 0x01, 0x01]]
    );
    assert_eq!(server.finish().len(), 3);
}

#[test]
fn a_text_search_over_ldaps_binds_with_the_password() {
    let (network, config) = self_signed("localhost");
    let contains = |attribute: &str| Filter::Substrings {
        attribute: attribute.to_owned(),
        initial: None,
        any: vec![b"lovel".to_vec()],
        last: None,
    };
    let filter = Filter::Or(vec![
        contains("cn"),
        contains("displayName"),
        contains("mail"),
    ]);
    let server = FakeServer::start(
        Transport::ImplicitTls(config),
        vec![
            expect(bind_request(1, READER, "hunter2"), vec![bind_done(1, 0)]),
            expect(
                search_request(
                    2,
                    &Search {
                        base: BASE,
                        scope: Scope::Sub,
                        filter: &filter,
                        attributes: &requested(&[]),
                        size_limit: 50,
                        time_limit: 15,
                        page: Some(Page {
                            size: 50,
                            cookie: &[],
                        }),
                    },
                ),
                vec![
                    entry(
                        2,
                        "uid=ada",
                        &[
                            ("cn", vec![b"Ada Lovelace".to_vec()]),
                            ("mail", vec![b"ada@example.com".to_vec()]),
                        ],
                    ),
                    search_done(2, 0),
                ],
            ),
            expect(unbind_request(3), vec![]),
        ],
    );
    let records = connector(network)
        .search(
            &directory(server.port(), Security::Tls, Some(READER)),
            DirectoryAuth::Password("hunter2"),
            &DirectoryQuery::Text("  lovel "),
        )
        .unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].name, "Ada Lovelace");
    assert_eq!(records[0].addresses, ["ada@example.com"]);
    assert!(records[0].certificates.is_empty());
    server.finish();
}

#[test]
fn starttls_upgrades_before_anything_else_is_sent() {
    let (network, config) = self_signed("localhost");
    let server = FakeServer::start(
        Transport::StartTls(config),
        vec![
            expect(start_tls_request(1), vec![result(0x78, 1, 0, "")]),
            Step::Upgrade,
            expect(bind_request(2, READER, "hunter2"), vec![bind_done(2, 0)]),
            expect(
                address_search(3, "ada@example.com"),
                vec![
                    entry(3, "uid=ada", &[("mail", vec![b"ada@example.com".to_vec()])]),
                    search_done(3, 0),
                ],
            ),
            expect(unbind_request(4), vec![]),
        ],
    );
    let records = ask_address(
        &connector(network),
        &directory(server.port(), Security::StartTls, Some(READER)),
        Some("hunter2"),
    )
    .unwrap();
    assert_eq!(records.len(), 1);
    server.finish();
}

#[test]
fn a_refused_starttls_ends_the_connection_before_the_password_is_sent() {
    let (network, config) = self_signed("localhost");
    let server = FakeServer::start(
        Transport::StartTls(config),
        vec![expect(
            start_tls_request(1),
            vec![result(0x78, 1, 53, "TLS is not configured")],
        )],
    );
    let error = ask_address(
        &connector(network),
        &directory(server.port(), Security::StartTls, Some(READER)),
        Some("hunter2"),
    )
    .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(error.message.contains("StartTLS"), "{error}");
    assert!(error.message.contains("TLS is not configured"), "{error}");
    // Only the StartTLS request: no bind with the password followed it.
    assert_eq!(server.finish(), [start_tls_request(1)]);
}

#[test]
fn a_certificate_nobody_trusts_is_reported_as_such() {
    let (_trusted_elsewhere, config) = self_signed("localhost");
    let server = FakeServer::start(Transport::ImplicitTls(config), vec![]);
    let error = ask_address(
        &connector(Network::new()),
        &directory(server.port(), Security::Tls, None),
        None,
    )
    .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::UntrustedCertificate, "{error}");
}

#[test]
fn a_password_is_never_sent_over_an_unencrypted_connection() {
    // Nothing listens on port 1: a refusal that comes from the connector
    // itself is not "unreachable".
    let error = ask_address(
        &connector(Network::new()),
        &directory(1, Security::Plain, Some(READER)),
        Some("hunter2"),
    )
    .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Rejected);
    assert!(error.message.contains("unencrypted"), "{error}");
}

#[test]
fn a_bind_dn_without_a_stored_password_is_refused_before_connecting() {
    let error = ask_address(
        &connector(Network::new()),
        &directory(1, Security::Tls, Some(READER)),
        None,
    )
    .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Rejected);
}

#[test]
fn a_blank_text_search_asks_nobody() {
    let records = connector(Network::new())
        .search(
            &directory(1, Security::Plain, None),
            DirectoryAuth::Anonymous,
            &DirectoryQuery::Text("   "),
        )
        .unwrap();
    assert!(records.is_empty());
}

#[test]
fn wrong_credentials_are_rejected_and_the_connection_is_unbound() {
    let (network, config) = self_signed("localhost");
    let server = FakeServer::start(
        Transport::ImplicitTls(config),
        vec![
            expect(
                bind_request(1, READER, "nope"),
                vec![result(0x61, 1, 49, "bad password")],
            ),
            expect(unbind_request(2), vec![]),
        ],
    );
    let error = ask_address(
        &connector(network),
        &directory(server.port(), Security::Tls, Some(READER)),
        Some("nope"),
    )
    .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Rejected);
    assert!(error.message.contains("bad password"), "{error}");
    server.finish();
}

#[test]
fn a_directory_that_refuses_anonymous_searches_is_denied() {
    let server = FakeServer::start(
        Transport::Plain,
        vec![
            expect(bind_request(1, "", ""), vec![bind_done(1, 0)]),
            expect(
                address_search(2, "ada@example.com"),
                vec![result(0x65, 2, 50, "anonymous searches are not allowed")],
            ),
            expect(unbind_request(3), vec![]),
        ],
    );
    let error = ask_address(
        &connector(Network::new()),
        &directory(server.port(), Security::Plain, None),
        None,
    )
    .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Denied);
    server.finish();
}

#[test]
fn a_base_dn_that_does_not_exist_names_the_problem() {
    let server = FakeServer::start(
        Transport::Plain,
        vec![
            expect(bind_request(1, "", ""), vec![bind_done(1, 0)]),
            expect(
                address_search(2, "ada@example.com"),
                vec![search_done(2, 32)],
            ),
            expect(unbind_request(3), vec![]),
        ],
    );
    let error = ask_address(
        &connector(Network::new()),
        &directory(server.port(), Security::Plain, None),
        None,
    )
    .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(error.message.contains("base DN"), "{error}");
    server.finish();
}

#[test]
fn a_notice_of_disconnection_is_an_unreachable_directory() {
    let server = FakeServer::start(
        Transport::Plain,
        vec![
            expect(
                bind_request(1, "", ""),
                vec![result(0x78, 0, 52, "shutting down")],
            ),
            expect(unbind_request(2), vec![]),
        ],
    );
    let error = ask_address(
        &connector(Network::new()),
        &directory(server.port(), Security::Plain, None),
        None,
    )
    .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    assert!(error.message.contains("shutting down"), "{error}");
    server.finish();
}

#[test]
fn an_answer_to_another_request_is_a_protocol_error() {
    let server = FakeServer::start(
        Transport::Plain,
        vec![
            expect(bind_request(1, "", ""), vec![bind_done(7, 0)]),
            expect(unbind_request(2), vec![]),
        ],
    );
    let error = ask_address(
        &connector(Network::new()),
        &directory(server.port(), Security::Plain, None),
        None,
    )
    .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    server.finish();
}

#[test]
fn a_server_that_sends_more_than_the_limit_is_cut_at_the_limit() {
    let mut replies: Vec<Vec<u8>> = (0..25)
        .map(|n| {
            entry(
                2,
                &format!("uid={n}"),
                &[("mail", vec![format!("p{n}@example.com").into_bytes()])],
            )
        })
        .collect();
    replies.push(search_done(2, 0));
    let server = FakeServer::start(
        Transport::Plain,
        vec![
            expect(bind_request(1, "", ""), vec![bind_done(1, 0)]),
            expect(address_search(2, "ada@example.com"), replies),
            expect(unbind_request(3), vec![]),
        ],
    );
    let records = ask_address(
        &connector(Network::new()),
        &directory(server.port(), Security::Plain, None),
        None,
    )
    .unwrap();
    assert_eq!(records.len(), 20);
    server.finish();
}

#[test]
fn a_garbled_answer_is_a_protocol_error() {
    let server = FakeServer::start(
        Transport::Plain,
        vec![
            expect(bind_request(1, "", ""), vec![]),
            // A message whose content stops in the middle of a value.
            Step::Send(vec![0x30, 0x05, 0x02, 0x01, 0x01, 0x61, 0x09]),
        ],
    );
    let error = ask_address(
        &connector(Network::new()),
        &directory(server.port(), Security::Plain, None),
        None,
    )
    .unwrap_err();
    assert!(
        matches!(
            error.kind,
            RemoteErrorKind::Protocol | RemoteErrorKind::Unreachable
        ),
        "{error}"
    );
}
