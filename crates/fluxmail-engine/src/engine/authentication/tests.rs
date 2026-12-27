use async_channel::Receiver;
use fluxmail_proto::{
    AccountSync, Auth, AuthVerdict, Command, DomainLogo, Endpoint, Event, FailureKind,
    ImapSettings, MailboxRole, MessageId, MessageScope, OAuthProvider, Query, Response, Security,
    SenderLogo, SpfCheck, SpfIdentity, SpfVerdict, SyncState,
};

use super::{Engine, receiving_hosts, url_host};
use crate::testing::{FakeMailAuth, Fixture, imap_settings, manual_sync, unseen};
use crate::{Clock, Storage};

trait Kind {
    fn kind(self) -> FailureKind;
}

impl Kind for crate::Error {
    fn kind(self) -> FailureKind {
        fluxmail_proto::Failure::from(self).kind
    }
}

fn start(fixture: &Fixture) -> (Engine, MessageId) {
    fixture
        .server
        .add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fixture.configured_account("ada@example.com");
    fixture.server.deliver_raw(
        "INBOX",
        b"From: bob@example.org\r\nSubject: Hi\r\n\r\nBody",
        unseen(),
    );
    let first_connect = fixture.server.hold_next_connect();
    let engine = Engine::new(fixture.services(), manual_sync(50));
    let events: Receiver<Event> = engine.subscribe();
    first_connect.send(()).unwrap();
    loop {
        let event = events.recv_blocking().unwrap();
        if matches!(
            event,
            Event::SyncStateChanged(AccountSync {
                state: SyncState::Idle,
                ..
            })
        ) {
            break;
        }
    }
    let message = match engine
        .query(Query::Messages {
            scope: MessageScope::Role(MailboxRole::Inbox),
            before: None,
            limit: 1,
        })
        .unwrap()
    {
        Response::Messages(items) => items.first().unwrap().id,
        response => panic!("unexpected response: {response:?}"),
    };
    (engine, message)
}

fn authentication(engine: &Engine, id: MessageId) -> fluxmail_proto::MessageAuthentication {
    match engine.query(Query::MessageAuthentication { id }).unwrap() {
        Response::MessageAuthentication(results) => results,
        response => panic!("unexpected response: {response:?}"),
    }
}

fn logo(engine: &Engine, message: MessageId) -> Option<SenderLogo> {
    match engine.query(Query::SenderLogo { message }).unwrap() {
        Response::SenderLogo(logo) => logo,
        response => panic!("unexpected response: {response:?}"),
    }
}

fn logo_error(engine: &Engine, message: MessageId) -> crate::Error {
    engine.query(Query::SenderLogo { message }).unwrap_err()
}

fn logos(engine: &Engine) -> Vec<DomainLogo> {
    match engine.query(Query::SenderLogos).unwrap() {
        Response::SenderLogos(logos) => logos,
        response => panic!("unexpected response: {response:?}"),
    }
}

/// Moves the clock past the ten minutes results are kept.
fn forget_results(fixture: &Fixture) {
    fixture.clock.set(fixture.clock.now() + 601);
}

fn sample_logo() -> SenderLogo {
    SenderLogo {
        domain: "example.org".to_owned(),
        selector: "default".to_owned(),
        svg: b"<svg/>".to_vec().into(),
        verified: false,
        certificate: None,
    }
}

#[test]
fn results_come_from_the_host_and_are_kept_for_ten_minutes() {
    let fixture = Fixture::new();
    fixture
        .mail_auth
        .set_authentication(FakeMailAuth::authentication(AuthVerdict::Pass));
    let (engine, message) = start(&fixture);
    assert_eq!(
        authentication(&engine, message).dmarc.result,
        AuthVerdict::Pass
    );
    assert_eq!(
        authentication(&engine, message).dmarc.result,
        AuthVerdict::Pass
    );
    assert_eq!(fixture.mail_auth.receiving_calls().len(), 1);
    fixture.clock.set(fixture.clock.now() + 599);
    authentication(&engine, message);
    assert_eq!(fixture.mail_auth.receiving_calls().len(), 1);
    fixture.clock.set(fixture.clock.now() + 2);
    authentication(&engine, message);
    assert_eq!(fixture.mail_auth.receiving_calls().len(), 2);
}

#[test]
fn only_the_accounts_receiving_infrastructure_is_named_as_trusted() {
    let fixture = Fixture::new();
    let (engine, message) = start(&fixture);
    authentication(&engine, message);
    let calls = fixture.mail_auth.receiving_calls();
    let hosts = calls.first().unwrap();
    assert!(hosts.contains(&"example.com".to_owned()), "{hosts:?}");
    assert!(hosts.contains(&"imap.example.com".to_owned()), "{hosts:?}");
    assert!(!hosts.contains(&"smtp.example.com".to_owned()), "{hosts:?}");
}

