//! The People API session against a scripted loopback server: each call the
//! session makes is one entry of the script, in order, checked for its method,
//! path, query and JSON body.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_engine::vcard::VCard;
use fluxmail_engine::{
    AddressBookSession as _, BookChanges, BookState, Condition, RemoteAddressBook, RemoteErrorKind,
    Removed, Stored,
};
use fluxmail_net::Network;
use fluxmail_proto::{Bytes, ContactEmail, ContactFields, ContactPhone, ContactPhoto};
use serde_json::{Value, json};

use super::person::PERSON_FIELDS;
use super::{ContactSession, Group, Token};
use crate::http::Http;

type Check = Box<dyn FnOnce(&str, &Value) + Send>;

#[test]
fn people_changes_only_the_first_department_and_keeps_older_cards_safe() {
    use super::person::{fields_of, patch};
    let current = json!({
        "names": [{"displayName": "Ada King", "givenName": "Ada", "familyName": "King"}],
        "organizations": [
            {"name": "Acme", "department": "R&D; Lab", "title": "Lead", "domain": "example.org"},
            {"name": "Previous", "department": "Office"}
        ]
    });
    let card = VCard::new("ada", &fields_of(&current, None), 0).serialize();
    let mut fields = VCard::parse_all(&card).unwrap().remove(0).fields();
    assert_eq!(fields.department.as_deref(), Some("R&D; Lab"));
    assert!(patch(&current, &fields).body.is_empty());
    fields.department = Some("Accounts".into());
    let edit = patch(&current, &fields);
    assert_eq!(edit.mask, ["organizations"]);
    assert_eq!(
        edit.body["organizations"],
        json!([
            {"name": "Acme", "department": "Accounts", "title": "Lead", "domain": "example.org"},
            {"name": "Previous", "department": "Office"}
        ])
    );
    fields.department = Some(String::new());
    let clear = patch(&current, &fields);
    assert!(clear.body["organizations"][0].get("department").is_none());
    fields.department = None;
    fields.title = "Manager".into();
    let legacy = patch(&current, &fields);
    assert_eq!(legacy.body["organizations"][0]["department"], "R&D; Lab");
}

struct Call {
    method: &'static str,
    path: String,
    signed: bool,
    check: Option<Check>,
    status: u16,
    content_type: &'static str,
    payload: Vec<u8>,
}

/// A call to the People API that answers `reply`.
fn call(method: &'static str, path: &str, status: u16, reply: Value) -> Call {
    Call {
        method,
        path: path.to_owned(),
        signed: true,
        check: None,
        status,
        content_type: "application/json",
        payload: if status == 204 {
            Vec::new()
        } else {
            reply.to_string().into_bytes()
        },
    }
}

/// The download of a picture: a public address, so no credential goes along.
fn download(path: &str, media_type: &'static str, bytes: &[u8]) -> Call {
    Call {
        method: "GET",
        path: path.to_owned(),
        signed: false,
        check: None,
        status: 200,
        content_type: media_type,
        payload: bytes.to_vec(),
    }
}

impl Call {
    /// Asserts on the query string and the JSON body of the request.
    fn checking(mut self, check: impl FnOnce(&str, &Value) + Send + 'static) -> Self {
        self.check = Some(Box::new(check));
        self
    }
}

/// A session over the script `make` builds from the server's address.
fn script(make: impl FnOnce(&str) -> Vec<Call>) -> (ContactSession, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let calls = make(&base);
    let server = thread::spawn(move || {
        for call in calls {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let request = line.trim_end().to_owned();
            let mut words = request.split_whitespace();
            assert_eq!(words.next(), Some(call.method), "{request}");
            let target = words.next().unwrap();
            let (path, query) = target.split_once('?').unwrap_or((target, ""));
            assert_eq!(path, call.path, "{request}");
            let mut authorization = None;
            let mut length = 0;
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("authorization") {
                        authorization = Some(value.trim().to_owned());
                    }
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap();
                    }
                }
            }
            assert_eq!(
                authorization.as_deref(),
                call.signed.then_some("Bearer test-token"),
                "{path}"
            );
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let body = if body.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&body).unwrap()
            };
            if let Some(check) = call.check {
                check(query, &body);
            }
            let head = format!(
                "HTTP/1.1 {} Reply\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                call.status,
                call.content_type,
                call.payload.len()
            );
            socket.write_all(head.as_bytes()).unwrap();
            socket.write_all(&call.payload).unwrap();
        }
    });
    let http = Http::new(&Network::new(), &format!("{base}/v1"), "test-token", false);
    (ContactSession::new(http), server)
}

