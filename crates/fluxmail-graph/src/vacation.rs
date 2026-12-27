//! Outlook automatic replies (`mailboxSettings.automaticRepliesSetting`,
//! which needs the `MailboxSettings.ReadWrite` scope) as FluxMail's
//! [`Vacation`].
//!
//! Graph has a status (`disabled`, `alwaysEnabled` or `scheduled`), a reply
//! for people inside the organization and one for people outside, in HTML,
//! and, for a schedule, a start and an end in UTC.
//!
//! - A reply with no `from` and no `until` is `alwaysEnabled`; one with both
//!   is `scheduled`. Outlook's schedule needs both ends, so a reply with
//!   only one is refused. A disabled reply keeps no schedule: it reads back
//!   without one.
//! - The reply is HTML: `html` is sent as it is; without it the `text` is
//!   escaped, its lines joined by `<br>`. The same message goes to the
//!   inside and the outside; a reply reads back as `html` with the text
//!   made from it (the inside reply, else the outside one). Outlook can
//!   hold another message for the outside: saving the reply as it was read
//!   (to turn it on or off, or to move its schedule) leaves both.
//! - Outlook has no subject line for the reply, so a `subject` is refused.
//! - Nor does it have a waiting period before a sender is answered again or
//!   a choice of the address the reply goes out as, so `days` and `identity`
//!   are refused.
//! - Who outside the organization is answered (`externalAudience`) has no
//!   place in [`Vacation`]: the choice already made is kept, and `all` is
//!   the choice for an account with none.

use fluxmail_engine::RemoteError;
use fluxmail_proto::Vacation;
use mail_parser::decoders::html::html_to_text;
use serde::Deserialize;
use serde_json::json;
use ureq::http::Method;

use crate::http::{Http, protocol, unsupported};
use crate::wire::Moment;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Setting {
    status: Option<String>,
    external_audience: Option<String>,
    internal_reply_message: Option<String>,
    external_reply_message: Option<String>,
    scheduled_start_date_time: Option<Moment>,
    scheduled_end_date_time: Option<Moment>,
}

const TARGET: &str = "/mailboxSettings/automaticRepliesSetting";

/// The message a reply reads back as, of the one for the inside and the one
/// for the outside: the first that says something.
fn read_message(inside: Option<String>, outside: Option<String>) -> Option<String> {
    [inside, outside]
        .into_iter()
        .flatten()
        .find(|message| !message.trim().is_empty())
}

fn setting(http: &Http) -> Result<Setting, RemoteError> {
    http.get(&http.under(TARGET), None)?.ok()?.json()
}

pub(crate) fn vacation(http: &Http) -> Result<Vacation, RemoteError> {
    let setting = setting(http)?;
    let status = setting.status.as_deref().unwrap_or("disabled");
    let (enabled, scheduled) = if status.eq_ignore_ascii_case("disabled") {
        (false, false)
    } else if status.eq_ignore_ascii_case("alwaysEnabled") {
        (true, false)
    } else if status.eq_ignore_ascii_case("scheduled") {
        (true, true)
    } else {
        return Err(protocol(format!(
            "Graph answered an unknown automatic reply status {status}"
        )));
    };
    let html = read_message(
        setting.internal_reply_message,
        setting.external_reply_message,
    );
    let (from, until) = match (scheduled, &setting.scheduled_start_date_time) {
        (true, Some(start)) => (
            Some(start.seconds()?),
            setting
                .scheduled_end_date_time
                .as_ref()
                .map(Moment::seconds)
                .transpose()?,
        ),
        _ => (None, None),
    };
    Ok(Vacation {
        days: None,
        identity: None,
        seconds: None,
        fcc: None,
        enabled,
        subject: None,
        text: html.as_deref().map(html_to_text).unwrap_or_default(),
        html,
        from,
        until,
    })
}

/// `text` as an HTML message: markup escaped, lines joined by `<br>`.
fn html_of(text: &str) -> String {
    let mut html = String::from("<html><body>");
    for (at, line) in text.lines().enumerate() {
        if at > 0 {
            html.push_str("<br>");
        }
        for character in line.chars() {
            match character {
                '&' => html.push_str("&amp;"),
                '<' => html.push_str("&lt;"),
                '>' => html.push_str("&gt;"),
                '"' => html.push_str("&quot;"),
                other => html.push(other),
            }
        }
    }
    html.push_str("</body></html>");
    html
}

