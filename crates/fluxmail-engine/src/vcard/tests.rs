use fluxmail_proto::{Bytes, ContactEmail, ContactFields, ContactPhone, ContactPhoto, ContactUrl};

use super::*;

const ADA_30: &str = "BEGIN:VCARD\r\n\
VERSION:3.0\r\n\
UID:ada-1\r\n\
FN:Ada King\\, Countess of Lovelace\r\n\
N:King;Ada;Augusta;;\r\n\
ORG:Analytical Engines\\; Ltd;Programming\r\n\
EMAIL;TYPE=INTERNET,WORK,pref:ada@example.com\r\n\
item1.EMAIL;TYPE=HOME:countess@example.org\r\n\
item1.X-ABLabel:Old\r\n\
TEL;TYPE=CELL,VOICE:+44 20 7946 0958\r\n\
TEL;WORK;VOICE:+44 20 7946 0000\r\n\
NOTE:First line\\nSecond\\, with comma\\; and \\\\ backslash\r\n\
PHOTO;ENCODING=b;TYPE=JPEG:/9j/4AAQSkZJRg==\r\n\
ADR;TYPE=HOME:;;12 St James's Square;London;;SW1Y 4JH;UK\r\n\
END:VCARD\r\n";

fn ada() -> VCard {
    VCard::parse_all(ADA_30).unwrap().remove(0)
}

fn email(address: &str, label: Option<&str>) -> ContactEmail {
    ContactEmail {
        address: address.to_owned(),
        label: label.map(str::to_owned),
    }
}

fn phone(number: &str, label: Option<&str>) -> ContactPhone {
    ContactPhone {
        number: number.to_owned(),
        label: label.map(str::to_owned),
    }
}

#[test]
fn a_30_card_reads_into_fields() {
    let card = ada();
    assert_eq!(card.uid().as_deref(), Some("ada-1"));
    assert_eq!(
        card.fields(),
        ContactFields {
            name: "Ada King, Countess of Lovelace".to_owned(),
            emails: vec![
                email("ada@example.com", Some("work")),
                email("countess@example.org", Some("home")),
            ],
            phones: vec![
                phone("+44 20 7946 0958", Some("cell")),
                phone("+44 20 7946 0000", Some("work")),
            ],
            organization: "Analytical Engines; Ltd".to_owned(),
            department: Some("Programming".to_owned()),
            notes: "First line\nSecond, with comma; and \\ backslash".to_owned(),
            given_name: "Ada".to_owned(),
            family_name: "King".to_owned(),
            addresses: vec![ContactAddress {
                label: Some("home".to_owned()),
                street: "12 St James's Square".to_owned(),
                locality: "London".to_owned(),
                postal_code: "SW1Y 4JH".to_owned(),
                country: "UK".to_owned(),
                ..ContactAddress::default()
            }],
            photo: Some(ContactPhoto {
                media_type: "image/jpeg".to_owned(),
                data: Bytes(b"\xff\xd8\xff\xe0\0\x10JFIF".to_vec()),
            }),
            ..ContactFields::default()
        }
    );
}

#[test]
fn a_40_card_with_uri_phones_and_a_name_only_in_n_reads() {
    let text = "BEGIN:VCARD\nVERSION:4.0\nN:Lovelace;Ada;Augusta;Countess;\nTEL;VALUE=uri;TYPE=voice,home:tel:+44-20-7946-0958\nEMAIL;PREF=1:ADA@Example.com\nEND:VCARD\n";
    let fields = VCard::parse_all(text).unwrap().remove(0).fields();
    assert_eq!(fields.name, "Countess Ada Augusta Lovelace");
    assert_eq!(fields.phones, vec![phone("+44-20-7946-0958", Some("home"))]);
    // The address keeps its case: it is how the person wrote it.
    assert_eq!(fields.emails, vec![email("ADA@Example.com", None)]);
}

#[test]
fn a_quoted_list_of_types_gives_the_label_a_plain_one_gives() {
    for (types, label) in [
        ("\"voice,home\"", Some("home")),
        ("\"work,voice\"", Some("work")),
        ("voice,\"pref, cell\"", Some("cell")),
        ("\"voice\"", None),
    ] {
        let text = format!(
            "BEGIN:VCARD\nVERSION:4.0\nFN:Ada\nTEL;VALUE=uri;TYPE={types}:tel:+1-555-555-5555\nEND:VCARD\n"
        );
        let card = VCard::parse_all(&text).unwrap().remove(0);
        assert_eq!(
            card.fields().phones,
            vec![phone("+1-555-555-5555", label)],
            "{types}"
        );
        // Written back as it came.
        assert_eq!(
            VCard::parse_all(&card.serialize()).unwrap(),
            [card],
            "{types}"
        );
    }
}

