use fluxmail_proto::{
    Command, CryptoScheme, DiscoveredKey, EmailAddress, KeyOrigin, KeyVerification, Query, Response,
};

use super::{Fixture, engine, keys_of};
use crate::{CryptoError, Engine, Error, NewKey, RemoteErrorKind, Storage};

/// z-base-32 of the SHA-1 of `joe.doe`, the example of the Web Key Directory
/// draft.
const HASH: &str = "iy9q119eutrkn8s1mk4r39qejnbu3n5q";
const ADVANCED: &str = "https://openpgpkey.example.org/.well-known/openpgpkey/example.org/hu/iy9q119eutrkn8s1mk4r39qejnbu3n5q?l=joe.doe";
const DIRECT: &str =
    "https://example.org/.well-known/openpgpkey/hu/iy9q119eutrkn8s1mk4r39qejnbu3n5q?l=joe.doe";
const KEYSERVER: &str = "https://keys.openpgp.org/vks/v1/by-email/joe.doe%40example.org";
const JOE: &str = "joe.doe@example.org";

fn joe() -> EmailAddress {
    EmailAddress::parse(JOE).unwrap()
}

fn discovered(response: Response) -> Vec<DiscoveredKey> {
    let Response::DiscoveredKeys(keys) = response else {
        panic!("wrong response")
    };
    keys
}

fn discover(engine: &Engine) -> Result<Vec<DiscoveredKey>, Error> {
    engine
        .query(Query::DiscoverKeys { address: joe() })
        .map(discovered)
}

fn import(engine: &Engine, fingerprint: &str) -> Result<(), Error> {
    engine.execute(Command::ImportDiscoveredKey {
        address: joe(),
        fingerprint: fingerprint.to_owned(),
    })
}

#[test]
fn the_advanced_directory_answers_first_and_nothing_is_stored() {
    assert!(ADVANCED.contains(HASH) && DIRECT.contains(HASH));
    let fx = Fixture::new();
    fx.certificates
        .serve(ADVANCED, b"key:AAAA1111:joe.doe@example.org");
    fx.certificates
        .serve(DIRECT, b"key:BBBB2222:joe.doe@example.org");
    fx.certificates
        .serve(KEYSERVER, b"key:CCCC3333:joe.doe@example.org");
    let engine = engine(&fx);

    let found = discover(&engine).unwrap();

    assert_eq!(
        found,
        [DiscoveredKey {
            fingerprint: "AAAA1111".to_owned(),
            addresses: vec![JOE.to_owned()],
            names: vec![format!("<{JOE}>")],
            created: 1,
            expires: None,
            origin: KeyOrigin::Wkd,
            held: false,
        }]
    );
    assert_eq!(fx.certificates.requests(), [format!("GET {ADVANCED}")]);
    assert!(keys_of(&engine).is_empty());
}

#[test]
fn the_direct_method_is_tried_when_the_advanced_one_has_nothing() {
    let fx = Fixture::new();
    fx.certificates
        .serve(DIRECT, b"key:BBBB2222:joe.doe@example.org");
    fx.certificates
        .serve(KEYSERVER, b"key:CCCC3333:joe.doe@example.org");
    let engine = engine(&fx);

    let found = discover(&engine).unwrap();

    assert_eq!(found.len(), 1);
    assert_eq!(
        found.first().map(|key| key.fingerprint.as_str()),
        Some("BBBB2222")
    );
    assert_eq!(found.first().map(|key| key.origin), Some(KeyOrigin::Wkd));
    assert_eq!(
        fx.certificates.requests(),
        [format!("GET {ADVANCED}"), format!("GET {DIRECT}")]
    );
}

#[test]
fn the_keyserver_is_asked_last() {
    let fx = Fixture::new();
    fx.certificates
        .serve(KEYSERVER, b"key:CCCC3333:joe.doe@example.org");
    let engine = engine(&fx);

    let found = discover(&engine).unwrap();

    assert_eq!(found.len(), 1);
    assert_eq!(
        found.first().map(|key| key.fingerprint.as_str()),
        Some("CCCC3333")
    );
    assert_eq!(
        found.first().map(|key| key.origin),
        Some(KeyOrigin::Keyserver)
    );
    assert_eq!(
        fx.certificates.requests(),
        [
            format!("GET {ADVANCED}"),
            format!("GET {DIRECT}"),
            format!("GET {KEYSERVER}")
        ]
    );
}

