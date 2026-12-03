//! SASL `EXTERNAL`: the client certificate of the TLS connection signs in.

use fluxmail_engine::{
    ClientCertificate, DirectoryAuth, DirectoryConnector, DirectoryQuery, RemoteErrorKind,
};
use fluxmail_net::Network;
use fluxmail_proto::{KeyId, Security};

use super::{
    address_search, ask_address_with, bind_done, connector, directory, entry, result, search_done,
};
use crate::fake::{FakeServer, Step, Transport, client_identity, expect, self_signed_asking_for};
use crate::message::{external_bind_request, start_tls_request, unbind_request};

fn external(port: u16, security: Security) -> fluxmail_proto::Directory {
    let mut directory = directory(port, security, None);
    directory.client_certificate = Some(KeyId::new(3));
    directory
}

fn found() -> Vec<Vec<u8>> {
    vec![
        entry(2, "uid=ada", &[("mail", vec![b"ada@example.com".to_vec()])]),
        search_done(2, 0),
    ]
}

#[test]
fn ldaps_signs_in_with_the_client_certificate_the_handshake_presented() {
    let (der, key) = client_identity();
    let (network, config) = self_signed_asking_for("localhost", &der);
    let server = FakeServer::start(
        Transport::ImplicitTls(config),
        vec![
            expect(external_bind_request(1), vec![bind_done(1, 0)]),
            expect(address_search(2, "ada@example.com"), found()),
            expect(unbind_request(3), vec![]),
        ],
    );
    let records = ask_address_with(
        &connector(network),
        &external(server.port(), Security::Tls),
        DirectoryAuth::Certificate(ClientCertificate {
            certificates: &der,
            private_key: &key,
        }),
    )
    .unwrap();
    assert_eq!(records.len(), 1);
    server.finish();
}

#[test]
fn starttls_offers_the_certificate_in_the_upgraded_handshake() {
    let (der, key) = client_identity();
    let (network, config) = self_signed_asking_for("localhost", &der);
    let server = FakeServer::start(
        Transport::StartTls(config),
        vec![
            expect(start_tls_request(1), vec![result(0x78, 1, 0, "")]),
            Step::Upgrade,
            expect(external_bind_request(2), vec![bind_done(2, 0)]),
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
    let records = ask_address_with(
        &connector(network),
        &external(server.port(), Security::StartTls),
        DirectoryAuth::Certificate(ClientCertificate {
            certificates: &der,
            private_key: &key,
        }),
    )
    .unwrap();
    assert_eq!(records.len(), 1);
    server.finish();
}

#[test]
fn a_server_that_refuses_the_certificate_identity_rejects_the_bind() {
    let (der, key) = client_identity();
    let (network, config) = self_signed_asking_for("localhost", &der);
    let server = FakeServer::start(
        Transport::ImplicitTls(config),
        vec![
            expect(
                external_bind_request(1),
                vec![result(0x61, 1, 49, "no entry for this certificate")],
            ),
            expect(unbind_request(2), vec![]),
        ],
    );
    let error = ask_address_with(
        &connector(network),
        &external(server.port(), Security::Tls),
        DirectoryAuth::Certificate(ClientCertificate {
            certificates: &der,
            private_key: &key,
        }),
    )
    .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Rejected);
    assert!(
        error.message.contains("no entry for this certificate"),
        "{error}"
    );
    server.finish();
}

#[test]
fn a_server_that_wants_a_certificate_ends_the_handshake_of_a_client_without_one() {
    let (der, _key) = client_identity();
    let (network, config) = self_signed_asking_for("localhost", &der);
    let server = FakeServer::start(Transport::ImplicitTls(config), vec![]);
    let error = ask_address_with(
        &connector(network),
        &directory(server.port(), Security::Tls, None),
        DirectoryAuth::Anonymous,
    )
    .unwrap_err();
    assert!(error.message.contains("CertificateRequired"), "{error}");
}

#[test]
fn a_certificate_is_never_offered_over_an_unencrypted_connection() {
    let (der, key) = client_identity();
    // Nothing listens on port 1: the refusal is the connector's own.
    let error = ask_address_with(
        &connector(Network::new()),
        &external(1, Security::Plain),
        DirectoryAuth::Certificate(ClientCertificate {
            certificates: &der,
            private_key: &key,
        }),
    )
    .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Rejected);
    assert!(error.message.contains("unencrypted"), "{error}");
}

#[test]
fn a_certificate_that_is_not_one_is_refused_before_connecting() {
    // Nothing listens on port 1: a refusal that comes first is not an
    // unreachable directory.
    let error = connector(Network::new())
        .search(
            &external(1, Security::Tls),
            DirectoryAuth::Certificate(ClientCertificate {
                certificates: b"not a certificate",
                private_key: "not a key",
            }),
            &DirectoryQuery::Address("ada@example.com"),
        )
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    assert!(error.message.contains("client certificate"), "{error}");
}
