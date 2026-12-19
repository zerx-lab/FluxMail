use fluxmail_proto::{
    Command, Event, Failure, FailureKind, KeywordHue, MailView, MessageId, MessageScope, Query,
    Response, Tag, TagId,
};

use crate::Error;
use crate::engine::rig::{Rig, server};

fn listed(rig: &Rig) -> Vec<Tag> {
    match rig.engine.query(Query::Tags).unwrap() {
        Response::Tags(tags) => tags,
        response => panic!("{response:?}"),
    }
}

fn add(rig: &Rig, name: &str) -> Result<(), Error> {
    rig.engine.execute(Command::AddTag {
        name: name.to_owned(),
        color: KeywordHue::Blue,
    })
}

fn changed(rig: &Rig) -> Vec<Tag> {
    match rig.until(|event| matches!(event, Event::TagsChanged(_))) {
        Event::TagsChanged(tags) => tags,
        event => panic!("{event:?}"),
    }
}

fn upserted(rig: &Rig) -> Vec<fluxmail_proto::MessageSummary> {
    match rig.until(|event| matches!(event, Event::MessagesUpserted(_))) {
        Event::MessagesUpserted(messages) => messages,
        event => panic!("{event:?}"),
    }
}

fn names(tags: &[Tag]) -> Vec<&str> {
    tags.iter().map(|tag| tag.name.as_str()).collect()
}

#[test]
fn tags_are_added_listed_by_name_changed_and_removed_with_events() {
    let rig = Rig::new(server());
    assert!(listed(&rig).is_empty());
    rig.drain();

    add(&rig, "  Work  ").unwrap();
    let after = changed(&rig);
    assert_eq!(names(&after), ["Work"]);
    assert_eq!(after[0].color, KeywordHue::Blue);
    add(&rig, "home").unwrap();
    add(&rig, "Apple").unwrap();
    assert_eq!(names(&changed(&rig)), ["home", "Work"]);
    assert_eq!(names(&changed(&rig)), ["Apple", "home", "Work"]);
    assert_eq!(names(&listed(&rig)), ["Apple", "home", "Work"]);

    let error = add(&rig, "  work ").unwrap_err();
    assert!(matches!(error, Error::TagExists(_)), "{error:?}");
    assert_eq!(Failure::from(error).kind, FailureKind::Conflict);
    for bad in ["", "   ", "two\nlines", &"x".repeat(257)] {
        let error = add(&rig, bad).unwrap_err();
        assert!(matches!(error, Error::InvalidTag(_)), "{bad:?}: {error:?}");
        assert_eq!(Failure::from(error).kind, FailureKind::InvalidInput);
    }

    let work = listed(&rig)[2].id;
    assert_eq!(listed(&rig)[2].name, "Work");
    rig.engine
        .execute(Command::UpdateTag {
            id: work,
            name: "Job".to_owned(),
            color: KeywordHue::Teal,
        })
        .unwrap();
    let after = changed(&rig);
    assert_eq!(names(&after), ["Apple", "home", "Job"]);
    assert_eq!(after[2].color, KeywordHue::Teal);
    assert_eq!(after[2].id, work);

    let home = listed(&rig)[1].id;
    let error = rig
        .engine
        .execute(Command::UpdateTag {
            id: home,
            name: "APPLE".to_owned(),
            color: KeywordHue::Red,
        })
        .unwrap_err();
    assert!(matches!(error, Error::TagExists(_)), "{error:?}");

    rig.engine.execute(Command::RemoveTag { id: work }).unwrap();
    let after = changed(&rig);
    assert_eq!(names(&after), ["Apple", "home"]);
    assert!(
        rig.drain()
            .iter()
            .all(|event| !matches!(event, Event::MessagesUpserted(_))),
        "no message carried the tag"
    );

    let gone = TagId::new(99);
    for command in [
        Command::UpdateTag {
            id: gone,
            name: "x".to_owned(),
            color: KeywordHue::Red,
        },
        Command::RemoveTag { id: gone },
    ] {
        let error = rig.engine.execute(command).unwrap_err();
        assert!(
            matches!(error, Error::TagNotFound(id) if id == gone),
            "{error:?}"
        );
        assert_eq!(Failure::from(error).kind, FailureKind::NotFound);
    }
}

