use super::*;
use fluxmail_proto::{Account, AccountId, Auth, EmailAddress, JmapSettings, ServerSettings};

fn owner(delegated: &str) -> Account {
    Account {
        id: AccountId::new(24),
        address: EmailAddress::parse("work@example.org").unwrap(),
        display_name: String::new(),
        settings: Some(ServerSettings::Jmap(JmapSettings {
            session_url: "https://work.example.org/session".into(),
            username: "private-login".into(),
            account_id: Some(delegated.into()),
            auth: Auth::Password,
        })),
        sync_interval_secs: None,
    }
}

fn pattern() -> Template {
    Template {
        name: "Quotes".into(),
        sender: "Bids@例子.公司".into(),
        phrase: "RFQ-12".into(),
        project: "Procurement".into(),
        actions: vec![
            Action {
                title: "Check tax".into(),
                person: String::new(),
            },
            Action {
                title: "Compare bids".into(),
                person: "Anna".into(),
            },
        ],
    }
}

#[test]
fn a_supplier_and_a_project_number_must_both_match_even_for_encoded_mailboxes() {
    let mut item = pattern();
    item.validate().unwrap();
    let from = "bids@xn--fsqu00a.xn--55qx5d";
    assert!(item.matches(from, "报价[rfq-12]"));
    assert!(!item.matches(from, "RFQ-120"));
    assert!(!item.matches(from, "XRFQ-12"));
    assert!(!item.matches("Other@例子.公司", "RFQ-12"));
    assert!(!item.matches("List <Bids@例子.公司>", "RFQ-12"));
    item.sender.clear();
    assert!(item.matches("elsewhere@example.org", "Re: RFQ-12"));
    item.phrase.clear();
    assert_eq!(item.validate(), Err("office.pattern.no_conditions"));
}

#[test]
fn preview_keeps_an_existing_project_and_never_reopens_or_reassigns_actions() {
    let plan = pattern();
    let current = TaskStep {
        title: "Check   TAX".into(),
        person: "Existing owner".into(),
        done: true,
        due: Some(120),
        ..Default::default()
    };
    let result = plan.preview("Other project", std::slice::from_ref(&current));
    assert!(result.project.is_none());
    assert_eq!(result.skipped, ["Check tax"]);
    assert_eq!(
        result.additions,
        vec![TaskStep {
            title: "Compare bids".into(),
            person: "Anna".into(),
            ..Default::default()
        }]
    );
    let mut saved = vec![current];
    saved.extend(result.additions);
    let again = plan.preview("Other project", &saved);
    assert!(again.additions.is_empty());
    assert_eq!(
        plan.preview("", &[]).project.as_deref(),
        Some("Procurement")
    );
}

#[test]
fn delegation_parks_a_template_and_stale_edits_cannot_replace_it() {
    let one = MailboxKey::of(&owner("private-one"));
    let two = MailboxKey::of(&owner("private-two"));
    let mut book = Book::default();
    let item = pattern();
    book.change(&one, None, Some(item.clone())).unwrap();
    assert!(!one.present(&[owner("private-two")]));
    assert!(one.owner_present(&[owner("private-two")]));
    assert!(!one.owner_present(&[]));
    assert_eq!(book.change(&two, Some(&item), None), Err(CHANGED));
    book.change(&two, None, Some(item.clone())).unwrap();
    assert_eq!(
        book.change(&two, None, Some(item.clone())),
        Err("office.pattern.duplicate")
    );
    let mut revision = item.clone();
    revision.phrase = "RFQ-126".into();
    book.change(&one, Some(&item), Some(revision)).unwrap();
    assert_eq!(book.change(&one, Some(&item), None), Err(CHANGED));
    let raw = serde_json::to_string(&book).unwrap();
    assert!(serde_json::from_str::<Book>(&raw).unwrap() == book);
    for secret in [
        "private-one",
        "private-two",
        "private-login",
        "session",
        "work@example.org",
        "remind_at",
        "done",
        "note",
    ] {
        assert!(!raw.contains(secret));
    }
}

#[test]
fn no_blank_or_duplicate_actions_and_no_silent_evictions_at_capacity() {
    let mut item = pattern();
    item.actions.push(Action {
        title: "Check Tax".into(),
        person: "Sam".into(),
    });
    assert_eq!(item.validate(), Err("office.pattern.repeated"));
    item.actions.pop();
    item.actions.push(Action {
        title: "\u{200d}".into(),
        person: String::new(),
    });
    assert_eq!(item.validate(), Err("office.pattern.invalid_actions"));
    item.actions.pop();
    let mut book = Book::default();
    let key = MailboxKey::of(&owner("first"));
    for number in 0..LIMIT {
        let mut entry = item.clone();
        entry.name = format!("Plan {number}");
        book.change(&key, None, Some(entry)).unwrap();
    }
    let before = book.clone();
    assert_eq!(
        book.change(&key, None, Some(item)),
        Err("office.pattern.limit")
    );
    assert!(before == book);
}