pub(crate) fn set_vacation(http: &Http, vacation: &Vacation) -> Result<(), RemoteError> {
    if vacation
        .subject
        .as_deref()
        .is_some_and(|subject| !subject.trim().is_empty())
    {
        return Err(unsupported("Outlook automatic replies have no subject"));
    }
    if vacation.days.is_some()
        || vacation.identity.is_some()
        || vacation.seconds.is_some()
        || vacation.fcc.is_some()
    {
        return Err(unsupported(
            "Outlook automatic replies have no waiting period, no sending identity and no folder for copies of their own",
        ));
    }
    let mut reply = serde_json::Map::new();
    match (vacation.enabled, vacation.from, vacation.until) {
        (false, _, _) => {
            reply.insert("status".to_owned(), json!("disabled"));
        }
        (true, None, None) => {
            reply.insert("status".to_owned(), json!("alwaysEnabled"));
        }
        (true, Some(from), Some(until)) => {
            reply.insert("status".to_owned(), json!("scheduled"));
            reply.insert("scheduledStartDateTime".to_owned(), Moment::of(from)?);
            reply.insert("scheduledEndDateTime".to_owned(), Moment::of(until)?);
        }
        (true, _, _) => {
            return Err(unsupported(
                "an Outlook schedule needs both a start and an end, or neither",
            ));
        }
    }
    let message = vacation
        .html
        .as_deref()
        .filter(|html| !html.trim().is_empty())
        .map_or_else(|| html_of(&vacation.text), str::to_owned);
    let current = setting(http)?;
    // Unless the reply is as it was read: the side that was not read may say
    // something else, or nothing on purpose.
    let read = read_message(
        current.internal_reply_message,
        current.external_reply_message,
    );
    if read.as_deref() != Some(message.as_str()) {
        reply.insert("internalReplyMessage".to_owned(), json!(message));
        reply.insert("externalReplyMessage".to_owned(), json!(message));
    }
    let audience = current
        .external_audience
        .unwrap_or_else(|| "all".to_owned());
    reply.insert("externalAudience".to_owned(), json!(audience));

    let body = json!({ "automaticRepliesSetting": reply });
    http.send_json(Method::PATCH, &http.under("/mailboxSettings"), &body)?
        .ok()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use fluxmail_engine::{Credential, Login, RemoteErrorKind, StoreConnector, StoreSession};

    use super::*;
    use crate::GraphConnector;
    use crate::fake::{FakeGraph, TOKEN};

    const FROM: i64 = 1_700_000_000;
    const UNTIL: i64 = 1_700_600_000;

    fn open(fake: &FakeGraph) -> Box<dyn StoreSession> {
        GraphConnector::at(&fake.api())
            .connect(
                "ignored",
                &Login {
                    username: "",
                    credential: Credential::Bearer(TOKEN),
                },
            )
            .unwrap()
    }

    fn away() -> Vacation {
        Vacation {
            days: None,
            identity: None,
            seconds: None,
            fcc: None,
            enabled: true,
            subject: None,
            text: "Back on Monday".to_owned(),
            html: Some("<p>Back on <b>Monday</b></p>".to_owned()),
            from: Some(FROM),
            until: Some(UNTIL),
        }
    }

    #[test]
    fn a_scheduled_reply_is_sent_in_utc_to_inside_and_outside_and_reads_back() {
        let fake = FakeGraph::start();
        let mut session = open(&fake);
        session.set_vacation(&away()).unwrap();
        let state = fake.state();
        let stored = &state.automatic_replies;
        assert_eq!(stored["status"], "scheduled");
        assert_eq!(
            stored["scheduledStartDateTime"],
            json!({"dateTime": "2023-11-14T22:13:20.0000000", "timeZone": "UTC"})
        );
        assert_eq!(
            stored["scheduledEndDateTime"],
            json!({"dateTime": "2023-11-21T20:53:20.0000000", "timeZone": "UTC"})
        );
        assert_eq!(
            stored["internalReplyMessage"],
            "<p>Back on <b>Monday</b></p>"
        );
        assert_eq!(
            stored["externalReplyMessage"],
            "<p>Back on <b>Monday</b></p>"
        );
        assert!(state.violations.is_empty());
        drop(state);

        let read = session.vacation().unwrap();
        assert!(read.enabled);
        assert_eq!(read.from, Some(FROM));
        assert_eq!(read.until, Some(UNTIL));
        assert_eq!(read.html.as_deref(), Some("<p>Back on <b>Monday</b></p>"));
        assert!(read.text.contains("Back on Monday"), "{}", read.text);
        assert_eq!(read.subject, None);
    }

    #[test]
    fn a_reply_without_a_schedule_is_always_on_and_a_disabled_one_keeps_none() {
        let fake = FakeGraph::start();
        let mut session = open(&fake);
        let always = Vacation {
            from: None,
            until: None,
            ..away()
        };
        session.set_vacation(&always).unwrap();
        assert_eq!(fake.state().automatic_replies["status"], "alwaysEnabled");
        let read = session.vacation().unwrap();
        assert!(read.enabled && read.from.is_none() && read.until.is_none());

        // The stored schedule of an earlier reply is not read back as this
        // one's.
        session.set_vacation(&away()).unwrap();
        session
            .set_vacation(&Vacation {
                enabled: false,
                ..away()
            })
            .unwrap();
        assert_eq!(fake.state().automatic_replies["status"], "disabled");
        let read = session.vacation().unwrap();
        assert!(!read.enabled);
        assert_eq!((read.from, read.until), (None, None));
        assert!(read.text.contains("Back on Monday"));
    }

    #[test]
    fn saving_the_reply_as_read_keeps_another_message_for_the_outside() {
        let fake = FakeGraph::start();
        let mut session = open(&fake);
        session.set_vacation(&away()).unwrap();
        // Written in Outlook.
        fake.state().automatic_replies["externalReplyMessage"] = json!("<p>Away</p>");

        let read = session.vacation().unwrap();
        session
            .set_vacation(&Vacation {
                enabled: false,
                from: None,
                until: None,
                ..read.clone()
            })
            .unwrap();
        {
            let state = fake.state();
            assert_eq!(state.automatic_replies["status"], "disabled");
            assert_eq!(
                state.automatic_replies["externalReplyMessage"],
                "<p>Away</p>"
            );
        }

        // A new message is the reply for both again.
        session
            .set_vacation(&Vacation {
                html: None,
                text: "Gone".to_owned(),
                ..read
            })
            .unwrap();
        let state = fake.state();
        assert_eq!(
            state.automatic_replies["externalReplyMessage"],
            state.automatic_replies["internalReplyMessage"]
        );
    }

    #[test]
    fn saving_the_reply_as_read_leaves_the_side_without_a_message_empty() {
        for (inside, outside) in [("<p>Inside only</p>", ""), ("", "<p>Outside only</p>")] {
            let fake = FakeGraph::start();
            let mut session = open(&fake);
            // Written in Outlook.
            fake.state().automatic_replies = json!({
                "status": "disabled",
                "externalAudience": "all",
                "internalReplyMessage": inside,
                "externalReplyMessage": outside,
            });

            let read = session.vacation().unwrap();
            session
                .set_vacation(&Vacation {
                    enabled: true,
                    ..read
                })
                .unwrap();

            let state = fake.state();
            assert_eq!(state.automatic_replies["status"], "alwaysEnabled");
            assert_eq!(state.automatic_replies["internalReplyMessage"], inside);
            assert_eq!(state.automatic_replies["externalReplyMessage"], outside);
        }
    }

    #[test]
    fn a_text_reply_is_sent_as_escaped_html() {
        let fake = FakeGraph::start();
        let mut session = open(&fake);
        session
            .set_vacation(&Vacation {
                days: None,
                identity: None,
                seconds: None,
                fcc: None,
                enabled: true,
                subject: Some("   ".to_owned()),
                text: "Back on Monday & later\r\nCall <Ada> \"now\"".to_owned(),
                html: None,
                from: None,
                until: None,
            })
            .unwrap();
        assert_eq!(
            fake.state().automatic_replies["internalReplyMessage"],
            "<html><body>Back on Monday &amp; later<br>Call &lt;Ada&gt; &quot;now&quot;</body></html>"
        );
        let read = session.vacation().unwrap();
        assert!(
            read.text.contains("Back on Monday & later"),
            "{}",
            read.text
        );
        assert!(read.text.contains("Call <Ada>"), "{}", read.text);
    }

    #[test]
    fn the_inside_reply_is_read_and_the_outside_one_when_there_is_none() {
        let fake = FakeGraph::start();
        let mut session = open(&fake);
        fake.state().automatic_replies = json!({
            "status": "alwaysEnabled",
            "externalAudience": "all",
            "internalReplyMessage": " ",
            "externalReplyMessage": "<p>Outside only</p>",
        });
        let read = session.vacation().unwrap();
        assert_eq!(read.html.as_deref(), Some("<p>Outside only</p>"));
        assert!(read.text.contains("Outside only"));

        fake.state().automatic_replies = json!({"status": "disabled"});
        let read = session.vacation().unwrap();
        assert_eq!((read.html, read.text.as_str()), (None, ""));
    }

    #[test]
    fn who_outside_is_answered_is_kept() {
        let fake = FakeGraph::start();
        let mut session = open(&fake);
        fake.state().automatic_replies["externalAudience"] = json!("contactsOnly");
        session.set_vacation(&away()).unwrap();
        assert_eq!(
            fake.state().automatic_replies["externalAudience"],
            "contactsOnly"
        );

        fake.state()
            .automatic_replies
            .as_object_mut()
            .unwrap()
            .remove("externalAudience");
        session.set_vacation(&away()).unwrap();
        assert_eq!(fake.state().automatic_replies["externalAudience"], "all");
    }

    #[test]
    fn what_outlook_cannot_hold_is_refused_before_any_request() {
        let fake = FakeGraph::start();
        let mut session = open(&fake);
        let before = fake.state().requests.len();
        let cases = [
            (
                "a subject",
                Vacation {
                    subject: Some("Away".to_owned()),
                    ..away()
                },
            ),
            (
                "a waiting period",
                Vacation {
                    days: Some(3),
                    ..away()
                },
            ),
            (
                "a sending identity",
                Vacation {
                    identity: Some(fluxmail_proto::IdentityId::new(1)),
                    ..away()
                },
            ),
            (
                "a waiting period in seconds",
                Vacation {
                    seconds: Some(3_600),
                    ..away()
                },
            ),
            (
                "a folder for copies",
                Vacation {
                    fcc: Some(fluxmail_proto::MailboxId::new(1)),
                    ..away()
                },
            ),
            (
                "only a start",
                Vacation {
                    until: None,
                    ..away()
                },
            ),
            (
                "only an end",
                Vacation {
                    from: None,
                    ..away()
                },
            ),
            (
                "a time past year 9999",
                Vacation {
                    until: Some(i64::MAX),
                    ..away()
                },
            ),
            (
                "a time before 1970",
                Vacation {
                    from: Some(-1),
                    ..away()
                },
            ),
        ];
        for (name, vacation) in cases {
            let error = session.set_vacation(&vacation).unwrap_err();
            assert_eq!(
                error.kind,
                RemoteErrorKind::Unsupported,
                "{name}: {error:?}"
            );
        }
        assert_eq!(fake.state().requests.len(), before);
        assert_eq!(fake.state().automatic_replies["status"], "disabled");
    }

    #[test]
    fn what_graph_refuses_comes_back_with_its_reason() {
        let fake = FakeGraph::start();
        let error = open(&fake)
            .set_vacation(&Vacation {
                from: Some(UNTIL),
                until: Some(FROM),
                ..away()
            })
            .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(
            error
                .message
                .contains("start time must be before the end time"),
            "{}",
            error.message
        );
        assert_eq!(fake.state().automatic_replies["status"], "disabled");
    }

    #[test]
    fn a_schedule_in_another_time_zone_is_not_guessed_at() {
        let fake = FakeGraph::start();
        fake.state().automatic_replies = json!({
            "status": "scheduled",
            "internalReplyMessage": "<p>Away</p>",
            "scheduledStartDateTime": {"dateTime": "2023-11-14T22:13:20.0000000", "timeZone": "Pacific Standard Time"},
            "scheduledEndDateTime": {"dateTime": "2023-11-21T20:53:20.0000000", "timeZone": "Pacific Standard Time"},
        });
        let error = open(&fake).vacation().unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(
            error.message.contains("Pacific Standard Time"),
            "{}",
            error.message
        );
    }

    #[test]
    fn a_shared_mailbox_has_its_own_settings() {
        let fake = FakeGraph::start();
        fake.state().shared.push("support@example.com".into());
        let mut session = GraphConnector::at(&fake.api())
            .connect(
                "ignored",
                &Login {
                    username: "support@example.com",
                    credential: Credential::Bearer(TOKEN),
                },
            )
            .unwrap();
        let before = fake.state().requests.len();
        session.set_vacation(&away()).unwrap();
        assert!(session.vacation().unwrap().enabled);
        let state = fake.state();
        let targets: Vec<String> = state
            .requests
            .iter()
            .skip(before)
            .map(|request| format!("{} {}", request.method, request.target))
            .collect();
        assert_eq!(
            targets,
            [
                "GET /v1.0/users/support%40example.com/mailboxSettings/automaticRepliesSetting",
                "PATCH /v1.0/users/support%40example.com/mailboxSettings",
                "GET /v1.0/users/support%40example.com/mailboxSettings/automaticRepliesSetting",
            ]
        );
    }
}