#[test]
fn set_tags_mirrors_valid_keywords_keeps_local_tags_and_swaps_on_rename_and_remove() {
    let rig = Rig::new(server());
    let uid = rig
        .fx
        .server
        .deliver("INBOX", "Tagged", crate::testing::unseen());
    rig.sync();
    let inbox = rig.mailbox("INBOX").id;
    let message = rig.id_of(inbox, "Tagged");

    add(&rig, "project").unwrap();
    let project = changed(&rig)[0].id;
    add(&rig, "two words").unwrap();
    let words = changed(&rig)[1].id;
    rig.drain();

    rig.engine
        .execute(Command::SetTags {
            messages: vec![message],
            add: vec![project],
            remove: Vec::new(),
        })
        .unwrap();
    let announced = upserted(&rig);
    assert_eq!(announced[0].id, message);
    assert_eq!(announced[0].tags, [project]);
    assert!(announced[0].keywords.contains(&"project".to_owned()));

    rig.engine
        .execute(Command::SetTags {
            messages: vec![message],
            add: vec![words],
            remove: Vec::new(),
        })
        .unwrap();
    let announced = upserted(&rig);
    assert_eq!(announced[0].tags, {
        let mut tags = vec![project, words];
        tags.sort_unstable();
        tags
    });
    assert!(
        !announced[0]
            .keywords
            .iter()
            .any(|keyword| keyword == "two words"),
        "IMAP cannot carry a keyword with a space: {:?}",
        announced[0].keywords
    );
    rig.sync();
    assert_eq!(
        rig.fx.server.keywords_of("INBOX", uid),
        Some(vec!["project".to_owned()])
    );

    // Renaming swaps the keyword on the server at the next sync.
    rig.engine
        .execute(Command::UpdateTag {
            id: project,
            name: "Project2".to_owned(),
            color: KeywordHue::Purple,
        })
        .unwrap();
    assert_eq!(names(&changed(&rig)), ["Project2", "two words"]);
    rig.sync();
    assert_eq!(
        rig.fx.server.keywords_of("INBOX", uid),
        Some(vec!["Project2".to_owned()])
    );
    let stored = rig.stored(message);
    assert_eq!(stored.tags, {
        let mut tags = vec![project, words];
        tags.sort_unstable();
        tags
    });

    // Removing takes the local tag and its mirrored keyword off.
    rig.engine
        .execute(Command::RemoveTag { id: project })
        .unwrap();
    assert_eq!(names(&changed(&rig)), ["two words"]);
    let announced = upserted(&rig);
    assert_eq!(announced[0].id, message);
    assert_eq!(announced[0].tags, [words]);
    assert!(
        !announced[0]
            .keywords
            .iter()
            .any(|keyword| keyword == "Project2")
    );
    rig.sync();
    assert_eq!(rig.fx.server.keywords_of("INBOX", uid), Some(Vec::new()));

    rig.engine
        .execute(Command::SetTags {
            messages: vec![message],
            add: Vec::new(),
            remove: vec![words],
        })
        .unwrap();
    let announced = upserted(&rig);
    assert!(announced[0].tags.is_empty());
    assert_eq!(rig.stored(message).tags, Vec::new());

    // Unknown tags and messages refuse the command.
    let error = rig
        .engine
        .execute(Command::SetTags {
            messages: vec![message],
            add: vec![TagId::new(99)],
            remove: Vec::new(),
        })
        .unwrap_err();
    assert!(matches!(error, Error::TagNotFound(id) if id == TagId::new(99)));
    let unknown = MessageId::new(9999);
    let error = rig
        .engine
        .execute(Command::SetTags {
            messages: vec![unknown],
            add: vec![words],
            remove: Vec::new(),
        })
        .unwrap_err();
    assert!(matches!(error, Error::MessageNotFound(id) if id == unknown));

    // Removal wins over addition in one command.
    rig.engine
        .execute(Command::SetTags {
            messages: vec![message],
            add: vec![words],
            remove: vec![words],
        })
        .unwrap();
    assert!(rig.stored(message).tags.is_empty());
}

#[test]
fn a_server_that_refuses_keywords_does_not_lose_local_tags() {
    let rig = Rig::new(server());
    let uid = rig
        .fx
        .server
        .deliver("INBOX", "Refused", crate::testing::unseen());
    rig.sync();
    let inbox = rig.mailbox("INBOX").id;
    let message = rig.id_of(inbox, "Refused");
    rig.fx.server.set_refuse_keywords(true);

    add(&rig, "refused").unwrap();
    let tag = changed(&rig)[0].id;
    rig.drain();
    rig.engine
        .execute(Command::SetTags {
            messages: vec![message],
            add: vec![tag],
            remove: Vec::new(),
        })
        .unwrap();
    let announced = upserted(&rig);
    assert_eq!(announced[0].tags, [tag]);
    assert!(announced[0].keywords.contains(&"refused".to_owned()));

    rig.sync();
    // The server dropped the keyword; the resync replaced the stored
    // keywords, but the local tag stayed.
    assert_eq!(rig.fx.server.keywords_of("INBOX", uid), Some(Vec::new()));
    let stored = rig.stored(message);
    assert!(!stored.keywords.iter().any(|keyword| keyword == "refused"));
    assert_eq!(stored.tags, [tag]);
    assert_eq!(
        rig.listed(MessageScope::View(MailView::Tag(tag)))[0].id,
        message
    );

    rig.sync();
    assert_eq!(rig.stored(message).tags, [tag]);
    assert_eq!(
        rig.listed(MessageScope::View(MailView::Tag(tag)))[0].id,
        message
    );
}

#[test]
fn keyword_mirroring_follows_the_account_protocol() {
    use super::{Mirror, gmail_imap};
    use fluxmail_proto::{Endpoint, ImapSettings, Security};

    assert!(!Mirror::None.allows("project"));
    assert!(Mirror::Atom.allows("project"));
    assert!(!Mirror::Atom.allows("two words"));
    assert!(Mirror::Any.allows("two words"));

    let imap = |host: &str, username: &str| ImapSettings {
        incoming: Endpoint {
            host: host.to_owned(),
            port: 993,
            security: Security::Tls,
        },
        outgoing: Endpoint {
            host: "smtp.example.org".to_owned(),
            port: 587,
            security: Security::StartTls,
        },
        username: username.to_owned(),
        auth: fluxmail_proto::Auth::Password,
        sieve: None,
    };
    assert!(gmail_imap(&imap("imap.gmail.com", "ada@example.com")));
    assert!(gmail_imap(&imap("imap.example.org", "ada@gmail.com")));
    assert!(!gmail_imap(&imap("imap.example.org", "ada@example.org")));
}