#[test]
fn a_message_is_judged_as_of_the_time_its_server_received_it() {
    let fixture = Fixture::new();
    let (engine, message) = start(&fixture);
    authentication(&engine, message);
    // What the fake server gives its first message as INTERNALDATE.
    assert_eq!(fixture.mail_auth.arrivals(), [Some(1_700_000_001)]);
}

#[test]
fn a_moved_message_is_still_judged_as_of_the_time_its_server_received_it() {
    let fixture = Fixture::new();
    fixture
        .server
        .add_mailbox("Archive", Some(MailboxRole::Archive));
    let (engine, message) = start(&fixture);
    authentication(&engine, message);
    let archive = match engine.query(Query::Mailboxes).unwrap() {
        Response::Mailboxes(folders) => {
            folders
                .iter()
                .find(|folder| folder.role == MailboxRole::Archive)
                .unwrap()
                .id
        }
        response => panic!("unexpected response: {response:?}"),
    };
    engine
        .execute(Command::MoveMessages {
            messages: vec![message],
            to: archive,
        })
        .unwrap();
    forget_results(&fixture);
    authentication(&engine, message);
    assert_eq!(fixture.mail_auth.arrivals(), [Some(1_700_000_001); 2]);
}

#[test]
fn a_lookup_that_failed_to_answer_is_asked_again() {
    let fixture = Fixture::new();
    fixture
        .mail_auth
        .set_authentication(FakeMailAuth::authentication(AuthVerdict::TempError));
    let (engine, message) = start(&fixture);
    authentication(&engine, message);
    authentication(&engine, message);
    assert_eq!(fixture.mail_auth.receiving_calls().len(), 2);
}

/// The SPF check the host made from the message, when the server reported
/// none.
fn spf_check(result: SpfVerdict) -> SpfCheck {
    SpfCheck {
        result,
        identity: SpfIdentity::MailFrom,
        domain: "example.org".to_owned(),
        client_ip: "192.0.2.1".parse().unwrap(),
        helo: Some("mx.example.org".to_owned()),
        explanation: None,
    }
}

#[test]
fn the_hosts_own_spf_check_is_surfaced_and_a_failed_one_is_asked_again() {
    let fixture = Fixture::new();
    let mut checked = FakeMailAuth::authentication(AuthVerdict::Pass);
    checked.spf = Some(spf_check(SpfVerdict::Pass));
    fixture.mail_auth.set_authentication(checked.clone());
    let (engine, message) = start(&fixture);
    let results = authentication(&engine, message);
    assert_eq!(results.spf, checked.spf);
    assert!(results.reported.is_empty());
    authentication(&engine, message);
    assert_eq!(fixture.mail_auth.receiving_calls().len(), 1);

    // A DNS failure during the SPF check may pass on a later try.
    checked.spf = Some(spf_check(SpfVerdict::TempError));
    fixture.mail_auth.set_authentication(checked);
    fixture.clock.set(fixture.clock.now() + 601);
    authentication(&engine, message);
    authentication(&engine, message);
    assert_eq!(fixture.mail_auth.receiving_calls().len(), 3);
}

#[test]
fn an_unknown_message_is_not_found() {
    let fixture = Fixture::new();
    let (engine, _) = start(&fixture);
    let unknown = MessageId::new(999);
    assert_eq!(
        engine
            .query(Query::MessageAuthentication { id: unknown })
            .unwrap_err()
            .kind(),
        FailureKind::NotFound
    );
    assert_eq!(
        engine
            .query(Query::SenderLogo { message: unknown })
            .unwrap_err()
            .kind(),
        FailureKind::NotFound
    );
}

#[test]
fn the_logo_answer_reuses_the_authentication_just_computed() {
    let fixture = Fixture::new();
    fixture.mail_auth.set_logo(Some(sample_logo()));
    let (engine, message) = start(&fixture);
    authentication(&engine, message);
    assert_eq!(logo(&engine, message), Some(sample_logo()));
    assert_eq!(fixture.mail_auth.receiving_calls().len(), 1);
    assert_eq!(fixture.mail_auth.logo_lookups(), 1);
}

#[test]
fn lookups_go_out_as_the_account_that_holds_the_message() {
    let fixture = Fixture::new();
    let mut passed = FakeMailAuth::authentication(AuthVerdict::Pass);
    passed.dmarc.from_domain = Some("example.org".to_owned());
    fixture.mail_auth.set_authentication(passed);
    let (engine, message) = start(&fixture);
    let account = fixture.storage.accounts().unwrap().first().unwrap().id;
    let day_later = || {
        fixture.clock.set(fixture.clock.now() + 86_401);
        fixture.mail_auth.take_scopes();
    };

    day_later();
    authentication(&engine, message);
    assert_eq!(fixture.mail_auth.take_scopes(), [Some(account)]);
    // The check and the logo it asks for, then the two again.
    day_later();
    engine
        .execute(Command::CheckSenderLogo { message })
        .unwrap();
    assert_eq!(fixture.mail_auth.take_scopes(), [Some(account); 2]);
    day_later();
    logo(&engine, message);
    assert_eq!(fixture.mail_auth.take_scopes(), [Some(account); 2]);
}