#[test]
fn folded_lines_unfold_with_spaces_and_tabs_and_a_byte_order_mark_is_ignored() {
    let text = "\u{feff}BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Ada \r\n Love\r\n\tlace\r\nNOTE:one\r\n two\r\nEND:VCARD\r\n";
    let fields = VCard::parse_all(text).unwrap().remove(0).fields();
    assert_eq!(fields.name, "Ada Lovelace");
    assert_eq!(fields.notes, "onetwo");
}

#[test]
fn parameter_values_may_hold_quoted_separators_and_carets() {
    let text = "BEGIN:VCARD\nVERSION:4.0\nFN:X\nitem2.EMAIL;LABEL=\"a:b;c,d\";TYPE=work:x@y.z\nX-NOTE;LABEL=Say ^'hi^'^nbye ^^:v\nEND:VCARD\n";
    let card = VCard::parse_all(text).unwrap().remove(0);
    let email = card
        .properties()
        .iter()
        .find(|property| property.name == "EMAIL")
        .unwrap();
    assert_eq!(email.group.as_deref(), Some("item2"));
    assert_eq!(email.params[0].values, vec!["a:b;c,d".to_owned()]);
    assert_eq!(email.value, "x@y.z");
    let note = card
        .properties()
        .iter()
        .find(|property| property.name == "X-NOTE")
        .unwrap();
    assert_eq!(note.params[0].values, vec!["Say \"hi\"\nbye ^".to_owned()]);
    // Written back, the parameter is quoted and caret-encoded again.
    let again = VCard::parse_all(&card.serialize()).unwrap().remove(0);
    assert_eq!(again, card);
    assert!(card.serialize().contains("LABEL=\"Say ^'hi^'^nbye ^^\""));
}

#[test]
fn fields_survive_a_round_trip_through_text() {
    let fields = ContactFields {
        name: "Zoë Müller-Łukasiewicz, Jr.".to_owned(),
        emails: vec![
            email("zoe@example.com", Some("work")),
            email("zoe+tag@example.org", None),
        ],
        phones: vec![phone("+49 30 1234567", Some("cell")), phone("112", None)],
        organization: "Acme; Inc, Ltd".to_owned(),
        department: Some("R&D, Europe; West".to_owned()),
        notes:
            "Line one\nLine two; with, punctuation \\ and a trailing backslash \\\n\n日本語のメモ"
                .to_owned(),
        given_name: "Zoë".to_owned(),
        family_name: "Müller-Łukasiewicz".to_owned(),
        nickname: "Zo, Zo".to_owned(),
        title: "Engineer".to_owned(),
        addresses: vec![ContactAddress {
            label: Some("work".to_owned()),
            street: "1 Markt; Haus B".to_owned(),
            locality: "Berlin".to_owned(),
            ..ContactAddress::default()
        }],
        birthday: Some(ContactDate {
            year: None,
            month: 2,
            day: 29,
        }),
        anniversary: Some(ContactDate {
            year: Some(2004),
            month: 1,
            day: 5,
        }),
        urls: vec![ContactUrl {
            url: "https://example.org/zoe?a=1,b".to_owned(),
            label: Some("work".to_owned()),
        }],
        photo: Some(ContactPhoto {
            media_type: "image/png".to_owned(),
            data: Bytes(b"\x89PNG\r\n\x1a\n".to_vec()),
        }),
        categories: vec!["Friends, old".to_owned(), "Work".to_owned()],
    };
    let text = VCard::new("uid-7", &fields, 1_764_547_200).serialize();
    assert!(text.starts_with("BEGIN:VCARD\r\nVERSION:4.0\r\n"));
    assert!(text.ends_with("END:VCARD\r\n"));
    assert!(text.contains("REV:20251201T000000Z\r\n"));
    let card = VCard::parse_all(&text).unwrap().remove(0);
    assert_eq!(card.uid().as_deref(), Some("uid-7"));
    assert_eq!(card.fields(), fields);
    let mut legacy = ada();
    legacy.apply(&fields, 1_764_547_200);
    let text = legacy.serialize();
    assert!(text.starts_with("BEGIN:VCARD\r\nVERSION:3.0\r\n"));
    assert!(text.contains("PHOTO;ENCODING=b;TYPE=PNG:"));
    assert!(text.contains("item1.X-ABLABEL:Old\r\n"));
    assert_eq!(VCard::parse_all(&text).unwrap().remove(0).fields(), fields);
}

