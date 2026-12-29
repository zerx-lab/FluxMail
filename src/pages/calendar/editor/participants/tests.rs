use super::*;

#[test]
fn pasted_guests_keep_names_and_never_reset_a_previous_response() {
    let original = Participant {
        status: ParticipationStatus::Declined,
        role: ParticipantRole::Optional,
        rsvp: true,
        ..participant(Some("Existing"), "ada@work.test").unwrap()
    };
    let rows = [original];
    let (added, skipped) = additions(
        &rows,
        "ADA@work.test；\"Park, Lee\" <lee@WORK.test>, Lee@work.test\n乐乐 <lele@work.test>",
    )
    .unwrap();
    assert_eq!(skipped, 2);
    let names: Vec<_> = added.iter().map(|who| who.name.as_deref()).collect();
    assert_eq!(names, [Some("Park, Lee"), Some("乐乐")]);
    assert!(
        added
            .iter()
            .all(|p| !p.rsvp && p.status == ParticipationStatus::NeedsAction)
    );
    assert_eq!(added.first().unwrap().address, "lee@work.test");
}

#[test]
fn pasted_guests_match_idn_contacts_and_keep_the_first_spelling() {
    let saved = [participant(Some("Ada"), "Ada@xn--bcher-kva.de").unwrap()];
    let (added, skipped) = additions(
        &saved,
        "ada@bücher.de; Lee <Lee@bücher.de>; lee@xn--bcher-kva.de; lee+ops@bücher.de",
    )
    .unwrap();
    assert_eq!(skipped, 2);
    let addresses: Vec<_> = added.iter().map(|row| row.address.as_str()).collect();
    assert_eq!(addresses, ["Lee@bücher.de", "lee+ops@bücher.de"]);
}

#[test]
fn invalid_pastes_do_not_add_even_the_first_valid_address() {
    for input in [
        "ada@work.test; Bad input",
        "ada@work.test; <b@work.test> cc@work.test",
        "ada@work.test; c\nc@work.test",
        "ada@work.test; bad..dot@work.test",
    ] {
        assert_eq!(additions(&[], input), Err(2));
    }
    assert_eq!(additions(&[], ";; ,"), Err(1));
}
