//! The vacation responder (`users.settings.vacation`) as FluxMail's
//! [`Vacation`].
//!
//! Gmail takes the subject, a plain text and an HTML body (HTML wins when
//! both are set) and a window in Unix milliseconds, so every field of
//! [`Vacation`] has a place. `updateVacation` is a `PUT` that replaces the
//! whole resource: the two switches FluxMail has no word for (reply only to
//! contacts, only to the domain) are read first and sent back unchanged.
//! The resource has no waiting period before a sender is answered again and
//! no choice of the address the reply goes out as, so [`Vacation::days`] and
//! [`Vacation::identity`] are refused.

use fluxmail_engine::RemoteError;
use fluxmail_proto::Vacation;
use mail_parser::decoders::html::html_to_text;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Map, Value};

use crate::http::{Http, protocol, unsupported};

const PATH: &str = "/settings/vacation";

/// Gmail's int64 fields travel as JSON strings; a number is taken as well.
#[derive(Deserialize)]
#[serde(untagged)]
enum Millis {
    Text(String),
    Number(i64),
}

impl Millis {
    fn seconds(&self) -> Result<i64, RemoteError> {
        let millis = match self {
            Self::Number(millis) => *millis,
            Self::Text(text) => text
                .trim()
                .parse()
                .map_err(|_| protocol("Gmail returned an invalid vacation time"))?,
        };
        Ok(millis.div_euclid(1000))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    #[serde(default)]
    enable_auto_reply: bool,
    response_subject: Option<String>,
    response_body_plain_text: Option<String>,
    response_body_html: Option<String>,
    #[serde(default)]
    restrict_to_contacts: bool,
    #[serde(default)]
    restrict_to_domain: bool,
    start_time: Option<Millis>,
    end_time: Option<Millis>,
}

pub(crate) fn vacation(http: &Http) -> Result<Vacation, RemoteError> {
    let settings: Settings = http.get(PATH)?;
    let html = settings
        .response_body_html
        .filter(|html| !html.trim().is_empty());
    let text = settings
        .response_body_plain_text
        .filter(|text| !text.is_empty())
        .or_else(|| html.as_deref().map(html_to_text))
        .unwrap_or_default();
    Ok(Vacation {
        days: None,
        identity: None,
        seconds: None,
        fcc: None,
        enabled: settings.enable_auto_reply,
        subject: settings
            .response_subject
            .filter(|subject| !subject.is_empty()),
        text,
        html,
        from: settings
            .start_time
            .as_ref()
            .map(Millis::seconds)
            .transpose()?,
        until: settings
            .end_time
            .as_ref()
            .map(Millis::seconds)
            .transpose()?,
    })
}

pub(crate) fn set_vacation(http: &Http, vacation: &Vacation) -> Result<(), RemoteError> {
    if vacation.days.is_some()
        || vacation.identity.is_some()
        || vacation.seconds.is_some()
        || vacation.fcc.is_some()
    {
        return Err(unsupported(
            "Gmail's vacation responder has no waiting period, no sending identity and no folder for copies of its own",
        ));
    }
    let mut body = Map::new();
    for (key, seconds) in [("startTime", vacation.from), ("endTime", vacation.until)] {
        if let Some(seconds) = seconds {
            let millis = seconds
                .checked_mul(1000)
                .ok_or_else(|| unsupported("the vacation time is out of Gmail's range"))?;
            body.insert(key.to_owned(), Value::String(millis.to_string()));
        }
    }
    let current: Settings = http.get(PATH)?;
    body.insert("enableAutoReply".to_owned(), vacation.enabled.into());
    body.insert(
        "responseBodyPlainText".to_owned(),
        vacation.text.clone().into(),
    );
    if let Some(subject) = &vacation.subject {
        body.insert("responseSubject".to_owned(), subject.clone().into());
    }
    if let Some(html) = &vacation.html {
        body.insert("responseBodyHtml".to_owned(), html.clone().into());
    }
    body.insert(
        "restrictToContacts".to_owned(),
        current.restrict_to_contacts.into(),
    );
    body.insert(
        "restrictToDomain".to_owned(),
        current.restrict_to_domain.into(),
    );
    http.put::<IgnoredAny>(PATH, &Value::Object(body))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use fluxmail_engine::{RemoteErrorKind, StoreSession};
    use serde_json::json;

    use super::*;
    use crate::Session;
    use crate::fake::FakeGmail;

    fn away() -> Vacation {
        Vacation {
            days: None,
            identity: None,
            seconds: None,
            fcc: None,
            enabled: true,
            subject: Some("Away".to_owned()),
            text: "Back on Monday".to_owned(),
            html: Some("<p>Back on <b>Monday</b></p>".to_owned()),
            from: Some(1_700_000_000),
            until: Some(1_700_600_000),
        }
    }

    #[test]
    fn a_scheduled_reply_round_trips_in_seconds() {
        let fake = FakeGmail::start();
        let mut session = Session::new(fake.http());
        session.set_vacation(&away()).unwrap();
        assert_eq!(session.vacation().unwrap(), away());
        let raw = fake.state().vacation.clone();
        assert_eq!(raw["startTime"], "1700000000000");
        assert_eq!(raw["endTime"], "1700600000000");
        assert_eq!(raw["responseSubject"], "Away");
        assert_eq!(raw["responseBodyPlainText"], "Back on Monday");
        assert_eq!(raw["enableAutoReply"], true);
    }

    #[test]
    fn a_reply_without_a_subject_or_window_leaves_them_unset() {
        let fake = FakeGmail::start();
        let mut session = Session::new(fake.http());
        let plain = Vacation {
            days: None,
            identity: None,
            seconds: None,
            fcc: None,
            enabled: true,
            subject: None,
            text: "Out of office".to_owned(),
            html: None,
            from: None,
            until: None,
        };
        // An earlier schedule must not survive: the update replaces it all.
        session.set_vacation(&away()).unwrap();
        session.set_vacation(&plain).unwrap();
        assert_eq!(session.vacation().unwrap(), plain);
        let raw = fake.state().vacation.clone();
        for key in [
            "startTime",
            "endTime",
            "responseSubject",
            "responseBodyHtml",
        ] {
            assert!(raw.get(key).is_none(), "{key} survived: {raw}");
        }

        let off = Vacation {
            enabled: false,
            ..plain
        };
        session.set_vacation(&off).unwrap();
        assert_eq!(session.vacation().unwrap(), off);
    }

    #[test]
    fn the_restrictions_gmail_has_and_fluxmail_does_not_survive_an_update() {
        let fake = FakeGmail::start();
        fake.state().vacation = json!({
            "enableAutoReply": false,
            "restrictToContacts": true,
            "restrictToDomain": true
        });
        Session::new(fake.http()).set_vacation(&away()).unwrap();
        let raw = fake.state().vacation.clone();
        assert_eq!(raw["restrictToContacts"], true);
        assert_eq!(raw["restrictToDomain"], true);
    }

    #[test]
    fn a_reply_set_in_html_alone_reads_with_its_text() {
        let fake = FakeGmail::start();
        fake.state().vacation = json!({
            "enableAutoReply": true,
            "responseBodyHtml": "<p>Gone fishing</p>",
            "startTime": "1700000000000",
            "endTime": 1_700_600_000_500_i64
        });
        let vacation = Session::new(fake.http()).vacation().unwrap();
        assert!(vacation.text.contains("Gone fishing"), "{}", vacation.text);
        assert_eq!(vacation.html.as_deref(), Some("<p>Gone fishing</p>"));
        assert_eq!(vacation.subject, None);
        assert_eq!(vacation.from, Some(1_700_000_000));
        assert_eq!(vacation.until, Some(1_700_600_000));
    }

    #[test]
    fn a_time_beyond_gmails_range_is_refused_before_any_request() {
        let fake = FakeGmail::start();
        let error = Session::new(fake.http())
            .set_vacation(&Vacation {
                until: Some(i64::MAX),
                ..away()
            })
            .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unsupported);
        assert!(fake.state().requests.is_empty());
    }