#[test]
fn long_lines_fold_at_75_octets_without_splitting_a_character() {
    let note = "日本語のとても長いメモ。".repeat(20) + &"x".repeat(200) + "é";
    let fields = ContactFields {
        name: "Ada".to_owned(),
        notes: note.clone(),
        ..ContactFields::default()
    };
    let text = VCard::new("u", &fields, 0).serialize();
    for line in text.split("\r\n") {
        assert!(line.len() <= FOLD_AT, "{} octets: {line}", line.len());
    }
    assert!(text.contains("\r\n "), "a long line is folded");
    assert_eq!(VCard::parse_all(&text).unwrap()[0].fields().notes, note);
}

#[test]
fn editing_a_card_keeps_what_the_address_book_does_not_model() {
    let mut card = ada();
    let mut fields = card.fields();
    fields.phones = vec![phone("+44 20 7946 0958", Some("cell"))];
    fields
        .emails
        .push(email("ada@analytical.example", Some("other")));
    fields.notes = "Rewritten".to_owned();
    card.apply(&fields, 1_764_547_200);
    let text = card.serialize();
    // Untouched lines are as they were, groups included.
    assert!(text.contains("PHOTO;ENCODING=b;TYPE=JPEG:/9j/4AAQSkZJRg==\r\n"));
    assert!(text.contains("ADR;TYPE=HOME:;;12 St James's Square;London;;SW1Y 4JH;UK\r\n"));
    // Property names are case-insensitive; they are written in uppercase.
    assert!(text.contains("item1.X-ABLABEL:Old\r\n"));
    assert!(text.contains("N:King;Ada;Augusta;;\r\n"));
    assert!(text.contains("item1.EMAIL;TYPE=HOME:countess@example.org\r\n"));
    // An address kept keeps its own parameters.
    assert!(text.contains("EMAIL;TYPE=INTERNET,WORK,pref:ada@example.com\r\n"));
    assert!(text.contains("REV:20251201T000000Z\r\n"));
    let reread = VCard::parse_all(&text).unwrap().remove(0);
    assert_eq!(reread.fields(), fields);
    assert!(reread.serialize().ends_with("END:VCARD\r\n"));
}

#[test]
fn renaming_a_contact_rewrites_fn_and_n_and_removing_a_value_removes_the_property() {
    let mut card = ada();
    let mut fields = card.fields();
    fields.name = "Ada Byron".to_owned();
    fields.organization.clear();
    fields.department = None;
    fields.notes.clear();
    card.apply(&fields, 0);
    let text = card.serialize();
    assert!(text.contains("FN:Ada Byron\r\n"));
    assert!(text.contains("N:Byron;Ada;;;\r\n"));
    assert!(!text.contains("ORG"));
    assert!(!text.contains("NOTE"));
    let reread = VCard::parse_all(&text).unwrap().remove(0).fields();
    assert_eq!(reread.name, "Ada Byron");
    assert_eq!(reread.family_name, "Byron");
    assert!(reread.organization.is_empty());
    assert!(reread.notes.is_empty());
}

#[test]
fn a_department_round_trips_escaped_separators_and_keeps_other_units_and_organizations() {
    let mut card = VCard::parse_all(
        "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Ann\r\nORG;LANGUAGE=en:Acme\\; Inc;R&D\\; Labs;Team A;Desk\\, B\r\nORG:Second;Other\r\nEND:VCARD\r\n",
    ).unwrap().remove(0);
    let mut fields = card.fields();
    assert_eq!(fields.organization, "Acme; Inc");
    assert_eq!(fields.department.as_deref(), Some("R&D; Labs"));
    fields.department = Some("A; B, C".to_owned());
    card.apply(&fields, 0);
    let text = card.serialize();
    assert!(
        text.contains("ORG;LANGUAGE=en:Acme\\; Inc;A\\; B\\, C;Team A;Desk\\, B\r\n"),
        "{text}"
    );
    assert!(text.contains("ORG:Second;Other\r\n"));
    fields.department = Some(String::new());
    card.apply(&fields, 1);
    assert!(card.serialize().contains("Acme\\; Inc;;Team A;Desk\\, B"));
    assert_eq!(card.fields().department.as_deref(), Some(""));
    fields.organization.clear();
    fields.department = Some("Accounts".to_owned());
    card.apply(&fields, 2);
    assert!(
        card.serialize()
            .contains("ORG;LANGUAGE=en:;Accounts;Team A;Desk\\, B")
    );
}