#[test]
fn a_message_without_a_logo_answers_none() {
    let fixture = Fixture::new();
    let (engine, message) = start(&fixture);
    assert_eq!(logo(&engine, message), None);
    assert_eq!(fixture.mail_auth.receiving_calls().len(), 1);
}

#[test]
fn a_logo_lookup_that_fails_is_reported_as_unavailable() {
    let fixture = Fixture::new();
    fixture.mail_auth.fail_logo_lookups(true);
    let (engine, message) = start(&fixture);
    assert_eq!(
        logo_error(&engine, message).kind(),
        FailureKind::Unavailable
    );
    fixture.mail_auth.fail_logo_lookups(false);
    assert_eq!(logo(&engine, message), None);
}

#[test]
fn a_logo_a_message_earned_is_kept_for_its_domain_and_announced() {
    let fixture = Fixture::new();
    fixture.mail_auth.set_logo(Some(sample_logo()));
    let (engine, message) = start(&fixture);
    let events = engine.subscribe();
    assert!(logos(&engine).is_empty());
    logo(&engine, message);
    assert_eq!(
        logos(&engine),
        [DomainLogo {
            domain: "example.org".to_owned(),
            logo: sample_logo(),
        }]
    );
    let announced: Vec<Event> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert!(
        announced.contains(&Event::SenderLogoChanged {
            domain: "example.org".to_owned(),
            logo: Some(sample_logo()),
        }),
        "{announced:?}"
    );
    // Asking again changes nothing, so nothing is announced.
    logo(&engine, message);
    assert!(
        !std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, Event::SenderLogoChanged { .. }))
    );
}

#[test]
fn only_mail_that_passed_dmarc_takes_a_domains_logo_away() {
    let fixture = Fixture::new();
    fixture.mail_auth.set_logo(Some(sample_logo()));
    let (engine, message) = start(&fixture);
    logo(&engine, message);

    // Mail that failed DMARC may be forged: it says nothing of the domain.
    fixture.mail_auth.set_logo(None);
    fixture
        .mail_auth
        .set_authentication(FakeMailAuth::authentication(AuthVerdict::Fail));
    forget_results(&fixture);
    assert_eq!(logo(&engine, message), None);
    assert_eq!(logos(&engine).len(), 1);

    // Genuine mail without a logo: the domain shows none any more.
    fixture
        .mail_auth
        .set_authentication(FakeMailAuth::authentication(AuthVerdict::Pass));
    forget_results(&fixture);
    let events = engine.subscribe();
    assert_eq!(logo(&engine, message), None);
    assert!(logos(&engine).is_empty());
    assert!(
        std::iter::from_fn(|| events.try_recv().ok()).any(|event| event
            == Event::SenderLogoChanged {
                domain: "example.org".to_owned(),
                logo: None,
            })
    );
}

#[test]
fn a_message_of_another_domain_than_shown_says_nothing_of_the_one_shown() {
    let fixture = Fixture::new();
    fixture.mail_auth.set_logo(Some(sample_logo()));
    let (engine, message) = start(&fixture);
    logo(&engine, message);
    let kept = logos(&engine);

    let mut other = FakeMailAuth::authentication(AuthVerdict::Pass);
    other.dmarc.from_domain = Some("evil.test".to_owned());
    fixture.mail_auth.set_authentication(other);
    let forged = SenderLogo {
        domain: "evil.test".to_owned(),
        ..sample_logo()
    };
    for found in [Some(forged), None] {
        fixture.mail_auth.set_logo(found);
        forget_results(&fixture);
        assert_eq!(logo(&engine, message), None);
        fixture.clock.set(fixture.clock.now() + 24 * 60 * 60);
        engine
            .execute(Command::CheckSenderLogo { message })
            .unwrap();
        assert_eq!(logos(&engine), kept);
    }
}

#[test]
fn a_domain_checked_lately_is_not_checked_again() {
    let fixture = Fixture::new();
    fixture.mail_auth.set_logo(Some(sample_logo()));
    let (engine, message) = start(&fixture);
    engine
        .execute(Command::CheckSenderLogo { message })
        .unwrap();
    assert_eq!(fixture.mail_auth.logo_lookups(), 1);
    assert_eq!(logos(&engine).len(), 1);
    engine
        .execute(Command::CheckSenderLogo { message })
        .unwrap();
    assert_eq!(fixture.mail_auth.logo_lookups(), 1);
    fixture.clock.set(fixture.clock.now() + 24 * 60 * 60);
    engine
        .execute(Command::CheckSenderLogo { message })
        .unwrap();
    assert_eq!(fixture.mail_auth.logo_lookups(), 2);
}