fn person(name: &str, etag: &str, given: &str, family: &str, email: &str) -> Value {
    json!({
        "resourceName": name,
        "etag": etag,
        "metadata": {"sources": [{
            "type": "CONTACT",
            "id": name.trim_start_matches("people/"),
            "etag": "s1",
            "updateTime": "2024-05-01T08:30:00.123Z",
        }]},
        "names": [{
            "displayName": format!("{given} {family}"),
            "givenName": given,
            "familyName": family,
            "middleName": "Augusta",
        }],
        "emailAddresses": [{"value": email, "type": "work"}],
    })
}

fn group(name: &str, label: &str, etag: &str, members: &[&str]) -> Value {
    json!({
        "resourceName": name,
        "etag": etag,
        "name": label,
        "groupType": "USER_CONTACT_GROUP",
        "memberResourceNames": members,
        "metadata": {"updateTime": "2024-05-01T08:30:00Z"},
    })
}

/// What Google answers when it no longer takes a sync token.
fn expired_token() -> Value {
    json!({"error": {
        "code": 400,
        "status": "INVALID_ARGUMENT",
        "message": "Sync token is expired. Clear local cache and retry call without the sync token.",
        "details": [{
            "@type": "type.googleapis.com/google.rpc.ErrorInfo",
            "reason": "EXPIRED_SYNC_TOKEN",
            "domain": "googleapis.com",
        }],
    }})
}

fn card_of(text: &str) -> VCard {
    VCard::parse_all(text).unwrap().remove(0)
}

fn upload(fields: &ContactFields) -> String {
    VCard::new("uid-1", fields, 0).serialize()
}

fn token_of(state: &BookState) -> Value {
    serde_json::from_str(state.sync_token.as_deref().unwrap()).unwrap()
}

fn state_with(token: &Token) -> BookState {
    BookState {
        ctag: None,
        sync_token: Some(serde_json::to_string(token).unwrap()),
    }
}

