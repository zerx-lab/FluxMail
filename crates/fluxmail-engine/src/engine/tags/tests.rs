use fluxmail_proto::{
    Command, Event, Failure, FailureKind, KeywordHue, MailView, MessageId, MessageScope, Query,
    Response, Tag, TagId,
};

use crate::Error;
use crate::Storage as _;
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

/// The next update of messages with their stored tags and keywords. One that
/// background fetching published before the last command has older ones.
fn upserted(rig: &Rig) -> Vec<fluxmail_proto::MessageSummary> {
    let current = |event: &Event| {
        matches!(event, Event::MessagesUpserted(rows) if rows.iter().all(|row| {
            let stored = rig.stored(row.id);
            (&stored.tags, &stored.keywords) == (&row.tags, &row.keywords)
        }))
    };
    match rig.until(current) {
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
    rig.drain();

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
    use fluxmail_proto::{
        Endpoint, ImapSettings, Pop3Retention, Pop3Settings, Security, ServerSettings,
    };

    assert!(!Mirror::None.allows("project"));
    assert!(Mirror::Atom.allows("project"));
    assert!(!Mirror::Atom.allows("two words"));
    assert!(!Mirror::Atom.allows("$draft"));
    assert!(!Mirror::Atom.allows("$seen"));
    assert!(!Mirror::Atom.allows("$flagged"));
    assert!(Mirror::Any.allows("two words"));
    assert!(!Mirror::Any.allows("$Junk"));
    assert!(!Mirror::Any.allows("\\Important"));
    assert!(!Mirror::Any.allows("   "));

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

    let target = |settings: ServerSettings| {
        use crate::Storage;
        let mut storage = crate::testing::MemoryStorage::default();
        let account = storage
            .insert_account(&fluxmail_proto::NewAccount {
                display_name: String::new(),
                address: fluxmail_proto::EmailAddress::parse("ada@example.com").unwrap(),
            })
            .unwrap();
        storage.set_account_settings(account.id, &settings).unwrap();
        Mirror::of(&storage, account.id).unwrap()
    };
    assert!(matches!(
        target(ServerSettings::Imap(imap(
            "imap.gmail.com",
            "ada@example.com"
        ))),
        Mirror::Any
    ));
    assert!(matches!(
        target(ServerSettings::Imap(imap(
            "imap.example.org",
            "ada@example.com"
        ))),
        Mirror::Atom
    ));
    assert!(matches!(
        target(ServerSettings::Graph(
            fluxmail_proto::GraphSettings::default()
        )),
        Mirror::Any
    ));
    assert!(matches!(
        target(ServerSettings::Gmail(
            fluxmail_proto::GmailSettings::default()
        )),
        Mirror::Any
    ));
    let pop3 = ServerSettings::Pop3(Pop3Settings {
        incoming: Endpoint {
            host: "pop.example.org".to_owned(),
            port: 995,
            security: Security::Tls,
        },
        outgoing: Endpoint {
            host: "smtp.example.org".to_owned(),
            port: 587,
            security: Security::StartTls,
        },
        username: "ada@example.org".to_owned(),
        auth: fluxmail_proto::Auth::Password,
        retention: Pop3Retention::Keep,
        sieve: None,
    });
    assert!(matches!(target(pop3), Mirror::None));
}

#[test]
fn gmail_imap_mirrors_tag_names_with_spaces_across_rename() {
    use fluxmail_proto::ServerSettings;

    let mut settings = crate::testing::imap_settings();
    settings.username = "ada@gmail.com".to_owned();
    settings.incoming.host = "imap.gmail.com".to_owned();
    let fx = server();
    let uid = fx
        .server
        .deliver("INBOX", "Labelled", crate::testing::unseen());
    let rig = Rig::with_settings(fx, "ada@gmail.com", ServerSettings::Imap(settings));
    rig.sync();
    let inbox = rig.mailbox("INBOX").id;
    let message = rig.id_of(inbox, "Labelled");

    add(&rig, "Two Words").unwrap();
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
    assert!(announced[0].keywords.contains(&"Two Words".to_owned()));
    rig.sync();
    assert_eq!(
        rig.fx.server.keywords_of("INBOX", uid),
        Some(vec!["Two Words".to_owned()])
    );

    rig.engine
        .execute(Command::UpdateTag {
            id: tag,
            name: "Renamed Label".to_owned(),
            color: KeywordHue::Orange,
        })
        .unwrap();
    assert_eq!(names(&changed(&rig)), ["Renamed Label"]);
    rig.sync();
    assert_eq!(
        rig.fx.server.keywords_of("INBOX", uid),
        Some(vec!["Renamed Label".to_owned()]),
        "the renamed label reached the server"
    );
    let stored = rig.stored(message);
    assert_eq!(stored.tags, [tag]);
    assert_eq!(stored.keywords, ["Renamed Label"]);
}

#[test]
fn renaming_to_a_space_name_on_a_plain_imap_server_drops_the_old_keyword() {
    let rig = Rig::new(server());
    let uid = rig
        .fx
        .server
        .deliver("INBOX", "Alpha", crate::testing::unseen());
    rig.sync();
    let inbox = rig.mailbox("INBOX").id;
    let message = rig.id_of(inbox, "Alpha");
    add(&rig, "alpha").unwrap();
    let tag = changed(&rig)[0].id;
    rig.drain();
    rig.engine
        .execute(Command::SetTags {
            messages: vec![message],
            add: vec![tag],
            remove: Vec::new(),
        })
        .unwrap();
    upserted(&rig);
    rig.sync();
    assert_eq!(
        rig.fx.server.keywords_of("INBOX", uid),
        Some(vec!["alpha".to_owned()])
    );

    rig.engine
        .execute(Command::UpdateTag {
            id: tag,
            name: "has space".to_owned(),
            color: KeywordHue::Orange,
        })
        .unwrap();
    assert_eq!(names(&changed(&rig)), ["has space"]);
    rig.sync();
    assert_eq!(
        rig.fx.server.keywords_of("INBOX", uid),
        Some(Vec::new()),
        "the old keyword is removed and the invalid new one is not sent"
    );
    let stored = rig.stored(message);
    assert_eq!(stored.tags, [tag]);
    assert!(stored.keywords.is_empty());
}

#[test]
fn renaming_a_local_only_tag_to_a_valid_name_pushes_the_new_keyword() {
    let rig = Rig::new(server());
    let uid = rig
        .fx
        .server
        .deliver("INBOX", "Local", crate::testing::unseen());
    rig.sync();
    let inbox = rig.mailbox("INBOX").id;
    let message = rig.id_of(inbox, "Local");
    add(&rig, "has space").unwrap();
    let tag = changed(&rig)[0].id;
    rig.drain();
    rig.engine
        .execute(Command::SetTags {
            messages: vec![message],
            add: vec![tag],
            remove: Vec::new(),
        })
        .unwrap();
    upserted(&rig);
    rig.sync();
    assert_eq!(rig.fx.server.keywords_of("INBOX", uid), Some(Vec::new()));

    rig.engine
        .execute(Command::UpdateTag {
            id: tag,
            name: "now-valid".to_owned(),
            color: KeywordHue::Teal,
        })
        .unwrap();
    changed(&rig);
    rig.sync();
    assert_eq!(
        rig.fx.server.keywords_of("INBOX", uid),
        Some(vec!["now-valid".to_owned()]),
        "renaming a local-only tag to a valid name pushes the keyword"
    );
    assert_eq!(rig.stored(message).tags, [tag]);
}

#[test]
fn tags_apply_to_every_copy_and_remove_tag_strips_them_all() {
    let fx = server();
    fx.server.offer(|features| {
        features.uidplus = true;
        features.objectid = true;
    });
    let inbox_uid = fx
        .server
        .deliver("INBOX", "Copied", crate::testing::unseen());
    let archive_uid = fx
        .server
        .deliver("Archive", "Copied", crate::testing::unseen());
    fx.server
        .set_object_ids("INBOX", inbox_uid, "object-copied", None);
    fx.server
        .set_object_ids("Archive", archive_uid, "object-copied", None);
    let rig = Rig::new(fx);
    rig.sync();
    let inbox = rig.mailbox("INBOX").id;
    let archive = rig.mailbox("Archive").id;
    let first = rig.id_of(inbox, "Copied");
    let second = rig.id_of(archive, "Copied");
    assert_ne!(first, second);

    add(&rig, "shared").unwrap();
    let tag = changed(&rig)[0].id;
    rig.drain();
    rig.engine
        .execute(Command::SetTags {
            messages: vec![first],
            add: vec![tag],
            remove: Vec::new(),
        })
        .unwrap();
    let announced = upserted(&rig);
    assert_eq!(announced.len(), 2);
    assert!(announced.iter().all(|summary| summary.tags == [tag]));
    assert_eq!(rig.stored(first).tags, [tag]);
    assert_eq!(rig.stored(second).tags, [tag]);
    assert_eq!(
        rig.listed(MessageScope::View(MailView::Tag(tag)))
            .iter()
            .map(|summary| summary.id)
            .collect::<Vec<_>>(),
        [first],
        "copies of one server message list once in a view"
    );

    rig.engine
        .execute(Command::SetTags {
            messages: vec![first],
            add: Vec::new(),
            remove: vec![tag],
        })
        .unwrap();
    let announced = upserted(&rig);
    assert_eq!(announced.len(), 2);
    assert!(announced.iter().all(|summary| summary.tags.is_empty()));
    assert!(rig.stored(first).tags.is_empty());
    assert!(rig.stored(second).tags.is_empty());

    rig.engine
        .execute(Command::SetTags {
            messages: vec![first],
            add: vec![tag],
            remove: Vec::new(),
        })
        .unwrap();
    upserted(&rig);
    rig.engine.execute(Command::RemoveTag { id: tag }).unwrap();
    changed(&rig);
    let announced = upserted(&rig);
    assert_eq!(announced.len(), 2);
    assert!(announced.iter().all(|summary| summary.tags.is_empty()));
    assert!(rig.stored(first).tags.is_empty());
    assert!(rig.stored(second).tags.is_empty());
}

#[test]
fn renaming_a_server_only_tag_to_an_unmirrorable_name_keeps_local_membership() {
    let mut rig = Rig::new(server());
    let uid = rig
        .fx
        .server
        .deliver("INBOX", "Work", crate::testing::unseen());
    rig.sync();
    let inbox = rig.mailbox("INBOX").id;
    let message = rig.id_of(inbox, "Work");
    add(&rig, "Work").unwrap();
    let tag = changed(&rig)[0].id;
    rig.drain();
    rig.engine
        .execute(Command::SetTags {
            messages: vec![message],
            add: vec![tag],
            remove: Vec::new(),
        })
        .unwrap();
    upserted(&rig);
    rig.sync();
    assert_eq!(
        rig.fx.server.keywords_of("INBOX", uid),
        Some(vec!["Work".to_owned()])
    );
    // Make the membership server-only, as for a tag created on another
    // client: the local rows carry no tag id, only the keyword.
    rig.fx
        .storage
        .set_message_tags(&[(message, Vec::new())])
        .unwrap();
    assert!(rig.stored(message).tags.is_empty());

    rig.engine
        .execute(Command::UpdateTag {
            id: tag,
            name: "Two Words".to_owned(),
            color: KeywordHue::Orange,
        })
        .unwrap();
    changed(&rig);
    rig.sync();
    assert_eq!(
        rig.fx.server.keywords_of("INBOX", uid),
        Some(Vec::new()),
        "the old keyword no longer fits the renamed tag"
    );
    let stored = rig.stored(message);
    assert_eq!(
        stored.tags,
        [tag],
        "the inherited server membership became local before the old keyword left"
    );
}

#[test]
fn a_read_only_mailbox_keeps_tags_local_without_queueing_keyword_writes() {
    use fluxmail_proto::MailboxRights;

    let fx = server();
    fx.server.set_access(
        "INBOX",
        true,
        Some(MailboxRights {
            write: false,
            ..MailboxRights::ALL
        }),
    );
    fx.server
        .deliver("INBOX", "Read only", crate::testing::unseen());
    let rig = Rig::new(fx);
    rig.sync();
    let inbox = rig.mailbox("INBOX").id;
    let message = rig.id_of(inbox, "Read only");
    let rights = rig
        .fx
        .storage
        .mailbox(inbox)
        .unwrap()
        .unwrap()
        .mailbox
        .rights
        .unwrap();
    assert!(!rights.write, "the server reported no write right");

    add(&rig, "project").unwrap();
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
    assert!(
        announced[0].keywords.is_empty(),
        "a read-only mailbox does not queue keyword writes: {:?}",
        announced[0].keywords
    );
}