#[test]
fn a_failed_logo_lookup_is_asked_again_and_keeps_nothing() {
    let fixture = Fixture::new();
    fixture.mail_auth.fail_logo_lookups(true);
    let (engine, message) = start(&fixture);
    assert_eq!(
        engine
            .execute(Command::CheckSenderLogo { message })
            .unwrap_err()
            .kind(),
        FailureKind::Unavailable
    );
    fixture.mail_auth.fail_logo_lookups(false);
    fixture.mail_auth.set_logo(Some(sample_logo()));
    engine
        .execute(Command::CheckSenderLogo { message })
        .unwrap();
    assert_eq!(fixture.mail_auth.logo_lookups(), 2);
    assert_eq!(logos(&engine).len(), 1);
}

#[test]
fn mail_that_arrives_teaches_its_domains_logo() {
    let fixture = Fixture::new();
    let mut brand = FakeMailAuth::authentication(AuthVerdict::Pass);
    brand.dmarc.from_domain = Some("brand.example".to_owned());
    fixture.mail_auth.set_authentication(brand);
    fixture.mail_auth.set_logo(Some(sample_logo()));
    let (engine, _) = start(&fixture);
    let events = engine.subscribe();
    fixture.server.deliver_raw(
        "INBOX",
        b"From: News <news@Brand.Example>\r\nSubject: New\r\n\r\nBody",
        unseen(),
    );
    engine.execute(Command::Sync { account: None }).unwrap();
    loop {
        if let Event::SenderLogoChanged { domain, logo } = events.recv_blocking().unwrap() {
            assert_eq!(domain, "brand.example");
            assert_eq!(logo, Some(sample_logo()));
            break;
        }
    }
    assert_eq!(fixture.mail_auth.logo_lookups(), 1);
}

#[test]
fn removed_accounts_leave_no_results_behind() {
    let fixture = Fixture::new();
    let (engine, message) = start(&fixture);
    authentication(&engine, message);
    let account = fixture.storage.accounts().unwrap().first().unwrap().id;
    engine
        .execute(Command::RemoveAccount { id: account })
        .unwrap();
    assert_eq!(
        engine
            .query(Query::MessageAuthentication { id: message })
            .unwrap_err()
            .kind(),
        FailureKind::NotFound
    );
}

fn account_with(settings: fluxmail_proto::ServerSettings) -> fluxmail_proto::Account {
    fluxmail_proto::Account {
        id: fluxmail_proto::AccountId::new(1),
        display_name: String::new(),
        address: fluxmail_proto::EmailAddress::parse("ada@example.com").unwrap(),
        settings: Some(settings),
        sync_interval_secs: None,
    }
}

#[test]
fn receiving_hosts_cover_the_incoming_server_the_address_and_the_oauth_provider() {
    let imap = ImapSettings {
        incoming: Endpoint {
            host: "imap.example.net".to_owned(),
            port: 993,
            security: Security::Tls,
        },
        auth: Auth::OAuth2(OAuthProvider::Google),
        ..imap_settings()
    };
    let hosts = receiving_hosts(&account_with(fluxmail_proto::ServerSettings::Imap(imap)));
    assert_eq!(
        hosts,
        ["example.com", "imap.example.net", "google.com", "gmail.com"]
    );
    let gmail = receiving_hosts(&account_with(fluxmail_proto::ServerSettings::Gmail(
        fluxmail_proto::GmailSettings::default(),
    )));
    assert_eq!(gmail, ["example.com", "google.com", "gmail.com"]);
    let graph = receiving_hosts(&account_with(fluxmail_proto::ServerSettings::Graph(
        Default::default(),
    )));
    assert_eq!(
        graph,
        [
            "example.com",
            "outlook.com",
            "office365.com",
            "microsoft.com"
        ]
    );
}

#[test]
fn the_host_of_a_session_url_is_taken_without_credentials_or_port() {
    assert_eq!(
        url_host("https://mail.example.com/jmap"),
        Some("mail.example.com".to_owned())
    );
    assert_eq!(
        url_host("https://user:pw@mail.example.com:8443/jmap?x=1"),
        Some("mail.example.com".to_owned())
    );
    assert_eq!(
        url_host("https://[2001:db8::1]:8443/jmap"),
        Some("[2001:db8::1]".to_owned())
    );
    assert_eq!(url_host("mail.example.com/jmap"), None);
    assert_eq!(url_host("https:///jmap"), None);
}