fn ada() -> ContactFields {
    ContactFields {
        name: "Ada Lovelace".to_owned(),
        given_name: "Ada".to_owned(),
        family_name: "Lovelace".to_owned(),
        emails: vec![ContactEmail {
            address: "ada@example.org".to_owned(),
            label: Some("work".to_owned()),
        }],
        ..ContactFields::default()
    }
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

#[test]
fn the_first_sync_lists_every_contact_and_only_the_users_groups() {
    let (mut session, server) = script(|_| {
        vec![
            call(
                "GET",
                "/v1/people/me/connections",
                200,
                json!({
                    "connections": [person("people/c1", "e1", "Ada", "Lovelace", "ada@example.org")],
                    "nextPageToken": "page-2",
                }),
            )
            .checking(|query, _| {
                assert!(query.contains(&format!("personFields={PERSON_FIELDS}")), "{query}");
                assert!(query.contains("sources=READ_SOURCE_TYPE_CONTACT"), "{query}");
                assert!(query.contains("requestSyncToken=true"), "{query}");
                assert!(!query.contains("&syncToken="), "{query}");
                assert!(!query.contains("pageToken"), "{query}");
            }),
            call(
                "GET",
                "/v1/people/me/connections",
                200,
                json!({
                    "connections": [person("people/c2", "e2", "Grace", "Hopper", "grace@example.org")],
                    "nextSyncToken": "sync-1",
                }),
            )
            .checking(|query, _| assert!(query.contains("pageToken=page-2"), "{query}")),
            call(
                "GET",
                "/v1/contactGroups",
                200,
                json!({"contactGroups": [
                    {
                        "resourceName": "contactGroups/myContacts",
                        "groupType": "SYSTEM_CONTACT_GROUP",
                        "name": "myContacts",
                    },
                    {
                        "resourceName": "contactGroups/g1",
                        "groupType": "USER_CONTACT_GROUP",
                        "name": "Friends",
                    },
                ]}),
            ),
            call(
                "GET",
                "/v1/contactGroups:batchGet",
                200,
                json!({"responses": [{
                    "requestedResourceName": "contactGroups/g1",
                    "contactGroup": group("contactGroups/g1", "Friends", "ge1", &["people/c1"]),
                }]}),
            )
            .checking(|query, _| {
                assert!(query.contains("resourceNames=contactGroups/g1"), "{query}");
                assert!(!query.contains("myContacts"), "{query}");
                assert!(query.contains("maxMembers="), "{query}");
            }),
        ]
    });

    assert_eq!(
        session.address_books().unwrap(),
        vec![RemoteAddressBook {
            href: "contacts/".to_owned(),
            name: "Contacts".to_owned(),
        }]
    );
    let BookChanges::Full { state, entries } =
        session.changes("contacts/", &BookState::default()).unwrap()
    else {
        panic!("a first sync lists the whole book");
    };
    let listed: Vec<(&str, &str)> = entries
        .iter()
        .map(|entry| (entry.href.as_str(), entry.etag.as_str()))
        .collect();
    assert_eq!(listed[..2], [("people/c1", "e1"), ("people/c2", "e2")]);
    assert_eq!(listed.len(), 3);
    assert_eq!(listed[2].0, "contactGroups/g1");
    assert_eq!(
        token_of(&state),
        json!({"people": "sync-1", "groups": ["contactGroups/g1"]})
    );

    // What the listing read is not read again.
    let cards = session
        .fetch(
            "contacts/",
            &["people/c1".to_owned(), "contactGroups/g1".to_owned()],
        )
        .unwrap()
        .cards;
    assert_eq!(cards.len(), 2);
    let person = card_of(&cards[0].vcard);
    let fields = person.fields();
    assert_eq!(cards[0].etag, "e1");
    assert_eq!(person.uid().as_deref(), Some("people/c1"));
    assert_eq!(
        (
            fields.name.as_str(),
            fields.given_name.as_str(),
            fields.family_name.as_str()
        ),
        ("Ada Lovelace", "Ada", "Lovelace")
    );
    assert_eq!(fields.emails.len(), 1);
    assert_eq!(fields.emails[0].address, "ada@example.org");
    let friends = card_of(&cards[1].vcard);
    assert!(friends.is_group());
    assert_eq!(friends.fields().name, "Friends");
    assert_eq!(friends.members(), ["people/c1"]);
    server.join().unwrap();
}

#[test]
fn a_later_sync_sends_the_token_and_reads_removals_of_contacts_and_groups() {
    let (mut session, server) = script(|_| {
        vec![
            call(
                "GET",
                "/v1/people/me/connections",
                200,
                json!({
                    "connections": [
                        person("people/c1", "e2", "Ada", "King", "ada@example.org"),
                        {"resourceName": "people/c2", "metadata": {"deleted": true}},
                    ],
                    "nextSyncToken": "sync-2",
                }),
            )
            .checking(|query, _| {
                assert!(query.contains("syncToken=sync-1"), "{query}");
                assert!(query.contains("requestSyncToken=true"), "{query}");
            }),
            call(
                "GET",
                "/v1/contactGroups",
                200,
                json!({"contactGroups": [{
                    "resourceName": "contactGroups/g1",
                    "groupType": "USER_CONTACT_GROUP",
                }]}),
            ),
            call(
                "GET",
                "/v1/contactGroups:batchGet",
                200,
                json!({"responses": [{
                    "contactGroup": group("contactGroups/g1", "Friends", "ge1", &[]),
                }]}),
            ),
        ]
    });

    let before = state_with(&Token {
        people: "sync-1".to_owned(),
        groups: vec!["contactGroups/g1".to_owned(), "contactGroups/g2".to_owned()],
    });
    let BookChanges::Delta {
        state,
        changed,
        removed,
    } = session.changes("contacts/", &before).unwrap()
    else {
        panic!("a known token reads what changed");
    };
    let changed: Vec<&str> = changed.iter().map(|entry| entry.href.as_str()).collect();
    assert_eq!(changed, ["people/c1", "contactGroups/g1"]);
    // A deleted contact comes back as a bare name; a group that is no longer
    // listed was deleted.
    assert_eq!(removed, ["people/c2", "contactGroups/g2"]);
    assert_eq!(
        token_of(&state),
        json!({"people": "sync-2", "groups": ["contactGroups/g1"]})
    );
    let cards = session
        .fetch("contacts/", &["people/c1".to_owned()])
        .unwrap()
        .cards;
    assert_eq!(card_of(&cards[0].vcard).fields().family_name, "King");
    server.join().unwrap();
}

#[test]
fn an_expired_sync_token_lists_the_contacts_again_whole() {
    // Google ends a token with 400 EXPIRED_SYNC_TOKEN, or 410.
    for (status, reply) in [
        (400, expired_token()),
        (410, json!({"error": {"code": 410}})),
    ] {
        let (mut session, server) = script(|_| {
            vec![
                call("GET", "/v1/people/me/connections", status, reply)
                    .checking(|query, _| assert!(query.contains("syncToken=old"), "{query}")),
                call(
                    "GET",
                    "/v1/people/me/connections",
                    200,
                    json!({
                        "connections": [person("people/c1", "e1", "Ada", "Lovelace", "ada@example.org")],
                        "nextSyncToken": "sync-9",
                    }),
                )
                .checking(|query, _| assert!(!query.contains("&syncToken="), "{query}")),
                call("GET", "/v1/contactGroups", 200, json!({})),
            ]
        });
        let before = state_with(&Token {
            people: "old".to_owned(),
            groups: vec!["contactGroups/gone".to_owned()],
        });
        let BookChanges::Full { state, entries } = session.changes("contacts/", &before).unwrap()
        else {
            panic!("an expired token starts over");
        };
        assert_eq!(entries.len(), 1);
        assert_eq!(token_of(&state), json!({"people": "sync-9", "groups": []}));
        server.join().unwrap();
    }
}

#[test]
fn a_grant_without_the_contacts_scope_is_unsupported_and_says_to_sign_in_again() {
    let (mut session, server) = script(|_| {
        vec![call(
            "GET",
            "/v1/people/me/connections",
            403,
            json!({"error": {
                "code": 403,
                "status": "PERMISSION_DENIED",
                "message": "Request had insufficient authentication scopes.",
                "details": [{
                    "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                    "reason": "ACCESS_TOKEN_SCOPE_INSUFFICIENT",
                }],
            }}),
        )]
    });
    let error = session
        .changes("contacts/", &BookState::default())
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
    assert!(error.to_string().contains("sign in"), "{error}");
    server.join().unwrap();
}

#[test]
fn a_project_without_the_people_api_is_unsupported_and_names_the_page_that_turns_it_on() {
    let (mut session, server) = script(|_| {
        vec![call(
            "GET",
            "/v1/people/me/connections",
            403,
            json!({"error": {
                "code": 403,
                "status": "PERMISSION_DENIED",
                "message": "People API has not been used in project 42 before or it is disabled.",
                "details": [{
                    "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                    "reason": "SERVICE_DISABLED",
                    "metadata": {
                        "consumer": "projects/42",
                        "service": "people.googleapis.com",
                        "activationUrl": "https://console.developers.google.com/apis/api/people.googleapis.com/overview?project=42",
                    },
                }],
            }}),
        )]
    });
    let error = session
        .changes("contacts/", &BookState::default())
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
    let text = error.to_string();
    assert!(text.contains("projects/42"), "{text}");
    assert!(text.contains("overview?project=42"), "{text}");
    server.join().unwrap();
}

#[test]
fn a_new_contact_is_created_with_its_fields_and_named_by_google() {
    let (mut session, server) = script(|_| {
        vec![
            call(
                "POST",
                "/v1/people:createContact",
                200,
                json!({"resourceName": "people/c9", "etag": "e9"}),
            )
            .checking(|query, body| {
                assert!(
                    query.contains(&format!("personFields={PERSON_FIELDS}")),
                    "{query}"
                );
                assert_eq!(
                    *body,
                    json!({
                        "names": [{"givenName": "Ada", "familyName": "Lovelace"}],
                        "emailAddresses": [{"value": "ada@example.org", "type": "work"}],
                    })
                );
            }),
        ]
    });
    let stored = session
        .put("contacts/uid-1.vcf", &upload(&ada()), &Condition::Create)
        .unwrap();
    assert_eq!(
        stored,
        Stored::Saved {
            href: Some("people/c9".to_owned()),
            etag: Some("e9".to_owned()),
        }
    );
    server.join().unwrap();
}

#[test]
fn a_new_contacts_picture_is_uploaded_after_it_is_created() {
    let mut wanted = ada();
    wanted.photo = Some(ContactPhoto {
        media_type: "image/png".to_owned(),
        data: Bytes(PNG.to_vec()),
    });
    let (mut session, server) = script(|_| {
        vec![
            call(
                "POST",
                "/v1/people:createContact",
                200,
                json!({"resourceName": "people/c9", "etag": "e9"}),
            ),
            call(
                "PATCH",
                "/v1/people/c9:updateContactPhoto",
                200,
                json!({"person": {"resourceName": "people/c9", "etag": "e9-photo"}}),
            )
            .checking(|_, body| {
                assert_eq!(
                    *body,
                    json!({"photoBytes": STANDARD.encode(PNG), "personFields": PERSON_FIELDS})
                );
            }),
        ]
    });
    let stored = session
        .put("contacts/uid-1.vcf", &upload(&wanted), &Condition::Create)
        .unwrap();
    assert_eq!(
        stored,
        Stored::Saved {
            href: Some("people/c9".to_owned()),
            etag: Some("e9-photo".to_owned()),
        }
    );
    server.join().unwrap();
}

#[test]
fn a_new_contact_whose_picture_is_refused_keeps_the_name_google_gave_it() {
    let mut wanted = ada();
    wanted.photo = Some(ContactPhoto {
        media_type: "image/svg+xml".to_owned(),
        data: Bytes(b"<svg/>".to_vec()),
    });
    let (mut session, server) = script(|_| {
        vec![
            call(
                "POST",
                "/v1/people:createContact",
                200,
                json!({"resourceName": "people/c9", "etag": "e9"}),
            ),
            call(
                "PATCH",
                "/v1/people/c9:updateContactPhoto",
                400,
                json!({"error": {"status": "INVALID_ARGUMENT", "message": "Invalid photo"}}),
            ),
        ]
    });
    let stored = session
        .put("contacts/uid-1.vcf", &upload(&wanted), &Condition::Create)
        .unwrap();
    server.join().unwrap();
    let Stored::Partial { href, etag, error } = stored else {
        panic!("not saved in part: {stored:?}");
    };
    assert_eq!(href.as_deref(), Some("people/c9"));
    assert_eq!(etag.as_deref(), Some("e9"));
    assert!(error.is_refusal(), "{error:?}");
}

#[test]
fn an_edit_whose_picture_fails_reports_the_tag_its_fields_got() {
    let mut wanted = ada();
    wanted.title = "Countess".to_owned();
    wanted.photo = Some(ContactPhoto {
        media_type: "image/png".to_owned(),
        data: Bytes(PNG.to_vec()),
    });
    let refusal = || {
        call(
            "PATCH",
            "/v1/people/c1:updateContactPhoto",
            400,
            json!({"error": {"status": "INVALID_ARGUMENT"}}),
        )
    };
    let (mut session, server) = script(|_| {
        let before = person("people/c1", "e1", "Ada", "Lovelace", "ada@example.org");
        let mut after = person("people/c1", "e2", "Ada", "Lovelace", "ada@example.org");
        after["organizations"] = json!([{"title": "Countess"}]);
        vec![
            call("GET", "/v1/people/c1", 200, before),
            call("PATCH", "/v1/people/c1:updateContact", 200, after.clone()),
            refusal(),
            call("GET", "/v1/people/c1", 200, after),
            refusal(),
        ]
    });
    let stored = session
        .put(
            "people/c1",
            &upload(&wanted),
            &Condition::Match("e1".to_owned()),
        )
        .unwrap();
    assert!(
        matches!(&stored, Stored::Partial { href: None, etag: Some(etag), .. } if etag == "e2"),
        "{stored:?}"
    );
    // Only the picture is left, so nothing is saved the second time.
    let error = session
        .put(
            "people/c1",
            &upload(&wanted),
            &Condition::Match("e2".to_owned()),
        )
        .unwrap_err();
    assert!(error.is_refusal(), "{error:?}");
    server.join().unwrap();
}

#[test]
fn a_contacts_picture_is_downloaded_without_the_credential_and_a_default_one_is_not() {
    let (mut session, server) = script(|base| {
        let mut with = person("people/c1", "e1", "Ada", "Lovelace", "ada@example.org");
        with["photos"] =
            json!([{"url": format!("{base}/photo/c1"), "metadata": {"primary": true}}]);
        let mut shown = person("people/c2", "e2", "Grace", "Hopper", "grace@example.org");
        shown["photos"] = json!([{"url": format!("{base}/photo/default"), "default": true}]);
        vec![
            call(
                "GET",
                "/v1/people/me/connections",
                200,
                json!({"connections": [with, shown], "nextSyncToken": "sync-1"}),
            ),
            call("GET", "/v1/contactGroups", 200, json!({})),
            download("/photo/c1", "image/png", PNG),
        ]
    });
    session.changes("contacts/", &BookState::default()).unwrap();
    let cards = session
        .fetch(
            "contacts/",
            &["people/c1".to_owned(), "people/c2".to_owned()],
        )
        .unwrap()
        .cards;
    let photo = card_of(&cards[0].vcard).fields().photo.unwrap();
    assert_eq!(photo.media_type, "image/png");
    assert_eq!(photo.data.0, PNG);
    assert!(card_of(&cards[1].vcard).fields().photo.is_none());
    server.join().unwrap();
}

#[test]
fn an_update_sends_the_etag_changes_only_what_differs_and_keeps_what_the_card_does_not_model() {
    let mut current = person("people/c1", "e1", "Ada", "Lovelace", "ada@example.org");
    current["phoneNumbers"] = json!([{"value": "+1 555 0100", "type": "mobile"}]);
    current["organizations"] = json!([{"name": "Analytical Engines", "department": "R&D"}]);
    let sources = current["metadata"]["sources"].clone();

    let mut wanted = ada();
    wanted.emails[0].address = "ada@new.example".to_owned();
    wanted.phones = vec![ContactPhone {
        number: "+1 555 0100".to_owned(),
        label: Some("cell".to_owned()),
    }];
    wanted.organization = "Difference Engines".to_owned();

    let (mut session, server) = script(|_| {
        vec![
            call("GET", "/v1/people/c1", 200, current),
            call(
                "PATCH",
                "/v1/people/c1:updateContact",
                200,
                json!({"resourceName": "people/c1", "etag": "e2"}),
            )
            .checking(move |query, body| {
                // The name and the phone number are as the server has them, so
                // they are not written; the department stays.
                assert!(
                    query.contains("updatePersonFields=emailAddresses,organizations"),
                    "{query}"
                );
                assert_eq!(
                    *body,
                    json!({
                        "etag": "e1",
                        "metadata": {"sources": sources},
                        "emailAddresses": [{"value": "ada@new.example", "type": "work"}],
                        "organizations": [{"name": "Difference Engines", "department": "R&D"}],
                    })
                );
            }),
        ]
    });
    let stored = session
        .put(
            "people/c1",
            &upload(&wanted),
            &Condition::Match("e1".to_owned()),
        )
        .unwrap();
    assert_eq!(
        stored,
        Stored::Saved {
            href: None,
            etag: Some("e2".to_owned()),
        }
    );
    server.join().unwrap();
}

#[test]
fn an_update_that_changes_nothing_the_server_lacks_writes_nothing() {
    let current = person("people/c1", "e1", "Ada", "Lovelace", "ada@example.org");
    let (mut session, server) = script(|_| vec![call("GET", "/v1/people/c1", 200, current)]);
    let stored = session
        .put(
            "people/c1",
            &upload(&ada()),
            &Condition::Match("e1".to_owned()),
        )
        .unwrap();
    assert_eq!(
        stored,
        Stored::Saved {
            href: None,
            etag: Some("e1".to_owned()),
        }
    );
    server.join().unwrap();
}

#[test]
fn an_update_of_a_contact_somebody_else_changed_is_a_conflict() {
    // The etag the contact has moved on before the write is tried.
    let (mut session, server) = script(|_| {
        vec![call(
            "GET",
            "/v1/people/c1",
            200,
            person("people/c1", "e2", "Ada", "Lovelace", "ada@example.org"),
        )]
    });
    let mut wanted = ada();
    wanted.nickname = "Countess".to_owned();
    assert_eq!(
        session
            .put(
                "people/c1",
                &upload(&wanted),
                &Condition::Match("e1".to_owned())
            )
            .unwrap(),
        Stored::Conflict { href: None }
    );
    server.join().unwrap();

    // The contact changes between the read and the write: Google refuses the
    // etag with FAILED_PRECONDITION.
    let (mut session, server) = script(|_| {
        vec![
            call(
                "GET",
                "/v1/people/c1",
                200,
                person("people/c1", "e1", "Ada", "Lovelace", "ada@example.org"),
            ),
            call(
                "PATCH",
                "/v1/people/c1:updateContact",
                400,
                json!({"error": {
                    "code": 400,
                    "status": "FAILED_PRECONDITION",
                    "message": "Request person.etag is different than the current person.etag.",
                }}),
            ),
        ]
    });
    assert_eq!(
        session
            .put(
                "people/c1",
                &upload(&wanted),
                &Condition::Match("e1".to_owned())
            )
            .unwrap(),
        Stored::Conflict { href: None }
    );
    server.join().unwrap();
}

#[test]
fn an_update_of_a_contact_that_is_gone_is_a_conflict() {
    let (mut session, server) = script(|_| {
        vec![call(
            "GET",
            "/v1/people/c1",
            404,
            json!({"error": {"code": 404}}),
        )]
    });
    assert_eq!(
        session
            .put(
                "people/c1",
                &upload(&ada()),
                &Condition::Match("e1".to_owned())
            )
            .unwrap(),
        Stored::Conflict { href: None }
    );
    server.join().unwrap();
}

#[test]
fn a_contact_is_deleted_only_while_it_has_the_etag_the_engine_knows() {
    let current = |etag: &str| person("people/c1", etag, "Ada", "Lovelace", "ada@example.org");

    let (mut session, server) = script(|_| {
        vec![
            call("GET", "/v1/people/c1", 200, current("e1")),
            call("DELETE", "/v1/people/c1:deleteContact", 200, json!({})),
        ]
    });
    assert_eq!(session.delete("people/c1", "e1").unwrap(), Removed::Removed);
    server.join().unwrap();

    let (mut session, server) = script(|_| vec![call("GET", "/v1/people/c1", 200, current("e2"))]);
    assert_eq!(
        session.delete("people/c1", "e1").unwrap(),
        Removed::Conflict
    );
    server.join().unwrap();

    let (mut session, server) = script(|_| {
        vec![call(
            "GET",
            "/v1/people/c1",
            404,
            json!({"error": {"code": 404}}),
        )]
    });
    assert_eq!(session.delete("people/c1", "e1").unwrap(), Removed::Missing);
    server.join().unwrap();
}

#[test]
fn a_group_is_created_with_the_members_google_knows() {
    let card = VCard::new_group(
        "uid-g",
        "Friends",
        &[
            "people/c1".to_owned(),
            "a-contact-not-uploaded-yet".to_owned(),
        ],
        0,
    )
    .serialize();
    let (mut session, server) = script(|_| {
        vec![
            call(
                "POST",
                "/v1/contactGroups",
                200,
                json!({"resourceName": "contactGroups/g7", "etag": "ge7", "name": "Friends"}),
            )
            .checking(|_, body| {
                assert_eq!(*body, json!({"contactGroup": {"name": "Friends"}}));
            }),
            call(
                "POST",
                "/v1/contactGroups/g7/members:modify",
                200,
                json!({}),
            )
            .checking(|_, body| {
                assert_eq!(
                    *body,
                    json!({"resourceNamesToAdd": ["people/c1"], "resourceNamesToRemove": []})
                );
            }),
            call(
                "GET",
                "/v1/contactGroups/g7",
                200,
                group("contactGroups/g7", "Friends", "ge7-1", &["people/c1"]),
            ),
        ]
    });
    let Stored::Saved { href, etag } = session
        .put("contacts/uid-g.vcf", &card, &Condition::Create)
        .unwrap()
    else {
        panic!("the group is created");
    };
    assert_eq!(href.as_deref(), Some("contactGroups/g7"));
    assert!(etag.unwrap().starts_with("ge7-1."));
    server.join().unwrap();
}

#[test]
fn a_new_group_whose_members_are_refused_keeps_its_name_and_current_tag() {
    let card = VCard::new_group("uid-g", "Friends", &["people/c1".to_owned()], 0).serialize();
    let created = group("contactGroups/g7", "Friends", "ge7", &[]);
    let current = group("contactGroups/g7", "Friends", "ge8", &[]);
    let tag = |value: &Value| {
        serde_json::from_value::<Group>(value.clone())
            .unwrap()
            .tag()
    };
    // The group can be read after the refusal, or that fails as well.
    for (status, expected) in [(200, tag(&current)), (503, tag(&created))] {
        let (created, current) = (created.clone(), current.clone());
        let (mut session, server) = script(|_| {
            vec![
                call("POST", "/v1/contactGroups", 200, created),
                call(
                    "POST",
                    "/v1/contactGroups/g7/members:modify",
                    400,
                    json!({"error": {"status": "INVALID_ARGUMENT"}}),
                ),
                call("GET", "/v1/contactGroups/g7", status, current),
            ]
        });
        let stored = session
            .put("contacts/uid-g.vcf", &card, &Condition::Create)
            .unwrap();
        server.join().unwrap();
        let Stored::Partial { href, etag, error } = stored else {
            panic!("not saved in part: {stored:?}");
        };
        assert_eq!(href.as_deref(), Some("contactGroups/g7"));
        assert_eq!(etag, Some(expected));
        assert!(error.is_refusal(), "{error:?}");
    }
}

#[test]
fn a_renamed_group_whose_members_are_refused_is_saved_in_part_only_once() {
    let tag = |value: &Value| {
        serde_json::from_value::<Group>(value.clone())
            .unwrap()
            .tag()
    };
    let before = group("contactGroups/g1", "Friends", "ge1", &["people/c1"]);
    let after = group("contactGroups/g1", "Besties", "ge2", &["people/c1"]);
    let (known, renamed) = (tag(&before), tag(&after));
    let card = VCard::new_group(
        "contactGroups/g1",
        "Besties",
        &["people/c1".to_owned(), "people/c3".to_owned()],
        0,
    )
    .serialize();
    let refusal = || {
        call(
            "POST",
            "/v1/contactGroups/g1/members:modify",
            400,
            json!({"error": {"status": "INVALID_ARGUMENT"}}),
        )
    };
    let (mut session, server) = script(|_| {
        vec![
            call("GET", "/v1/contactGroups/g1", 200, before),
            call("PUT", "/v1/contactGroups/g1", 200, after.clone()),
            refusal(),
            call("GET", "/v1/contactGroups/g1", 200, after.clone()),
            call("GET", "/v1/contactGroups/g1", 200, after.clone()),
            refusal(),
            call("GET", "/v1/contactGroups/g1", 200, after),
        ]
    });
    let stored = session
        .put("contactGroups/g1", &card, &Condition::Match(known))
        .unwrap();
    assert!(
        matches!(&stored, Stored::Partial { href: None, etag: Some(etag), .. } if *etag == renamed),
        "{stored:?}"
    );
    let error = session
        .put("contactGroups/g1", &card, &Condition::Match(renamed))
        .unwrap_err();
    assert!(error.is_refusal(), "{error:?}");
    server.join().unwrap();
}

#[test]
fn a_group_is_renamed_and_its_members_changed_in_one_write() {
    let before = group(
        "contactGroups/g1",
        "Friends",
        "ge1",
        &["people/c1", "people/c2"],
    );
    let tag = serde_json::from_value::<Group>(before.clone())
        .unwrap()
        .tag();
    let card = VCard::new_group(
        "contactGroups/g1",
        "Besties",
        &["people/c1".to_owned(), "people/c3".to_owned()],
        0,
    )
    .serialize();
    let (mut session, server) = script(|_| {
        vec![
            call("GET", "/v1/contactGroups/g1", 200, before),
            call(
                "PUT",
                "/v1/contactGroups/g1",
                200,
                group(
                    "contactGroups/g1",
                    "Besties",
                    "ge2",
                    &["people/c1", "people/c2"],
                ),
            )
            .checking(|_, body| {
                assert_eq!(
                    *body,
                    json!({
                        "contactGroup": {"etag": "ge1", "name": "Besties"},
                        "updateGroupFields": "name",
                    })
                );
            }),
            call(
                "POST",
                "/v1/contactGroups/g1/members:modify",
                200,
                json!({}),
            )
            .checking(|_, body| {
                assert_eq!(
                    *body,
                    json!({
                        "resourceNamesToAdd": ["people/c3"],
                        "resourceNamesToRemove": ["people/c2"],
                    })
                );
            }),
            call(
                "GET",
                "/v1/contactGroups/g1",
                200,
                group(
                    "contactGroups/g1",
                    "Besties",
                    "ge2",
                    &["people/c1", "people/c3"],
                ),
            ),
        ]
    });
    let Stored::Saved { href, etag } = session
        .put("contactGroups/g1", &card, &Condition::Match(tag))
        .unwrap()
    else {
        panic!("the group is saved");
    };
    assert_eq!(href, None);
    assert!(etag.unwrap().starts_with("ge2."));
    server.join().unwrap();
}

#[test]
fn a_group_whose_members_changed_elsewhere_is_a_conflict_and_a_deleted_group_goes_with_its_contacts_kept()
 {
    let (mut session, server) = script(|_| {
        vec![call(
            "GET",
            "/v1/contactGroups/g1",
            200,
            group(
                "contactGroups/g1",
                "Friends",
                "ge1",
                &["people/c1", "people/c9"],
            ),
        )]
    });
    let known = serde_json::from_value::<Group>(group(
        "contactGroups/g1",
        "Friends",
        "ge1",
        &["people/c1"],
    ))
    .unwrap()
    .tag();
    let card =
        VCard::new_group("contactGroups/g1", "Friends", &["people/c1".to_owned()], 0).serialize();
    assert_eq!(
        session
            .put("contactGroups/g1", &card, &Condition::Match(known))
            .unwrap(),
        Stored::Conflict { href: None }
    );
    server.join().unwrap();

    let current = group("contactGroups/g1", "Friends", "ge1", &["people/c1"]);
    let tag = serde_json::from_value::<Group>(current.clone())
        .unwrap()
        .tag();
    let (mut session, server) = script(|_| {
        vec![
            call("GET", "/v1/contactGroups/g1", 200, current),
            call("DELETE", "/v1/contactGroups/g1", 200, json!({})).checking(|query, _| {
                // Deleting a label does not delete the contacts under it.
                assert!(query.contains("deleteContacts=false"), "{query}");
            }),
        ]
    });
    assert_eq!(
        session.delete("contactGroups/g1", &tag).unwrap(),
        Removed::Removed
    );
    server.join().unwrap();
}