#[test]
fn changing_the_company_or_the_nickname_keeps_the_parts_that_are_not_shown() {
    let mut card = VCard::parse_all(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Ann\r\nORG:Acme;R&D\\; Labs;Team A\r\nNICKNAME:Ann,Annie\\, dear\r\nEND:VCARD\r\n",
    )
    .unwrap()
    .remove(0);
    let mut fields = card.fields();
    fields.organization = "Acme, Inc".to_owned();
    fields.nickname = "Nan".to_owned();
    card.apply(&fields, 0);
    let text = card.serialize();
    assert!(
        text.contains("ORG:Acme\\, Inc;R&D\\; Labs;Team A\r\n"),
        "{text}"
    );
    assert!(text.contains("NICKNAME:Nan,Annie\\, dear\r\n"), "{text}");

    // Without a nickname none is shown, the second one included.
    fields.nickname.clear();
    card.apply(&fields, 0);
    assert_eq!(card.fields().nickname, "");
    assert_eq!(card.fields().organization, "Acme, Inc");
}

#[test]
fn a_contact_without_a_name_is_shown_by_its_address() {
    let fields = ContactFields {
        emails: vec![email("only@example.com", None)],
        ..ContactFields::default()
    };
    let card = VCard::new("u", &fields, 0);
    assert!(card.serialize().contains("FN:only@example.com\r\n"));
}

#[test]
fn many_cards_and_text_between_them_read_in_order() {
    let text = "ignored? no: a line outside a card must still be a property\nBEGIN:VCARD\nFN:A\nEND:VCARD\n";
    // Free text is not vCard.
    assert_eq!(
        VCard::parse_all(text),
        Err(VCardError::Malformed { line: 1 })
    );

    let text = "X-NOISE:between\nBEGIN:VCARD\nFN:A\nEND:VCARD\n\nbegin:vcard\nfn:B\nend:vcard\n";
    let cards = VCard::parse_all(text).unwrap();
    let names: Vec<String> = cards.iter().map(|card| card.fields().name).collect();
    assert_eq!(names, ["A", "B"]);
    assert_eq!(VCard::parse_all("").unwrap(), Vec::<VCard>::new());
}

#[test]
fn damaged_text_is_refused_with_the_line() {
    assert_eq!(
        VCard::parse_all("BEGIN:VCARD\nFN:A\n"),
        Err(VCardError::Unterminated { line: 1 })
    );
    assert_eq!(
        VCard::parse_all("FN:A\nEND:VCARD\n"),
        Err(VCardError::Stray { line: 2 })
    );
    assert_eq!(
        VCard::parse_all("BEGIN:VCARD\nBEGIN:VCARD\nEND:VCARD\n"),
        Err(VCardError::Unterminated { line: 1 })
    );
    assert_eq!(
        VCard::parse_all("BEGIN:VCARD\nno colon here\nEND:VCARD\n"),
        Err(VCardError::Malformed { line: 2 })
    );
}

#[test]
fn a_card_without_a_uid_gets_one_and_keeps_it() {
    let mut card = VCard::parse_all("BEGIN:VCARD\nVERSION:4.0\nFN:A\nEND:VCARD\n")
        .unwrap()
        .remove(0);
    assert_eq!(card.uid(), None);
    card.ensure_uid("fresh");
    card.ensure_uid("other");
    assert_eq!(card.uid().as_deref(), Some("fresh"));
}

#[test]
fn revision_formats_utc_times() {
    assert_eq!(revision(0), "19700101T000000Z");
    assert_eq!(revision(1_764_547_200), "20251201T000000Z");
    assert_eq!(revision(951_782_399), "20000228T235959Z");
    // The leap day.
    assert_eq!(revision(951_782_400 + 86_399), "20000229T235959Z");
}

