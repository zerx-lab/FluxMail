use fluxmail_proto::{
    Command, Event, MailboxRole, MessageBody, MessageId, Query, RemoteContentRule, Response,
};

use crate::engine::rig::{self, Rig};
use crate::testing::unseen;

const HTML: &str = "<p>Hello</p><img src=\"https://tracker.example.net/p.gif\">\
<script>alert(1)</script><a href=\"javascript:alert(2)\" onclick=\"x()\">go</a>";

fn start() -> (Rig, MessageId) {
    let fx = rig::server();
    fx.server.add_mailbox("Sent", Some(MailboxRole::Sent));
    fx.server.deliver_raw(
        "INBOX",
        format!(
            "From: News <news@shop.example>\r\nTo: ada@example.com\r\nSubject: Sale\r\n\
Content-Type: text/html; charset=utf-8\r\n\r\n{HTML}\r\n"
        )
        .as_bytes(),
        unseen(),
    );
    let rig = Rig::new(fx);
    let id = rig.messages(rig.mailbox("INBOX").id)[0].id;
    (rig, id)
}

fn body(rig: &Rig, id: MessageId) -> MessageBody {
    match rig.engine.query(Query::MessageBody { id }).unwrap() {
        Response::MessageBody(body) => body,
        response => panic!("{response:?}"),
    }
}

fn rules(rig: &Rig) -> Vec<RemoteContentRule> {
    match rig.engine.query(Query::RemoteContentRules).unwrap() {
        Response::RemoteContentRules(rules) => rules,
        response => panic!("{response:?}"),
    }
}

#[test]
fn a_body_is_safe_and_its_remote_content_blocked_until_the_sender_is_allowed() {
    let (rig, id) = start();

    let shown = body(&rig, id);
    let safe = shown.safe_html.as_deref().unwrap();
    assert!(safe.contains("Hello"), "{safe}");
    assert!(!safe.contains("<script"), "{safe}");
    assert!(!safe.contains("javascript:"), "{safe}");
    assert!(!safe.contains("onclick"), "{safe}");
    assert!(!safe.contains("tracker.example.net"), "{safe}");
    assert_eq!((shown.blocked_remote, shown.remote_allowed), (1, false));
    // What the sender wrote stays as it was.
    assert_eq!(shown.html.as_deref().map(str::trim), Some(HTML));

    rig.drain();
    rig.engine
        .execute(Command::AllowRemoteContent {
            rule: RemoteContentRule::Sender("News@Shop.Example".to_owned()),
        })
        .unwrap();
    let event = rig.until(|event| matches!(event, Event::RemoteContentRulesChanged(_)));
    assert_eq!(
        event,
        Event::RemoteContentRulesChanged(vec![RemoteContentRule::Sender(
            "news@shop.example".to_owned()
        )])
    );
    let shown = body(&rig, id);
    let safe = shown.safe_html.as_deref().unwrap();
    assert!(safe.contains("tracker.example.net"), "{safe}");
    assert!(!safe.contains("<script"), "{safe}");
    assert_eq!((shown.blocked_remote, shown.remote_allowed), (0, true));

    rig.engine
        .execute(Command::RevokeRemoteContent {
            rule: RemoteContentRule::Sender("news@shop.example".to_owned()),
        })
        .unwrap();
    assert!(rules(&rig).is_empty());
    assert_eq!(body(&rig, id).blocked_remote, 1);
}

#[test]
fn one_view_does_not_grant_the_next_view_or_persist_a_sender_rule() {
    let (rig, id) = start();
    let Response::RemoteHtml(Some(html)) = rig.engine.query(Query::RemoteHtml { id }).unwrap()
    else {
        panic!("missing sanitized HTML for one view");
    };
    assert!(html.contains("https://tracker.example.net/p.gif"));
    assert!(!html.contains("<script"));
    assert!(rules(&rig).is_empty());
    let next = body(&rig, id);
    assert!(!next.remote_allowed);
    assert_eq!(next.blocked_remote, 1);
    assert!(!next.safe_html.unwrap().contains("tracker.example.net"));
}

#[test]
fn a_domain_rule_covers_its_subdomains_and_rules_are_kept_once() {
    let (rig, id) = start();
    let domain = || RemoteContentRule::Domain("Shop.Example.".to_owned());

    rig.engine
        .execute(Command::AllowRemoteContent { rule: domain() })
        .unwrap();
    rig.engine
        .execute(Command::AllowRemoteContent { rule: domain() })
        .unwrap();

    assert_eq!(
        rules(&rig),
        [RemoteContentRule::Domain("shop.example".to_owned())]
    );
    assert!(body(&rig, id).remote_allowed);
}

#[test]
fn a_rule_that_is_no_address_or_domain_is_refused() {
    let (rig, _) = start();
    for rule in [
        RemoteContentRule::Sender("not an address".to_owned()),
        RemoteContentRule::Domain("no domain".to_owned()),
    ] {
        let error = rig
            .engine
            .execute(Command::AllowRemoteContent { rule })
            .unwrap_err();
        assert!(matches!(error, crate::Error::InvalidRule(_)), "{error}");
    }
    assert!(rules(&rig).is_empty());
}