    #[test]
    fn a_waiting_period_a_sending_identity_or_a_copy_folder_is_refused_before_any_request() {
        let fake = FakeGmail::start();
        let mut session = Session::new(fake.http());
        for vacation in [
            Vacation {
                days: Some(3),
                ..away()
            },
            Vacation {
                identity: Some(fluxmail_proto::IdentityId::new(1)),
                ..away()
            },
            Vacation {
                seconds: Some(3_600),
                ..away()
            },
            Vacation {
                fcc: Some(fluxmail_proto::MailboxId::new(1)),
                ..away()
            },
        ] {
            let error = session.set_vacation(&vacation).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Unsupported);
            assert!(
                error.message.contains("waiting period"),
                "{}",
                error.message
            );
        }
        assert!(fake.state().requests.is_empty());
    }

    #[test]
    fn what_gmail_refuses_comes_back_with_its_reason() {
        let fake = FakeGmail::start();
        let error = Session::new(fake.http())
            .set_vacation(&Vacation {
                days: None,
                identity: None,
                seconds: None,
                fcc: None,
                enabled: true,
                subject: None,
                text: String::new(),
                html: None,
                from: None,
                until: None,
            })
            .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(
            error
                .message
                .contains("response subject or the response body"),
            "{}",
            error.message
        );
        assert_eq!(fake.state().vacation, json!({"enableAutoReply": false}));
    }
}