#[test]
fn a_key_without_a_user_id_for_the_address_is_not_offered() {
    let fx = Fixture::new();
    // A directory answers with a key for somebody else; the keyserver has
    // the right one, among others.
    fx.certificates
        .serve(ADVANCED, b"key:EEEE5555:mallory@example.org");
    fx.certificates.serve(
        KEYSERVER,
        b"key:FFFF6666:mallory@example.org,joe.doe@example.org\nkey:7777AAAA:eve@example.org",
    );
    let engine = engine(&fx);

    let found = discover(&engine).unwrap();

    let fingerprints: Vec<_> = found.iter().map(|key| key.fingerprint.as_str()).collect();
    assert_eq!(fingerprints, ["FFFF6666"]);
    assert_eq!(
        found.first().map(|key| key.origin),
        Some(KeyOrigin::Keyserver)
    );
    assert_eq!(
        found.first().map(|key| key.addresses.clone()),
        Some(vec![JOE.to_owned()])
    );
    assert_eq!(fx.certificates.requests().len(), 3);
}

#[test]
fn only_wrong_keys_leave_nothing_to_import() {
    let fx = Fixture::new();
    fx.certificates
        .serve(ADVANCED, b"key:EEEE5555:mallory@example.org");
    fx.certificates.serve(DIRECT, b"not a key");
    fx.certificates
        .serve(KEYSERVER, b"key:EEEE5555:mallory@example.org");
    let engine = engine(&fx);

    assert!(discover(&engine).unwrap().is_empty());
    assert!(matches!(
        import(&engine, "EEEE5555"),
        Err(Error::Crypto(CryptoError::Unusable(_)))
    ));
    assert!(keys_of(&engine).is_empty());
}

#[test]
fn an_unreachable_network_is_an_error_but_a_missing_key_is_not() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    assert!(matches!(
        discover(&engine),
        Err(Error::Remote(error)) if error.kind == RemoteErrorKind::Unreachable
    ));

    // One source answered, even with something that is no key.
    fx.certificates.serve(KEYSERVER, b"<html>not found</html>");
    assert!(discover(&engine).unwrap().is_empty());
}

#[test]
fn an_oversized_answer_is_not_read_as_a_key() {
    let fx = Fixture::new();
    let mut huge = b"key:AAAA1111:joe.doe@example.org\n".to_vec();
    huge.resize(1024 * 1024 + 1, b' ');
    fx.certificates.serve(ADVANCED, &huge);
    let engine = engine(&fx);

    assert!(discover(&engine).unwrap().is_empty());
}

#[test]
fn an_imported_key_is_kept_unverified_with_the_origin_of_its_source() {
    let fx = Fixture::new();
    fx.certificates
        .serve(DIRECT, b"key:BBBB2222:joe.doe@example.org");
    let engine = engine(&fx);

    // The person picks the fingerprint as shown, in any case and spacing.
    import(&engine, "bbbb 2222").unwrap();

    let keys = keys_of(&engine);
    assert_eq!(keys.len(), 1);
    let key = keys.first().unwrap();
    assert_eq!(key.scheme, CryptoScheme::OpenPgp);
    assert_eq!(key.fingerprint, "BBBB2222");
    assert_eq!(key.addresses, [JOE]);
    assert_eq!(key.origin, KeyOrigin::Wkd);
    assert_eq!(key.verification, KeyVerification::Unverified);
    assert!(!key.secret);
    assert!(
        discover(&engine)
            .unwrap()
            .first()
            .is_some_and(|found| found.held)
    );
}

#[test]
fn a_refreshed_key_keeps_the_origin_it_came_with() {
    let fx = Fixture::new();
    fx.certificates
        .serve(DIRECT, b"key:BBBB2222:joe.doe@example.org");
    let engine = engine(&fx);
    import(&engine, "BBBB2222").unwrap();

    // The directory is gone; the keyserver has the same key.
    fx.certificates.serve(DIRECT, b"not a key");
    fx.certificates
        .serve(KEYSERVER, b"key:BBBB2222:joe.doe@example.org");
    import(&engine, "BBBB2222").unwrap();

    let keys = keys_of(&engine);
    assert_eq!(keys.len(), 1);
    assert_eq!(keys.first().map(|key| key.origin), Some(KeyOrigin::Wkd));
}

#[test]
fn a_key_the_person_chose_is_not_downgraded_by_a_lookup() {
    let fx = Fixture::new();
    let mut storage = fx.storage.clone();
    storage
        .put_key(NewKey {
            scheme: CryptoScheme::OpenPgp,
            fingerprint: "BBBB2222".to_owned(),
            addresses: vec![JOE.to_owned()],
            names: Vec::new(),
            secret: false,
            account: None,
            created: 1,
            expires: None,
            origin: KeyOrigin::Imported,
            protected: false,
            pending: false,
            revoked: false,
            public: b"mine".to_vec(),
        })
        .unwrap();
    fx.certificates
        .serve(KEYSERVER, b"key:BBBB2222:joe.doe@example.org");
    let engine = engine(&fx);
    engine
        .execute(Command::SetKeyVerified {
            fingerprint: "BBBB2222".to_owned(),
            verified: true,
        })
        .unwrap();

    assert!(
        discover(&engine)
            .unwrap()
            .first()
            .is_some_and(|found| found.held)
    );
    import(&engine, "BBBB2222").unwrap();

    let keys = keys_of(&engine);
    assert_eq!(keys.len(), 1);
    let key = keys.first().unwrap();
    assert_eq!(key.origin, KeyOrigin::Imported);
    assert!(key.verification.is_verified());
}