#[test]
fn reads_21_quoted_printable_charset_and_unfolded_base64() {
    let text = "BEGIN:VCARD\r\nVERSION:2.1\r\n\
FN;CHARSET=ISO-8859-1;ENCODING=QUOTED-PRINTABLE:Zo=EB=20=\r\n\
 M=FCller\r\nADR;HOME:;;1 Square;London;;;UK\r\n\
PHOTO;JPEG;ENCODING=BASE64:\r\n/9j/4AAQ\r\nSkZJRg==\r\n\r\n\
X-KEEP:original\r\nEND:VCARD\r\n";
    let card = VCard::parse_all(text).unwrap().remove(0);
    let fields = card.fields();
    assert_eq!(fields.name, "Zoë Müller");
    assert_eq!(fields.addresses[0].label.as_deref(), Some("home"));
    assert_eq!(
        fields.photo,
        Some(ContactPhoto {
            media_type: "image/jpeg".to_owned(),
            data: Bytes(b"\xff\xd8\xff\xe0\0\x10JFIF".to_vec()),
        })
    );
    let written = card.serialize();
    assert!(written.starts_with("BEGIN:VCARD\r\nVERSION:3.0\r\n"));
    assert!(written.contains("X-KEEP:original\r\n"));
    assert_eq!(
        VCard::parse_all(&written).unwrap().remove(0).fields(),
        fields
    );
}

#[test]
fn group_edits_keep_each_cards_member_dialect_and_other_properties() {
    for (kind, member, version) in [
        ("KIND", "MEMBER", "4.0"),
        (
            "X-ADDRESSBOOKSERVER-KIND",
            "X-ADDRESSBOOKSERVER-MEMBER",
            "3.0",
        ),
    ] {
        let original = format!(
            "BEGIN:VCARD\nVERSION:{version}\nFN:Friends\n{kind}:group\n\
             {member}:URN:UUID:ABC\n{member}:urn:uuid:abc\nX-KEEP:yes\nEND:VCARD\n"
        );
        let mut group = VCard::parse_all(&original).unwrap().remove(0);
        assert!(group.is_group());
        assert_eq!(group.members(), ["abc"]);
        group.set_members(&["abc".to_owned(), "def".to_owned()], 0);
        let text = group.serialize();
        assert!(text.contains(&format!("{member}:URN:UUID:ABC\r\n")));
        assert!(text.contains(&format!("{member}:urn:uuid:def\r\n")));
        assert!(text.contains("X-KEEP:yes\r\n"));
        assert_eq!(
            VCard::parse_all(&text).unwrap().remove(0).members(),
            ["abc", "def"]
        );
    }
}

/// Servers give these values as they are; none of them may add a line.
#[test]
fn a_line_break_in_a_value_written_as_is_adds_no_property() {
    let fields = ContactFields {
        name: "Ada".to_owned(),
        urls: vec![ContactUrl {
            url: "https://example.org/\r\nTEL:1".to_owned(),
            label: Some("home\nTEL:2".to_owned()),
        }],
        photo: Some(ContactPhoto {
            media_type: "image/png\r\nTEL:3".to_owned(),
            data: Bytes(vec![1, 2, 3]),
        }),
        ..ContactFields::default()
    };
    let group = VCard::new_group("g", "Team", &["a\r\nTEL:4".to_owned()], 0);
    for card in [VCard::new("u", &fields, 0), group] {
        let text = card.serialize();
        assert!(!text.lines().any(|line| line.starts_with("TEL")), "{text}");
        assert_eq!(VCard::parse_all(&text).unwrap().len(), 1, "{text}");
    }
}

#[test]
fn a_linked_photo_survives_an_edit_and_stays_out_of_fields() {
    let text = "BEGIN:VCARD\nVERSION:4.0\nFN:Ada\nPHOTO:https://example.org/ada.png\nEND:VCARD\n";
    let mut card = VCard::parse_all(text).unwrap().remove(0);
    let mut fields = card.fields();
    assert!(fields.photo.is_none());
    fields.title = "Engineer".to_owned();
    card.apply(&fields, 0);
    assert!(
        card.serialize()
            .contains("PHOTO:https://example.org/ada.png\r\n")
    );
}