#[test]
fn a_lookup_renews_an_expired_key_the_person_chose_and_keeps_their_choices() {
    const LATER: i64 = 4_000_000_000;
    let fx = Fixture::new();
    let other = "joe@home.example";
    fx.storage
        .clone()
        .put_key(NewKey {
            scheme: CryptoScheme::OpenPgp,
            fingerprint: "BBBB2222".to_owned(),
            addresses: vec![JOE.to_owned(), other.to_owned()],
            names: Vec::new(),
            secret: false,
            account: None,
            created: 1,
            expires: Some(2),
            origin: KeyOrigin::Imported,
            protected: false,
            pending: false,
            revoked: false,
            public: b"mine".to_vec(),
        })
        .unwrap();
    fx.certificates
        .serve(KEYSERVER, format!("key:BBBB2222@{LATER}:{JOE}").as_bytes());
    let engine = engine(&fx);
    engine
        .execute(Command::SetKeyVerified {
            fingerprint: "BBBB2222".to_owned(),
            verified: true,
        })
        .unwrap();

    import(&engine, "BBBB2222").unwrap();

    let keys = keys_of(&engine);
    assert_eq!(keys.len(), 1);
    let key = keys.first().unwrap();
    assert_eq!(key.expires, Some(LATER));
    assert_eq!(key.addresses, [JOE, other]);
    assert_eq!(key.origin, KeyOrigin::Imported);
    assert!(key.verification.is_verified());
}

const HKP_URL: &str =
    "https://keys.example.org/pks/lookup?op=get&options=mr&search=joe.doe%40example.org";

fn hkp_server() -> fluxmail_proto::Keyserver {
    fluxmail_proto::Keyserver {
        url: "https://keys.example.org".to_owned(),
        protocol: fluxmail_proto::KeyserverProtocol::Hkp,
    }
}

fn set_keyservers(engine: &Engine, servers: Vec<fluxmail_proto::Keyserver>) {
    engine.execute(Command::SetKeyservers { servers }).unwrap();
}

#[test]
fn an_hkp_server_is_asked_for_the_machine_readable_key_of_the_address() {
    let fx = Fixture::new();
    fx.certificates
        .serve(HKP_URL, b"key:DDDD4444:joe.doe@example.org");
    let engine = engine(&fx);
    set_keyservers(&engine, vec![hkp_server()]);

    let found = discover(&engine).unwrap();

    assert_eq!(found.len(), 1);
    assert_eq!(
        found.first().map(|key| key.fingerprint.as_str()),
        Some("DDDD4444")
    );
    assert_eq!(
        found.first().map(|key| key.origin),
        Some(KeyOrigin::Keyserver)
    );
    assert_eq!(
        fx.certificates.requests(),
        [
            format!("GET {ADVANCED}"),
            format!("GET {DIRECT}"),
            format!("GET {HKP_URL}")
        ]
    );
}

#[test]
fn an_hkp_answer_with_no_user_id_for_the_address_is_not_offered() {
    let fx = Fixture::new();
    fx.certificates
        .serve(HKP_URL, b"key:EEEE5555:mallory@example.org");
    let engine = engine(&fx);
    set_keyservers(&engine, vec![hkp_server()]);

    assert!(discover(&engine).unwrap().is_empty());
}

#[test]
fn keyservers_are_asked_in_the_order_of_the_list_until_one_has_a_key() {
    let fx = Fixture::new();
    fx.certificates
        .serve(HKP_URL, b"key:DDDD4444:joe.doe@example.org");
    fx.certificates
        .serve(KEYSERVER, b"key:CCCC3333:joe.doe@example.org");
    let engine = engine(&fx);
    let vks = fluxmail_proto::Keyserver {
        url: "https://keys.openpgp.org".to_owned(),
        protocol: fluxmail_proto::KeyserverProtocol::Vks,
    };

    set_keyservers(&engine, vec![vks.clone(), hkp_server()]);
    let found = discover(&engine).unwrap();
    assert_eq!(
        found.first().map(|key| key.fingerprint.as_str()),
        Some("CCCC3333")
    );
    assert_eq!(
        fx.certificates.requests(),
        [
            format!("GET {ADVANCED}"),
            format!("GET {DIRECT}"),
            format!("GET {KEYSERVER}")
        ]
    );

    set_keyservers(&engine, vec![hkp_server(), vks]);
    let found = discover(&engine).unwrap();
    assert_eq!(
        found.first().map(|key| key.fingerprint.as_str()),
        Some("DDDD4444")
    );
    assert_eq!(
        fx.certificates.requests().get(5).map(String::as_str),
        Some(format!("GET {HKP_URL}").as_str())
    );
    assert_eq!(fx.certificates.requests().len(), 6);
}
